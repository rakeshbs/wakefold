use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;

use futures_channel::oneshot;

use crate::{JournalError, SchedulerError, WorkspaceStore};

type Job = Box<dyn FnOnce(&mut WorkspaceStore) + Send>;

pub(crate) struct JournalWriter {
    jobs: Arc<mpsc::Sender<Job>>,
}

pub(crate) struct JournalWriteSession<'a> {
    pub(crate) writer: &'a JournalWriter,
    pub(crate) lock: Arc<File>,
}

impl JournalWriter {
    pub(crate) fn open(state: &Path) -> Result<Self, SchedulerError> {
        type Writers = BTreeMap<PathBuf, Weak<mpsc::Sender<Job>>>;
        static WRITERS: Mutex<Writers> = Mutex::new(BTreeMap::new());
        let mut writers = WRITERS.lock().expect("journal writer registry poisoned");
        if let Some(jobs) = writers.get(state).and_then(Weak::upgrade) {
            return Ok(Self { jobs });
        }
        let mut store = WorkspaceStore::open(state)?;
        let (jobs, receiver) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("wakefold-journal-writes".into())
            .spawn(move || {
                for job in receiver {
                    job(&mut store);
                }
            })
            .map_err(SchedulerError::StartWorker)?;
        let jobs = Arc::new(jobs);
        writers.retain(|_, writer| writer.strong_count() > 0);
        writers.insert(state.to_owned(), Arc::downgrade(&jobs));
        Ok(Self { jobs })
    }

    pub(crate) async fn submit<T, E>(
        &self,
        job: impl FnOnce(&mut WorkspaceStore) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        // A queued job keeps the registered worker alive through shutdown.
        let jobs = self.jobs.clone();
        self.jobs
            .send(Box::new(move |store| {
                let _jobs = jobs;
                let _ = send.send(job(store));
            }))
            .map_err(|_| JournalError::WriterStopped)?;
        receive.await.map_err(|_| JournalError::WriterStopped)?
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{pin_mut, poll};

    use super::*;
    use crate::{ChatId, RunEvent};

    #[tokio::test]
    async fn queued_write_keeps_the_driver_lock_when_its_agent_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let writer = JournalWriter::open(&store.state).unwrap();
        let other_writer = JournalWriter::open(&store.state).unwrap();
        assert!(Arc::ptr_eq(&writer.jobs, &other_writer.jobs));
        let mut journal = store.open_journal(ChatId::from_u128(1), "turn").unwrap();

        let (release, blocked) = mpsc::channel();
        let gate = writer.submit(move |_| {
            blocked.recv().unwrap();
            Ok::<_, JournalError>(())
        });
        pin_mut!(gate);
        assert!(poll!(&mut gate).is_pending());
        {
            let session = JournalWriteSession {
                writer: &other_writer,
                lock: Arc::new(journal.lock_driver().unwrap()),
            };
            let commit = journal.write(Some(&session), |journal| {
                journal.append(0, &[RunEvent::RunStarted("saved".into())])
            });
            pin_mut!(commit);
            assert!(poll!(&mut commit).is_pending());
        }
        assert!(matches!(
            journal.lock_driver(),
            Err(JournalError::AlreadyRunning { .. })
        ));
        release.send(()).unwrap();
        gate.await.unwrap();
        writer.submit(|_| Ok::<_, JournalError>(())).await.unwrap();
        journal.lock_driver().unwrap();
        assert!(
            matches!(&journal.load_after(0).unwrap()[0].event, RunEvent::RunStarted(text) if text == "saved")
        );
    }
}
