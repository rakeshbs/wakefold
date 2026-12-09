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

struct Delivery {
    id: String,
    event: WakeEvent,
    reply: oneshot::Sender<Result<bool, WaitDeliveryError>>,
}

/// Async handle for independent senders delivering results to one workspace.
///
/// Clone the handle to share a bounded queue and a single SQLite writer.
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
    pub fn new(mut store: WorkspaceStore) -> std::io::Result<Self> {
        let (sender, mut incoming) = mpsc::channel::<Delivery>(256);
        let worker = thread::Builder::new()
            .name("wakefold-wait-writer".into())
            .spawn(move || {
                while let Some(delivery) = incoming.blocking_recv() {
                    let outcome = store
                        .resolve_wait(&delivery.id, delivery.event)
                        .map_err(|error| WaitDeliveryError::Journal(Arc::new(error)));
                    let _ = delivery.reply.send(outcome);
                }
            })?;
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
