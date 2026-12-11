use std::process::Command;

use wakefold::ChatId;

use super::*;

const COUNT: u128 = 16;
const CHILD_STATE: &str = "WAKEFOLD_DELIVERY_TEST_STATE";

fn delivery(chat: u128) -> JsonValue {
    if chat.is_multiple_of(2) {
        json!({"chat":chat as u64, "body":"result".repeat(4096)})
    } else {
        json!(chat as u64)
    }
}

fn drive(store: &mut WorkspaceStore, chat: u128, provider: &dyn Provider) -> RunOutcome {
    let tool = ExternalWait(WaitOn::Webhook);
    let mut journal = store
        .open_journal(ChatId::from_u128(chat), "group")
        .unwrap();
    block_on(journal.run_until_blocked(
        PROMPT,
        provider,
        &[Skill::new("test", "Test waits", &[&tool])],
        RunOptions::new(4),
    ))
    .unwrap()
}

#[test]
fn acknowledged_results_survive_process_exit_and_redelivery() {
    if let Some(path) = std::env::var_os(CHILD_STATE) {
        let mut store = WorkspaceStore::open(&path).unwrap();
        for chat in 1..=COUNT {
            let wait = suspended(drive(&mut store, chat, &NoModel));
            assert!(
                store
                    .resolve_wait(&wait.id, WakeEvent::Webhook(delivery(chat)))
                    .unwrap()
            );
        }
        // Exit before SQLite's final close.
        std::process::exit(73);
    }

    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(dir.path()).unwrap();
    let waiting = Workflow {
        tool: "test.wait",
        result: None,
    };
    let waits: Vec<_> = (1..=COUNT)
        .map(|chat| suspended(drive(&mut store, chat, &waiting)))
        .collect();
    drop(store);

    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "delivery::acknowledged_results_survive_process_exit_and_redelivery",
        ])
        .env(CHILD_STATE, dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));

    let mut writer = WorkspaceStore::open(dir.path()).unwrap();
    for wait in waits {
        assert!(
            !writer
                .resolve_wait(&wait.id, WakeEvent::Webhook(json!("late retry")))
                .unwrap()
        );
    }
    drop(writer);

    // A fresh scheduler must discover every committed result on its startup scan.
    let providers: Vec<_> = (1..=COUNT)
        .map(|chat| Workflow {
            tool: "test.wait",
            result: Some(delivery(chat)),
        })
        .collect();
    let tool = ExternalWait(WaitOn::Webhook);
    let tools: [&dyn Tool; 1] = [&tool];
    let skills = [Skill::new("test", "Test waits", &tools)];
    let stop = CancellationToken::new();
    let mut finished = std::collections::HashSet::new();
    let scheduler = WorkspaceStore::open(dir.path()).unwrap().run_scheduler(
        ONE,
        &stop,
        |run| {
            ScheduledRunConfig::new(
                &providers[run.chat_id.as_u128() as usize - 1],
                &skills,
                RunOptions::new(4),
            )
        },
        |run, outcome| {
            assert!(matches!(outcome, RunOutcome::Finished(report) if report.answer == "done"));
            assert!(finished.insert(run.chat_id));
            if finished.len() == providers.len() {
                stop.cancel();
            }
        },
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), scheduler)
            .await
            .unwrap()
            .unwrap()
    });

    let mut store = WorkspaceStore::open(dir.path()).unwrap();
    for chat in 1..=COUNT {
        let events = store
            .open_journal(ChatId::from_u128(chat), "group")
            .unwrap()
            .load_after(0)
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|entry| matches!(entry.event, RunEvent::Woken { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|entry| matches!(entry.event, RunEvent::RunFinished(_)))
                .count(),
            1
        );
    }
}

struct PendingModel;

#[async_trait]
impl Provider for PendingModel {
    async fn complete_response(&self, _: ModelRequest<'_>) -> Result<ModelResponse, ProviderError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn scheduler_polls_for_results_committed_in_another_process() {
    const EXTERNAL_STATE: &str = "WAKEFOLD_EXTERNAL_RESULT_TEST_STATE";
    const EXTERNAL_WAIT: &str = "WAKEFOLD_EXTERNAL_RESULT_TEST_WAIT";
    if let Some(path) = std::env::var_os(EXTERNAL_STATE) {
        let mut writer = WorkspaceStore::open(path).unwrap();
        let wait_id = std::env::var(EXTERNAL_WAIT).unwrap();
        assert!(
            writer
                .resolve_wait(&wait_id, WakeEvent::Webhook(json!(2)))
                .unwrap()
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(dir.path()).unwrap();
    let waiting = Workflow {
        tool: "test.wait",
        result: None,
    };
    let first = suspended(drive(&mut store, 1, &waiting));
    let second = suspended(drive(&mut store, 2, &waiting));
    assert!(
        store
            .resolve_wait(&first.id, WakeEvent::Webhook(json!(1)))
            .unwrap()
    );

    let resumed = Workflow {
        tool: "test.wait",
        result: Some(json!(2)),
    };
    let tool = ExternalWait(WaitOn::Webhook);
    let tools: [&dyn Tool; 1] = [&tool];
    let skills = [Skill::new("test", "Test waits", &tools)];
    let stop = CancellationToken::new();
    let scheduler = store.run_scheduler(
        NonZeroUsize::new(2).unwrap(),
        &stop,
        |run| {
            let provider: &dyn Provider = if run.chat_id == ChatId::from_u128(1) {
                // This schedule read saw only the first run. Its model stays
                // pending so only a subsequent database poll can discover run 2.
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "delivery::scheduler_polls_for_results_committed_in_another_process",
                    ])
                    .env(EXTERNAL_STATE, dir.path())
                    .env(EXTERNAL_WAIT, &second.id)
                    .status()
                    .unwrap();
                assert!(status.success());
                &PendingModel
            } else {
                &resumed
            };
            ScheduledRunConfig::new(provider, &skills, RunOptions::new(4))
        },
        |run, outcome| {
            assert_eq!(run.chat_id, ChatId::from_u128(2));
            assert!(matches!(outcome, RunOutcome::Finished(report) if report.answer == "done"));
            stop.cancel();
        },
    );
    tokio::time::timeout(Duration::from_secs(15), scheduler)
        .await
        .unwrap()
        .unwrap();
}
