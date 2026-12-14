//! One live Workspace tab per connected Google document in this chat.

use super::html::HtmlDocument;
use super::*;
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(super) struct GoogleDocs {
    pub(super) tabs: Vec<Document>,
    observed: bool,
}

pub(super) struct Document {
    account: String,
    id: String,
    pub(super) title: String,
    versions: HashMap<i64, u64>,
    pub(super) html: Option<Arc<HtmlDocument>>,
    dirty: bool,
    request: Option<Uuid>,
    error: Option<String>,
}

impl GoogleDocs {
    fn observe(&mut self, runs: &[Run]) -> Option<usize> {
        let mut added = None;
        for (run, change) in runs
            .iter()
            .flat_map(|run| run.google_docs.iter().map(|change| (run.run_id, change)))
        {
            let slot = self
                .tabs
                .iter()
                .position(|doc| doc.account == change.account && doc.id == change.document)
                .unwrap_or_else(|| {
                    let slot = self.tabs.len();
                    self.tabs.push(Document {
                        account: change.account.clone(),
                        id: change.document.clone(),
                        title: "Google Docs".into(),
                        versions: HashMap::new(),
                        html: None,
                        dirty: true,
                        request: None,
                        error: None,
                    });
                    added = Some(slot);
                    slot
                });
            let doc = &mut self.tabs[slot];
            let sequence = doc.versions.entry(run).or_default();
            if change.sequence > *sequence {
                *sequence = change.sequence;
                doc.dirty = true;
                if let Some(title) = &change.title
                    && doc.html.is_none()
                {
                    doc.title.clone_from(title);
                }
            }
        }
        self.observed = true;
        added
    }
}

impl Servers {
    pub(super) fn sync_google_docs(&mut self, cx: &mut Context<Self>) {
        if self.active.url != LOCAL || self.chat.is_none() {
            return;
        }
        let live = self.google_docs.observed || self.busy();
        let new = self.google_docs.observe(&self.runs);
        if !self.chat_visible() {
            return;
        }
        if let Some(slot) = new.filter(|_| live && self.inspected_run().is_none()) {
            self.open_panel(Panel::GoogleDoc(slot), cx);
        } else if let Some(Panel::GoogleDoc(slot)) = self.dock.active {
            self.load_google_doc(slot, cx);
        }
    }

    pub(super) fn load_google_doc(&mut self, slot: usize, cx: &mut Context<Self>) {
        let (Some(chat), Some(client), Some(doc)) = (
            self.chat,
            self.client.clone(),
            self.google_docs.tabs.get_mut(slot),
        ) else {
            return;
        };
        if !doc.dirty || doc.request.is_some() {
            return;
        }
        doc.dirty = false;
        let Some(directory) = self
            .settings
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned)
        else {
            doc.error = Some("Could not locate the local Connections settings.".into());
            return;
        };
        let request = Uuid::new_v4();
        doc.request = Some(request);
        doc.error = None;
        let account = doc.account.clone();
        let document = doc.id.clone();
        let load = self.runtime.spawn(async move {
            client
                .google_doc_preview(&directory, &account, &document)
                .await
        });
        cx.spawn(async move |servers, cx| {
            let result = load
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = servers.update(cx, |s, cx| {
                if s.chat != Some(chat) || s.active.url != LOCAL {
                    return;
                }
                let Some(doc) = s
                    .google_docs
                    .tabs
                    .get_mut(slot)
                    .filter(|doc| doc.request == Some(request))
                else {
                    return;
                };
                doc.request = None;
                match result {
                    Ok(preview) => {
                        doc.title = preview.title;
                        doc.html = Some(Arc::new(HtmlDocument {
                            source: preview.html,
                            input: None,
                            offline: false,
                            app: None,
                        }));
                    }
                    Err(error) => {
                        doc.html = None;
                        doc.error = Some(error.to_string());
                    }
                }
                if s.dock.active == Some(Panel::GoogleDoc(slot)) {
                    s.load_google_doc(slot, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn google_doc_panel(&self, slot: usize, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let pane = column()
            .flex_1()
            .min_h_0()
            .debug_selector(|| "google-doc-preview".into());
        let Some(doc) = self.google_docs.tabs.get(slot) else {
            return pane;
        };
        let url = format!(
            "https://docs.google.com/document/d/{}/edit",
            percent_encoding::utf8_percent_encode(&doc.id, percent_encoding::NON_ALPHANUMERIC)
        );
        let mut bar = row()
            .flex_none()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                action(colors, "open-google-doc", "Open in Google Docs", false)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        #[cfg(not(target_os = "macos"))]
        if let Some(html) = &doc.html {
            let html = html.clone();
            bar = bar.child(
                action(colors, "open-google-doc-preview", "Open in browser", false).on_click(
                    cx.listener(move |s, _, _, cx| s.open_html_in_browser(html.clone(), cx)),
                ),
            );
        }
        if doc.request.is_some() && doc.html.is_some() {
            bar = bar.child(label("Refreshing…", text::SMALL, colors.muted));
        }
        let pane = pane.child(bar);
        if let Some(error) = &doc.error {
            return pane.child(
                column()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .child(label(error.clone(), text::BODY, colors.warning))
                    .child(action(colors, "retry-google-doc", "Retry", false).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.google_docs.tabs[slot].dirty = true;
                            s.load_google_doc(slot, cx);
                            cx.notify();
                        }),
                    )),
            );
        }
        if doc.html.is_some() {
            pane.child(self.html.element(cx))
        } else {
            pane.child(
                column()
                    .p_4()
                    .child(label("Loading Google Doc…", text::BODY, colors.muted)),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;

    fn run(id: i64, sequence: u64) -> Run {
        serde_json::from_value(json!({
            "run_id":id, "agent_id":id, "run_key":"edit", "latest_event":"tool_call_completed",
            "task":"Update the Google Doc", "status":"runnable",
            "google_docs":[{"account":"work","document":"doc-1","title":"Notes","sequence":sequence}],
        })).unwrap()
    }

    #[gpui::test]
    fn keeps_one_document_tab_through_replays_and_edits_from_another_run(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let view = cx.new(|cx| {
            let mut servers = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("servers.json")),
                cx,
            );
            servers.load = None;
            servers.chat = Some(Uuid::new_v4());
            servers.status = Status::Connected;
            servers.sync_google_docs(cx);
            servers
        });
        view.update(cx, |servers, cx| {
            servers.runs = vec![run(1, 8)];
            servers.sync_google_docs(cx);
            assert_eq!(servers.dock.active, Some(Panel::GoogleDoc(0)));
            assert_eq!(servers.google_docs.tabs[0].title, "Notes");

            servers.google_docs.tabs[0].dirty = false;
            servers.sync_google_docs(cx);
            assert!(!servers.google_docs.tabs[0].dirty);
            servers.runs.push(run(2, 3));
            servers.sync_google_docs(cx);
            assert_eq!(servers.google_docs.tabs.len(), 1);
            assert_eq!(servers.dock.active, Some(Panel::GoogleDoc(0)));
            assert!(servers.google_docs.tabs[0].dirty);

            servers.select_chat(Uuid::new_v4(), cx);
            assert!(servers.google_docs.tabs.is_empty());
            assert!(servers.dock.active.is_none());
        });
    }
}
