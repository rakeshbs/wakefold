//! One driver owns the agent lock. Only a database job borrows a connection.

use std::fs::File;
use std::sync::Arc;
use std::thread;

use futures_channel::oneshot;
use rusqlite::Connection;
use tokio::sync::mpsc;

use super::{JournalError, JournalTarget, RunJournal, WorkspaceWriter};
use crate::{CancellationToken, SchedulerError, WorkspaceStore};

type ReadJob = Box<dyn FnOnce(&mut WorkspaceStore) + Send>;

/// The scheduler and its drivers share one live reader. A full queue yields
/// back to the executor instead of accumulating unbounded replay requests.
pub(crate) struct WorkspaceReader {
    jobs: mpsc::Sender<ReadJob>,
}

impl WorkspaceReader {
    pub(crate) fn start(mut store: WorkspaceStore) -> Result<Self, SchedulerError> {
        store
            .connection
            .pragma_update(None, "query_only", true)
            .map_err(JournalError::from)?;
        let (jobs, mut queue) = mpsc::channel::<ReadJob>(super::worker::QUEUE_CAPACITY);
        thread::Builder::new()
            .name("wakefold-scheduler-db".into())
            .spawn(move || {
                while let Some(job) = queue.blocking_recv() {
                    job(&mut store);
                }
            })
            .map_err(SchedulerError::StartWorker)?;
        Ok(Self { jobs })
    }

    pub(crate) async fn submit<T, E>(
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
            .await
            .map_err(|_| JournalError::ReaderStopped)?;
        receive.await.map_err(|_| JournalError::ReaderStopped)?
    }
}

enum Access<'a> {
    Direct(&'a mut Connection),
    Scheduled {
        reader: &'a WorkspaceReader,
        writer: &'a WorkspaceWriter,
        pause: CancellationToken,
    },
}

pub(crate) struct DriverJournal<'a> {
    pub(crate) target: Arc<JournalTarget>,
    access: Access<'a>,
    lock: Arc<File>,
}

impl<'a> DriverJournal<'a> {
    pub(crate) fn direct(journal: &'a mut RunJournal<'_>) -> Result<Self, JournalError> {
        Ok(Self {
            lock: Arc::new(journal.target.lock_driver()?),
            target: journal.target.clone(),
            access: Access::Direct(journal.connection),
        })
    }

    pub(crate) fn scheduled(
        target: Arc<JournalTarget>,
        reader: &'a WorkspaceReader,
        writer: &'a WorkspaceWriter,
        pause: CancellationToken,
    ) -> Result<Self, JournalError> {
        Ok(Self {
            lock: Arc::new(target.lock_driver()?),
            target,
            access: Access::Scheduled {
                reader,
                writer,
                pause,
            },
        })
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
            Access::Direct(connection) => operation(&RunJournal { connection, target }),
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
            Access::Direct(connection) => operation(&mut RunJournal { connection, target }),
            Access::Scheduled { writer, .. } => {
                // A cancelled caller must not release ownership before its accepted commit.
                let lock = self.lock.clone();
                writer
                    .submit(move |store| {
                        let _lock = lock;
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
