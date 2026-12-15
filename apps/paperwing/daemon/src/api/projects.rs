//! Per-daemon projects. A chat has one immutable owner. Project edits use
//! optimistic concurrency so a delayed approval cannot overwrite newer facts.
mod context;
use super::*;
use std::path::{Path as Dir, PathBuf};
use wakefold_chat_ui::{
    projects::{FileLink, Project},
    schedules::Source,
    search::Source as Link,
};

type Result<T> = std::result::Result<T, ApiError>;
const UNKNOWN: ApiError = ApiError(StatusCode::NOT_FOUND, "Unknown project.");
const STALE: ApiError = ApiError(
    StatusCode::CONFLICT,
    "This project changed. Reopen it to see the latest version.",
);
pub(super) const DENIED: ApiError = ApiError(
    StatusCode::FORBIDDEN,
    "This source is unavailable in the project.",
);

#[derive(Clone)]
pub(crate) struct Projects {
    path: PathBuf,
    entries: Arc<Mutex<Vec<Project>>>,
}

impl Projects {
    pub(super) fn open(dir: &Dir) -> std::result::Result<Self, crate::DaemonError> {
        let path = dir.join("projects.json");
        let entries: Vec<Project> = match std::fs::File::open(&path) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut chats = std::collections::BTreeSet::new();
        let mut ids = std::collections::BTreeSet::new();
        for p in &entries {
            if p.revision == 0 || !ids.insert(p.id) || !p.chats.iter().all(|id| chats.insert(*id)) {
                return Err("Invalid project membership".into());
            }
        }
        Ok(Self {
            path,
            entries: Arc::new(Mutex::new(entries)),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Vec<Project>>> {
        self.entries.lock().map_err(ApiError::internal)
    }

    pub(super) fn owner(&self, chat: ChatId) -> Result<Option<ChatId>> {
        Ok(self
            .lock()?
            .iter()
            .find(|p| p.chats.contains(&chat))
            .map(|p| p.id))
    }

    pub(super) fn get(&self, id: ChatId) -> Result<Project> {
        self.lock()?
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or(UNKNOWN)
    }

    pub(super) fn scope(&self, context: &wakefold::ToolContext) -> Result<Option<ChatId>> {
        let root = context.workspace().ok_or(UNKNOWN)?.chat_root();
        self.owner(
            root.file_name()
                .and_then(|n| n.to_str()?.parse().ok())
                .ok_or(UNKNOWN)?,
        )
    }

    pub(super) fn allows(&self, id: Option<ChatId>, source: &Source) -> bool {
        id.is_none_or(|id| self.get(id).is_ok_and(|p| p.permits(source)))
    }

    fn persist(&self, next: &[Project]) -> Result<()> {
        let dir = self.path.parent().expect("state directory");
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(ApiError::internal)?;
        serde_json::to_writer(&mut tmp, next).map_err(ApiError::internal)?;
        tmp.as_file().sync_all().map_err(ApiError::internal)?;
        tmp.persist(&self.path).map_err(ApiError::internal)?;
        Ok(())
    }

    // Called before the first turn can be dispatched, including clock recovery.
    pub(super) fn bind(&self, id: ChatId, chat: ChatId) -> Result<()> {
        let mut entries = self.lock()?;
        if let Some(p) = entries.iter().find(|p| p.chats.contains(&chat)) {
            return if p.id == id { Ok(()) } else { Err(STALE) };
        }
        let mut next = entries.clone();
        next.iter_mut()
            .find(|p| p.id == id)
            .ok_or(UNKNOWN)?
            .chats
            .insert(chat);
        self.persist(&next)?;
        *entries = next;
        Ok(())
    }

    fn save(&self, mut p: Project) -> Result<Project> {
        p.name = p.name.trim().to_owned();
        if p.name.is_empty()
            || p.name.chars().count() > 100
            || p.instructions.len() > 8192
            || p.facts.len() > 64
            || p.facts.iter().any(|(k, v)| {
                k.trim().is_empty() || k.len() > 128 || v.trim().is_empty() || v.len() > 2048
            })
            || serde_json::to_vec(&p.facts)
                .map_err(ApiError::internal)?
                .len()
                > 16384
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Use a name up to 100 characters, 8 KiB of instructions and up to 64 named facts (16 KiB total, 2 KiB each).",
            ));
        }
        let mut entries = self.lock()?;
        let mut next = entries.clone();
        if next
            .iter()
            .any(|other| other.id != p.id && other.name.eq_ignore_ascii_case(&p.name))
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Choose another project name.",
            ));
        }
        p.chats.clear();
        let previous = next.iter_mut().find(|old| old.id == p.id);
        if previous.as_ref().map_or(0, |old| old.revision) != p.revision {
            return Err(STALE);
        }
        p.revision = p.revision.checked_add(1).ok_or(STALE)?;
        if let Some(old) = previous {
            p.chats.clone_from(&old.chats);
            *old = p.clone();
        } else {
            next.push(p.clone());
        }
        self.persist(&next)?;
        *entries = next;
        Ok(p)
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects", get(list).post(save))
        .route("/projects/sources", get(sources))
        .route("/projects/{id}/chats", post(chat))
        .route("/projects/{id}/files", get(files))
}

async fn list(State(s): State<AppState>) -> Result<Json<Vec<Project>>> {
    Ok(Json(s.schedules.projects.lock()?.clone()))
}

async fn sources(State(s): State<AppState>) -> Result<Json<Vec<Source>>> {
    let mut sources: Vec<_> = s
        .schedules
        .tools
        .iter()
        .cloned()
        .map(|name| Source::Tool { name })
        .collect();
    if let Some(manager) = s.connections.as_deref() {
        sources.extend(manager.project_sources(false).await?);
    }
    Ok(Json(sources))
}

async fn save(State(s): State<AppState>, Json(p): Json<Project>) -> Result<Json<Project>> {
    // Existing grants can be removed while a connection is offline.
    let projects = s.schedules.projects.clone();
    let old = projects.get(p.id).ok();
    if p.sources
        .iter()
        .any(|v| !old.as_ref().is_some_and(|o| o.sources.contains(v)))
    {
        let available = sources(State(s.clone())).await?.0;
        if p.sources
            .iter()
            .any(|v| !available.contains(v) && !old.as_ref().is_some_and(|o| o.sources.contains(v)))
        {
            return Err(DENIED);
        }
    }
    s.write(move |_| projects.save(p).map(Json)).await
}

async fn chat(State(s): State<AppState>, Path(id): Path<ChatId>) -> Result<Json<ChatId>> {
    let projects = s.schedules.projects.clone();
    s.write(move |store| {
        projects.get(id)?;
        let chat = store.create_chat().map_err(ApiError::internal)?;
        projects.bind(id, chat)?;
        Ok(Json(chat))
    })
    .await
}

async fn files(State(s): State<AppState>, Path(id): Path<ChatId>) -> Result<Json<Vec<FileLink>>> {
    let project = s.schedules.projects.get(id)?;
    tokio::task::spawn_blocking(move || {
        let store = s.search_reader.lock().map_err(ApiError::internal)?;
        let mut links = Vec::new();
        for chat in project.chats {
            if store.chat_is_deleted(chat).map_err(ApiError::internal)? {
                continue;
            }
            for item in store.artifact_revisions(chat).map_err(ApiError::internal)? {
                let file = item.artifact;
                links.push(FileLink {
                    chat,
                    run: item.run_id.get(),
                    name: file.filename,
                    source: Link::Artifact {
                        artifact_id: file.artifact_id,
                        revision: file.revision,
                    },
                });
            }
            let mut before = None;
            loop {
                let turns = store.chat_transcript(chat, before, PAGE_SIZE)?;
                let last = turns.last().map(|t| t.run_id);
                let more = turns.len() == PAGE_SIZE.get();
                for turn in turns {
                    if let Some(files) = turn
                        .turn_context
                        .as_ref()
                        .and_then(|v| v["attachments"].as_array())
                    {
                        for (index, file) in files.iter().enumerate() {
                            if let Some(name) = file["name"].as_str() {
                                links.push(FileLink {
                                    chat,
                                    run: turn.run_id.get(),
                                    name: name.to_owned(),
                                    source: Link::Attachment { index },
                                });
                            }
                        }
                    }
                }
                if !more {
                    break;
                }
                before = last;
            }
        }
        links.sort_by_key(|file| std::cmp::Reverse(file.run));
        Ok(Json(links))
    })
    .await
    .map_err(ApiError::internal)?
}
