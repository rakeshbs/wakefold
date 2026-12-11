//! Exclusive workspace execution and process-local SDK agent claims.

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::{AgentId, JournalError, SchedulerError, WorkspaceStore};

/// The exclusive right to execute runs in a workspace.
///
/// Hosts can acquire it before initializing a workspace and keep it through
/// shutdown. Database readers and delivery of external events use ordinary
/// workspace handles.
#[derive(Clone, Debug)]
pub struct WorkspaceExecution {
    lock: Arc<WorkspaceLock>,
}

#[derive(Debug)]
struct WorkspaceLock {
    state: PathBuf,
    _file: File,
    scheduling: AtomicBool,
}

impl WorkspaceExecution {
    /// Reserve execution for this workspace, creating its directory if necessary.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::WorkspaceInUse`] when another owner holds the
    /// workspace, or an error opening or acquiring its lock file.
    pub fn acquire(state: impl AsRef<Path>) -> Result<Self, JournalError> {
        let state = state.as_ref();
        fs::create_dir_all(state)?;
        Self::lock(fs::canonicalize(state)?)
    }

    pub(crate) fn lock(state: PathBuf) -> Result<Self, JournalError> {
        // Reuse the daemon's stable lock path so older daemons still contend.
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(state.join("daemon.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                lock: Arc::new(WorkspaceLock {
                    state,
                    _file: file,
                    scheduling: AtomicBool::new(false),
                }),
            }),
            Err(TryLockError::WouldBlock) => Err(JournalError::WorkspaceInUse(state)),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Open a read-only store that can start a scheduler under this reservation.
    ///
    /// The returned store reserves the scheduler slot. Tasks and accepted
    /// writes keep that slot until they are done even if the scheduler is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace database cannot be opened or a
    /// scheduler already has the slot.
    pub fn open_scheduler_store(&self) -> Result<WorkspaceStore, SchedulerError> {
        let claim = self.claim_scheduler()?;
        let mut store = WorkspaceStore::open_read_only(&self.lock.state)?;
        store.scheduler_claim = Some(claim);
        Ok(store)
    }

    pub(crate) fn claim_scheduler(&self) -> Result<Arc<SchedulerClaim>, JournalError> {
        self.lock
            .scheduling
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .map_err(|_| JournalError::WorkspaceInUse(self.lock.state.clone()))?;
        Ok(Arc::new(SchedulerClaim {
            execution: self.clone(),
        }))
    }
}

/// Retain the workspace owner and its single scheduler slot together.
#[derive(Debug)]
pub(crate) struct SchedulerClaim {
    execution: WorkspaceExecution,
}

impl Drop for SchedulerClaim {
    fn drop(&mut self) {
        self.execution
            .lock
            .scheduling
            .store(false, Ordering::Release);
    }
}

/// Direct SDK calls in one process share a lock without joining a daemon or scheduler.
#[derive(Debug, Default)]
pub(crate) struct DirectExecutionRegistry {
    owner: Mutex<Weak<DirectExecution>>,
}

#[derive(Debug)]
struct DirectExecution {
    _workspace: WorkspaceExecution,
    agents: Mutex<HashSet<AgentId>>,
}

impl DirectExecutionRegistry {
    pub(crate) fn claim(&self, state: &Path, agent: AgentId) -> Result<AgentClaim, JournalError> {
        let mut registered = self
            .owner
            .lock()
            .expect("direct execution registry poisoned");
        let owner = if let Some(owner) = registered.upgrade() {
            owner
        } else {
            let owner = Arc::new(DirectExecution {
                _workspace: WorkspaceExecution::lock(state.to_owned())?,
                agents: Mutex::default(),
            });
            *registered = Arc::downgrade(&owner);
            owner
        };
        if !owner
            .agents
            .lock()
            .expect("agent claims poisoned")
            .insert(agent)
        {
            return Err(JournalError::AlreadyRunning { agent_id: agent });
        }
        Ok(AgentClaim { owner, agent })
    }
}

pub(crate) struct AgentClaim {
    owner: Arc<DirectExecution>,
    agent: AgentId,
}

impl Drop for AgentClaim {
    fn drop(&mut self) {
        self.owner
            .agents
            .lock()
            .expect("agent claims poisoned")
            .remove(&self.agent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChatId;

    #[test]
    fn overlapping_direct_agents_share_the_workspace_lock_but_cannot_duplicate_an_agent() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = WorkspaceStore::open(dir.path()).unwrap();
        let mut second = WorkspaceStore::open(dir.path().join(".")).unwrap();
        let chat = ChatId::from_u128(1);
        let journal = first.open_journal(chat, "first").unwrap();
        let claim = journal.target.claim_direct().unwrap();
        let other = second.open_journal(ChatId::from_u128(2), "second").unwrap();
        let other_claim = other.target.claim_direct().unwrap();
        assert!(matches!(
            second
                .open_journal(chat, "first")
                .unwrap()
                .target
                .claim_direct(),
            Err(JournalError::AlreadyRunning { .. })
        ));
        assert!(matches!(
            WorkspaceExecution::acquire(dir.path()),
            Err(JournalError::WorkspaceInUse(_))
        ));
        drop(claim);
        let reacquired = second
            .open_journal(chat, "first")
            .unwrap()
            .target
            .claim_direct()
            .unwrap();
        drop(other_claim);
        assert!(matches!(
            WorkspaceExecution::acquire(dir.path()),
            Err(JournalError::WorkspaceInUse(_))
        ));
        drop(reacquired);
        WorkspaceExecution::acquire(dir.path()).unwrap();
        assert!(!dir.path().join("run-locks").exists());
    }

    #[test]
    fn a_workspace_owner_reserves_a_single_scheduler_and_excludes_direct_runs() {
        let dir = tempfile::tempdir().unwrap();
        let owner = WorkspaceExecution::acquire(dir.path()).unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let scheduler = owner.open_scheduler_store().unwrap();
        assert!(matches!(
            owner.open_scheduler_store(),
            Err(SchedulerError::Journal(JournalError::WorkspaceInUse(_)))
        ));
        let chat = store.create_chat().unwrap();
        assert!(matches!(
            store
                .open_journal(chat, "turn")
                .unwrap()
                .target
                .claim_direct(),
            Err(JournalError::WorkspaceInUse(_))
        ));
        drop(scheduler);
        assert!(owner.open_scheduler_store().is_ok());
        drop(owner);
        store
            .open_journal(chat, "turn")
            .unwrap()
            .target
            .claim_direct()
            .unwrap();
    }
}
