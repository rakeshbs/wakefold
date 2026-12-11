//! Prepare tool intent, invoke a handler, and durably record its outcome.

use super::{RunDriver, RunError, RunOptions, RunPhase, await_cancellable};
use crate::skill::{RunSkills, SkillCall, ToolExecution, ToolTarget};
use crate::{PendingWait, RunEvent, ToolCall, ToolContext, ToolError, ToolGrant};

impl RunDriver<'_, '_, '_> {
    pub(super) fn before_tool(&self, call: SkillCall<'_>) -> Result<Option<RunEvent>, RunError> {
        let options = self.options;
        if matches!(self.phase, RunPhase::Ready)
            && let Err(error) = self.skills.validate_call(call, self.loaded_at_request)
        {
            let rejection = rejection(call.raw, call.name(), error);
            return Ok(Some(rejection));
        }
        if let ToolTarget::Qualified { name, arguments } = call.target {
            let grant = options
                .tool_grant(name)
                .ok_or_else(|| RunError::ToolAccessDenied {
                    name: name.to_owned(),
                })?;
            if grant == ToolGrant::RequireApproval {
                match self.phase {
                    RunPhase::Ready => {
                        if self.journal.is_none() {
                            return Err(RunError::WaitRequiresJournal {
                                name: name.to_owned(),
                            });
                        }
                        let request = Self::approval_request(name, arguments);
                        return Ok(Some(request));
                    }
                    RunPhase::ToolPrepared {
                        approved: false, ..
                    } => {
                        return Err(RunError::ToolApprovalMissingOnResume {
                            name: name.to_owned(),
                        });
                    }
                    _ => {}
                }
            }
        }
        if matches!(self.phase, RunPhase::Ready | RunPhase::ToolApproved) {
            return self.prepared_event(call).map(Some);
        }
        Ok(None)
    }

    pub(super) async fn commit_tool_outcome(
        &mut self,
        execution: ToolExecution,
    ) -> Result<(), RunError> {
        let RunPhase::ToolPrepared { tool_call_key, .. } = &self.phase else {
            return Err(RunError::InvalidJournal("expected a prepared tool call"));
        };
        let cancellation = self.options.cancellation.as_ref();
        match execution {
            ToolExecution::SpawnAgent(task) => {
                self.commit_tool_effect(move |tx, id, key, _| {
                    crate::dynamic::spawn(tx, id, key, &task)
                })
                .await?
            }
            ToolExecution::CheckMailbox {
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
            ToolExecution::Completed(events) => self.commit(events).await?,
            ToolExecution::PublishArtifact(publication) => {
                self.publish_artifact(publication, cancellation).await?;
            }
            ToolExecution::Waiting(on) => {
                let wait = PendingWait {
                    id: tool_call_key.clone(),
                    on,
                };
                self.commit([RunEvent::WaitStarted(wait)]).await?;
            }
            ToolExecution::SendMessage {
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

pub(super) async fn invoke_tool(
    skills: &RunSkills<'_>,
    call: SkillCall<'_>,
    options: &RunOptions,
    key: Option<&str>,
    durable: bool,
) -> Result<ToolExecution, RunError> {
    let cancellation = options.cancellation.as_ref();
    let context = ToolContext::new(
        cancellation.cloned(),
        options.workspace.clone(),
        key.map(str::to_owned),
    );
    let execution =
        match await_cancellable(skills.call(call, context, options), cancellation).await? {
            Ok(execution) => execution,
            Err(error) if error.rejected_before_execution() => {
                let rejection = rejection(call.raw, call.name(), error);
                return Ok(ToolExecution::Completed(vec![rejection]));
            }
            Err(source) => {
                return Err(RunError::Tool {
                    name: call.name().to_owned(),
                    source,
                });
            }
        };
    if !durable {
        let name = || call.name().to_owned();
        match execution {
            ToolExecution::PublishArtifact(_) => {
                return Err(RunError::ArtifactRequiresJournal { name: name() });
            }
            ToolExecution::Waiting(_) => {
                return Err(RunError::WaitRequiresJournal { name: name() });
            }
            ToolExecution::SendMessage { .. } => {
                return Err(RunError::MessageRequiresJournal { name: name() });
            }
            _ => {}
        }
    }
    Ok(execution)
}

pub(super) fn rejection(call: &ToolCall, name: &str, error: ToolError) -> RunEvent {
    RunEvent::ToolCallRejected {
        call_id: call.id.clone(),
        name: name.to_owned(),
        message: error.to_string(),
    }
}
