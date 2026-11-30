//! Show validated dashboard checkpoints alongside the conversation.

use crate::connection::DashboardDraft;
use serde_json::Value;

use super::*;

#[derive(Default)]
pub(super) struct DashboardState {
    pub(super) drafts: Vec<DashboardDraft>,
    initialized: bool,
    selected: Option<DashboardDraft>,
    requested: Option<DashboardDraft>,
    snapshot: Option<Value>,
    loading: Option<Task<()>>,
    error: Option<String>,
    #[cfg(target_os = "macos")]
    native: Option<NativeViewer>,
    #[cfg(target_os = "macos")]
    native_error: bool,
}

fn same_draft(a: &DashboardDraft, b: &DashboardDraft) -> bool {
    a.agent_id == b.agent_id && a.dashboard_id == b.dashboard_id
}

impl DashboardState {
    pub(super) fn reset(&mut self, cx: &mut Context<Servers>) {
        self.sync_surface(false, None, cx);
        *self = Self::default();
    }
}

impl Servers {
    pub(super) fn apply_dashboard_drafts(
        &mut self,
        chat: Uuid,
        drafts: Vec<DashboardDraft>,
        cx: &mut Context<Self>,
    ) {
        if self.chat != Some(chat) {
            return;
        }
        let arrived = (self.dashboard.initialized || self.busy())
            .then(|| {
                drafts
                    .iter()
                    .rev()
                    .find(|draft| {
                        !self
                            .dashboard
                            .drafts
                            .iter()
                            .any(|old| same_draft(old, draft))
                    })
                    .cloned()
            })
            .flatten();
        let selected = arrived
            .as_ref()
            .or_else(|| {
                self.dashboard
                    .selected
                    .as_ref()
                    .and_then(|selected| drafts.iter().find(|draft| same_draft(selected, draft)))
            })
            .or_else(|| drafts.last())
            .cloned();
        self.dashboard.drafts = drafts;
        self.dashboard.initialized = true;
        self.select_dashboard(selected, cx);
        if arrived.is_some() && self.dock.active.is_none() {
            self.open_panel(Panel::Dashboard, cx);
        }
    }

    pub(super) fn retry_dashboard(&mut self, cx: &mut Context<Self>) {
        if self.dashboard.error.is_some() && self.dock.active == Some(Panel::Dashboard) {
            self.dashboard.requested = None;
            self.load_dashboard(cx);
        }
    }

    fn select_dashboard(&mut self, selected: Option<DashboardDraft>, cx: &mut Context<Self>) {
        let same = self
            .dashboard
            .selected
            .as_ref()
            .zip(selected.as_ref())
            .is_some_and(|(current, next)| same_draft(current, next));
        if !same {
            self.dashboard.loading = None;
            self.dashboard.requested = None;
            self.dashboard.snapshot = None;
            self.dashboard.error = None;
        }
        self.dashboard.selected = selected;
        if self.dock.active == Some(Panel::Dashboard) {
            self.load_dashboard(cx);
        }
    }

    pub(super) fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        let (Some(chat), Some(draft), Some(client)) = (
            self.chat,
            self.dashboard.selected.clone(),
            self.client.clone(),
        ) else {
            return;
        };
        if self.dashboard.requested.as_ref() == Some(&draft) {
            return;
        }
        self.dashboard.requested = Some(draft.clone());
        self.dashboard.error = None;
        let request = draft.clone();
        let fetch = self
            .runtime
            .spawn(async move { client.dashboard_draft(chat, &request).await });
        self.dashboard.loading = Some(cx.spawn(async move |this, cx| {
            let result = fetch
                .await
                .context("Read dashboard draft")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.chat != Some(chat) || this.dashboard.requested.as_ref() != Some(&draft) {
                    return;
                }
                this.dashboard.loading = None;
                match result {
                    Ok(snapshot) => this.dashboard.snapshot = Some(snapshot),
                    Err(error) => this.dashboard.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn dashboard_panel(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut panel = column().flex_1().h_full().min_h_0().min_w_0();
        if self.dashboard.drafts.len() > 1 {
            let mut tabs = row().flex_wrap().gap_1().p_2().flex_none();
            for (index, draft) in self.dashboard.drafts.iter().enumerate() {
                let selected = self
                    .dashboard
                    .selected
                    .as_ref()
                    .is_some_and(|current| same_draft(current, draft));
                let draft = draft.clone();
                tabs = tabs.child(
                    hit(format!("dashboard-choice-{index}"))
                        .px_2()
                        .py_1()
                        .bg(rgb(if selected {
                            colors.artifact_surface
                        } else {
                            colors.surface
                        }))
                        .child(label(draft.title.clone(), text::SMALL, colors.text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_dashboard(Some(draft.clone()), cx);
                            cx.notify();
                        })),
                );
            }
            panel = panel.child(tabs);
        }
        if let Some(error) = &self.dashboard.error {
            panel = panel.child(
                row()
                    .gap_2()
                    .p_2()
                    .child(label(error.clone(), text::SMALL, colors.warning))
                    .child(action(colors, "retry-dashboard", "Retry", false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.retry_dashboard(cx);
                            cx.notify();
                        }),
                    )),
            );
        }
        #[cfg(target_os = "macos")]
        if let Some(native) = &self.dashboard.native
            && native.shown
        {
            return panel.child(div().flex_1().min_h_0().child(native.view.clone()));
        }

        let mut draft = column().p_4().gap_2();
        if let Some(snapshot) = &self.dashboard.snapshot {
            let view = &snapshot["view"];
            let title = view["title"].as_str().unwrap_or("Dashboard");
            draft = draft.child(heading(colors, title.to_owned(), text::TITLE));
            if let Some(rows) = snapshot["input"]["rows"].as_array() {
                draft = draft.child(label(
                    format!("{} rows", rows.len()),
                    text::SMALL,
                    colors.muted,
                ));
            } else {
                draft = draft.child(label("Waiting for input data…", text::BODY, colors.muted));
            }
            if let Some(panels) = view["panels"].as_array() {
                draft = draft.children(panels.iter().filter_map(|panel| {
                    panel["label"]
                        .as_str()
                        .map(|name| label(name.to_owned(), text::BODY, colors.text))
                }));
            }
            draft = draft.child(label(
                "Open the published dashboard in a browser to interact with it.",
                text::SMALL,
                colors.muted,
            ));
        } else if self.dashboard.selected.is_some() {
            draft = draft.child(label("Loading dashboard…", text::BODY, colors.muted));
        } else {
            draft = draft.child(label(
                "No dashboard drafts in this chat.",
                text::BODY,
                colors.muted,
            ));
        }
        panel.child(page_scroll("dashboard-draft", draft))
    }
}

#[cfg(target_os = "macos")]
struct NativeViewer {
    view: Entity<gpui_webview::WebView>,
    ready: std::rc::Rc<std::cell::Cell<bool>>,
    shown: bool,
    rendered: Option<(String, Option<String>)>,
}

impl DashboardState {
    #[cfg(target_os = "macos")]
    pub(super) fn sync_surface(
        &mut self,
        visible: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Servers>,
    ) {
        use gpui_webview::WebView;

        let visible = visible && self.snapshot.is_some() && !self.native_error && !cfg!(test);
        if !visible {
            if let Some(native) = &mut self.native
                && native.shown
            {
                native.view.update(cx, |view, _| view.hide());
                native.shown = false;
            }
            return;
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .expect("visible dashboard has a snapshot");
        if self.native.is_none() {
            let Some(window) = window else { return };
            const VIEWER: &str = include_str!("../../../daemon/src/dashboard/viewer.html");
            let html = VIEWER.replacen(
                "__WAKEFOLD_DASHBOARD_STATE__",
                r#"{"live":true,"view":null}"#,
                1,
            );
            let (loaded, mut loading) = tokio::sync::mpsc::channel(1);
            let builder = wry::WebViewBuilder::new()
                .with_html(html)
                .with_navigation_handler(|url| url == "about:blank")
                .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
                .with_on_page_load_handler(move |event, _| {
                    if matches!(event, wry::PageLoadEvent::Finished) {
                        let _ = loaded.try_send(());
                    }
                });
            let Ok(view) = WebView::build(builder, window, cx) else {
                self.native_error = true;
                return;
            };
            let ready = std::rc::Rc::new(std::cell::Cell::new(false));
            self.native = Some(NativeViewer {
                view: cx.new(|_| view),
                ready: ready.clone(),
                shown: true,
                rendered: None,
            });
            cx.spawn(async move |this, cx| {
                if loading.recv().await.is_some() {
                    ready.set(true);
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        let Some(native) = &mut self.native else {
            return;
        };
        if !native.shown {
            native.view.update(cx, |view, _| view.show());
            native.shown = true;
        }
        let revision = (
            snapshot["view_revision"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            snapshot["input_revision"].as_str().map(str::to_owned),
        );
        if native.ready.get() && native.rendered.as_ref() != Some(&revision) {
            let json = Value::String(snapshot.to_string()).to_string();
            let script = format!(
                "window.dispatchEvent(new CustomEvent('wakefold-dashboard', {{ detail: JSON.parse({json}) }}));"
            );
            let result = native
                .view
                .update(cx, |view, _| view.raw().evaluate_script(&script));
            if result.is_ok() {
                native.rendered = Some(revision);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn sync_surface(
        &mut self,
        _: bool,
        _: Option<&mut Window>,
        _: &mut Context<Servers>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn opens_new_dashboard_drafts_and_scopes_them_to_the_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            servers.load = None;
            servers.chat = Some(chat);
            servers.apply_dashboard_drafts(chat, Vec::new(), cx);
            servers
        });
        let key = "wakefold-0123456789abcdef0123456789abcdef";
        let mut draft = DashboardDraft {
            agent_id: 1,
            dashboard_id: key.into(),
            title: "Library visits".into(),
            view_revision: key.into(),
            input_revision: None,
        };
        cx.update(|_, app| {
            view.update(app, |servers, cx| {
                servers.apply_dashboard_drafts(chat, vec![draft.clone()], cx);
                assert_eq!(servers.dock.active, Some(Panel::Dashboard));
                draft.input_revision = Some("wakefold-ffffffffffffffffffffffffffffffff".into());
                servers.apply_dashboard_drafts(chat, vec![draft.clone()], cx);
                assert_eq!(servers.dashboard.selected.as_ref(), Some(&draft));
                servers.select_chat(Uuid::new_v4(), cx);
                servers.apply_dashboard_drafts(chat, vec![draft], cx);
                assert!(servers.dashboard.drafts.is_empty());
                assert!(servers.dock.active.is_none());
            })
        });
    }
}
