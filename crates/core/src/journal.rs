//! Ordered, append-only storage for agent run transitions.

use std::{
    fs::{File, TryLockError},
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::artifact::SavedArtifact;
use crate::mailbox;
use crate::{
    AgentId, ArtifactPublication, ArtifactRevision, JsonValue, ModelTurn, PendingWait,
    RunCheckpoint, RunError, RunId, RunWorkspace, ToolCall, ToolCallId, ToolRecovery, ToolResult,
    WorkspaceStore,
};

mod worker;
mod write;
pub(crate) use worker::JournalWriteSession;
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
    pub(crate) run_id: RunId,
    pub(crate) workspace: RunWorkspace,
    lock_path: PathBuf,
    pub(crate) artifact_directory: PathBuf,
    commit_hook: Option<fn(u64, &[RunEvent])>,
}

impl<'a> RunJournal<'a> {
    pub(crate) async fn write<T, E>(
        &mut self,
        session: Option<&JournalWriteSession<'_>>,
        operation: impl FnOnce(&mut RunJournal<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<JournalError> + Send + 'static,
    {
        let Some(session) = session else {
            return operation(self);
        };
        let run_id = self.run_id;
        let workspace = self.workspace.clone();
        let lock_path = self.lock_path.clone();
        let artifact_directory = self.artifact_directory.clone();
        let hook = self.commit_hook;
        let lock = session.lock.clone();
        session
            .writer
            .submit(move |store| {
                // Keep the driver lock until the operation finishes even if the caller is dropped.
                let _lock = lock;
                let mut journal = RunJournal::new(
                    &mut store.connection,
                    run_id,
                    workspace,
                    lock_path,
                    artifact_directory,
                );
                journal.commit_hook = hook;
                operation(&mut journal)
            })
            .await
    }
    pub(crate) fn new(
        connection: &'a mut Connection,
        run_id: RunId,
        workspace: RunWorkspace,
        lock_path: PathBuf,
        artifact_directory: PathBuf,
    ) -> Self {
        Self {
            connection,
            run_id,
            workspace,
            lock_path,
            artifact_directory,
            commit_hook: None,
        }
    }

    /// Install a test hook called after each nonempty event batch commits.
    ///
    /// The callback runs before `append` returns, allowing a test to stop a
    /// worker process at an exact durable boundary.
    #[cfg(feature = "test-util")]
    pub fn set_commit_hook(&mut self, hook: fn(u64, &[RunEvent])) {
        self.commit_hook = Some(hook);
    }

    pub(crate) fn check_pause(&self) -> Result<(), JournalError> {
        let paused: bool = self
            .connection
            .prepare_cached("SELECT paused FROM agent_runs WHERE run_id=?1")?
            .query_row([self.run_id], |row| row.get(0))?;
        if paused {
            Err(JournalError::Paused)
        } else {
            Ok(())
        }
    }

    pub(crate) fn ended(&self) -> Result<bool, JournalError> {
        Ok(run_tail(self.connection, self.run_id)?.is_some_and(|(_, terminal)| terminal))
    }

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
        let tx = JournalTransaction::begin(self.connection)?;
        let sequence = tx.append(self.run_id, expected_last_sequence, events)?;
        let wake = match events.last() {
            Some(RunEvent::WaitStarted(PendingWait {
                on: crate::WaitOn::MailboxMessage { .. } | crate::WaitOn::ChildOutcome { .. },
                ..
            })) => mailbox::deliver_waiting_message(&tx, self.workspace.agent_id())?,
            _ => None,
        };
        let (sequence, wake) = wake.map_or((sequence, None), |entry| {
            (entry.sequence, Some(entry.event))
        });
        tx.commit()?;
        if !events.is_empty()
            && let Some(hook) = self.commit_hook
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

    pub(crate) fn recovery_entries(&mut self) -> Result<Vec<JournalEntry>, JournalError> {
        // Read the checkpoint and its tail from a single SQLite snapshot.
        let tx = self.connection.transaction()?;
        let start: u64 = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM run_events
             WHERE agent_id=?1 AND run_id<=?2 AND json_extract(event_json, '$.kind')='compacted'",
            params![self.workspace.agent_id(), self.run_id],
            |row| row.get(0),
        )?;
        let mut query = tx.prepare(
            "SELECT sequence, event_json, run_id FROM run_events
             WHERE agent_id=?1 AND run_id<=?2 AND sequence>=?3 ORDER BY sequence",
        )?;
        let entries =
            decode_entries(query.query(params![self.workspace.agent_id(), self.run_id, start])?)?;
        drop(query);
        tx.commit()?;
        Ok(entries)
    }

    pub(crate) fn prompt(&self) -> Result<Option<String>, JournalError> {
        run_prompt(self.connection, self.run_id)
    }

    pub(crate) fn time_zone(&self) -> Result<chrono_tz::Tz, JournalError> {
        let zone: Option<String> = self
            .connection
            .query_row(
                "SELECT s.time_zone FROM agent_runs r JOIN agent_sessions s USING(chat_id)
             WHERE r.run_id=?1 AND s.is_chat_root=1",
                [self.run_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        zone.map_or(Ok(chrono_tz::UTC), |value| {
            value
                .parse()
                .map_err(|_| JournalError::InvalidWait("invalid saved chat time zone"))
        })
    }

    pub(crate) fn validate_artifact_target(
        &self,
        publication: &ArtifactPublication,
    ) -> Result<(), crate::ArtifactError> {
        publication.validate_target(self.connection, self.workspace.agent_id())
    }

    // Store the effect and the result together so replay cannot repeat a spawn
    // or consume another mailbox message for the same prepared call.
    pub(crate) fn commit_tool_result(
        &mut self,
        expected: u64,
        call_id: ToolCallId,
        effect: impl FnOnce(&JournalTransaction<'_>, AgentId) -> Result<JsonValue, JournalError>,
    ) -> Result<(u64, RunEvent), JournalError> {
        let tx = JournalTransaction::begin(self.connection)?;
        let id = self.workspace.agent_id();
        let event = RunEvent::ToolCallCompleted(ToolResult::new(call_id, effect(&tx, id)?));
        let sequence = tx.append(self.run_id, expected, std::slice::from_ref(&event))?;
        tx.commit()?;
        if let Some(hook) = self.commit_hook {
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
        let tx = JournalTransaction::begin(self.connection)?;
        let agent_id = self.workspace.agent_id();
        let revision = copy.record(tx.sql(), agent_id, self.run_id)?;
        let result = serde_json::to_value(&revision).map_err(JournalError::from)?;
        let events = [
            RunEvent::ArtifactPublished(revision),
            RunEvent::ToolCallCompleted(ToolResult::new(call_id, result)),
        ];
        let sequence = tx.append(self.run_id, expected_last_sequence, &events)?;
        tx.commit()?;
        if let Some(hook) = self.commit_hook {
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
        read_entry_page(self.connection, self.run_id, sequence, -1)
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
        let _driver_lock = self.lock_driver()?;
        let tx = JournalTransaction::begin(self.connection)?;
        let Some((sequence, terminal)) = run_tail(tx.sql(), self.run_id)? else {
            return Ok(false);
        };
        let suspended: bool = tx.sql().query_row(
            "SELECT status='waiting' FROM agent_runs WHERE run_id=?1",
            [self.run_id],
            |row| row.get(0),
        )?;
        if terminal || suspended {
            return Ok(false);
        }
        tx.append(self.run_id, sequence, &[RunEvent::RunFailed(error)])?;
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
            .map(|id| read_agent_entries(&self.connection, id, after, limit))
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
        let page = read_run_page(&tx, run_id, after, limit)?;
        tx.commit()?;
        Ok(page)
    }
}

/// A read-only snapshot for inspecting one or more run journals.
#[derive(Debug)]
pub struct JournalReplay {
    connection: Connection,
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
        connection.execute_batch("BEGIN")?;
        Ok(Self { connection })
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
        read_run_page(&self.connection, run_id, after, limit)
    }

    /// Follow an agent's journal across all its requests in this snapshot.
    pub fn agent_events(
        &self,
        agent: AgentId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Vec<JournalEntry>, JournalError> {
        read_agent_entries(&self.connection, agent, after, limit)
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

fn read_run_page(
    connection: &Connection,
    run_id: RunId,
    after: u64,
    limit: NonZeroUsize,
) -> Result<Option<RunEventPage>, JournalError> {
    let Some((last, terminal)) = run_tail(connection, run_id)? else {
        return Ok(None);
    };
    let entries = read_entry_page(
        connection,
        run_id,
        after,
        i64::try_from(limit.get()).unwrap_or(i64::MAX),
    )?;
    let through = entries.last().map_or(after, |entry| entry.sequence);
    Ok(Some(RunEventPage {
        entries,
        complete: terminal && through >= last,
    }))
}

pub(crate) fn tail(
    connection: &Connection,
    agent_id: AgentId,
) -> Result<Option<(u64, bool)>, JournalError> {
    Ok(connection
        .query_row(
            "SELECT sequence, json_extract(event_json, '$.kind') IN ('run_finished', 'run_failed','run_stopped')
         FROM run_events WHERE agent_id = ?1 ORDER BY sequence DESC LIMIT 1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn run_tail(connection: &Connection, run: RunId) -> Result<Option<(u64, bool)>, JournalError> {
    Ok(connection
        .query_row(
            "SELECT sequence, json_extract(event_json, '$.kind') IN ('run_finished','run_failed','run_stopped')
         FROM run_events WHERE run_id=?1 ORDER BY sequence DESC LIMIT 1",
            [run],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub(crate) fn run_prompt(
    connection: &Connection,
    run: RunId,
) -> Result<Option<String>, JournalError> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT event_json FROM run_events WHERE run_id=?1 ORDER BY sequence LIMIT 1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    match raw.as_deref().map(serde_json::from_str).transpose()? {
        Some(RunEvent::RunStarted(prompt)) => Ok(Some(prompt)),
        _ => Ok(None),
    }
}

fn read_entry_page(
    connection: &Connection,
    run_id: RunId,
    sequence: u64,
    limit: i64,
) -> Result<Vec<JournalEntry>, JournalError> {
    if sequence >= i64::MAX as u64 {
        return Ok(Vec::new());
    }
    let mut stmt = connection.prepare_cached(
        "SELECT sequence, event_json, run_id FROM run_events
             WHERE run_id = ?1 AND sequence > ?2 ORDER BY sequence LIMIT ?3",
    )?;
    decode_entries(stmt.query(params![run_id, sequence, limit])?)
}

fn read_agent_entries(
    connection: &Connection,
    agent: AgentId,
    after: u64,
    limit: NonZeroUsize,
) -> Result<Vec<JournalEntry>, JournalError> {
    let Ok(after) = i64::try_from(after) else {
        return Ok(Vec::new());
    };
    let limit = i64::try_from(limit.get()).unwrap_or(i64::MAX);
    let mut query = connection.prepare_cached(
        "SELECT sequence, event_json, run_id FROM run_events
         WHERE agent_id=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3",
    )?;
    decode_entries(query.query(params![agent, after, limit])?)
}

fn decode_entries(mut rows: rusqlite::Rows<'_>) -> Result<Vec<JournalEntry>, JournalError> {
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(JournalEntry {
            sequence: row.get(0)?,
            run_id: row.get(2)?,
            event: serde_json::from_str(row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?)?,
        });
    }
    Ok(entries)
}
