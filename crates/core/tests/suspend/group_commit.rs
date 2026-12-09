use std::process::Command;

use futures_util::future::join_all;
use wakefold::{ChatId, WaitResolver};

use super::*;

const COUNT: u128 = 16;
const CHILD_STATE: &str = "WAKEFOLD_GROUP_COMMIT_TEST_STATE";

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
        let writer = WaitResolver::new(WorkspaceStore::open(&path).unwrap()).unwrap();
        let deliveries = (1..=COUNT).map(|chat| {
            let wait = suspended(drive(&mut store, chat, &NoModel));
            writer.resolve(wait.id, WakeEvent::Webhook(json!(chat as u64)))
        });
        let receipts = block_on(join_all(deliveries));
        assert!(receipts.into_iter().all(|receipt| receipt.unwrap()));
        // Skip Rust destructors, including the writer join and SQLite's last close.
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
            "group_commit::acknowledged_results_survive_process_exit_and_redelivery",
        ])
        .env(CHILD_STATE, dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));

    let mut store = WorkspaceStore::open(dir.path()).unwrap();
    let writer = WaitResolver::new(WorkspaceStore::open(dir.path()).unwrap()).unwrap();
    for (chat, wait) in (1..=COUNT).zip(waits) {
        assert!(
            !block_on(writer.resolve(wait.id, WakeEvent::Webhook(json!("late retry")))).unwrap()
        );
        let resumed = Workflow {
            tool: "test.wait",
            result: Some(json!(chat as u64)),
        };
        assert!(
            matches!(drive(&mut store, chat, &resumed), RunOutcome::Finished(report) if report.answer == "done")
        );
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
