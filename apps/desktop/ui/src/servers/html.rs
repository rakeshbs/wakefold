//! Display standalone HTML or a packaged app in a preview isolated from the daemon.

use super::web_app::WebApp;
use super::*;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct HtmlDocument {
    pub(super) source: String,
    pub(super) input: Option<String>,
    pub(super) app: Option<Arc<WebApp>>,
}

impl HtmlDocument {
    pub(super) fn web_app(app: Arc<WebApp>) -> Self {
        Self {
            source: String::new(),
            input: None,
            app: Some(app),
        }
    }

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
                    (None, None) => format!("showDocument({})", doc.payload()),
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
            self.stream = stream;
            self.view = None;
            self.current = document;
            if let Some(document) = &self.current {
                let builder = wry::WebViewBuilder::new()
                    .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny);
                let builder = if let Some(app) = &document.app {
                    let origin = app.url().to_owned();
                    let builder = match app.data_store() {
                        Some(store) => builder.with_data_store_identifier(*store.as_bytes()),
                        None => builder.with_incognito(true),
                    };
                    builder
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
