//! Persist recoverable draft checkpoints and separate immutable export files.

use std::io::{Read as _, Write as _};
use std::path::Path;

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions};
use serde::de::DeserializeOwned;
use wakefold::{ChatId, RunWorkspace};

use super::*;
use crate::files::{self, valid_key};

const DASHBOARDS: &str = ".wakefold-dashboards";
const CURRENT: &str = "current.json";
const CHECKPOINT: &str = "draft.json";
const MAX_CHECKPOINT_BYTES: usize = 64 * 1024;
const VIEW_FILE: &str = "dashboard.html";
const INPUT_FILE: &str = "input.json";

#[derive(Deserialize, Serialize)]
struct Draft {
    view: View,
    view_revision: String,
    input_revision: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct DraftSummary {
    pub(crate) agent_id: i64,
    pub(crate) dashboard_id: String,
    pub(crate) title: String,
    pub(crate) view_revision: String,
    pub(crate) input_revision: Option<String>,
}

impl Draft {
    fn summary(&self, agent_id: i64, dashboard_id: String) -> DraftSummary {
        DraftSummary {
            agent_id,
            dashboard_id,
            title: self.view.title.clone(),
            view_revision: self.view_revision.clone(),
            input_revision: self.input_revision.clone(),
        }
    }
}

fn read_json<T: DeserializeOwned>(dir: &Dir, path: &Path, limit: usize) -> Result<T, DaemonError> {
    if !dir.metadata(path)?.is_file() {
        return Err("Expected a regular dashboard file".into());
    }
    let mut bytes = Vec::new();
    dir.open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("Dashboard file exceeds its size limit".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn checkpoint(dir: &Dir, path: &Path) -> Result<Draft, DaemonError> {
    let draft: Draft = read_json(dir, path, MAX_CHECKPOINT_BYTES)?;
    if !valid_key(&draft.view_revision)
        || draft
            .input_revision
            .as_deref()
            .is_some_and(|key| !valid_key(key))
    {
        return Err("Invalid dashboard checkpoint".into());
    }
    draft.view.validate()?;
    Ok(draft)
}

fn write_new(dir: &Dir, path: &str, bytes: &[u8]) -> Result<(), DaemonError> {
    let mut file = dir.open_with(path, OpenOptions::new().write(true).create_new(true))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn commit_draft(
    dir: &Dir,
    key: &str,
    draft: &Draft,
    html: Option<&str>,
    input: Option<&[u8]>,
) -> Result<(), DaemonError> {
    let staging = format!("{key}.pending");
    if dir.try_exists(&staging)? {
        dir.remove_dir_all(&staging)?;
    }
    dir.create_dir(&staging)?;
    let staged = dir.open_dir_nofollow(&staging)?;
    if let Some(html) = html {
        write_new(&staged, VIEW_FILE, html.as_bytes())?;
    }
    if let Some(input) = input {
        write_new(&staged, INPUT_FILE, input)?;
    }
    write_new(&staged, CHECKPOINT, &serde_json::to_vec(draft)?)?;
    drop(staged);
    dir.rename(&staging, dir, key)?;
    set_current(dir, draft)
}

fn set_current(dir: &Dir, draft: &Draft) -> Result<(), DaemonError> {
    let staging = "current.pending";
    if dir.try_exists(staging)? {
        dir.remove_file(staging)?;
    }
    write_new(dir, staging, &serde_json::to_vec(draft)?)?;
    dir.rename(staging, dir, CURRENT)?;
    Ok(())
}

pub(super) fn save(
    workspace: &RunWorkspace,
    key: &str,
    args: RenderDashboard,
) -> Result<Value, DaemonError> {
    let id = args.dashboard_id.as_deref().unwrap_or(key);
    if !valid_key(key) || !valid_key(id) {
        return Err("Invalid dashboard ID".into());
    }
    let relative = crate::private_workspace::relative(workspace.agent_id())
        .join(DASHBOARDS)
        .join(id);
    let agent = files::open_agent(workspace)?;
    let private = crate::private_workspace::open(workspace)?;
    let create = args.dashboard_id.is_none();
    if create {
        create_dir(&private, DASHBOARDS)?;
    }
    let dashboards = private
        .open_dir_nofollow(DASHBOARDS)
        .map_err(draft_open_error)?;
    if create {
        create_dir(&dashboards, id)?;
    }
    let dir = dashboards.open_dir_nofollow(id).map_err(draft_open_error)?;
    let lock = dir
        .open_with(
            "write.lock",
            OpenOptions::new()
                .write(true)
                .create(true)
                .follow(FollowSymlinks::No),
        )?
        .into_std();
    lock.lock()?;
    let saved = Path::new(key).join(CHECKPOINT);
    let draft = if dir.try_exists(&saved)? {
        let saved = checkpoint(&dir, &saved)?;
        // A restart can occur after saving the files and before updating the live draft.
        set_current(&dir, &saved)?;
        saved
    } else {
        let previous = if create {
            None
        } else {
            Some(checkpoint(&dir, Path::new(CURRENT))?)
        };
        let view: View =
            serde_json::from_slice(&files::read(&agent, &args.view_path, MAX_CHECKPOINT_BYTES)?)?;
        view.validate()?;
        if previous
            .as_ref()
            .is_some_and(|draft| draft.view.fields != view.fields)
        {
            return Err("The draft's input fields are fixed. Start a new dashboard for a different input schema".into());
        }
        let previous_input = previous
            .as_ref()
            .and_then(|draft| draft.input_revision.as_deref());
        let input = args
            .input_path
            .as_deref()
            .map(|path| {
                let bytes = files::read(&agent, path, MAX_INPUT_BYTES)?;
                validate_input(&view, &serde_json::from_slice(&bytes)?)?;
                Ok::<_, DaemonError>(bytes)
            })
            .transpose()?;
        let new_input = match (&input, previous_input) {
            (Some(bytes), Some(revision))
                if dir.read(Path::new(revision).join(INPUT_FILE))? == *bytes =>
            {
                None
            }
            (input, _) => input.as_deref(),
        };
        let html = previous
            .as_ref()
            .is_none_or(|old| old.view != view)
            .then(|| render(&view, id));
        let view_revision = previous
            .as_ref()
            .filter(|_| html.is_none())
            .map_or(key, |draft| &draft.view_revision)
            .to_owned();
        let draft = Draft {
            view,
            view_revision,
            input_revision: if new_input.is_some() {
                Some(key.to_owned())
            } else {
                previous_input.map(str::to_owned)
            },
        };
        commit_draft(&dir, key, &draft, html.as_deref(), new_input)?;
        draft
    };
    Ok(json!({
        "kind": "dashboard_draft",
        "dashboard_id": id,
        "title": draft.view.title,
        "view_revision": draft.view_revision,
        "input_revision": draft.input_revision,
        "path": relative.join(&draft.view_revision).join(VIEW_FILE),
        "input_path": draft.input_revision.as_ref().map(|revision| relative.join(revision).join(INPUT_FILE)),
    }))
}

fn create_dir(dir: &Dir, name: &str) -> std::io::Result<()> {
    match dir.create_dir(name) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

fn draft_open_error(error: std::io::Error) -> DaemonError {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            "Dashboard ID was not found in this agent's workspace".into()
        }
        _ => error.into(),
    }
}

fn validate_input(view: &View, input: &Input) -> Result<(), DaemonError> {
    if input.schema_version != INPUT_VERSION {
        return Err("Unsupported dashboard data version".into());
    }
    view.validate_rows(&input.rows)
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
        let Some(agent_id) = agent.to_str().and_then(|agent| agent.parse::<i64>().ok()) else {
            continue;
        };
        let Ok(agent_dir) = agents.open_dir_nofollow(agent) else {
            continue;
        };
        crate::preview::list(&agent_dir, agent_id, &mut drafts)?;
        let Ok(dashboards) = agent_dir.open_dir_nofollow(DASHBOARDS) else {
            continue;
        };
        for entry in dashboards.entries()? {
            let entry = entry?;
            if let Ok(id) = entry.file_name().into_string()
                && valid_key(&id)
                && let Ok(draft) = checkpoint(&dashboards, &Path::new(&id).join(CURRENT))
            {
                drafts.push(draft.summary(agent_id, id));
            }
        }
    }
    drafts.sort_by(|a, b| (a.agent_id, &a.dashboard_id).cmp(&(b.agent_id, &b.dashboard_id)));
    Ok(drafts)
}

pub(crate) fn load_draft(
    root: &Path,
    chat: ChatId,
    agent: i64,
    id: &str,
) -> Result<Option<Value>, DaemonError> {
    if agent <= 0 || !valid_key(id) {
        return Ok(None);
    }
    let agent_dir =
        match open_agents(root, chat).and_then(|dir| dir.open_dir_nofollow(agent.to_string())) {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
    if let Some(snapshot) = crate::preview::load(&agent_dir, id)? {
        return Ok(Some(snapshot));
    }
    let dir = match agent_dir
        .open_dir_nofollow(DASHBOARDS)
        .and_then(|dir| dir.open_dir_nofollow(id))
    {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !dir.try_exists(CURRENT)? {
        return Ok(None);
    }
    let draft = checkpoint(&dir, Path::new(CURRENT))?;
    let input: Option<Input> = draft
        .input_revision
        .as_ref()
        .map(|key| read_json(&dir, &Path::new(key).join(INPUT_FILE), MAX_INPUT_BYTES))
        .transpose()?;
    if let Some(input) = &input {
        validate_input(&draft.view, input)?;
    }
    Ok(Some(json!({
        "dashboard_id": id,
        "view_revision": draft.view_revision,
        "input_revision": draft.input_revision,
        "view": draft.view,
        "input": input,
        "live": true,
    })))
}
