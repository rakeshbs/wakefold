//! Immutable, daemon-owned versions. User-visible folders are metadata only.
use super::*;
use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde_json::Value;
use wakefold::{Tool, ToolContext, ToolError, ToolSpec};
use wakefold_chat_ui::projects::{FileVersion, SharedFile};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publish {
    key: ChatId,
    folder: String,
    replace: Option<ChatId>,
}

impl Projects {
    pub(super) fn library(&self, id: ChatId) -> PathBuf {
        self.path
            .with_file_name("project-files")
            .join(id.to_string())
    }
    fn version(&self, id: ChatId, version: ChatId) -> Result<(String, PathBuf)> {
        let file = self
            .get(id)?
            .shared
            .into_iter()
            .find(|f| f.versions.iter().any(|v| v.id == version))
            .ok_or(ApiError(
                StatusCode::NOT_FOUND,
                "Unknown project file version.",
            ))?;
        Ok((file.name, self.library(id).join(version.to_string())))
    }
}

pub(super) async fn publish(
    State(state): State<AppState>,
    Path(id): Path<ChatId>,
    Json(body): Json<Publish>,
) -> Result<Json<FileVersion>> {
    let book = state.schedules.projects.clone();
    book.get(id)?;
    let folder = folder_name(&body.folder)?;
    let batch = state.uploads.project_file(id, body.key).await?;
    state
        .write(move |_| {
            let mut catalog = book.lock()?;
            let mut next = catalog.items.clone();
            let index = next.iter().position(|p| p.id == id).ok_or(UNKNOWN)?;
            let p = &mut next[index];
            p.revision = p.revision.checked_add(1).ok_or(STALE)?;
            let (file, path) = batch.single();
            let version = FileVersion {
                id: ChatId::new_v4(),
                size_bytes: file.size_bytes,
                uploaded_at: wakefold_chat_ui::schedules::now(),
            };
            if let Some(base) = body.replace {
                let shared = p
                    .shared
                    .iter_mut()
                    .find(|f| f.versions.last().is_some_and(|v| v.id == base))
                    .ok_or(STALE)?;
                shared.versions.push(version.clone());
            } else {
                if p.shared
                    .iter()
                    .any(|f| f.name == file.name && f.folder == folder)
                {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "That file already exists in this folder. Choose Replace to add a version.",
                    ));
                }
                p.shared.push(SharedFile {
                    folder,
                    name: file.name.clone(),
                    versions: vec![version.clone()],
                });
                p.shared
                    .sort_by(|a, b| (&a.folder, &a.name).cmp(&(&b.folder, &b.name)));
            }
            let dir = book.library(id);
            std::fs::create_dir_all(&dir).map_err(ApiError::internal)?;
            let dest = dir.join(version.id.to_string());
            std::fs::rename(path, &dest).map_err(ApiError::internal)?;
            next[index..].rotate_left(1);
            if let Err(e) = book.publish(&mut catalog, next) {
                let _ = std::fs::remove_file(dest);
                return Err(e);
            }
            batch.discard();
            Ok(Json(version))
        })
        .await
}

pub(super) async fn download(
    State(state): State<AppState>,
    Path((id, version)): Path<(ChatId, ChatId)>,
) -> Result<Response> {
    let (_, path) = state.schedules.projects.version(id, version)?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(ApiError::internal)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, "attachment"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RequestFile {
    /// Omit to list shared files. Supply one exact version ID to copy its contents into this chat.
    version: Option<String>,
    /// Offset into the list of shared files.
    offset: Option<usize>,
}
pub(super) struct Library(pub(super) Projects, pub(super) ChatId);

#[async_trait]
impl Tool for Library {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "files",
            "List this project's shared files or import one version into the current workspace. Returns metadata and a local path, never the contents.",
            schema_for!(RequestFile).to_value(),
        )
    }
    async fn call(&self, _: &Value) -> std::result::Result<Value, ToolError> {
        Err(ToolError::new("Missing project workspace"))
    }
    async fn call_with_context(
        &self,
        ctx: ToolContext,
        args: &Value,
    ) -> std::result::Result<Value, ToolError> {
        let request =
            RequestFile::deserialize(args).map_err(|_| ToolError::new("Invalid file request"))?;
        let book = self.0.clone();
        let id = self.1;
        if book.scope(&ctx).ok().flatten() != Some(id) {
            return Err(ToolError::new("Project changed"));
        }
        let Some(version) = request.version else {
            let project = book.get(id).map_err(|e| ToolError::new(e.1))?;
            let items:Vec<_>=project.shared.iter().skip(request.offset.unwrap_or_default()).take(40)
                .map(|f|json!({"folder":f.folder,"name":f.name,"latest":f.versions.last(),"versions":f.versions.len()})).collect();
            return Ok(json!({"total":project.shared.len(),"files":items}));
        };
        let version = version
            .parse()
            .map_err(|_| ToolError::new("Use a version ID returned by project.files"))?;
        let (name, source) = book.version(id, version).map_err(|e| ToolError::new(e.1))?;
        let workspace = ctx
            .workspace()
            .cloned()
            .ok_or_else(|| ToolError::new("Missing workspace"))?;
        tokio::task::spawn_blocking(move || -> std::result::Result<Value, crate::DaemonError> {
            let agent = crate::files::open_agent(&workspace)?;
            let path = format!(
                "project-files/{}/{}",
                ChatId::new_v4(),
                uploads::disk_name(&name)
            );
            let (dir, leaf) = crate::files::parent(&agent, &path, true)?;
            let mut output = dir.open_with(
                leaf,
                cap_std::fs::OpenOptions::new().write(true).create_new(true),
            )?;
            let bytes = std::io::copy(&mut std::fs::File::open(source)?, &mut output)?;
            output.sync_all()?;
            Ok(json!({"path":path,"size_bytes":bytes,"version":version}))
        })
        .await
        .map_err(|_| ToolError::new("File import interrupted"))?
        .map_err(|_| ToolError::new("Could not import project file"))
    }
}

fn folder_name(input: &str) -> Result<String> {
    let folder = input.trim().to_owned();
    if folder.len() > 256
        || (!folder.is_empty()
            && folder.split('/').any(|part| {
                part.trim().is_empty()
                    || part.trim() != part
                    || matches!(part, "." | "..")
                    || part.contains(['\\', ':'])
                    || part.chars().any(char::is_control)
            }))
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use folder names separated by / without dots or empty parts.",
        ));
    }

    Ok(folder)
}

pub(super) async fn relocate(
    State(state): State<AppState>,
    Path((id, version)): Path<(ChatId, ChatId)>,
    Json(input): Json<String>,
) -> Result<StatusCode> {
    let folder = folder_name(&input)?;
    let book = state.schedules.projects.clone();
    state
        .write(move |_| {
            let mut catalog = book.lock()?;
            let mut next = catalog.items.clone();
            let index = next.iter().position(|p| p.id == id).ok_or(UNKNOWN)?;
            let p = &mut next[index];
            let pos = p
                .shared
                .iter()
                .position(|f| f.versions.last().is_some_and(|v| v.id == version))
                .ok_or(STALE)?;
            if p.shared[pos].folder == folder {
                return Ok(StatusCode::NO_CONTENT);
            }
            if p.shared
                .iter()
                .any(|f| f.folder == folder && f.name == p.shared[pos].name)
            {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "A file with this name already exists in the destination.",
                ));
            }
            p.shared[pos].folder = folder;
            p.shared
                .sort_by(|a, b| (&a.folder, &a.name).cmp(&(&b.folder, &b.name)));
            p.revision = p.revision.checked_add(1).ok_or(STALE)?;
            next[index..].rotate_left(1);
            book.publish(&mut catalog, next)?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}
