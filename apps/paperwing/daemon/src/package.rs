//! Snapshot a workspace file or an HTML dashboard with its separate JSON input.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use cap_fs_ext::DirExt as _;
use cap_std::fs::{Dir, File};
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Value, json};
use wakefold::{
    AgentId, ArtifactPublication, RunWorkspace, Tool, ToolContext, ToolError, ToolOutput,
    ToolRecovery, ToolSpec,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{DaemonError, files, preview, web_app};

pub(crate) const HTML: &str = "dashboard.html";
pub(crate) const INPUT: &str = "input.json";
pub(crate) const LIMIT: usize = 4 * 1024 * 1024;
const DIRECTORY: &str = ".wakefold-packages";
const FILENAME: &str = "dashboard.wakefold.zip";

pub(crate) struct Publish {
    pub(crate) read_peers: BTreeMap<AgentId, Vec<AgentId>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PublishFiles {
    title: String,
    /// File relative to your agent folder, an absolute /workspace/agents/... file, or the path returned by a file tool.
    path: Option<String>,
    /// For a dashboard pass its separate JSON file in the same call.
    input_path: Option<String>,
    /// For a web app, pass the agent-relative directory containing index.html and its assets.
    directory: Option<String>,
    /// Optional agent-relative project directory for the editable sources of a built web app.
    source_directory: Option<String>,
    /// Supply the existing artifact ID to publish its next revision.
    artifact_id: Option<i64>,
}

#[async_trait]
impl Tool for Publish {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("publish", "Publish a file, dashboard, or web app revision. Pass path for a file and input_path for its optional dashboard data. For a web app, pass directory instead of path. Include source_directory if the app was built from a separate project. Reuse artifact_id to publish a new revision.", schema_for!(PublishFiles).to_value())
            .with_recovery(ToolRecovery::RetryAfterCrash)
    }
    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("Publication requires a journaled run"))
    }
    async fn call_with_output(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<ToolOutput, ToolError> {
        let args = match PublishFiles::deserialize(arguments) {
            Ok(args) => args,
            Err(error) => return Ok(ToolOutput::Value(json!({"error": error.to_string()}))),
        };
        if args.title.trim().is_empty() || args.artifact_id.is_some_and(|id| id <= 0) {
            return Ok(ToolOutput::Value(json!({
                "error":"Supply a nonempty title and, for a revision, a positive artifact_id."
            })));
        }
        let workspace = context
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let key = context
            .tool_call_key()
            .filter(|key| files::valid_key(key))
            .ok_or_else(|| ToolError::new("Missing durable publication key"))?
            .to_owned();
        let peers = self.read_peers.get(&workspace.agent_id()).cloned();
        let path = tokio::task::spawn_blocking(move || match (&args.path, &args.directory) {
            (Some(path), None) if args.source_directory.is_none() => {
                let source = workspace_path(path)?;
                freeze(
                    &workspace,
                    &key,
                    Snapshot::File(&source, args.input_path.as_deref(), peers.as_deref()),
                )
            }
            (None, Some(directory)) if args.input_path.is_none() => freeze(
                &workspace,
                &key,
                Snapshot::WebApp(directory, args.source_directory.as_deref()),
            ),
            _ => Err("Specify either path (with optional input_path) or directory (with optional source_directory)".into()),
        })
        .await
        .map_err(|e| ToolError::new(e.to_string()))?;
        let path = match path {
            Ok(path) => path,
            Err(e) => {
                return Ok(ToolOutput::Value(
                    serde_json::json!({"error": e.to_string()}),
                ));
            }
        };
        let mut publication = ArtifactPublication::new(args.title, path);
        if let Some(id) = args.artifact_id {
            publication = publication.with_artifact_id(id);
        }
        Ok(ToolOutput::PublishArtifact(publication))
    }
}

fn workspace_path(path: &str) -> Result<PathBuf, DaemonError> {
    let original = Path::new(path);
    let path = if original.is_absolute() {
        let guest = original
            .strip_prefix("/workspace/agents")
            .map_err(|_| "An absolute path must start with /workspace/agents/")?;
        Path::new("agents").join(guest)
    } else {
        original.to_owned()
    };
    let path: PathBuf = path
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    if path.file_name().is_none() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err("Expected a file in the agent workspace".into());
    }
    Ok(path)
}

fn open_source(
    workspace: &RunWorkspace,
    path: &Path,
    peers: Option<&[AgentId]>,
) -> Result<File, DaemonError> {
    let chat = Dir::open_ambient_dir(workspace.chat_root(), cap_std::ambient_authority())?;
    let mut parts = path.iter();
    let top = parts
        .next()
        .and_then(|p| p.to_str())
        .ok_or("Missing source path")?;
    let (mut dir, relative) = match top {
        crate::private_workspace::ROOT => return Err("Cannot publish daemon-private files".into()),
        "agents" => {
            let owner = parts
                .next()
                .and_then(|p| p.to_str())
                .ok_or("Missing agent ID")?;
            let id = AgentId::from(owner.parse::<i64>()?);
            if id.get() <= 0
                || owner != id.get().to_string()
                || (id != workspace.agent_id() && peers.is_some_and(|ids| !ids.contains(&id)))
            {
                return Err("File is outside this agent’s readable workspace".into());
            }
            (
                chat.open_dir_nofollow(top)?.open_dir_nofollow(owner)?,
                parts.as_path(),
            )
        }
        _ => {
            let agent = files::open_agent(workspace)?;
            // Preserve files supplied at the chat root by existing host integrations.
            // An agent's own top-level entry always takes precedence.
            let missing = match agent.symlink_metadata(top) {
                Ok(_) => false,
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Err(e) => return Err(e.into()),
            };
            let legacy = missing
                && chat.entries()?.any(|entry| {
                    entry.is_ok_and(|entry| entry.file_name() == std::ffi::OsStr::new(top))
                });
            (if legacy { chat } else { agent }, path)
        }
    };
    let name = relative.file_name().ok_or("Expected a source filename")?;
    for folder in relative
        .parent()
        .ok_or("Expected a source filename")?
        .iter()
    {
        dir = dir.open_dir_nofollow(folder)?;
    }
    Ok(files::regular_file(&dir, name)?)
}

fn dashboard_bytes(
    workspace: &RunWorkspace,
    path: &Path,
    peers: Option<&[AgentId]>,
) -> Result<Vec<u8>, DaemonError> {
    let mut data = Vec::new();
    open_source(workspace, path, peers)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > LIMIT {
        return Err("Dashboard file too large".into());
    }
    Ok(data)
}

enum Snapshot<'a> {
    File(&'a Path, Option<&'a str>, Option<&'a [AgentId]>),
    WebApp(&'a str, Option<&'a str>),
}

fn freeze(
    workspace: &RunWorkspace,
    key: &str,
    snapshot: Snapshot<'_>,
) -> Result<PathBuf, DaemonError> {
    let filename = match snapshot {
        Snapshot::File(_, Some(_), _) => FILENAME.as_ref(),
        Snapshot::File(source, None, _) => source.file_name().ok_or("Expected a filename")?,
        Snapshot::WebApp(_, _) => web_app::FILENAME.as_ref(),
    };
    let private = crate::private_workspace::open(workspace)?;
    let (_operations, _lock) = files::lock_workspace(&private)?;
    files::ensure_dir(&private, DIRECTORY)?;
    let packages = private.open_dir_nofollow(DIRECTORY)?;
    let relative = crate::private_workspace::relative(workspace.agent_id())
        .join(DIRECTORY)
        .join(key)
        .join(filename);
    if packages.open_dir_nofollow(key).is_ok() {
        return Ok(relative);
    }
    let staging = format!("{key}.pending");
    if packages.try_exists(&staging)? {
        packages.remove_dir_all(&staging)?;
    }
    packages.create_dir(&staging)?;
    let staged = (|| -> Result<(), DaemonError> {
        let dir = packages.open_dir_nofollow(&staging)?;
        let mut output = dir.create(filename)?;
        match snapshot {
            Snapshot::File(source, input, peers) => {
                write_snapshot(&mut output, workspace, source, input, peers)?;
            }
            Snapshot::WebApp(directory, source) => {
                let agent = files::open_agent(workspace)?;
                preview::check_app_publication(&agent, &private, directory)?;
                web_app::write(&mut output, &agent, directory, source)?;
            }
        }
        output.sync_all()?;
        packages.rename(&staging, &packages, key)?;
        Ok(())
    })();
    if staged.is_err() {
        packages.remove_dir_all(&staging)?;
    }
    staged?;
    Ok(relative)
}

fn write_snapshot(
    output: &mut File,
    workspace: &RunWorkspace,
    source: &Path,
    input: Option<&str>,
    peers: Option<&[AgentId]>,
) -> Result<(), DaemonError> {
    if let Some(input) = input {
        let html = dashboard_bytes(workspace, source, peers)?;
        let input = dashboard_bytes(workspace, &workspace_path(input)?, peers)?;
        std::str::from_utf8(&html)?;
        serde_json::from_slice::<Value>(&input)?;
        let mut zip = ZipWriter::new(&mut *output);
        for (name, data) in [(HTML, html), (INPUT, input)] {
            zip.start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )?;
            zip.write_all(&data)?;
        }
        zip.finish()?;
    } else {
        io::copy(&mut open_source(workspace, source, peers)?, output)?;
    }
    Ok(())
}

pub(crate) fn member(file: impl Read + Seek, name: &str) -> Result<Vec<u8>, DaemonError> {
    let mut zip = ZipArchive::new(file)?;
    if zip.len() != 2 || zip.index_for_name(HTML).is_none() || zip.index_for_name(INPUT).is_none() {
        return Err("Invalid dashboard package".into());
    }
    let mut bytes = Cursor::new(Vec::new());
    let entry = zip.by_name(name)?;
    if entry.size() > LIMIT as u64 {
        return Err("Dashboard file too large".into());
    }
    std::io::copy(&mut entry.take(LIMIT as u64 + 1), &mut bytes)?;
    if bytes.position() > LIMIT as u64 {
        return Err("Dashboard file too large".into());
    }
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use wakefold::{ChatId, WorkspaceStore};

    #[test]
    fn publishes_command_paths_and_preserves_peer_permissions() -> Result<(), DaemonError> {
        let temp = tempfile::tempdir()?;
        let chat = ChatId::new_v4();
        let mut store = WorkspaceStore::open(temp.path())?;
        let owner = store.open_run_workspace(chat, "author")?;
        let peer = store.open_run_workspace(chat, "reader")?;
        let root = owner.chat_root();
        let own = owner.agent_relative_directory();
        fs::create_dir(root.join(&own).join("data"))?;
        fs::write(root.join(&own).join("data/visits.tsv"), b"43")?;
        let relative = own.join("data/visits.tsv").to_str().unwrap().to_owned();
        for path in [
            "data/visits.tsv",
            "./data/visits.tsv",
            &relative,
            &format!("/workspace/{relative}"),
        ] {
            let mut value = String::new();
            open_source(&owner, &workspace_path(path)?, None)?.read_to_string(&mut value)?;
            assert_eq!(value, "43");
        }
        let path = Path::new(&relative);
        assert!(open_source(&peer, path, Some(&[])).is_err());
        assert!(open_source(&peer, path, Some(&[owner.agent_id()])).is_ok());
        fs::write(root.join("import.txt"), b"imported")?;
        assert!(open_source(&owner, Path::new("import.txt"), None).is_ok());
        for path in [
            "../visits.tsv",
            "/etc/passwd",
            "/workspace/agents/1/../2/file",
            ".",
        ] {
            assert!(workspace_path(path).is_err());
        }
        let key = "wakefold-00000000000000000000000000000001";
        let dash = "wakefold-00000000000000000000000000000002";
        fs::write(root.join(&own).join(HTML), b"<h1>Visits</h1>")?;
        fs::write(root.join(&own).join(INPUT), b"[43]")?;
        let html = Path::new(HTML);
        assert!(
            freeze(
                &owner,
                dash,
                Snapshot::File(html, Some("missing.json"), None)
            )
            .is_err()
        );
        let package = freeze(&owner, dash, Snapshot::File(html, Some(INPUT), None))?;
        assert_eq!(member(fs::File::open(root.join(package))?, INPUT)?, b"[43]");
        let freeze_visits = || {
            freeze(
                &owner,
                key,
                Snapshot::File(Path::new("data/visits.tsv"), None, None),
            )
        };
        let frozen = freeze_visits()?;
        fs::write(root.join(&relative), b"44")?;
        assert_eq!(fs::read(root.join(freeze_visits()?))?, b"43");
        assert!(open_source(&owner, &frozen, None).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join(frozen), root.join(own).join("alias"))?;
            assert!(open_source(&owner, Path::new("alias"), None).is_err());
        }
        Ok(())
    }
}
