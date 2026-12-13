//! Journal writes and their post-commit diagnostics.

use std::cell::RefCell;
use std::num::NonZeroUsize;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use super::runtime::record_transition;
use super::{ConversationStore, JournalError, RunEvent, RuntimeStore};
use crate::skill::DISPATCHER;
use crate::workspace::WorkspaceSignals;
use crate::{AgentId, RunId, TokenUsage, ToolCallId};

pub(crate) struct JournalTransaction<'a> {
    transaction: Transaction<'a>,
    traces: RefCell<Vec<EventTrace>>,
    ready: RefCell<Vec<RunId>>,
    signals: &'a WorkspaceSignals,
}

impl<'a> JournalTransaction<'a> {
    pub(crate) fn begin(
        connection: &'a mut Connection,
        signals: &'a WorkspaceSignals,
    ) -> Result<Self, JournalError> {
        Ok(Self {
            transaction: connection.transaction_with_behavior(TransactionBehavior::Immediate)?,
            traces: RefCell::new(Vec::new()),
            ready: RefCell::new(Vec::new()),
            signals,
        })
    }

    pub(crate) fn sql(&self) -> &Transaction<'a> {
        &self.transaction
    }

    pub(crate) fn startup_instructions(
        &self,
        agent: AgentId,
    ) -> Result<Option<String>, JournalError> {
        // Startup context follows the first RunStarted, even after later checkpoints.
        let mut entries =
            ConversationStore::new(&self.transaction).agent_entries(agent, 1, NonZeroUsize::MIN)?;
        Ok(match entries.pop().map(|entry| entry.event) {
            Some(RunEvent::StartupContext { instructions, .. }) => Some(instructions),
            _ => None,
        })
    }

    pub(crate) fn append(
        &self,
        run_id: RunId,
        expected_last_sequence: u64,
        events: &[RunEvent],
    ) -> Result<u64, JournalError> {
        let runtime = RuntimeStore::new(&self.transaction);
        let agent_id = runtime.validate_append(run_id, events)?;
        let conversation = ConversationStore::new(&self.transaction);
        let mut sequence: u64 = self.transaction.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM run_events WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )?;
        if sequence != expected_last_sequence {
            return Err(JournalError::SequenceMismatch {
                expected: expected_last_sequence,
                actual: sequence,
            });
        }
        for event in events {
            sequence += 1;
            if tracing::enabled!(target: "wakefold::journal", tracing::Level::INFO) {
                self.traces
                    .borrow_mut()
                    .push(EventTrace::new(agent_id, run_id, sequence, event));
            }
            record_transition(self, run_id, agent_id, sequence, event)?;
            conversation.insert(agent_id, run_id, sequence, event)?;
            if matches!(event, RunEvent::RunStarted(_) | RunEvent::Woken { .. }) {
                self.mark_ready(run_id);
            }
        }
        Ok(sequence)
    }

    pub(crate) fn mark_ready(&self, run_id: RunId) {
        self.ready.borrow_mut().push(run_id);
    }

    pub(crate) fn commit(self) -> Result<(), JournalError> {
        self.transaction.commit()?;
        for trace in self.traces.into_inner() {
            trace.log();
        }
        for run_id in self.ready.into_inner() {
            // SQLite owns the queue. A missing listener or one that falls
            // behind recovers from saved runnable rows.
            let _ = self.signals.ready.send(run_id);
        }
        Ok(())
    }
}

struct EventTrace {
    agent_id: AgentId,
    run_id: RunId,
    sequence: u64,
    kind: &'static str,
    details: TraceDetails,
}

#[derive(Default)]
struct TraceDetails {
    call_id: Option<ToolCallId>,
    tool: Option<String>,
    skill: Option<String>,
    wait_id: Option<String>,
    wait_source: Option<&'static str>,
    message_id: Option<String>,
    artifact_id: Option<i64>,
    artifact_revision: Option<u64>,
    to_agent_id: Option<AgentId>,
    usage: Option<TokenUsage>,
}

impl EventTrace {
    fn new(agent_id: AgentId, run_id: RunId, sequence: u64, event: &RunEvent) -> Self {
        let mut details = TraceDetails::default();
        let kind = match event {
            RunEvent::StartupContext { .. } => "startup_context",
            RunEvent::RunStarted(_) => "run_started",
            RunEvent::TurnContext(_) => "turn_context",
            RunEvent::ModelCallRequested => "model_call_requested",
            RunEvent::ModelCallCompleted(turn) => {
                details.usage = turn.usage;
                "model_call_completed"
            }
            RunEvent::ToolCallPrepared { call, .. } => {
                details.call_id = Some(call.id.clone());
                let tool = if call.name == DISPATCHER {
                    call.arguments
                        .get("tool_name")
                        .or_else(|| call.arguments.get("name"))
                        .and_then(crate::JsonValue::as_str)
                        .unwrap_or(&call.name)
                } else {
                    &call.name
                };
                details.tool = Some(tool.into());
                "tool_call_started"
            }
            RunEvent::ToolCallCompleted(result) => {
                details.call_id = Some(result.call_id.clone());
                "tool_call_completed"
            }
            RunEvent::ToolCallRejected { call_id, name, .. } => {
                details.call_id = Some(call_id.clone());
                details.tool = Some(name.clone());
                "tool_call_rejected"
            }
            RunEvent::ArtifactPublished(revision) => {
                details.artifact_id = Some(revision.artifact_id);
                details.artifact_revision = Some(revision.revision);
                "artifact_published"
            }
            RunEvent::MailboxMessageSent {
                message_id,
                to_agent_id,
                ..
            } => {
                details.message_id = Some(message_id.clone());
                details.to_agent_id = Some(*to_agent_id);
                "mailbox_message_sent"
            }
            RunEvent::WaitStarted(wait) => {
                details.wait_id = Some(wait.id.clone());
                details.wait_source = Some(wait.on.source());
                "wait_started"
            }
            RunEvent::Woken { wait_id, .. } => {
                details.wait_id = Some(wait_id.clone());
                "woken"
            }
            RunEvent::SkillLoaded(skill) => {
                details.skill = Some(skill.clone());
                "skill_loaded"
            }
            RunEvent::TranscriptCompacted(_) => "compacted",
            RunEvent::RunFinished(_) => "run_finished",
            RunEvent::RunStopped => "run_stopped",
            RunEvent::RunFailed(_) => "run_failed",
        };
        Self {
            agent_id,
            run_id,
            sequence,
            kind,
            details,
        }
    }

    fn log(self) {
        let details = self.details;
        tracing::info!(
            target: "wakefold::journal",
            agent_id = %self.agent_id,
            run_id = %self.run_id,
            sequence = self.sequence,
            event = self.kind,
            call_id = details.call_id.as_ref().map(ToolCallId::as_str),
            tool = details.tool.as_deref(),
            skill = details.skill.as_deref(),
            wait_id = details.wait_id.as_deref(),
            wait_source = details.wait_source,
            message_id = details.message_id.as_deref(),
            artifact_id = details.artifact_id,
            artifact_revision = details.artifact_revision,
            to_agent_id = details.to_agent_id.map(tracing::field::display),
            input_tokens = details.usage.map(|usage| usage.input_tokens),
            output_tokens = details.usage.map(|usage| usage.output_tokens),
            "journal event committed"
        );
    }
}
