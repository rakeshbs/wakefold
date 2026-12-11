//! Runtime state that gates execution independently of conversation encoding.

use rusqlite::{Connection, OptionalExtension, params};

use super::{JournalError, JournalTransaction, RunEvent};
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
        let Some((_, prefix)) = events.split_last() else {
            return Ok(agent_id);
        };
        if terminal
            || prefix.iter().any(|event| {
                matches!(
                    event,
                    RunEvent::RunFinished(_) | RunEvent::RunFailed(_) | RunEvent::RunStopped
                )
            })
        {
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

pub(super) fn record_transition(
    tx: &JournalTransaction<'_>,
    run_id: RunId,
    agent_id: AgentId,
    sequence: u64,
    event: &RunEvent,
) -> Result<(), JournalError> {
    let sql = tx.sql();
    match event {
        RunEvent::RunStarted(_) => {
            sql.execute(
                "UPDATE agent_runs SET status='runnable' WHERE run_id=?1",
                [run_id],
            )?;
        }
        RunEvent::MailboxMessageSent {
            message_id,
            to_agent_id,
            payload,
        } => {
            crate::mailbox::record_sent_message(
                tx,
                message_id,
                agent_id,
                *to_agent_id,
                crate::mailbox::MessageKind::Message,
                payload,
            )?;
        }
        RunEvent::WaitStarted(wait) => crate::wait::record_wait(tx, run_id, sequence, wait)?,
        RunEvent::Woken { wait_id, .. } => crate::wait::clear_wait(tx, run_id, wait_id)?,
        RunEvent::RunFinished(answer) => {
            finish_run(tx, run_id, "completed")?;
            crate::dynamic::finish(tx, agent_id, Ok(answer))?;
        }
        // The entire turn is retired together. No child outcome needs delivery.
        RunEvent::RunStopped => finish_run(tx, run_id, "failed")?,
        RunEvent::RunFailed(error) => {
            finish_run(tx, run_id, "failed")?;
            crate::dynamic::finish(tx, agent_id, Err(error))?;
        }
        _ => {}
    }
    Ok(())
}

fn finish_run(
    tx: &JournalTransaction<'_>,
    run_id: RunId,
    status: &str,
) -> Result<(), JournalError> {
    tx.sql().execute(
        "UPDATE agent_runs SET status=?2, wait_id=NULL, wait_kind=NULL,
             wake_at_ms=NULL, wait_event_sequence=NULL WHERE run_id=?1",
        params![run_id, status],
    )?;
    Ok(())
}
