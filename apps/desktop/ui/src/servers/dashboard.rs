//! Show validated dashboard checkpoints alongside the conversation.

use super::html::HtmlDocument;
use crate::connection::DashboardDraft;
use serde_json::Value;
use std::sync::Arc;

use super::*;

#[derive(Default)]
pub(super) struct DashboardState {
    pub(super) drafts: Vec<DashboardDraft>,
    initialized: bool,
    pub(super) selected: Option<DashboardDraft>,
    requested: Option<DashboardDraft>,
    pub(super) snapshot: Option<Value>,
    loading: Option<Task<()>>,
    pub(super) error: Option<String>,
    pub(super) document: Option<Arc<HtmlDocument>>,
}

fn same_draft(a: &DashboardDraft, b: &DashboardDraft) -> bool {
    a.agent_id == b.agent_id && a.dashboard_id == b.dashboard_id
}

impl DashboardState {
    pub(super) fn reset(&mut self) {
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
            self.dashboard.document = None;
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
                    Ok(snapshot) => {
                        let document = if let Some(html) = snapshot["source"].as_str() {
                            HtmlDocument {
                                source: html.into(),
                                input: snapshot["input_text"].as_str().map(str::to_owned),
                            }
                        } else {
                            const VIEWER: &str =
                                include_str!("../../../daemon/src/dashboard/viewer.html");
                            HtmlDocument {
                                source: VIEWER.replacen(
                                    "__WAKEFOLD_DASHBOARD_STATE__",
                                    &snapshot.to_string().replace('<', "\\u003c"),
                                    1,
                                ),
                                input: None,
                            }
                        };
                        this.dashboard.document = Some(Arc::new(document));
                        this.dashboard.snapshot = Some(snapshot);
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
        if let Some(document) = &self.dashboard.document {
            let document = document.clone();
            return panel
                .child(
                    action(colors, "draft-browser", "Open in browser", false).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.open_html_in_browser(document.clone(), cx);
                        }),
                    ),
                )
                .child(self.html.element(cx));
        }
        panel.child(label(
            if self.dashboard.selected.is_some() {
                "Loading preview…"
            } else {
                "No drafts in this chat."
            },
            text::BODY,
            colors.muted,
        ))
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
