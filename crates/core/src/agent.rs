//! Agent decisions and the driver that executes or resumes a run.

mod recovery;
pub use recovery::RunCheckpoint;
use recovery::{RunDriver, RunPhase};

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;

use futures_util::future::{Either, select};

use thiserror::Error;

use crate::journal::{JournalWriteSession, WorkspaceWriter};
use crate::skill::{LOADER, RunSkills, ToolExecution};
use crate::{
    CancellationToken, Message, ModelRequest, ModelRetryPolicy, ModelUpdate, PendingWait, Provider,
    ProviderError, RunEvent, RunJournal, RunWorkspace, Skill, TokenUsage, ToolCall, ToolCallId,
    ToolContext, ToolError, ToolGrant,
};

/// Limits, tool grants, retries, and cancellation for a single agent run.
#[derive(Debug, Clone)]
#[must_use]
pub struct RunOptions {
    max_model_turns: usize,
    token_budget: Option<u64>,
    context_byte_budget: Option<usize>,
    model_retry_policy: ModelRetryPolicy,
    workspace: Option<RunWorkspace>,
    cancellation: Option<CancellationToken>,
    tool_grants: Option<BTreeMap<String, ToolGrant>>,
}

impl RunOptions {
    /// Set the maximum number of model turns with the default retry policy.
    pub fn new(max_model_turns: usize) -> Self {
        Self {
            max_model_turns,
            token_budget: None,
            context_byte_budget: None,
            model_retry_policy: ModelRetryPolicy::default(),
            workspace: None,
            cancellation: None,
            tool_grants: None,
        }
    }

    /// Stop further model calls and tool dispatch once observed usage reaches this limit.
    ///
    /// A model call can cross the limit before its usage is reported. A
    /// completed final answer is returned with its observed usage.
    pub fn with_token_budget(mut self, max_tokens: u64) -> Self {
        self.token_budget = Some(max_tokens);
        self
    }

    /// Limit the transcript and provider replay data used for model calls, in bytes.
    ///
    /// The budget counts message text, tool call IDs and names, and compact
    /// JSON for tool arguments, results, and provider replay data. When needed,
    /// the model summarizes older exchanges in a separate request. The
    /// original prompt, loaded tool definitions, and latest exchange are kept.
    /// Summary requests count toward token usage and have one opportunity per agent turn.
    pub fn with_context_byte_budget(mut self, max_bytes: usize) -> Self {
        self.context_byte_budget = Some(max_bytes);
        self
    }

    /// Configure retries for each model turn.
    ///
    /// Attempts for the same model turn share one slot in the turn limit.
    pub fn with_model_retry_policy(mut self, policy: ModelRetryPolicy) -> Self {
        self.model_retry_policy = policy;
        self
    }

    /// Make this persistent workspace available to the run's trusted host tools.
    pub fn with_workspace(mut self, workspace: RunWorkspace) -> Self {
        self.workspace = Some(workspace);
        self
    }

    /// Stop the run when the caller cancels this token.
    ///
    /// The token is also available to tools through [`ToolContext`]. The
    /// driver drops an in-flight provider call, retry delay, or tool call when
    /// cancellation interrupts it.
    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    /// Restrict this run to the listed skill-qualified tools.
    ///
    /// An empty list denies all tool access. By default the run can call tools
    /// from every skill the host supplies. The host supplies grants again on
    /// resume. Wakefold checks the current grant before dispatch.
    pub fn with_tool_grants<'name>(
        mut self,
        grants: impl IntoIterator<Item = (&'name str, ToolGrant)>,
    ) -> Self {
        self.tool_grants = Some(
            grants
                .into_iter()
                .map(|(name, grant)| (name.into(), grant))
                .collect(),
        );
        self
    }

    pub(crate) fn tool_grant(&self, name: &str) -> Option<ToolGrant> {
        match &self.tool_grants {
            Some(grants) => grants.get(name).copied(),
            None => Some(ToolGrant::Allow),
        }
    }

    pub(crate) fn has_tool_allowlist(&self) -> bool {
        self.tool_grants.is_some()
    }
}

/// The provider-reported usage accumulated during a run.
#[derive(serde::Serialize, serde::Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunUsage {
    /// Tokens reported by the provider, including for compaction summaries.
    #[serde(rename = "reported")]
    pub reported_tokens: TokenUsage,
    /// Completed model calls without token counts, including compaction summaries.
    #[serde(rename = "unreported_turns")]
    pub model_calls_without_usage: usize,
}

impl RunUsage {
    fn record(&mut self, usage: Option<TokenUsage>) -> Result<(), RunError> {
        match usage {
            Some(usage) => {
                self.reported_tokens = self
                    .reported_tokens
                    .checked_add(usage)
                    .ok_or(RunError::TokenUsageOverflow)?;
            }
            None => self.model_calls_without_usage += 1,
        }
        Ok(())
    }

    fn check_budget(self, budget: Option<u64>) -> Result<(), RunError> {
        let Some(limit) = budget else {
            return Ok(());
        };
        if self.model_calls_without_usage > 0 {
            return Err(RunError::TokenUsageUnavailable { usage: self });
        }
        if self.reported_tokens.total_tokens() >= u128::from(limit) {
            return Err(RunError::TokenBudgetReached { limit, usage: self });
        }
        Ok(())
    }
}

/// The final answer and observed token usage for a completed run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunReport {
    /// The final answer to the user.
    pub answer: String,
    /// Usage reported by the model provider across the run.
    pub usage: RunUsage,
}

/// The state reached when a durable run yields control to its host.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RunOutcome {
    /// The run returned a final answer.
    Finished(RunReport),
    /// The run is saved and waiting for an event.
    Suspended(PendingWait),
}

impl RunOutcome {
    fn into_report(self) -> Result<RunReport, RunError> {
        match self {
            Self::Finished(report) => Ok(report),
            Self::Suspended(wait) => Err(RunError::Suspended(wait)),
        }
    }
}

/// The reason an agent run stopped before producing a final answer.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RunError {
    /// The host recorded a terminal failure for this run.
    #[error("run failed: {0}")]
    RunFailed(String),

    /// A caller expecting a final answer reached a durable wait.
    #[error("run suspended on wait {}", .0.id)]
    Suspended(PendingWait),

    /// A tool or an approval gate required suspension in a run without a journal.
    #[error("tool {name} requires a journaled run to suspend")]
    WaitRequiresJournal {
        /// The tool that requested suspension.
        name: String,
    },

    /// A non-durable run tried to send a message to another agent.
    #[error("tool {name} requires a journaled run to send a message")]
    MessageRequiresJournal {
        /// The tool that requested the send.
        name: String,
    },

    /// A non-durable run attempted to publish an artifact.
    #[error("tool {name} requires a journaled run to publish an artifact")]
    ArtifactRequiresJournal {
        /// The tool that requested publication.
        name: String,
    },

    /// An artifact could not be published.
    #[error(transparent)]
    Artifact(#[from] crate::ArtifactError),

    /// The host did not grant this run access to the requested tool.
    #[error("tool {name} is not granted to this run")]
    ToolAccessDenied {
        /// Skill-qualified tool name.
        name: String,
    },

    /// The current grant requires approval to retry a call originally run without it.
    #[error("tool {name} requires approval, but the interrupted attempt had no approval")]
    ToolApprovalMissingOnResume {
        /// Skill-qualified tool name.
        name: String,
    },

    /// The journal could not be read or advanced at the expected sequence.
    #[error(transparent)]
    Journal(#[from] crate::JournalError),

    /// The recorded events do not form a valid run history.
    #[error("cannot resume run: {0}")]
    InvalidJournal(&'static str),

    /// The supplied prompt differs from the one that started this run.
    #[error("the supplied prompt differs from the run's original prompt")]
    ResumePromptMismatch,

    /// A skill loaded by the saved run is missing from the supplied catalog.
    #[error("cannot resume run without the previously loaded skill {name}")]
    MissingSkillOnResume {
        /// The skill to supply when resuming this run.
        name: String,
    },

    /// The supplied workspace belongs to a different run.
    #[error("the supplied workspace belongs to a different run")]
    RunWorkspaceMismatch,

    /// Recovery found an application tool start without its committed result.
    #[error("outcome of tool {name} (call {id}) is unknown")]
    ToolOutcomeUnknown {
        /// The interrupted call.
        id: ToolCallId,
        /// The tool whose effects may have occurred.
        name: String,
    },

    /// A new message replaced this turn.
    #[error("agent run was stopped")]
    Stopped,

    /// The run was cancelled.
    #[error("agent run was cancelled")]
    Cancelled,

    /// The provider could not supply the next model turn.
    #[error("model call failed: {0}")]
    Provider(#[from] ProviderError),

    /// Two skills have the same name.
    #[error("multiple skills registered as {name}")]
    DuplicateSkillName {
        /// The repeated skill name.
        name: String,
    },

    /// A skill or tool name cannot be used as part of a qualified name.
    #[error("invalid skill or tool name {name:?}")]
    InvalidName {
        /// The invalid name.
        name: String,
    },

    /// Two tools advertised the same name.
    #[error("multiple tools registered as {name}")]
    DuplicateToolName {
        /// The repeated tool name.
        name: String,
    },

    /// The requested function is unknown or its tool is unavailable in the loaded skills.
    #[error("tool {name} is unavailable")]
    ToolUnavailable {
        /// The requested tool name.
        name: String,
    },

    /// A tool call ID was reused within this run, including within a single batch.
    #[error("tool call ID {id} was reused within this run")]
    DuplicateToolCallId {
        /// The repeated call identifier.
        id: ToolCallId,
    },

    /// A tool failed while executing the model's request.
    #[error("tool {name} failed: {source}")]
    Tool {
        /// The tool that failed.
        name: String,
        /// The failure reported by the tool.
        #[source]
        source: ToolError,
    },

    /// The model kept returning invalid calls after being asked to correct them.
    #[error("the agent could not correct its tool calls after two attempts")]
    ToolValidationLimitReached,

    /// The run used all its model turns without a final answer.
    #[error("agent reached its model turn limit of {limit}")]
    TurnLimitReached {
        /// Maximum number of model turns allowed in the run.
        limit: usize,
    },

    /// The observed usage reached the configured token budget.
    #[error("agent reached its token budget of {limit}")]
    TokenBudgetReached {
        /// The configured token budget.
        limit: u64,
        /// Usage observed when the run stopped.
        usage: RunUsage,
    },

    /// The transcript payload exceeds the configured byte budget.
    #[error(
        "the transcript requires {required_bytes} bytes, exceeding the {limit_bytes}-byte budget"
    )]
    ContextBudgetExceeded {
        /// Configured transcript budget in bytes.
        limit_bytes: usize,
        /// Transcript payload size in bytes when the run stopped.
        required_bytes: u128,
    },

    /// The run needed another action but had incomplete token counts.
    #[error("provider omitted token usage required to continue a budgeted run")]
    TokenUsageUnavailable {
        /// Known counts and the number of model calls without token counts.
        usage: RunUsage,
    },

    /// The reported counts exceeded the supported range.
    #[error("reported token usage exceeds the supported range")]
    TokenUsageOverflow,
}

/// Run a single agent until it returns a final answer or reaches a limit.
///
/// The model sees the fixed `load_skill` and `call_tool` functions. It calls
/// `load_skill` to receive on-demand definitions. The `call_tool` function also
/// advertises granted built-in skill tools from the start of a run.
///
/// If the last allowed model turn requests tools, the run stops before
/// executing them because no follow-up turn remains.
///
/// # Errors
///
/// Returns [`RunError`] if the provider or tool fails, the model requests an
/// invalid tool call, registration is ambiguous, or the turn limit is exhausted.
pub async fn run(
    prompt: impl Into<String> + Send,
    provider: &dyn Provider,
    skills: &[Skill<'_>],
    max_model_turns: usize,
) -> Result<String, RunError> {
    run_streaming(prompt, provider, skills, max_model_turns, |_| {}).await
}

/// Run an agent while delivering model text as it arrives.
///
/// The callback receives text from each turn, including any text accompanying
/// tool calls. Tools run after the provider returns a completed turn. The
/// returned string is the text of the final turn.
///
/// # Errors
///
/// Returns [`RunError`] under the same conditions as [`run`].
pub async fn run_streaming(
    prompt: impl Into<String> + Send,
    provider: &dyn Provider,
    skills: &[Skill<'_>],
    max_model_turns: usize,
    on_text: impl FnMut(&str) + Send,
) -> Result<String, RunError> {
    let options = RunOptions::new(max_model_turns);
    Ok(
        run_streaming_with_options(prompt, provider, skills, options, on_text)
            .await?
            .answer,
    )
}

/// Run an agent with configured limits and return its answer and usage.
///
/// # Errors
///
/// Returns [`RunError`] if the run fails, is cancelled, or needs more work
/// after a limit is reached. A budgeted run also stops if usage is missing
/// and work remains.
pub async fn run_with_options(
    prompt: impl Into<String> + Send,
    provider: &dyn Provider,
    skills: &[Skill<'_>],
    options: RunOptions,
) -> Result<RunReport, RunError> {
    run_streaming_with_options(prompt, provider, skills, options, |_| {}).await
}

/// Run an agent with configured limits while reporting model text as it arrives.
///
/// # Errors
///
/// Returns [`RunError`] under the same conditions as [`run_with_options`].
pub async fn run_streaming_with_options(
    prompt: impl Into<String> + Send,
    provider: &dyn Provider,
    skills: &[Skill<'_>],
    options: RunOptions,
    mut on_text: impl FnMut(&str) + Send,
) -> Result<RunReport, RunError> {
    drive(
        prompt.into(),
        provider,
        skills,
        options,
        |_, update| {
            if let Some(text) = update.text() {
                on_text(text);
            }
        },
        None,
        None,
    )
    .await?
    .into_report()
}

impl RunJournal<'_> {
    /// Start or resume this run with its persistent workspace and skill catalog.
    ///
    /// Supply the original prompt and skill definitions on restart. Turn limits
    /// and usage apply to the entire run. A finished run returns its saved answer.
    /// SQLite reads and writes are synchronous at step boundaries. A model request
    /// interrupted before its response was committed may be sent again. If a tool
    /// call was recorded but has no saved result, its [`crate::ToolRecovery`] policy
    /// applies. This includes resuming after a handler error in the same process.
    ///
    /// ```no_run
    /// # async fn example(provider: &dyn wakefold::Provider, skills: &[wakefold::Skill<'_>])
    /// # -> Result<(), Box<dyn std::error::Error>> {
    /// use wakefold::{RunOptions, WorkspaceStore};
    ///
    /// let mut store = WorkspaceStore::open("state")?;
    /// let chat_id = store.create_chat()?;
    /// let mut journal = store.open_journal(chat_id, "run-1")?;
    /// let report = journal.run_or_resume("Set a timer", provider, skills, RunOptions::new(6)).await?;
    /// println!("{}", report.answer);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`RunError::ResumePromptMismatch`] if the original prompt differs
    /// and [`RunError::RunWorkspaceMismatch`] if the options specify another run's workspace.
    /// Returns [`RunError::MissingSkillOnResume`] if the catalog omits a previously loaded skill.
    /// A concurrent driver receives [`crate::JournalError::AlreadyRunning`] inside
    /// [`RunError::Journal`]. Returns [`RunError::ToolOutcomeUnknown`] if an interrupted
    /// tool cannot safely retry under its recorded and current recovery policies.
    /// Returns [`RunError::Suspended`] if a tool requests a durable wait.
    /// Other failures are reported as in [`run_with_options`].
    pub async fn run_or_resume(
        &mut self,
        prompt: impl Into<String> + Send,
        provider: &dyn Provider,
        skills: &[Skill<'_>],
        options: RunOptions,
    ) -> Result<RunReport, RunError> {
        self.run_until_blocked(prompt, provider, skills, options)
            .await?
            .into_report()
    }

    /// Start or resume a durable run until it finishes or reaches a saved wait.
    ///
    /// Calling this again before the wait is resolved returns the same wait.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`Self::run_or_resume`]. Suspension is
    /// returned as [`RunOutcome::Suspended`].
    pub async fn run_until_blocked(
        &mut self,
        prompt: impl Into<String> + Send,
        provider: &dyn Provider,
        skills: &[Skill<'_>],
        options: RunOptions,
    ) -> Result<RunOutcome, RunError> {
        self.run_until_blocked_with_updates(prompt, provider, skills, options, |_, _| {})
            .await
    }

    /// Drive a durable run and report visible in-flight output. Each update is
    /// associated with the sequence number of its saved model request.
    ///
    /// # Errors
    /// Returns the same failures as [`Self::run_until_blocked`].
    pub async fn run_until_blocked_with_updates(
        &mut self,
        prompt: impl Into<String> + Send,
        provider: &dyn Provider,
        skills: &[Skill<'_>],
        options: RunOptions,
        on_update: impl FnMut(u64, ModelUpdate<'_>) + Send,
    ) -> Result<RunOutcome, RunError> {
        self.run_until_blocked_with_writer(prompt, provider, skills, options, on_update, None)
            .await
    }

    pub(crate) async fn run_until_blocked_with_writer(
        &mut self,
        prompt: impl Into<String> + Send,
        provider: &dyn Provider,
        skills: &[Skill<'_>],
        options: RunOptions,
        on_update: impl FnMut(u64, ModelUpdate<'_>) + Send,
        writer: Option<&WorkspaceWriter>,
    ) -> Result<RunOutcome, RunError> {
        if options
            .workspace
            .as_ref()
            .is_some_and(|other| other != &self.workspace)
        {
            return Err(RunError::RunWorkspaceMismatch);
        }
        let driver_lock = Arc::new(self.lock_driver()?);
        let writes = writer.map(|writer| JournalWriteSession {
            writer,
            lock: driver_lock.clone(),
        });
        crate::trace_resume(self.run_id, "driver_locked");
        let options = options.with_workspace(self.workspace.clone());
        drive(
            prompt.into(),
            provider,
            skills,
            options,
            on_update,
            Some(self),
            writes,
        )
        .await
    }
}

async fn drive(
    prompt: String,
    provider: &dyn Provider,
    skills: &[Skill<'_>],
    options: RunOptions,
    mut on_update: impl FnMut(u64, ModelUpdate<'_>) + Send,
    journal: Option<&mut RunJournal<'_>>,
    writes: Option<JournalWriteSession<'_>>,
) -> Result<RunOutcome, RunError> {
    let cancellation = options.cancellation.as_ref();
    check_cancelled(cancellation)?;

    let durable = journal.is_some();
    let mut run = RunDriver::open(
        prompt,
        journal,
        RunSkills::new(skills, &options)?,
        &options,
        writes,
    )
    .await?;
    if let Some(run_id) = run.run_id() {
        crate::trace_resume(run_id, "replay_finished");
    }
    let mut context_sizes = crate::context::ContextSizes::default();
    loop {
        check_cancelled(cancellation)?;
        match run.phase {
            RunPhase::Finished(answer) => {
                return Ok(RunOutcome::Finished(RunReport {
                    answer,
                    usage: run.state.usage,
                }));
            }
            RunPhase::Waiting { wait, .. } => return Ok(RunOutcome::Suspended(wait)),
            RunPhase::Stopped => return Err(RunError::Stopped),
            RunPhase::Failed(error) => return Err(RunError::RunFailed(error)),
            _ => {}
        }
        // A prepared tool may have side effects. Finish that one call and record
        // its result before yielding, so Resume never repeats it.
        if !matches!(run.phase, RunPhase::ToolPrepared { .. })
            && let Some(journal) = run.journal.as_deref()
        {
            journal.check_pause()?;
        }
        let action = next_action(
            &run.state.messages,
            options
                .max_model_turns
                .saturating_sub(run.state.model_turns),
        )
        .ok_or(RunError::TurnLimitReached {
            limit: options.max_model_turns,
        })?;
        match action {
            Action::CallModel => {
                // The original rejection and two unsuccessful correction turns.
                if run.state.rejected_tool_turns >= 3 {
                    return Err(RunError::ToolValidationLimitReached);
                }
                run.state.usage.check_budget(options.token_budget)?;
                if matches!(run.phase, RunPhase::Ready)
                    && let Some(limit) = options.context_byte_budget
                    && let Some(compaction) = context_sizes.prepare(
                        &run.state.messages,
                        &run.state.assistant_replay_data,
                        limit,
                    )?
                {
                    let summary = while_model_running(
                        run.journal.as_deref_mut(),
                        crate::retry::stream_turn(
                            provider,
                            (compaction.request(), run.time_zone),
                            &mut |_| {},
                            options.model_retry_policy,
                            cancellation,
                        ),
                    )
                    .await?;
                    run.compact(compaction, summary).await?;
                    run.state.usage.check_budget(options.token_budget)?;
                }
                if !matches!(run.phase, RunPhase::ModelRequested) {
                    if let Some(run_id) = run.run_id() {
                        crate::trace_resume(run_id, "model_request_begin");
                    }
                    run.commit([RunEvent::ModelCallRequested]).await?;
                    if let Some(run_id) = run.run_id() {
                        crate::trace_resume(run_id, "model_request_end");
                    }
                }
                let sequence = run.tail;
                let mut emit_update = |update: ModelUpdate<'_>| {
                    if check_cancelled(cancellation).is_ok() {
                        on_update(sequence, update);
                    }
                };
                let turn = while_model_running(
                    run.journal.as_deref_mut(),
                    crate::retry::stream_turn(
                        provider,
                        (
                            ModelRequest {
                                messages: &run.state.messages,
                                tools: &run.skills.built_in_tool_specs,
                                assistant_replay_data: &run.state.assistant_replay_data,
                                request_context: None,
                            },
                            run.time_zone,
                        ),
                        &mut emit_update,
                        options.model_retry_policy,
                        cancellation,
                    ),
                )
                .await?;
                run.commit([RunEvent::ModelCallCompleted(turn)]).await?;
                if let Some(run_id) = run.run_id() {
                    crate::trace_resume(run_id, "model_completion_saved");
                }
            }
            Action::RunTool(call) => {
                run.state.usage.check_budget(options.token_budget)?;
                if matches!(run.phase, RunPhase::Ready)
                    && let Err(error) = run.skills.validate_call(call, run.loaded_at_request)
                {
                    let rejection = run.tool_rejection(call, error);
                    run.commit([rejection]).await?;
                    continue;
                }
                if call.name != LOADER {
                    let name = run.skills.target_name(call);
                    let grant =
                        options
                            .tool_grant(name)
                            .ok_or_else(|| RunError::ToolAccessDenied {
                                name: name.to_owned(),
                            })?;
                    if grant == ToolGrant::RequireApproval {
                        match run.phase {
                            RunPhase::Ready => {
                                if !durable {
                                    return Err(RunError::WaitRequiresJournal {
                                        name: name.to_owned(),
                                    });
                                }
                                let request = run.approval_request(call)?;
                                run.commit([request]).await?;
                                continue;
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
                if matches!(run.phase, RunPhase::Ready | RunPhase::ToolApproved) {
                    run.prepare_tool_call(call.clone()).await?;
                    continue;
                }
                let context = ToolContext::new(
                    cancellation.cloned(),
                    options.workspace.clone(),
                    run.tool_call_key().map(str::to_owned),
                );
                let execution =
                    match await_cancellable(run.skills.call(call, context, &options), cancellation)
                        .await?
                    {
                        Ok(execution) => execution,
                        Err(error) if error.rejected_before_execution() => {
                            let rejection = run.tool_rejection(call, error);
                            run.commit([rejection]).await?;
                            continue;
                        }
                        Err(source) => {
                            return Err(RunError::Tool {
                                name: run.skills.target_name(call).to_owned(),
                                source,
                            });
                        }
                    };
                match execution {
                    ToolExecution::SpawnAgent(task) => {
                        run.commit_tool_effect(move |tx, id, key, _| {
                            crate::dynamic::spawn(tx, id, key, &task)
                        })
                        .await?
                    }
                    ToolExecution::CheckMailbox {
                        from_agent_id: sender,
                        completion_only,
                    } => {
                        let run_id = run.run_id().ok_or(RunError::WaitRequiresJournal {
                            name: "mailbox.receive".into(),
                        })?;
                        run.commit_tool_effect(move |tx, _, _, seq| {
                            Ok(crate::mailbox::take_message(
                                tx,
                                run_id,
                                sender,
                                completion_only,
                                seq,
                            )?
                            .unwrap_or(crate::JsonValue::Null))
                        })
                        .await?
                    }
                    ToolExecution::Completed(events) => run.commit(events).await?,
                    ToolExecution::PublishArtifact(publication) => {
                        run.publish_artifact(publication, cancellation).await?;
                    }
                    ToolExecution::Waiting(on) => {
                        if !durable {
                            return Err(RunError::WaitRequiresJournal {
                                name: run.skills.target_name(call).to_owned(),
                            });
                        }
                        let wait = PendingWait {
                            id: run
                                .tool_call_key()
                                .expect("prepared tool call has a key")
                                .into(),
                            on,
                        };
                        run.commit([RunEvent::WaitStarted(wait)]).await?;
                    }
                    ToolExecution::SendMessage {
                        to_agent_id,
                        payload,
                    } => {
                        if !durable {
                            return Err(RunError::MessageRequiresJournal {
                                name: run.skills.target_name(call).to_owned(),
                            });
                        }
                        let message_id = run
                            .tool_call_key()
                            .expect("prepared tool call has a key")
                            .into();
                        run.commit([RunEvent::MailboxMessageSent {
                            message_id,
                            to_agent_id,
                            payload,
                        }])
                        .await?;
                    }
                }
            }
            Action::Finish(answer) => {
                run.commit([RunEvent::RunFinished(answer.to_owned())])
                    .await?
            }
        }
    }
}

// Model requests can be dropped and retried from their saved checkpoint.
async fn while_model_running<T>(
    journal: Option<&mut RunJournal<'_>>,
    request: impl Future<Output = Result<T, RunError>>,
) -> Result<T, RunError> {
    let Some(journal) = journal else {
        return request.await;
    };
    let paused = async move {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(200)).await;
            journal.check_pause()?;
        }
    };
    match select(pin!(request), pin!(paused)).await {
        Either::Left((result, _)) | Either::Right((result, _)) => result,
    }
}

fn check_cancelled(cancellation: Option<&CancellationToken>) -> Result<(), RunError> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(RunError::Cancelled);
    }
    Ok(())
}

pub(crate) async fn await_cancellable<T>(
    operation: impl Future<Output = T>,
    cancellation: Option<&CancellationToken>,
) -> Result<T, RunError> {
    let Some(token) = cancellation else {
        return Ok(operation.await);
    };
    check_cancelled(cancellation)?;

    // Poll in-flight work first so a cooperative handler can observe the signal.
    match select(pin!(operation), pin!(token.cancelled())).await {
        Either::Left((result, _)) => {
            check_cancelled(cancellation)?;
            Ok(result)
        }
        Either::Right(_) => Err(RunError::Cancelled),
    }
}

enum Action<'a> {
    CallModel,
    RunTool(&'a ToolCall),
    Finish(&'a str),
}

fn next_action(messages: &[Message], remaining_turns: usize) -> Option<Action<'_>> {
    let completed_calls = messages
        .iter()
        .rev()
        .take_while(|message| matches!(message, Message::Tool(_)))
        .count();
    let turn = messages[..messages.len() - completed_calls].last()?;

    match turn {
        Message::Assistant(crate::ModelResponse::Progress(_)) => {
            (remaining_turns > 0).then_some(Action::CallModel)
        }
        Message::Assistant(response) if response.tool_calls().is_empty() => {
            Some(Action::Finish(response.text().unwrap_or_default()))
        }
        _ if remaining_turns == 0 => None,
        Message::Assistant(response) => Some(
            response
                .tool_calls()
                .get(completed_calls)
                .map_or(Action::CallModel, Action::RunTool),
        ),
        Message::Developer(_) | Message::User(_) | Message::Summary(_) | Message::Tool(_) => {
            Some(Action::CallModel)
        }
    }
}

fn record_call_ids(
    calls: &[ToolCall],
    used_call_ids: &mut HashSet<ToolCallId>,
) -> Result<(), RunError> {
    for call in calls {
        if !used_call_ids.insert(call.id.clone()) {
            return Err(RunError::DuplicateToolCallId {
                id: call.id.clone(),
            });
        }
    }
    Ok(())
}
