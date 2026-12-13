//! Storage for ordered conversation events and replay checkpoints.
//! The caller owns the transaction so a transition and its history commit together.

use std::num::NonZeroUsize;

use rusqlite::{Connection, OptionalExtension, params};

use super::{JournalEntry, JournalError, RunEvent, RunEventPage};
use crate::{AgentId, RunId};

pub(super) struct ConversationStore<'a> {
    connection: &'a Connection,
}

impl<'a> ConversationStore<'a> {
    pub(super) fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    pub(super) fn insert(
        &self,
        agent: AgentId,
        run: RunId,
        sequence: u64,
        event: &RunEvent,
    ) -> Result<(), JournalError> {
        self.connection.prepare_cached(
            "INSERT INTO run_events(agent_id, sequence, run_id, event_json) VALUES (?1, ?2, ?3, ?4)",
        )?.execute(params![agent, sequence, run, serde_json::to_string(event)?])?;
        Ok(())
    }

    pub(super) fn recovery_entries(
        &self,
        agent: AgentId,
        run: RunId,
    ) -> Result<Vec<JournalEntry>, JournalError> {
        let start: u64 = self.connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM run_events
             WHERE agent_id=?1 AND run_id<=?2 AND json_extract(event_json, '$.kind')='compacted'",
            params![agent, run],
            |row| row.get(0),
        )?;
        let mut query = self.connection.prepare_cached(
            "SELECT sequence, event_json, run_id FROM run_events
             WHERE agent_id=?1 AND run_id<=?2 AND sequence>=?3 ORDER BY sequence",
        )?;
        let entries = decode_entries(query.query(params![agent, run, start])?)?;
        Ok(entries)
    }

    pub(super) fn run_page(
        &self,
        run_id: RunId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Option<RunEventPage>, JournalError> {
        let Some((last, terminal)) = run_tail(self.connection, run_id)? else {
            return Ok(None);
        };
        let entries = self.run_entries(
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

    pub(super) fn run_entries(
        &self,
        run_id: RunId,
        sequence: u64,
        limit: i64,
    ) -> Result<Vec<JournalEntry>, JournalError> {
        if sequence >= i64::MAX as u64 {
            return Ok(Vec::new());
        }
        let mut stmt = self.connection.prepare_cached(
            "SELECT sequence, event_json, run_id FROM run_events
             WHERE run_id = ?1 AND sequence > ?2 ORDER BY sequence LIMIT ?3",
        )?;
        decode_entries(stmt.query(params![run_id, sequence, limit])?)
    }

    pub(super) fn agent_entries(
        &self,
        agent: AgentId,
        after: u64,
        limit: NonZeroUsize,
    ) -> Result<Vec<JournalEntry>, JournalError> {
        let Ok(after) = i64::try_from(after) else {
            return Ok(Vec::new());
        };
        let limit = i64::try_from(limit.get()).unwrap_or(i64::MAX);
        let mut query = self.connection.prepare_cached(
            "SELECT sequence, event_json, run_id FROM run_events
         WHERE agent_id=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3",
        )?;
        decode_entries(query.query(params![agent, after, limit])?)
    }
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

pub(super) fn run_tail(
    connection: &Connection,
    run: RunId,
) -> Result<Option<(u64, bool)>, JournalError> {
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

pub(crate) fn turn_context(
    connection: &Connection,
    run: RunId,
) -> Result<Option<crate::JsonValue>, JournalError> {
    // Context immediately follows RunStarted and the optional StartupContext.
    let raw: Option<String> = connection
        .query_row(
            "SELECT event_json -> '$.data' FROM
         (SELECT event_json FROM run_events WHERE run_id=?1 ORDER BY sequence LIMIT 2 OFFSET 1)
         WHERE json_extract(event_json, '$.kind')='turn_context'",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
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
