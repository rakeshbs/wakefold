//! HTTP snapshots and cursor-based WebSocket replay for one daemon.
pub(crate) mod connections;
pub(crate) mod mcp;
pub(crate) mod uploads;
use crate::profiles::{LOCAL, Profile};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use rustls::{
    ClientConfig,
    pki_types::{CertificateDer, pem::PemObject},
};
use rustls_platform_verifier::BuilderVerifierExt;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{Notify, mpsc},
    time::{self, Instant},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{self, Message, client::IntoClientRequest},
};
use uuid::Uuid;
use wakefold_chat_ui::LiveReply;

#[derive(Default)]
pub(crate) struct PromptOptions {
    pub model: Option<String>,
    pub replace_paused: Option<i64>,
    pub time_zone: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Debug)]
pub struct SavedChat {
    pub chat_id: Uuid,
    pub root_agent_id: i64,
    pub title: Option<String>,
    #[serde(default)]
    pub latest_run_id: Option<i64>,
    #[serde(default)]
    pub latest_status: Option<String>,
    #[serde(default)]
    pub pending_action: Option<String>,
}
#[derive(Clone, Deserialize, PartialEq, Debug)]
pub struct Run {
    #[serde(default)]
    pub turn_context: Option<TurnContext>,
    pub run_id: i64,
    pub agent_id: i64,
    pub parent_agent_id: Option<i64>,
    pub spawned_by_run_id: Option<i64>,
    pub run_key: String,
    pub latest_event: String,
    #[serde(default)]
    pub latest_sequence: u64,
    pub outcome: Option<String>,
    pub model: Option<String>,
    pub task: String,
    pub status: String,
    #[serde(default)]
    pub prompt_deleted: bool,
    #[serde(default)]
    pub can_pause: bool,
    #[serde(default)]
    pub activity: Vec<Activity>,
    #[serde(default)]
    pub ui_blocks: Vec<wakefold_chat_ui::Block>,
    #[serde(default)]
    pub(crate) google_docs: Vec<GoogleDocChange>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TurnContext {
    #[serde(default)]
    pub attachments: Vec<wakefold_chat_ui::Attachment>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct GoogleDocChange {
    pub(crate) account: String,
    pub(crate) document: String,
    pub(crate) sequence: u64,
    pub(crate) title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Activity {
    pub sequence: u64,
    pub text: Option<String>,
    #[serde(default, deserialize_with = "activity_hint")]
    pub tool: Option<String>,
    #[serde(default, deserialize_with = "activity_hint")]
    pub child_run: Option<i64>,
}

// These display hints come from untyped tool arguments and results. Ignore an
// incompatible hint without discarding the rest of the conversation.
fn activity_hint<'de, D: serde::Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

impl Activity {
    pub(crate) fn from_event(event: &Event) -> Option<Self> {
        let data = &event.event.data;
        let mut entry = Self {
            sequence: event.sequence,
            text: None,
            tool: None,
            child_run: None,
        };
        match event.event.kind.as_str() {
            "model_call_completed" => {
                let update = data["progress"].as_str().or_else(|| {
                    data["response"]["Progress"].as_str().or_else(|| {
                        data.pointer("/response/ToolCalls/text")
                            .and_then(Value::as_str)
                    })
                })?;
                entry.text = Some(update.to_owned());
            }
            "tool_call_started" => entry.tool = Some(tool_name(&data["call"])?.to_owned()),
            "tool_call_completed" => entry.child_run = Some(data["value"]["run_id"].as_i64()?),
            _ => return None,
        }
        Some(entry)
    }
}

pub(crate) fn tool_name(call: &Value) -> Option<&str> {
    let name = call["name"].as_str()?;
    if name == "call_tool" {
        return call["arguments"]["tool_name"]
            .as_str()
            .or_else(|| call["arguments"]["name"].as_str())
            .or(Some(name));
    }
    Some(name)
}
impl Run {
    pub fn finished(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "failed" | "stopped")
    }
}
#[derive(Deserialize)]
struct AcceptedRun {
    run_id: i64,
}
#[derive(Clone, Deserialize, PartialEq, Debug)]
pub struct Approval {
    pub agent_id: i64,
    pub wait: Value,
}
#[derive(Clone, Deserialize, Debug, PartialEq)]
pub struct Event {
    pub sequence: u64,
    pub run_id: i64,
    pub event: EventBody,
}
#[derive(Clone, Deserialize, Debug, PartialEq)]
pub struct EventBody {
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EventFrame {
    Journal(Event),
    Live(LiveReply),
}

/// Changes to server-side data that the journal alone cannot supply.
#[derive(Default)]
struct Refresh {
    snapshot: bool,
    dashboards: bool,
}

impl Event {
    fn refresh_after(&self, saved_sequence: u64, google_doc_call: Option<&str>) -> Refresh {
        if self.sequence <= saved_sequence {
            return Refresh::default();
        }
        let data = &self.event.data;
        let mut refresh = Refresh::default();
        match self.event.kind.as_str() {
            "tool_call_completed" => {
                let value = &data["value"];
                let kind = value["kind"].as_str();
                let child_launched = saved_sequence != 0 && value["run_id"].is_i64();
                let doc_changed = google_doc_call.is_some_and(|id| data["call_id"] == id);
                refresh.snapshot = child_launched
                    || doc_changed
                    || matches!(kind, Some("ui_comparison" | "ui_openui"));
                refresh.dashboards = matches!(kind, Some("dashboard_draft" | "artifact_preview"));
            }
            "artifact_published" => refresh.snapshot = true,
            "wait_started" => refresh.snapshot = data["on"] == "Message",
            "woken" => refresh.snapshot = data["payload"]["option_id"].is_string(),
            _ => {}
        }
        refresh
    }
}

fn google_doc_call_id(call: &Value) -> Option<&str> {
    let action = call.pointer("/arguments/arguments/action")?.as_str()?;
    if tool_name(call) == Some("openconnector.execute_action")
        && (action.starts_with("googledocs.") || !action.contains('.'))
    {
        return call["id"].as_str();
    }
    None
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ArtifactRevision {
    pub artifact_id: i64,
    pub revision: u64,
    pub run_id: i64,
    pub title: String,
    pub filename: String,
    #[serde(default)]
    pub media_type: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct DashboardDraft {
    pub agent_id: i64,
    pub dashboard_id: String,
    pub title: String,
    pub view_revision: String,
    pub input_revision: Option<String>,
    #[serde(default)]
    pub web_app: bool,
    #[serde(default)]
    pub warning: Option<String>,
}

pub(crate) type DashboardList = Result<Vec<DashboardDraft>, String>;

pub enum Update {
    Models(Vec<String>),
    Snapshot {
        chats: Vec<SavedChat>,
        runs: Vec<Run>,
        approvals: Vec<Approval>,
        artifacts: Vec<ArtifactRevision>,
    },
    DashboardDrafts {
        chat: Uuid,
        drafts: DashboardList,
    },
    ChatDeleted(Uuid),
    Event(Event),
    LiveReply(LiveReply),
    Reconnecting(String),
    Attention(String),
}
#[derive(Clone)]
pub struct Daemon {
    url: Url,
    http: Client,
    auth: Option<HeaderValue>,
    tls: Option<Arc<ClientConfig>>,
}
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

impl Daemon {
    pub fn new(profile: &Profile, token: Option<&str>, ca: Option<&Path>) -> Result<Self> {
        let url = Url::parse(&profile.url)?;
        let mut client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        let (tls, auth) = if profile.url == LOCAL {
            ensure!(token.is_none(), "Local connection does not use a token.");
            (None, None)
        } else {
            Profile::remote(&profile.name, &profile.url)?;
            let token = token
                .filter(|s| !s.is_empty())
                .context("A daemon access token is required.")?;
            ensure!(
                token.bytes().all(|b| b.is_ascii_graphic()),
                "Invalid access token."
            );
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
            value.set_sensitive(true);
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let builder = ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()?;
            let config = if let Some(path) = ca {
                let roots = CertificateDer::pem_file_iter(path)?.collect::<Result<Vec<_>, _>>()?;
                ensure!(!roots.is_empty(), "The CA file contains no certificates.");
                // Use the platform's chain and hostname verifier with the operator's private CA.
                let verifier =
                    rustls_platform_verifier::Verifier::new_with_extra_roots(roots, provider)?;
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(verifier))
            } else {
                builder.with_platform_verifier()?
            }
            .with_no_client_auth();
            client = client.tls_backend_preconfigured(config.clone());
            (Some(Arc::new(config)), Some(value))
        };
        Ok(Self {
            url,
            http: client.build()?,
            auth,
            tls,
        })
    }
    fn request(&self, path: &str) -> Result<reqwest::RequestBuilder> {
        let mut req = self.http.get(self.url.join(path)?);
        if let Some(auth) = &self.auth {
            req = req.header(AUTHORIZATION, auth);
        }
        Ok(req)
    }
    /// Only a refused connection means it is safe to launch on this address.
    pub(crate) async fn local_daemon_ready(&self) -> Result<bool> {
        let response = match self
            .request("health")?
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                let error = anyhow::Error::new(error);
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
                }) {
                    return Ok(false);
                }
                return Err(error.context("Could not check the local daemon"));
            }
        };
        let health: Value = response
            .error_for_status()?
            .json()
            .await
            .context("Unexpected response from the local daemon address")?;
        ensure!(
            health["status"] == "ok",
            "The local daemon address is occupied by another service"
        );
        match health.get("service") {
            Some(id) => ensure!(
                id == "wakefold",
                "The local daemon address is occupied by another service"
            ),
            None => {
                // Earlier Wakefold versions returned just the status. Confirm their chat API.
                let _: Vec<SavedChat> = self
                    .request("chats")?
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await
                    .context("The local address did not answer the Wakefold chat API")?;
            }
        }
        Ok(true)
    }
    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(self
            .request(path)?
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    pub(crate) async fn package_member(
        &self,
        chat: Uuid,
        file: &ArtifactRevision,
        member: &str,
    ) -> Result<String> {
        let mut response = self
            .request(&format!(
                "artifacts/{}/revisions/{}/files/{member}?chat_id={chat}",
                file.artifact_id, file.revision
            ))?
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= 4 * 1024 * 1024,
                "Dashboard member too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8(bytes)?)
    }
    pub async fn download_revision(
        &self,
        chat: Uuid,
        file: &ArtifactRevision,
        destination: &Path,
    ) -> Result<()> {
        self.download_file(
            &format!(
                "artifacts/{}/revisions/{}?chat_id={chat}",
                file.artifact_id, file.revision
            ),
            file.size_bytes,
            destination,
        )
        .await
    }

    pub(crate) async fn download_file(
        &self,
        path: &str,
        size_bytes: u64,
        destination: &Path,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt as _;
        let mut response = self
            .request(path)?
            .timeout(Duration::from_secs(600))
            .send()
            .await?
            .error_for_status()?;
        let temp = tempfile::NamedTempFile::new_in(
            destination.parent().context("Missing destination folder")?,
        )?;
        let mut output = tokio::fs::File::from_std(temp.reopen()?);
        let mut received = 0u64;
        while let Some(chunk) = response.chunk().await? {
            received += chunk.len() as u64;
            ensure!(
                received <= size_bytes,
                "Download exceeds the published size"
            );
            output.write_all(&chunk).await?;
        }
        ensure!(received == size_bytes, "Incomplete file download");
        output.flush().await?;
        output.sync_all().await?;
        drop(output);
        temp.persist(destination)?;
        Ok(())
    }
    async fn post(&self, url: Url, body: Value) -> Result<reqwest::Response> {
        self.mutate(
            self.http
                .post(url)
                .timeout(Duration::from_secs(35))
                .json(&body),
        )
        .await
    }
    async fn mutate(&self, mut request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        if let Some(auth) = &self.auth {
            request = request.header(AUTHORIZATION, auth);
        }
        let response = request.send().await?;
        if let Err(error) = response.error_for_status_ref() {
            let message = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned));
            return Err(match message {
                Some(msg) => anyhow::Error::new(error).context(msg),
                None => error.into(),
            });
        }
        Ok(response)
    }

    pub(crate) async fn projects(
        &self,
        tag: Option<HeaderValue>,
    ) -> Result<
        Option<(
            Vec<wakefold_chat_ui::projects::Project>,
            Option<HeaderValue>,
        )>,
    > {
        let mut query = self.request("projects")?;
        if let Some(tag) = tag {
            query = query.header(reqwest::header::IF_NONE_MATCH, tag);
        }
        let response = query.send().await?.error_for_status()?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        let tag = response.headers().get(reqwest::header::ETAG).cloned();
        Ok(Some((response.json().await?, tag)))
    }

    pub(crate) async fn save_project(
        &self,
        project: &wakefold_chat_ui::projects::Project,
    ) -> Result<wakefold_chat_ui::projects::Project> {
        Ok(self
            .post(self.url.join("projects")?, json!(project))
            .await?
            .json()
            .await?)
    }

    pub(crate) async fn relocate_shared(
        &self,
        id: Uuid,
        version: Uuid,
        folder: String,
    ) -> Result<()> {
        self.post(
            self.url.join(&format!("projects/{id}/library/{version}"))?,
            json!(folder),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn change_project(
        &self,
        change: wakefold_chat_ui::projects::Change,
    ) -> Result<()> {
        self.post(self.url.join("projects/change")?, json!(change))
            .await?;
        Ok(())
    }

    pub(crate) async fn project_chat(&self, id: Uuid) -> Result<Uuid> {
        Ok(self
            .post(self.url.join(&format!("projects/{id}/chats"))?, json!({}))
            .await?
            .json()
            .await?)
    }

    pub(crate) async fn dashboard_alerts(
        &self,
    ) -> Result<Vec<wakefold_chat_ui::live::DashboardAlert>> {
        let response = self.request("dashboard-alerts")?.send().await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(response.error_for_status()?.json().await?)
    }

    pub(crate) async fn dashboard_rule(
        &self,
        id: Uuid,
        change: wakefold_chat_ui::live::RuleChange,
    ) -> Result<()> {
        self.post(
            self.url.join(&format!("live-dashboards/{id}/alerts"))?,
            json!(change),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn dismiss_alert(&self, id: Uuid, alert: Uuid) -> Result<()> {
        self.post(
            self.url
                .join(&format!("live-dashboards/{id}/alerts/{alert}/dismiss"))?,
            json!({}),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn schedule_dashboard(
        &self,
        id: Uuid,
        change: wakefold_chat_ui::live::Change,
    ) -> Result<()> {
        self.post(
            self.url.join(&format!("live-dashboards/{id}/schedule"))?,
            json!(change),
        )
        .await?;
        Ok(())
    }
    pub(crate) async fn refresh_dashboard(&self, id: Uuid) -> Result<()> {
        let url = self.url.join(&format!("live-dashboards/{id}/refresh"))?;
        self.mutate(self.http.post(url).timeout(Duration::from_secs(180)))
            .await?;
        Ok(())
    }
    pub(crate) async fn create_schedule(
        &self,
        spec: &wakefold_chat_ui::schedules::Spec,
    ) -> Result<()> {
        self.post(self.url.join("schedules")?, json!(spec)).await?;
        Ok(())
    }
    pub(crate) async fn control_schedule(
        &self,
        id: Uuid,
        command: wakefold_chat_ui::schedules::Command,
    ) -> Result<()> {
        self.post(self.url.join(&format!("schedules/{id}"))?, json!(command))
            .await?;
        Ok(())
    }
    pub(crate) async fn delete_chat(&self, chat: Uuid) -> Result<()> {
        let path = format!("chats/{chat}");
        self.mutate(self.http.delete(self.url.join(&path)?)).await?;
        Ok(())
    }
    pub async fn send_prompt(
        &self,
        chat: Uuid,
        key: Uuid,
        prompt: &str,
        options: PromptOptions,
        attachments: &[wakefold_chat_ui::UploadFile],
    ) -> Result<i64> {
        let mut body = json!({"chat_id":chat,"run_key":key,"prompt":prompt});
        if !attachments.is_empty() {
            body["attachments"] = json!(attachments);
        }
        if let Some(run) = options.replace_paused {
            body["replace_paused"] = json!(run);
        }
        if let Some(zone) = options.time_zone {
            body["time_zone"] = json!(zone);
        }
        if let Some(model) = options.model {
            body["model"] = json!(model);
        }
        // Verification on a slow remote disk can outlast a normal chat POST.
        let timeout = if attachments.is_empty() { 35 } else { 300 };
        Ok(self
            .mutate(
                self.http
                    .post(self.url.join("runs")?)
                    .timeout(Duration::from_secs(timeout))
                    .json(&body),
            )
            .await?
            .json::<AcceptedRun>()
            .await?
            .run_id)
    }
    pub async fn set_paused(&self, chat: Uuid, run: i64, paused: bool) -> Result<()> {
        self.post(
            self.url.join(&format!("chats/{chat}/runs/{run}/pause"))?,
            json!({ "paused": paused }),
        )
        .await?;
        Ok(())
    }

    pub async fn answer_choice(
        &self,
        chat: Uuid,
        run: i64,
        wait: &str,
        option: &str,
    ) -> Result<()> {
        let mut url = self
            .url
            .join(&format!("chats/{chat}/runs/{run}/choices/"))?;
        url.path_segments_mut()
            .expect("HTTP URL supports path segments")
            .pop_if_empty()
            .push(wait);
        self.post(url, json!({"option_id":option})).await?;
        Ok(())
    }
    pub async fn decide_approval(&self, id: &str, approved: bool) -> Result<()> {
        let mut url = self.url.join("approvals")?;
        url.path_segments_mut()
            .expect("HTTP URL supports path segments")
            .push(id);
        self.post(url, json!({"approved":approved})).await?;
        Ok(())
    }
    pub async fn chats(&self) -> Result<Vec<SavedChat>> {
        let mut path = "chats".to_string();
        let mut all = Vec::new();
        loop {
            let page: Vec<SavedChat> = self.get(&path).await?;
            let Some(last) = page.last() else { break };
            ensure!(
                all.last()
                    .is_none_or(|c: &SavedChat| page[0].root_agent_id < c.root_agent_id),
                "Invalid chat list cursor"
            );
            path = format!("chats?before={}", last.root_agent_id);
            let full = page.len() == 128;
            all.extend(page);
            if !full {
                break;
            }
        }
        Ok(all)
    }
    pub(crate) async fn search_chats(
        &self,
        request: wakefold_chat_ui::search::SearchRequest,
    ) -> Result<Option<wakefold_chat_ui::search::SearchPage>> {
        let response = self
            .post(self.url.join("chats/search")?, json!(request))
            .await;
        // An older daemon may match the chat deletion route and return 405.
        let response = match response {
            Err(e)
                if e.downcast_ref::<reqwest::Error>()
                    .and_then(|e| e.status())
                    .is_some_and(|status| matches!(status.as_u16(), 404 | 405)) =>
            {
                return Ok(None);
            }
            other => other?,
        };
        let page: wakefold_chat_ui::search::SearchPage = response.json().await?;
        for hit in &page.matches {
            ensure!(
                request.chats.contains(&hit.chat_id)
                    && hit.snippet.get(hit.highlight.clone()).is_some(),
                "Invalid chat search result"
            );
        }
        if let Some(cursor) = &page.resume {
            ensure!(
                request.chats.contains(&cursor.chat_id)
                    && cursor.before_run > 0
                    && (request.chats.first() != Some(&cursor.chat_id)
                        || request
                            .before_run
                            .is_none_or(|before| cursor.before_run < before)),
                "Invalid chat search cursor"
            );
        }
        Ok(Some(page))
    }
    async fn snapshot(&self, chat: Option<Uuid>) -> Result<Update> {
        let (chats, approvals, (runs, artifacts)) =
            tokio::try_join!(self.chats(), self.get("approvals"), async {
                match chat {
                    Some(id) => {
                        let runs = format!("chats/{id}/runs?openui=true");
                        tokio::try_join!(self.get(&runs), self.artifact_revisions(id))
                    }
                    None => Ok((vec![], vec![])),
                }
            })?;
        Ok(Update::Snapshot {
            chats,
            approvals,
            runs,
            artifacts,
        })
    }

    async fn watch_dashboards(
        &self,
        chat: Option<Uuid>,
        updates: &mpsc::Sender<Update>,
        refresh: &Notify,
    ) -> Result<()> {
        let mut known = None;
        loop {
            self.refresh_dashboards(chat, &mut known, updates).await?;
            // Notify keeps one pending refresh if several events arrived during the fetch.
            refresh.notified().await;
        }
    }

    async fn refresh_dashboards(
        &self,
        chat: Option<Uuid>,
        known: &mut Option<DashboardList>,
        updates: &mpsc::Sender<Update>,
    ) -> Result<()> {
        let Some(chat) = chat else { return Ok(()) };
        let drafts = match self.dashboard_drafts(chat).await {
            Ok(drafts) => Ok(drafts),
            Err(error) if preview_fetch_can_retry(&error) => {
                Err("Couldn’t refresh dashboard previews. Retrying…".into())
            }
            Err(error) => return Err(error),
        };
        // Compare the result so recovery clears a warning even when the list is unchanged.
        if known.as_ref() != Some(&drafts) {
            *known = Some(drafts.clone());
            updates
                .send(Update::DashboardDrafts { chat, drafts })
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn artifact_revisions(&self, chat: Uuid) -> Result<Vec<ArtifactRevision>> {
        self.list_chat_items(chat, "artifact-revisions").await
    }

    pub(crate) async fn dashboard_drafts(&self, chat: Uuid) -> Result<Vec<DashboardDraft>> {
        self.list_chat_items(chat, "dashboards").await
    }

    async fn list_chat_items<T: DeserializeOwned>(&self, chat: Uuid, list: &str) -> Result<Vec<T>> {
        let response = self
            .request(&format!("chats/{chat}/{list}"))?
            .send()
            .await?;
        // Older daemons can still serve the conversation without these lists.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(response.error_for_status()?.json().await?)
    }

    pub async fn dashboard_draft(&self, chat: Uuid, draft: &DashboardDraft) -> Result<Value> {
        self.get(&Self::dashboard_path(chat, draft)?).await
    }

    pub(crate) async fn draft_bundle(&self, chat: Uuid, draft: &DashboardDraft) -> Result<Vec<u8>> {
        let path = Self::dashboard_path(chat, draft)?;
        let revision = &draft.view_revision;
        ensure!(
            revision.len() == 64 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid preview revision"
        );
        self.app_bundle(&format!("{path}/bundle/{revision}")).await
    }

    pub(crate) async fn artifact_bundle(
        &self,
        chat: Uuid,
        file: &ArtifactRevision,
    ) -> Result<Vec<u8>> {
        self.app_bundle(&format!(
            "artifacts/{}/revisions/{}?chat_id={chat}",
            file.artifact_id, file.revision
        ))
        .await
    }

    async fn app_bundle(&self, path: &str) -> Result<Vec<u8>> {
        let mut response = self.request(path)?.send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= crate::servers::web_app::MAX_BYTES,
                "App archive is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    fn dashboard_path(chat: Uuid, draft: &DashboardDraft) -> Result<String> {
        let id = &draft.dashboard_id;
        ensure!(
            id.strip_prefix("wakefold-").is_some_and(|key| {
                key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
            "Invalid dashboard ID"
        );
        Ok(format!("chats/{chat}/dashboards/{}/{id}", draft.agent_id))
    }
    async fn socket(&self, run: i64, after: u64) -> Result<Socket> {
        let mut url = self
            .url
            .join(&format!("runs/{run}/events?after={after}&live=true"))?;
        url.set_scheme(if self.tls.is_some() { "wss" } else { "ws" })
            .map_err(|_| anyhow::anyhow!("Invalid WebSocket URL"))?;
        let mut request = url.as_str().into_client_request()?;
        if let Some(auth) = &self.auth {
            request.headers_mut().insert(AUTHORIZATION, auth.clone());
        }
        let connector = self.tls.clone().map(Connector::Rustls);
        Ok(time::timeout(
            Duration::from_secs(10),
            connect_async_tls_with_config(request, None, false, connector),
        )
        .await??
        .0)
    }
    /// A watcher belongs to one server and selection. Reconnecting retains its applied cursor.
    pub async fn watch(&self, chat: Option<Uuid>, run: Option<i64>, updates: mpsc::Sender<Update>) {
        let mut after = 0;
        let mut complete = false;
        loop {
            let result = self
                .follow(chat, run, &mut after, &mut complete, &updates)
                .await;
            let Err(error) = result else { return };
            if updates.is_closed() {
                return;
            }
            if let Some(chat) = chat
                && error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                    == Some(reqwest::StatusCode::GONE)
            {
                let _ = updates.send(Update::ChatDeleted(chat)).await;
                return;
            }
            if rejected(&error) {
                let _ = updates
                    .send(Update::Attention(
                        "Access denied. Check the server’s access token.".into(),
                    ))
                    .await;
                return;
            }
            if updates
                .send(Update::Reconnecting(format!("{error:#}")))
                .await
                .is_err()
            {
                return;
            }
            time::sleep(Duration::from_secs(2)).await;
        }
    }
    async fn initial_snapshot(
        &self,
        chat: Option<Uuid>,
        updates: &mpsc::Sender<Update>,
    ) -> Result<Update> {
        #[derive(Deserialize)]
        struct Catalog {
            models: Vec<String>,
        }
        // Earlier daemons can serve conversations without advertising a model list.
        let (snapshot, catalog) = tokio::join!(
            self.snapshot(chat),
            time::timeout(Duration::from_secs(3), self.get::<Catalog>("models"))
        );
        let snapshot = snapshot?;
        match catalog {
            Ok(Ok(catalog)) => updates.send(Update::Models(catalog.models)).await?,
            Ok(Err(e))
                if e.downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                    == Some(reqwest::StatusCode::NOT_FOUND) =>
            {
                updates.send(Update::Models(vec![])).await?;
            }
            _ => {}
        }
        Ok(snapshot)
    }

    async fn follow(
        &self,
        chat: Option<Uuid>,
        run: Option<i64>,
        after: &mut u64,
        complete: &mut bool,
        updates: &mpsc::Sender<Update>,
    ) -> Result<()> {
        let snapshot = self.initial_snapshot(chat, updates).await?;
        let selected = match &snapshot {
            Update::Snapshot { runs, .. } => runs.iter().find(|r| Some(r.run_id) == run),
            _ => None,
        };
        let saved_sequence = selected.map_or(0, |r| r.latest_sequence);
        let mut socket = match selected {
            Some(r) if !*complete => Some(self.socket(r.run_id, *after).await?),
            _ => None,
        };
        updates.send(snapshot).await?;
        let refresh_dashboards = Notify::new();
        let dashboards = self.watch_dashboards(chat, updates, &refresh_dashboards);
        tokio::pin!(dashboards);
        let mut refresh = time::interval_at(
            Instant::now() + Duration::from_secs(5),
            Duration::from_secs(5),
        );
        refresh.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut last_frame = Instant::now();
        let mut google_doc_call = None::<String>;
        loop {
            tokio::select! {
                _ = updates.closed() => return Ok(()),
                result = &mut dashboards => return result,
                _ = refresh.tick() => {
                    if let Some(ws) = socket.as_mut() {
                        ensure!(last_frame.elapsed() < Duration::from_secs(25), "The daemon stopped responding.");
                        ws.send(Message::Ping(Default::default())).await?;
                    }
                    updates.send(self.snapshot(chat).await?).await?;
                    refresh_dashboards.notify_one();
                }
                message = async { socket.as_mut().expect("socket branch is enabled").next().await }, if socket.is_some() => {
                    last_frame = Instant::now();
                    match message.transpose()? {
                        Some(Message::Text(text)) => {
                            let event = match serde_json::from_str::<EventFrame>(&text)? {
                                EventFrame::Journal(event) => event,
                                EventFrame::Live(reply) => {
                                    ensure!(Some(reply.run_id) == run, "Unexpected run in live reply");
                                    updates.send(Update::LiveReply(reply)).await?;
                                    continue;
                                }
                            };
                            ensure!(Some(event.run_id) == run, "Unexpected run in event stream");
                            if event.sequence <= *after {
                                continue;
                            }
                            let sequence = event.sequence;
                            let terminal = matches!(event.event.kind.as_str(), "run_finished" | "run_failed" | "run_stopped");
                            // A replayed start can identify a completion after the snapshot.
                            if event.event.kind == "tool_call_started" {
                                google_doc_call = google_doc_call_id(&event.event.data["call"]).map(str::to_owned);
                            }
                            let changes = event.refresh_after(saved_sequence, google_doc_call.as_deref());
                            updates.send(Update::Event(event)).await?;
                            *after = sequence;
                            *complete |= terminal;
                            if changes.snapshot {
                                updates.send(self.snapshot(chat).await?).await?;
                            }
                            if changes.dashboards {
                                refresh_dashboards.notify_one();
                            }
                        }
                        Some(Message::Close(_)) | None if *complete => {
                            socket = None;
                            updates.send(self.snapshot(chat).await?).await?;
                        }
                        Some(Message::Close(_)) | None => bail!("The event stream disconnected."),
                        _ => {}
                    }
                }
            }
        }
    }
}

fn preview_fetch_can_retry(error: &anyhow::Error) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        e.status().is_some_and(|status| status.is_server_error()) || e.is_timeout() || e.is_decode()
    })
}

fn rejected(error: &anyhow::Error) -> bool {
    let status = error
        .downcast_ref::<reqwest::Error>()
        .and_then(|e| e.status())
        .or_else(|| match error.downcast_ref::<tungstenite::Error>() {
            Some(tungstenite::Error::Http(r)) => Some(r.status()),
            _ => None,
        });
    status.is_some_and(|s| matches!(s.as_u16(), 401 | 403))
}

#[cfg(test)]
pub(crate) mod tests;
