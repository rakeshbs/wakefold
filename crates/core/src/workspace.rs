//! Persistent chat workspaces and their run metadata.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior, params};
use thiserror::Error;
use tokio::sync::{Notify, broadcast};

use crate::execution::{DirectExecutionRegistry, SchedulerClaim};
use crate::{AgentId, ChatId, RunId, ScheduledRun, WaitKind};

const SCHEMA_VERSION: i64 = 8;

/// A failure to open workspace metadata or materialize a directory.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// SQLite could not read or persist the workspace mapping.
    #[error("workspace metadata: {0}")]
    Database(#[from] rusqlite::Error),
    /// The database was created by an incompatible version of Wakefold.
    #[error("incompatible Wakefold database in {0}; start with an empty state directory")]
    IncompatibleDatabase(PathBuf),
    /// A workspace directory could not be accessed.
    #[error("workspace filesystem: {0}")]
    Filesystem(#[from] std::io::Error),
    /// The requested chat was deleted and cannot be reopened.
    #[error("conversation was deleted")]
    ChatDeleted,
}

/// A saved conversation could not be deleted.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DeleteChatError {
    /// No conversation exists with this identity.
    #[error("unknown conversation")]
    Unknown,
    /// A root or child agent is still running or waiting.
    #[error("the conversation has an unfinished run")]
    Busy,
    /// SQLite could not complete the deletion.
    #[error("workspace metadata: {0}")]
    Database(#[from] rusqlite::Error),
}

/// Native paths available to trusted host tools for one agent run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunWorkspace {
    chat_root: PathBuf,
    agent_id: AgentId,
}

impl RunWorkspace {
    pub(crate) fn new(state: &Path, chat_id: ChatId, agent_id: AgentId) -> Self {
        Self {
            chat_root: state.join("workspaces").join(chat_id.to_string()),
            agent_id,
        }
    }

    /// The shared chat directory against which artifact paths are resolved.
    pub fn chat_root(&self) -> &Path {
        &self.chat_root
    }

    /// The stable ID assigned to this run's agent by the store.
    pub fn agent_id(&self) -> AgentId {
        self.agent_id
    }

    /// The agent's directory relative to the chat root.
    pub fn agent_relative_directory(&self) -> PathBuf {
        Path::new("agents").join(self.agent_id.get().to_string())
    }
}

/// A blocking SQLite store. Open workspaces before entering the async agent loop.
#[derive(Debug)]
pub struct WorkspaceStore {
    pub(crate) connection: Connection,
    pub(crate) state: PathBuf,
    pub(crate) signals: Arc<WorkspaceSignals>,
    pub(crate) scheduler_claim: Option<Arc<SchedulerClaim>>,
}

#[derive(Debug)]
pub(crate) struct WorkspaceSignals {
    pub(crate) ready: broadcast::Sender<RunId>,
    pub(crate) pause: Notify,
    pub(crate) direct_execution: DirectExecutionRegistry,
}

impl Default for WorkspaceSignals {
    fn default() -> Self {
        Self {
            ready: broadcast::channel(1024).0,
            pause: Notify::new(),
            direct_execution: DirectExecutionRegistry::default(),
        }
    }
}

// Independently opened handles for the same workspace share a wake-up signal.
fn workspace_signals(state: &Path) -> Arc<WorkspaceSignals> {
    static SIGNALS: Mutex<BTreeMap<PathBuf, Weak<WorkspaceSignals>>> = Mutex::new(BTreeMap::new());
    let mut signals = SIGNALS.lock().expect("scheduler wake-up registry poisoned");
    if let Some(signal) = signals.get(state).and_then(Weak::upgrade) {
        return signal;
    }
    signals.retain(|_, signal| signal.strong_count() > 0);
    let signal = Arc::new(WorkspaceSignals::default());
    signals.insert(state.to_owned(), Arc::downgrade(&signal));
    signal
}

/// A root session as it appears in the saved chat list.
#[derive(Debug, serde::Serialize)]
pub struct SavedChat {
    pub chat_id: ChatId,
    pub root_agent_id: AgentId,
    /// The stored title. The saved chat list methods supply a shortened
    /// prompt when absent, while [`SavedChatDetails`] keeps the two separate.
    pub title: Option<String>,
    /// The newest root turn, used to order recently active conversations.
    pub latest_run_id: Option<i64>,
    /// The newest root turn's stored status, or its wait reason when suspended.
    pub latest_status: Option<String>,
}

/// A chat root and its active waits, prior to any host presentation decisions.
#[derive(Debug)]
#[non_exhaustive]
pub struct SavedChatDetails {
    /// The root with its stored title, if any.
    pub chat: SavedChat,
    /// First undeleted user request to the root, subject to the requested length limit.
    pub first_prompt: Option<String>,
    /// One entry per unpaused waiting run, including children, in run ID order.
    pub active_waits: Vec<WaitKind>,
}

impl SavedChatDetails {
    // Preserve the original SDK list projection for existing callers.
    fn into_legacy_summary(mut self) -> (SavedChat, Option<String>) {
        if self.chat.title.is_none() {
            self.chat.title = self.first_prompt;
        }
        let pending = self
            .active_waits
            .into_iter()
            .filter(|kind| {
                matches!(
                    kind,
                    WaitKind::Approval | WaitKind::ToolApproval | WaitKind::Message
                )
            })
            .min_by_key(|kind| *kind == WaitKind::Message);
        (self.chat, pending.map(|kind| kind.as_str().to_owned()))
    }
}

/// A chat with a visible request and no written title.
#[derive(Debug, PartialEq, Eq)]
pub struct UntitledChat {
    pub chat_id: ChatId,
    /// The first visible request in the chat.
    pub request: String,
}

impl WorkspaceStore {
    /// Read a page of chat roots in descending creation order.
    ///
    /// # Errors
    /// Returns an error if the page cannot be read from the workspace.
    pub fn saved_chats(
        &self,
        before: Option<AgentId>,
        limit: std::num::NonZeroUsize,
    ) -> Result<Vec<SavedChat>, WorkspaceError> {
        Ok(self
            .saved_chats_with_pending_input(before, limit)?
            .into_iter()
            .map(|(chat, _)| chat)
            .collect())
    }

    /// Read the same page as [`Self::saved_chats`] together with each chat's
    /// outstanding input wait kind, including child runs. Paused waits are excluded.
    /// An `approval` or `tool_approval` takes precedence over a host `message`.
    /// Mailbox traffic and child outcomes are internal to the chat.
    ///
    /// # Errors
    /// Returns an error if the page cannot be read from the workspace.
    pub fn saved_chats_with_pending_input(
        &self,
        before: Option<AgentId>,
        limit: std::num::NonZeroUsize,
    ) -> Result<Vec<(SavedChat, Option<String>)>, WorkspaceError> {
        Ok(self
            .saved_chat_details(before, limit, Some(96))?
            .into_iter()
            .map(SavedChatDetails::into_legacy_summary)
            .collect())
    }

    /// Read a page of chat roots and all their active waits in one snapshot.
    ///
    /// Roots are newest first. Pass the last root agent ID as the exclusive
    /// cursor for the next page. Pass `None` for the full first prompt or a
    /// character limit to bound how much text is loaded for each chat.
    ///
    /// # Errors
    /// Returns an error if the workspace cannot be read or decoded.
    pub fn saved_chat_details(
        &self,
        before: Option<AgentId>,
        limit: std::num::NonZeroUsize,
        prompt_chars: Option<usize>,
    ) -> Result<Vec<SavedChatDetails>, WorkspaceError> {
        let mut query = self.connection.prepare_cached(
            "SELECT s.chat_id, s.agent_id, s.title,
                (SELECT CASE WHEN ?3 IS NULL THEN json_extract(e.event_json, '$.data')
                             ELSE substr(json_extract(e.event_json, '$.data'), 1, ?3) END
                 FROM run_events e JOIN agent_runs r USING(run_id)
                 WHERE e.agent_id=s.agent_id AND r.prompt_deleted=0
                 AND json_extract(e.event_json, '$.kind')='run_started'
                 ORDER BY e.sequence LIMIT 1),
                latest.run_id, CASE WHEN latest.paused AND latest.status IN ('runnable','waiting')
                    THEN 'paused' ELSE COALESCE(latest.wait_kind, latest.status) END,
                (SELECT json_group_array(w.wait_kind ORDER BY w.run_id) FROM agent_runs w
                 WHERE w.chat_id=s.chat_id AND w.status='waiting' AND w.paused=0)
             FROM agent_sessions s
             LEFT JOIN agent_runs latest ON latest.run_id=(
                 SELECT MAX(r.run_id) FROM agent_runs r WHERE r.agent_id=s.agent_id)
             WHERE s.is_chat_root=1 AND (?1 IS NULL OR s.agent_id < ?1)
             ORDER BY s.agent_id DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![before, limit.get(), prompt_chars], |r| {
            let chat = SavedChat {
                chat_id: r.get(0)?,
                root_agent_id: r.get(1)?,
                title: r.get(2)?,
                latest_run_id: r.get(4)?,
                latest_status: r.get(5)?,
            };
            let waits: String = r.get(6)?;
            let active_waits = serde_json::from_str(&waits).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(SavedChatDetails {
                chat,
                first_prompt: r.get(3)?,
                active_waits,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Read up to `limit` chats that have started but have no written title,
    /// newest first.
    pub fn untitled_chats(
        &self,
        limit: std::num::NonZeroUsize,
    ) -> Result<Vec<UntitledChat>, WorkspaceError> {
        let mut query = self.connection.prepare(
            "SELECT chat_id, request FROM (
                SELECT s.chat_id, s.agent_id,
                    (SELECT json_extract(e.event_json, '$.data')
                     FROM run_events e JOIN agent_runs r USING(run_id)
                     WHERE e.agent_id=s.agent_id AND r.prompt_deleted=0
                     AND json_extract(e.event_json, '$.kind')='run_started'
                     ORDER BY e.sequence LIMIT 1) AS request
                FROM agent_sessions s WHERE s.is_chat_root=1 AND s.title IS NULL)
             WHERE request IS NOT NULL ORDER BY agent_id DESC LIMIT ?1",
        )?;
        let rows = query.query_map(params![limit.get()], |r| {
            Ok(UntitledChat {
                chat_id: r.get(0)?,
                request: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Save the title shown for a chat in the saved chat list.
    pub fn set_chat_title(&self, chat_id: ChatId, title: &str) -> Result<(), WorkspaceError> {
        self.connection.execute(
            "UPDATE agent_sessions SET title=?2 WHERE chat_id=?1 AND is_chat_root=1",
            params![chat_id, title],
        )?;
        Ok(())
    }

    /// Open the runtime state directory, initializing its metadata if necessary.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory or database cannot be initialized.
    pub fn open(state_directory: impl AsRef<Path>) -> Result<Self, WorkspaceError> {
        let state = state_directory.as_ref();
        fs::create_dir_all(state)?;
        let state = fs::canonicalize(state)?;
        let mut connection = Connection::open(state.join("wakefold.sqlite3"))?;
        // Concurrent first opens can return SQLITE_BUSY immediately while
        // upgrading the journal mode, even with SQLite's busy handler enabled.
        let started = Instant::now();
        loop {
            match connection.execute_batch("PRAGMA journal_mode = WAL") {
                Err(error)
                    if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                        && started.elapsed() < Duration::from_secs(1) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => {
                    result?;
                    break;
                }
            }
        }
        connection.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        if schema_version(&connection)? != SCHEMA_VERSION {
            initialize_schema(&mut connection, &state)?;
        }
        Ok(Self {
            connection,
            signals: workspace_signals(&state),
            scheduler_claim: None,
            state,
        })
    }

    /// Open a live, read-only connection to an initialized workspace.
    ///
    /// This neither creates nor migrates the database. Each query can see new
    /// commits without pinning a replay snapshot between requests.
    ///
    /// # Errors
    /// Returns an error if the workspace is missing, unreadable or incompatible.
    pub fn open_read_only(state_directory: impl AsRef<Path>) -> Result<Self, WorkspaceError> {
        let state = fs::canonicalize(state_directory)?;
        let connection = Connection::open_with_flags(
            state.join("wakefold.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        if schema_version(&connection)? != SCHEMA_VERSION {
            return Err(WorkspaceError::IncompatibleDatabase(state));
        }
        Ok(Self {
            connection,
            signals: workspace_signals(&state),
            scheduler_claim: None,
            state,
        })
    }

    /// Create a chat and return its UUID.
    ///
    /// The workspace directory is created when the chat's first run opens it.
    ///
    /// # Errors
    /// Returns an error if the chat could not be saved.
    pub fn create_chat(&self) -> Result<ChatId, WorkspaceError> {
        let chat_id = ChatId::new_v4();
        create_session(&self.connection, chat_id, true, None)?;
        Ok(chat_id)
    }

    /// Delete a conversation and its saved history in one transaction.
    ///
    /// Repeating a successful deletion succeeds. Workspace files are retained.
    ///
    /// # Errors
    /// Returns an error for an unknown chat, unfinished runs, or a database failure.
    pub fn delete_chat(&mut self, chat: ChatId) -> Result<(), DeleteChatError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if chat_deleted(&tx, chat)? {
            return Ok(());
        }
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE chat_id=?1 AND is_chat_root=1)",
            [chat],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(DeleteChatError::Unknown);
        }
        let busy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE chat_id=?1 AND status IN ('runnable','waiting'))",
            [chat],
            |row| row.get(0),
        )?;
        if busy {
            return Err(DeleteChatError::Busy);
        }
        // Child sessions reference their spawning run, and runs reference sessions.
        tx.pragma_update(None, "defer_foreign_keys", true)?;
        tx.execute(
            "INSERT INTO deleted_chats(chat_id, last_identity)
             SELECT ?1, MAX((SELECT MAX(agent_id) FROM agent_sessions WHERE chat_id=?1),
                            (SELECT COALESCE(MAX(run_id), 0) FROM agent_runs WHERE chat_id=?1))",
            [chat],
        )?;
        for sql in [
            "DELETE FROM artifact_revisions WHERE chat_id=?1",
            "DELETE FROM artifacts WHERE chat_id=?1",
            "DELETE FROM mailbox_messages WHERE chat_id=?1",
            "DELETE FROM run_events WHERE agent_id IN (SELECT agent_id FROM agent_sessions WHERE chat_id=?1)",
            "DELETE FROM agent_runs WHERE chat_id=?1",
            "DELETE FROM agent_sessions WHERE chat_id=?1",
        ] {
            tx.execute(sql, [chat])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Return whether a conversation was deleted and its identity retired.
    ///
    /// # Errors
    /// Returns an error if the deletion record cannot be read.
    pub fn chat_is_deleted(&self, chat: ChatId) -> Result<bool, WorkspaceError> {
        Ok(chat_deleted(&self.connection, chat)?)
    }

    /// Open the journal for a chat and run, creating their metadata on first use.
    ///
    /// # Errors
    ///
    /// Returns a workspace error if the run cannot be opened.
    pub fn open_journal(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
    ) -> Result<crate::RunJournal<'_>, WorkspaceError> {
        let (run_id, run) = self.open_workspace(chat_id, run_key)?;
        Ok(Self::journal(
            &mut self.connection,
            &self.state,
            self.signals.clone(),
            run_id,
            run,
        ))
    }

    // A scheduled run already has metadata, so opening its journal needs no write transaction.
    pub(crate) fn open_scheduled_journal(
        &mut self,
        run: &ScheduledRun,
    ) -> Result<Option<crate::RunJournal<'_>>, WorkspaceError> {
        if find_run(&self.connection, run.chat_id, &run.run_key)?
            != Some((run.run_id, run.agent_id))
        {
            return Ok(None);
        }
        let workspace = Self::materialize_workspace(&self.state, run.chat_id, run.agent_id)?;
        Ok(Some(Self::journal(
            &mut self.connection,
            &self.state,
            self.signals.clone(),
            run.run_id,
            workspace,
        )))
    }

    fn journal<'a>(
        connection: &'a mut Connection,
        state: &Path,
        signals: Arc<WorkspaceSignals>,
        run_id: RunId,
        run: RunWorkspace,
    ) -> crate::RunJournal<'a> {
        let artifact_directory = crate::artifact::directory(state);
        crate::RunJournal::new(
            connection,
            run_id,
            run,
            state.to_owned(),
            artifact_directory,
            signals,
        )
    }

    /// Open or create a run's workspace using its chat UUID and run key.
    ///
    /// A new run receives its own agent directory under the chat UUID. Reusing
    /// the UUID and run key restores the same directories.
    ///
    /// # Errors
    ///
    /// Returns an error if the mapping or directories cannot be opened.
    /// Retrying with the same identifiers is safe after a partial failure.
    pub fn open_run_workspace(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
    ) -> Result<RunWorkspace, WorkspaceError> {
        self.open_workspace(chat_id, run_key)
            .map(|(_, workspace)| workspace)
    }

    fn open_workspace(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
    ) -> Result<(RunId, RunWorkspace), WorkspaceError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if chat_deleted(&tx, chat_id)? {
            return Err(WorkspaceError::ChatDeleted);
        }
        let (run_id, agent_id) = if let Some(run) = find_run(&tx, chat_id, run_key)? {
            run
        } else {
            let agent_id = create_session(&tx, chat_id, false, None)?;
            (insert_run(&tx, chat_id, agent_id, run_key, None)?, agent_id)
        };
        tx.commit()?;
        let workspace = Self::materialize_workspace(&self.state, chat_id, agent_id)?;
        Ok((run_id, workspace))
    }

    fn materialize_workspace(
        state: &Path,
        chat_id: ChatId,
        agent_id: AgentId,
    ) -> Result<RunWorkspace, WorkspaceError> {
        let workspace = RunWorkspace::new(state, chat_id, agent_id);
        fs::create_dir_all(
            workspace
                .chat_root
                .join(workspace.agent_relative_directory()),
        )?;
        Ok(workspace)
    }
}

fn schema_version(db: &Connection) -> rusqlite::Result<i64> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
}

fn initialize_schema(db: &mut Connection, state: &Path) -> Result<(), WorkspaceError> {
    // Renaming the old tables rewrites their foreign keys. Validate the rebuilt
    // graph inside the same transaction before re-enabling enforcement.
    db.pragma_update(None, "foreign_keys", false)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = schema_version(&tx)?;
    match version {
        SCHEMA_VERSION => {}
        4..=7 => {}
        2 | 3 => {
            if version == 2 {
                tx.execute_batch("ALTER TABLE agent_sessions ADD COLUMN title TEXT")?;
            }
            tx.execute_batch(
                "ALTER TABLE agent_runs ADD COLUMN prompt_deleted INTEGER NOT NULL DEFAULT 0
                 CHECK (prompt_deleted IN (0, 1));
                 ALTER TABLE agent_runs ADD COLUMN reply_deleted INTEGER NOT NULL DEFAULT 0
                 CHECK (reply_deleted IN (0, 1));",
            )?;
        }
        1 => {
            tx.execute_batch(include_str!("workspace/upgrade_v1.sql"))?;
            tx.execute_batch(include_str!("workspace/schema.sql"))?;
            tx.execute_batch(include_str!("workspace/copy_v1.sql"))?;
        }
        0 if tx.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')",
            [],
            |row| row.get::<_, bool>(0),
        )? =>
        {
            tx.execute_batch(include_str!("workspace/schema.sql"))?
        }
        _ => return Err(WorkspaceError::IncompatibleDatabase(state.to_owned())),
    }
    if version < 5 {
        tx.execute_batch(include_str!("workspace/delete_chats.sql"))?;
    }
    if version < 6 {
        tx.execute_batch("ALTER TABLE agent_runs ADD COLUMN model_override TEXT")?;
    }
    if version < 7 {
        tx.execute_batch("ALTER TABLE agent_runs ADD COLUMN paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0,1))")?;
    }
    if version < 8 {
        tx.execute_batch(
            "CREATE INDEX paused_runs ON agent_runs(agent_id, run_id) WHERE paused=1",
        )?;
    }
    let invalid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
        [],
        |row| row.get(0),
    )?;
    if invalid {
        return Err(WorkspaceError::IncompatibleDatabase(state.to_owned()));
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

pub(crate) fn find_run(
    db: &Connection,
    chat: ChatId,
    key: &str,
) -> rusqlite::Result<Option<(RunId, AgentId)>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT run_id, agent_id FROM agent_runs WHERE chat_id=?1 AND run_key=?2",
        params![chat, key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn next_run_id(db: &Connection) -> rusqlite::Result<RunId> {
    db.query_row(
        "SELECT MAX((SELECT COALESCE(MAX(agent_id),0) FROM agent_sessions),
                    (SELECT COALESCE(MAX(run_id),0) FROM agent_runs),
                    (SELECT COALESCE(MAX(last_identity),0) FROM deleted_chats)) + 1",
        [],
        |row| row.get(0),
    )
}

pub(crate) fn chat_deleted(db: &Connection, chat: ChatId) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deleted_chats WHERE chat_id=?1)",
        [chat],
        |row| row.get(0),
    )
}

pub(crate) fn ensure_root(db: &Connection, chat: ChatId) -> rusqlite::Result<AgentId> {
    use rusqlite::OptionalExtension;
    let agent = db
        .query_row(
            "SELECT agent_id FROM agent_sessions WHERE chat_id=?1 AND is_chat_root=1",
            [chat],
            |row| row.get(0),
        )
        .optional()?;
    match agent {
        Some(id) => Ok(id),
        None => create_session(db, chat, true, None),
    }
}

pub(crate) fn create_session(
    db: &Connection,
    chat: ChatId,
    is_root: bool,
    parent: Option<(AgentId, RunId)>,
) -> rusqlite::Result<AgentId> {
    db.query_row(
        "INSERT INTO agent_sessions(agent_id,chat_id,is_chat_root,parent_agent_id,spawned_by_run_id)
         SELECT MAX((SELECT COALESCE(MAX(agent_id),0) FROM agent_sessions),
                    (SELECT COALESCE(MAX(run_id),0) FROM agent_runs),
                    (SELECT COALESCE(MAX(last_identity),0) FROM deleted_chats)) + 1, ?1,?2,?3,?4
         RETURNING agent_id",
        params![chat, is_root, parent.map(|p| p.0), parent.map(|p| p.1)],
        |row| row.get(0),
    )
}

pub(crate) fn insert_run(
    db: &Connection,
    chat: ChatId,
    agent: AgentId,
    key: &str,
    model: Option<&str>,
) -> rusqlite::Result<RunId> {
    let has_run: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE agent_id=?1 OR run_id=?1)",
        [agent],
        |row| row.get(0),
    )?;
    let run = if has_run {
        next_run_id(db)?
    } else {
        RunId::from(agent.get())
    };
    db.execute(
        "INSERT INTO agent_runs(run_id,agent_id,chat_id,run_key,model_override) VALUES (?1,?2,?3,?4,?5)",
        params![run, agent, chat, key, model],
    )?;
    Ok(run)
}
