//! SQLite projection of outstanding waits.

use std::num::NonZeroUsize;
use std::time::SystemTime;

use rusqlite::{OptionalExtension, params};
use serde_json::json;

use super::{WaitOn, WakeEvent, current_millis, deadline_millis};
use crate::journal::JournalTransaction;
use crate::{AgentId, JournalError, JsonValue, PendingWait, RunEvent, RunId, WorkspaceStore};

pub(crate) fn record_transition(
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
        RunEvent::WaitStarted(wait) => {
            let wake_at = match wait.on {
                WaitOn::Timer { wake_at } => Some(
                    deadline_millis(wake_at)
                        .ok_or(JournalError::InvalidWait("timer deadline is out of range"))?,
                ),
                _ => None,
            };
            let updated = sql.execute(
                "UPDATE agent_runs SET status='waiting', wait_id=?2, wait_kind=?3,
                     wake_at_ms=?4, wait_event_sequence=?5 WHERE run_id=?1 AND status='runnable'",
                params![run_id, wait.id, wait.on.source(), wake_at, sequence],
            )?;
            if updated == 0 {
                return Err(JournalError::InvalidWait("run cannot start a wait"));
            }
        }
        RunEvent::Woken { wait_id, .. } => {
            let updated = sql.execute(
                "UPDATE agent_runs SET status='runnable', wait_id=NULL, wait_kind=NULL,
                     wake_at_ms=NULL, wait_event_sequence=NULL WHERE run_id=?1 AND wait_id=?2",
                params![run_id, wait_id],
            )?;
            if updated == 0 {
                return Err(JournalError::InvalidWait("no matching pending wait"));
            }
        }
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

impl WorkspaceStore {
    /// Deliver an event to a pending wait with the matching identifier and source.
    ///
    /// Returns whether the event was recorded. Repeated, unmatched, or late
    /// deliveries return false. A recorded event makes the run ready to resume.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the transaction cannot be committed.
    pub fn resolve_wait(&mut self, wait_id: &str, event: WakeEvent) -> Result<bool, JournalError> {
        let tx = JournalTransaction::begin(&mut self.connection)?;
        let pending = resolve_in_transaction(&tx, wait_id, event)?;
        tx.commit()?;
        let recorded = acknowledge(pending);
        if recorded {
            self.scheduler_wake.notify_waiters();
        }
        Ok(recorded)
    }

    pub(super) fn resolve_waits(
        &mut self,
        events: impl Iterator<Item = (String, WakeEvent)>,
    ) -> Result<Vec<bool>, JournalError> {
        let tx = JournalTransaction::begin(&mut self.connection)?;
        let pending = events
            .map(|(id, event)| resolve_in_transaction(&tx, &id, event))
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit()?;
        let recorded: Vec<_> = pending.into_iter().map(acknowledge).collect();
        if recorded.contains(&true) {
            self.scheduler_wake.notify_waiters();
        }
        Ok(recorded)
    }

    /// Find recorded tool approval requests, including requests saved before a restart.
    ///
    /// Each pair contains the requesting agent's stable ID and the wait to pass
    /// to [`Self::resolve_wait`] by ID when a person makes a decision.
    ///
    /// # Errors
    ///
    /// Returns a journal error if an approval cannot be read or decoded.
    pub fn pending_tool_approvals(&self) -> Result<Vec<(AgentId, PendingWait)>, JournalError> {
        let mut query = self.connection.prepare_cached(
            "SELECT rw.agent_id, e.event_json FROM agent_runs rw
             JOIN run_events e ON e.run_id = rw.run_id AND e.sequence = rw.wait_event_sequence
             WHERE rw.wait_kind = 'tool_approval'
             ORDER BY rw.agent_id",
        )?;
        let mut rows = query.query([])?;
        let mut approvals = Vec::new();
        while let Some(row) = rows.next()? {
            let value: String = row.get(1)?;
            match serde_json::from_str(&value)? {
                RunEvent::WaitStarted(
                    wait @ PendingWait {
                        on: WaitOn::ToolApproval { .. },
                        ..
                    },
                ) => {
                    approvals.push((row.get(0)?, wait));
                }
                _ => return Err(JournalError::InvalidWait("expected a saved tool approval")),
            }
        }
        Ok(approvals)
    }

    /// Resolve up to `limit` timers due at or before `now`.
    ///
    /// The returned count includes timers resolved in this transaction.
    ///
    /// # Errors
    ///
    /// Returns a journal error if the transaction cannot be committed.
    pub fn wake_due_timers(
        &mut self,
        now: SystemTime,
        limit: NonZeroUsize,
    ) -> Result<usize, JournalError> {
        let tx = JournalTransaction::begin(&mut self.connection)?;
        let due = {
            let mut query = tx.sql().prepare_cached(
                "SELECT run_id, wait_event_sequence, wait_id, wake_at_ms FROM agent_runs
                WHERE wake_at_ms IS NOT NULL AND wake_at_ms <= ?1
                ORDER BY wake_at_ms, run_id LIMIT ?2",
            )?;
            let now = current_millis(now);
            let limit = i64::try_from(limit.get()).unwrap_or(i64::MAX);
            query
                .query_map(params![now, limit], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, i64>(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        let count = due.len();
        for (run_id, sequence, wait_id, wake_at_ms) in due {
            let payload = json!({ "wake_at_unix_ms": wake_at_ms });
            record_wake(&tx, run_id, sequence, wait_id, payload)?;
        }
        tx.commit()?;
        Ok(count)
    }
}

struct ResolvedWait {
    run_id: RunId,
    approval: Option<(AgentId, String, bool)>,
}

fn resolve_in_transaction(
    tx: &JournalTransaction<'_>,
    wait_id: &str,
    event: WakeEvent,
) -> Result<Option<ResolvedWait>, JournalError> {
    let approval = match &event {
        WakeEvent::Approval { approved } => Some(*approved),
        _ => None,
    };
    let (source, payload) = event.into_result();
    let pending: Option<(RunId, AgentId, u64)> = tx
        .sql()
        .query_row(
            "SELECT run_id, agent_id, wait_event_sequence FROM agent_runs
             WHERE wait_id = ?1
               AND (wait_kind = ?2 OR (?2 = 'approval' AND wait_kind = 'tool_approval'))",
            params![wait_id, source],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((run_id, agent_id, sequence)) = pending else {
        return Ok(None);
    };
    record_wake(tx, run_id, sequence, wait_id.into(), payload)?;
    crate::trace_resume(run_id, "wake_commit_begin");
    Ok(Some(ResolvedWait {
        run_id,
        approval: approval.map(|approved| (agent_id, wait_id.to_owned(), approved)),
    }))
}

fn acknowledge(pending: Option<ResolvedWait>) -> bool {
    let Some(wait) = pending else {
        return false;
    };
    crate::trace_resume(wait.run_id, "wake_commit_end");
    if let Some((agent_id, wait_id, approved)) = wait.approval {
        tracing::info!(target: "wakefold::journal", %agent_id, wait_id, approved, "approval decision committed");
    }
    true
}

fn record_wake(
    tx: &JournalTransaction<'_>,
    run_id: RunId,
    sequence: u64,
    wait_id: String,
    payload: JsonValue,
) -> Result<(), JournalError> {
    tx.append(run_id, sequence, &[RunEvent::Woken { wait_id, payload }])?;
    Ok(())
}
