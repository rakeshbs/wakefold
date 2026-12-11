//! Durable admission of roots and independently scheduled subagents.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use async_trait::async_trait;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

use crate::journal::JournalTransaction;
use crate::{
    AgentId, ChatId, JournalError, JsonValue, RunEvent, RunId, Tool, ToolContext, ToolError,
    ToolGrant, ToolOutput, ToolRecovery, ToolSpec, WorkspaceStore,
};

/// A failure to admit a run to the scheduler.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum QueueRunError {
    /// The chat ID and run key belong to a different request.
    #[error("this chat ID and run key already belong to a different request")]
    Conflict,
    /// The agent already has an unfinished request.
    #[error("the conversation has an unfinished run")]
    Busy,
    /// The requested replacement target is no longer the paused turn in this chat.
    #[error("this turn is no longer paused")]
    NotPaused,
    /// The conversation was deleted and its ID cannot be reused.
    #[error("the conversation was deleted")]
    Deleted,
    /// The journal could not save or verify the request.
    #[error(transparent)]
    Journal(#[from] JournalError),
}

impl From<rusqlite::Error> for QueueRunError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Journal(error.into())
    }
}

/// Per-turn model selection and the paused turn a new message replaces.
#[derive(Debug, Default, Clone, Copy)]
pub struct ChatTurnOptions<'a> {
    /// Model selected for this turn.
    pub model: Option<&'a str>,
    /// Identity of the paused root this new message is replacing.
    pub replace_paused: Option<RunId>,
}

/// Resolved configuration saved when admitting a root and inherited by its children.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    pub model: String,
    #[serde(default)]
    pub instructions: String,
    pub max_model_turns: NonZeroUsize,
    pub token_budget: u64,
    #[serde(default)]
    pub context_byte_budget: Option<NonZeroUsize>,
    /// Installed skills and their descriptions, in startup order.
    #[serde(default)]
    pub catalog: BTreeMap<String, String>,
    #[serde(default)]
    pub tool_grants: BTreeMap<String, ToolGrant>,
}

impl WorkspaceStore {
    /// Admit a request for the chat's root agent and return its stable agent ID.
    /// Use [`Self::queue_chat_turn`] to get the request's ID as well.
    pub fn queue_root(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
        task: &str,
        settings: &AgentSettings,
        time_zone: Option<chrono_tz::Tz>,
    ) -> Result<AgentId, QueueRunError> {
        self.queue_chat_turn(chat_id, run_key, task, settings, time_zone)
            .map(|(agent_id, _)| agent_id)
    }

    /// Append a user request to this chat, returning the stable agent ID and the new run ID.
    ///
    /// Retrying the same key and prompt returns the saved IDs. A new request
    /// requires the preceding run to be completed or failed.
    pub fn queue_chat_turn(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
        task: &str,
        settings: &AgentSettings,
        time_zone: Option<chrono_tz::Tz>,
    ) -> Result<(AgentId, RunId), QueueRunError> {
        self.queue_chat_turn_with_model(chat_id, run_key, task, settings, time_zone, None)
    }

    /// Admit a turn with an optional model override, saved with its retry key.
    /// The chat's instructions, grants and ongoing runs keep their original settings.
    pub fn queue_chat_turn_with_model(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
        task: &str,
        settings: &AgentSettings,
        time_zone: Option<chrono_tz::Tz>,
        model: Option<&str>,
    ) -> Result<(AgentId, RunId), QueueRunError> {
        self.queue_chat_turn_with_options(
            chat_id,
            run_key,
            task,
            settings,
            time_zone,
            ChatTurnOptions {
                model,
                replace_paused: None,
            },
        )
    }

    /// Admit a new turn and atomically retire the specified paused turn, if supplied.
    pub fn queue_chat_turn_with_options(
        &mut self,
        chat_id: ChatId,
        run_key: &str,
        task: &str,
        settings: &AgentSettings,
        time_zone: Option<chrono_tz::Tz>,
        options: ChatTurnOptions<'_>,
    ) -> Result<(AgentId, RunId), QueueRunError> {
        let model = options.model;
        let tx = JournalTransaction::begin(&mut self.connection, &self.signals)?;
        if crate::workspace::chat_deleted(tx.sql(), chat_id)? {
            return Err(QueueRunError::Deleted);
        }
        let existing = crate::workspace::find_run(tx.sql(), chat_id, run_key)?;
        let root = crate::workspace::ensure_root(tx.sql(), chat_id)?;
        if let Some((run, agent)) = existing {
            let saved = crate::journal::run_prompt(tx.sql(), run)?;
            // Migrated requests may belong to a previously independent root.
            let (was_root, saved_model): (bool, Option<String>) = tx.sql().query_row(
                "SELECT s.parent_agent_id IS NULL AND s.settings_json IS NOT NULL, r.model_override
                 FROM agent_runs r JOIN agent_sessions s USING(agent_id) WHERE r.run_id=?1",
                [run],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if !was_root || saved.as_deref() != Some(task) || saved_model.as_deref() != model {
                return Err(QueueRunError::Conflict);
            }
            if let Some(requested) = time_zone
                && zone_for_chat(&tx, chat_id)? != requested
            {
                return Err(QueueRunError::Conflict);
            }
            tx.commit()?;
            return Ok((agent, run));
        }
        if let Some(previous) = options.replace_paused {
            retire_paused_turn(&tx, chat_id, previous)?;
        }
        let busy: bool = tx.sql().query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE agent_id=?1 AND status IN ('runnable','waiting'))",
            [root], |row| row.get(0),
        )?;
        if busy {
            return Err(QueueRunError::Busy);
        }
        tx.sql().execute(
            "UPDATE agent_sessions SET time_zone=COALESCE(time_zone,?2),
                                      settings_json=COALESCE(settings_json,?3)
             WHERE agent_id=?1",
            params![
                root,
                time_zone.unwrap_or(chrono_tz::UTC).name(),
                serde_json::to_string(settings).map_err(JournalError::from)?
            ],
        )?;
        if time_zone.is_some() && time_zone != Some(zone_for_chat(&tx, chat_id)?) {
            return Err(QueueRunError::Conflict);
        }
        let run = crate::workspace::insert_run(tx.sql(), chat_id, root, run_key, model)?;
        admit(&tx, run, root, None, task, settings)?;
        tx.commit()?;
        Ok((root, run))
    }

    /// Pause or resume an unfinished root turn and its unfinished children.
    /// Returns false if the named turn is stale or belongs to another chat.
    pub fn set_chat_turn_paused(
        &mut self,
        chat: ChatId,
        run: RunId,
        paused: bool,
    ) -> Result<bool, JournalError> {
        let tx = JournalTransaction::begin(&mut self.connection, &self.signals)?;
        let changed = tx.sql().execute(
            "UPDATE agent_runs SET paused=?3 WHERE chat_id=?1 AND run_id=?2
             AND status IN ('runnable','waiting')
             AND agent_id IN (SELECT agent_id FROM agent_sessions WHERE is_chat_root=1)",
            params![chat, run, paused],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        {
            let mut update_children = tx.sql().prepare_cached(
                "UPDATE agent_runs SET paused=?2 WHERE status IN ('runnable','waiting')
                 AND agent_id IN (SELECT agent_id FROM agent_sessions WHERE spawned_by_run_id=?1)
                 RETURNING run_id",
            )?;
            let mut children = update_children.query(params![run, paused])?;
            while let Some(child) = children.next()? {
                if !paused {
                    tx.mark_ready(child.get(0)?);
                }
            }
        }
        if !paused {
            tx.mark_ready(run);
        }
        tx.commit()?;
        if paused {
            self.signals.pause.notify_waiters();
        }
        Ok(true)
    }

    /// Settings saved for agents that can continue after restart.
    pub fn active_agent_settings(&self) -> Result<Vec<AgentSettings>, JournalError> {
        let mut stmt = self.connection.prepare(
            "SELECT DISTINCT s.settings_json FROM agent_sessions s WHERE s.settings_json IS NOT NULL
             AND (s.is_chat_root=1 OR EXISTS (SELECT 1 FROM agent_runs r WHERE r.agent_id=s.agent_id
                                               AND r.status IN ('runnable','waiting')))",
        )?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .map(|s| Ok(serde_json::from_str(&s?)?))
            .collect()
    }

    /// List each run and its visible messages, along with flags for deleted messages.
    pub fn chat_runs(&self, chat: ChatId) -> Result<Vec<JsonValue>, JournalError> {
        let mut query = self.connection.prepare(
            "SELECT r.agent_id, s.parent_agent_id, r.run_key,
                    CASE WHEN r.paused AND r.status IN ('runnable','waiting') THEN 'paused'
                         WHEN json_extract(last.event_json,'$.kind')='run_stopped' THEN 'stopped'
                         ELSE r.status END,
                    CASE WHEN r.prompt_deleted=0 THEN
                        (SELECT json_extract(event_json, '$.data') FROM run_events
                         WHERE run_id=r.run_id ORDER BY sequence LIMIT 1) ELSE '' END,
                    json_extract(last.event_json, '$.kind'), r.run_id, s.spawned_by_run_id,
                    CASE WHEN r.reply_deleted=0 AND r.status IN ('completed','failed')
                         THEN json_extract(last.event_json, '$.data') END,
                    r.prompt_deleted, r.reply_deleted,
                    (SELECT json_group_array(json_object(
                        'sequence', sequence,
                        'text', COALESCE(json_extract(event_json, '$.data.progress'),
                                          json_extract(event_json, '$.data.response.Progress'),
                                          json_extract(event_json, '$.data.response.ToolCalls.text')),
                        'tool', CASE WHEN json_extract(event_json, '$.kind')='tool_call_started' THEN
                            CASE json_extract(event_json, '$.data.call.name') WHEN 'call_tool' THEN
                                COALESCE(json_extract(event_json, '$.data.call.arguments.tool_name'),
                                         json_extract(event_json, '$.data.call.arguments.name'), 'call_tool')
                            ELSE json_extract(event_json, '$.data.call.name') END END,
                        'child_run', CASE WHEN json_extract(event_json, '$.kind')='tool_call_completed'
                                          AND json_type(event_json, '$.data.value.run_id')='integer'
                                          THEN json_extract(event_json, '$.data.value.run_id') END
                     ) ORDER BY sequence) FROM run_events WHERE run_id=r.run_id AND (
                        json_extract(event_json, '$.kind')='tool_call_started'
                        OR (json_extract(event_json, '$.kind')='tool_call_completed'
                            AND json_type(event_json, '$.data.value.run_id')='integer')
                        OR (json_extract(event_json, '$.kind')='model_call_completed' AND
                            COALESCE(json_extract(event_json, '$.data.progress'),
                                     json_extract(event_json, '$.data.response.Progress'),
                                     json_extract(event_json, '$.data.response.ToolCalls.text')) <> '')
                     )), last.sequence, COALESCE(r.model_override, json_extract(s.settings_json, '$.model'))
             FROM agent_runs r JOIN agent_sessions s USING(agent_id)
             JOIN run_events last ON last.run_id=r.run_id AND last.sequence=(
                 SELECT MAX(sequence) FROM run_events WHERE run_id=r.run_id)
             WHERE r.chat_id=?1 AND r.status<>'reserved' ORDER BY r.run_id",
        )?;
        let mut rows = query.query([chat])?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next()? {
            let activity: JsonValue = serde_json::from_str(&row.get::<_, String>(11)?)?;
            let parent: Option<AgentId> = row.get(1)?;
            let status: String = row.get(3)?;
            runs.push(json!({
                "agent_id": row.get::<_, AgentId>(0)?,
                "run_id": row.get::<_, RunId>(6)?,
                "parent_agent_id": parent,
                "spawned_by_run_id": row.get::<_, Option<RunId>>(7)?,
                "run_key": row.get::<_, String>(2)?,
                "status": status,
                "can_pause": parent.is_none() && matches!(status.as_str(), "runnable" | "waiting" | "paused"),
                "task": row.get::<_, String>(4)?,
                "latest_event": row.get::<_, String>(5)?,
                "outcome": row.get::<_, Option<String>>(8)?,
                "prompt_deleted": row.get::<_, bool>(9)?,
                "reply_deleted": row.get::<_, bool>(10)?,
                "activity": activity,
                "latest_sequence": row.get::<_, u64>(12)?,
                "model": row.get::<_, Option<String>>(13)?,
            }));
        }
        Ok(runs)
    }
}

fn retire_paused_turn(
    tx: &JournalTransaction<'_>,
    chat: ChatId,
    root: RunId,
) -> Result<(), QueueRunError> {
    // Retire only this root and children spawned by this particular turn.
    let mut query = tx.sql().prepare(
        "SELECT r.run_id, (SELECT MAX(sequence) FROM run_events WHERE run_id=r.run_id)
         FROM agent_runs r JOIN agent_sessions s USING(agent_id)
         WHERE r.chat_id=?1 AND r.paused AND r.status IN ('runnable','waiting')
         AND ((s.is_chat_root AND r.run_id=?2) OR s.spawned_by_run_id=?2)
         ORDER BY r.run_id",
    )?;
    let runs = query
        .query_map(params![chat, root], |row| {
            Ok((row.get::<_, RunId>(0)?, row.get::<_, u64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if runs.first().map(|(id, _)| *id) != Some(root) {
        return Err(QueueRunError::NotPaused);
    }
    for (run, sequence) in runs {
        tx.append(run, sequence, &[RunEvent::RunStopped])?;
    }
    Ok(())
}

fn zone_for_chat(tx: &JournalTransaction<'_>, chat: ChatId) -> Result<chrono_tz::Tz, JournalError> {
    let zone: String = tx.sql().query_row(
        "SELECT COALESCE(time_zone,'UTC') FROM agent_sessions WHERE chat_id=?1 AND is_chat_root=1",
        [chat],
        |r| r.get(0),
    )?;
    zone.parse()
        .map_err(|_| JournalError::InvalidWait("invalid saved chat time zone"))
}

fn admit(
    tx: &JournalTransaction<'_>,
    run: RunId,
    agent: AgentId,
    parent: Option<AgentId>,
    task: &str,
    settings: &AgentSettings,
) -> Result<(), JournalError> {
    let tail = crate::journal::tail(tx.sql(), agent)?.map_or(0, |(sequence, _)| sequence);
    if tail != 0 {
        tx.append(run, tail, &[RunEvent::RunStarted(task.to_owned())])?;
        return Ok(());
    }
    let mut instructions = settings.instructions.clone();
    instructions.push_str("\nBefore using tools, give a short public progress update about what you are doing. Use commentary for progress and keep private reasoning private.");
    instructions.push_str(
        "\nRun a script for calculations and data transformations, including filtering rows by \
         field value, applying conditional field updates, and aggregating data. Base your answer \
         on the script's output. Use a short inline script for quick calculations.\n\
         Process the full dataset from a workspace file. Read existing source files directly \
         and save datasets supplied inline to a file before analyzing them. To understand the \
         format, inspect the schema or header first and preview only a small subset of the \
         records when useful. Limit both the record count and total output size. Keep the full \
         dataset and detailed results in workspace files. Bring only schemas, bounded previews, \
         summary statistics, and file paths into model context. Save scripts for large datasets \
         or multi-step calculations in the workspace.\n\
         If script execution is unavailable, tell the user which calculation or transformation \
         could not be run.",
    );
    instructions.push_str("\nAvailable skills:");
    for (name, description) in &settings.catalog {
        if parent.is_none() || name != "agents" {
            instructions.push_str(&format!("\n{name}: {description}"));
        }
    }
    let mut run_details = format!("Your agent ID is {}.", agent.get());
    if let Some(parent) = parent {
        run_details.push_str(&format!(" Your parent agent ID is {}.", parent.get()));
    }
    tx.append(
        run,
        0,
        &[
            RunEvent::RunStarted(task.to_owned()),
            RunEvent::StartupContext {
                instructions,
                run_details,
            },
        ],
    )?;
    Ok(())
}

pub(crate) fn spawn(
    tx: &JournalTransaction<'_>,
    parent: AgentId,
    key: &str,
    task: &str,
) -> Result<JsonValue, JournalError> {
    let (chat, parent_run, saved, model): (ChatId, RunId, String, Option<String>) = tx
        .sql()
        .query_row(
            "SELECT s.chat_id, r.run_id, s.settings_json, r.model_override FROM agent_sessions s
         JOIN agent_runs r USING(agent_id) WHERE s.agent_id=?1 AND s.settings_json IS NOT NULL
         AND s.parent_agent_id IS NULL AND r.status='runnable'",
            [parent],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or(JournalError::InvalidWait("only a root agent can spawn"))?;
    let child =
        crate::workspace::create_session(tx.sql(), chat, false, Some((parent, parent_run)))?;
    let run = crate::workspace::insert_run(tx.sql(), chat, child, key, model.as_deref())?;
    tx.sql().execute(
        "UPDATE agent_sessions SET settings_json=?2 WHERE agent_id=?1",
        params![child, saved],
    )?;
    tx.sql().execute(
        "UPDATE agent_runs SET paused=(SELECT paused FROM agent_runs WHERE run_id=?2) WHERE run_id=?1",
        params![run, parent_run],
    )?;
    admit(
        tx,
        run,
        child,
        Some(parent),
        task,
        &serde_json::from_str(&saved)?,
    )?;
    Ok(json!({"agent_id": child, "run_id": run}))
}

pub(crate) fn finish(
    tx: &JournalTransaction<'_>,
    child: AgentId,
    result: Result<&str, &str>,
) -> Result<(), JournalError> {
    let parent: Option<(AgentId, RunId)> = tx.sql().query_row(
        "SELECT parent_agent_id, spawned_by_run_id FROM agent_sessions WHERE agent_id = ?1 AND parent_agent_id IS NOT NULL",
        [child], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    if let Some((parent, parent_run)) = parent {
        let payload = match result {
            Ok(answer) => json!({"kind":"completed","answer":answer}),
            Err(error) => json!({"kind":"failed","error":error}),
        };
        crate::mailbox::record_sent_message(
            tx,
            &format!("outcome-{}", child.get()),
            child,
            parent,
            crate::mailbox::MessageKind::ChildOutcome(parent_run),
            &payload,
        )?;
    }
    Ok(())
}

/// Spawn a child in the root's chat and immediately return its agent ID.
#[derive(Debug, Clone, Copy)]
pub struct SpawnAgent;

#[async_trait]
impl Tool for SpawnAgent {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "spawn",
            "Start a child agent in this chat with a specific objective. The child starts with \
             its own conversation context and workspace. Include the relevant facts, accessible \
             file paths, and the result you need back. The call returns agent_id and run_id \
             immediately. Continue any independent work, then use mailbox.receive to collect \
             the outcome. Review the result and integrate it into the user’s deliverable.",
            json!({
                "type": "object",
                "properties": {"task": {"type": "string", "minLength": 1}},
                "required": ["task"],
                "additionalProperties": false,
            }),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }
    async fn call(&self, _: &JsonValue) -> Result<JsonValue, ToolError> {
        Err(ToolError::new("spawning requires a journaled root"))
    }
    async fn call_with_output(
        &self,
        _: ToolContext,
        args: &JsonValue,
    ) -> Result<ToolOutput, ToolError> {
        let task = args
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get("task"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::new("expected a nonempty task"))?;
        Ok(ToolOutput::SpawnAgent(task.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_a_turn_covers_children_and_preserves_other_chats() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let chat = ChatId::new_v4();
        let other = ChatId::new_v4();
        let settings =
            serde_json::from_value(json!({"model":"test","max_model_turns":10,"token_budget":100}))
                .unwrap();
        let (parent, root) = store
            .queue_chat_turn(chat, "one", "delegate", &settings, None)
            .unwrap();
        store
            .queue_chat_turn(other, "one", "separate chat", &settings, None)
            .unwrap();
        assert!(!store.set_chat_turn_paused(other, root, true).unwrap());
        assert!(store.set_chat_turn_paused(chat, root, true).unwrap());
        // A spawn already in flight inherits a pause committed before its result.
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        spawn(&tx, parent, "child", "task").unwrap();
        tx.commit().unwrap();
        let statuses = |store: &WorkspaceStore, chat| {
            store
                .chat_runs(chat)
                .unwrap()
                .into_iter()
                .map(|r| r["status"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(statuses(&store, chat), ["paused", "paused"]);
        assert_eq!(statuses(&store, other), ["runnable"]);
        assert!(store.set_chat_turn_paused(chat, root, false).unwrap());
        assert_eq!(statuses(&store, chat), ["runnable", "runnable"]);
        let options = ChatTurnOptions {
            replace_paused: Some(root),
            ..Default::default()
        };
        assert!(matches!(
            store.queue_chat_turn_with_options(chat, "next", "new task", &settings, None, options),
            Err(QueueRunError::NotPaused)
        ));
        store.set_chat_turn_paused(chat, root, true).unwrap();
        store
            .queue_chat_turn_with_options(chat, "next", "new task", &settings, None, options)
            .unwrap();
        assert_eq!(statuses(&store, chat), ["stopped", "stopped", "runnable"]);
        assert!(!store.set_chat_turn_paused(chat, root, false).unwrap());
    }

    #[test]
    fn child_completion_and_parent_wake_commit_together() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let chat = ChatId::new_v4();
        let settings =
            serde_json::from_value(json!({"model":"m","max_model_turns":5,"token_budget":100}))
                .unwrap();
        let (parent, root) = store
            .queue_chat_turn(chat, "root", "delegate", &settings, None)
            .unwrap();
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        let child = spawn(&tx, parent, "child", "task").unwrap();
        let child_run = serde_json::from_value(child["run_id"].clone()).unwrap();
        tx.append(
            root,
            2,
            &[RunEvent::WaitStarted(crate::PendingWait {
                id: "wait-child".into(),
                on: crate::WaitOn::ChildOutcome {
                    from_agent_id: None,
                },
            })],
        )
        .unwrap();
        tx.commit().unwrap();

        // Reject the child's event after its outcome has already woken the parent inside the transaction.
        store
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER interrupt_finish BEFORE INSERT ON run_events
            WHEN json_extract(NEW.event_json, '$.kind')='run_finished'
            BEGIN SELECT RAISE(ABORT, 'interrupted completion'); END;",
            )
            .unwrap();
        let mut ready = store.signals.ready.subscribe();
        let finish = |store: &mut WorkspaceStore| -> Result<(), JournalError> {
            let tx = JournalTransaction::begin(&mut store.connection, &store.signals)?;
            tx.append(child_run, 2, &[RunEvent::RunFinished("done".into())])?;
            tx.commit()
        };
        assert!(finish(&mut store).is_err());
        let runs = store.chat_runs(chat).unwrap();
        assert_eq!(runs[0]["status"], "waiting");
        assert_eq!(runs[1]["status"], "runnable");
        assert!(store.run_mailbox(root, 0).unwrap().is_empty());
        assert!(matches!(
            ready.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));

        store
            .connection
            .execute_batch("DROP TRIGGER interrupt_finish")
            .unwrap();
        finish(&mut store).unwrap();
        assert_eq!(ready.try_recv().unwrap(), root);
        assert_eq!(store.run_mailbox(root, 0).unwrap().len(), 1);
        assert!(matches!(
            finish(&mut store),
            Err(JournalError::RunEnded { .. })
        ));
        assert!(matches!(
            ready.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn spawn_rolls_back_with_parent_result_and_checks_saved_parent_link() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let chat = ChatId::new_v4();
        let settings = serde_json::from_value(json!({
            "model":"test","max_model_turns":10,"token_budget":100
        }))
        .unwrap();
        store
            .queue_chat_turn_with_model(chat, "root", "delegate", &settings, None, Some("selected"))
            .unwrap();
        let mut journal = store.open_journal(chat, "root").unwrap();
        let effect =
            |tx: &JournalTransaction<'_>, parent| spawn(tx, parent, "child-run", "research");
        // The child is inserted before the parent's sequence check in this transaction.
        assert!(matches!(
            journal.commit_tool_result(1, "spawn".into(), effect),
            Err(JournalError::SequenceMismatch { .. })
        ));
        assert_eq!(store.chat_runs(chat).unwrap().len(), 1);
        let mut journal = store.open_journal(chat, "root").unwrap();
        let (_, RunEvent::ToolCallCompleted(result)) = journal
            .commit_tool_result(2, "spawn".into(), effect)
            .unwrap()
        else {
            panic!("expected spawn result")
        };
        let child: AgentId = serde_json::from_value(result.value["agent_id"].clone()).unwrap();
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        let child_model: String = tx
            .sql()
            .query_row(
                "SELECT model_override FROM agent_runs WHERE agent_id=?1",
                [child],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(child_model, "selected");
        assert!(matches!(
            spawn(&tx, child, "nested", "grandchild"),
            Err(JournalError::InvalidWait("only a root agent can spawn"))
        ));
        drop(tx);
        assert_eq!(store.chat_runs(chat).unwrap().len(), 2);
    }
}
