//! Agent-local workspace file access for artifact authoring.

mod patch;

use std::io::{self, Read as _, Write as _};
use std::path::Path;

use async_trait::async_trait;
use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, File, OpenOptions};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use wakefold::{RunWorkspace, Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill};

const MAX_TEXT: usize = 4 * 1024 * 1024;
const OPERATIONS: &str = ".wakefold-file-operations";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    /// File path relative to your agent workspace.
    path: String,
    /// First line to return, starting at 1. Omit to start at the beginning.
    start_line: Option<usize>,
    /// Last line to return, inclusive. Omit to read through the end.
    end_line: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteFile {
    /// New file path relative to your agent workspace.
    path: String,
    content: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditFile {
    /// Existing file path relative to your agent workspace.
    path: String,
    /// The version returned by read_file, write_file, or edit_file.
    base_version: String,
    /// A unified diff with --- and +++ headers naming this path. Include @@ line ranges.
    diff: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteFile {
    /// Existing regular file path relative to your agent workspace.
    path: String,
}

#[derive(Clone, Copy)]
enum FileTool {
    Read,
    Write,
    Edit,
    Delete,
}

pub(crate) fn skill(publish: crate::package::Publish) -> RegisteredSkill {
    RegisteredSkill {
        description:
            "Read, create, patch and delete files in your agent workspace, and preview and publish artifacts. For custom dashboards, preview the first HTML with its separate input.json and publish both in one call"
                .into(),
        tools: vec![
            Box::new(publish),
            Box::new(crate::preview::PreviewTool),
            Box::new(FileTool::Read),
            Box::new(FileTool::Write),
            Box::new(FileTool::Edit),
            Box::new(FileTool::Delete),
        ],
    }
}

#[async_trait]
impl Tool for FileTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, schema) = match self {
            Self::Read => (
                "read_file",
                "Read a UTF-8 file in your agent workspace. Returns content and its whole-file version. Use line ranges for large files.",
                schema_for!(ReadFile),
            ),
            Self::Write => (
                "write_file",
                "Create a new UTF-8 file in your agent workspace. Creates parent folders as needed. Returns a version and a publish_path for artifacts.publish. Use edit_file for existing files.",
                schema_for!(WriteFile),
            ),
            Self::Edit => (
                "edit_file",
                "Apply a unified diff to an existing UTF-8 file at the given base_version. Include --- path and +++ path, then @@ ranges with exact line positions and context. Read the latest file again if the version changed.",
                schema_for!(EditFile),
            ),
            Self::Delete => (
                "delete_file",
                "Delete one regular file in your agent workspace. Published revisions remain available.",
                schema_for!(DeleteFile),
            ),
        };
        ToolSpec::new(name, description, schema.to_value())
            .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("File tools require an agent workspace"))
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let key = context.tool_call_key().map(str::to_owned);
        let arguments = arguments.clone();
        let tool = *self;
        let result =
            tokio::task::spawn_blocking(move || tool.run(&workspace, key.as_deref(), arguments))
                .await
                .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(result.unwrap_or_else(|error| json!({"error": error.to_string()})))
    }
}

impl FileTool {
    fn run(
        self,
        workspace: &RunWorkspace,
        key: Option<&str>,
        args: Value,
    ) -> Result<Value, DaemonError> {
        let agent = open_agent(workspace)?;
        if let Self::Read = self {
            let ReadFile {
                path,
                start_line,
                end_line,
            } = serde_json::from_value(args)?;
            let content = String::from_utf8(read(&agent, &path, MAX_TEXT)?)?;
            let start = start_line.unwrap_or(1);
            let end = end_line.unwrap_or(usize::MAX);
            let line_count = content.split_inclusive('\n').count();
            if start == 0 || end < start || (start > 1 && start > line_count) {
                return Err("Invalid line range".into());
            }
            let version = version(content.as_bytes());
            let selected: String = content
                .split_inclusive('\n')
                .skip(start - 1)
                .take(end - start + 1)
                .collect();
            return Ok(
                json!({"path": path, "content": selected, "version": version, "line_count": line_count}),
            );
        }
        let change = match self {
            Self::Write => Change::Write(serde_json::from_value(args)?),
            Self::Edit => Change::Edit(serde_json::from_value(args)?),
            Self::Delete => Change::Delete(serde_json::from_value(args)?),
            Self::Read => unreachable!(),
        };
        let key = key
            .filter(|key| valid_key(key))
            .ok_or("Missing or invalid durable file tool call ID")?;
        let path = change.path().to_owned();
        let private = crate::private_workspace::open(workspace)?;
        let mut result = mutate(
            &agent,
            &private,
            &workspace.agent_relative_directory(),
            key,
            change,
        )?;
        if let Err(e) = crate::preview::refresh(&agent, &private, &path, &mut result) {
            result["preview_warning"] = json!(e.to_string());
        }
        Ok(result)
    }
}

pub(crate) fn valid_key(key: &str) -> bool {
    key.strip_prefix("wakefold-")
        .is_some_and(|key| key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(crate) fn open_agent(workspace: &RunWorkspace) -> io::Result<Dir> {
    Dir::open_ambient_dir(workspace.chat_root(), cap_std::ambient_authority())?
        .open_dir_nofollow("agents")?
        .open_dir_nofollow(workspace.agent_id().get().to_string())
}

fn split_path(path: &str) -> Result<Vec<&str>, DaemonError> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.iter().any(|part| {
        part.is_empty()
            || part.ends_with(['.', ' '])
            || part.contains(['\\', ':', '\0'])
            || part.to_ascii_lowercase().starts_with(".wakefold-")
    }) {
        return Err("Use a relative file path inside your agent workspace".into());
    }
    Ok(parts)
}

pub(crate) fn parent<'a>(
    agent: &Dir,
    path: &'a str,
    create: bool,
) -> Result<(Dir, &'a str), DaemonError> {
    let parts = split_path(path)?;
    let (name, folders) = parts.split_last().ok_or("Expected a file path")?;
    let mut dir = agent.try_clone()?;
    for folder in folders {
        if create {
            ensure_dir(&dir, folder)?;
        }
        dir = dir.open_dir_nofollow(folder)?;
    }
    Ok((dir, name))
}

pub(crate) fn ensure_dir(dir: &Dir, name: &str) -> io::Result<()> {
    match dir.create_dir(name) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

pub(crate) fn regular_file(dir: &Dir, name: impl AsRef<Path>) -> io::Result<File> {
    let name = name.as_ref();
    if !dir.symlink_metadata(name)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular file, without symlinks",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular file",
        ));
    }
    Ok(file)
}

pub(crate) fn read(agent: &Dir, path: &str, limit: usize) -> Result<Vec<u8>, DaemonError> {
    let (dir, name) = parent(agent, path, false)?;
    read_limited(&dir, name, limit)
}

pub(crate) fn open_directory(agent: &Dir, path: &str) -> Result<Dir, DaemonError> {
    let (parent, name) = parent(agent, path, false)?;
    Ok(parent.open_dir_nofollow(name)?)
}

pub(crate) fn read_limited(dir: &Dir, name: &str, limit: usize) -> Result<Vec<u8>, DaemonError> {
    let mut bytes = Vec::new();
    regular_file(dir, name)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(format!("File exceeds the {limit}-byte limit").into());
    }
    Ok(bytes)
}

pub(crate) fn version(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn current_version(dir: &Dir, name: &str) -> io::Result<Option<String>> {
    let mut file = match regular_file(dir, name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(Some(format!("{:x}", hash.finalize())))
}

enum Change {
    Write(WriteFile),
    Edit(EditFile),
    Delete(DeleteFile),
}

impl Change {
    fn path(&self) -> &str {
        match self {
            Self::Write(args) => &args.path,
            Self::Edit(args) => &args.path,
            Self::Delete(args) => &args.path,
        }
    }

    fn prepare(
        &self,
        dir: &Dir,
        name: &str,
        before: Option<&str>,
    ) -> Result<Option<String>, DaemonError> {
        let content = match self {
            Self::Write(args) => {
                if before.is_some() {
                    return Err(
                        "File already exists. Read it and use edit_file to change it".into(),
                    );
                }
                args.content.clone()
            }
            Self::Edit(args) => {
                let bytes = read_limited(dir, name, MAX_TEXT)?;
                if before != Some(args.base_version.as_str())
                    || version(&bytes) != args.base_version
                {
                    return Err("File version changed. Read the file again before editing".into());
                }
                let source = String::from_utf8(bytes)?;
                patch::apply(&source, &args.diff, &args.path)?
            }
            Self::Delete(_) => {
                if before.is_none() {
                    return Err("File does not exist".into());
                }
                return Ok(None);
            }
        };
        if content.len() > MAX_TEXT {
            return Err("File content exceeds 4 MiB".into());
        }
        Ok(Some(content))
    }
}

#[derive(Deserialize, Serialize)]
struct Mutation {
    before: Option<String>,
    after: Option<String>,
    result: Value,
}

pub(crate) fn lock_workspace(agent: &Dir) -> Result<(Dir, std::fs::File), DaemonError> {
    ensure_dir(agent, OPERATIONS)?;
    let operations = agent.open_dir_nofollow(OPERATIONS)?;
    let lock = operations
        .open_with(
            "lock",
            OpenOptions::new()
                .write(true)
                .create(true)
                .follow(FollowSymlinks::No),
        )?
        .into_std();
    lock.lock()?;
    Ok((operations, lock))
}

fn mutate(
    agent: &Dir,
    private: &Dir,
    relative: &Path,
    key: &str,
    change: Change,
) -> Result<Value, DaemonError> {
    let path = change.path();
    split_path(path)?;
    let (operations, _lock) = lock_workspace(private)?;
    let done = format!("{key}.json");
    if operations.try_exists(&done)? {
        return Ok(serde_json::from_slice(&operations.read(&done)?)?);
    }
    let intent = format!("{key}.intent");
    let saved: Option<Mutation> = if operations.try_exists(&intent)? {
        Some(serde_json::from_slice(&operations.read(&intent)?)?)
    } else {
        None
    };
    let (dir, name) = parent(agent, path, matches!(change, Change::Write(_)))?;
    let current = current_version(&dir, name)?;
    let stage = format!(".wakefold-{key}.tmp");
    let (mutation, content) = if let Some(saved) = saved {
        if current == saved.after {
            return finish(&operations, &intent, &done, key, saved.result);
        }
        if current != saved.before {
            return Err("File changed after this operation started. Read it again".into());
        }
        let content = change.prepare(&dir, name, current.as_deref())?;
        if content.as_ref().map(|data| version(data.as_bytes())) != saved.after {
            return Err("Retried operation differs from the saved file change".into());
        }
        (saved, content)
    } else {
        let content = change.prepare(&dir, name, current.as_deref())?;
        let after = content.as_ref().map(|data| version(data.as_bytes()));
        let result = if after.is_some() {
            json!({"path": path, "version": after, "publish_path": relative.join(path)})
        } else {
            json!({"path": path, "deleted": true})
        };
        let mutation = Mutation {
            before: current,
            after,
            result,
        };
        let staging = format!("{key}.tmp");
        stage_bytes(&operations, &staging, &serde_json::to_vec(&mutation)?)?;
        operations.rename(staging, &operations, &intent)?;
        (mutation, content)
    };
    if let Some(content) = content {
        stage_bytes(&operations, &stage, content.as_bytes())?;
        if mutation.before.is_none() {
            operations.hard_link(&stage, &dir, name)?;
            operations.remove_file(stage)?;
        } else {
            operations.rename(stage, &dir, name)?;
        }
    } else {
        dir.remove_file(name)?;
    }
    finish(&operations, &intent, &done, key, mutation.result)
}

pub(crate) fn stage_bytes(dir: &Dir, name: &str, bytes: &[u8]) -> io::Result<()> {
    match dir.remove_file(name) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = dir.open_with(name, OpenOptions::new().write(true).create_new(true))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn finish(
    dir: &Dir,
    intent: &str,
    done: &str,
    key: &str,
    result: Value,
) -> Result<Value, DaemonError> {
    let staging = format!("{key}.tmp");
    stage_bytes(dir, &staging, &serde_json::to_vec(&result)?)?;
    dir.rename(staging, dir, done)?;
    dir.remove_file(intent)?;
    Ok(result)
}

#[cfg(test)]
mod tests;
