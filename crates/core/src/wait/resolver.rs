//! Asynchronous ingress for durable wake events.

use std::sync::Arc;
use std::thread;

use tokio::sync::{mpsc, oneshot};

use crate::{JournalError, WakeEvent, WorkspaceStore};

/// A failure to acknowledge a delivered event. The sender can retry the wait ID.
#[derive(Debug, thiserror::Error)]
pub enum WaitDeliveryError {
    /// The writer stopped before returning a durable outcome.
    #[error("wait writer stopped")]
    Stopped,
    /// The journal could not commit the delivery.
    #[error(transparent)]
    Journal(#[from] Arc<JournalError>),
}

const MAX_BATCH: usize = 16;

struct Delivery {
    id: String,
    event: WakeEvent,
    reply: oneshot::Sender<Result<bool, WaitDeliveryError>>,
}

/// Async handle for independent senders delivering results to one workspace.
///
/// Clone the handle to share a bounded queue and a single SQLite writer. The
/// writer commits up to 16 queued deliveries together and never waits to fill a batch.
#[derive(Clone)]
pub struct WaitResolver {
    // Close the final sender before joining the thread that drains its queue.
    sender: mpsc::Sender<Delivery>,
    _worker: Arc<WriterThread>,
}

struct WriterThread(Option<thread::JoinHandle<()>>);

impl Drop for WriterThread {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

impl WaitResolver {
    /// Start the writer on its own thread using the supplied store connection.
    /// Dropping the final handle waits for the writer to drain the queue and close its store.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the thread cannot start.
    pub fn new(store: WorkspaceStore) -> std::io::Result<Self> {
        let (sender, incoming) = mpsc::channel::<Delivery>(256);
        let worker = thread::Builder::new()
            .name("wakefold-wait-writer".into())
            .spawn(move || write_deliveries(store, incoming))?;
        Ok(Self {
            sender,
            _worker: Arc::new(WriterThread(Some(worker))),
        })
    }

    /// Record a matching wait once and return true after its transaction commits.
    /// An unknown, mismatched, or already resolved wait returns false. Dropping
    /// the caller's future after enqueueing does not cancel the write.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer stops or SQLite fails to commit.
    pub async fn resolve(&self, id: String, event: WakeEvent) -> Result<bool, WaitDeliveryError> {
        let (reply, receipt) = oneshot::channel();
        self.sender
            .send(Delivery { id, event, reply })
            .await
            .map_err(|_| WaitDeliveryError::Stopped)?;
        receipt.await.map_err(|_| WaitDeliveryError::Stopped)?
    }
}

fn write_deliveries(mut store: WorkspaceStore, mut incoming: mpsc::Receiver<Delivery>) {
    while let Some(first) = incoming.blocking_recv() {
        let queued = std::iter::once(first)
            .chain(std::iter::from_fn(|| incoming.try_recv().ok()))
            .take(MAX_BATCH);
        commit_deliveries(&mut store, queued);
    }
}

fn commit_deliveries(store: &mut WorkspaceStore, queued: impl Iterator<Item = Delivery>) {
    let (events, replies): (Vec<_>, Vec<_>) = queued
        .map(|delivery| ((delivery.id, delivery.event), delivery.reply))
        .unzip();
    match store.resolve_waits(events.into_iter()) {
        Ok(outcomes) => {
            for (reply, recorded) in replies.into_iter().zip(outcomes) {
                let _ = reply.send(Ok(recorded));
            }
        }
        Err(error) => {
            let error = Arc::new(error);
            for reply in replies {
                let _ = reply.send(Err(WaitDeliveryError::Journal(error.clone())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatId, PendingWait, RunEvent, WaitOn};
    use futures_util::FutureExt;
    use serde_json::json;

    #[test]
    fn failed_group_acknowledges_no_writes_and_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        for (chat, id) in [(1, "first"), (2, "second")] {
            store
                .open_journal(ChatId::from_u128(chat), "run")
                .unwrap()
                .append(
                    0,
                    &[
                        RunEvent::RunStarted("wait".into()),
                        RunEvent::WaitStarted(PendingWait {
                            id: id.into(),
                            on: WaitOn::Webhook,
                        }),
                    ],
                )
                .unwrap();
        }
        let batch = || {
            let (sender, incoming) = mpsc::channel(MAX_BATCH);
            let receipts: Vec<_> = ["first", "first", "missing", "second"]
                .iter()
                .map(|id| {
                    let (reply, receipt) = oneshot::channel();
                    sender
                        .try_send(Delivery {
                            id: (*id).into(),
                            event: WakeEvent::Webhook(json!(id)),
                            reply,
                        })
                        .unwrap();
                    receipt
                })
                .collect();
            drop(sender);
            write_deliveries(WorkspaceStore::open(dir.path()).unwrap(), incoming);
            receipts
                .into_iter()
                .map(|receipt| receipt.blocking_recv().unwrap())
        };

        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_second BEFORE INSERT ON run_events
             WHEN json_extract(NEW.event_json,'$.data.wait_id') = 'second'
             BEGIN SELECT RAISE(ABORT, 'injected wake failure'); END;",
            )
            .unwrap();
        let rollback = store.scheduler_wake.notified();
        assert!(batch().all(|receipt| matches!(receipt, Err(WaitDeliveryError::Journal(_)))));
        assert!(rollback.now_or_never().is_none());
        store
            .connection
            .execute_batch("DROP TRIGGER fail_second")
            .unwrap();
        let committed = store.scheduler_wake.notified();
        assert_eq!(
            batch().collect::<Result<Vec<_>, _>>().unwrap(),
            [true, false, false, true]
        );
        assert!(committed.now_or_never().is_some());
        let duplicates = store.scheduler_wake.notified();
        assert!(batch().all(|receipt| !receipt.unwrap()));
        assert!(duplicates.now_or_never().is_none());
    }
}
