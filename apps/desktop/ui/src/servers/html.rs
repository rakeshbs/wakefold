//! Interactive HTML is always loaded into an opaque-origin frame, separate from the daemon.

use super::*;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct HtmlDocument {
    pub(super) source: String,
    pub(super) input: Option<String>,
}

impl HtmlDocument {
    fn payload(&self) -> String {
        // Escape '<' in JSON so neither file can end the host's script element.
        serde_json::json!([self.source, self.input])
            .to_string()
            .replace('<', "\\u003c")
    }
    pub(super) fn page(&self) -> String {
        include_str!("html_viewer.html").replace("__DOCUMENT__", &self.payload())
    }
}

#[derive(Default)]
pub(super) struct HtmlSurface {
    #[cfg(target_os = "macos")]
    current: Option<Arc<HtmlDocument>>,
    #[cfg(target_os = "macos")]
    stream: Option<(Uuid, i64, String)>,
    #[cfg(target_os = "macos")]
    view: Option<Entity<gpui_webview::WebView>>,
}

impl HtmlSurface {
    pub(super) fn sync(
        &mut self,
        document: Option<Arc<HtmlDocument>>,
        stream: Option<(Uuid, i64, String)>,
        state: Option<&serde_json::Value>,
        window: &mut Window,
        cx: &mut Context<Servers>,
    ) {
        #[cfg(target_os = "macos")]
        {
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
                let script = match state {
                    Some(snapshot) => format!("updateDashboard({snapshot})"),
                    None => format!("showDocument({})", doc.payload()),
                };
                if view
                    .update(cx, |v, _| v.raw().evaluate_script(&script))
                    .is_ok()
                {
                    self.current = document;
                    return;
                }
            }
            self.stream = stream;
            self.view = None;
            self.current = document;
            if let Some(document) = &self.current {
                let builder = wry::WebViewBuilder::new()
                    .with_incognito(true)
                    .with_html(document.page())
                    .with_navigation_handler(|url| {
                        matches!(url.as_str(), "about:blank" | "about:srcdoc")
                    })
                    .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny);
                if !cfg!(test) {
                    self.view = gpui_webview::WebView::build(builder, window, cx)
                        .ok()
                        .map(|view| cx.new(|_| view));
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (document, stream, state, window, cx);
    }

    pub(super) fn element(&self, cx: &Context<Servers>) -> Div {
        #[cfg(target_os = "macos")]
        if let Some(view) = &self.view {
            return div().flex_1().min_h_0().child(view.clone());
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
