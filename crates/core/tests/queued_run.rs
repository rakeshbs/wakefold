use std::num::NonZeroUsize;

use futures_executor::block_on;
use wakefold::{
    CancellationToken, JournalReplay, QueueRunError, RunEvent, SchedulerError, WorkspaceStore,
};

const CHAT: wakefold::ChatId = wakefold::ChatId::from_u128(1);

fn settings() -> wakefold::AgentSettings {
    serde_json::from_value(
        serde_json::json!({"model":"scripted","max_model_turns":12,"token_budget":200}),
    )
    .unwrap()
}

#[test]
fn journal_replay_keeps_a_snapshot_while_the_run_advances() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let (_, run_id) = store
        .queue_chat_turn(CHAT, "job", "Inspect an order.", &settings(), None)
        .unwrap();
    let replay = JournalReplay::open(state.path()).unwrap();
    let first = replay
        .run_event_page(run_id, 0, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert_eq!(first.entries.len(), 1);
    assert!(!first.complete);

    assert!(
        store
            .open_journal(CHAT, "job")
            .unwrap()
            .record_failure("stopped".into())
            .unwrap()
    );
    let old = replay
        .run_event_page(run_id, 2, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert!(old.entries.is_empty());
    assert!(!old.complete);
    let fresh = JournalReplay::open(state.path())
        .unwrap()
        .run_event_page(run_id, 2, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert!(fresh.complete);
    assert!(matches!(&fresh.entries[0].event, RunEvent::RunFailed(error) if error == "stopped"));
}

#[test]
fn queued_run_retains_its_identity_and_terminal_failure_after_reopening() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let (agent_id, run_id) = store
        .queue_chat_turn(CHAT, "job", "Review this order.", &settings(), None)
        .unwrap();
    assert_eq!(
        store
            .queue_chat_turn(CHAT, "job", "Review this order.", &settings(), None)
            .unwrap(),
        (agent_id, run_id)
    );
    assert!(matches!(
        store.queue_root(
            CHAT,
            "job",
            "Review this order.",
            &settings(),
            Some(chrono_tz::Asia::Kolkata)
        ),
        Err(QueueRunError::Conflict)
    ));
    assert!(matches!(
        store.queue_root(CHAT, "job", "Another prompt", &settings(), None),
        Err(QueueRunError::Conflict)
    ));
    drop(store);

    let result = block_on(
        WorkspaceStore::open(state.path())
            .unwrap()
            .run_scheduler_with_agent_lookup(
                NonZeroUsize::MIN,
                &CancellationToken::new(),
                |_| None,
                |_, _| panic!("the agent configuration is missing"),
            ),
    );
    let Err(SchedulerError::MissingAgent(run)) = result else {
        panic!("unexpected result {result:?}")
    };
    assert_eq!(run.agent_id, agent_id);
    assert_eq!(run.run_id, run_id);
    assert_eq!(run.settings.as_deref(), Some(&settings()));

    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let mut journal = store.open_journal(run.chat_id, &run.run_key).unwrap();
    assert!(journal.record_failure("agent removed".into()).unwrap());
    assert!(!journal.record_failure("duplicate failure".into()).unwrap());
    drop(store);

    let store = WorkspaceStore::open(state.path()).unwrap();
    let first = store
        .run_event_page(run_id, 0, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert!(!first.complete, "one event remains beyond this page");
    assert!(
        matches!(&first.entries[0].event, RunEvent::RunStarted(prompt) if prompt == "Review this order.")
    );
    let second = store
        .run_event_page(run_id, 2, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert!(second.complete);
    assert!(
        matches!(&second.entries[0].event, RunEvent::RunFailed(error) if error == "agent removed")
    );
    let done = store
        .run_event_page(run_id, second.entries[0].sequence, NonZeroUsize::MIN)
        .unwrap()
        .unwrap();
    assert!(done.complete && done.entries.is_empty());
}

#[test]
fn typed_run_summaries_preserve_the_chat_history_json() {
    use serde_json::json;
    use wakefold::{
        ModelResponse, ModelTurn, RunId, RunStatus, ToolCall, ToolRecovery, ToolResult,
    };

    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let (agent, run) = store
        .queue_chat_turn(CHAT, "root", "delegate", &settings(), None)
        .unwrap();
    let call = ToolCall::new(
        "child",
        "call_tool",
        json!({"name":"agents.spawn","arguments":{"task":"check"}}),
    );
    store
        .open_journal(CHAT, "root")
        .unwrap()
        .append(
            2,
            &[
                RunEvent::ModelCallRequested,
                RunEvent::ModelCallCompleted(ModelTurn::new(
                    ModelResponse::ToolCalls {
                        text: Some("Delegating.".into()),
                        calls: vec![call.clone()],
                    },
                    None,
                )),
                RunEvent::ToolCallPrepared {
                    call,
                    recovery: ToolRecovery::RetryAfterCrash,
                    tool_call_key: "stable".into(),
                },
                RunEvent::ToolCallCompleted(ToolResult::new("child", json!({"run_id":42}))),
                RunEvent::ModelCallRequested,
                RunEvent::ModelCallCompleted(ModelTurn::new(
                    ModelResponse::Final("done".into()),
                    None,
                )),
                RunEvent::RunFinished("done".into()),
            ],
        )
        .unwrap();
    let summaries = store.chat_run_summaries(CHAT).unwrap();
    let [summary] = summaries.as_slice() else {
        panic!("expected the root turn")
    };
    assert_eq!(summary.status, RunStatus::Completed);
    assert_eq!(summary.run_id, run);
    assert_eq!(summary.activity[1].tool(), Some("agents.spawn"));
    assert_eq!(summary.activity[2].child_run(), Some(RunId::from(42)));
    let expected = json!({
        "agent_id":agent, "run_id":run, "parent_agent_id":null, "spawned_by_run_id":null,
        "run_key":"root", "status":"completed", "can_pause":false, "task":"delegate",
        "latest_event":"run_finished", "outcome":"done", "prompt_deleted":false,"reply_deleted":false,
        "activity":[
            {"sequence":4,"text":"Delegating.","tool":null,"child_run":null},
            {"sequence":5,"text":null,"tool":"agents.spawn","child_run":null},
            {"sequence":6,"text":null,"tool":null,"child_run":42}
        ],
        "latest_sequence":9,"model":"scripted"
    });
    assert_eq!(serde_json::to_value(summary).unwrap(), expected);
    assert_eq!(store.chat_runs(CHAT).unwrap(), [expected]);
}

#[test]
fn run_history_accepts_untyped_tool_fields_from_journals() {
    use serde_json::json;
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    store
        .queue_chat_turn(CHAT, "root", "inspect", &settings(), None)
        .unwrap();
    store
        .open_journal(CHAT, "root")
        .unwrap()
        .append(
            2,
            &[
                RunEvent::ToolCallPrepared {
                    call: wakefold::ToolCall::new(
                        "lookup",
                        "call_tool",
                        json!({"name":123, "arguments":{}}),
                    ),
                    recovery: wakefold::ToolRecovery::StopAfterCrash,
                    tool_call_key: "old".into(),
                },
                RunEvent::ToolCallCompleted(wakefold::ToolResult::new(
                    "lookup",
                    json!({"run_id": u64::MAX}),
                )),
            ],
        )
        .unwrap();
    let runs = store.chat_run_summaries(CHAT).unwrap();
    assert_eq!(runs[0].activity[0].tool(), None);
    assert_eq!(runs[0].activity[1].child_run(), None);
    let old = store.chat_runs(CHAT).unwrap();
    assert_eq!(old[0]["activity"][0]["tool"], 123);
    assert!(old[0]["activity"][1]["child_run"].is_number());
}
