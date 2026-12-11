//! Track explicitly previewed agent files and app directories as validated snapshots.

use std::path::Path;

use async_trait::async_trait;
use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wakefold::{AgentId, ChatId, Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, files, package::LIMIT, web_app};

const DIRECTORY: &str = ".wakefold-previews";
const CURRENT: &str = "current.json";

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    title: String,
    /// The HTML file relative to your own workspace.
    path: Option<String>,
    /// The separate JSON source made available to the page as ./input.json.
    input_path: Option<String>,
    /// The agent-relative directory containing a web app's index.html and assets.
    directory: Option<String>,
    /// For compiled apps, refresh only after a command names this preview_directory and succeeds.
    #[serde(default)]
    build_only: bool,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    definition: Definition,
    view_revision: String,
    input_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct DraftSummary {
    pub(crate) agent_id: AgentId,
    pub(crate) dashboard_id: String,
    pub(crate) title: String,
    pub(crate) view_revision: String,
    pub(crate) input_revision: Option<String>,
    pub(crate) web_app: bool,
    pub(crate) warning: Option<String>,
}

impl Checkpoint {
    fn read(dir: &Dir) -> Result<Self, DaemonError> {
        Ok(serde_json::from_slice(&files::read_limited(
            dir, CURRENT, 16384,
        )?)?)
    }

    fn contents(&self, dir: &Dir) -> Result<Value, DaemonError> {
        if self.definition.directory.is_some() {
            return Ok(json!({"web_app":true, "title":self.definition.title}));
        }
        let read = |hash: &str| -> Result<String, DaemonError> {
            if !valid_revision(hash) {
                return Err("Invalid preview revision".into());
            }
            Ok(String::from_utf8(files::read_limited(dir, hash, LIMIT)?)?)
        };
        Ok(json!({
            "source": read(&self.view_revision)?,
            "input_text": self.input_revision.as_deref().map(read).transpose()?,
            "title": self.definition.title,
        }))
    }

    fn summary(self, agent_id: AgentId, dashboard_id: String) -> DraftSummary {
        DraftSummary {
            agent_id,
            dashboard_id,
            title: self.definition.title,
            view_revision: self.view_revision,
            input_revision: self.input_revision,
            web_app: self.definition.directory.is_some(),
            warning: self.warning,
        }
    }
}

pub(crate) struct PreviewTool;
#[async_trait]
impl Tool for PreviewTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("preview", "Open a live preview. Pass path for an HTML file and input_path for optional dashboard data. For a web app with index.html and assets, pass directory instead of path. Use build_only for compiled projects and name the same directory in workspace.run_command's preview_directory after registration. Source edits refresh plain apps automatically.", schema_for!(Definition).to_value()).with_recovery(ToolRecovery::RetryAfterCrash)
    }
    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("Preview requires an agent workspace"))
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
        let definition = match Definition::deserialize(arguments) {
            Ok(definition) => definition,
            Err(error) => return Ok(json!({"error": error.to_string()})),
        };
        let result = tokio::task::spawn_blocking(move || {
            register(
                &files::open_agent(&workspace)?,
                &crate::private_workspace::open(&workspace)?,
                definition,
            )
        })
        .await
        .map_err(|e| ToolError::new(e.to_string()))?;
        Ok(result.unwrap_or_else(|e| json!({"error":e.to_string()})))
    }
}

pub(super) fn register(
    agent: &Dir,
    private: &Dir,
    definition: Definition,
) -> Result<Value, DaemonError> {
    let (kind, target) = match (&definition.path, &definition.directory) {
        (Some(path), None) if !definition.build_only => ("file", path),
        (None, Some(directory)) if definition.input_path.is_none() => ("app", directory),
        _ => {
            return Err(
                "Specify either path or directory, with build_only available for directories"
                    .into(),
            );
        }
    };
    if definition.title.trim().is_empty()
        || definition.title.len() > 512
        || target.len() > 4096
        || definition
            .input_path
            .as_ref()
            .is_some_and(|p| p.len() > 4096)
    {
        return Err("Use a short title and valid workspace paths".into());
    }
    let (_operations, _lock) = files::lock_workspace(private)?;
    let id = if kind == "app" {
        app_preview_id(target)
    } else {
        format!("wakefold-{}", &files::version(target.as_bytes())[..32])
    };
    files::ensure_dir(private, DIRECTORY)?;
    let root = private.open_dir_nofollow(DIRECTORY)?;
    files::ensure_dir(&root, &id)?;
    snapshot(agent, &root.open_dir_nofollow(&id)?, definition)?;
    Ok(json!({"kind":"artifact_preview","preview_id":id}))
}

fn app_preview_id(directory: &str) -> String {
    let identity = format!("app:{directory}");
    format!("wakefold-{}", &files::version(identity.as_bytes())[..32])
}

// The caller holds the same workspace lock as successful builds and file edits.
pub(crate) fn check_app_publication(
    agent: &Dir,
    private: &Dir,
    directory: &str,
) -> Result<(), DaemonError> {
    if let Some((_, current)) = checkpoint(private, &app_preview_id(directory))?
        && current.definition.build_only
    {
        if current.warning.is_some() {
            return Err("The registered app build failed. Run a successful build with preview_directory before publishing.".into());
        }
        if files::version(&web_app::draft(agent, directory)?) != current.view_revision {
            return Err("The app output differs from the last successful preview. Run the build with preview_directory before publishing.".into());
        }
    }
    Ok(())
}

// Each blob is immutable. An interruption can leave an unused blob but never a mismatched pair.
fn blob(dir: &Dir, bytes: &[u8]) -> Result<String, DaemonError> {
    let hash = files::version(bytes);
    if !dir.try_exists(&hash)? {
        files::stage_bytes(dir, "blob.tmp", bytes)?;
        dir.rename("blob.tmp", dir, &hash)?;
    }
    Ok(hash)
}

fn snapshot(agent: &Dir, dir: &Dir, definition: Definition) -> Result<bool, DaemonError> {
    let view = if let Some(directory) = &definition.directory {
        web_app::draft(agent, directory)?
    } else {
        let html = files::read(
            agent,
            definition.path.as_deref().ok_or("Missing preview file")?,
            LIMIT,
        )?;
        if std::str::from_utf8(&html)?.trim().is_empty() {
            return Err("Empty HTML file".into());
        }
        html
    };
    let input_revision = if let Some(path) = &definition.input_path {
        let input = files::read(agent, path, LIMIT)?;
        serde_json::from_slice::<Value>(&input)?;
        Some(blob(dir, &input)?)
    } else {
        None
    };
    let next = Checkpoint {
        definition,
        input_revision,
        view_revision: blob(dir, &view)?,
        warning: None,
    };
    let changed = save_checkpoint(dir, &next)?;
    // Writers hold the workspace lock. Prune only after both new blobs are committed.
    if let Err(error) = prune_blobs(dir, &next) {
        tracing::warn!(%error, "could not clean up obsolete preview files");
    }
    Ok(changed)
}

fn prune_blobs(dir: &Dir, current: &Checkpoint) -> std::io::Result<()> {
    // Include orphans left by interrupted writes and older versions of the daemon.
    for entry in dir.entries()? {
        let Ok(hash) = entry?.file_name().into_string() else {
            continue;
        };
        if !valid_revision(&hash)
            || hash == current.view_revision
            || Some(&hash) == current.input_revision.as_ref()
        {
            continue;
        }
        if let Err(error) = dir.remove_file(hash) {
            tracing::warn!(%error, "could not remove obsolete preview file");
        }
    }
    Ok(())
}

fn save_checkpoint(dir: &Dir, current: &Checkpoint) -> Result<bool, DaemonError> {
    let bytes = serde_json::to_vec(current)?;
    if dir.try_exists(CURRENT)? && files::read_limited(dir, CURRENT, 16384)? == bytes {
        return Ok(false);
    }
    files::stage_bytes(dir, "current.tmp", &bytes)?;
    dir.rename("current.tmp", dir, CURRENT)?;
    Ok(true)
}

fn registered(agent: &Dir) -> std::io::Result<Option<Dir>> {
    match agent.open_dir_nofollow(DIRECTORY) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn each(
    root: &Dir,
    mut visit: impl FnMut(String, Dir, Checkpoint) -> Result<(), DaemonError>,
) -> Result<(), DaemonError> {
    for entry in root.entries()? {
        let entry = entry?;
        if let Ok(id) = entry.file_name().into_string()
            && files::valid_key(&id)
            && let Ok(dir) = root.open_dir_nofollow(&id)
            && let Ok(current) = Checkpoint::read(&dir)
        {
            visit(id, dir, current)?;
        }
    }
    Ok(())
}

pub(crate) fn refresh(
    agent: &Dir,
    private: &Dir,
    path: &str,
    result: &mut Value,
) -> Result<(), DaemonError> {
    let Some(root) = registered(private)? else {
        return Ok(());
    };
    let (_operations, _lock) = files::lock_workspace(private)?;
    refresh_matching(agent, &root, Refresh::Edit(path), result)
}

enum Refresh<'a> {
    Edit(&'a str),
    #[cfg(feature = "sandbox")]
    Command(Option<&'a str>),
}

#[cfg(feature = "sandbox")]
pub(crate) fn after_command(
    agent: &Dir,
    private: &Dir,
    preview_directory: Option<&str>,
    result: &mut Value,
) -> Result<(), DaemonError> {
    if let Some(root) = registered(private)? {
        refresh_matching(agent, &root, Refresh::Command(preview_directory), result)?;
    }
    Ok(())
}

fn refresh_matching(
    agent: &Dir,
    root: &Dir,
    refresh: Refresh<'_>,
    result: &mut Value,
) -> Result<(), DaemonError> {
    let mut changed = false;
    each(root, |_, dir, mut current| {
        let definition = &current.definition;
        let matches = match (&refresh, definition.directory.as_deref()) {
            (Refresh::Edit(path), None) => {
                definition.path.as_deref() == Some(path)
                    || definition.input_path.as_deref() == Some(path)
            }
            (Refresh::Edit(path), Some(directory)) => {
                !definition.build_only && Path::new(path).starts_with(directory)
            }
            #[cfg(feature = "sandbox")]
            (Refresh::Command(_), None) => true,
            #[cfg(feature = "sandbox")]
            (Refresh::Command(target), Some(directory)) => {
                target.map_or(!definition.build_only, |target| target == directory)
            }
        };
        if !matches {
            return Ok(());
        }
        #[cfg(feature = "sandbox")]
        if let (Refresh::Command(target), Some(directory)) = (&refresh, &definition.directory)
            && (result["exit_code"] != 0 || result["timed_out"] == true)
        {
            if *target == Some(directory.as_str()) {
                let detail = result["stderr"]
                    .as_str()
                    .or_else(|| result["error"].as_str())
                    .unwrap_or("")
                    .trim();
                let detail: String = detail.chars().take(1500).collect();
                let message = if detail.is_empty() {
                    "Build failed. Showing the previous preview.".to_owned()
                } else {
                    format!("Build failed. Showing the previous preview.\n{detail}")
                };
                result["preview_warning"] = json!(&message);
                current.warning = Some(message);
                changed |= save_checkpoint(&dir, &current)?;
            }
            return Ok(());
        }
        match snapshot(agent, &dir, definition.clone()) {
            Err(error) => {
                let message = format!("Showing the previous preview. {error}");
                result["preview_warning"] = json!(&message);
                if current.definition.directory.is_some() {
                    current.warning = Some(message);
                    changed |= save_checkpoint(&dir, &current)?;
                }
            }
            Ok(updated) => changed |= updated,
        }
        Ok(())
    })?;
    if changed {
        result["kind"] = json!("artifact_preview");
    }
    Ok(())
}

fn list(agent: &Dir, agent_id: AgentId, drafts: &mut Vec<DraftSummary>) -> Result<(), DaemonError> {
    if let Some(root) = registered(agent)? {
        each(&root, |id, _, current| {
            drafts.push(current.summary(agent_id, id));
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) fn load(agent: &Dir, id: &str) -> Result<Option<Value>, DaemonError> {
    let Some((dir, current)) = checkpoint(agent, id)? else {
        return Ok(None);
    };
    load_snapshot(&dir, current).map(Some)
}

fn load_snapshot(dir: &Dir, mut current: Checkpoint) -> Result<Value, DaemonError> {
    loop {
        match current.contents(dir) {
            Err(error) if is_not_found(&error) => {
                // Cleanup may have raced opening either blob. Retry the whole pair only
                // when a newer checkpoint superseded it. A missing live blob is an error.
                let latest = Checkpoint::read(dir)?;
                if latest.view_revision == current.view_revision
                    && latest.input_revision == current.input_revision
                {
                    return Err(error);
                }
                current = latest;
            }
            result => return result,
        }
    }
}

fn valid_revision(revision: &str) -> bool {
    revision.len() == 64 && revision.bytes().all(|c| c.is_ascii_hexdigit())
}

fn is_not_found(error: &DaemonError) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn checkpoint(agent: &Dir, id: &str) -> Result<Option<(Dir, Checkpoint)>, DaemonError> {
    if !files::valid_key(id) {
        return Ok(None);
    }
    let Some(root) = registered(agent)? else {
        return Ok(None);
    };
    let dir = match root.open_dir_nofollow(id) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Registration creates the directory before the first snapshot can be validated.
    match Checkpoint::read(&dir) {
        Ok(current) => Ok(Some((dir, current))),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn open_agents(root: &Path, chat: ChatId) -> std::io::Result<Dir> {
    Dir::open_ambient_dir(root, cap_std::ambient_authority())?
        .open_dir_nofollow(chat.to_string())?
        .open_dir_nofollow(crate::private_workspace::ROOT)
}

pub(crate) fn list_drafts(root: &Path, chat: ChatId) -> Result<Vec<DraftSummary>, DaemonError> {
    let agents = match open_agents(root, chat) {
        Ok(agents) => agents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut drafts = Vec::new();
    for entry in agents.entries()? {
        let entry = entry?;
        let agent = entry.file_name();
        let Some(agent_id) = agent
            .to_str()
            .and_then(|agent| agent.parse::<i64>().ok())
            .map(AgentId::from)
        else {
            continue;
        };
        let Ok(agent_dir) = agents.open_dir_nofollow(agent) else {
            continue;
        };
        list(&agent_dir, agent_id, &mut drafts)?;
    }
    drafts.sort_by(|a, b| (a.agent_id, &a.dashboard_id).cmp(&(b.agent_id, &b.dashboard_id)));
    Ok(drafts)
}

pub(crate) fn load_draft(
    root: &Path,
    chat: ChatId,
    agent: AgentId,
    id: &str,
) -> Result<Option<Value>, DaemonError> {
    let Some(agent_dir) = draft_agent(root, chat, agent)? else {
        return Ok(None);
    };
    load(&agent_dir, id)
}

pub(crate) fn app_bundle(
    root: &Path,
    chat: ChatId,
    agent: AgentId,
    id: &str,
    revision: &str,
) -> Result<Option<Vec<u8>>, DaemonError> {
    let Some(agent_dir) = draft_agent(root, chat, agent)? else {
        return Ok(None);
    };
    let Some((dir, current)) = checkpoint(&agent_dir, id)? else {
        return Ok(None);
    };
    if current.definition.directory.is_none()
        || !valid_revision(revision)
        || current.view_revision != revision
    {
        return Ok(None);
    }
    match files::read_limited(&dir, revision, web_app::MAX_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn draft_agent(root: &Path, chat: ChatId, agent: AgentId) -> Result<Option<Dir>, DaemonError> {
    if agent.get() <= 0 {
        return Ok(None);
    }
    let agent_dir = match open_agents(root, chat)
        .and_then(|dir| dir.open_dir_nofollow(agent.get().to_string()))
    {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(agent_dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use wakefold::WorkspaceStore;

    #[test]
    fn dashboard_keeps_only_the_current_pair_after_refresh() -> Result<(), DaemonError> {
        let temp = tempfile::tempdir()?;
        let mut store = WorkspaceStore::open(temp.path())?;
        let workspace = store.open_run_workspace(ChatId::new_v4(), "dashboard")?;
        let agent = files::open_agent(&workspace)?;
        let private = crate::private_workspace::open(&workspace)?;
        agent.write("index.html", "<p>0</p>")?;
        agent.write("data.json", "0")?;
        let definition = serde_json::from_value(json!({
            "title":"Count", "path":"index.html", "input_path":"data.json"
        }))?;
        let result = register(&agent, &private, definition)?;
        let id = result["preview_id"].as_str().unwrap();
        let (dir, first) = checkpoint(&private, id)?.unwrap();
        let mut opened = files::regular_file(&dir, &first.view_revision)?;
        blob(&dir, b"orphan")?;
        for count in 1..=10 {
            agent.write("index.html", format!("<p>{count}</p>"))?;
            agent.write("data.json", count.to_string())?;
            refresh(&agent, &private, "data.json", &mut json!({}))?;
        }
        assert_eq!(dir.entries()?.count(), 3); // current.json and two blobs
        let latest = load(&private, id)?.unwrap();
        assert_eq!(latest["source"], "<p>10</p>");
        assert_eq!(latest["input_text"], "10");
        assert_eq!(load_snapshot(&dir, first)?, latest);
        let mut original = String::new();
        opened.read_to_string(&mut original)?;
        assert_eq!(original, "<p>0</p>");

        agent.write("data.json", "{")?;
        refresh(&agent, &private, "data.json", &mut json!({}))?;
        assert_eq!(load(&private, id)?.unwrap(), latest);

        // The HTML and input may refer to the same immutable bytes.
        agent.write("index.html", "10")?;
        agent.write("data.json", "10")?;
        refresh(&agent, &private, "index.html", &mut json!({}))?;
        assert_eq!(dir.entries()?.count(), 2);
        let shared = Checkpoint::read(&dir)?;
        agent.write("data.json", "11")?;
        refresh(&agent, &private, "data.json", &mut json!({}))?;
        assert_eq!(load(&private, id)?.unwrap()["source"], "10");
        assert_eq!(load_snapshot(&dir, shared)?["input_text"], "10");

        dir.remove_file(files::version(b"11"))?;
        assert!(load(&private, id).is_err());
        Ok(())
    }

    #[test]
    fn failed_first_preview_does_not_prevent_publication() -> Result<(), DaemonError> {
        let temp = tempfile::tempdir()?;
        let mut store = WorkspaceStore::open(temp.path())?;
        let workspace = store.open_run_workspace(ChatId::new_v4(), "preview")?;
        let agent = files::open_agent(&workspace)?;
        let private = crate::private_workspace::open(&workspace)?;
        agent.create_dir("dist")?;
        let app = serde_json::from_value(json!({"title":"App", "directory":"dist"}))?;
        assert!(register(&agent, &private, app).is_err());

        agent.write("dist/index.html", "<h1>Ready</h1>")?;
        check_app_publication(&agent, &private, "dist")?;

        let dir = private
            .open_dir(DIRECTORY)?
            .open_dir(app_preview_id("dist"))?;
        dir.write(CURRENT, "invalid")?;
        assert!(check_app_publication(&agent, &private, "dist").is_err());
        Ok(())
    }

    #[cfg(feature = "sandbox")]
    #[test]
    fn failed_build_keeps_last_app_checkpoint() -> Result<(), DaemonError> {
        let temp = tempfile::tempdir()?;
        let mut store = WorkspaceStore::open(temp.path())?;
        let workspace = store.open_run_workspace(ChatId::new_v4(), "build")?;
        let agent = files::open_agent(&workspace)?;
        let private = crate::private_workspace::open(&workspace)?;
        agent.create_dir("dist")?;
        agent.write("dist/index.html", "<h1>Working build</h1>")?;
        let result = register(
            &agent,
            &private,
            serde_json::from_value(json!({
                "title": "App", "directory": "dist", "build_only": true
            }))?,
        )?;
        let id = result["preview_id"].as_str().unwrap();
        let (_, first) = checkpoint(&private, id)?.unwrap();

        agent.write("dist/index.html", "<h1>New build</h1>")?;
        refresh(&agent, &private, "dist/index.html", &mut json!({}))?;
        after_command(&agent, &private, None, &mut json!({"exit_code":0}))?;
        assert_eq!(
            checkpoint(&private, id)?.unwrap().1.view_revision,
            first.view_revision
        );
        let mut failed = json!({"exit_code":1,"stderr":"Build stopped after writing HTML"});
        after_command(&agent, &private, Some("dist"), &mut failed)?;
        let (_, pending) = checkpoint(&private, id)?.unwrap();
        assert_eq!(pending.view_revision, first.view_revision);
        assert!(pending.warning.unwrap().contains("Build stopped"));
        assert_eq!(failed["kind"], "artifact_preview");
        assert!(check_app_publication(&agent, &private, "dist").is_err());

        after_command(&agent, &private, Some("dist"), &mut json!({"exit_code":0}))?;
        let (_, updated) = checkpoint(&private, id)?.unwrap();
        assert_ne!(updated.view_revision, first.view_revision);
        assert!(updated.warning.is_none());
        check_app_publication(&agent, &private, "dist")?;
        Ok(())
    }
}
