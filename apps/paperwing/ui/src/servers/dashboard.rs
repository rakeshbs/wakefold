//! Show validated dashboard checkpoints alongside the conversation.

use super::html::HtmlDocument;
use super::web_app::{AppFiles, AppId, AppTarget, WebApp};
use crate::connection::{DashboardDraft, DashboardList};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

use super::*;

#[derive(Default)]
pub(super) struct DashboardState {
    pub(super) drafts: Vec<DashboardDraft>,
    pub(super) list_error: Option<String>,
    tab_keys: Vec<(i64, String)>,
    initialized: bool,
    pub(super) selected: Option<DashboardDraft>,
    requested: Option<DashboardDraft>,
    pub(super) snapshot: Option<Value>,
    loading: Option<Task<()>>,
    pub(super) error: Option<String>,
    pub(super) document: Option<Arc<HtmlDocument>>,
    apps: BTreeMap<(i64, String), Arc<WebApp>>,
}

enum LoadedDraft {
    Page(Value),
    App(Arc<WebApp>, Option<AppFiles>),
}

fn same_draft(a: &DashboardDraft, b: &DashboardDraft) -> bool {
    a.agent_id == b.agent_id && a.dashboard_id == b.dashboard_id
}

fn same_revision(a: &DashboardDraft, b: &DashboardDraft) -> bool {
    same_draft(a, b)
        && a.view_revision == b.view_revision
        && a.input_revision == b.input_revision
        && a.web_app == b.web_app
}

pub(super) fn draft_document(snapshot: &Value) -> Arc<HtmlDocument> {
    let document = if let Some(html) = snapshot["source"].as_str() {
        HtmlDocument {
            source: html.into(),
            input: snapshot["input_text"].as_str().map(str::to_owned),
            offline: false,
            app: None,
        }
    } else {
        const VIEWER: &str = include_str!("../../../daemon/src/dashboard/viewer.html");
        HtmlDocument {
            source: VIEWER.replacen(
                "__WAKEFOLD_DASHBOARD_STATE__",
                &snapshot.to_string().replace('<', "\\u003c"),
                1,
            ),
            input: None,
            offline: false,
            app: None,
        }
    };
    Arc::new(document)
}

pub(super) async fn draft_files(
    client: &Daemon,
    chat: Uuid,
    draft: &DashboardDraft,
) -> Result<AppFiles> {
    let bundle = client.draft_bundle(chat, draft).await?;
    tokio::task::spawn_blocking(move || AppFiles::read(bundle)).await?
}

impl DashboardState {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn draft_for_tab(&self, slot: usize) -> Option<&DashboardDraft> {
        let (agent, id) = self.tab_keys.get(slot)?;
        self.drafts
            .iter()
            .find(|draft| draft.agent_id == *agent && draft.dashboard_id == *id)
    }
}

impl Servers {
    pub(super) fn apply_dashboard_drafts(
        &mut self,
        chat: Uuid,
        drafts: DashboardList,
        cx: &mut Context<Self>,
    ) {
        if self.chat != Some(chat) {
            return;
        }
        let drafts = match drafts {
            Ok(drafts) => drafts,
            Err(error) => {
                self.dashboard.list_error = Some(error);
                return;
            }
        };
        self.dashboard.list_error = None;
        let arrived = if !self.dock.has_tabs() && (self.dashboard.initialized || self.busy()) {
            drafts
                .iter()
                .rfind(|draft| {
                    !self
                        .dashboard
                        .drafts
                        .iter()
                        .any(|old| same_draft(old, draft))
                })
                .cloned()
        } else {
            None
        };
        self.dashboard.drafts = drafts;
        self.dashboard.initialized = true;
        if let Some(Panel::Dashboard(slot)) = self.dock.active {
            self.select_dashboard(slot, cx);
        } else if let Some(draft) = arrived
            && self.inspected_run().is_none()
        {
            self.open_dashboard(&draft, cx);
        }
    }

    pub(super) fn open_dashboard(&mut self, draft: &DashboardDraft, cx: &mut Context<Self>) {
        // Keep a tab's slot stable when the list changes order or a draft goes away.
        let key = (draft.agent_id, draft.dashboard_id.clone());
        let keys = &mut self.dashboard.tab_keys;
        let slot = keys
            .iter()
            .position(|existing| existing == &key)
            .unwrap_or_else(|| {
                keys.push(key);
                keys.len() - 1
            });
        self.open_panel(Panel::Dashboard(slot), cx);
    }

    pub(super) fn retry_dashboard(&mut self, cx: &mut Context<Self>) {
        if self.dashboard.error.is_some() && matches!(self.dock.active, Some(Panel::Dashboard(_))) {
            self.dashboard.requested = None;
            self.load_dashboard(cx);
        }
    }

    pub(super) fn select_dashboard(&mut self, slot: usize, cx: &mut Context<Self>) {
        let selected = self.dashboard.draft_for_tab(slot).cloned();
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
            self.dashboard.document = None;
            self.dashboard.error = None;
        }
        self.dashboard.selected = selected;
        self.load_dashboard(cx);
    }

    fn load_dashboard(&mut self, cx: &mut Context<Self>) {
        let (Some(chat), Some(draft), Some(client)) = (
            self.chat,
            self.dashboard.selected.clone(),
            self.client.clone(),
        ) else {
            return;
        };
        if self
            .dashboard
            .requested
            .as_ref()
            .is_some_and(|old| same_revision(old, &draft))
        {
            return;
        }
        self.dashboard.requested = Some(draft.clone());
        self.dashboard.error = None;
        let request = draft.clone();
        let key = (draft.agent_id, draft.dashboard_id.clone());
        let previous = self.dashboard.apps.get(&key).cloned();
        let app_id = AppId {
            server: self.active.url.clone(),
            chat,
            target: AppTarget::Draft {
                agent: draft.agent_id,
                id: draft.dashboard_id.clone(),
            },
        };
        let previews = self.app_previews.clone();
        let fetch = self.runtime.spawn(async move {
            if !request.web_app {
                return Ok(LoadedDraft::Page(
                    client.dashboard_draft(chat, &request).await?,
                ));
            }
            let files = draft_files(&client, chat, &request).await?;
            let (app, replacement) = if let Some(previous) = previous {
                (previous, Some(files))
            } else {
                (Arc::new(previews.open(app_id, files).await?), None)
            };
            Ok::<_, anyhow::Error>(LoadedDraft::App(app, replacement))
        });
        self.dashboard.loading = Some(cx.spawn(async move |this, cx| {
            let result = fetch
                .await
                .context("Read live draft")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.chat != Some(chat)
                    || !this
                        .dashboard
                        .requested
                        .as_ref()
                        .is_some_and(|current| same_revision(current, &draft))
                {
                    return;
                }
                this.dashboard.loading = None;
                match result {
                    Ok(LoadedDraft::Page(snapshot)) => {
                        this.dashboard.document = Some(draft_document(&snapshot));
                        this.dashboard.snapshot = Some(snapshot);
                    }
                    Ok(LoadedDraft::App(app, replacement)) => {
                        if let Some(files) = replacement {
                            app.replace(files);
                        }
                        this.dashboard.apps.insert(key, app.clone());
                        this.dashboard.document = Some(Arc::new(HtmlDocument::web_app(app)));
                        this.dashboard.snapshot = None;
                    }
                    Err(error) => this.dashboard.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn dashboard_panel(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut panel = column().flex_1().h_full().min_h_0().min_w_0();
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
        if let Some(warning) = self
            .dashboard
            .selected
            .as_ref()
            .and_then(|draft| draft.warning.as_ref())
        {
            panel = panel.child(label(warning.clone(), text::SMALL, colors.warning).p_2());
        }
        if let Some(document) = &self.dashboard.document {
            let document = document.clone();
            return panel
                .child(
                    row()
                        .gap_2()
                        .when_some(self.dashboard.selected.as_ref(), |row, draft| {
                            row.child(self.pin_draft_button(draft, cx))
                        })
                        .child(
                            action(colors, "draft-browser", "Open in browser", false).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.open_html_in_browser(document.clone(), cx);
                                }),
                            ),
                        ),
                )
                .child(self.html.element(cx));
        }
        panel.child(
            label(
                if self.dashboard.selected.is_some() {
                    "Loading preview…"
                } else {
                    "This draft is no longer available."
                },
                text::BODY,
                colors.muted,
            )
            .p_3(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext, size};

    fn draft(agent_id: i64, title: &str) -> DashboardDraft {
        let key = "wakefold-0123456789abcdef0123456789abcdef";
        DashboardDraft {
            agent_id,
            dashboard_id: key.into(),
            title: title.into(),
            view_revision: key.into(),
            input_revision: None,
            web_app: false,
            warning: None,
        }
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let target = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(target.center(), Default::default());
        cx.run_until_parked();
    }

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
            servers.apply_dashboard_drafts(chat, Ok(Vec::new()), cx);
            servers
        });
        let mut draft = draft(1, "Library visits");
        cx.update(|_, app| {
            view.update(app, |servers, cx| {
                servers.apply_dashboard_drafts(chat, Ok(vec![draft.clone()]), cx);
                assert_eq!(servers.dock.active, Some(Panel::Dashboard(0)));
                servers.apply_dashboard_drafts(chat, Err("unavailable".into()), cx);
                assert!(servers.dashboard.list_error.is_some());
                assert_eq!(servers.dashboard.drafts, [draft.clone()]);
                assert_eq!(servers.dashboard.selected.as_ref(), Some(&draft));
                servers.apply_dashboard_drafts(chat, Ok(vec![draft.clone()]), cx);
                assert!(servers.dashboard.list_error.is_none());
                draft.input_revision = Some("wakefold-ffffffffffffffffffffffffffffffff".into());
                servers.apply_dashboard_drafts(chat, Ok(vec![draft.clone()]), cx);
                assert_eq!(servers.dashboard.selected.as_ref(), Some(&draft));
                servers.select_chat(Uuid::new_v4(), cx);
                servers.apply_dashboard_drafts(chat, Ok(vec![draft]), cx);
                servers.apply_dashboard_drafts(chat, Err("stale".into()), cx);
                assert!(servers.dashboard.list_error.is_none());
                assert!(servers.dashboard.drafts.is_empty());
                assert!(servers.dock.active.is_none());
            })
        });
    }

    #[gpui::test]
    fn opens_each_dashboard_in_a_tab_from_artifacts(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let visits = draft(1, "Visits");
        let hours = draft(2, "Hours");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            servers.load = None;
            servers.chat = Some(chat);
            servers.apply_dashboard_drafts(chat, Ok(vec![visits.clone(), hours.clone()]), cx);
            servers
        });
        cx.update(|_, app| app.set_reduce_motion(true));
        cx.simulate_resize(size(px(1300.), px(720.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-dashboard").is_none());
        click(cx, "chat-workspace");
        click(cx, "view-dashboard-0");
        click(cx, "tab-artifacts");
        click(cx, "view-dashboard-1");
        cx.update(|_, app| {
            view.update(app, |servers, cx| {
                let mut updated = hours.clone();
                updated.input_revision = Some("wakefold-ffffffffffffffffffffffffffffffff".into());
                servers.apply_dashboard_drafts(
                    chat,
                    Ok(vec![updated.clone(), draft(3, "Events"), visits.clone()]),
                    cx,
                );
                assert_eq!(servers.dock.active, Some(Panel::Dashboard(1)));
                assert_eq!(servers.dashboard.selected.as_ref(), Some(&updated));
            });
        });
        cx.run_until_parked();
        click(cx, "tab-dashboard-0");
        cx.update(|_, app| {
            let servers = view.read(app);
            assert_eq!(servers.dock.active, Some(Panel::Dashboard(0)));
            assert_eq!(servers.dashboard.selected.as_ref(), Some(&visits));
        });
        click(cx, "close-panel");
        cx.update(|_, app| assert_eq!(view.read(app).dock.active, Some(Panel::Dashboard(1))));
        click(cx, "tab-artifacts");
        assert!(cx.debug_bounds("view-dashboard-2").is_some());
    }
}
