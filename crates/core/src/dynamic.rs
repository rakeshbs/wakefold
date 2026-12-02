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
        let tx = JournalTransaction::begin(&mut self.connection)?;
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
            "SELECT r.agent_id, s.parent_agent_id, r.run_key, r.status,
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
            runs.push(json!({
                "agent_id": row.get::<_, AgentId>(0)?,
                "run_id": row.get::<_, RunId>(6)?,
                "parent_agent_id": row.get::<_, Option<AgentId>>(1)?,
                "spawned_by_run_id": row.get::<_, Option<RunId>>(7)?,
                "run_key": row.get::<_, String>(2)?,
                "status": row.get::<_, String>(3)?,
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
        let tx = JournalTransaction::begin(&mut store.connection).unwrap();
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
