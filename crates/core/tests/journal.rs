use std::{sync::Barrier, thread};

use serde_json::json;
use wakefold::{
    JournalError, ModelResponse, ModelTurn, RunEvent, TokenUsage, ToolCall, ToolRecovery,
    ToolResult, WorkspaceStore,
};

const CHAT: wakefold::ChatId = wakefold::ChatId::from_u128(1);

#[test]
fn stored_text_only_tool_response_decodes_as_a_final_answer() {
    let turn: ModelTurn = serde_json::from_value(json!({
        "response": {"ToolCalls": {"text": "answer", "calls": []}},
        "usage": {"input_tokens": 3, "output_tokens": 1},
        "context": {"trace": 7}
    }))
    .unwrap();
    assert_eq!(turn.response, ModelResponse::Final("answer".into()));
    assert_eq!(turn.usage, Some(TokenUsage::new(3, 1)));
    assert_eq!(turn.replay_data, Some(json!({"trace": 7})));
}

#[test]
fn database_alone_restores_large_events_in_order_with_provider_replay_data() {
    let state = tempfile::tempdir().unwrap();
    let call = ToolCall::new("call-1", "lookup", json!({"id": 3}));
    let mut turn = ModelTurn::new(
        ModelResponse::from(call.clone()),
        Some(TokenUsage::new(4, 2)),
    );
    turn.replay_data = Some(json!({"opaque": ["provider data"]}));
    let events = [
        RunEvent::RunStarted("hello".into()),
        RunEvent::ModelCallRequested,
        RunEvent::ModelCallCompleted(turn),
        RunEvent::ToolCallPrepared {
            call,
            recovery: ToolRecovery::RetryAfterCrash,
            tool_call_key: "saved-key".into(),
        },
        RunEvent::ToolCallCompleted(ToolResult::new(
            "call-1",
            json!({"report": "x".repeat(32768)}),
        )),
        RunEvent::ModelCallRequested,
        RunEvent::ModelCallCompleted(ModelTurn::new(ModelResponse::Final("42".into()), None)),
        RunEvent::RunFinished("42".into()),
    ];
    let model_event = serde_json::to_value(&events[2]).unwrap();
    assert_eq!(
        model_event["data"]["context"],
        json!({"opaque": ["provider data"]})
    );
    let prepared_event = serde_json::to_value(&events[3]).unwrap();
    assert_eq!(prepared_event["kind"], "tool_call_started");
    assert_eq!(prepared_event["data"]["idempotency_key"], "saved-key");
    {
        let mut store = WorkspaceStore::open(state.path()).unwrap();
        let mut journal = store.open_journal(CHAT, "run").unwrap();
        assert_eq!(journal.append(0, &events[..4]).unwrap(), 4);
        assert_eq!(journal.append(4, &events[4..]).unwrap(), 8);
    }
    // The last connection has closed. Restore only the database in an empty directory.
    let restored = tempfile::tempdir().unwrap();
    std::fs::copy(
        state.path().join("wakefold.sqlite3"),
        restored.path().join("wakefold.sqlite3"),
    )
    .unwrap();
    let mut store = WorkspaceStore::open(restored.path()).unwrap();
    let journal = store.open_journal(CHAT, "run").unwrap();
    let entries = journal.load_after(0).unwrap();
    assert_eq!(entries.len(), events.len());
    for (index, (entry, expected)) in entries.iter().zip(&events).enumerate() {
        assert_eq!(entry.sequence, index as u64 + 1);
        assert_eq!(&entry.event, expected);
    }
    assert_eq!(journal.load_after(4).unwrap(), entries[4..]);
    assert!(journal.load_after(8).unwrap().is_empty());
    for (chat, run) in [(wakefold::ChatId::from_u128(2), "run"), (CHAT, "other")] {
        assert!(
            store
                .open_journal(chat, run)
                .unwrap()
                .load_after(0)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn events_after_a_terminal_event_reject_the_entire_batch() {
    for terminal in [
        RunEvent::RunFinished("done".into()),
        RunEvent::RunFailed("failed".into()),
        RunEvent::RunStopped,
    ] {
        let state = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(state.path()).unwrap();
        let mut journal = store.open_journal(CHAT, "run").unwrap();
        journal
            .append(0, &[RunEvent::RunStarted("hello".into())])
            .unwrap();
        let before = journal.load_after(0).unwrap();
        let run = before[0].run_id;

        let batch = [
            RunEvent::ModelCallRequested,
            terminal,
            RunEvent::ModelCallRequested,
        ];
        assert!(matches!(
            journal.append(1, &batch),
            Err(JournalError::RunEnded { run_id }) if run_id == run
        ));
        assert_eq!(journal.load_after(0).unwrap(), before);
        assert_eq!(journal.append(1, &batch[..2]).unwrap(), 3);
        assert_eq!(journal.append(3, &[]).unwrap(), 3);
        assert!(matches!(
            journal.append(3, &[RunEvent::ModelCallRequested]),
            Err(JournalError::RunEnded { run_id }) if run_id == run
        ));
        let page = store
            .run_event_page(run, 0, std::num::NonZeroUsize::MAX)
            .unwrap()
            .unwrap();
        assert!(page.complete);
    }
}

#[test]
fn concurrent_writers_at_the_same_sequence_commit_only_one_batch() {
    let state = tempfile::tempdir().unwrap();
    let start = Barrier::new(2);
    let writer = |prompt: &str| {
        let mut store = WorkspaceStore::open(state.path()).unwrap();
        let mut journal = store.open_journal(CHAT, "run").unwrap();
        start.wait();
        journal.append(
            0,
            &[
                RunEvent::RunStarted(prompt.into()),
                RunEvent::ModelCallRequested,
            ],
        )
    };
    let (a, b) = thread::scope(|scope| {
        let worker = scope.spawn(|| writer("first"));
        let b = writer("second");
        (worker.join().unwrap(), b)
    });
    let (winner, loser, prompt) = if a.is_ok() {
        (a, b, "first")
    } else {
        (b, a, "second")
    };
    assert_eq!(winner.unwrap(), 2);
    assert!(matches!(
        loser,
        Err(JournalError::SequenceMismatch {
            expected: 0,
            actual: 2
        })
    ));
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let mut journal = store.open_journal(CHAT, "run").unwrap();
    let entries = journal.load_after(0).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].event, RunEvent::RunStarted(prompt.into()));
    assert_eq!(
        journal
            .append(2, &[RunEvent::RunFinished("done".into())])
            .unwrap(),
        3
    );
}

#[test]
fn interrupted_batch_rolls_back_all_its_entries() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let mut journal = store.open_journal(CHAT, "run").unwrap();
    let db = rusqlite::Connection::open(state.path().join("wakefold.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_insert BEFORE INSERT ON run_events
        WHEN NEW.sequence = 2 BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;",
    )
    .unwrap();
    let batch = [
        RunEvent::RunStarted("hello".into()),
        RunEvent::ModelCallRequested,
    ];
    assert!(matches!(
        journal.append(0, &batch),
        Err(JournalError::Database(_))
    ));
    assert!(journal.load_after(0).unwrap().is_empty());
    db.execute_batch("DROP TRIGGER fail_insert").unwrap();
    assert_eq!(journal.append(0, &batch).unwrap(), 2);
}

#[test]
fn fresh_schema_reopens_reserved_workspaces() {
    let state = tempfile::tempdir().unwrap();
    let run = WorkspaceStore::open(state.path())
        .unwrap()
        .open_run_workspace(CHAT, "job")
        .unwrap();
    let file = run.chat_root().join("note");
    std::fs::write(&file, "existing data").unwrap();
    let db = rusqlite::Connection::open(state.path().join("wakefold.sqlite3")).unwrap();
    let mut stmt = db
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .unwrap();
    let tables = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        tables,
        [
            "agent_runs",
            "agent_sessions",
            "artifact_revisions",
            "artifacts",
            "deleted_chats",
            "mailbox_messages",
            "run_events"
        ]
    );
    let status = || {
        db.query_row(
            "SELECT status FROM agent_runs WHERE agent_id=?1",
            [run.agent_id()],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(status(), "reserved");
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    assert_eq!(store.open_run_workspace(CHAT, "job").unwrap(), run);
    let mut journal = store.open_journal(CHAT, "job").unwrap();
    assert!(journal.load_after(0).unwrap().is_empty());
    journal
        .append(0, &[RunEvent::RunStarted("resume".into())])
        .unwrap();
    assert_eq!(status(), "runnable");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "existing data");
}

#[test]
fn opening_an_old_database_requires_a_fresh_directory() {
    let state = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(state.path().join("wakefold.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE workspace_runs(agent_id INTEGER PRIMARY KEY); INSERT INTO workspace_runs VALUES(1)").unwrap();
    assert!(matches!(
        WorkspaceStore::open(state.path()),
        Err(wakefold::WorkspaceError::IncompatibleDatabase(_))
    ));
    assert_eq!(
        db.query_row("SELECT agent_id FROM workspace_runs", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn written_chat_titles_replace_the_first_request_and_survive_a_v2_upgrade() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    store.open_run_workspace(CHAT, "job").unwrap();
    store
        .open_journal(CHAT, "job")
        .unwrap()
        .append(0, &[RunEvent::RunStarted("genearate a report".into())])
        .unwrap();
    drop(store);
    // A chat root in a database written before titles existed.
    let db = rusqlite::Connection::open(state.path().join("wakefold.sqlite3")).unwrap();
    restore_schema_before_conversation_deletion(&db);
    db.execute_batch(
        "UPDATE agent_sessions SET is_chat_root=1;
         ALTER TABLE agent_sessions DROP COLUMN title;
         ALTER TABLE agent_runs DROP COLUMN prompt_deleted;
         ALTER TABLE agent_runs DROP COLUMN reply_deleted;
         PRAGMA user_version = 2",
    )
    .unwrap();
    drop(db);

    let store = WorkspaceStore::open(state.path()).unwrap();
    let limit = std::num::NonZeroUsize::new(10).unwrap();
    let titles = |store: &WorkspaceStore| {
        store
            .saved_chats(None, limit)
            .unwrap()
            .into_iter()
            .map(|c| c.title)
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&store), [Some("genearate a report".to_owned())]);
    assert_eq!(
        store.untitled_chats(limit).unwrap(),
        [wakefold::UntitledChat {
            chat_id: CHAT,
            request: "genearate a report".into()
        }]
    );
    store.set_chat_title(CHAT, "Generate a report").unwrap();
    assert_eq!(titles(&store), [Some("Generate a report".to_owned())]);
    assert!(store.untitled_chats(limit).unwrap().is_empty());
}

fn restore_schema_before_conversation_deletion(db: &rusqlite::Connection) {
    db.execute_batch(
        "DROP INDEX paused_runs;
         ALTER TABLE agent_runs DROP COLUMN paused;
         ALTER TABLE agent_runs DROP COLUMN model_override;
         DROP TRIGGER run_events_no_delete;
         DROP TABLE deleted_chats;
         CREATE TRIGGER run_events_no_delete BEFORE DELETE ON run_events
             BEGIN SELECT RAISE(ABORT, 'run events are append-only'); END;
         PRAGMA user_version = 4",
    )
    .unwrap();
}

#[test]
fn deleting_a_saved_chat_retires_its_identity_after_a_v4_upgrade() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let settings = serde_json::from_value(json!({
        "model": "scripted",
        "max_model_turns": 5,
        "token_budget": 100
    }))
    .unwrap();
    let other = store.create_chat().unwrap();
    let (agent, run) = store
        .queue_chat_turn(CHAT, "first", "First request", &settings, None)
        .unwrap();
    store
        .open_journal(CHAT, "first")
        .unwrap()
        .append(2, &[RunEvent::RunFinished("First reply".into())])
        .unwrap();
    let folder = state.path().join("workspaces").join(CHAT.to_string());
    std::fs::write(folder.join("note"), "keep this file").unwrap();
    drop(store);

    let db = rusqlite::Connection::open(state.path().join("wakefold.sqlite3")).unwrap();
    restore_schema_before_conversation_deletion(&db);
    db.execute(
        "UPDATE agent_runs SET prompt_deleted=1 WHERE run_id=?1",
        [run],
    )
    .unwrap();
    drop(db);

    let mut store = WorkspaceStore::open(state.path()).unwrap();
    assert_eq!(store.chat_runs(CHAT).unwrap()[0]["prompt_deleted"], true);
    store.delete_chat(CHAT).unwrap();
    drop(store);

    let mut store = WorkspaceStore::open(state.path()).unwrap();
    store.delete_chat(CHAT).unwrap();
    let limit = std::num::NonZeroUsize::MIN;
    assert_eq!(store.saved_chats(None, limit).unwrap()[0].chat_id, other);
    assert!(store.chat_history(CHAT, 0, limit).unwrap().is_none());
    assert!(store.run_event_page(run, 0, limit).unwrap().is_none());
    assert!(matches!(
        store.open_journal(CHAT, "first"),
        Err(wakefold::WorkspaceError::ChatDeleted)
    ));
    assert!(matches!(
        store.queue_chat_turn(CHAT, "first", "First request", &settings, None),
        Err(wakefold::QueueRunError::Deleted)
    ));
    let (next, _) = store
        .queue_chat_turn(
            store.create_chat().unwrap(),
            "first",
            "New request",
            &settings,
            None,
        )
        .unwrap();
    assert!(next > agent);
    assert_eq!(
        std::fs::read_to_string(folder.join("note")).unwrap(),
        "keep this file"
    );
}
