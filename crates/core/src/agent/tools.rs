//! Prepare tool intent, invoke a handler, and durably record its outcome.

use super::{RunDriver, RunError, RunPhase, await_cancellable, check_cancelled};
use crate::skill::{SkillCall, ToolTarget};
use crate::{
    PendingWait, RunEvent, ToolCall, ToolContext, ToolError, ToolGrant, ToolOutput, ToolResult,
    WaitOn,
};

impl RunDriver<'_, '_, '_> {
    fn tool_grant(&self, name: &str) -> Result<ToolGrant, RunError> {
        self.options
            .tool_grant(name)
            .ok_or_else(|| RunError::ToolAccessDenied {
                name: name.to_owned(),
            })
    }

    pub(super) fn prepare_tool(&self, raw: &ToolCall) -> Result<RunEvent, RunError> {
        let call = match SkillCall::parse(raw) {
            Ok(call) => call,
            Err(error) => return Ok(rejection(raw, &raw.name, error)),
        };
        if matches!(self.phase, RunPhase::Ready)
            && let Err(error) = self.skills.validate_call(call, self.loaded_at_request)
        {
            return Ok(rejection(raw, call.name(), error));
        }
        if let ToolTarget::Qualified { name, arguments } = call.target
            && self.tool_grant(name)? == ToolGrant::RequireApproval
            && matches!(self.phase, RunPhase::Ready)
        {
            if self.journal.is_none() {
                return Err(RunError::WaitRequiresJournal {
                    name: name.to_owned(),
                });
            }
            return Ok(Self::approval_request(name, arguments));
        }
        self.prepared_event(call)
    }

    pub(super) async fn execute_prepared_tool(&mut self) -> Result<(), RunError> {
        let RunPhase::ToolPrepared {
            call,
            tool_call_key,
            approved,
            ..
        } = &self.phase
        else {
            return Err(RunError::InvalidJournal("expected a prepared tool call"));
        };
        let cancellation = self.options.cancellation.as_ref();
        let parsed = SkillCall::parse(call)
            .map_err(|_| RunError::InvalidJournal("invalid prepared tool call"))?;
        let ToolTarget::Qualified { name, arguments } = parsed.target else {
            // A new skill and its definitions must be committed together.
            let events = self
                .skills
                .load_events(call, self.options)
                .unwrap_or_else(|error| vec![rejection(call, parsed.name(), error)]);
            check_cancelled(cancellation)?;
            return self.commit(events).await;
        };

        // The host may have changed its grants since the call was prepared.
        if self.tool_grant(name)? == ToolGrant::RequireApproval && !approved {
            return Err(RunError::ToolApprovalMissingOnResume {
                name: name.to_owned(),
            });
        }
        let context = ToolContext::new(
            self.run_id(),
            cancellation.cloned(),
            self.options.workspace.clone(),
            Some(tool_call_key.clone()),
        );
        let operation = self.skills.call(name, arguments, context);
        let output = match await_cancellable(operation, cancellation).await? {
            Ok(output) => output,
            Err(error) if error.rejected_before_execution() => {
                let event = rejection(call, name, error);
                return self.commit([event]).await;
            }
            Err(source) => {
                return Err(RunError::Tool {
                    name: name.to_owned(),
                    source,
                });
            }
        };
        validate_output(&output, name, self.journal.is_some())?;
        self.commit_tool_outcome(output).await
    }

    async fn commit_tool_outcome(&mut self, output: ToolOutput) -> Result<(), RunError> {
        let RunPhase::ToolPrepared {
            call,
            tool_call_key,
            ..
        } = &self.phase
        else {
            return Err(RunError::InvalidJournal("expected a prepared tool call"));
        };
        match output {
            ToolOutput::Value(value) => {
                let result = ToolResult::new(call.id.clone(), value);
                self.commit([RunEvent::ToolCallCompleted(result)]).await?;
            }
            ToolOutput::SpawnAgent(task) => {
                self.commit_tool_effect(move |tx, id, key, _| {
                    crate::dynamic::spawn(tx, id, key, &task)
                })
                .await?
            }
            ToolOutput::CheckMailbox {
                from_agent_id: sender,
                completion_only,
            } => {
                let run_id = self.run_id().ok_or(RunError::WaitRequiresJournal {
                    name: "mailbox.receive".into(),
                })?;
                self.commit_tool_effect(move |tx, _, _, seq| {
                    Ok(
                        crate::mailbox::take_message(tx, run_id, sender, completion_only, seq)?
                            .unwrap_or(crate::JsonValue::Null),
                    )
                })
                .await?
            }
            ToolOutput::PublishArtifact(publication) => {
                self.publish_artifact(publication, self.options.cancellation.as_ref())
                    .await?;
            }
            ToolOutput::Wait(on) => {
                let wait = PendingWait {
                    id: tool_call_key.clone(),
                    on,
                };
                self.commit([RunEvent::WaitStarted(wait)]).await?;
            }
            ToolOutput::SendMessage {
                to_agent_id,
                payload,
            } => {
                let message_id = tool_call_key.clone();
                self.commit([RunEvent::MailboxMessageSent {
                    message_id,
                    to_agent_id,
                    payload,
                }])
                .await?;
            }
        }
        Ok(())
    }
}

fn validate_output(output: &ToolOutput, name: &str, durable: bool) -> Result<(), RunError> {
    match output {
        ToolOutput::Wait(WaitOn::ToolApproval { .. }) => Err(RunError::Tool {
            name: name.into(),
            source: ToolError::new("tool approval must be requested by a grant before dispatch"),
        }),
        ToolOutput::Wait(_) if !durable => Err(RunError::WaitRequiresJournal { name: name.into() }),
        ToolOutput::PublishArtifact(_) if !durable => {
            Err(RunError::ArtifactRequiresJournal { name: name.into() })
        }
        ToolOutput::SendMessage { .. } if !durable => {
            Err(RunError::MessageRequiresJournal { name: name.into() })
        }
        _ => Ok(()),
    }
}

fn rejection(call: &ToolCall, name: &str, error: ToolError) -> RunEvent {
    RunEvent::ToolCallRejected {
        call_id: call.id.clone(),
        name: name.to_owned(),
        message: error.to_string(),
    }
}
