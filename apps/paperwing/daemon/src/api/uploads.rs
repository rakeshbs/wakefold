//! Resumable, private staging. Only a complete batch enters the agent workspace.
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OwnedMutexGuard};
use wakefold::{ChatId, RunWorkspace};
use wakefold_chat_ui::{Attachment, AttachmentLimits, UPLOAD_CHUNK, UploadFile};

use super::{ApiError, AppState, StartRun};
use crate::files;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/uploads",
            get(|State(s): State<AppState>| async move { Json(s.uploads.limits) }),
        )
        .route("/chats/{chat}/uploads/{key}", post(begin).delete(cancel))
        .route("/chats/{chat}/uploads/{key}/{index}", put(append))
        .route("/projects/{chat}/uploads/{key}", post(project_begin))
        .route(
            "/projects/{chat}/uploads/{key}/{index}",
            put(project_append),
        )
}

#[derive(Clone)]
pub(super) struct Uploads {
    root: PathBuf,
    limits: AttachmentLimits,
    // Serialize offset checks, writes and admission for a given key. Bound
    // the lock pool regardless of how many interrupted uploads exist.
    locks: Arc<[Arc<Mutex<()>>; 64]>,
}

struct Stage {
    path: PathBuf,
    _guard: OwnedMutexGuard<()>,
}

pub(super) struct Batch {
    stage: Stage,
    files: Vec<UploadFile>,
    id: String,
}

const INVALID: ApiError = ApiError(StatusCode::BAD_REQUEST, "Invalid attachment manifest.");
const MISSING: ApiError = ApiError(
    StatusCode::BAD_REQUEST,
    "Upload the attachments before sending.",
);
const CHANGED: ApiError = ApiError(
    StatusCode::CONFLICT,
    "Attachments changed. Send as a new request.",
);

impl Uploads {
    pub(super) fn new(runtime: &crate::config::Runtime) -> Self {
        let root = runtime.state_directory.join("attachment-uploads");
        // The daemon owns the state lock and has not started serving yet.
        // Only reclaim abandoned staging batches, never admitted workspace files.
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|t| t.is_dir())
                    && fs::metadata(path.join("manifest.json"))
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > std::time::Duration::from_secs(24 * 3600))
                    && let Err(error) = fs::remove_dir_all(path)
                {
                    tracing::warn!(%error, "could not clear abandoned upload");
                }
            }
        }
        Self {
            root,
            limits: runtime.attachment_limits,
            locks: Arc::new(std::array::from_fn(|_| Arc::new(Mutex::new(())))),
        }
    }

    async fn stage(&self, chat: ChatId, key: ChatId) -> Stage {
        let slot = usize::from(key.as_bytes()[0]) % self.locks.len();
        Stage {
            path: self.root.join(format!("{chat}-{key}")),
            _guard: self.locks[slot].clone().lock_owned().await,
        }
    }

    async fn project_stage(&self, project: ChatId, key: ChatId) -> Stage {
        let mut stage = self.stage(project, key).await;
        stage.path = self.root.join(format!("project-{project}-{key}"));
        stage
    }
    pub(super) async fn project_file(
        &self,
        project: ChatId,
        key: ChatId,
    ) -> Result<Batch, ApiError> {
        let stage = self.project_stage(project, key).await;
        let uploads = self.clone();
        tokio::task::spawn_blocking(move || {
            let files = stage.manifest()?;
            uploads.validate(&files)?;
            if files.len() != 1 {
                return Err(INVALID);
            }
            let batch = Batch::new(stage, key, files)?;
            batch.verify()?;
            Ok(batch)
        })
        .await
        .map_err(ApiError::internal)?
    }

    fn validate(&self, files: &[UploadFile]) -> Result<(), ApiError> {
        self.limits
            .check(files.iter().map(|f| f.size_bytes))
            .map_err(|message| ApiError(StatusCode::PAYLOAD_TOO_LARGE, message))?;
        if files.is_empty()
            || files.iter().any(|f| {
                f.name.is_empty()
                    || f.name.len() > 255
                    || matches!(f.name.as_str(), "." | "..")
                    || f.name.contains(['/', '\\', '\0'])
                    || f.sha256.len() != 64
                    || !f
                        .sha256
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            })
        {
            return Err(INVALID);
        }
        Ok(())
    }

    pub(super) async fn prepare(&self, request: &StartRun) -> Result<Option<Batch>, ApiError> {
        if request.attachments.is_empty() {
            return Ok(None);
        }
        let key = request.run_key.parse::<ChatId>().map_err(|_| INVALID)?;
        if key.to_string() != request.run_key {
            return Err(INVALID);
        }
        self.validate(&request.attachments)?;
        let stage = self.stage(request.chat_id, key).await;
        let batch = Batch::new(stage, key, request.attachments.clone())?;
        // Hash on a blocking worker before taking the workspace writer slot.
        tokio::task::spawn_blocking(move || {
            if batch
                .stage
                .path
                .join("data")
                .try_exists()
                .map_err(ApiError::internal)?
            {
                batch.verify()?;
            }
            // A lost HTTP response can lead to a retry after the staged data
            // has moved. Only an already admitted request may skip install.
            Ok(Some(batch))
        })
        .await
        .map_err(ApiError::internal)?
    }
}

impl Stage {
    fn manifest(&self) -> Result<Vec<UploadFile>, ApiError> {
        let file = fs::File::open(self.path.join("manifest.json")).map_err(|_| MISSING)?;
        serde_json::from_reader(file).map_err(ApiError::internal)
    }

    fn file(&self, index: usize, file: &UploadFile) -> PathBuf {
        self.path
            .join("data")
            .join(index.to_string())
            .join(disk_name(&file.name))
    }
}

// Use a portable filename even for Windows device names and names reserved
// by workspace tools. The original basename remains in the metadata.
pub(super) fn disk_name(name: &str) -> &str {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.chars().any(char::is_control)
        || name.contains([':', '*', '?', '"', '<', '>', '|'])
        || name.ends_with(['.', ' '])
        || name.to_ascii_lowercase().starts_with(".wakefold-")
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                n.len() == 1 && n.as_bytes()[0].is_ascii_digit() || matches!(n, "¹" | "²" | "³")
            })
        })
    {
        "file"
    } else {
        name
    }
}

impl Batch {
    fn new(stage: Stage, key: ChatId, files: Vec<UploadFile>) -> Result<Self, ApiError> {
        // Bind the workspace path (and therefore the saved turn identity)
        // to the request and all ordered content digests.
        let id = files::version(&serde_json::to_vec(&(key, &files)).map_err(ApiError::internal)?);
        Ok(Self { stage, files, id })
    }

    pub(super) fn context(&self) -> Value {
        let attachments: Vec<_> = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| Attachment {
                name: file.name.clone(),
                path: format!("attachments/{}/{index}/{}", self.id, disk_name(&file.name)),
                size_bytes: file.size_bytes,
                mime_type: mime_guess::from_path(&file.name)
                    .first_or_octet_stream()
                    .to_string(),
            })
            .collect();
        json!({ "attachments": attachments })
    }

    fn begin(&self) -> Result<Vec<u64>, ApiError> {
        let stage = &self.stage;
        if stage.path.try_exists().map_err(ApiError::internal)? {
            if stage.manifest()? != self.files {
                return Err(CHANGED);
            }
            if !stage
                .path
                .join("data")
                .try_exists()
                .map_err(ApiError::internal)?
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "Upload interrupted during admission. Send as a new request.",
                ));
            }
            return self
                .files
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    Ok(fs::metadata(stage.file(index, file))
                        .map_err(ApiError::internal)?
                        .len())
                })
                .collect();
        }
        let create = || -> io::Result<()> {
            let root = stage.path.parent().expect("upload has a parent");
            fs::create_dir_all(root)?;
            let tmp = tempfile::tempdir_in(root)?;
            fs::write(
                tmp.path().join("manifest.json"),
                serde_json::to_vec(&self.files)?,
            )?;
            for (index, file) in self.files.iter().enumerate() {
                let dir = tmp.path().join("data").join(index.to_string());
                fs::create_dir_all(&dir)?;
                fs::File::create_new(dir.join(disk_name(&file.name)))?;
            }
            fs::rename(tmp.path(), &stage.path)
        };
        create().map_err(ApiError::internal)?;
        Ok(vec![0; self.files.len()])
    }

    fn verify(&self) -> Result<(), ApiError> {
        if self.stage.manifest()? != self.files {
            return Err(CHANGED);
        }
        for (index, file) in self.files.iter().enumerate() {
            let path = self.stage.file(index, file);
            let mut input = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(ApiError::internal)?;
            if input.metadata().map_err(ApiError::internal)?.len() != file.size_bytes {
                return Err(MISSING);
            }
            let mut hash = Sha256::new();
            io::copy(&mut input, &mut hash).map_err(ApiError::internal)?;
            if format!("{:x}", hash.finalize()) != file.sha256 {
                input.set_len(0).map_err(ApiError::internal)?;
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Attachment checksum mismatch. Check the file and resend.",
                ));
            }
            input.sync_all().map_err(ApiError::internal)?;
        }
        Ok(())
    }

    pub(super) fn install(&self, workspace: &RunWorkspace) -> io::Result<()> {
        let source = Dir::open_ambient_dir(&self.stage.path, cap_std::ambient_authority())?;
        fs::create_dir_all(workspace.chat_root())?;
        let mut dir = Dir::open_ambient_dir(workspace.chat_root(), cap_std::ambient_authority())?;
        for part in [
            "agents",
            &workspace.agent_id().get().to_string(),
            "attachments",
        ] {
            files::ensure_dir(&dir, part)?;
            dir = dir.open_dir_nofollow(part)?;
        }
        if dir.symlink_metadata(&self.id).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "attachment path already exists",
            ));
        }
        source.rename("data", &dir, &self.id)
    }

    pub(super) fn single(&self) -> (&UploadFile, PathBuf) {
        (&self.files[0], self.stage.file(0, &self.files[0]))
    }

    pub(super) fn discard(self) {
        if let Err(error) = fs::remove_dir_all(&self.stage.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "could not clear upload staging directory");
        }
    }
}

async fn begin(
    State(state): State<AppState>,
    Path((chat, key)): Path<(ChatId, ChatId)>,
    Json(files): Json<Vec<UploadFile>>,
) -> Result<Json<Vec<u64>>, ApiError> {
    state.uploads.validate(&files)?;
    let stage = state.uploads.stage(chat, key).await;
    let batch = Batch::new(stage, key, files)?;
    let accepted = state
        .read(move |store| {
            if store.chat_is_deleted(chat).map_err(ApiError::internal)? {
                return Err(ApiError(StatusCode::GONE, "Conversation was deleted."));
            }
            let key = key.to_string();
            Ok(store
                .chat_run_summaries(chat)
                .map_err(ApiError::internal)?
                .into_iter()
                .find(|r| r.run_key == key))
        })
        .await?;
    if let Some(run) = accepted {
        if run.turn_context != Some(batch.context()) {
            return Err(CHANGED);
        }
        return Ok(Json(batch.files.iter().map(|f| f.size_bytes).collect()));
    }
    tokio::task::spawn_blocking(move || batch.begin().map(Json))
        .await
        .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
struct Chunk {
    offset: u64,
}

async fn project_begin(
    State(state): State<AppState>,
    Path((project, key)): Path<(ChatId, ChatId)>,
    Json(files): Json<Vec<UploadFile>>,
) -> Result<Json<Vec<u64>>, ApiError> {
    state.schedules.projects.get(project)?;
    state.uploads.validate(&files)?;
    if files.len() != 1 {
        return Err(INVALID);
    }
    let batch = Batch::new(state.uploads.project_stage(project, key).await, key, files)?;
    tokio::task::spawn_blocking(move || batch.begin().map(Json))
        .await
        .map_err(ApiError::internal)?
}

async fn project_append(
    State(state): State<AppState>,
    Path((project, key, index)): Path<(ChatId, ChatId, usize)>,
    Query(chunk): Query<Chunk>,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    let stage = state.uploads.project_stage(project, key).await;
    append_chunk(state, stage, index, chunk, bytes).await
}

async fn append(
    State(state): State<AppState>,
    Path((chat, key, index)): Path<(ChatId, ChatId, usize)>,
    Query(chunk): Query<Chunk>,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    let stage = state.uploads.stage(chat, key).await;
    append_chunk(state, stage, index, chunk, bytes).await
}

async fn append_chunk(
    state: AppState,
    stage: Stage,
    index: usize,
    chunk: Chunk,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    if bytes.is_empty() || bytes.len() > UPLOAD_CHUNK {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid upload chunk size.",
        ));
    }
    tokio::task::spawn_blocking(move || {
        let manifest = stage.manifest()?;
        state.uploads.validate(&manifest)?;
        let file = manifest.get(index).ok_or(INVALID)?;
        let mut output = fs::OpenOptions::new()
            .append(true)
            .open(stage.file(index, file))
            .map_err(ApiError::internal)?;
        let offset = output.metadata().map_err(ApiError::internal)?.len();
        if chunk.offset != offset || bytes.len() as u64 > file.size_bytes.saturating_sub(offset) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Upload offset or length changed. Retry the upload.",
            ));
        }
        output.write_all(&bytes).map_err(ApiError::internal)?;
        fs::OpenOptions::new()
            .write(true)
            .open(stage.path.join("manifest.json"))
            .and_then(|f| f.set_modified(std::time::SystemTime::now()))
            .map_err(ApiError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(ApiError::internal)?
}

async fn cancel(
    State(state): State<AppState>,
    Path((chat, key)): Path<(ChatId, ChatId)>,
) -> Result<StatusCode, ApiError> {
    let stage = state.uploads.stage(chat, key).await;
    match tokio::fs::remove_dir_all(&stage.path).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(StatusCode::NO_CONTENT),
        Err(e) => Err(ApiError::internal(e)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use wakefold::{ChatTurn, QueueRunError, WorkspaceStore};

    #[tokio::test]
    async fn install_refuses_a_redirected_attachment_directory() {
        let dir = tempfile::tempdir().unwrap();
        let stage = Stage {
            path: dir.path().join("batch"),
            _guard: Arc::new(Mutex::new(())).lock_owned().await,
        };
        let batch = Batch::new(
            stage,
            ChatId::new_v4(),
            vec![UploadFile {
                name: "file".into(),
                size_bytes: 0,
                sha256: files::version(b""),
            }],
        )
        .unwrap();
        batch.begin().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let chat_id = store.create_chat().unwrap();
        let turn = ChatTurn {
            chat_id,
            run_key: "k",
            prompt: "read",
            time_zone: None,
            options: Default::default(),
            context: Some(batch.context()),
        };
        let settings = serde_json::from_value(json!({
            "model":"test","max_model_turns":2,"token_budget":10
        }))
        .unwrap();
        let other = tempfile::tempdir().unwrap();
        let result = store.queue_prepared_chat_turn(turn, &settings, |workspace| {
            let agent = workspace
                .chat_root()
                .join(workspace.agent_relative_directory());
            fs::create_dir_all(&agent)?;
            std::os::unix::fs::symlink(other.path(), agent.join("attachments"))?;
            batch.install(workspace)
        });
        assert!(matches!(result, Err(QueueRunError::Prepare(_))));
        assert!(store.chat_run_summaries(chat_id).unwrap().is_empty());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
