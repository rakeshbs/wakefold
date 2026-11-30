//! Track explicitly previewed agent files. The current pointer advances only after both files validate.

use std::path::Path;

use async_trait::async_trait;
use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wakefold::{AgentId, ChatId, Tool, ToolContext, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, files, package::LIMIT};

const DIRECTORY: &str = ".wakefold-previews";
const CURRENT: &str = "current.json";

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    title: String,
    /// The HTML file relative to your own workspace.
    path: String,
    /// The separate JSON source made available to the page as ./input.json.
    input_path: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    definition: Definition,
    view_revision: String,
    input_revision: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct DraftSummary {
    pub(crate) agent_id: AgentId,
    pub(crate) dashboard_id: String,
    pub(crate) title: String,
    pub(crate) view_revision: String,
    pub(crate) input_revision: Option<String>,
}

impl Checkpoint {
    fn read(dir: &Dir) -> Result<Self, DaemonError> {
        Ok(serde_json::from_slice(&files::read_limited(
            dir, CURRENT, 16384,
        )?)?)
    }
    fn summary(self, agent_id: AgentId, dashboard_id: String) -> DraftSummary {
        DraftSummary {
            agent_id,
            dashboard_id,
            title: self.definition.title,
            view_revision: self.view_revision,
            input_revision: self.input_revision,
        }
    }
}

pub(crate) struct PreviewTool;
#[async_trait]
impl Tool for PreviewTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("preview", "Open a live preview of an HTML page. For a dashboard, create the view and a separate input JSON first (empty data is fine), then call this once with their agent-relative paths. The page can fetch('./input.json'). Each successful file edit refreshes the open draft. Publish both files together when finished.", schema_for!(Definition).to_value()).with_recovery(ToolRecovery::RetryAfterCrash)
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
        let definition =
            serde_json::from_value(arguments.clone()).map_err(|e| ToolError::new(e.to_string()))?;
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
    if definition.title.trim().is_empty()
        || definition.title.len() > 512
        || definition.path.len() > 4096
        || definition
            .input_path
            .as_ref()
            .is_some_and(|p| p.len() > 4096)
    {
        return Err("Use a short title and valid workspace paths".into());
    }
    let (_operations, _lock) = files::lock_workspace(private)?;
    let id = format!(
        "wakefold-{}",
        &files::version(definition.path.as_bytes())[..32]
    );
    files::ensure_dir(private, DIRECTORY)?;
    let root = private.open_dir_nofollow(DIRECTORY)?;
    files::ensure_dir(&root, &id)?;
    snapshot(agent, &root.open_dir_nofollow(&id)?, definition)?;
    Ok(json!({"kind":"artifact_preview","preview_id":id}))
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
    let html = files::read(agent, &definition.path, LIMIT)?;
    if std::str::from_utf8(&html)?.trim().is_empty() {
        return Err("Empty HTML file".into());
    }
    let input_revision = if let Some(path) = &definition.input_path {
        let input = files::read(agent, path, LIMIT)?;
        serde_json::from_slice::<Value>(&input)?;
        Some(blob(dir, &input)?)
    } else {
        None
    };
    let current = Checkpoint {
        definition,
        input_revision,
        view_revision: blob(dir, &html)?,
    };
    let bytes = serde_json::to_vec(&current)?;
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
    refresh_matching(agent, &root, Some(path), result)
}

#[cfg(feature = "sandbox")]
pub(crate) fn after_command(
    agent: &Dir,
    private: &Dir,
    result: &mut Value,
) -> Result<(), DaemonError> {
    if let Some(root) = registered(private)? {
        refresh_matching(agent, &root, None, result)?;
    }
    Ok(())
}

fn refresh_matching(
    agent: &Dir,
    root: &Dir,
    path: Option<&str>,
    result: &mut Value,
) -> Result<(), DaemonError> {
    each(root, |_, dir, current| {
        let definition = current.definition;
        if path.is_none_or(|p| definition.path == p || definition.input_path.as_deref() == Some(p))
        {
            match snapshot(agent, &dir, definition) {
                Err(e) => {
                    result["preview_warning"] = json!(format!("Showing the previous preview: {e}"))
                }
                Ok(true) => result["kind"] = json!("artifact_preview"),
                Ok(false) => (),
            }
        }
        Ok(())
    })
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
    let current = Checkpoint::read(&dir)?;
    let read = |hash: &str| -> Result<String, DaemonError> {
        if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Invalid preview revision".into());
        }
        Ok(String::from_utf8(files::read_limited(&dir, hash, LIMIT)?)?)
    };
    Ok(Some(
        json!({"source":read(&current.view_revision)?, "input_text":current.input_revision.as_deref().map(read).transpose()?, "title":current.definition.title}),
    ))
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
    if agent.get() <= 0 || !files::valid_key(id) {
        return Ok(None);
    }
    let agent_dir = match open_agents(root, chat)
        .and_then(|dir| dir.open_dir_nofollow(agent.get().to_string()))
    {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    load(&agent_dir, id)
}
