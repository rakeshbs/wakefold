//! Prepare tool intent, invoke a handler, and durably record its outcome.

use super::{RunDriver, RunError, RunOptions, RunPhase, await_cancellable};
use crate::skill::{LOADER, RunSkills, ToolExecution};
use crate::{PendingWait, RunEvent, ToolCall, ToolContext, ToolError, ToolGrant};

impl RunDriver<'_, '_, '_> {
    pub(super) fn before_tool(&self, call: &ToolCall) -> Result<Option<RunEvent>, RunError> {
        let options = self.options;
        self.state.usage.check_budget(options.token_budget)?;
        if matches!(self.phase, RunPhase::Ready)
            && let Err(error) = self.skills.validate_call(call, self.loaded_at_request)
        {
            let rejection = self.skills.tool_rejection(call, error);
            return Ok(Some(rejection));
        }
        if call.name != LOADER {
            let name = self.skills.target_name(call);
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
                        let request = self.approval_request(call)?;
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
        let RunPhase::ToolPrepared {
            call,
            tool_call_key,
            ..
        } = &self.phase
        else {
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
                if self.journal.is_none() {
                    return Err(RunError::WaitRequiresJournal {
                        name: self.skills.target_name(call).to_owned(),
                    });
                }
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
                if self.journal.is_none() {
                    return Err(RunError::MessageRequiresJournal {
                        name: self.skills.target_name(call).to_owned(),
                    });
                }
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
    call: &ToolCall,
    options: &RunOptions,
    key: Option<&str>,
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
                let rejection = skills.tool_rejection(call, error);
                return Ok(ToolExecution::Completed(vec![rejection]));
            }
            Err(source) => {
                return Err(RunError::Tool {
                    name: skills.target_name(call).to_owned(),
                    source,
                });
            }
        };
    Ok(execution)
}

impl RunSkills<'_> {
    pub fn tool_rejection(&self, call: &ToolCall, error: ToolError) -> RunEvent {
        RunEvent::ToolCallRejected {
            call_id: call.id.clone(),
            name: self.target_name(call).to_owned(),
            message: error.to_string(),
        }
    }
}
