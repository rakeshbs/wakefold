//! Apply run events and resume execution from the latest journal checkpoint.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    Action, RunError, RunOptions, RunUsage, await_cancellable, next_action, record_call_ids,
};
use crate::context::Compaction;
use crate::skill::{LOADER, RunSkills};
use crate::{
    AgentId, ArtifactPublication, CancellationToken, JournalError, JsonValue, Message,
    ModelResponse, ModelTurn, PendingWait, RunEvent, RunId, RunJournal, ToolCall, ToolCallId,
    ToolError, ToolRecovery, ToolResult, WaitOn,
};

/// A durable model-call boundary containing the compacted transcript and run bookkeeping.
///
/// The transcript retains the tool definitions returned by `load_skill`.
/// On resume, the saved skill names identify the handlers to restore from the host's catalog.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunCheckpoint {
    state: RunState,
    #[serde(rename = "loaded_skills")]
    loaded_skill_names: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct RunState {
    pub messages: Vec<Message>,
    #[serde(rename = "assistant_context")]
    pub assistant_replay_data: Vec<Option<JsonValue>>,
    used_call_ids: HashSet<ToolCallId>,
    pub model_turns: usize,
    pub usage: RunUsage,
    #[serde(default)]
    pub rejected_tool_turns: usize,
    #[serde(default)]
    rejected_tool_in_turn: bool,
}

impl RunState {
    fn record_model_turn(
        &mut self,
        turn: ModelTurn,
        options: &RunOptions,
        historical: bool,
    ) -> Result<(), RunError> {
        let response = turn.response;
        if let crate::ModelResponse::ToolCalls { text, calls } = &response
            && calls.is_empty()
            && text.as_deref().is_none_or(str::is_empty)
        {
            return Err(
                crate::ProviderError::new("provider returned neither tool calls nor text").into(),
            );
        }
        self.usage.record(turn.usage)?;
        self.model_turns += 1;
        if !self.rejected_tool_in_turn {
            self.rejected_tool_turns = 0;
        }
        self.rejected_tool_in_turn = false;
        if !historical
            && self.model_turns < options.max_model_turns
            && !response.tool_calls().is_empty()
        {
            self.usage.check_budget(options.token_budget)?;
            record_call_ids(response.tool_calls(), &mut self.used_call_ids)?;
        }
        self.messages.push(Message::Assistant(response));
        self.assistant_replay_data.push(turn.replay_data);
        Ok(())
    }
}

pub(super) enum RunPhase {
    Ready,
    ModelRequested,
    ToolPrepared {
        call: ToolCall,
        recovery: ToolRecovery,
        tool_call_key: String,
        approved: bool,
    },
    Waiting {
        call_id: ToolCallId,
        wait: PendingWait,
    },
    ToolApproved,
    Finished(String),
    Failed(String),
    Stopped,
}

/// Fresh and resumed runs advance through the same event transitions.
pub(super) struct RunDriver<'a, 'db, 'skills> {
    pub(super) journal: Option<&'a mut RunJournal<'db>>,
    pub(super) tail: u64,
    options: &'a RunOptions,
    pub state: RunState,
    pub skills: RunSkills<'skills>,
    /// A skill loaded by a call in a batch becomes available to the next model turn.
    pub loaded_at_request: usize,
    pub phase: RunPhase,
    pub time_zone: chrono_tz::Tz,
}

impl<'a, 'db, 'skills> RunDriver<'a, 'db, 'skills> {
    pub fn open(
        prompt: String,
        mut journal: Option<&'a mut RunJournal<'db>>,
        skills: RunSkills<'skills>,
        options: &'a RunOptions,
    ) -> Result<Self, RunError> {
        let (entries, run_id, time_zone) = match &mut journal {
            Some(journal) => {
                if journal.prompt()?.is_some_and(|original| original != prompt) {
                    return Err(RunError::ResumePromptMismatch);
                }
                crate::trace_resume(journal.run_id, "journal_read_begin");
                let entries = journal.recovery_entries()?;
                crate::trace_resume(journal.run_id, "journal_read_end");
                (entries, Some(journal.run_id), journal.time_zone()?)
            }
            None => (Vec::new(), None, chrono_tz::UTC),
        };
        let mut run = Self {
            journal,
            tail: 0,
            options,
            state: RunState::default(),
            skills,
            loaded_at_request: 0,
            phase: RunPhase::Ready,
            time_zone,
        };
        if entries.is_empty() {
            run.commit([RunEvent::RunStarted(prompt)])?;
            return Ok(run);
        }
        for entry in entries {
            run.apply(entry.event, Some(entry.run_id) != run_id)?;
            run.tail = entry.sequence;
        }
        if let RunPhase::ToolPrepared { call, recovery, .. } = &run.phase {
            // The scheduler may have read its ready list just before Stop.
            if let Some(journal) = run.journal.as_deref() {
                journal.check_pause()?;
            }
            if *recovery != ToolRecovery::RetryAfterCrash
                || run.skills.recovery(call).ok() != Some(ToolRecovery::RetryAfterCrash)
            {
                return Err(RunError::ToolOutcomeUnknown {
                    id: call.id.clone(),
                    name: run.skills.target_name(call).to_owned(),
                });
            }
        }
        Ok(run)
    }

    pub fn run_id(&self) -> Option<RunId> {
        self.journal.as_ref().map(|journal| journal.run_id)
    }

    fn restore_skill(&mut self, name: &str, historical: bool) -> Result<(), RunError> {
        match self.skills.activate(name) {
            Err(RunError::MissingSkillOnResume { .. }) if historical => Ok(()),
            result => result,
        }
    }

    pub fn prepare_tool_call(&mut self, call: ToolCall) -> Result<(), RunError> {
        let recovery = self
            .skills
            .recovery(&call)
            .map_err(|source| RunError::Tool {
                name: call.name.clone(),
                source,
            })?;
        self.commit([RunEvent::ToolCallPrepared {
            call,
            recovery,
            tool_call_key: new_event_id(),
        }])
    }

    pub fn tool_rejection(&self, call: &ToolCall, error: ToolError) -> RunEvent {
        RunEvent::ToolCallRejected {
            call_id: call.id.clone(),
            name: self.skills.target_name(call).to_owned(),
            message: error.to_string(),
        }
    }

    pub fn approval_request(&self, call: &ToolCall) -> Result<RunEvent, RunError> {
        let (name, arguments) =
            self.skills
                .dispatch_arguments(call)
                .map_err(|source| RunError::Tool {
                    name: call.name.clone(),
                    source,
                })?;
        Ok(RunEvent::WaitStarted(PendingWait {
            id: new_event_id(),
            on: WaitOn::ToolApproval {
                tool_name: name.to_owned(),
                arguments: arguments.clone(),
            },
        }))
    }

    pub fn tool_call_key(&self) -> Option<&str> {
        match &self.phase {
            RunPhase::ToolPrepared { tool_call_key, .. } => Some(tool_call_key),
            _ => None,
        }
    }

    pub fn compact(
        &mut self,
        compaction: Compaction<'_>,
        summary: ModelTurn,
    ) -> Result<(), RunError> {
        // Move the transcript into the checkpoint so compaction needs no second copy.
        let mut state = std::mem::take(&mut self.state);
        state.usage.record(summary.usage)?;
        compaction.apply(
            summary.response,
            &mut state.messages,
            &mut state.assistant_replay_data,
        )?;
        self.commit([RunEvent::TranscriptCompacted(RunCheckpoint {
            state,
            loaded_skill_names: self.skills.loaded().to_vec(),
        })])
    }

    pub async fn publish_artifact(
        &mut self,
        publication: ArtifactPublication,
        cancellation: Option<&CancellationToken>,
    ) -> Result<(), RunError> {
        let RunPhase::ToolPrepared {
            call,
            tool_call_key,
            ..
        } = &self.phase
        else {
            return Err(RunError::InvalidJournal(
                "publication requires a prepared tool call",
            ));
        };
        let journal =
            self.journal
                .as_deref_mut()
                .ok_or_else(|| RunError::ArtifactRequiresJournal {
                    name: self.skills.target_name(call).to_owned(),
                })?;
        journal.validate_artifact_target(&publication)?;
        let copy = await_cancellable(
            publication.save_copy(
                &journal.workspace,
                &journal.artifact_directory,
                tool_call_key,
            ),
            cancellation,
        )
        .await??;
        let (sequence, events) = journal.commit_artifact(self.tail, call.id.clone(), copy)?;
        self.tail = sequence;
        for event in events {
            self.apply(event, false)?;
        }
        Ok(())
    }

    pub fn commit_tool_effect(
        &mut self,
        effect: impl FnOnce(
            &crate::journal::JournalTransaction<'_>,
            AgentId,
            &str,
            u64,
        ) -> Result<JsonValue, crate::JournalError>,
    ) -> Result<(), RunError> {
        let RunPhase::ToolPrepared {
            call,
            tool_call_key,
            ..
        } = &self.phase
        else {
            return Err(RunError::InvalidJournal("expected prepared tool"));
        };
        let journal = self
            .journal
            .as_mut()
            .ok_or(RunError::InvalidJournal("tool requires a durable journal"))?;
        let (sequence, event) =
            journal.commit_tool_result(self.tail, call.id.clone(), |tx, id| {
                effect(tx, id, tool_call_key, self.tail + 1)
            })?;
        self.tail = sequence;
        self.apply(event, false)
    }

    pub fn complete_model_turn(&mut self, turn: ModelTurn) -> Result<(), RunError> {
        let mut usage = self.state.usage;
        if let Some(journal) = &mut self.journal
            && let ModelResponse::Final(answer) = &turn.response
            // A reply that fails usage validation must never mark the run completed.
            && usage.record(turn.usage).is_ok()
            && !self.options.cancellation.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            let finish = RunEvent::RunFinished(answer.clone());
            let events = [RunEvent::ModelCallCompleted(turn), finish];
            match journal.append(self.tail, &events) {
                Ok(tail) => {
                    self.tail = tail;
                    for event in events {
                        self.apply(event, false)?;
                    }
                    return Ok(());
                }
                Err(JournalError::Paused) => {
                    // Pause won the writer lock. Preserve the reply so Resume
                    // can finish the run without calling the provider again.
                    let [reply, _] = events;
                    return self.commit([reply]);
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.commit([RunEvent::ModelCallCompleted(turn)])
    }

    pub fn commit(
        &mut self,
        events: impl AsRef<[RunEvent]> + IntoIterator<Item = RunEvent>,
    ) -> Result<(), RunError> {
        let mailbox_wake = if let Some(journal) = &mut self.journal {
            let (sequence, wake) = journal.append_with_mailbox_wake(self.tail, events.as_ref())?;
            self.tail = sequence;
            wake
        } else {
            None
        };
        for event in events.into_iter().chain(mailbox_wake) {
            self.apply(event, false)?;
        }
        Ok(())
    }

    fn apply(&mut self, event: RunEvent, historical: bool) -> Result<(), RunError> {
        let action = || next_action(&self.state.messages, usize::MAX);
        self.phase = match (&self.phase, event) {
            (RunPhase::Ready, RunEvent::RunStarted(prompt)) if self.state.messages.is_empty() => {
                self.state.messages.push(Message::User(prompt));
                RunPhase::Ready
            }
            (
                RunPhase::Finished(_) | RunPhase::Failed(_) | RunPhase::Stopped,
                RunEvent::RunStarted(prompt),
            ) => {
                if matches!(self.phase, RunPhase::Failed(_) | RunPhase::Stopped)
                    && matches!(action(), Some(Action::Finish(_) | Action::RunTool(_)))
                {
                    // An unfinished model exchange stays in the audit journal.
                    // Drop it from the next provider request so every call has a result.
                    let mut last = self.state.messages.len();
                    while matches!(self.state.messages.get(last - 1), Some(Message::Tool(_))) {
                        last -= 1;
                    }
                    self.state.messages.truncate(last - 1);
                    self.state.assistant_replay_data.pop();
                }
                self.state.model_turns = 0;
                self.state.usage = RunUsage::default();
                self.state.used_call_ids.clear();
                self.state.rejected_tool_turns = 0;
                self.state.rejected_tool_in_turn = false;
                self.state.messages.push(Message::User(prompt));
                RunPhase::Ready
            }
            (
                RunPhase::Ready,
                RunEvent::StartupContext {
                    instructions,
                    run_details,
                },
            ) if matches!(self.state.messages.as_slice(), [Message::User(_)]) => {
                self.state
                    .messages
                    .insert(0, Message::Developer(instructions));
                self.state
                    .messages
                    .push(Message::Developer(without_legacy_date(run_details)));
                RunPhase::Ready
            }
            (RunPhase::Ready, RunEvent::TranscriptCompacted(snapshot)) => {
                for name in snapshot.loaded_skill_names {
                    self.restore_skill(&name, historical)?;
                }
                self.state = snapshot.state;
                if let Some(Message::Developer(details)) = self.state.messages.get_mut(2)
                    && details.starts_with("Start date: ")
                {
                    *details = without_legacy_date(std::mem::take(details));
                }
                RunPhase::Ready
            }
            (RunPhase::Ready, RunEvent::ModelCallRequested)
                if matches!(action(), Some(Action::CallModel)) =>
            {
                RunPhase::ModelRequested
            }
            (RunPhase::ModelRequested, RunEvent::ModelCallCompleted(turn)) => {
                self.loaded_at_request = self.skills.loaded().len();
                self.state
                    .record_model_turn(turn, self.options, historical)?;
                RunPhase::Ready
            }
            (
                RunPhase::Ready | RunPhase::ToolPrepared { .. },
                RunEvent::ToolCallRejected {
                    call_id, message, ..
                },
            ) if matches!(action(), Some(Action::RunTool(call)) if call.id == call_id) => {
                self.state.messages.push(Message::Tool(ToolResult::new(call_id, json!({
                    "error": { "code": "invalid_tool_call", "message": message, "executed": false }
                }))));
                if !self.state.rejected_tool_in_turn {
                    self.state.rejected_tool_turns += 1;
                    self.state.rejected_tool_in_turn = true;
                }
                RunPhase::Ready
            }
            (
                phase @ (RunPhase::Ready | RunPhase::ToolApproved),
                RunEvent::ToolCallPrepared {
                    call,
                    recovery,
                    tool_call_key,
                },
            ) if !tool_call_key.is_empty()
                && matches!(action(), Some(Action::RunTool(expected)) if expected == &call) =>
            {
                RunPhase::ToolPrepared {
                    call,
                    recovery,
                    tool_call_key,
                    approved: matches!(phase, RunPhase::ToolApproved),
                }
            }
            (RunPhase::ToolPrepared { call, .. }, RunEvent::SkillLoaded(name))
                if call.name == LOADER && call.arguments["name"].as_str() == Some(&name) =>
            {
                self.restore_skill(&name, historical)?;
                return Ok(());
            }
            (RunPhase::ToolPrepared { call, .. }, RunEvent::ArtifactPublished(_))
                if call.name != LOADER =>
            {
                return Ok(());
            }
            (RunPhase::ToolPrepared { call, .. }, RunEvent::ToolCallCompleted(result))
                if call.id == result.call_id =>
            {
                if call.name == LOADER
                    && !call.arguments["name"].as_str().is_some_and(|name| {
                        (historical || self.skills.is_loaded(name))
                            && result.value["loaded"].as_str() == Some(name)
                            && result.value["tools"].is_array()
                    })
                {
                    return Err(RunError::InvalidJournal(
                        "loader result does not match the activated skill",
                    ));
                }
                self.state.messages.push(Message::Tool(result));
                RunPhase::Ready
            }
            (
                RunPhase::ToolPrepared {
                    call,
                    tool_call_key,
                    ..
                },
                RunEvent::MailboxMessageSent {
                    message_id,
                    to_agent_id,
                    ..
                },
            ) if call.name != LOADER && message_id == *tool_call_key => {
                self.state.messages.push(Message::Tool(ToolResult::new(
                    call.id.clone(),
                    json!({ "message_id": message_id, "to_agent_id": to_agent_id }),
                )));
                RunPhase::Ready
            }
            (RunPhase::Ready, RunEvent::WaitStarted(wait)) => {
                let (
                    WaitOn::ToolApproval {
                        tool_name,
                        arguments,
                    },
                    Some(Action::RunTool(call)),
                ) = (&wait.on, action())
                else {
                    return Err(RunError::InvalidJournal(
                        "expected an approval for the next tool call",
                    ));
                };
                if wait.id.is_empty()
                    || self.skills.dispatch_arguments(call).ok()
                        != Some((tool_name.as_str(), arguments))
                {
                    return Err(RunError::InvalidJournal(
                        "approval does not match the next tool call",
                    ));
                }
                RunPhase::Waiting {
                    call_id: call.id.clone(),
                    wait,
                }
            }
            (
                RunPhase::ToolPrepared {
                    call,
                    tool_call_key,
                    ..
                },
                RunEvent::WaitStarted(wait),
            ) if call.name != LOADER
                && !matches!(wait.on, WaitOn::ToolApproval { .. })
                && wait.id == *tool_call_key =>
            {
                RunPhase::Waiting {
                    call_id: call.id.clone(),
                    wait,
                }
            }
            (RunPhase::Waiting { call_id, wait }, RunEvent::Woken { wait_id, payload })
                if wait.id == wait_id =>
            {
                if matches!(wait.on, WaitOn::ToolApproval { .. }) {
                    match payload["approved"].as_bool() {
                        Some(true) => {
                            self.phase = RunPhase::ToolApproved;
                            return Ok(());
                        }
                        Some(false) => {}
                        None => {
                            return Err(RunError::InvalidJournal("invalid tool approval decision"));
                        }
                    }
                }
                self.state
                    .messages
                    .push(Message::Tool(ToolResult::new(call_id.clone(), payload)));
                RunPhase::Ready
            }
            (RunPhase::Ready, RunEvent::RunFinished(answer)) if matches!(action(), Some(Action::Finish(expected)) if expected == answer) => {
                RunPhase::Finished(answer)
            }
            (phase, RunEvent::RunStopped)
                if !matches!(
                    phase,
                    RunPhase::Finished(_) | RunPhase::Failed(_) | RunPhase::Stopped
                ) =>
            {
                RunPhase::Stopped
            }
            (phase, RunEvent::RunFailed(error))
                if !matches!(
                    phase,
                    RunPhase::Finished(_)
                        | RunPhase::Failed(_)
                        | RunPhase::Stopped
                        | RunPhase::Waiting { .. }
                ) =>
            {
                RunPhase::Failed(error)
            }
            _ => return Err(RunError::InvalidJournal("unexpected event at run boundary")),
        };
        Ok(())
    }
}

fn new_event_id() -> String {
    format!("wakefold-{:032x}", rand::random::<u128>())
}

// v1 saved a start date alongside the agent identity. Preserve the event,
// but leave that old date out of the reconstructed provider transcript.
fn without_legacy_date(details: String) -> String {
    match details
        .strip_prefix("Start date: ")
        .and_then(|s| s.split_once(". Your agent ID is "))
    {
        Some((_, identity)) => format!("Your agent ID is {identity}"),
        None => details,
    }
}
