use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::thread;

use futures_channel::oneshot;
use tokio::sync::mpsc;

use crate::{JournalError, SchedulerError, WorkspaceError, WorkspaceStore};

pub(super) const QUEUE_CAPACITY: usize = 128;
type Job = Box<dyn FnOnce(&mut WorkspaceStore) + Send>;
enum Command {
    Write(Job),
    Shutdown(oneshot::Sender<()>),
}

type Writers = BTreeMap<PathBuf, Weak<mpsc::Sender<Command>>>;
static WRITERS: Mutex<Writers> = Mutex::new(BTreeMap::new());

struct Registration {
    path: PathBuf,
    jobs: Weak<mpsc::Sender<Command>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut writers = WRITERS.lock().expect("workspace writer registry poisoned");
        if writers
            .get(&self.path)
            .is_some_and(|jobs| jobs.ptr_eq(&self.jobs))
        {
            writers.remove(&self.path);
        }
    }
}

/// A shared, bounded queue of independent writes to one workspace.
///
/// Clones and schedulers for the same canonical directory share one SQLite
/// connection in this process. A direct [`WorkspaceStore::open`] is independent.
/// Use [`WorkspaceStore::open_read_only`] for concurrent queries.
#[derive(Clone, Debug)]
pub struct WorkspaceWriter {
    jobs: Arc<mpsc::Sender<Command>>,
}

impl WorkspaceWriter {
    /// Open or reuse the workspace writer, initializing the database once.
    ///
    /// # Errors
    /// Returns an error if the previous worker is draining, the workspace cannot be opened,
    /// or the thread cannot start.
    pub fn open(state: impl AsRef<Path>) -> Result<Self, SchedulerError> {
        let state = state.as_ref();
        fs::create_dir_all(state).map_err(WorkspaceError::from)?;
        let state = fs::canonicalize(state).map_err(WorkspaceError::from)?;
        let mut writers = WRITERS.lock().expect("workspace writer registry poisoned");
        if let Some(jobs) = writers.get(&state).and_then(Weak::upgrade) {
            if jobs.is_closed() {
                return Err(JournalError::WriterStopped.into());
            }
            return Ok(Self { jobs });
        }
        let store = WorkspaceStore::open(&state)?;
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        let jobs = Arc::new(sender);
        let registered = Arc::downgrade(&jobs);
        let path = state.clone();
        thread::Builder::new()
            .name("wakefold-workspace-writes".into())
            .spawn(move || {
                let registration = Registration {
                    path,
                    jobs: registered,
                };
                let mut store = store;
                let mut shutdown = Vec::new();
                while let Some(command) = receiver.blocking_recv() {
                    match command {
                        Command::Write(job) => job(&mut store),
                        Command::Shutdown(done) => {
                            receiver.close();
                            shutdown.push(done);
                        }
                    }
                }
                drop(store);
                drop(registration);
                for done in shutdown {
                    let _ = done.send(());
                }
            })
            .map_err(SchedulerError::StartWorker)?;
        writers.insert(state, Arc::downgrade(&jobs));
        Ok(Self { jobs })
    }

    /// Queue a short synchronous store operation and await its own result.
    ///
    /// A full queue suspends the sender. Once accepted, the operation runs even
    /// if its caller is cancelled. Keep model calls and unrelated I/O outside
    /// the closure. The operation retains its own transaction boundaries.
    ///
    /// # Errors
    /// Returns the operation's error or [`JournalError::WriterStopped`].
    pub async fn submit<T, E>(
        &self,
        job: impl FnOnce(&mut WorkspaceStore) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        // A queued job keeps the registered worker alive through cancellation.
        let jobs = self.jobs.clone();
        self.jobs
            .send(Command::Write(Box::new(move |store| {
                let _jobs = jobs;
                let _ = send.send(job(store));
            })))
            .await
            .map_err(|_| JournalError::WriterStopped)?;
        match receive.await {
            Ok(result) => result,
            Err(_) => {
                // A panicking job drops its reply before the worker unwinds and unregisters.
                self.jobs.closed().await;
                Err(JournalError::WriterStopped.into())
            }
        }
    }

    /// Stop the shared writer after producers have stopped, drain accepted jobs
    /// and wait for SQLite to close. This closes the queue for all clones.
    ///
    /// # Errors
    /// Returns [`JournalError::WriterStopped`] if the worker has already stopped.
    pub async fn shutdown(self) -> Result<(), JournalError> {
        let (done, closed) = oneshot::channel();
        self.jobs
            .send(Command::Shutdown(done))
            .await
            .map_err(|_| JournalError::WriterStopped)?;
        closed.await.map_err(|_| JournalError::WriterStopped)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use futures_util::{pin_mut, poll};

    use super::*;
    use crate::{ChatId, RunEvent};

    #[tokio::test]
    async fn reopening_after_a_panicking_write_keeps_committed_work() {
        let dir = tempfile::tempdir().unwrap();
        let writer = WorkspaceWriter::open(dir.path()).unwrap();
        let failed = writer
            .submit(|store| -> Result<(), JournalError> {
                store.create_chat().unwrap();
                panic!("interrupted after commit");
            })
            .await;
        assert!(matches!(failed, Err(JournalError::WriterStopped)));
        let reopened = WorkspaceWriter::open(dir.path()).unwrap();
        reopened
            .submit(|store| Ok::<_, JournalError>(store.create_chat().unwrap()))
            .await
            .unwrap();
        reopened.shutdown().await.unwrap();
        let reader = WorkspaceStore::open_read_only(dir.path()).unwrap();
        assert_eq!(
            reader
                .saved_chats(None, std::num::NonZeroUsize::new(10).unwrap())
                .unwrap()
                .len(),
            2
        );
        assert!(writer.jobs.is_closed());
    }

    #[tokio::test]
    async fn live_reader_rejects_writes_and_observes_the_shared_writer() {
        let dir = tempfile::tempdir().unwrap();
        assert!(WorkspaceStore::open_read_only(dir.path()).is_err());
        assert!(!dir.path().join("wakefold.sqlite3").exists());
        let writer = WorkspaceWriter::open(dir.path()).unwrap();
        let reader = WorkspaceStore::open_read_only(dir.path()).unwrap();
        let other = WorkspaceWriter::open(dir.path().join(".")).unwrap();
        assert!(Arc::ptr_eq(&writer.jobs, &other.jobs));
        assert!(reader.create_chat().is_err());
        let first = other
            .submit(|store| {
                assert_eq!(
                    store
                        .connection
                        .pragma_query_value(None, "synchronous", |r| r.get::<_, i32>(0))?,
                    2
                );
                Ok::<_, JournalError>(store.create_chat().unwrap())
            })
            .await
            .unwrap();
        assert_eq!(
            reader
                .saved_chats(None, std::num::NonZeroUsize::MIN)
                .unwrap()[0]
                .chat_id,
            first
        );
        writer.shutdown().await.unwrap();
        assert!(matches!(
            other.submit(|_| Ok::<_, JournalError>(())).await,
            Err(JournalError::WriterStopped)
        ));
        let reopened = WorkspaceWriter::open(dir.path()).unwrap();
        assert!(!Arc::ptr_eq(&reopened.jobs, &other.jobs));
        reopened.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn full_queue_backpressures_and_shutdown_drains_accepted_jobs_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let writer = WorkspaceWriter::open(dir.path()).unwrap();
        let (entered, started) = oneshot::channel();
        let (release, gate) = mpsc::channel();
        let blocked = writer.submit(move |_| {
            entered.send(()).unwrap();
            gate.recv().unwrap();
            Ok::<_, JournalError>(())
        });
        pin_mut!(blocked);
        assert!(poll!(&mut blocked).is_pending());
        started.await.unwrap();
        let (send, results) = mpsc::channel();
        for i in 0..=QUEUE_CAPACITY {
            let send = send.clone();
            let write = writer.submit(move |_| {
                send.send(i).unwrap();
                Ok::<_, JournalError>(())
            });
            // Drop each caller. Only the last request is still waiting for space.
            // Exercise channel capacity even when the test task exhausts its Tokio poll budget.
            assert!(poll!(std::pin::pin!(tokio::task::unconstrained(write))).is_pending());
        }
        drop(send);
        let shutdown = writer.clone().shutdown();
        pin_mut!(shutdown);
        assert!(poll!(&mut shutdown).is_pending());
        release.send(()).unwrap();
        shutdown.await.unwrap();
        blocked.await.unwrap();
        assert!(results.into_iter().eq(0..QUEUE_CAPACITY));
    }

    #[tokio::test]
    async fn queued_write_keeps_workspace_execution_when_its_agent_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let owner = crate::WorkspaceExecution::acquire(dir.path()).unwrap();
        let execution = owner.claim_scheduler().unwrap();
        let writer = WorkspaceWriter::open(&store.state).unwrap();
        let other_writer = WorkspaceWriter::open(&store.state).unwrap();
        assert!(Arc::ptr_eq(&writer.jobs, &other_writer.jobs));
        let journal = store.open_journal(ChatId::from_u128(1), "turn").unwrap();
        let reader = crate::journal::WorkspaceReader::start(
            WorkspaceStore::open_read_only(dir.path()).unwrap(),
        )
        .unwrap();

        let (release, blocked) = mpsc::channel();
        let gate = writer.submit(move |_| {
            blocked.recv().unwrap();
            Ok::<_, JournalError>(())
        });
        pin_mut!(gate);
        assert!(poll!(&mut gate).is_pending());
        {
            let mut session = crate::journal::DriverJournal::scheduled(
                journal.target.clone(),
                &reader,
                &other_writer,
                &execution,
                crate::CancellationToken::new(),
            );
            let commit =
                session.write(|journal| journal.append(0, &[RunEvent::RunStarted("saved".into())]));
            pin_mut!(commit);
            assert!(poll!(&mut commit).is_pending());
        }
        drop(execution);
        assert!(matches!(
            owner.claim_scheduler(),
            Err(JournalError::WorkspaceInUse(_))
        ));
        release.send(()).unwrap();
        gate.await.unwrap();
        writer.submit(|_| Ok::<_, JournalError>(())).await.unwrap();
        assert!(owner.claim_scheduler().is_ok());
        drop(owner);
        assert!(journal.target.claim_direct().is_ok());
        assert!(
            matches!(&journal.load_after(0).unwrap()[0].event, RunEvent::RunStarted(text) if text == "saved")
        );
    }
}
