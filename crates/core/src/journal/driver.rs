//! Drivers borrow the workspace connection only inside a database job.

use std::sync::{Arc, mpsc};
use std::thread;

use futures_channel::oneshot;
use rusqlite::Connection;
use tokio::sync::Semaphore;

use super::{JournalError, JournalTarget, RunJournal, WorkspaceWriter};
use crate::execution::{AgentClaim, SchedulerClaim};
use crate::{CancellationToken, SchedulerError, WorkspaceStore};

type ReadJob = Box<dyn FnOnce(&mut WorkspaceStore) + Send>;

/// The scheduler and its drivers share one live reader. A full queue yields
/// back to the executor instead of accumulating unbounded replay requests.
pub(crate) struct WorkspaceReader {
    jobs: mpsc::Sender<ReadJob>,
    slots: Arc<Semaphore>,
}

impl WorkspaceReader {
    pub(crate) fn start(mut store: WorkspaceStore) -> Result<Self, SchedulerError> {
        store
            .connection
            .pragma_update(None, "query_only", true)
            .map_err(JournalError::from)?;
        let (jobs, queue) = mpsc::channel::<ReadJob>();
        thread::Builder::new()
            .name("wakefold-scheduler-db".into())
            .spawn(move || {
                for job in queue {
                    job(&mut store);
                }
            })
            .map_err(SchedulerError::StartWorker)?;
        Ok(Self {
            jobs,
            slots: Arc::new(Semaphore::new(super::worker::QUEUE_CAPACITY)),
        })
    }

    pub(crate) async fn submit<T, E>(
        &self,
        operation: impl FnOnce(&mut WorkspaceStore) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        // Limit outstanding driver reads, including jobs whose callers were dropped.
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| JournalError::ReaderStopped)?;
        self.control(move |store| {
            let _slot = slot;
            operation(store)
        })
        .await
    }

    // The scheduler awaits one scan at a time and cannot poll drivers while
    // doing so. Waiting behind their unpolled capacity reservations deadlocks
    // the scheduler. Scans use the same FIFO, bypassing driver admission only.
    pub(crate) async fn control<T, E>(
        &self,
        operation: impl FnOnce(&mut WorkspaceStore) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        self.jobs
            .send(Box::new(move |store| {
                if !send.is_canceled() {
                    let _ = send.send(operation(store));
                }
            }))
            .map_err(|_| JournalError::ReaderStopped)?;
        receive.await.map_err(|_| JournalError::ReaderStopped)?
    }
}

enum Access<'a> {
    Direct {
        connection: &'a mut Connection,
        _claim: AgentClaim,
    },
    Scheduled {
        reader: &'a WorkspaceReader,
        writer: &'a WorkspaceWriter,
        execution: &'a Arc<SchedulerClaim>,
        pause: CancellationToken,
    },
}

pub(crate) struct DriverJournal<'a> {
    pub(crate) target: Arc<JournalTarget>,
    access: Access<'a>,
}

impl<'a> DriverJournal<'a> {
    pub(crate) fn direct(journal: &'a mut RunJournal<'_>) -> Result<Self, JournalError> {
        Ok(Self {
            target: journal.target.clone(),
            access: Access::Direct {
                connection: journal.connection,
                _claim: journal.target.claim_direct()?,
            },
        })
    }

    pub(crate) fn scheduled(
        target: Arc<JournalTarget>,
        reader: &'a WorkspaceReader,
        writer: &'a WorkspaceWriter,
        execution: &'a Arc<SchedulerClaim>,
        pause: CancellationToken,
    ) -> Self {
        Self {
            target,
            access: Access::Scheduled {
                reader,
                writer,
                execution,
                pause,
            },
        }
    }

    pub(crate) async fn read<T, E>(
        &mut self,
        operation: impl FnOnce(&RunJournal<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let target = self.target.clone();
        match &mut self.access {
            Access::Direct { connection, .. } => operation(&RunJournal { connection, target }),
            Access::Scheduled { reader, .. } => {
                reader
                    .submit(move |store| {
                        operation(&RunJournal {
                            connection: &mut store.connection,
                            target,
                        })
                    })
                    .await
            }
        }
    }

    pub(crate) async fn write<T, E>(
        &mut self,
        operation: impl FnOnce(&mut RunJournal<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let target = self.target.clone();
        match &mut self.access {
            Access::Direct { connection, .. } => operation(&mut RunJournal { connection, target }),
            Access::Scheduled {
                writer, execution, ..
            } => {
                // Accepted writes keep execution ownership even after the driver is dropped.
                let execution = Arc::clone(execution);
                writer
                    .submit(move |store| {
                        let _execution = execution;
                        operation(&mut RunJournal {
                            connection: &mut store.connection,
                            target,
                        })
                    })
                    .await
            }
        }
    }

    pub(crate) async fn check_pause(&mut self) -> Result<(), JournalError> {
        self.read(|journal| journal.check_pause()).await
    }

    pub(crate) async fn wait_for_pause(&mut self) -> Result<(), JournalError> {
        if let Access::Scheduled { pause, .. } = &self.access {
            pause.cancelled().await;
            return Ok(());
        }
        loop {
            futures_timer::Delay::new(super::PAUSE_INTERVAL).await;
            self.check_pause().await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::poll;
    use std::sync::mpsc;
    use std::time::Duration;

    #[tokio::test]
    async fn scheduler_can_read_when_drivers_wait_for_queue_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let reader = WorkspaceReader::start(WorkspaceStore::open(dir.path()).unwrap()).unwrap();
        let (release, gate) = mpsc::channel();
        let (entered, started) = oneshot::channel();
        let mut blocked = Box::pin(reader.submit(move |_| {
            entered.send(()).unwrap();
            gate.recv().unwrap();
            Ok::<_, JournalError>(())
        }));
        assert!(poll!(&mut blocked).is_pending());
        started.await.unwrap();
        let mut drivers = Vec::new();
        for _ in 0..super::super::worker::QUEUE_CAPACITY * 3 {
            let mut read = Box::pin(tokio::task::unconstrained(
                reader.submit(|_| Ok::<_, JournalError>(())),
            ));
            assert!(poll!(&mut read).is_pending());
            drivers.push(read);
        }
        // A full scheduler awaits this query without polling any driver.
        let mut scan = Box::pin(reader.control(|_| Ok::<_, JournalError>(())));
        assert!(poll!(&mut scan).is_pending());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), scan)
            .await
            .expect("the scheduler must not wait for an unpolled driver")
            .unwrap();
        blocked.await.unwrap();
    }
}
