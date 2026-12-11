//! Server selection, saved chats and the currently watched run.
mod activity;
mod artifacts;
mod chat_ui;
mod connections;
mod conversation;
mod dashboard;
mod discovery;
mod dock;
mod google_docs;
mod history;
mod home;
mod html;
mod mcp;
#[cfg(target_os = "macos")]
mod openui;
mod pdf;
mod review;
mod subagents;
mod transcript;
pub(crate) mod web_app;
#[cfg(test)]
mod workflow_test;
use crate::{
    brand,
    connection::{Approval, Daemon, Event, Run, SavedChat, Update},
    icons::Icon,
    input::TextInput,
    local_daemon,
    motion::Glow,
    nori::{Nori, Rig, Welcome},
    profiles::{ChatLocation, LOCAL, Profile, Profiles},
    style::*,
};
use anyhow::{Context as _, Result};
use conversation::Conversation;
use dashboard::DashboardState;
use dock::{Dock, Panel};
use gpui::component::scroll::ScrollableElement;
use gpui::{
    Context, Div, Entity, Focusable, Render, ScrollHandle, Task, Window, div, prelude::*, px, rgb,
};
use home::Home;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};
use tokio::{runtime::Runtime, sync::mpsc};
use uuid::Uuid;

const SIDEBAR_WIDTH: f32 = 222.;
const SERVER_ROW_HEIGHT: f32 = height::ROW;
const COLLAPSED_SIDEBAR_WIDTH: f32 = 76.;
/// Nori's size on the welcome, and beside a turn.
const WELCOME_SIZE: (f32, f32) = (138., 124.);
const PORTRAIT_SIZE: (f32, f32) = (58., 50.);
const CHAT_HEADER_HEIGHT: f32 = 56.;

enum Status {
    Connecting,
    Connected,
    Reconnecting(String),
    Attention(String),
    NeedsLocalKey(String),
}
impl Status {
    fn label(&self) -> &str {
        match self {
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Reconnecting(_) => "Reconnecting",
            Self::Attention(_) => "Needs attention",
            Self::NeedsLocalKey(_) => "Provider key needed",
        }
    }
}
struct AddServer {
    name: Entity<TextInput>,
    url: Entity<TextInput>,
    token: Option<String>,
    ca_file: Entity<TextInput>,
    nearby: Vec<Profile>,
    scan: Option<Task<()>>,
    scan_error: Option<String>,
    saving: bool,
    error: Option<String>,
}
pub(crate) struct Servers {
    runtime: Runtime,
    settings: Option<PathBuf>,
    profiles: Profiles,
    active: Profile,
    client: Option<Daemon>,
    status: Status,
    chat_models: Vec<String>,
    form: Option<AddServer>,
    config_error: Option<String>,
    load: Option<Task<()>>,
    save: Option<Task<()>>,
    reader: Option<Task<()>>,
    worker: Option<tokio::task::JoinHandle<()>>,
    chats: Vec<SavedChat>,
    chat: Option<Uuid>,
    runs: Vec<Run>,
    approvals: Vec<Approval>,
    run: Option<i64>,
    events: VecDeque<Event>,
    /// Nori on the welcome and empty-chat screens.
    character: Entity<Nori>,
    /// Nori beside the latest turn, living through its run.
    portrait: Entity<Nori>,
    conversation: Conversation,
    dock: Dock,
    home: Home,
    dashboard: DashboardState,
    google_docs: google_docs::GoogleDocs,
    html: html::HtmlSurface,
    review: Option<review::Review>,
    app_previews: web_app::AppPreviews,
    viewport: Option<gpui::Size<gpui::Pixels>>,
    sidebar_expanded: Option<bool>,
    history: Option<history::History>,
    sidebar_chats_scroll: ScrollHandle,
    watch_version: u64,
    artifacts: artifacts::Artifacts,
    opened_files: Vec<tempfile::TempDir>,
    opened_apps: Vec<std::sync::Arc<web_app::WebApp>>,
    mcp: Option<mcp::McpView>,
    connections: Option<connections::ConnectionsView>,
    /// Whether the open chat was running at the last snapshot, so the avatar
    /// reacts to a run starting or ending rather than to opening a chat.
    busy_seen: Option<bool>,
    /// The empty chat whose welcome Nori is showing, so its first turn can
    /// receive Nori with a hop.
    welcomed: Option<Uuid>,
    greeting: Welcome,
}
impl Servers {
    pub(crate) fn new(runtime: Runtime, cx: &mut Context<Self>) -> Self {
        Self::with_settings(
            runtime,
            local_daemon::config_dir().map(|p| p.join("servers.json")),
            cx,
        )
    }
    fn with_settings(runtime: Runtime, path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        crate::theme::ensure_scrollbar_theme(cx);
        let settings = path
            .as_deref()
            .context("Could not locate the application settings directory.")
            .and_then(Profiles::load);
        let (profiles, config_error) = match settings {
            Ok(p) => (p, None),
            Err(e) => (Profiles::default(), Some(format!("{e:#}"))),
        };
        let active = profiles
            .servers
            .iter()
            .find(|p| Some(&p.url) == profiles.selected.as_ref())
            .cloned()
            .unwrap_or_else(Profile::local);
        let rig = Rig::load();
        let portrait = cx.new(|_| Nori::new(rig.clone(), PORTRAIT_SIZE, 1));
        let character = cx.new(|_| Nori::new(rig, WELCOME_SIZE, 0));
        let app_previews = web_app::AppPreviews::new(path.as_deref().and_then(Path::parent));
        let home = Home::new(path.as_deref().and_then(Path::parent));
        let mut view = Self {
            runtime,
            // Preserve a settings file that could not be read.
            settings: path.filter(|_| config_error.is_none()),
            profiles,
            active,
            client: None,
            status: Status::Connecting,
            form: None,
            config_error,
            load: None,
            save: None,
            reader: None,
            worker: None,
            chats: vec![],
            chat: None,
            runs: vec![],
            approvals: vec![],
            run: None,
            events: VecDeque::new(),
            character,
            portrait,
            conversation: Conversation::default(),
            dock: Dock::default(),
            home,
            dashboard: DashboardState::default(),
            google_docs: Default::default(),
            html: html::HtmlSurface::default(),
            review: None,
            app_previews,
            chat_models: Vec::new(),
            viewport: None,
            sidebar_expanded: None,
            history: None,
            sidebar_chats_scroll: ScrollHandle::new(),
            watch_version: 0,
            artifacts: Default::default(),
            opened_files: Vec::new(),
            opened_apps: Vec::new(),
            mcp: None,
            connections: None,
            busy_seen: None,
            welcomed: None,
            greeting: Welcome::First,
        };
        view.connect(view.active.clone(), cx);
        view
    }
    fn remember(&mut self, profile: Profile) -> Result<()> {
        if self.profiles.selected.as_deref() == Some(&profile.url)
            && (profile.url == LOCAL
                || self.profiles.servers.iter().any(|p| {
                    p.name == profile.name && p.url == profile.url && p.ca_file == profile.ca_file
                }))
        {
            return Ok(());
        }
        let mut next = self.profiles.clone();
        next.remember(profile);
        self.save_profiles(next)
    }
    fn settings_path(&self) -> Result<&Path> {
        self.settings.as_deref().with_context(|| {
            self.config_error
                .clone()
                .unwrap_or_else(|| "Could not locate the settings file.".into())
        })
    }

    fn save_profiles(&mut self, next: Profiles) -> Result<()> {
        next.save(self.settings_path()?)?;
        self.profiles = next;
        self.config_error = None;
        Ok(())
    }

    // A confirmed daemon change stays in effect even if writing local settings fails.
    fn persist_current_profiles(&mut self) {
        self.config_error = self
            .settings_path()
            .and_then(|path| self.profiles.save(path))
            .err()
            .map(|error| error.to_string());
    }

    fn stop_reader(&mut self) {
        self.watch_version += 1;
        self.reader = None;
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
    fn connect(&mut self, profile: Profile, cx: &mut Context<Self>) {
        self.chat_models.clear();
        self.history = None;
        self.home.leave();
        self.stop_reader();
        self.load = None;
        self.save = None;
        self.client = None;
        self.form = None;
        self.artifacts = Default::default();
        self.mcp = None;
        self.connections = None;
        self.chats.clear();
        self.runs.clear();
        self.events.clear();
        self.approvals.clear();
        self.chat = self.profiles.locations.get(&profile.url).map(|l| l.chat_id);
        self.welcomed = None;
        self.run = None;
        self.busy_seen = None;
        self.conversation.reset_view();
        self.dock.clear();
        self.dashboard.reset();
        self.google_docs = Default::default();
        self.review = None;
        self.active = profile.clone();
        self.ensure_draft(cx);
        self.status = Status::Connecting;
        let directory = self
            .settings
            .as_ref()
            .and_then(|path| path.parent())
            .map(|p| p.to_owned());
        let runtime = self.runtime.handle().clone();
        self.load = Some(cx.spawn(async move |view, cx| {
            let result = async {
                if profile.url == LOCAL {
                    return local_daemon::connect(runtime, directory.as_deref(), cx).await;
                }
                let (_, token) = cx
                    .update(|app| app.read_credentials(&profile.credential_key()))
                    .await?
                    .context("Add the server again to save its access token.")?;
                Self::client(&profile, Some(std::str::from_utf8(&token)?)).map(Some)
            }
            .await;
            let _ = view.update(cx, |s, cx| {
                match result {
                    Ok(Some(client)) => {
                        s.client = Some(client);
                        s.watch(cx);
                        if let Err(e) = s.remember(profile) {
                            s.config_error = Some(format!("{e:#}"));
                        }
                    }
                    Ok(None) => s.status = Status::NeedsLocalKey(String::new()),
                    Err(e) => s.status = Status::Attention(format!("{e:#}")),
                }
                cx.notify()
            });
        }));
        cx.notify()
    }
    fn save_local_key(&mut self, cx: &mut Context<Self>) {
        let Some(key) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .map(|s| s.trim().to_owned())
            .filter(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()))
        else {
            self.status = Status::NeedsLocalKey("Copy your OpenAI API key and try again.".into());
            cx.notify();
            return;
        };
        let save =
            cx.write_credentials(local_daemon::PROVIDER_CREDENTIAL, "OpenAI", key.as_bytes());
        self.status = Status::Connecting;
        self.load = Some(cx.spawn(async move |view, cx| {
            let result = save.await;
            let _ = view.update(cx, |s, cx| {
                match result {
                    Ok(()) => s.connect(Profile::local(), cx),
                    Err(e) => {
                        s.status = Status::NeedsLocalKey(format!("Could not save the key: {e}"))
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn client(profile: &Profile, token: Option<&str>) -> Result<Daemon> {
        let ca = std::env::var_os("WAKEFOLD_CA_FILE").map(PathBuf::from);
        Daemon::new(profile, token, profile.ca_file.as_deref().or(ca.as_deref()))
    }
    fn watch(&mut self, cx: &mut Context<Self>) {
        self.stop_reader();
        let Some(client) = self.client.clone() else {
            return;
        };
        let (chat, run) = (self.chat, self.run);
        let version = self.watch_version;
        let (tx, mut rx) = mpsc::channel(64);
        self.worker = Some(
            self.runtime
                .spawn(async move { client.watch(chat, run, tx).await }),
        );
        self.reader = Some(cx.spawn(async move |view, cx| {
            while let Some(update) = rx.recv().await {
                if view
                    .update(cx, |s, cx| {
                        if s.watch_version != version {
                            return;
                        }
                        s.apply(update, cx);
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }
    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Models(models) => self.chat_models = models,
            Update::Snapshot {
                chats,
                runs,
                approvals,
                artifacts,
            } => {
                let runs_changed = self.runs != runs || self.approvals != approvals;
                let artifacts_changed = self.artifacts.revisions != artifacts;
                if runs_changed || artifacts_changed {
                    self.conversation.follow_if_near_bottom();
                    self.dock.follow_child_if_near_bottom();
                    self.conversation.transcript.sync(
                        &self.runs,
                        &runs,
                        self.approvals != approvals || artifacts_changed,
                    );
                }
                let published = if artifacts_changed && self.conversation.is_loaded() {
                    self.artifacts.new_publications(&artifacts)
                } else {
                    Default::default()
                };
                self.chats = chats;
                self.chats
                    .sort_by_key(|c| std::cmp::Reverse(c.latest_run_id));
                if runs_changed
                    && self.conversation.is_loaded()
                    && self.chat_visible()
                    && !cx.reduce_motion()
                {
                    self.conversation.agent_bars.sync(
                        &self.runs,
                        &runs,
                        cx.background_executor().now(),
                    );
                }
                self.runs = runs;
                self.conversation.prune_live_reply(&self.runs);
                self.approvals = approvals;
                self.artifacts.revisions = artifacts;
                let reconnected = !matches!(self.status, Status::Connected);
                self.status = Status::Connected;
                if reconnected && self.mcp.as_ref().is_some_and(|m| m.editor.is_none()) {
                    self.reload_mcp(cx);
                }
                if reconnected {
                    self.retry_dashboard(cx);
                }
                if self.chat.is_none() {
                    // Reserve a local draft. The daemon creates the chat on its first send.
                    self.chat = Some(Uuid::new_v4());
                    self.remember_chat(None);
                    self.watch(cx);
                }
                self.sync_conversation(cx);
                for (&id, &revision) in &published {
                    self.open_publication(id, revision, cx);
                }
                self.sync_google_docs(cx);
                self.sync_artifact_review(cx);
                if runs_changed {
                    self.sync_children(cx);
                }
                self.react(!published.is_empty(), cx);
            }
            Update::DashboardDrafts { chat, drafts } => {
                self.apply_dashboard_drafts(chat, drafts, cx)
            }
            Update::ChatDeleted(chat) => self.chat_deleted(&self.active.url.clone(), chat, cx),
            Update::LiveReply(reply) => {
                if self.run != Some(reply.run_id) {
                    return;
                }
                let Some(run) = self.runs.iter().find(|run| run.run_id == reply.run_id) else {
                    return;
                };
                if reply.live_reply.as_ref().is_some_and(|draft| {
                    run.status != "runnable"
                        || run.latest_event != "model_call_requested"
                        || run.latest_sequence != draft.request_sequence
                }) {
                    return;
                }
                if self
                    .conversation
                    .set_live_reply(reply.run_id, reply.live_reply)
                {
                    self.conversation.follow_if_near_bottom();
                    self.conversation.transcript.invalidate_hidden_turn(
                        &self.runs,
                        run.spawned_by_run_id.unwrap_or(run.run_id),
                    );
                }
            }
            Update::Event(e) => {
                // An explicit refresh can replay events already drawn for this run.
                if self.run != Some(e.run_id)
                    || self
                        .events
                        .back()
                        .is_some_and(|last| e.sequence <= last.sequence)
                {
                    return;
                }
                if self.events.len() >= 200 {
                    self.events.pop_front();
                }
                self.conversation.follow_if_near_bottom();
                let mut child_changed = false;
                if let Some(run) = self.runs.iter_mut().find(|r| r.run_id == e.run_id) {
                    if run
                        .activity
                        .last()
                        .is_none_or(|entry| entry.sequence < e.sequence)
                        && let Some(entry) = crate::connection::Activity::from_event(&e)
                    {
                        run.activity.push(entry);
                    }
                    if !run.finished() && e.sequence >= run.latest_sequence {
                        child_changed = run.parent_agent_id.is_some();
                        run.latest_sequence = e.sequence;
                        run.latest_event.clone_from(&e.event.kind);
                        match e.event.kind.as_str() {
                            "wait_started" if run.status != "paused" => {
                                run.status = "waiting".into()
                            }
                            "woken" if run.status != "paused" => run.status = "runnable".into(),
                            _ => {}
                        }
                        self.conversation.reply_event(&e);
                        if matches!(
                            e.event.kind.as_str(),
                            "run_finished" | "run_failed" | "run_stopped"
                        ) {
                            run.status = match e.event.kind.as_str() {
                                "run_finished" => "completed",
                                "run_stopped" => "stopped",
                                _ => "failed",
                            }
                            .into();
                            run.outcome = e.event.data.as_str().map(str::to_owned);
                            if child_changed && !cx.reduce_motion() {
                                self.conversation
                                    .agent_bars
                                    .finish(run.run_id, cx.background_executor().now());
                            }
                        }
                    }
                    let root_id = run.spawned_by_run_id.unwrap_or(run.run_id);
                    self.conversation
                        .transcript
                        .invalidate_hidden_turn(&self.runs, root_id);
                }
                self.dock.follow_child_if_near_bottom();
                self.dock.receive_event(&e);
                let id = e.run_id;
                self.events.push_back(e);
                if child_changed {
                    if let Some(portrait) = self.conversation.child_portraits.get(&id)
                        && let Some(run) = self.runs.iter().find(|r| r.run_id == id)
                    {
                        let intent = self.phase(run).intent(run);
                        portrait.update(cx, |p, cx| p.set_intent(intent, cx));
                    }
                } else {
                    self.react(false, cx);
                }
            }
            Update::Reconnecting(e) => self.status = Status::Reconnecting(e),
            Update::Attention(e) => self.status = Status::Attention(e),
        }
    }
    /// While the person types to start a chat, Nori pays attention and its
    /// eyes follow the caret across the composer.
    fn follow_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::nori::{Gaze, Intent};
        let loaded = self.conversation.is_loaded();
        let empty = self.conversation.transcript.turns.is_empty();
        if loaded
            && empty
            && self.welcomed != self.chat
            && self.dock.active.is_none()
            && let Some(draft) = self.current_draft()
        {
            window.focus(&draft.input.focus_handle(cx), cx);
        }
        let intent = self
            .current_draft()
            .filter(|_| self.conversation.transcript.turns.is_empty())
            .map(|d| d.input.read(cx))
            .filter(|input| input.focus_handle(cx).is_focused(window))
            .map_or_else(Intent::default, |input| {
                let (x, y) = input.caret_gaze().unwrap_or((0., 1.));
                Intent {
                    attentive: true,
                    looking_at: Gaze { x, y },
                    composer_edit: input.edit_revision,
                    ..Intent::default()
                }
            });
        // Each empty chat opens with Nori peeking in to greet the person.
        let welcome = self
            .chat
            .filter(|_| loaded && empty)
            .map(|chat| format!("welcome-{chat}"));
        self.character.update(cx, |nori, cx| {
            nori.set_intent(intent, cx);
            if let Some(id) = welcome {
                nori.enter(&id, self.greeting, cx);
                self.greeting = Welcome::Repeat;
            }
        });
        // When the first turn of a welcomed chat appears, Nori hops from the
        // welcome into that turn, as the reply's own avatar.
        if loaded && empty && self.chat.is_some() {
            self.welcomed = self.chat;
        } else if loaded && !empty && self.welcomed.is_some() {
            if self.welcomed == self.chat {
                let target = self.portrait.read(cx).bounds();
                let reduce = cx.reduce_motion();
                let hopped = !reduce && self.character.update(cx, |nori, _| nori.hop_to(target));
                if !hopped {
                    self.land(cx);
                }
            }
            self.welcomed = None;
        }
    }

    /// Nori has arrived in the first turn: the traveller becomes that turn's
    /// Nori, keeping its state, and the old one waits at the welcome.
    fn land(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.character, &mut self.portrait);
        self.portrait
            .update(cx, |nori, cx| nori.resize(PORTRAIT_SIZE, cx));
        self.character
            .update(cx, |nori, cx| nori.resize(WELCOME_SIZE, cx));
        self.react(false, cx);
        cx.notify();
    }

    /// Draw Nori in flight over everything else, while it hops to its turn.
    fn hop_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.character.read(cx).travelling() {
            return None;
        }
        let reduce = cx.reduce_motion();
        let frame = self.character.update(cx, |nori, _| nori.hop_frame(reduce));
        let Some((snapshot, center, scale)) = frame else {
            self.land(cx);
            return None;
        };
        window.request_animation_frame();
        let rig = self.character.read(cx).rig();
        Some(
            div().absolute().top_0().left_0().size_full().child(
                gpui::canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        let dark = crate::theme::current(cx) == crate::theme::Theme::Dark;
                        rig.paint_at(&snapshot, center, scale, dark, window, cx);
                    },
                )
                .size_full(),
            ),
        )
    }
    /// Keep Nori living through the open chat's latest run, and let it
    /// react to what just changed. Opening a chat sets its mood without a
    /// reaction, since nothing new happened.
    fn react(&mut self, published: bool, cx: &mut Context<Self>) {
        use crate::nori::Action;
        let busy = self.busy();
        let change = self.busy_seen.replace(busy).map(|was| (was, busy));
        let root = self.runs.iter().rev().find(|r| r.parent_agent_id.is_none());
        let intent = root.map_or_else(Default::default, |r| self.phase(r).intent(r));
        let id = root.map_or(0, |r| r.run_id);
        let status = root.map(|r| r.status.as_str());
        let file = self
            .artifacts
            .revisions
            .last()
            .map(|f| format!("file-{}-{}", f.artifact_id, f.revision));
        self.portrait.update(cx, |nori, cx| {
            nori.set_intent(intent, cx);
            if change == Some((true, false)) {
                match status {
                    Some("completed") => nori.react(&format!("end-{id}"), Action::Celebrate, cx),
                    Some("failed") => nori.react(&format!("end-{id}"), Action::Concern, cx),
                    _ => {}
                }
            } else if busy && let (true, Some(file)) = (published, file) {
                nori.react(&file, Action::Peek, cx);
            } else if change == Some((false, true)) && status != Some("paused") {
                nori.react(&format!("start-{id}"), Action::Acknowledge, cx);
            }
        });
    }
    fn select_chat(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.history = None;
        self.home.leave();
        self.mcp = None;
        self.connections = None;

        if self.chat != Some(id) {
            self.artifacts = Default::default();
            self.dock.clear();
            self.dashboard.reset();
            self.google_docs = Default::default();
            self.review = None;
            self.chat = Some(id);
            self.welcomed = None;
            self.run = None;
            self.runs.clear();
            self.events.clear();
            self.busy_seen = None;
            self.conversation.reset_view();
            self.remember_chat(None);
            self.watch(cx);
        }
        self.ensure_draft(cx);
        self.form = None;
        self.save = None;
        cx.notify();
    }
    fn show_form(&mut self, cx: &mut Context<Self>) {
        self.history = None;
        self.home.leave();
        self.mcp = None;
        self.connections = None;
        self.save = None;
        self.form = Some(AddServer {
            name: cx.new(|c| TextInput::with_placeholder("Home Pi", c)),
            url: cx.new(|c| TextInput::with_placeholder("https://pi.example.net:8700", c)),
            token: None,
            ca_file: cx.new(|c| TextInput::with_placeholder("/path/to/ca.pem", c)),
            nearby: Vec::new(),
            scan: None,
            scan_error: None,
            saving: false,
            error: None,
        });
        self.scan_nearby(cx);
    }
    fn scan_nearby(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        if form.saving || form.scan.is_some() {
            return;
        }
        form.scan_error = None;
        let discover = self.runtime.spawn(discovery::nearby());
        form.scan = Some(cx.spawn(async move |view, cx| {
            let result = discover.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = view.update(cx, |s, cx| {
                if let Some(form) = &mut s.form {
                    form.scan = None;
                    match result {
                        Ok(profiles) => form.nearby = profiles,
                        Err(error) => {
                            form.scan_error = Some(format!("Discovery unavailable: {error:#}"))
                        }
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
    fn select_nearby(&mut self, profile: &Profile, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        if form.saving {
            return;
        }
        if form.url.read(cx).text() != profile.url {
            form.token = None;
            form.ca_file = cx.new(|c| TextInput::with_placeholder("/path/to/ca.pem", c));
        }
        form.name = cx.new(|cx| TextInput::prefilled("Home Pi", profile.name.clone(), cx));
        form.url = cx
            .new(|cx| TextInput::prefilled("https://pi.example.net:8700", profile.url.clone(), cx));
        form.error = None;
        cx.notify();
    }
    fn save_server(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        if form.saving {
            return;
        }
        let ca_file = form.ca_file.read(cx).text().trim();
        let profile = match Profile::remote_with_ca(
            form.name.read(cx).text(),
            form.url.read(cx).text(),
            (!ca_file.is_empty()).then(|| PathBuf::from(ca_file)),
        ) {
            Ok(p) => p,
            Err(e) => {
                form.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let Some(token) = form.token.clone() else {
            form.error = Some("Paste the daemon access token.".into());
            cx.notify();
            return;
        };
        form.saving = true;
        form.error = None;
        cx.notify();
        let requested = profile.clone();
        let verify = self.runtime.spawn(async move {
            let client = Self::client(&requested, Some(&token))?;
            client.chats().await?;
            Ok::<_, anyhow::Error>(token)
        });
        self.save = Some(cx.spawn(async move |view, cx| {
            let result = async {
                let token = verify.await??;
                let store = cx.update(|app| {
                    app.write_credentials(&profile.credential_key(), "daemon", token.as_bytes())
                });
                store.await?;
                view.update(cx, |s, _| s.remember(profile.clone()))??;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            let _ = view.update(cx, |s, cx| match result {
                Ok(()) => s.connect(profile, cx),
                Err(e) => {
                    if let Some(form) = &mut s.form {
                        form.saving = false;
                        form.error = Some(format!("{e:#}"));
                    }
                    cx.notify()
                }
            });
        }));
    }
    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_chat(Uuid::new_v4(), cx);
        if let Some(draft) = self.current_draft() {
            window.focus(&draft.input.focus_handle(cx), cx);
        }
    }
    fn chat_visible(&self) -> bool {
        !self.home.visible && self.history.is_none() && self.chat_available()
    }

    fn chat_available(&self) -> bool {
        self.chat.is_some()
            && self.form.is_none()
            && self.mcp.is_none()
            && self.connections.is_none()
            && !matches!(self.status, Status::NeedsLocalKey(_))
    }

    fn chat_gutter(&self) -> f32 {
        if self.dock.rendered_panel().is_some()
            || self
                .viewport
                .is_some_and(|viewport| viewport.width < px(1080.))
        {
            18.
        } else {
            38.
        }
    }
    /// The sidebar, sliding between its rail and full widths. The content
    /// switches at once and the frame reveals or clips it as it moves.
    fn sidebar_frame(
        &self,
        expanded: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use gpui::{AnimationExt, SpringAnimation};
        let colors = crate::theme::palette(cx);
        div()
            .h_full()
            .flex_none()
            .overflow_hidden()
            .bg(rgb(colors.sidebar))
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(self.sidebar(expanded, window, cx))
            .with_spring(
                "sidebar-width",
                SpringAnimation::new(crate::motion::SLIDE).to(if expanded { 1. } else { 0. }),
                |frame, open: f32| {
                    frame.w(px(COLLAPSED_SIDEBAR_WIDTH
                        + (SIDEBAR_WIDTH - COLLAPSED_SIDEBAR_WIDTH) * open.max(0.)))
                },
            )
    }
    fn sidebar(&self, expanded: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        if !expanded {
            return column()
                .w(px(COLLAPSED_SIDEBAR_WIDTH))
                .h_full()
                .flex_none()
                .items_center()
                .gap_3()
                .pb_4()
                .pt_3()
                .child(crate::motion::glowing(
                    hit("expand-sidebar")
                        .p_2()
                        .child(self.character.read(cx).still(Default::default(), 40., 34.))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.sidebar_expanded = Some(true);
                            cx.notify();
                        })),
                    "rail-expand-sidebar",
                    2.,
                    Glow::clear(colors.tint),
                ))
                .child(crate::motion::glowing(
                    icon_button("show-home", Icon::Home, "Home", colors)
                        .on_click(cx.listener(|s, _, _, cx| s.show_home(cx))),
                    "rail-home",
                    2.,
                    Glow::clear(colors.tint),
                ))
                .child(crate::motion::glowing(
                    hit("new-chat")
                        .size(px(height::ROW))
                        .justify_center()
                        .bg(rgb(colors.accent))
                        .child(Icon::Plus.draw(17., colors.on_accent))
                        .on_click(cx.listener(|s, _, w, cx| s.new_chat(w, cx))),
                    "rail-new-chat",
                    2.,
                    Glow::clear(colors.tint),
                ))
                .child(
                    icon_button("search-chats", Icon::Search, "Search chats", colors)
                        .on_click(cx.listener(|s, _, w, cx| s.search_chats(w, cx))),
                )
                .child(crate::motion::glowing(
                    hit("show-history")
                        .size(px(height::ROW))
                        .justify_center()
                        .child(sidebar_icon(
                            Icon::History,
                            if self
                                .chats
                                .iter()
                                .any(|c| c.group() == history::Group::Attention)
                            {
                                colors.warning
                            } else {
                                colors.muted
                            },
                        ))
                        .on_click(cx.listener(|s, _, _, cx| s.show_chat_history(cx))),
                    "rail-show-history",
                    2.,
                    Glow::clear(colors.tint),
                ))
                .child(crate::motion::glowing(
                    icon_button(
                        "mcp-servers",
                        Icon::Plug,
                        self.connection_nav_label(),
                        colors,
                    )
                    .size(px(height::ROW))
                    .on_click(cx.listener(|s, _, _, cx| s.open_connection_nav(cx))),
                    "rail-mcp-servers",
                    2.,
                    Glow::clear(colors.tint),
                ))
                .child(div().flex_1())
                .child(crate::motion::glowing(
                    crate::theme::toggle_button(false, cx),
                    "rail-toggle-theme",
                    2.,
                    Glow::clear(colors.tint),
                ));
        }
        let mut side = column()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .px_3()
            .pt_3()
            .pb_3()
            .child(
                row()
                    .h(px(height::HEADER))
                    .gap_2()
                    .pl_2()
                    .flex_none()
                    .justify_between()
                    .child(brand::wordmark(cx))
                    .child(crate::motion::glowing(
                        hit("collapse-sidebar")
                            .p_2()
                            .child(Icon::Sidebar.draw(16., colors.muted))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.sidebar_expanded = Some(false);
                                cx.notify();
                            })),
                        "collapse-sidebar",
                        2.,
                        Glow::clear(colors.tint),
                    )),
            )
            .child(div().h(px(12.)).flex_none())
            .child(crate::motion::pressable(
                hit("new-chat")
                    .role(gpui::Role::Button)
                    .aria_label("New chat")
                    .h(px(38.))
                    .gap_2()
                    .px_3()
                    .bg(rgb(colors.accent))
                    .hover(move |button| button.bg(rgb(colors.accent_hover)))
                    .child(Icon::Plus.draw(16., colors.on_accent))
                    .child(
                        label("New chat", text::UI, colors.on_accent)
                            .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.new_chat(w, cx))),
                "new-chat",
                2.,
            ))
            .child(div().h(px(10.)).flex_none())
            .child(crate::motion::glowing(
                nav(colors, "show-home", Icon::Home, "Home", self.home.visible)
                    .on_click(cx.listener(|s, _, _, cx| s.show_home(cx))),
                "show-home",
                0.,
                nav_glow(colors, self.home.visible),
            ))
            .child(crate::motion::glowing(
                nav(
                    colors,
                    "search-chats",
                    Icon::Search,
                    "Search",
                    self.history.as_ref().is_some_and(|h| h.searching),
                )
                .on_click(cx.listener(|s, _, w, cx| s.search_chats(w, cx))),
                "search-chats",
                0.,
                nav_glow(colors, self.history.as_ref().is_some_and(|h| h.searching)),
            ))
            .child(crate::motion::glowing(
                nav(
                    colors,
                    "show-history",
                    Icon::History,
                    "History",
                    self.history.as_ref().is_some_and(|h| !h.searching),
                )
                .on_click(cx.listener(|s, _, _, cx| s.show_chat_history(cx))),
                "show-history",
                0.,
                nav_glow(colors, self.history.as_ref().is_some_and(|h| !h.searching)),
            ));
        if self.chat_available() {
            let selected = self.chat_visible() && self.dock.active == Some(Panel::Artifacts);
            side = side.child(crate::motion::glowing(
                nav(
                    colors,
                    "show-artifacts",
                    Icon::Library,
                    "Artifacts",
                    selected,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.history = None;
                    s.home.leave();
                    s.open_panel(Panel::Artifacts, cx);
                })),
                "show-artifacts",
                0.,
                nav_glow(colors, selected),
            ));
        }
        // Show the actual rows, with scrolling once the list reaches five servers.
        let visible_servers = (1 + self.profiles.servers.len()).min(5);
        let mut servers = column()
            .id("server-list")
            .gap(px(space::HAIRLINE))
            .h(px(visible_servers as f32
                * (SERVER_ROW_HEIGHT + space::HAIRLINE)
                - space::HAIRLINE))
            .flex_none()
            .overflow_y_scrollbar();
        for (i, p) in std::iter::once(Profile::local())
            .chain(self.profiles.servers.clone())
            .enumerate()
        {
            let selected = self.active.url == p.url;
            let icon = if p.url == LOCAL {
                Icon::Computer
            } else {
                Icon::Plug
            };
            servers = servers.child(crate::motion::glowing(
                hit(format!("profile-{i}"))
                    .gap(px(space::ICON_GAP))
                    .px(px(ROW_INSET))
                    .h(px(SERVER_ROW_HEIGHT))
                    .flex_none()
                    .child(sidebar_icon(icon, colors.icon_blue))
                    .child(
                        label(p.name.clone(), text::UI, colors.text)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .when(selected, |row| {
                        if matches!(self.status, Status::Connected) {
                            row.child(
                                label(self.status.label().to_owned(), text::CAPTION, colors.accent)
                                    .flex_none(),
                            )
                        } else {
                            row.child(dot(colors.warning))
                        }
                    })
                    .on_click(cx.listener(move |s, _, _, cx| s.connect(p.clone(), cx))),
                format!("profile-{i}"),
                1.,
                nav_glow(colors, selected),
            ));
        }
        let mut saved = self.chats_with_deletions(cx);
        saved.sort_by_key(|c| c.group());
        let mut group = None;
        let mut recent = 0;
        let mut chats = column()
            .id("saved-chats")
            .gap_1()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.sidebar_chats_scroll);
        for c in saved {
            let id = c.chat_id;
            let section = c.group();
            if section == history::Group::Recent {
                recent += 1;
                if recent > 5 && self.chat != Some(id) && !self.chat_deleting(id) {
                    continue;
                }
            }
            if group != Some(section) {
                group = Some(section);
                chats = chats.child(
                    label(section.heading(), text::CAPTION, colors.muted)
                        .px(px(ROW_INSET))
                        .mt_3()
                        .mb_1()
                        .flex_none(),
                );
            }
            // The checkmark is enough for a completed chat in the sidebar.
            let status = c
                .state_label()
                .filter(|_| c.latest_status.as_deref() != Some("completed"));
            let (icon, ink) = c.state_style(colors);
            let row_height = if status.is_some() { 44. } else { height::ROW };
            let title = c.title.as_deref().unwrap_or("Empty chat");
            let deletion = self.chat_deletion_frame(id, window, cx);
            let selected = (self.chat_visible() && self.chat == Some(id))
                || deletion
                    .as_ref()
                    .is_some_and(|frame| frame.sidebar_selected);
            let remaining = deletion.as_ref().map_or(1., |frame| frame.remaining);
            let open_chat = crate::motion::pressable_fill(
                hit(format!("chat-{id}"))
                    .flex_1()
                    .min_w_0()
                    .h(px(row_height))
                    .gap(px(space::ICON_GAP))
                    .px(px(ROW_INSET))
                    .child(icon.draw(15., ink))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                label(
                                    title.to_owned(),
                                    text::UI,
                                    if selected { colors.accent } else { colors.text },
                                )
                                .min_w_0()
                                .truncate(),
                            )
                            .when_some(status, |body, status| {
                                body.child(
                                    label(status, text::CAPTION, ink)
                                        .debug_selector(move || format!("chat-state-{id}")),
                                )
                            }),
                    )
                    .when_else(
                        deletion.is_none(),
                        |entry| {
                            entry.on_click(cx.listener(move |s, _, _, cx| s.select_chat(id, cx)))
                        },
                        |entry| entry.cursor_default(),
                    ),
                format!("chat-{id}"),
                1.,
            );
            let row_id = format!("chat-row-{id}");
            let entry = hit(row_id.clone())
                .w_full()
                .h(px(row_height * remaining))
                .opacity(remaining)
                .overflow_hidden()
                .flex_none()
                .child(open_chat)
                .when(
                    selected && (deletion.is_some() || self.can_delete_chat(id)),
                    |row| {
                        row.pr(px(space::XS)).child(self.delete_chat_button(
                            id,
                            colors,
                            deletion.as_ref(),
                            true,
                            cx,
                        ))
                    },
                );
            chats = chats.child(crate::motion::hover_glow(
                entry,
                row_id,
                Glow::new(
                    if selected {
                        colors.conversation_surface
                    } else {
                        colors.sidebar
                    },
                    colors.tint,
                ),
            ));
        }
        side.child(scroll_pane(
            "saved-chats-scrollbar",
            chats,
            &self.sidebar_chats_scroll,
        ))
        .child(
            column()
                .flex_none()
                .mt(px(space::SM))
                .pt(px(space::SM))
                .gap(px(space::HAIRLINE))
                .border_t_1()
                .border_color(rgb(colors.border))
                .child(crate::motion::glowing_fill(
                    nav(
                        colors,
                        "mcp-servers",
                        Icon::Plug,
                        self.connection_nav_label(),
                        self.mcp.is_some() || self.connections.is_some(),
                    )
                    .flex_1()
                    .on_click(cx.listener(|s, _, _, cx| s.open_connection_nav(cx))),
                    "mcp-servers",
                    1.,
                    nav_glow(colors, self.mcp.is_some() || self.connections.is_some()),
                ))
                .child(
                    row()
                        .mt_1()
                        .pt_1()
                        .pl(px(ROW_INSET))
                        .justify_between()
                        .border_t_1()
                        .border_color(rgb(colors.border))
                        .child(label("Servers", text::CAPTION, colors.muted).flex_1())
                        .child(crate::theme::toggle_button(false, cx))
                        .child(
                            icon_button("add-server", Icon::Plus, "Add server", colors)
                                .on_click(cx.listener(|s, _, _, cx| s.show_form(cx))),
                        ),
                )
                .child(servers),
        )
    }
    fn form(&self, form: &AddServer, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut card = page(colors, "Add server").child(
            row()
                .justify_between()
                .child(label("Nearby servers", text::UI, colors.muted))
                .child(
                    action(
                        colors,
                        "scan-nearby",
                        if form.scan.is_some() {
                            "Scanning…"
                        } else {
                            "Scan again"
                        },
                        false,
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.scan_nearby(cx))),
                ),
        );
        if let Some(error) = &form.scan_error {
            card = card.child(label(error.clone(), text::SMALL, colors.warning));
        } else if form.nearby.is_empty() && form.scan.is_none() {
            card = card.child(label(
                "No nearby Wakefold servers found",
                text::SMALL,
                colors.muted,
            ));
        }
        for (index, profile) in form.nearby.iter().enumerate() {
            let picked = profile.clone();
            card = card.child(
                row()
                    .gap(px(space::SM))
                    .child(
                        action(
                            colors,
                            format!("nearby-server-{index}"),
                            profile.name.clone(),
                            false,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| s.select_nearby(&picked, cx))),
                    )
                    .child(label(
                        profile.url.trim_end_matches('/').to_owned(),
                        text::SMALL,
                        colors.muted,
                    )),
            );
        }
        for (title, field) in [
            ("Name", &form.name),
            ("Server URL", &form.url),
            ("CA certificate path (optional)", &form.ca_file),
        ] {
            card = card.child(
                column()
                    .gap(px(space::XS))
                    .child(label(title, text::SMALL, colors.muted))
                    .child(
                        div()
                            .px(px(space::XS))
                            .py(px(space::XS))
                            .bg(rgb(colors.surface))
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(colors.border))
                            .child(field.clone()),
                    ),
            );
        }
        card = card.child(
            column()
                .gap(px(space::XS))
                .child(label("Access token", text::SMALL, colors.muted))
                .child(
                    row()
                        .gap(px(space::MD))
                        .child(
                            action(colors, "paste-token", "Paste token", false).on_click(
                                cx.listener(|s, _, _, cx| {
                                    if let Some(f) = &mut s.form
                                        && !f.saving
                                    {
                                        f.token = cx
                                            .read_from_clipboard()
                                            .and_then(|c| c.text())
                                            .map(|s| s.trim().to_owned())
                                            .filter(|s| !s.is_empty());
                                        f.error = f.token.is_none().then(|| {
                                            "Copy the access token, then paste it here.".into()
                                        });
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                        .child(label(
                            if form.token.is_some() {
                                "Token supplied"
                            } else {
                                "Saved to your OS credential store"
                            },
                            text::SMALL,
                            colors.muted,
                        )),
                ),
        );
        if let Some(e) = &form.error {
            card = card.child(label(e.clone(), text::UI, colors.warning));
        }
        card.child(
            row()
                .mt(px(space::SM))
                .gap(px(space::SM))
                .child(
                    action(
                        colors,
                        "save-server",
                        if form.saving {
                            "Connecting…"
                        } else {
                            "Connect and save"
                        },
                        true,
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.save_server(cx))),
                )
                .child(
                    action(colors, "cancel", "Cancel", false).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.save = None;
                            s.form = None;
                            cx.notify()
                        },
                    )),
                ),
        )
    }
    fn content(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = column()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(px(space::XL))
            .gap(px(space::MD))
            .id("run-list")
            .overflow_y_scrollbar();
        if let Some(form) = &self.form {
            return column()
                .flex_1()
                .min_h_0()
                .child(page_scroll("server-form", self.form(form, cx)));
        }
        if let Status::NeedsLocalKey(error) = &self.status {
            let mut setup = page(colors, "Start the local daemon")
                .child(label(
                    "Copy your OpenAI API key, then save it to this computer’s credential store.",
                    text::BODY,
                    colors.text,
                ))
                .child(
                    row().child(
                        action(colors, "local-provider-key", "Paste key and start", true)
                            .on_click(cx.listener(|s, _, _, cx| s.save_local_key(cx))),
                    ),
                );
            if !error.is_empty() {
                setup = setup.child(label(error.clone(), text::UI, colors.warning));
            }
            return column()
                .flex_1()
                .min_h_0()
                .child(page_scroll("local-setup", setup));
        }
        if let Some(mcp) = &self.mcp {
            return self.mcp_view(mcp, cx);
        }
        if let Some(connections) = &self.connections {
            return self.connections_view(connections, window, cx);
        }
        if let Some(history) = &self.history {
            return self.history_view(history, window, cx);
        }
        if self.chat.is_some() {
            return self.chat_view(cx);
        }
        if let Some(error) = &self.config_error {
            body = body.child(label(error.clone(), text::UI, colors.warning));
        }
        if let Status::Reconnecting(error) | Status::Attention(error) = &self.status {
            body = body.child(label(error.clone(), text::UI, colors.warning));
        }
        let message = match self.status {
            Status::Connected => self.status.label(),
            Status::Connecting => "Connecting to the daemon…",
            Status::Reconnecting(_) => "Waiting for the daemon",
            Status::Attention(_) => "Check your server connection",
            Status::NeedsLocalKey(_) => "Start the local daemon",
        };
        column().flex_1().child(
            body.child(
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(self.character.clone())
                    .child(heading(colors, message, text::DISPLAY)),
            ),
        )
    }
}
impl Render for Servers {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        let viewport = window.viewport_size();
        if self.viewport.replace(viewport) != Some(viewport) {
            self.conversation.follow_if_near_bottom();
            self.dock.follow_child_if_near_bottom();
        }
        let width = f32::from(viewport.width);
        let chat_visible = self.chat_visible();
        if !chat_visible || cx.reduce_motion() {
            self.conversation.agent_bars = Default::default();
        } else if self
            .conversation
            .agent_bars
            .advance(cx.background_executor().now())
        {
            self.conversation.follow_if_near_bottom();
            window.request_animation_frame();
        }
        #[cfg(target_os = "macos")]
        if !chat_visible || self.runs.is_empty() {
            self.conversation.openui.clear();
        }
        let draft_open =
            chat_visible && matches!(self.dock.rendered_panel(), Some(Panel::Dashboard(_)));
        let google_doc = match self.dock.rendered_panel() {
            Some(Panel::GoogleDoc(slot)) if chat_visible => Some(slot),
            _ => None,
        };
        let document = if self.home.visible {
            self.home.document()
        } else if draft_open {
            self.dashboard.document.clone()
        } else if let Some(slot) = google_doc {
            self.google_docs
                .tabs
                .get(slot)
                .and_then(|doc| doc.html.clone())
        } else {
            self.dock.html_document().filter(|_| chat_visible)
        };
        let stream = self
            .dashboard
            .selected
            .as_ref()
            .filter(|_| draft_open)
            .and_then(|draft| {
                Some(html::Stream::Dashboard(
                    self.chat?,
                    draft.agent_id,
                    draft.dashboard_id.clone(),
                ))
            })
            .or_else(|| Some(html::Stream::GoogleDoc(self.chat?, google_doc?)));
        let review_session = if chat_visible && google_doc.is_none() {
            document.as_ref().and(self.review_session())
        } else {
            None
        };
        self.html.sync(
            document,
            stream,
            self.dashboard
                .snapshot
                .as_ref()
                .filter(|s| draft_open && s["live"] == true),
            window,
            cx,
        );
        self.html
            .set_picker_session(review_session, self.review.as_ref(), cx);
        let title = if self.connections.is_some() {
            "Connections".into()
        } else if self.home.visible {
            "Home".into()
        } else if self.history.is_some() {
            "History".into()
        } else if chat_visible {
            self.chats
                .iter()
                .find(|c| Some(c.chat_id) == self.chat)
                .and_then(|c| c.title.clone())
                .unwrap_or_else(|| "New chat".into())
        } else {
            self.active.name.clone()
        };
        let mut buttons = row().gap_3().flex_none();
        if self.opening_connection_page() {
            buttons = buttons
                .child(crate::motion::run_spinner(colors.accent))
                .child(label("Opening…", text::UI, colors.muted));
        }
        if self.browsing_connections() {
            buttons = buttons.child(
                action(colors, "connections-mcp", "MCP servers", false)
                    .flex_row_reverse()
                    .gap_2()
                    .child(Icon::Plug.draw(14., colors.icon_coral))
                    .on_click(cx.listener(|s, _, _, cx| s.show_mcp(cx))),
            );
        }
        if !matches!(self.status, Status::Connected) {
            buttons = buttons.child(dot(colors.warning)).child(label(
                self.status.label().to_owned(),
                text::SMALL,
                colors.muted,
            ));
        }
        if self.home.visible {
            buttons = buttons.child(
                action(colors, "add-home-pin", "Pin files", false)
                    .flex_row_reverse()
                    .gap_2()
                    .child(Icon::Plus.draw(14., colors.accent))
                    .on_click(cx.listener(|s, _, _, cx| s.choose_home_files(None, cx))),
            );
        }
        if chat_visible {
            let selected = self.dock.active.is_some();
            buttons = buttons.child(crate::motion::pressable(
                hit("chat-workspace")
                    .role(gpui::Role::Button)
                    .aria_label(if selected {
                        "Close workspace"
                    } else {
                        "Open workspace"
                    })
                    .flex_none()
                    .gap_2()
                    .px_2()
                    .h(px(height::BUTTON))
                    .hover(move |s| s.bg(rgb(colors.tint)))
                    .child(Icon::Folder.draw(
                        15.,
                        if selected {
                            colors.artifact
                        } else {
                            colors.secondary
                        },
                    ))
                    .child(label(
                        "Workspace",
                        text::UI,
                        if selected {
                            colors.artifact
                        } else {
                            colors.muted
                        },
                    ))
                    .tooltip(move |window, cx| {
                        gpui::component::tooltip::Tooltip::new(if selected {
                            "Close workspace"
                        } else {
                            "Open workspace"
                        })
                        .build(window, cx)
                    })
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_workspace(cx))),
                "chat-workspace",
                2.,
            ));
        }
        let header = row()
            .justify_between()
            .gap(px(space::MD))
            .px(px(
                if self.connections.is_some() || self.history.is_some() || self.home.visible {
                    space::XL
                } else {
                    self.chat_gutter()
                },
            ))
            .h(px(CHAT_HEADER_HEIGHT))
            .flex_none()
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                column()
                    .min_w_0()
                    .flex_1()
                    .h_full()
                    .justify_center()
                    .gap_1()
                    .child(
                        heading(
                            colors,
                            title,
                            if chat_visible {
                                text::TITLE
                            } else {
                                text::DISPLAY
                            },
                        )
                        .truncate(),
                    )
                    .when(
                        !self.home.visible && self.history.is_none() && !chat_visible,
                        |title| {
                            title.child(
                                label(
                                    if self.browsing_connections() {
                                        "Choose the services and tools Nori can use.".into()
                                    } else if self.connections.is_some() {
                                        self.active.name.clone()
                                    } else {
                                        self.active.url.clone()
                                    },
                                    text::SMALL,
                                    colors.muted,
                                )
                                .truncate(),
                            )
                        },
                    ),
            )
            .child(buttons);
        if chat_visible {
            self.follow_composer(window, cx);
        }
        let main = column()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        let expanded = self.sidebar_expanded.unwrap_or(width > 860.);
        let workspace_width = width
            - if expanded {
                SIDEBAR_WIDTH
            } else {
                COLLAPSED_SIDEBAR_WIDTH
            };
        let content = if self.home.visible {
            self.home_content(workspace_width, cx)
        } else {
            self.content(window, cx)
        };
        let workspace = if chat_visible && workspace_width < dock::OVERLAY_WIDTH {
            column()
                .flex_1()
                .h_full()
                .min_w_0()
                .min_h_0()
                .child(header)
                .child(self.split_workspace(main.child(content), workspace_width, cx))
        } else {
            let main = main.child(header).child(content);
            if chat_visible {
                self.split_workspace(main, workspace_width, cx)
            } else {
                main
            }
        };
        let hop = if chat_visible {
            self.hop_overlay(window, cx)
        } else {
            None
        };
        row()
            .relative()
            .on_action(cx.listener(|s, _: &crate::SendMessage, w, cx| {
                if s.chat_visible()
                    && s.current_draft()
                        .is_some_and(|d| d.input.focus_handle(cx).is_focused(w))
                {
                    s.send_prompt(cx);
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, |_, window, _| {
                crate::motion::release(window)
            })
            .size_full()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.text))
            .font_family(".SystemUIFont")
            .overflow_hidden()
            .child(self.sidebar_frame(expanded, window, cx))
            .child(workspace)
            .children(hop)
    }
}
impl Drop for Servers {
    fn drop(&mut self) {
        self.stop_reader();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, size};

    #[gpui::test]
    fn urgent_and_unfinished_chats_survive_the_recent_limit(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(dir.path().join("settings.json")),
                cx,
            );
            s.load = None;
            s.chats = [
                "completed",
                "completed",
                "completed",
                "completed",
                "completed",
                "completed",
                "paused",
                "runnable",
                "tool_approval",
                "failed",
            ]
            .into_iter()
            .enumerate()
            .map(|(i, status)| SavedChat {
                chat_id: Uuid::from_u128(i as u128),
                root_agent_id: i as i64,
                title: Some(format!("Chat {i}")),
                latest_run_id: None,
                latest_status: Some(status.into()),
            })
            .collect();
            s
        });
        cx.simulate_resize(size(px(1180.), px(980.)));
        cx.run_until_parked();
        for prefix in ["chat-state", "resume"] {
            if prefix == "resume" {
                cx.update(|_, app| view.update(app, |s, cx| s.show_home(cx)));
                cx.run_until_parked();
            }
            let mut top = |i| {
                cx.debug_bounds(format!("{prefix}-{}", Uuid::from_u128(i)).leak())
                    .unwrap()
                    .top()
            };
            assert!(top(8) < top(9) && top(9) < top(6) && top(6) < top(7));
            if prefix == "chat-state" {
                let working_top = top(7);
                let done = cx
                    .debug_bounds("chat-row-00000000-0000-0000-0000-000000000000")
                    .unwrap();
                assert!(working_top < done.top());
                assert_eq!(done.size.height, px(height::ROW));
                assert!(
                    cx.debug_bounds("chat-state-00000000-0000-0000-0000-000000000000")
                        .is_none()
                );
            } else {
                assert!(
                    cx.debug_bounds("resume-00000000-0000-0000-0000-000000000000")
                        .is_none()
                );
            }
        }
    }

    #[gpui::test]
    fn search_filters_the_history_page_and_history_resets_the_query(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let dir = tempfile::tempdir().unwrap();
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let first_row = "history-00000000-0000-0000-0000-000000000001";
        let second_row = "history-00000000-0000-0000-0000-000000000002";
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(dir.path().join("servers.json")),
                cx,
            );
            servers.load = None;
            servers.select_chat(first, cx);
            servers.chats = vec![
                SavedChat {
                    chat_id: first,
                    root_agent_id: 1,
                    title: Some("Field station brief".into()),
                    latest_run_id: None,
                    latest_status: Some("approval".into()),
                },
                SavedChat {
                    chat_id: second,
                    root_agent_id: 2,
                    title: Some("Deployment notes".into()),
                    latest_run_id: None,
                    latest_status: Some("completed".into()),
                },
            ];
            servers
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, id| {
            let target = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(target, Default::default());
            cx.run_until_parked();
        };
        click(cx, "search-chats");
        cx.simulate_input("NOTES");
        cx.run_until_parked();
        assert!(cx.debug_bounds(first_row).is_none());
        assert!(cx.debug_bounds(second_row).is_some());
        click(cx, "show-history");
        assert!(cx.debug_bounds("chat-search-input").is_some());
        assert!(cx.debug_bounds(first_row).is_some());
        assert!(cx.debug_bounds(second_row).is_some());
        click(cx, "filter-Needs attention");
        assert!(cx.debug_bounds(first_row).is_some());
        assert!(cx.debug_bounds(second_row).is_none());
        click(cx, "show-home");
        click(cx, "resume-00000000-0000-0000-0000-000000000002");
        assert_eq!(cx.update(|_, app| view.read(app).chat), Some(second));
        click(cx, "show-artifacts");
        cx.update(|_, app| assert_eq!(view.read(app).dock.active, Some(Panel::Artifacts)));
    }

    #[gpui::test]
    fn pressed_controls_sink_then_release_and_still_click(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers = Servers::with_settings(Runtime::new().unwrap(), Some(file), cx);
            servers.load = None;
            servers
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let toggle = cx.debug_bounds("collapse-sidebar").unwrap().center();
        cx.simulate_mouse_down(toggle, MouseButton::Left, Modifiers::default());
        assert!(crate::motion::is_pressed("collapse-sidebar"));
        cx.simulate_mouse_up(toggle, MouseButton::Left, Modifiers::default());
        assert!(!crate::motion::is_pressed("collapse-sidebar"));
        cx.update(|_, app| assert_eq!(view.read(app).sidebar_expanded, Some(false)));
    }

    #[gpui::test]
    fn changing_servers_discards_the_previous_daemons_activity(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers =
                Servers::with_settings(Runtime::new().unwrap(), Some(file.clone()), cx);
            // This test switches profiles before connecting to the local daemon.
            servers.load = None;
            servers
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let add = cx.debug_bounds("add-server").unwrap();
        cx.simulate_click(add.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("paste-token").is_some());
        cx.update(|_,app|view.update(app,|s,cx|{
            s.chat=Some(Uuid::from_u128(1));
            s.run=Some(1);
            s.events.push_back(serde_json::from_value(serde_json::json!({"run_id":1,"sequence":5,"event":{"kind":"run_finished","data":"first daemon"}})).unwrap());
            let second=Profile::remote("Home Pi","https://pi.example:8700").unwrap();
            s.remember(second.clone()).unwrap();
            s.connect(second,cx);
            assert!(s.events.is_empty() && s.chats.is_empty() && s.run.is_none() && s.chat.is_none());
        }));
        cx.run_until_parked();
        cx.update(|_, app| {
            let s = view.read(app);
            assert_eq!(s.active.name, "Home Pi");
            // The GPUI test platform has no saved credentials.
            assert!(matches!(s.status, Status::Attention(_)));
        });
        assert_eq!(
            Profiles::load(&file).unwrap().selected.as_deref(),
            Some("https://pi.example:8700/")
        );
    }
}
