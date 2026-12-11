use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::json;
use wakefold::{
    ChatId, JournalError, JournalReplay, ModelResponse, ModelTurn, RunEvent, ToolCall,
    ToolRecovery, ToolResult, WorkspaceStore,
};

const CHAT: ChatId = ChatId::from_u128(1);
const ALL: NonZeroUsize = NonZeroUsize::MAX;

fn bodies(state: &Path) -> Vec<PathBuf> {
    fs::read_dir(state.join("conversation-files"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect()
}

fn settings() -> wakefold::AgentSettings {
    serde_json::from_value(json!({"model":"test","max_model_turns":4,"token_budget":100})).unwrap()
}

#[test]
fn hybrid_history_preserves_replay_activity_and_request_identity() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let prompt = "输入👋".repeat(5000);
    let (agent, run) = store
        .queue_chat_turn(CHAT, "large", &prompt, &settings(), None)
        .unwrap();
    let progress = "looking up ".repeat(2000);
    let call = ToolCall::new(
        "lookup",
        "call_tool",
        json!({"tool_name":"test.search","arguments":{"q":prompt}}),
    );
    let mut turn = ModelTurn::new(ModelResponse::from(call.clone()), None);
    turn.progress = Some(progress.clone());
    turn.replay_data = Some(json!({"file": "opaque", "secret": "x".repeat(20000)}));
    let answer = "the result ".repeat(3000);
    let events = [
        RunEvent::ModelCallRequested,
        RunEvent::ModelCallCompleted(turn),
        RunEvent::ToolCallPrepared {
            call,
            recovery: ToolRecovery::RetryAfterCrash,
            tool_call_key: "lookup-key".into(),
        },
        RunEvent::ToolCallCompleted(ToolResult::new(
            "lookup",
            json!({"run_id":9,"value":answer}),
        )),
        RunEvent::ModelCallRequested,
        RunEvent::ModelCallCompleted(ModelTurn::new(ModelResponse::Final(answer.clone()), None)),
        RunEvent::RunFinished(answer.clone()),
    ];
    let mut journal = store.open_journal(CHAT, "large").unwrap();
    journal.append(2, &events).unwrap();
    drop(store);

    let db = Connection::open(state.join("wakefold.sqlite3")).unwrap();
    let (external, largest): (usize, usize) = db.query_row(
        "SELECT count(json_extract(event_json,'$.file')), max(length(event_json)) FROM run_events",
        [], |row| Ok((row.get(0)?, row.get(1)?))
    ).unwrap();
    assert_eq!(external, 6);
    assert!(largest < 16384);
    assert_eq!(bodies(state).len(), external);
    let mut store = WorkspaceStore::open(state).unwrap();
    assert_eq!(
        store
            .queue_chat_turn(CHAT, "large", &prompt, &settings(), None)
            .unwrap(),
        (agent, run)
    );
    assert_eq!(
        store.saved_chats(None, NonZeroUsize::MIN).unwrap()[0].title,
        Some(prompt.chars().take(96).collect())
    );
    assert_eq!(
        store.untitled_chats(NonZeroUsize::MIN).unwrap()[0].request,
        prompt
    );
    let runs = store.chat_runs(CHAT).unwrap();
    assert_eq!(runs[0]["task"], prompt);
    assert_eq!(runs[0]["outcome"], answer);
    let activity = &runs[0]["activity"];
    assert_eq!(activity[0]["text"], progress);
    assert!(activity[0].get("progress_file").is_none());
    assert_eq!(activity[1]["tool"], "test.search");
    assert_eq!(activity[2]["child_run"], 9);
    let replay = JournalReplay::open(state).unwrap();
    let page = replay.run_event_page(run, 2, ALL).unwrap().unwrap();
    assert!(page.complete);
    assert_eq!(page.entries, replay.agent_events(agent, 2, ALL).unwrap());
    assert_eq!(
        page.entries,
        store.chat_history(CHAT, 2, ALL).unwrap().unwrap()
    );
    assert!(
        page.entries
            .iter()
            .map(|entry| &entry.event)
            .eq(events.iter())
    );
}

#[test]
fn an_aborted_insert_leaves_no_visible_state_and_retry_can_save_different_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let mut journal = store.open_journal(CHAT, "turn").unwrap();
    let db = Connection::open(state.join("wakefold.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_file BEFORE INSERT ON run_events
        WHEN json_extract(NEW.event_json,'$.file') IS NOT NULL
        BEGIN SELECT RAISE(ABORT, 'after file publication'); END;",
    )
    .unwrap();
    let event = RunEvent::RunStarted("old".repeat(10000));
    assert!(matches!(
        journal.append(0, &[event]),
        Err(JournalError::Database(_))
    ));
    assert!(journal.load_after(0).unwrap().is_empty());
    let orphan = bodies(state).pop().unwrap();
    db.execute_batch("DROP TRIGGER fail_file").unwrap();
    let saved = RunEvent::RunStarted("new".repeat(10000));
    journal.append(0, std::slice::from_ref(&saved)).unwrap();
    drop(store);
    let mut store = WorkspaceStore::open(state).unwrap();
    assert!(!orphan.exists());
    assert_eq!(bodies(state).len(), 1);
    assert_eq!(
        store
            .open_journal(CHAT, "turn")
            .unwrap()
            .load_after(0)
            .unwrap()[0]
            .event,
        saved
    );
}

#[test]
fn replay_keeps_deleted_bodies_alive_and_shared_content_survives_collection() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let other = ChatId::from_u128(2);
    let reply = "identical response".repeat(2000);
    let mut ids = Vec::new();
    for chat in [CHAT, other] {
        let (_, run) = store
            .queue_chat_turn(
                chat,
                "turn",
                &chat.to_string().repeat(800),
                &settings(),
                None,
            )
            .unwrap();
        store
            .open_journal(chat, "turn")
            .unwrap()
            .append(2, &[RunEvent::RunFinished(reply.clone())])
            .unwrap();
        ids.push(run);
    }
    assert_eq!(bodies(state).len(), 3);
    let replay = JournalReplay::open(state).unwrap();
    replay
        .run_event_page(ids[0], 0, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    store.delete_chat(CHAT).unwrap();
    drop(store);
    drop(WorkspaceStore::open(state).unwrap());
    assert_eq!(bodies(state).len(), 3);
    assert!(
        replay
            .run_event_page(ids[0], 0, ALL)
            .unwrap()
            .unwrap()
            .complete
    );
    drop(replay);
    let store = WorkspaceStore::open(state).unwrap();
    assert_eq!(bodies(state).len(), 2);
    assert_eq!(store.chat_runs(other).unwrap()[0]["outcome"], reply);
}

#[test]
fn missing_or_damaged_content_never_becomes_an_empty_event() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let mut journal = store.open_journal(CHAT, "turn").unwrap();
    journal
        .append(0, &[RunEvent::RunStarted("data".repeat(5000))])
        .unwrap();
    let path = bodies(state).pop().unwrap();
    fs::write(&path, br#"{"kind":"run_started","data":"different"}"#).unwrap();
    assert!(matches!(
        journal.load_after(0),
        Err(JournalError::InvalidPayload)
    ));
    fs::remove_file(path).unwrap();
    assert!(matches!(
        journal.load_after(0),
        Err(JournalError::PayloadIo(_))
    ));
}

#[test]
fn a_failed_file_write_rolls_back_the_wait_and_allows_redelivery() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let mut journal = store.open_journal(CHAT, "turn").unwrap();
    let wait = serde_json::from_value(
        json!({"kind":"wait_started","data":{"id":"result","on":"Webhook"}}),
    )
    .unwrap();
    journal
        .append(0, &[RunEvent::RunStarted("test".into()), wait])
        .unwrap();
    let blocked = state.join("conversation-files");
    fs::write(&blocked, "occupied").unwrap();
    let wake = wakefold::WakeEvent::Webhook(json!({"file":"nested", "data":"x".repeat(20000)}));
    assert!(matches!(
        store.resolve_wait("result", wake.clone()),
        Err(JournalError::PayloadIo(_))
    ));
    fs::remove_file(blocked).unwrap();
    assert!(store.resolve_wait("result", wake.clone()).unwrap());
    drop(store);
    let mut store = WorkspaceStore::open(state).unwrap();
    assert!(!store.resolve_wait("result", wake).unwrap());
    let entries = store
        .open_journal(CHAT, "turn")
        .unwrap()
        .load_after(2)
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert!(
        matches!(&entries[0].event, RunEvent::Woken { payload, .. } if payload["file"] == "nested")
    );
}

#[test]
fn upgrades_inline_history_without_rewriting_events_then_appends_external_content() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut store = WorkspaceStore::open(state).unwrap();
    let (_, run) = store
        .queue_chat_turn(CHAT, "turn", "legacy", &settings(), None)
        .unwrap();
    drop(store);
    let db = Connection::open(state.join("wakefold.sqlite3")).unwrap();
    db.execute_batch(
        "DROP INDEX conversation_files; DROP INDEX paused_runs; PRAGMA user_version=7;",
    )
    .unwrap();
    fs::remove_file(state.join("conversation.lock")).unwrap();
    let legacy = JournalReplay::open(state).unwrap();
    let original = legacy.run_event_page(run, 0, ALL).unwrap().unwrap();
    let mut store = WorkspaceStore::open(state).unwrap();
    assert_eq!(
        original,
        store.run_event_page(run, 0, ALL).unwrap().unwrap()
    );
    let reply = RunEvent::RunFinished("answer".repeat(4096));
    store
        .open_journal(CHAT, "turn")
        .unwrap()
        .append(2, std::slice::from_ref(&reply))
        .unwrap();
    drop(store);
    assert_eq!(
        legacy.run_event_page(run, 0, ALL).unwrap().unwrap(),
        original
    );
    let live = WorkspaceStore::open_read_only(state).unwrap();
    let page = live.run_event_page(run, 0, ALL).unwrap().unwrap();
    assert!(page.complete);
    assert_eq!(page.entries[..2], original.entries);
    assert_eq!(page.entries[2].event, reply);
    assert_eq!(bodies(state).len(), 1);
}

#[cfg(unix)]
#[test]
fn collection_rejects_a_symlinked_body_directory() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let fixture = other.path().join(".wakefold-pending-test");
    fs::write(&fixture, "unrelated").unwrap();
    std::os::unix::fs::symlink(other.path(), dir.path().join("conversation-files")).unwrap();
    assert!(WorkspaceStore::open(dir.path()).is_err());
    assert_eq!(fs::read_to_string(fixture).unwrap(), "unrelated");
}
