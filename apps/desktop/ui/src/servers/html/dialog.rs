//! The note editor is a separate child webview. Artifact scripts can report geometry,
//! while only the app-owned form can supply note text or save and cancel a draft.
use super::*;

#[derive(Clone, Copy, serde::Deserialize)]
pub(in crate::servers) struct DialogBounds {
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

impl DialogBounds {
    fn valid(&self) -> bool {
        self.left >= 0.
            && self.top >= 0.
            && self.width > 0.
            && self.height > 0.
            && self.left + self.width <= 1.00001
            && self.top + self.height <= 1.00001
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(in crate::servers) enum DialogAction {
    Input { text: String },
    Save { text: String },
    Cancel,
    Remove,
    Resize { height: u16 },
}

pub(super) struct ReviewDialog {
    selection: u64,
    pub(super) bounds: Option<DialogBounds>,
    pub(super) view: Entity<gpui_webview::WebView>,
}

impl HtmlSurface {
    pub(in crate::servers) fn open_dialog(
        &mut self,
        selection: u64,
        label: &str,
        note: Option<&str>,
        bounds: Option<DialogBounds>,
        window: &mut Window,
        cx: &mut Context<Servers>,
    ) -> Result<()> {
        self.dismiss_dialog(cx);
        let session = self.picker_session.context("Missing edit session")?;
        let colors = crate::theme::palette(cx);
        let hex = |color: u32| format!("#{color:06x}");
        let config = serde_json::json!({"label":label,"note":note,"reduced":cx.reduce_motion(),"colors":{
            "text":hex(colors.text), "muted":hex(colors.muted), "border":hex(colors.border),
            "accent":hex(colors.accent), "on-accent":hex(colors.on_accent), "surface":hex(colors.surface)
        }}).to_string().replace('<', "\\u003c");
        let page = include_str!("../review_dialog.html").replace("__DIALOG__", &config);
        let (tx, mut rx) = mpsc::unbounded_channel::<DialogAction>();
        let builder = wry::WebViewBuilder::new()
            .with_incognito(true)
            .with_transparent(true)
            .with_html(page)
            .with_navigation_handler(|url| url == "about:blank")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_ipc_handler(move |request| {
                if let Ok(message) = serde_json::from_str(request.body()) {
                    let _ = tx.send(message);
                }
            });
        let view = gpui_webview::WebView::build(builder, window, cx)?;
        let bounds = bounds.filter(DialogBounds::valid);
        view.set_visible(bounds.is_some())?;
        if bounds.is_some() {
            view.raw().focus()?;
        }
        let view = cx.new(|_| view);
        let id = view.entity_id();
        self.dialog = Some(ReviewDialog {
            selection,
            bounds,
            view,
        });
        cx.spawn(async move |servers, cx| {
            while let Some(message) = rx.recv().await {
                let current = servers.update(cx, |s, cx| {
                    if s.review_session() != Some(session)
                        || s.html
                            .dialog
                            .as_ref()
                            .is_none_or(|d| d.view.entity_id() != id)
                    {
                        return false;
                    }
                    s.review_dialog_action(selection, message, cx);
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        Ok(())
    }

    pub(super) fn position_dialog(
        &mut self,
        selection: u64,
        bounds: Option<DialogBounds>,
        cx: &mut Context<Servers>,
    ) {
        let Some(dialog) = self.dialog.as_mut().filter(|d| d.selection == selection) else {
            return;
        };
        let bounds = bounds.filter(DialogBounds::valid);
        if bounds.is_some() != dialog.bounds.is_some() {
            let _ = dialog.view.read(cx).set_visible(bounds.is_some());
        }
        dialog.bounds = bounds;
        cx.notify();
    }

    pub(super) fn dismiss_dialog(&mut self, cx: &mut Context<Servers>) {
        if let Some(dialog) = self.dialog.take() {
            let _ = dialog.view.read(cx).set_visible(false);
        }
    }

    pub(in crate::servers) fn resize_dialog(
        &self,
        selection: u64,
        height: u16,
        cx: &mut Context<Servers>,
    ) {
        self.update_picker(Some(PickerCommand::Resize { selection, height }), cx);
    }

    pub(in crate::servers) fn cancel_dialog(&mut self, cx: &mut Context<Servers>) {
        if let Some(dialog) = &self.dialog {
            self.clear_dialog(dialog.selection, false, cx);
        }
    }

    pub(in crate::servers) fn clear_dialog(
        &mut self,
        selection: u64,
        saved: bool,
        cx: &mut Context<Servers>,
    ) {
        self.dismiss_dialog(cx);
        self.update_picker(Some(PickerCommand::Clear { selection, saved }), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_dialogues_inside_the_preview() {
        let edge = DialogBounds {
            left: 0.6,
            top: 0.7,
            width: 0.4,
            height: 0.3,
        };
        assert!(edge.valid());
        assert!(!DialogBounds { left: -0.1, ..edge }.valid());
        assert!(!DialogBounds { top: 0.8, ..edge }.valid());
        assert!(!DialogBounds { width: 0., ..edge }.valid());
        assert!(
            !DialogBounds {
                height: f32::NAN,
                ..edge
            }
            .valid()
        );
    }

    #[test]
    fn artifact_selection_and_note_editor_have_distinct_messages() {
        assert!(
            serde_json::from_str::<PickerMessage>(r#"{"type":"save","text":"example"}"#).is_err()
        );
        assert!(
            serde_json::from_str::<DialogAction>(
                r#"{"type":"review-position","selection":1,"bounds":null}"#
            )
            .is_err()
        );
    }
}
