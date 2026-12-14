//! Read the visible state and activity of a chat's runs.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Deserialize, Serialize};

use crate::{AgentId, ChatId, JournalError, JsonValue, RunId, WorkspaceStore};

/// The status shown for a run in chat history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunStatus {
    /// Ready for a driver, or currently executing.
    Runnable,
    /// Suspended until a durable wait resolves.
    Waiting,
    /// Paused by the host.
    Paused,
    /// Finished with an answer.
    Completed,
    /// Ended with an error.
    Failed,
    /// Retired when the user replaced a paused turn.
    Stopped,
}

impl FromSql for RunStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let status =
            serde::de::value::StrDeserializer::<serde::de::value::Error>::new(value.as_str()?);
        Self::deserialize(status).map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// A visible model update, prepared tool, or child-run result in journal order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunActivity {
    /// Agent-wide journal sequence of this entry.
    pub sequence: u64,
    /// Public text from the model.
    pub text: Option<String>,
    // Older journals can contain unvalidated dispatcher arguments.
    #[serde(rename = "tool")]
    reported_tool: Option<JsonValue>,
    // Tools can return any JSON integer. Preserve the original projection even for
    // numbers outside SQLite's signed run-ID range.
    #[serde(rename = "child_run")]
    reported_run: Option<serde_json::Number>,
}

impl RunActivity {
    /// Qualified tool name, or the loader name for a skill load.
    pub fn tool(&self) -> Option<&str> {
        self.reported_tool.as_ref()?.as_str()
    }

    /// Return the reported child run when its number is representable as a workspace ID.
    pub fn child_run(&self) -> Option<RunId> {
        self.reported_run.as_ref()?.as_i64().map(RunId::from)
    }
}

/// The visible messages, status, and activity of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunSummary {
    /// Stable identity of the executing agent.
    pub agent_id: AgentId,
    /// Identity of this turn.
    pub run_id: RunId,
    /// Agent that spawned this agent, for a child run.
    pub parent_agent_id: Option<AgentId>,
    /// Parent turn that spawned this agent.
    pub spawned_by_run_id: Option<RunId>,
    /// Key supplied at admission.
    pub run_key: String,
    /// Current status, including pause and replacement.
    pub status: RunStatus,
    /// Whether the host can change the pause state of this root turn.
    pub can_pause: bool,
    /// Initial prompt, empty after deletion.
    pub task: String,
    /// Host-supplied context for the visible prompt, absent after deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_context: Option<JsonValue>,
    /// Stored kind of the latest journal event.
    pub latest_event: String,
    /// Visible terminal answer or error.
    pub outcome: Option<String>,
    /// Whether the user deleted the prompt.
    pub prompt_deleted: bool,
    /// Whether the user deleted the reply.
    pub reply_deleted: bool,
    /// Public activity in ascending sequence order.
    pub activity: Vec<RunActivity>,
    /// Agent-wide sequence of the latest event in this run.
    pub latest_sequence: u64,
    /// Effective model from the turn override or saved agent settings.
    pub model: Option<String>,
}

/// The visible messages of one root turn, without activity or tool results.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TranscriptTurn {
    /// Identity of the turn.
    pub run_id: RunId,
    /// User message, absent after prompt deletion.
    pub prompt: Option<String>,
    /// Host-supplied context, absent after prompt deletion.
    pub turn_context: Option<JsonValue>,
    /// Terminal answer or error, absent while running or after reply deletion.
    pub outcome: Option<String>,
}

fn turn_context(row: &rusqlite::Row<'_>) -> Result<Option<JsonValue>, JournalError> {
    Ok(row
        .get::<_, Option<String>>("turn_context")?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?)
}

impl WorkspaceStore {
    /// Read a page of root turns, newest first. Use the last run ID as the
    /// exclusive cursor for the next page. Deleted chats return no turns.
    ///
    /// # Errors
    /// Returns a journal error if reading messages or decoding context fails.
    pub fn chat_transcript(
        &self,
        chat: ChatId,
        before: Option<RunId>,
        limit: std::num::NonZeroUsize,
    ) -> Result<Vec<TranscriptTurn>, JournalError> {
        // Share the visibility rules with run summaries. SQLite flattens this
        // projection, skipping the unused activity aggregation and model data.
        let mut query = self.connection.prepare_cached(concat!(
            "SELECT run_id, CASE WHEN NOT prompt_deleted THEN task END, turn_context, outcome FROM (",
            include_str!("workspace/run_summaries.sql"),
            ") WHERE is_chat_root=1 AND run_id <= ?2 ORDER BY run_id DESC LIMIT ?3"
        ))?;
        let through = before.map_or(i64::MAX, |id| id.get().saturating_sub(1));
        let mut rows = query.query(rusqlite::params![chat, through, limit.get()])?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            turns.push(TranscriptTurn {
                run_id: row.get(0)?,
                prompt: row.get(1)?,
                turn_context: turn_context(row)?,
                outcome: row.get(3)?,
            });
        }
        Ok(turns)
    }

    /// Read each visible run in a chat, ordered by run ID.
    ///
    /// # Errors
    /// Returns a journal error if SQLite cannot read the runs or decode their activity.
    pub fn chat_run_summaries(&self, chat: ChatId) -> Result<Vec<RunSummary>, JournalError> {
        let mut query = self.connection.prepare_cached(concat!(
            include_str!("workspace/run_summaries.sql"),
            " ORDER BY r.run_id"
        ))?;
        let mut rows = query.query([chat])?;
        let mut summaries = Vec::new();
        while let Some(row) = rows.next()? {
            let parent_agent_id: Option<AgentId> = row.get("parent_agent_id")?;
            let status = row.get("status")?;
            let activity: String = row.get("activity")?;
            summaries.push(RunSummary {
                agent_id: row.get("agent_id")?,
                run_id: row.get("run_id")?,
                parent_agent_id,
                spawned_by_run_id: row.get("spawned_by_run_id")?,
                run_key: row.get("run_key")?,
                status,
                can_pause: parent_agent_id.is_none()
                    && matches!(
                        status,
                        RunStatus::Runnable | RunStatus::Waiting | RunStatus::Paused
                    ),
                task: row.get("task")?,
                turn_context: turn_context(row)?,
                latest_event: row.get("latest_event")?,
                outcome: row.get("outcome")?,
                prompt_deleted: row.get("prompt_deleted")?,
                reply_deleted: row.get("reply_deleted")?,
                activity: serde_json::from_str(&activity)?,
                latest_sequence: row.get("latest_sequence")?,
                model: row.get("model")?,
            });
        }
        Ok(summaries)
    }

    /// Return the typed summaries in the original JSON format.
    ///
    /// # Errors
    /// Returns a journal error if reading or serializing the summaries fails.
    pub fn chat_runs(&self, chat: ChatId) -> Result<Vec<JsonValue>, JournalError> {
        self.chat_run_summaries(chat)?
            .into_iter()
            .map(|summary| Ok(serde_json::to_value(summary)?))
            .collect()
    }
}
