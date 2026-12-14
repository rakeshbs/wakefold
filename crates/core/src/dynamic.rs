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
    /// The host could not prepare the new turn's inputs.
    #[error("prepare turn inputs: {0}")]
    Prepare(#[from] std::io::Error),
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

/// A root request, including any host-supplied context for the user message.
#[derive(Debug)]
pub struct ChatTurn<'a> {
    /// Conversation that owns the root agent.
    pub chat_id: ChatId,
    /// Stable identity of this request within the chat.
    pub run_key: &'a str,
    /// Original user text, retained separately from context in history.
    pub prompt: &'a str,
    /// Optional chat time zone, fixed by the first request.
    pub time_zone: Option<chrono_tz::Tz>,
    /// Model selection and paused turn replacement.
    pub options: ChatTurnOptions<'a>,
    /// Small, replayable input descriptions. Include content identities here
    /// when changes to external inputs should invalidate a retry.
    pub context: Option<JsonValue>,
}

/// Resolved configuration saved when admitting a root and inherited by its children.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    pub model: String,
    /// Host instructions for the root and its children, followed by their skill catalog.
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
        self.queue_prepared_chat_turn(
            ChatTurn {
                chat_id,
                run_key,
                prompt: task,
                time_zone,
                options,
                context: None,
            },
            settings,
            |_| Ok(()),
        )
    }

    /// Prepare a new root turn's workspace before making it runnable.
    ///
    /// The callback runs under the writer transaction, after admission checks.
    /// The directories may not exist yet. Keep the callback short and
    /// retry-safe. Filesystem writes survive a failed commit.
    /// Retrying an admitted turn checks its context and skips the callback.
    ///
    /// # Errors
    /// Returns a queue error if admission, preparation or commit fails.
    pub fn queue_prepared_chat_turn(
        &mut self,
        turn: ChatTurn<'_>,
        settings: &AgentSettings,
        prepare: impl FnOnce(&crate::RunWorkspace) -> std::io::Result<()>,
    ) -> Result<(AgentId, RunId), QueueRunError> {
        let ChatTurn {
            chat_id,
            run_key,
            prompt: task,
            time_zone,
            options,
            context,
        } = turn;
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
            if !was_root
                || saved.as_deref() != Some(task)
                || saved_model.as_deref() != model
                || crate::journal::turn_context(tx.sql(), run)? != context
            {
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
        let tail = admit(&tx, run, root, None, task, settings)?;
        if let Some(context) = context {
            tx.append(run, tail, &[RunEvent::TurnContext(context)])?;
        }
        prepare(&crate::RunWorkspace::new(&self.state, chat_id, root))?;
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

fn skill_catalog(settings: &AgentSettings, child: bool) -> String {
    let mut catalog = String::from("\nAvailable skills:");
    for (name, description) in &settings.catalog {
        if !child || name != "agents" {
            catalog.push_str(&format!("\n{name}: {description}"));
        }
    }
    catalog
}

fn admit(
    tx: &JournalTransaction<'_>,
    run: RunId,
    agent: AgentId,
    parent: Option<AgentId>,
    task: &str,
    settings: &AgentSettings,
) -> Result<u64, JournalError> {
    let tail = crate::journal::tail(tx.sql(), agent)?.map_or(0, |(sequence, _)| sequence);
    if tail != 0 {
        return tx.append(run, tail, &[RunEvent::RunStarted(task.to_owned())]);
    }
    let mut instructions = settings.instructions.clone();
    // Older roots saved part of their instructions only in the journal.
    // Remove just the exact root catalog so children get their own skill list.
    if let Some(parent) = parent
        && let Some(saved) = tx.startup_instructions(parent)?
        && let Some(original) = saved.strip_suffix(&skill_catalog(settings, false))
    {
        instructions = original.to_owned();
    }
    instructions.push_str(&skill_catalog(settings, parent.is_some()));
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
    )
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
    fn prepared_inputs_are_bound_to_a_turn_and_skipped_on_retry() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let settings = serde_json::from_value(json!({
            "model":"test", "max_model_turns":10, "token_budget":100
        }))
        .unwrap();
        let chat_id = store.create_chat().unwrap();
        let input = json!({"source":"v1"});
        let turn = |context| ChatTurn {
            chat_id,
            run_key: "prepared",
            prompt: "Read the file",
            time_zone: None,
            options: ChatTurnOptions::default(),
            context,
        };
        let failed = store.queue_prepared_chat_turn(turn(Some(input.clone())), &settings, |_| {
            Err(std::io::Error::other("failed to stage input"))
        });
        assert!(matches!(failed, Err(QueueRunError::Prepare(_))));
        assert!(store.chat_run_summaries(chat_id).unwrap().is_empty());
        let accepted = store
            .queue_prepared_chat_turn(turn(Some(input.clone())), &settings, |workspace| {
                assert!(workspace.chat_root().ends_with(chat_id.to_string()));
                Ok(())
            })
            .unwrap();
        drop(store);
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let runs = store.chat_run_summaries(chat_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].task, "Read the file");
        assert_eq!(runs[0].turn_context.as_ref(), Some(&input));
        assert_eq!(
            store
                .queue_prepared_chat_turn(turn(Some(input)), &settings, |_| panic!(
                    "must not repeat workspace preparation"
                ))
                .unwrap(),
            accepted
        );
        for changed in [None, Some(json!({"source":"v2"}))] {
            assert!(matches!(
                store.queue_prepared_chat_turn(turn(changed), &settings, |_| panic!(
                    "must not prepare a conflicting retry"
                )),
                Err(QueueRunError::Conflict)
            ));
        }
    }

    #[test]
    fn transcript_pages_only_visible_root_messages() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let settings = serde_json::from_value(json!({
            "model":"test", "max_model_turns":10, "token_budget":100
        }))
        .unwrap();
        let chat = store.create_chat().unwrap();
        let (agent, first) = store
            .queue_chat_turn(chat, "a", "hidden", &settings, None)
            .unwrap();
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        let child = spawn(&tx, agent, "child", "internal task").unwrap();
        let child = serde_json::from_value(child["run_id"].clone()).unwrap();
        tx.append(child, 2, &[RunEvent::RunFinished("internal reply".into())])
            .unwrap();
        tx.append(
            first,
            2,
            &[
                RunEvent::TurnContext(json!({"input":"private"})),
                RunEvent::RunFinished("visible answer".into()),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        let (_, second) = store
            .queue_chat_turn(chat, "b", "visible prompt", &settings, None)
            .unwrap();
        let input = json!({"input":"visible"});
        store
            .open_journal(chat, "b")
            .unwrap()
            .append(
                5, // Agent sequences continue across root turns.
                &[
                    RunEvent::TurnContext(input.clone()),
                    RunEvent::RunFinished("hidden reply".into()),
                ],
            )
            .unwrap();
        store
            .connection
            .execute(
                "UPDATE agent_runs SET prompt_deleted=(run_id=?1), reply_deleted=(run_id=?2)",
                params![first, second],
            )
            .unwrap();
        let page = |before| {
            store
                .chat_transcript(chat, before, NonZeroUsize::MIN)
                .unwrap()
        };
        let newer = page(None);
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].run_id, second);
        assert_eq!(newer[0].prompt.as_deref(), Some("visible prompt"));
        assert_eq!(newer[0].turn_context.as_ref(), Some(&input));
        assert!(newer[0].outcome.is_none());
        let older = page(Some(second));
        assert_eq!(older[0].run_id, first);
        assert!(older[0].prompt.is_none() && older[0].turn_context.is_none());
        assert_eq!(older[0].outcome.as_deref(), Some("visible answer"));
        assert!(page(Some(first)).is_empty());
        store.delete_chat(chat).unwrap();
        assert!(
            store
                .chat_transcript(chat, None, NonZeroUsize::MIN)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn children_inherit_the_recorded_instructions_with_their_own_catalog_and_identity() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let settings = serde_json::from_value(json!({
            "model": "test", "max_model_turns": 10, "token_budget": 100,
            "instructions": "Review the order. Check every item.",
            "catalog": {"agents": "Delegate", "orders": "Look up orders"}
        }))
        .unwrap();
        let (parent, root) = store
            .queue_chat_turn(ChatId::new_v4(), "root", "delegate", &settings, None)
            .unwrap();
        // Older versions recorded extra instructions only in the startup event.
        store.connection.execute(
            "UPDATE agent_sessions SET settings_json=json_set(settings_json, '$.instructions', ?2)
             WHERE agent_id=?1",
            params![parent, "Review the order."],
        ).unwrap();
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        let child = spawn(&tx, parent, "child", "check").unwrap();
        tx.commit().unwrap();
        let child_run = serde_json::from_value(child["run_id"].clone()).unwrap();
        for (run, catalog) in [
            (root, "agents: Delegate\norders: Look up orders"),
            (child_run, "orders: Look up orders"),
        ] {
            let page = store
                .run_event_page(run, 1, NonZeroUsize::MIN)
                .unwrap()
                .unwrap();
            let RunEvent::StartupContext {
                instructions,
                run_details,
            } = &page.entries[0].event
            else {
                panic!("expected startup context")
            };
            assert_eq!(
                instructions,
                &format!("Review the order. Check every item.\nAvailable skills:\n{catalog}")
            );
            assert!(run_details.starts_with("Your agent ID is "));
            assert_eq!(
                run_details.contains("Your parent agent ID is "),
                run == child_run
            );
        }
    }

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
    fn saved_chat_title_uses_the_first_visible_prompt_until_named() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(directory.path()).unwrap();
        let settings =
            serde_json::from_value(json!({"model":"m","max_model_turns":5,"token_budget":100}))
                .unwrap();
        let chat = ChatId::new_v4();
        let title = |store: &WorkspaceStore| {
            store
                .saved_chats(None, NonZeroUsize::MIN)
                .unwrap()
                .pop()
                .unwrap()
                .title
        };
        let details = |store: &WorkspaceStore| {
            store
                .saved_chat_details(None, NonZeroUsize::MIN, None)
                .unwrap()
                .pop()
                .unwrap()
        };
        let prefix = "📘".repeat(96);
        let prompt = format!("{prefix} extra");
        let (_, run) = store
            .queue_chat_turn(chat, "first", &prompt, &settings, None)
            .unwrap();
        let initial = details(&store);
        assert!(initial.chat.title.is_none());
        assert_eq!(initial.first_prompt.as_deref(), Some(prompt.as_str()));
        assert_eq!(title(&store).as_deref(), Some(prefix.as_str()));

        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        tx.append(run, 2, &[RunEvent::RunFinished("done".into())])
            .unwrap();
        tx.commit().unwrap();
        store
            .connection
            .execute(
                "UPDATE agent_runs SET prompt_deleted=1 WHERE run_id=?1",
                [run],
            )
            .unwrap();
        assert_eq!(title(&store), None);
        assert!(details(&store).first_prompt.is_none());
        store
            .queue_chat_turn(chat, "next", "Visible request", &settings, None)
            .unwrap();
        assert_eq!(title(&store).as_deref(), Some("Visible request"));
        store.set_chat_title(chat, "Stored title").unwrap();
        assert_eq!(title(&store).as_deref(), Some("Stored title"));
        let named = details(&store);
        assert_eq!(named.first_prompt.as_deref(), Some("Visible request"));
        assert_eq!(named.chat.title.as_deref(), Some("Stored title"));
    }

    #[test]
    fn saved_chat_input_combines_active_waits_only_within_each_chat() {
        use crate::{PendingWait, WaitKind, WaitOn, WakeEvent};

        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let settings =
            serde_json::from_value(json!({"model":"m","max_model_turns":5,"token_budget":100}))
                .unwrap();
        let chat = ChatId::new_v4();
        let (parent, root) = store
            .queue_chat_turn(chat, "root", "delegate", &settings, None)
            .unwrap();
        let tx = JournalTransaction::begin(&mut store.connection, &store.signals).unwrap();
        let child = spawn(&tx, parent, "child", "task").unwrap();
        let child_run = serde_json::from_value(child["run_id"].clone()).unwrap();
        for (run, id, on) in [
            (root, "ask", WaitOn::Message),
            (child_run, "approve", WaitOn::Approval),
        ] {
            tx.append(
                run,
                2,
                &[RunEvent::WaitStarted(PendingWait { id: id.into(), on })],
            )
            .unwrap();
        }
        tx.commit().unwrap();

        let other = store.create_chat().unwrap();
        let page = |store: &WorkspaceStore, before| {
            store
                .saved_chats_with_pending_input(before, NonZeroUsize::MIN)
                .unwrap()
                .pop()
                .unwrap()
        };
        let (newest, input) = page(&store, None);
        assert_eq!(newest.chat_id, other);
        assert!(input.is_none());
        let cursor = Some(newest.root_agent_id);
        let waits = |store: &WorkspaceStore, before| {
            store
                .saved_chat_details(before, NonZeroUsize::MIN, None)
                .unwrap()
                .pop()
                .unwrap()
                .active_waits
        };
        assert!(waits(&store, None).is_empty());
        assert_eq!(
            waits(&store, cursor),
            [WaitKind::Message, WaitKind::Approval]
        );
        let (saved, input) = page(&store, cursor);
        assert_eq!(saved.chat_id, chat);
        assert_eq!(saved.latest_status.as_deref(), Some("message"));
        assert_eq!(input.as_deref(), Some("approval"));
        store.set_chat_turn_paused(chat, root, true).unwrap();
        assert!(page(&store, cursor).1.is_none());
        assert!(waits(&store, cursor).is_empty());
        store.set_chat_turn_paused(chat, root, false).unwrap();
        store
            .resolve_wait("approve", WakeEvent::Approval { approved: true })
            .unwrap();
        assert_eq!(page(&store, cursor).1.as_deref(), Some("message"));
        assert_eq!(waits(&store, cursor), [WaitKind::Message]);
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
