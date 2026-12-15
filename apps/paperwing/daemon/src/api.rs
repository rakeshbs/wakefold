//! Local HTTP endpoints and resumable journal streams.

pub(crate) mod connections;
#[cfg(feature = "sandbox")]
pub(crate) mod live;
pub(crate) mod projects;
pub(crate) mod schedules;
mod search;
mod uploads;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header, uri::Authority};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::io::ReaderStream;
use wakefold::{
    AgentId, ArtifactRevision, CancellationToken, ChatId, ClientMessageError, DeleteChatError,
    PendingWait, QueueRunError, RunEvent, RunEventPage, RunId, SavedChatDetails, WaitKind,
    WakeEvent, WorkspaceStore,
};

const PAGE_SIZE: NonZeroUsize = NonZeroUsize::new(128).expect("page size is nonzero");
const FALLBACK_TITLE_CHARS: usize = 96;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const DRAFT_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Clone)]
struct AppState {
    #[cfg(feature = "sandbox")]
    live: Option<Arc<live::Dashboards>>,
    schedules: schedules::Schedules,
    uploads: uploads::Uploads,
    reader: Arc<Mutex<WorkspaceStore>>,
    search_reader: Arc<Mutex<WorkspaceStore>>,
    writer: wakefold::WorkspaceWriter,
    workspace_root: std::path::PathBuf,
    defaults: Arc<wakefold::AgentSettings>,
    chat_models: Arc<Vec<&'static str>>,
    ui: Arc<Mutex<crate::chat_ui::Cache>>,
    replies: crate::reply_stream::ReplyStreams,
    stop: CancellationToken,
    management: Arc<crate::config::management::McpManagement>,
    connections: Option<Arc<connections::Manager>>,
}

impl AppState {
    async fn write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut WorkspaceStore) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        self.writer.submit(operation).await
    }

    async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&WorkspaceStore) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let reader = self.reader.clone();
        tokio::task::spawn_blocking(move || {
            let store = reader.lock().map_err(ApiError::internal)?;
            operation(&store)
        })
        .await
        .map_err(ApiError::internal)?
    }

    async fn read_preview<T: Send + 'static>(
        &self,
        chat: ChatId,
        load: impl FnOnce(&std::path::Path, ChatId) -> Result<T, crate::DaemonError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let deleted = self
            .read(move |store| store.chat_is_deleted(chat).map_err(ApiError::internal))
            .await?;
        if deleted {
            return Err(ApiError(StatusCode::GONE, "conversation was deleted"));
        }
        // Directory scans and bundle reads must leave the shared SQLite reader available.
        let root = self.workspace_root.clone();
        tokio::task::spawn_blocking(move || load(&root, chat))
            .await
            .map_err(ApiError::internal)?
            .map_err(ApiError::internal)
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str);

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "API request failed");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not complete the request",
        )
    }
}

impl From<wakefold::JournalError> for ApiError {
    fn from(error: wakefold::JournalError) -> Self {
        Self::internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub(crate) fn router(
    runtime: &crate::config::Runtime,
    stop: CancellationToken,
    bearer: Option<Arc<str>>,
    replies: crate::reply_stream::ReplyStreams,
) -> Result<Router, wakefold::WorkspaceError> {
    let reader = WorkspaceStore::open_read_only(&runtime.state_directory)?;
    let router = Router::new();
    #[cfg(feature = "sandbox")]
    let router = router.merge(live::routes());
    Ok(router
        .merge(connections::routes())
        .merge(schedules::routes())
        .merge(projects::routes())
        .merge(uploads::routes())
        .route(
            "/models",
            get(|State(state): State<AppState>| async move {
                Json(json!({"models":state.chat_models.as_ref()}))
            }),
        )
        .route("/mcp", get(mcp_inventory))
        .route("/mcp/discover", post(discover_mcp))
        .route("/mcp/servers/{name}", post(save_mcp))
        .route(
            "/health",
            get(|| async { Json(json!({ "service": "wakefold", "status": "ok" })) }),
        )
        .route("/chats", post(create_chat).get(saved_chats))
        .route("/chats/search", post(search::search))
        .route("/runs", post(start_run))
        .route("/runs/{run_id}/events", get(events))
        .route("/runs/{run_id}/messages", post(post_message).get(messages))
        .route("/chats/{chat_id}/runs", get(chat_runs))
        .route("/chats/{chat_id}/runs/{run_id}/pause", post(set_paused))
        .route(
            "/chats/{chat_id}/runs/{run_id}/choices/{wait_id}",
            post(answer_choice),
        )
        .route("/chats/{chat_id}", delete(delete_chat))
        .route("/chats/{chat_id}/history", get(chat_history))
        .route("/chats/{chat_id}/dashboards", get(dashboard_drafts))
        .route(
            "/chats/{chat_id}/dashboards/{agent_id}/{dashboard_id}",
            get(dashboard_draft),
        )
        .route(
            "/chats/{chat_id}/dashboards/{agent_id}/{dashboard_id}/bundle/{revision}",
            get(app_draft),
        )
        .route("/waits/{wait_id}/result", post(deliver_tool_result))
        .route("/approvals", get(pending_approvals))
        .route("/approvals/{wait_id}", post(resolve_approval))
        .route(
            "/chats/{chat_id}/artifact-revisions",
            get(artifact_revisions),
        )
        .route("/artifacts", get(list_artifacts))
        .route(
            "/artifacts/{artifact_id}/revisions/{revision}/files/{name}",
            get(package_member),
        )
        .route(
            "/artifacts/{artifact_id}/revisions/{revision}",
            get(download_artifact),
        )
        .layer(middleware::from_fn_with_state(bearer, authorize))
        .with_state(AppState {
            #[cfg(feature = "sandbox")]
            live: runtime.live.clone(),
            schedules: runtime.schedules.clone(),
            uploads: uploads::Uploads::new(runtime),
            reader: Arc::new(Mutex::new(reader)),
            search_reader: Arc::new(Mutex::new(WorkspaceStore::open_read_only(
                &runtime.state_directory,
            )?)),
            writer: runtime.writer.clone(),
            workspace_root: runtime.state_directory.join("workspaces"),
            defaults: Arc::new(runtime.defaults.clone()),
            chat_models: Arc::new(
                crate::OPENAI_CHAT_MODELS
                    .iter()
                    .copied()
                    .filter(|id| runtime.chat_models.contains_key(id))
                    .collect(),
            ),
            ui: Default::default(),
            replies,
            management: runtime.management.clone(),
            connections: runtime.connections.clone(),
            stop,
        }))
}

async fn dashboard_drafts(
    State(state): State<AppState>,
    Path(chat): Path<ChatId>,
) -> Result<Json<Vec<crate::preview::DraftSummary>>, ApiError> {
    state
        .read_preview(chat, crate::preview::list_drafts)
        .await
        .map(Json)
}

async fn dashboard_draft(
    State(state): State<AppState>,
    Path((chat, agent, draft)): Path<(ChatId, AgentId, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .read_preview(chat, move |root, chat| {
            crate::preview::load_draft(root, chat, agent, &draft)
        })
        .await?
        .map(Json)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown dashboard draft"))
}

async fn app_draft(
    State(state): State<AppState>,
    Path((chat, agent, draft, revision)): Path<(ChatId, AgentId, String, String)>,
) -> Result<Response, ApiError> {
    let bytes = state
        .read_preview(chat, move |root, chat| {
            crate::preview::app_bundle(root, chat, agent, &draft, &revision)
        })
        .await?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "unknown app draft revision",
        ))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CONTENT_DISPOSITION, "attachment"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

async fn mcp_inventory(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .management
        .inventory()
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

async fn discover_mcp(
    State(state): State<AppState>,
    Json(launch): Json<crate::mcp::ServerConfig>,
) -> Result<Json<Vec<serde_json::Value>>, crate::config::management::ManagementError> {
    state.management.discover(&launch).await.map(Json)
}

async fn save_mcp(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(change): Json<crate::config::management::ServerChange>,
) -> Result<StatusCode, crate::config::management::ManagementError> {
    state.management.save(name, change).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactChat {
    chat_id: ChatId,
}

async fn create_chat(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let chat_id = state
        .write(|store| store.create_chat().map_err(ApiError::internal))
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "chat_id": chat_id }))))
}

async fn list_artifacts(
    State(state): State<AppState>,
    Query(chat): Query<ArtifactChat>,
) -> Result<Json<Vec<ArtifactRevision>>, ApiError> {
    state
        .read(move |store| store.artifacts(chat.chat_id).map_err(ApiError::internal))
        .await
        .map(Json)
}

async fn artifact_revisions(
    State(state): State<AppState>,
    Path(chat): Path<ChatId>,
) -> Result<Json<Vec<wakefold::PublishedArtifactRevision>>, ApiError> {
    state
        .read(move |store| {
            store
                .artifact_revisions(chat)
                .map(Json)
                .map_err(ApiError::internal)
        })
        .await
}

async fn package_member(
    State(state): State<AppState>,
    Path((id, revision, name)): Path<(i64, u64, String)>,
    Query(chat): Query<ArtifactChat>,
) -> Result<Response, ApiError> {
    let mime = match name.as_str() {
        crate::package::HTML => "text/html",
        crate::package::INPUT => "application/json",
        _ => return Err(ApiError(StatusCode::NOT_FOUND, "unknown package file")),
    };
    let (meta, file) = state
        .read(move |store| {
            store
                .open_artifact(chat.chat_id, id, revision)
                .map_err(ApiError::internal)?
                .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown revision"))
        })
        .await?;
    if !meta.filename.ends_with(".wakefold.zip")
        || meta.size_bytes > (crate::package::LIMIT as u64 * 2 + 65536)
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid dashboard package",
        ));
    }
    let disposition = format!("attachment; filename=\"{name}\"");
    let bytes = tokio::task::spawn_blocking(move || crate::package::member(file, &name))
        .await
        .map_err(ApiError::internal)?
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid dashboard file"))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_DISPOSITION, &disposition),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

async fn download_artifact(
    State(state): State<AppState>,
    Path((artifact_id, revision)): Path<(i64, i64)>,
    Query(chat): Query<ArtifactChat>,
) -> Result<Response, ApiError> {
    let revision = u64::try_from(revision)
        .ok()
        .filter(|&revision| revision > 0 && artifact_id > 0)
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid artifact identifier",
        ))?;
    let (metadata, file) = state
        .read(move |store| {
            store
                .open_artifact(chat.chat_id, artifact_id, revision)
                .map_err(ApiError::internal)
        })
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown artifact revision"))?;
    let name = utf8_percent_encode(&metadata.filename, NON_ALPHANUMERIC);
    Response::builder()
        .header(header::CONTENT_TYPE, metadata.media_type)
        .header(header::CONTENT_LENGTH, metadata.size_bytes)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename*=UTF-8''{name}"),
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(ReaderStream::new(
            tokio::fs::File::from_std(file),
        )))
        .map_err(ApiError::internal)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostMessage {
    message_key: String,
    payload: serde_json::Value,
}

async fn post_message(
    Path(run_id): Path<RunId>,
    State(state): State<AppState>,
    Json(request): Json<PostMessage>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let id = state
        .write(move |store| {
            store
                .post_run_message(run_id, &request.message_key, &request.payload)
                .map_err(|error| match error {
                    ClientMessageError::EmptyKey => {
                        ApiError(StatusCode::BAD_REQUEST, "message_key must be nonempty")
                    }
                    ClientMessageError::UnknownRun => {
                        ApiError(StatusCode::NOT_FOUND, "unknown run")
                    }
                    ClientMessageError::RunEnded => {
                        ApiError(StatusCode::CONFLICT, "the run has already ended")
                    }
                    ClientMessageError::KeyConflict => ApiError(
                        StatusCode::CONFLICT,
                        "message_key already identifies a different payload",
                    ),
                    _ => ApiError::internal(error),
                })
        })
        .await?;
    tracing::info!(%run_id, message_id = id.as_str(), "client message accepted");
    Ok((StatusCode::ACCEPTED, Json(json!({ "message_id": id }))))
}

#[derive(Deserialize)]
struct ChatCursor {
    before: Option<AgentId>,
}

#[derive(Serialize)]
struct ChatSummary {
    #[serde(flatten)]
    chat: wakefold::SavedChat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_action: Option<&'static str>,
}

impl From<SavedChatDetails> for ChatSummary {
    fn from(details: SavedChatDetails) -> Self {
        let mut chat = details.chat;
        chat.title = chat.title.or(details.first_prompt);
        Self {
            chat,
            pending_action: pending_action(&details.active_waits),
        }
    }
}

fn pending_action(waits: &[WaitKind]) -> Option<&'static str> {
    if waits
        .iter()
        .any(|kind| matches!(kind, WaitKind::Approval | WaitKind::ToolApproval))
    {
        Some("approval")
    } else if waits.contains(&WaitKind::Message) {
        // ui.ask is Paperwing's only host-message wait.
        Some("choice")
    } else {
        None
    }
}

#[test]
fn approvals_take_priority_over_choices_in_any_run_order() {
    use WaitKind::{Approval, MailboxMessage, Message, Timer, ToolApproval, Webhook};
    assert_eq!(pending_action(&[Message, ToolApproval]), Some("approval"));
    assert_eq!(pending_action(&[Approval, Message]), Some("approval"));
    assert_eq!(pending_action(&[MailboxMessage, Message]), Some("choice"));
    assert_eq!(pending_action(&[Timer, Webhook, MailboxMessage]), None);
    assert_eq!(pending_action(&[]), None);
}

async fn saved_chats(
    State(state): State<AppState>,
    Query(cursor): Query<ChatCursor>,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    state
        .read(move |store| {
            let page = store
                .saved_chat_details(cursor.before, PAGE_SIZE, Some(FALLBACK_TITLE_CHARS))
                .map_err(ApiError::internal)?;
            Ok(Json(page.into_iter().map(ChatSummary::from).collect()))
        })
        .await
}

async fn authorize(
    State(bearer): State<Option<Arc<str>>>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(expected) = bearer {
        use subtle::ConstantTimeEq;
        let supplied = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, s)| s);
        if !supplied.is_some_and(|s| bool::from(expected.as_bytes().ct_eq(s.as_bytes()))) {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "a valid daemon access token is required",
            ));
        }
        if let Some(origin) = request.headers().get(header::ORIGIN) {
            let host = request
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok());
            if !host.is_some_and(|host| {
                origin.to_str().ok() == Some(format!("https://{host}").as_str())
            }) {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    "origin does not match Wakefold",
                ));
            }
        }
        return Ok(next.run(request).await);
    }
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Authority>().ok())
        .filter(|host| {
            let name = host.host().trim_matches(['[', ']']);
            name.eq_ignore_ascii_case("localhost")
                || name
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
        .ok_or(ApiError(
            StatusCode::FORBIDDEN,
            "use a loopback host to reach Wakefold",
        ))?;
    // Browser requests may carry private data over WebSocket and can also
    // submit approvals. Restrict them to the daemon's own origin.
    if headers
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.to_str().ok() != Some(format!("http://{host}").as_str()))
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "origin does not match Wakefold",
        ));
    }
    Ok(next.run(request).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRun {
    #[serde(default)]
    attachments: Vec<wakefold_chat_ui::UploadFile>,
    chat_id: ChatId,
    run_key: String,
    time_zone: Option<String>,
    prompt: String,
    model: Option<String>,
    replace_paused: Option<RunId>,
}

async fn start_run(
    State(state): State<AppState>,
    Json(request): Json<StartRun>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    if request.run_key.starts_with(schedules::PREFIX) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "reserved run key"));
    }
    if request.run_key.trim().is_empty() || request.prompt.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "run_key and prompt must be nonempty",
        ));
    }
    let defaults = state.defaults.clone();
    if let Some(model) = &request.model
        && !state.chat_models.contains(&model.as_str())
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "unknown chat model"));
    }
    let zone = request
        .time_zone
        .as_deref()
        .map(str::parse::<wakefold::ChatTimeZone>)
        .transpose()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "unknown time_zone"))?;
    let batch = state.uploads.prepare(&request).await?;
    let projects = state.schedules.projects.clone();
    let (agent_id, run_id) = state
        .write(move |store| {
            let mut fresh = false;
            let accepted = store
                .queue_prepared_chat_turn(
                    wakefold::ChatTurn {
                        chat_id: request.chat_id,
                        run_key: &request.run_key,
                        prompt: &request.prompt,
                        time_zone: zone,
                        options: wakefold::ChatTurnOptions {
                            model: request.model.as_deref(),
                            replace_paused: request.replace_paused,
                        },
                        context: batch.as_ref().map(uploads::Batch::context),
                    },
                    &defaults,
                    |workspace| {
                        fresh = true;
                        match &batch {
                            Some(batch) => batch.install(workspace),
                            None => Ok(()),
                        }
                    },
                )
                .map_err(|error| match error {
                    QueueRunError::Prepare(error)
                        if error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        ApiError(
                            StatusCode::BAD_REQUEST,
                            "Upload the attachments before sending.",
                        )
                    }
                    QueueRunError::Conflict => ApiError(
                        StatusCode::CONFLICT,
                        "chat ID and run key already identify a different request",
                    ),
                    QueueRunError::Busy => ApiError(
                        StatusCode::CONFLICT,
                        "the conversation has an unfinished run",
                    ),
                    QueueRunError::NotPaused => {
                        ApiError(StatusCode::CONFLICT, "this turn is no longer paused")
                    }
                    QueueRunError::Deleted => {
                        ApiError(StatusCode::GONE, "conversation was deleted")
                    }
                    _ => ApiError::internal(error),
                })?;
            if fresh {
                projects.chat_changed(request.chat_id);
            }
            if let Some(batch) = batch {
                batch.discard();
            }
            Ok(accepted)
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "agent_id": agent_id, "run_id": run_id })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PauseRequest {
    paused: bool,
}

async fn set_paused(
    State(state): State<AppState>,
    Path((chat, run)): Path<(ChatId, RunId)>,
    Json(request): Json<PauseRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .write(move |store| {
            if store
                .set_chat_turn_paused(chat, run, request.paused)
                .map_err(ApiError::internal)?
            {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err(ApiError(
                    StatusCode::CONFLICT,
                    "this turn is no longer active",
                ))
            }
        })
        .await
}

#[derive(Deserialize)]
struct ChatRunsQuery {
    #[serde(default)]
    openui: bool,
}

async fn chat_runs(
    State(state): State<AppState>,
    Path(chat): Path<ChatId>,
    Query(query): Query<ChatRunsQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let ui = state.ui.clone();
    state
        .read(move |s| {
            if s.chat_is_deleted(chat).map_err(ApiError::internal)? {
                return Err(ApiError(StatusCode::GONE, "conversation was deleted"));
            }
            let runs = s.chat_run_summaries(chat).map_err(ApiError::internal)?;
            let mut response = Vec::with_capacity(runs.len());
            let mut ui = ui.lock().map_err(ApiError::internal)?;
            for run in runs {
                let mut entry = serde_json::to_value(&run).map_err(ApiError::internal)?;
                if let Some(view) = ui.project(s, chat, &run).map_err(ApiError::internal)? {
                    let blocks: Vec<_> = view
                        .blocks
                        .iter()
                        .filter(|block| {
                            query.openui || !matches!(block, wakefold_chat_ui::Block::OpenUi { .. })
                        })
                        .collect();
                    if !blocks.is_empty() {
                        entry["ui_blocks"] = json!(blocks);
                    }
                    if !view.google_docs.is_empty() {
                        entry["google_docs"] = json!(view.google_docs);
                    }
                }
                response.push(entry);
            }
            Ok(Json(response))
        })
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoiceAnswer {
    option_id: String,
}

async fn answer_choice(
    State(state): State<AppState>,
    Path((chat, run_id, wait_id)): Path<(ChatId, RunId, String)>,
    Json(answer): Json<ChoiceAnswer>,
) -> Result<StatusCode, ApiError> {
    // Project history on the reader. Concurrent answers are decided by the
    // wait transaction, and a retry of the winning answer is idempotent.
    let choice = || choice_payload(&state, chat, run_id, &wait_id, &answer.option_id);
    let Some(payload) = choice().await? else {
        return Ok(StatusCode::NO_CONTENT);
    };
    let id = wait_id.clone();
    let recorded = state
        .write(move |store| Ok(store.resolve_wait(&id, WakeEvent::Message(payload))?))
        .await?;
    if !recorded && choice().await?.is_some() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "this choice has already closed",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn choice_payload(
    state: &AppState,
    chat: ChatId,
    run_id: RunId,
    wait_id: &str,
    option_id: &str,
) -> Result<Option<serde_json::Value>, ApiError> {
    let ui = state.ui.clone();
    let wait_id = wait_id.to_owned();
    let option_id = option_id.to_owned();
    state
        .read(move |store| {
            if store.chat_is_deleted(chat).map_err(ApiError::internal)? {
                return Err(ApiError(StatusCode::GONE, "conversation was deleted"));
            }
            let run = store
                .chat_run_summaries(chat)
                .map_err(ApiError::internal)?
                .into_iter()
                .find(|r| r.run_id == run_id)
                .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown run in this chat"))?;
            let mut ui = ui.lock().map_err(ApiError::internal)?;
            let blocks = ui
                .project(store, chat, &run)
                .map_err(ApiError::internal)?
                .map_or(&[][..], |view| view.blocks.as_slice());
            let Some(wakefold_chat_ui::Block::Choice {
                choice, selected, ..
            }) = blocks.iter().find(
                |b| matches!(b, wakefold_chat_ui::Block::Choice { wait_id: id, .. } if id == &wait_id),
            )
            else {
                return Err(ApiError(StatusCode::NOT_FOUND, "unknown choice"));
            };
            let option = choice
                .options
                .iter()
                .find(|o| o.id == option_id)
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "unknown choice option"))?;
            if selected.as_ref() == Some(&option.id) {
                return Ok(None);
            }
            Ok(Some(json!({"option_id":option.id,"label":option.label})))
        })
        .await
}

async fn delete_chat(
    State(state): State<AppState>,
    Path(chat): Path<ChatId>,
) -> Result<StatusCode, ApiError> {
    let schedules = state.schedules.clone();
    state
        .write(move |store| {
            store.delete_chat(chat).map_err(|error| match error {
                DeleteChatError::Unknown => ApiError(StatusCode::NOT_FOUND, "unknown conversation"),
                DeleteChatError::Busy => ApiError(
                    StatusCode::CONFLICT,
                    "the conversation has an unfinished run",
                ),
                _ => ApiError::internal(error),
            })?;
            schedules.projects.chat_changed(chat);
            schedules.deleted(chat)
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn chat_history(
    State(state): State<AppState>,
    Path(chat): Path<ChatId>,
    Query(cursor): Query<EventCursor>,
) -> Result<Json<Vec<StreamEvent>>, ApiError> {
    state
        .read(move |store| {
            let entries = store
                .chat_history(chat, cursor.after, PAGE_SIZE)
                .map_err(ApiError::internal)?
                .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown chat"))?;
            Ok(Json(
                entries
                    .into_iter()
                    .map(|entry| StreamEvent {
                        sequence: entry.sequence,
                        run_id: entry.run_id,
                        event: entry.event,
                    })
                    .collect(),
            ))
        })
        .await
}

#[derive(Deserialize)]
struct MessageCursor {
    #[serde(default)]
    after: i64,
}
async fn messages(
    State(state): State<AppState>,
    Path(id): Path<RunId>,
    Query(cursor): Query<MessageCursor>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    state
        .read(move |s| {
            s.run_mailbox(id, cursor.after)
                .map(Json)
                .map_err(ApiError::internal)
        })
        .await
}

#[derive(Serialize)]
struct Approval {
    agent_id: AgentId,
    wait: PendingWait,
}

async fn pending_approvals(State(state): State<AppState>) -> Result<Json<Vec<Approval>>, ApiError> {
    state
        .read(|store| {
            let approvals = store.pending_tool_approvals().map_err(ApiError::internal)?;
            Ok(Json(
                approvals
                    .into_iter()
                    .map(|(agent_id, wait)| Approval { agent_id, wait })
                    .collect(),
            ))
        })
        .await
}

async fn deliver_tool_result(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .write(move |store| {
            let recorded = store
                .resolve_wait(&id, WakeEvent::Webhook(payload))
                .map_err(ApiError::internal)?;
            Ok(Json(json!({ "recorded": recorded })))
        })
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalDecision {
    approved: bool,
}

async fn resolve_approval(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(decision): Json<ApprovalDecision>,
) -> Result<StatusCode, ApiError> {
    state
        .write(move |store| {
            if store
                .resolve_wait(
                    &id,
                    WakeEvent::Approval {
                        approved: decision.approved,
                    },
                )
                .map_err(ApiError::internal)?
            {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err(ApiError(
                    StatusCode::NOT_FOUND,
                    "approval is no longer pending",
                ))
            }
        })
        .await
}

#[derive(Deserialize)]
struct EventCursor {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    live: bool,
}

async fn page(state: &AppState, run_id: RunId, after: u64) -> Result<RunEventPage, ApiError> {
    state
        .read(move |store| {
            store
                .run_event_page(run_id, after, PAGE_SIZE)
                .map_err(ApiError::internal)?
                .ok_or(ApiError(StatusCode::NOT_FOUND, "unknown run"))
        })
        .await
}

async fn events(
    Path(run_id): Path<RunId>,
    Query(cursor): Query<EventCursor>,
    State(state): State<AppState>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let first = page(&state, run_id, cursor.after).await?;
    Ok(upgrade
        .max_message_size(1024)
        .on_upgrade(move |socket| stream_events(socket, state, run_id, cursor, first)))
}

#[derive(Serialize)]
struct StreamEvent {
    sequence: u64,
    run_id: RunId,
    event: RunEvent,
}

async fn stream_events(
    mut socket: WebSocket,
    state: AppState,
    run_id: RunId,
    cursor: EventCursor,
    mut batch: RunEventPage,
) {
    let mut after = cursor.after;
    let mut last_draft = None;
    let mut sent_draft = false;
    let mut draft_tick = tokio::time::interval(DRAFT_INTERVAL);
    draft_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let full = batch.entries.len() == PAGE_SIZE.get();
        for entry in batch.entries {
            after = entry.sequence;
            if !send_frame(
                &mut socket,
                &StreamEvent {
                    sequence: after,
                    run_id: entry.run_id,
                    event: entry.event,
                },
            )
            .await
            {
                return;
            }
        }
        if batch.complete {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        if !full {
            let delay = tokio::time::sleep(POLL_INTERVAL);
            tokio::pin!(delay);
            loop {
                tokio::select! {
                    _ = state.stop.cancelled() => return,
                    _ = &mut delay => break,
                    _ = draft_tick.tick(), if cursor.live => {
                        let live_reply = state.replies.draft(run_id, after);
                        if !sent_draft || live_reply.as_ref().is_some_and(|draft| last_draft.as_ref() != Some(draft)) {
                            let frame = wakefold_chat_ui::LiveReply {
                                run_id: run_id.get(),
                                live_reply,
                            };
                            if !send_frame(&mut socket, &frame).await {
                                return;
                            }
                            sent_draft = true;
                            last_draft = frame.live_reply;
                        }
                    }
                    message = socket.recv() => match message {
                        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                        _ => {}
                    }
                }
            }
        }
        match page(&state, run_id, after).await {
            Ok(next) => batch = next,
            Err(_) => {
                let _ = socket
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: axum::extract::ws::close_code::ERROR,
                        reason: "could not read saved events".into(),
                    })))
                    .await;
                return;
            }
        }
    }
}

async fn send_frame(socket: &mut WebSocket, frame: &impl Serialize) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return false;
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(text.into())),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}
