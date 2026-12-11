//! Runtime state that gates execution independently of conversation encoding.

use rusqlite::{Connection, OptionalExtension};

use super::{JournalError, RunEvent};
use crate::{AgentId, RunId};

pub(super) struct RuntimeStore<'a> {
    connection: &'a Connection,
}

impl<'a> RuntimeStore<'a> {
    pub(super) fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    pub(super) fn validate_append(
        &self,
        run_id: RunId,
        events: &[RunEvent],
    ) -> Result<AgentId, JournalError> {
        let (agent_id, terminal, paused): (AgentId, bool, bool) = self.connection.query_row(
            "SELECT agent_id, status IN ('completed','failed'), paused FROM agent_runs WHERE run_id=?1",
            [run_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if terminal && !events.is_empty() {
            return Err(JournalError::RunEnded { run_id });
        }
        // Serialize dispatch with Stop. A tool already prepared can still checkpoint its result.
        if paused
            && events.iter().any(|event| {
                matches!(
                    event,
                    RunEvent::ToolCallPrepared { .. }
                        | RunEvent::ModelCallRequested
                        | RunEvent::RunFinished(_)
                )
            })
        {
            return Err(JournalError::Paused);
        }
        Ok(agent_id)
    }

    pub(crate) fn check_pause(&self, run: RunId) -> Result<(), JournalError> {
        let paused: bool = self
            .connection
            .prepare_cached("SELECT paused FROM agent_runs WHERE run_id=?1")?
            .query_row([run], |row| row.get(0))?;
        if paused {
            Err(JournalError::Paused)
        } else {
            Ok(())
        }
    }

    pub(crate) fn time_zone(&self, run: RunId) -> Result<chrono_tz::Tz, JournalError> {
        let zone: Option<String> = self
            .connection
            .query_row(
                "SELECT s.time_zone FROM agent_runs r JOIN agent_sessions s USING(chat_id)
             WHERE r.run_id=?1 AND s.is_chat_root=1",
                [run],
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
}
