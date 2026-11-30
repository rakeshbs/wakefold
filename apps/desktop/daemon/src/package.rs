//! Publish one immutable ZIP revision containing the HTML view and its JSON input.

use std::io::{Cursor, Read, Seek, Write};
use std::path::Path;

use async_trait::async_trait;
use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::Value;
use wakefold::{
    ArtifactPublication, PublishArtifact, RunWorkspace, Tool, ToolContext, ToolError, ToolOutput,
    ToolRecovery, ToolSpec,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{DaemonError, files};

pub(crate) const HTML: &str = "dashboard.html";
pub(crate) const INPUT: &str = "input.json";
pub(crate) const LIMIT: usize = 4 * 1024 * 1024;
const DIRECTORY: &str = ".wakefold-packages";
const FILENAME: &str = "dashboard.wakefold.zip";

pub(crate) struct Publish;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PublishFiles {
    title: String,
    /// Use the publish_path from a file tool, or the path from a renderer.
    path: String,
    /// For a dashboard pass its separate JSON file in the same call.
    input_path: Option<String>,
    /// Supply the existing artifact ID to publish its next revision.
    artifact_id: Option<i64>,
}

#[async_trait]
impl Tool for Publish {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("publish", "Publish a file or one interactive dashboard revision. For dashboards pass the HTML path and the separate input_path together. The page can fetch('./input.json').", schema_for!(PublishFiles).to_value())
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
        let args: PublishFiles =
            serde_json::from_value(arguments.clone()).map_err(|e| ToolError::new(e.to_string()))?;
        let Some(input) = args.input_path else {
            let mut single = arguments.clone();
            if let Some(fields) = single.as_object_mut() {
                fields.remove("input_path");
                fields.insert(
                    "path".into(),
                    serde_json::json!(crate::private_workspace::rendered_path(Path::new(
                        &args.path
                    ))),
                );
            }
            return PublishArtifact.call_with_output(context, &single).await;
        };
        let workspace = context
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let key = context
            .tool_call_key()
            .filter(|key| files::valid_key(key))
            .ok_or_else(|| ToolError::new("Missing durable publication key"))?
            .to_owned();
        let path =
            tokio::task::spawn_blocking(move || freeze(&workspace, &key, &args.path, &input))
                .await
                .map_err(|e| ToolError::new(e.to_string()))?
                .map_err(|e| ToolError::new(e.to_string()))?;
        let mut publication = ArtifactPublication::new(args.title, path);
        if let Some(id) = args.artifact_id {
            publication = publication.with_artifact_id(id);
        }
        Ok(ToolOutput::PublishArtifact(publication))
    }
}

fn source(
    agent: &Dir,
    private: &Dir,
    workspace: &RunWorkspace,
    path: &str,
    member: &str,
) -> Result<Vec<u8>, DaemonError> {
    let path = Path::new(path);
    let resolved = crate::private_workspace::rendered_path(path);
    let relative = resolved
        .strip_prefix(crate::private_workspace::relative(workspace.agent_id()))
        .or_else(|_| resolved.strip_prefix(workspace.agent_relative_directory()))
        .unwrap_or(&resolved);
    let path = relative.to_str().ok_or("Invalid source path")?;
    if let Some(suffix) = path.strip_prefix(".wakefold-dashboards/") {
        let parts: Vec<_> = suffix.split('/').collect();
        let [id, revision, name] = parts.as_slice() else {
            return Err("Invalid rendered dashboard path".into());
        };
        if !files::valid_key(id) || !files::valid_key(revision) || *name != member {
            return Err("Invalid rendered dashboard file".into());
        }
        let dir = private
            .open_dir_nofollow(".wakefold-dashboards")?
            .open_dir_nofollow(id)?
            .open_dir_nofollow(revision)?;
        files::read_limited(&dir, member, LIMIT)
    } else {
        files::read(agent, path, LIMIT)
    }
}

fn freeze(
    workspace: &RunWorkspace,
    key: &str,
    html: &str,
    input: &str,
) -> Result<std::path::PathBuf, DaemonError> {
    let agent = files::open_agent(workspace)?;
    let private = crate::private_workspace::open(workspace)?;
    let (_operations, _lock) = files::lock_workspace(&private)?;
    match private.create_dir(DIRECTORY) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let packages = private.open_dir_nofollow(DIRECTORY)?;
    let relative = crate::private_workspace::relative(workspace.agent_id())
        .join(DIRECTORY)
        .join(key)
        .join(FILENAME);
    if packages.open_dir_nofollow(key).is_ok() {
        return Ok(relative);
    }
    let html = source(&agent, &private, workspace, html, HTML)?;
    let input = source(&agent, &private, workspace, input, INPUT)?;
    std::str::from_utf8(&html)?;
    serde_json::from_slice::<Value>(&input)?;
    let staging = format!("{key}.pending");
    if packages.try_exists(&staging)? {
        packages.remove_dir_all(&staging)?;
    }
    packages.create_dir(&staging)?;
    let dir = packages.open_dir_nofollow(&staging)?;
    let mut zip = ZipWriter::new(dir.create(FILENAME)?);
    for (name, data) in [(HTML, html), (INPUT, input)] {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        zip.write_all(&data)?;
    }
    zip.finish()?.sync_all()?;
    packages.rename(staging, &packages, key)?;
    Ok(relative)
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
