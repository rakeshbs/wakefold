//! Display standalone HTML or a packaged app in a preview isolated from the daemon.

use super::web_app::WebApp;
use super::*;
use std::sync::Arc;

const PICKER: &str = include_str!("html_picker.js");

#[cfg(target_os = "macos")]
#[derive(serde::Serialize)]
struct ReviewPortraits {
    paper: String,
    eyes: String,
    accent: String,
    ink: String,
}

#[cfg(target_os = "macos")]
mod dialog;
#[cfg(target_os = "macos")]
pub(super) use dialog::{DialogAction, DialogBounds};

#[cfg(target_os = "macos")]
#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum PickerCommand {
    Clear { selection: u64, saved: bool },
    Resize { selection: u64, height: u16 },
    Read { selection: u64 },
    Locate { index: usize },
}

#[cfg(target_os = "macos")]
enum ReviewEvent {
    Loaded,
    Picker(PickerMessage),
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum PickerMessage {
    ReviewTarget {
        session: Uuid,
        selection: u64,
        target: super::review::ElementTarget,
        bounds: Option<DialogBounds>,
    },
    ReviewPosition {
        session: Uuid,
        selection: u64,
        bounds: Option<DialogBounds>,
    },
}

#[derive(Debug)]
pub(super) struct HtmlDocument {
    pub(super) source: String,
    pub(super) input: Option<String>,
    /// Live snapshots contain connected data. Keep all resources inline.
    pub(super) offline: bool,
    pub(super) app: Option<Arc<WebApp>>,
}

impl HtmlDocument {
    pub(super) fn web_app(app: Arc<WebApp>) -> Self {
        Self {
            source: String::new(),
            input: None,
            offline: false,
            app: Some(app),
        }
    }

    fn payload(&self) -> String {
        // Escape '<' in JSON so neither file can end the host's script element.
        serde_json::json!([self.source, self.input, self.offline])
            .to_string()
            .replace('<', "\\u003c")
    }
    pub(super) fn page(&self) -> String {
        include_str!("html_viewer.html")
            .replace("__PICKER__", PICKER)
            .replace("__DOCUMENT__", &self.payload())
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum Stream {
    Dashboard(Uuid, i64, String),
    GoogleDoc(Uuid, usize),
}

#[derive(Default)]
pub(super) struct HtmlSurface {
    #[cfg(target_os = "macos")]
    current: Option<Arc<HtmlDocument>>,
    #[cfg(target_os = "macos")]
    stream: Option<Stream>,
    #[cfg(target_os = "macos")]
    view: Option<Entity<gpui_webview::WebView>>,
    #[cfg(target_os = "macos")]
    view_id: Option<Uuid>,
    #[cfg(target_os = "macos")]
    picker_session: Option<Uuid>,
    #[cfg(target_os = "macos")]
    pins: Vec<String>,
    #[cfg(target_os = "macos")]
    applying: bool,
    #[cfg(target_os = "macos")]
    dialog: Option<dialog::ReviewDialog>,
    #[cfg(target_os = "macos")]
    portraits: Option<(bool, ReviewPortraits)>,
    #[cfg(target_os = "macos")]
    reduced: bool,
}

impl HtmlSurface {
    pub(super) fn sync(
        &mut self,
        document: Option<Arc<HtmlDocument>>,
        stream: Option<Stream>,
        state: Option<&serde_json::Value>,
        window: &mut Window,
        cx: &mut Context<Servers>,
    ) {
        #[cfg(target_os = "macos")]
        {
            use wry::WebViewBuilderExtDarwin;

            if self
                .current
                .as_ref()
                .zip(document.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            {
                return;
            }
            if stream.is_some()
                && stream == self.stream
                && let (Some(view), Some(doc)) = (&self.view, &document)
            {
                let script = match (&doc.app, state) {
                    (Some(app), _)
                        if self
                            .current
                            .as_ref()
                            .and_then(|d| d.app.as_ref())
                            .is_some_and(|old| Arc::ptr_eq(old, app)) =>
                    {
                        "location.reload()".into()
                    }
                    (Some(_), _) => String::new(),
                    (None, Some(snapshot)) => format!("updateDashboard({snapshot})"),
                    (None, None) => format!(
                        "showDocument({}, {})",
                        doc.payload(),
                        matches!(stream, Some(Stream::GoogleDoc(..)))
                    ),
                };
                if !script.is_empty()
                    && view
                        .update(cx, |v, _| v.raw().evaluate_script(&script))
                        .is_ok()
                {
                    self.current = document;
                    return;
                }
            }
            self.dismiss_dialog(cx);
            self.stream = stream;
            self.view = None;
            self.view_id = None;
            self.picker_session = None;
            self.current = document;
            if let Some(document) = &self.current {
                let (tx, mut rx) = mpsc::channel(16);
                let load_tx = tx.clone();
                let app_url = document.app.as_ref().map(|app| app.url().to_owned());
                let builder = wry::WebViewBuilder::new()
                    .with_on_page_load_handler(move |event, _| {
                        if matches!(event, wry::PageLoadEvent::Finished) {
                            let _ = load_tx.try_send(ReviewEvent::Loaded);
                        }
                    })
                    .with_ipc_handler(move |message| {
                        if message.body().len() > 4096
                            || app_url
                                .as_ref()
                                .is_some_and(|url| !message.uri().to_string().starts_with(url))
                        {
                            return;
                        }
                        if let Ok(pick) = serde_json::from_str(message.body()) {
                            let _ = tx.try_send(ReviewEvent::Picker(pick));
                        }
                    })
                    .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny);
                let builder = if let Some(app) = &document.app {
                    let origin = app.url().to_owned();
                    let builder = match app.data_store() {
                        Some(store) => builder.with_data_store_identifier(*store.as_bytes()),
                        None => builder.with_incognito(true),
                    };
                    builder
                        .with_initialization_script(format!(
                            "window.setWakefoldReview = ({PICKER})(data => window.ipc.postMessage(JSON.stringify(data)));"
                        ))
                        .with_url(app.url())
                        .with_navigation_handler(move |url| url.starts_with(&origin))
                } else {
                    builder
                        .with_incognito(true)
                        .with_html(document.page())
                        .with_navigation_handler(|url| {
                            matches!(url.as_str(), "about:blank" | "about:srcdoc")
                        })
                };
                if !cfg!(test)
                    && let Ok(view) = gpui_webview::WebView::build(builder, window, cx)
                {
                    let id = Uuid::new_v4();
                    self.view = Some(cx.new(|_| view));
                    self.view_id = Some(id);
                    cx.spawn_in(window, async move |servers, cx| {
                        while let Some(event) = rx.recv().await {
                            let current = cx.update(|window, cx| {
                                servers.update(cx, |s, cx| {
                                    if s.html.view_id != Some(id) {
                                        return false;
                                    }
                                    match event {
                                        ReviewEvent::Loaded => s.html.update_picker(None, cx),
                                        ReviewEvent::Picker(PickerMessage::ReviewTarget {
                                            session,
                                            selection,
                                            target,
                                            bounds,
                                        }) if s.html.picker_session == Some(session)
                                            && target.valid() =>
                                        {
                                            s.select_review_target(
                                                session, selection, target, bounds, window, cx,
                                            );
                                        }
                                        ReviewEvent::Picker(PickerMessage::ReviewPosition {
                                            session,
                                            selection,
                                            bounds,
                                        }) if s.html.picker_session == Some(session) => {
                                            s.html.position_dialog(selection, bounds, cx);
                                        }
                                        ReviewEvent::Picker(_) => {}
                                    }
                                    true
                                })
                            });
                            if !matches!(current, Ok(Ok(true))) {
                                break;
                            }
                        }
                    })
                    .detach();
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (document, stream, state, window, cx);
    }

    pub(super) fn can_review(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.view.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    pub(super) fn set_picker_session(
        &mut self,
        session: Option<Uuid>,
        review: Option<&super::review::Review>,
        cx: &mut Context<Servers>,
    ) {
        #[cfg(target_os = "macos")]
        {
            use base64::Engine as _;
            let dark = crate::theme::current(cx) == crate::theme::Theme::Dark;
            let refresh = session.is_some()
                && self
                    .portraits
                    .as_ref()
                    .is_none_or(|(theme, _)| *theme != dark);
            if refresh {
                let rig = crate::nori::Rig::load();
                let (paper, eyes) = rig.review_layers(dark);
                let portrait = |svg: String| {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(svg);
                    format!("data:image/svg+xml;base64,{encoded}")
                };
                let colors = crate::theme::palette(cx);
                self.portraits = Some((
                    dark,
                    ReviewPortraits {
                        paper: portrait(paper),
                        eyes: portrait(eyes),
                        accent: format!("#{:06x}", colors.accent),
                        ink: format!("#{:06x}", colors.on_accent),
                    },
                ));
            }
            let active = session.and(review);
            let applying = active.is_some_and(super::review::Review::applying);
            let selectors = active
                .filter(|_| !applying)
                .into_iter()
                .flat_map(super::review::Review::selectors);
            let changed = !self.pins.iter().map(String::as_str).eq(selectors.clone());
            if self.picker_session != session
                || refresh
                || changed
                || self.applying != applying
                || self.reduced != cx.reduce_motion()
            {
                self.pins = selectors.map(str::to_owned).collect();
                if self.picker_session != session || applying {
                    self.dismiss_dialog(cx);
                }
                self.applying = applying;
                self.picker_session = session;
                self.reduced = cx.reduce_motion();
                self.update_picker(None, cx);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (session, review, cx);
    }

    pub(super) fn locate_note(&self, index: usize, cx: &mut Context<Servers>) {
        #[cfg(target_os = "macos")]
        self.update_picker(Some(PickerCommand::Locate { index }), cx);
        #[cfg(not(target_os = "macos"))]
        let _ = (index, cx);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn reading_note(&self, selection: u64, cx: &mut Context<Servers>) {
        self.update_picker(Some(PickerCommand::Read { selection }), cx);
    }

    #[cfg(target_os = "macos")]
    fn update_picker(&self, command: Option<PickerCommand>, cx: &mut Context<Servers>) {
        if let Some(view) = &self.view {
            let portraits = self
                .picker_session
                .and(self.portraits.as_ref())
                .map(|(_, portraits)| portraits);
            // Reuse the cached layers and pins during typing and layout updates.
            let args = if let Some(command) = command {
                serde_json::json!([self.picker_session, null, self.reduced, command])
            } else {
                serde_json::json!([
                    self.picker_session,
                    portraits,
                    self.reduced,
                    null,
                    self.pins,
                    self.applying
                ])
            };
            let script = format!("window.setWakefoldReview?.(...{args})");
            let _ = view.update(cx, |view, _| view.raw().evaluate_script(&script));
        }
    }

    pub(super) fn element(&self, cx: &Context<Servers>) -> Div {
        #[cfg(target_os = "macos")]
        if let Some(view) = &self.view {
            let mut surface = div().relative().flex_1().min_h_0().child(view.clone());
            if let Some(dialog) = &self.dialog
                && let Some(b) = dialog.bounds
            {
                surface = surface.child(
                    div()
                        .absolute()
                        .left(gpui::relative(b.left))
                        .top(gpui::relative(b.top))
                        .w(gpui::relative(b.width))
                        .h(gpui::relative(b.height))
                        .child(dialog.view.clone()),
                );
            }
            return surface;
        }
        label(
            "Use Open in browser to view this page.",
            text::BODY,
            crate::theme::palette(cx).muted,
        )
    }
}

impl Servers {
    pub(super) fn open_html_in_browser(
        &mut self,
        document: Arc<HtmlDocument>,
        cx: &mut Context<Self>,
    ) {
        if let Some(app) = &document.app {
            if !self.opened_apps.iter().any(|open| Arc::ptr_eq(open, app)) {
                self.opened_apps.push(app.clone());
            }
            cx.open_url(app.url());
            return;
        }
        let operation = self.runtime.spawn_blocking(move || -> Result<_> {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("preview.html");
            std::fs::write(&path, document.page())?;
            Ok((dir, path))
        });
        let chat = self.chat;
        cx.spawn(async move |this, cx| {
            let result = operation
                .await
                .context("Prepare browser preview")
                .and_then(|value| value);
            let _ = this.update(cx, |this, cx| {
                if this.chat != chat {
                    return;
                }
                match result {
                    Ok((dir, path)) => {
                        this.opened_files.push(dir);
                        cx.open_with_system(&path);
                    }
                    Err(e) => this.dashboard.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
