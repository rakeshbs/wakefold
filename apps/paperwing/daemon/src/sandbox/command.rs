//! A bounded terminal invocation in the calling agent's mount namespace.

use std::sync::Arc;

use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Value, json};
use wakefold::{RunWorkspace, Tool, ToolContext, ToolError, ToolSpec};

use super::Sandbox;
use crate::{DaemonError, config::RegisteredSkill, files, preview, private_workspace};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Command {
    /// Guest program followed by literal arguments. Use ["sh", "-c", "..."] for a pipeline.
    argv: Vec<String>,
    /// Optional guest working directory, relative to your agent folder or an absolute guest path.
    cwd: Option<String>,
    /// Optional registered build output directory, relative to your agent folder.
    preview_directory: Option<String>,
}

struct RunCommand(Arc<Sandbox>);

pub(super) async fn execute(
    sandbox: &Sandbox,
    workspace: &RunWorkspace,
    args: &Value,
) -> Result<Value, DaemonError> {
    let Command {
        argv,
        cwd,
        preview_directory,
    } = serde_json::from_value(args.clone())?;
    if argv.is_empty()
        || argv.len() > 128
        || argv[0].is_empty()
        || argv
            .iter()
            .any(|arg| arg.contains('\0') || arg.len() > 128 * 1024)
        || cwd
            .as_ref()
            .is_some_and(|path| path.is_empty() || path.contains('\0') || path.len() > 4096)
        || preview_directory
            .as_ref()
            .is_some_and(|path| path.is_empty() || path.contains('\0') || path.len() > 4096)
    {
        return Err(
            "Expected a guest executable, up to 128 arguments and a valid working directory".into(),
        );
    }
    let owner = workspace.clone();
    let (agent, private, lock) = tokio::task::spawn_blocking(move || -> Result<_, DaemonError> {
        let agent = files::open_agent(&owner)?;
        let private = private_workspace::open(&owner)?;
        let (_, lock) = files::lock_workspace(&private)?;
        Ok((agent, private, lock))
    })
    .await??;
    let request = json!({"mode": "text", "argv": argv, "cwd": cwd});
    let mut result = sandbox
        .invoke(workspace, request)
        .await
        .unwrap_or_else(|e| json!({"error": e.to_string()}));
    tokio::task::spawn_blocking(move || {
        if let Err(e) =
            preview::after_command(&agent, &private, preview_directory.as_deref(), &mut result)
        {
            result["preview_warning"] = json!(e.to_string());
        }
        drop(lock);
        result
    })
    .await
    .map_err(Into::into)
}

pub(crate) fn skill(sandbox: Arc<Sandbox>) -> RegisteredSkill {
    RegisteredSkill {
        description: "Run offline Linux commands on files. Write to your own workspace and read permitted peers in the same chat.".into(),
        tools: vec![Box::new(RunCommand(sandbox))],
    }
}

#[async_trait]
impl Tool for RunCommand {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "run_command",
            "Run a Linux executable with argv in your conversation sandbox. Starts in /workspace/agents/<your ID>. Use ls, cat, nl, grep, sed, awk, find, sh or python3. Each call is a fresh process. Returns exit_code, stdout, stderr, timed_out and truncation flags. Generated files persist. Set preview_directory to the registered app directory to refresh its preview on a successful build. Use artifacts.edit_file for versioned source diffs and artifacts.publish to deliver files.",
            schema_for!(Command).to_value(),
        )
    }
    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new(
            "Workspace commands require an agent workspace",
        ))
    }
    async fn call_with_context(
        &self,
        context: ToolContext,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context
            .workspace()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        Ok(execute(&self.0, workspace, args)
            .await
            .unwrap_or_else(|e| json!({"error":e.to_string()})))
    }
}
