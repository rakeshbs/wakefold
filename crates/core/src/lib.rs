//! Core library for the Wakefold agent harness.

/// Version of the Wakefold runtime linked into the host application.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

mod agent;
mod artifact;
mod context;
mod dynamic;
pub use chrono_tz::Tz as ChatTimeZone;
pub use dynamic::{AgentSettings, ChatTurn, ChatTurnOptions, QueueRunError, SpawnAgent};
pub use execution::WorkspaceExecution;
mod execution;
mod identity;
mod journal;
mod mailbox;
mod provider;
mod providers;
mod retry;
mod run_summary;
mod scheduler;
mod skill;
mod tool;
mod wait;
mod workspace;

#[cfg(feature = "derive")]
mod typed_tool;

#[cfg(feature = "test-util")]
pub mod testing;

#[cfg(feature = "derive")]
extern crate self as wakefold;

pub use agent::{
    RunCheckpoint, RunError, RunOptions, RunOutcome, RunReport, RunUsage, run, run_streaming,
    run_streaming_with_options, run_with_options,
};
pub use artifact::{
    ArtifactError, ArtifactPublication, ArtifactRevision, PublishArtifact,
    PublishedArtifactRevision,
};
pub use identity::{AgentId, RunId};
pub use journal::{
    JournalEntry, JournalError, JournalReplay, RunEvent, RunEventPage, RunJournal, WorkspaceWriter,
};
pub use mailbox::{ClientMessageError, SendMessage, WaitForMessage};
pub use provider::{
    Message, ModelRequest, ModelResponse, ModelToolSpec, ModelTurn, ModelUpdate, Provider,
    ProviderError, TokenUsage,
};
#[cfg(feature = "openai")]
pub use providers::openai::{OpenAiProvider, ReasoningEffort};
pub use retry::ModelRetryPolicy;
pub use run_summary::{RunActivity, RunStatus, RunSummary, TranscriptTurn};
pub use scheduler::{ScheduledRun, ScheduledRunConfig, ScheduledTaskConfig, SchedulerError};
pub use serde_json::Value as JsonValue;
pub use skill::{SharedSkill, Skill};
pub use tokio_util::sync::CancellationToken;
pub use tool::{
    Tool, ToolCall, ToolCallId, ToolContext, ToolError, ToolGrant, ToolOutput, ToolRecovery,
    ToolResult, ToolSpec,
};
#[cfg(feature = "derive")]
pub use typed_tool::{ToolInput, typed_tool, typed_tool_with_context};
/// The UUID used to address a chat and its persistent workspace.
pub use uuid::Uuid as ChatId;
pub use wait::{PendingWait, TimerWait, WaitKind, WaitOn, WakeEvent};
#[cfg(feature = "derive")]
pub use wakefold_macros::ToolInput;
pub use workspace::{
    DeleteChatError, RunWorkspace, SavedChat, SavedChatDetails, UntitledChat, WorkspaceError,
    WorkspaceStore,
};

fn trace_resume(run_id: RunId, stage: &'static str) {
    tracing::trace!(target: "wakefold::resume_profile", run_id = run_id.get(), stage);
}
