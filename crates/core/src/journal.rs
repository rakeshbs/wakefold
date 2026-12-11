//! Ordered, append-only storage for agent run transitions.

use std::{
    fs::{File, TryLockError},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::artifact::SavedArtifact;
use crate::mailbox;
use crate::{
    AgentId, ArtifactPublication, ArtifactRevision, JsonValue, ModelTurn, PendingWait,
    RunCheckpoint, RunError, RunId, RunWorkspace, ToolCall, ToolCallId, ToolRecovery, ToolResult,
    WorkspaceStore,
};

mod conversation;
mod driver;
pub(crate) mod files;
mod runtime;
mod worker;
mod write;
use conversation::ConversationStore;
pub(crate) use conversation::{run_prompt, tail};
pub(crate) use driver::{DriverJournal, WorkspaceReader};
use runtime::RuntimeStore;
pub(crate) const PAUSE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
pub use worker::WorkspaceWriter;
pub(crate) use write::JournalTransaction;

/// A completed storage boundary in the life of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunEvent {
    /// The initial user prompt.
    RunStarted(String),
    /// Saved instructions and agent identity for the first request.
    StartupContext {
        instructions: String,
        run_details: String,
    },
    /// The run is about to request its next ordinary agent turn.
    /// Provider retries share this event. Compaction summary requests have no request event.
    ModelCallRequested,
    /// The response, usage, and replay data for a completed ordinary agent turn.
    /// A compaction summary contributes usage to the [`RunEvent::TranscriptCompacted`] checkpoint.
    ModelCallCompleted(ModelTurn),
    /// The recovery policy and key were recorded before dispatch.
    ///
    /// The handler may have run if this event has no matching completion.
    #[serde(rename = "tool_call_started")]
    ToolCallPrepared {
        /// The original model request, including its dispatcher arguments.
        call: ToolCall,
        /// The recovery policy declared before the first attempt.
        recovery: ToolRecovery,
        /// Stable key reused by all recovery attempts for this call.
        #[serde(rename = "idempotency_key")]
        tool_call_key: String,
    },
    /// The tool returned a result for its call ID.
    ToolCallCompleted(ToolResult),
    /// The call was rejected before its handler could run.
    ToolCallRejected {
        /// ID from the model's original call.
        call_id: ToolCallId,
        /// Name of the requested tool or dispatcher.
        name: String,
        /// Validation feedback for the model and run inspector.
        message: String,
    },
    /// One immutable revision became available to the chat.
    ArtifactPublished(ArtifactRevision),
    /// A tool sent a durable message and receives its message ID as its result.
    MailboxMessageSent {
        /// Stable ID from the sending tool call.
        message_id: String,
        /// Recipient's stable agent ID in this chat.
        to_agent_id: AgentId,
        /// Message queued for the recipient.
        payload: JsonValue,
    },
    /// The prepared tool call is suspended until its wait resolves.
    WaitStarted(PendingWait),
    /// The wait resolved and its payload becomes the prepared tool call's result.
    Woken {
        /// Identifier from the corresponding [`RunEvent::WaitStarted`].
        wait_id: String,
        /// Data to return to the model as the tool result.
        payload: JsonValue,
    },
    /// A skill became available with the loader result in the same transaction.
    SkillLoaded(String),
    /// State at a model-call boundary after transcript compaction.
    // The SQLite checkpoint index and recovery query use this tag.
    #[serde(rename = "compacted")]
    TranscriptCompacted(RunCheckpoint),
    /// The run returned its final answer.
    RunFinished(String),
    /// The user replaced this paused turn with a new message.
    RunStopped,
    /// The host ended the run after an execution failure.
    RunFailed(String),
}

/// A stored event and its one-based position within this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// Run responsible for this event.
    pub run_id: RunId,
    /// Position in the agent’s journal assigned when the transaction committed.
    pub sequence: u64,
    /// The recorded transition.
    pub event: RunEvent,
}

/// A bounded batch of events for a reader following a saved run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunEventPage {
    /// Events strictly after the requested sequence.
    pub entries: Vec<JournalEntry>,
    /// This page has reached the end of a finished or failed run.
    pub complete: bool,
}

/// A failure to read or extend a run journal.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum JournalError {
    /// Another position is already the current tail of this run.
    #[error("expected journal sequence {expected}, found {actual}")]
    SequenceMismatch {
        /// Tail supplied by the caller.
        expected: u64,
        /// Last committed sequence, or zero for an empty journal.
        actual: u64,
    },
    /// A completed or failed run cannot accept further events.
    #[error("{run_id} has ended")]
    RunEnded {
        /// ID of the completed or failed request.
        run_id: RunId,
    },
    /// The user paused this turn before its next action.
    #[error("agent run is paused")]
    Paused,
    /// A live driver already owns this run.
    #[error("{agent_id} already has an active run")]
    AlreadyRunning {
        /// The stable agent ID of the active run.
        agent_id: AgentId,
    },
    /// A wait transition conflicts with the durable wait for the run.
    #[error("journal wait transition is invalid: {0}")]
    InvalidWait(&'static str),
    /// The message recipient does not exist in the sender's chat.
    #[error("{agent_id} is unavailable in the sender's chat")]
    InvalidMailboxRecipient {
        /// The requested recipient.
        agent_id: AgentId,
    },
    /// The operating system could not open or lock the run's lock file.
    #[error("run lock: {0}")]
    Lock(#[from] std::io::Error),
    /// The workspace journal worker stopped before returning a write result.
    #[error("workspace journal worker stopped")]
    WriterStopped,
    /// The shared reader exited before returning a query result.
    #[error("workspace journal reader stopped")]
    ReaderStopped,
    /// An immutable conversation file could not be read or durably saved.
    #[error("conversation file: {0}")]
    PayloadIo(#[source] std::io::Error),
    /// A file key is invalid or the saved bytes fail their integrity check.
    #[error("invalid conversation file reference or content hash")]
    InvalidPayload,
    /// SQLite could not complete the operation.
    #[error("run journal database: {0}")]
    Database(#[from] rusqlite::Error),
    /// An event could not be encoded or decoded.
    #[error("run journal event JSON: {0}")]
    EventJson(#[from] serde_json::Error),
}

/// Blocking access to one run's journal on the workspace store connection.
#[derive(Debug)]
pub struct RunJournal<'a> {
    connection: &'a mut Connection,
    pub(crate) target: Arc<JournalTarget>,
}

#[derive(Clone, Debug)]
pub(crate) struct JournalTarget {
    pub(crate) run_id: RunId,
    pub(crate) workspace: RunWorkspace,
    lock_path: PathBuf,
    pub(crate) state: PathBuf,
    commit_hook: Option<fn(u64, &[RunEvent])>,
}

impl JournalTarget {
    pub(crate) fn lock_driver(&self) -> Result<File, JournalError> {
        // Keep a stable inode across runs. The OS releases its lock when the
        // driver drops this descriptor or the owning process exits.
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(JournalError::AlreadyRunning {
                agent_id: self.workspace.agent_id(),
            }),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl<'a> RunJournal<'a> {
    pub(crate) fn new(
        connection: &'a mut Connection,
        run_id: RunId,
        workspace: RunWorkspace,
        lock_path: PathBuf,
        state: PathBuf,
    ) -> Self {
        Self {
            connection,
            target: Arc::new(JournalTarget {
                run_id,
                workspace,
                lock_path,
                state,
                commit_hook: None,
            }),
        }
    }

    /// Install a test hook called after each nonempty event batch commits.
    ///
    /// The callback runs before `append` returns, allowing a test to stop a
    /// worker process at an exact durable boundary.
    #[cfg(feature = "test-util")]
    pub fn set_commit_hook(&mut self, hook: fn(u64, &[RunEvent])) {
        Arc::make_mut(&mut self.target).commit_hook = Some(hook);
    }

    /// Append an ordered batch atomically and return the new tail.
    ///
    /// Pass zero for an empty journal or the last observed sequence.
    /// An empty batch simply checks the supplied tail.
    /// A mailbox wait can also append its wake if a matching message is queued.
    ///
    /// # Errors
    ///
    /// A stale tail returns [`JournalError::SequenceMismatch`]. A failed batch is rolled back.
    pub fn append(
        &mut self,
        expected_last_sequence: u64,
        events: &[RunEvent],
    ) -> Result<u64, JournalError> {
        self.append_with_mailbox_wake(expected_last_sequence, events)
            .map(|(sequence, _)| sequence)
    }

    pub(crate) fn append_with_mailbox_wake(
        &mut self,
        expected_last_sequence: u64,
        events: &[RunEvent],
    ) -> Result<(u64, Option<RunEvent>), JournalError> {
        let tx = JournalTransaction::begin(self.connection, &self.target.state)?;
        let sequence = tx.append(self.target.run_id, expected_last_sequence, events)?;
        let wake = match events.last() {
            Some(RunEvent::WaitStarted(PendingWait {
                on: crate::WaitOn::MailboxMessage { .. } | crate::WaitOn::ChildOutcome { .. },
                ..
            })) => mailbox::deliver_waiting_message(&tx, self.target.workspace.agent_id())?,
            _ => None,
        };
        let (sequence, wake) = wake.map_or((sequence, None), |entry| {
            (entry.sequence, Some(entry.event))
        });
        tx.commit()?;
        if !events.is_empty()
            && let Some(hook) = self.target.commit_hook
        {
            if let Some(woken) = &wake {
                let mut committed = events.to_vec();
                committed.push(woken.clone());
                hook(sequence, &committed);
            } else {
                hook(sequence, events);
            }
        }
        Ok((sequence, wake))
    }

    pub(crate) fn recovery(
        &self,
        prompt: &str,
    ) -> Result<(Vec<JournalEntry>, chrono_tz::Tz), RunError> {
        // Prompt, checkpoint, tail and runtime settings must agree on the same snapshot.
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(JournalError::from)?;
        if run_prompt(&tx, &self.target.state, self.target.run_id)?
            .is_some_and(|original| original != prompt)
        {
            return Err(RunError::ResumePromptMismatch);
        }
        let entries = ConversationStore::new(&tx, &self.target.state)
            .recovery_entries(self.target.workspace.agent_id(), self.target.run_id)?;
        let zone = RuntimeStore::new(&tx).time_zone(self.target.run_id)?;
        tx.commit().map_err(JournalError::from)?;
        Ok((entries, zone))
    }

    pub(crate) fn check_pause(&self) -> Result<(), JournalError> {
        RuntimeStore::new(self.connection).check_pause(self.target.run_id)
    }

    pub(crate) fn ended(&self) -> Result<bool, JournalError> {
        Ok(conversation::run_tail(self.connection, self.target.run_id)?
            .is_some_and(|(_, terminal)| terminal))
    }

    pub(crate) fn validate_artifact_target(
        &self,
        publication: &ArtifactPublication,
    ) -> Result<(), crate::ArtifactError> {
        publication.validate_target(self.connection, self.target.workspace.agent_id())
    }

    // Store the effect and the result together so replay cannot repeat a spawn
    // or consume another mailbox message for the same prepared call.
    pub(crate) fn commit_tool_result(
        &mut self,
        expected: u64,
        call_id: ToolCallId,
        effect: impl FnOnce(&JournalTransaction<'_>, AgentId) -> Result<JsonValue, JournalError>,
    ) -> Result<(u64, RunEvent), JournalError> {
        let tx = JournalTransaction::begin(self.connection, &self.target.state)?;
        let id = self.target.workspace.agent_id();
        let event = RunEvent::ToolCallCompleted(ToolResult::new(call_id, effect(&tx, id)?));
        let sequence = tx.append(self.target.run_id, expected, std::slice::from_ref(&event))?;
        tx.commit()?;
        if let Some(hook) = self.target.commit_hook {
            hook(sequence, std::slice::from_ref(&event));
        }
        Ok((sequence, event))
    }

    pub(crate) fn commit_artifact(
        &mut self,
        expected_last_sequence: u64,
        call_id: ToolCallId,
        copy: SavedArtifact,
    ) -> Result<(u64, [RunEvent; 2]), RunError> {
        let tx = JournalTransaction::begin(self.connection, &self.target.state)?;
        let agent_id = self.target.workspace.agent_id();
        let revision = copy.record(tx.sql(), agent_id, self.target.run_id)?;
        let result = serde_json::to_value(&revision).map_err(JournalError::from)?;
        let events = [
            RunEvent::ArtifactPublished(revision),
            RunEvent::ToolCallCompleted(ToolResult::new(call_id, result)),
        ];
        let sequence = tx.append(self.target.run_id, expected_last_sequence, &events)?;
        tx.commit()?;
        if let Some(hook) = self.target.commit_hook {
            hook(sequence, &events);
        }
        Ok((sequence, events))
    }

    /// Load committed entries strictly after the supplied position in order.
    /// Pass zero to read all entries for this run.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a stored event cannot be decoded.
    pub fn load_after(&self, sequence: u64) -> Result<Vec<JournalEntry>, JournalError> {
        ConversationStore::new(self.connection, &self.target.state).run_entries(
            self.target.run_id,
            sequence,
            -1,
        )
    }

    /// Record an execution failure for a run, returning whether it changed.
    ///
    /// An empty, finished, failed, or suspended run is left alone. A failed
    /// worker sends the failure back to its parent.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the run is active or the write fails.
    pub fn record_failure(&mut self, error: String) -> Result<bool, JournalError> {
        let _driver_lock = self.target.lock_driver()?;
        let tx = JournalTransaction::begin(self.connection, &self.target.state)?;
        let Some((sequence, terminal)) = conversation::run_tail(tx.sql(), self.target.run_id)?
        else {
            return Ok(false);
        };
        let suspended: bool = tx.sql().query_row(
            "SELECT status='waiting' FROM agent_runs WHERE run_id=?1",
            [self.target.run_id],
            |row| row.get(0),
        )?;
        if terminal || suspended {
            return Ok(false);
        }
        tx.append(self.target.run_id, sequence, &[RunEvent::RunFailed(error)])?;
        tx.commit()?;
        Ok(true)
    }
}

impl WorkspaceStore {
    /// Page through the root agent's history across all requests, using agent sequence numbers.
    pub fn chat_history(
        &self,
        chat: crate::ChatId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Option<Vec<JournalEntry>>, JournalError> {
        let agent: Option<AgentId> = self
            .connection
            .query_row(
                "SELECT agent_id FROM agent_sessions WHERE chat_id=?1 AND is_chat_root=1",
                [chat],
                |row| row.get(0),
            )
            .optional()?;
        agent
            .map(|id| {
                ConversationStore::new(&self.connection, &self.state)
                    .agent_entries(id, after, limit)
            })
            .transpose()
    }

    /// Read a page of one run's journal without opening or creating its workspace.
    ///
    /// Returns `None` if the run has no journal.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the page cannot be read or decoded.
    pub fn run_event_page(
        &self,
        run_id: RunId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Option<RunEventPage>, JournalError> {
        // Read the completion marker and page from the same snapshot so that
        // a finishing run cannot close a stream before its final event is sent.
        let tx = self.connection.unchecked_transaction()?;
        let page = ConversationStore::new(&tx, &self.state).run_page(run_id, after, limit)?;
        tx.commit()?;
        Ok(page)
    }
}

/// A read-only snapshot for inspecting one or more run journals.
#[derive(Debug)]
pub struct JournalReplay {
    connection: Connection,
    state: PathBuf,
    _files: Option<File>,
}

impl JournalReplay {
    /// Open the saved journal database for replay.
    ///
    /// Reads share one snapshot, including when the daemon is still writing.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the database cannot be opened for reading.
    pub fn open(state_directory: impl AsRef<Path>) -> Result<Self, JournalError> {
        let connection = Connection::open_with_flags(
            state_directory.as_ref().join("wakefold.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let state = state_directory
            .as_ref()
            .canonicalize()
            .map_err(JournalError::PayloadIo)?;
        // Acquire the guard before taking a snapshot. A legacy workspace may
        // lack the lock file, so pin its inline-only schema in that same read
        // transaction even if a writable opener upgrades it concurrently.
        let guard = match files::reader(&state) {
            Ok(guard) => {
                connection.execute_batch("BEGIN")?;
                Some(guard)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                connection.execute_batch("BEGIN")?;
                let version: i64 =
                    connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
                if version >= 9 {
                    return Err(JournalError::PayloadIo(error));
                }
                None
            }
            Err(error) => return Err(JournalError::PayloadIo(error)),
        };
        Ok(Self {
            connection,
            state,
            _files: guard,
        })
    }

    /// Read events after the requested sequence, or `None` for an unknown run.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the events cannot be read or decoded.
    pub fn run_event_page(
        &self,
        run_id: RunId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Option<RunEventPage>, JournalError> {
        ConversationStore::new(&self.connection, &self.state).run_page(run_id, after, limit)
    }

    /// Follow an agent's journal across all its requests in this snapshot.
    pub fn agent_events(
        &self,
        agent: AgentId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Vec<JournalEntry>, JournalError> {
        ConversationStore::new(&self.connection, &self.state).agent_entries(agent, after, limit)
    }

    /// List children in creation order in this replay snapshot.
    pub fn child_ids(&self, parent: AgentId) -> Result<Vec<AgentId>, JournalError> {
        let mut stmt = self.connection.prepare(
            "SELECT agent_id FROM agent_sessions WHERE parent_agent_id=?1 ORDER BY agent_id",
        )?;
        Ok(stmt
            .query_map([parent], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }
}
