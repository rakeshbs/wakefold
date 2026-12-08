//! Share one SQLite checkpoint worker across a workspace's in-process writers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::WorkspaceError;

// SQLite's usual 1000-frame threshold is about 4 MiB at a 4 KiB page size.
const BACKGROUND_THRESHOLD: i32 = 1000;
// Let the writer help if the worker falls substantially behind.
pub(super) const FOREGROUND_LIMIT: i32 = 4 * BACKGROUND_THRESHOLD;
const CHECK_INTERVAL: Duration = Duration::from_millis(500);

pub(super) enum Mode {
    Inherit,
    Background,
}

#[derive(Debug)]
pub(super) struct Worker {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn for_database(
        path: &Path,
        mode: Mode,
    ) -> Result<Option<Arc<Self>>, WorkspaceError> {
        static WORKERS: Mutex<BTreeMap<PathBuf, Weak<Worker>>> = Mutex::new(BTreeMap::new());
        let mut workers = WORKERS.lock().expect("checkpoint registry poisoned");
        if let Some(worker) = workers.get(path).and_then(Weak::upgrade) {
            return Ok(Some(worker));
        }
        workers.retain(|_, worker| worker.strong_count() > 0);
        if matches!(mode, Mode::Inherit) {
            return Ok(None);
        }

        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("wakefold-checkpoint".into())
            .spawn(move || {
                while receiver.recv_timeout(CHECK_INTERVAL) == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    if let Err(error) = checkpoint_if_needed(&db) {
                        tracing::warn!(%error, "workspace checkpoint failed");
                    }
                }
            })?;
        let worker = Arc::new(Self {
            stop,
            thread: Some(thread),
        });
        workers.insert(path.to_owned(), Arc::downgrade(&worker));
        Ok(Some(worker))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("workspace checkpoint thread panicked");
        }
    }
}

fn checkpoint_if_needed(db: &Connection) -> rusqlite::Result<()> {
    // WAL files retain their allocated size after a reset. Inspect live frames
    // so an idle database never performs a checkpoint just because the file is large.
    let (frames, copied): (i32, i32) =
        db.query_row("PRAGMA main.wal_checkpoint(NOOP)", [], |row| {
            Ok((row.get(1)?, row.get(2)?))
        })?;
    if frames >= BACKGROUND_THRESHOLD && frames > copied {
        // Readers can pin frames. A later tick retries any remaining work.
        db.execute_batch("PRAGMA main.wal_checkpoint(PASSIVE)")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkspaceStore;
    use std::time::Instant;

    #[test]
    fn shared_worker_checkpoints_after_a_reader_releases_its_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let writer = WorkspaceStore::open_with_background_checkpoints(dir.path()).unwrap();
        let reader = WorkspaceStore::open(dir.path().join(".")).unwrap();
        assert!(Arc::ptr_eq(
            writer._checkpointer.as_ref().unwrap(),
            reader._checkpointer.as_ref().unwrap(),
        ));
        let db = &writer.connection;
        let pragma = |name| {
            db.pragma_query_value(None, name, |row| row.get::<_, i32>(0))
                .unwrap()
        };
        assert_eq!(pragma("synchronous"), 2);
        assert_eq!(pragma("wal_autocheckpoint"), FOREGROUND_LIMIT);

        db.execute_batch("CREATE TABLE payload(value BLOB);")
            .unwrap();
        reader
            .connection
            .execute_batch("BEGIN; SELECT * FROM payload;")
            .unwrap();
        db.execute_batch("INSERT INTO payload VALUES(zeroblob(5000000));")
            .unwrap();
        let wait_for = |condition: fn(i32, i32) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let (frames, copied) = db
                    .query_row("PRAGMA main.wal_checkpoint(NOOP)", [], |row| {
                        Ok((row.get(1)?, row.get(2)?))
                    })
                    .unwrap();
                if frames >= BACKGROUND_THRESHOLD && condition(frames, copied) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "worker left {copied} of {frames} frames checkpointed"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(|frames, copied| copied > 0 && copied < frames);
        reader.connection.execute_batch("COMMIT").unwrap();
        wait_for(|frames, copied| frames == copied);
        drop(reader);
        drop(writer);
        assert!(!dir.path().join("wakefold.sqlite3-wal").exists());
        let reopened = WorkspaceStore::open(dir.path()).unwrap();
        assert!(reopened._checkpointer.is_none());
        let automatic: i32 = reopened
            .connection
            .pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))
            .unwrap();
        assert_eq!(automatic, BACKGROUND_THRESHOLD);
        let size: i64 = reopened
            .connection
            .query_row("SELECT length(value) FROM payload", [], |row| row.get(0))
            .unwrap();
        assert_eq!(size, 5_000_000);
    }
}
