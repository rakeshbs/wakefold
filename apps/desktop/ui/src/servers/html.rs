//! Interactive HTML is always loaded into an opaque-origin frame, separate from the daemon.

use super::*;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct HtmlDocument {
    pub(super) source: String,
    pub(super) input: Option<String>,
}

impl HtmlDocument {
    pub(super) fn page(&self) -> String {
        // Escape '<' in JSON so neither file can end the host's script element.
        let payload = serde_json::json!([self.source, self.input])
            .to_string()
            .replace('<', "\\u003c");
        include_str!("html_viewer.html").replace("__DOCUMENT__", &payload)
    }
}

#[derive(Default)]
pub(super) struct HtmlSurface {
    #[cfg(target_os = "macos")]
    current: Option<Arc<HtmlDocument>>,
    #[cfg(target_os = "macos")]
    view: Option<Entity<gpui_webview::WebView>>,
}

impl HtmlSurface {
    pub(super) fn sync(
        &mut self,
        document: Option<Arc<HtmlDocument>>,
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
        let _ = (document, window, cx);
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
