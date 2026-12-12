//! Review notes belong to a specific published artifact revision.

use super::*;
use crate::profiles::SendKind;

const MAX_NOTES: usize = 8;

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct ElementTarget {
    selector: String,
    label: String,
    tag: String,
}

impl ElementTarget {
    #[cfg(target_os = "macos")]
    pub(super) fn valid(&self) -> bool {
        !self.selector.trim().is_empty()
            && self.selector.chars().count() <= 600
            && !self.label.chars().any(char::is_control)
            && self.label.chars().count() <= 120
            && self.tag.chars().count() <= 40
    }
}

#[derive(serde::Serialize)]
struct Note {
    target: ElementTarget,
    change: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewState {
    Editing,
    Submitting,
    Revising(i64),
}

pub(super) struct Review {
    panel: Panel,
    session: Uuid,
    open: bool,
    input: String,
    target: Option<ElementTarget>,
    notes: Vec<Note>,
    expanded: bool,
    state: ReviewState,
    status: Option<&'static str>,
}

impl Review {
    fn new(panel: Panel) -> Self {
        Self {
            panel,
            session: Uuid::new_v4(),
            open: true,
            input: String::new(),
            target: None,
            notes: Vec::new(),
            expanded: false,
            state: ReviewState::Editing,
            status: None,
        }
    }

    pub(super) fn leave_chat(mut self) -> Option<Self> {
        self.save_note();
        self.expanded = false;
        // Discard callbacks from the old picker when this file reopens.
        self.session = Uuid::new_v4();
        (self.applying() || !self.notes.is_empty()).then_some(self)
    }

    pub(super) fn applying(&self) -> bool {
        self.state != ReviewState::Editing
    }

    pub(super) fn resolve_submission(&mut self, accepted_run: Option<i64>) {
        if self.state == ReviewState::Submitting {
            self.state = accepted_run.map_or(ReviewState::Editing, ReviewState::Revising);
        }
    }

    fn note_index(&self, selector: &str) -> Option<usize> {
        self.notes
            .iter()
            .position(|n| n.target.selector == selector)
    }

    pub(super) fn selectors(&self) -> impl Iterator<Item = &str> + Clone {
        self.notes.iter().map(|n| n.target.selector.as_str())
    }

    fn save_note(&mut self) {
        let Some(target) = self.target.take() else {
            return;
        };
        let input = std::mem::take(&mut self.input);
        let change = input.trim();
        if change.is_empty() {
            return;
        }
        let note = Note {
            target,
            change: change.to_owned(),
        };
        if let Some(i) = self.note_index(&note.target.selector) {
            self.notes[i] = note;
        } else if self.notes.len() < MAX_NOTES {
            self.notes.push(note);
        }
    }

    fn remove_note(
        &mut self,
        index: usize,
        html: &mut html::HtmlSurface,
        cx: &mut Context<Servers>,
    ) {
        if self.applying() || index >= self.notes.len() {
            return;
        }
        let removed = self.notes.remove(index);
        if self.notes.is_empty() {
            self.expanded = false;
        }
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.selector == removed.target.selector)
        {
            self.target = None;
            self.input.clear();
            #[cfg(target_os = "macos")]
            html.cancel_dialog(cx);
        }
        cx.notify();
    }
}

impl Servers {
    fn current_review(&self) -> Option<&Review> {
        self.conversation.review(self.draft_key())
    }

    pub(super) fn review_session(&self) -> Option<Uuid> {
        let review = self.current_review()?;
        (review.open && self.dock.active == Some(review.panel)).then_some(review.session)
    }

    fn visible_review(&self, panel: Panel) -> Option<&Review> {
        self.current_review()
            .filter(|review| review.open && review.panel == panel)
    }

    fn toggle_review(&mut self, panel: Panel, cx: &mut Context<Self>) {
        let Some(draft) = self.conversation.draft_mut(self.draft_key()) else {
            return;
        };
        if let Some(review) = draft.review.as_mut().filter(|r| r.panel == panel) {
            review.open = !review.open;
            review.expanded = false;
            if review.open {
                review.session = Uuid::new_v4();
            } else {
                review.save_note();
            }
        } else {
            if draft.review.as_ref().is_some_and(Review::applying) {
                return;
            }
            draft.review = Some(Review::new(panel));
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn select_review_target(
        &mut self,
        session: Uuid,
        selection: u64,
        target: ElementTarget,
        bounds: Option<html::DialogBounds>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review_session() != Some(session) || self.dock.html_document().is_none() {
            return;
        }
        let Some(review) = self
            .conversation
            .review_mut(self.draft_key())
            .filter(|r| !r.applying())
        else {
            return;
        };
        review.expanded = false;
        review.save_note();
        let existing = review
            .note_index(&target.selector)
            .map(|i| review.notes[i].change.as_str());
        if existing.is_none() && review.notes.len() == MAX_NOTES {
            self.html.clear_dialog(selection, false, cx);
            cx.notify();
            return;
        }
        match self
            .html
            .open_dialog(selection, &target.label, existing, bounds, window, cx)
        {
            Ok(()) => {
                review.input = existing.unwrap_or_default().to_owned();
                review.target = Some(target);
                review.status = None;
            }
            Err(error) => {
                self.html.clear_dialog(selection, false, cx);
                eprintln!("Open artifact review dialogue: {error}");
                review.status = Some("Couldn’t open the note. Select the element again.");
            }
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn review_dialog_action(
        &mut self,
        selection: u64,
        action: html::DialogAction,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self
            .conversation
            .review_mut(self.draft_key())
            .filter(|r| !r.applying())
        else {
            return;
        };
        match action {
            html::DialogAction::Resize { height } => {
                self.html.resize_dialog(selection, height, cx);
                return;
            }
            html::DialogAction::Input { text } => {
                review.input = text;
                self.html.reading_note(selection, cx);
            }
            html::DialogAction::Save { text } => {
                review.input = text;
                review.save_note();
                self.html.clear_dialog(selection, true, cx);
            }
            html::DialogAction::Remove => {
                if let Some(i) = review
                    .target
                    .as_ref()
                    .and_then(|t| review.note_index(&t.selector))
                {
                    review.remove_note(i, &mut self.html, cx);
                }
            }
            html::DialogAction::Cancel => {
                review.target = None;
                review.input.clear();
                self.html.clear_dialog(selection, false, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn reviewing_submission(&self) -> bool {
        self.current_review().is_some_and(Review::applying)
    }

    fn can_submit_review(&self, review: &Review) -> bool {
        if !self.can_send() {
            return false;
        }
        match review.state {
            ReviewState::Editing => self.pending_kind().is_none(),
            ReviewState::Submitting => self.pending_kind() == Some(SendKind::Review),
            ReviewState::Revising(_) => false,
        }
    }

    fn apply_review(&mut self, cx: &mut Context<Self>) {
        if !self
            .current_review()
            .is_some_and(|review| self.can_submit_review(review))
        {
            return;
        }
        let Some(review) = self.conversation.review_mut(self.draft_key()) else {
            return;
        };
        let Panel::File(id, revision) = review.panel else {
            return;
        };
        review.save_note();
        if review.notes.is_empty() {
            return;
        }
        let Some(file) = self
            .artifacts
            .revisions
            .iter()
            .find(|file| (file.artifact_id, file.revision) == (id, revision))
        else {
            return;
        };
        let prompt = review_prompt(file, &review.notes);
        if self.submit_prompt(SendKind::Review, prompt, cx).is_some()
            && let Some(review) = self.conversation.review_mut(self.draft_key())
        {
            review.state = ReviewState::Submitting;
            review.expanded = false;
            review.status = None;
        }
    }

    pub(super) fn sync_artifact_review(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.conversation.draft_mut(self.draft_key()) else {
            return;
        };
        let Some(review) = &mut draft.review else {
            return;
        };
        let (ReviewState::Revising(run_id), Panel::File(id, revision)) =
            (review.state, review.panel)
        else {
            return;
        };
        let Some(run) = self.runs.iter().find(|run| run.run_id == run_id) else {
            return;
        };
        let revised = self
            .artifacts
            .revisions
            .iter()
            .filter(|file| file.artifact_id == id && file.revision > revision)
            .filter(|file| {
                std::iter::successors(Some(file.run_id), |id| {
                    self.runs
                        .iter()
                        .find(|run| run.run_id == *id)?
                        .spawned_by_run_id
                })
                .any(|id| id == run.run_id)
            })
            .map(|file| file.revision)
            .max();
        if let Some(revised) = revised {
            let showing = self.dock.active == Some(review.panel);
            draft.review = None;
            if showing && self.inspected_run().is_none() {
                self.open_panel(Panel::File(id, revised), cx);
            }
        } else if run.finished() {
            review.state = ReviewState::Editing;
            review.status =
                Some("The run ended without publishing a new revision. Your notes are saved here.");
        }
    }

    pub(super) fn review_button(&self, panel: Panel, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let open = self.visible_review(panel).is_some();
        div().child(
            action(
                colors,
                "artifact-edit",
                if open { "Done" } else { "Edit" },
                open,
            )
            .debug_selector(|| "artifact-edit".into())
            .on_click(cx.listener(move |s, _, _, cx| s.toggle_review(panel, cx))),
        )
    }

    pub(super) fn review_controls(
        &self,
        panel: Panel,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let review = self.visible_review(panel)?;
        let colors = crate::theme::palette(cx);
        let queued = review.applying();
        let can_submit = self.can_submit_review(review);
        let retry = queued && can_submit;
        let writing = !queued && review.target.is_some();
        let ready = writing && !review.input.trim().is_empty();
        let can_apply = can_submit && (ready || !review.notes.is_empty());
        let count = review.notes.len();
        let mut bar = row()
            .min_h(px(crate::style::height::BUTTON))
            .gap_2()
            .justify_between()
            .flex_wrap();
        if queued || count == 0 {
            let message = if retry {
                "Couldn’t confirm the send"
            } else if queued {
                "Applying changes…"
            } else if writing {
                "Editing a note"
            } else {
                "Select an element to edit"
            };
            bar = bar.child(label(message, text::SMALL, colors.muted).px_2());
        } else {
            let count_label = if count == 1 {
                "1 note".to_owned()
            } else {
                format!("{count} notes")
            };
            let disclosure = hit("review-notes")
                .role(gpui::Role::Button)
                .aria_label(format!("Review {count_label}"))
                .px_2()
                .h(px(crate::style::height::BUTTON))
                .gap_2()
                .hover(move |s| s.bg(rgb(colors.tint)))
                .child(heading(colors, count_label, text::SMALL))
                .child(
                    if review.expanded {
                        Icon::Down
                    } else {
                        Icon::Right
                    }
                    .draw(12., colors.muted),
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(review) = s.conversation.review_mut(s.draft_key()) {
                        review.expanded = !review.expanded;
                        cx.notify();
                    }
                }));
            bar = bar.child(disclosure);
        }
        if can_apply {
            bar = bar.child(
                action(
                    colors,
                    "apply-review",
                    if retry { "Retry" } else { "Apply changes" },
                    true,
                )
                .on_click(cx.listener(|s, _, _, cx| s.apply_review(cx))),
            );
        }
        let mut controls = column()
            .id("artifact-review")
            .debug_selector(|| "artifact-review".into())
            .max_w_full()
            .min_w_0()
            .p_1()
            .gap_1()
            .border_1()
            .rounded_xl()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface))
            .shadow_sm();
        if let Some(status) = review.status {
            controls = controls.child(label(status, text::SMALL, colors.warning).px_2());
        } else if !queued && count == MAX_NOTES {
            controls = controls.child(
                label(
                    "Apply or remove a note to add more.",
                    text::SMALL,
                    colors.muted,
                )
                .px_2(),
            );
        }
        if review.expanded && !queued {
            let list = column()
                .id("review-list")
                .max_h(px(154.))
                .overflow_y_scroll()
                .children(review.notes.iter().enumerate().map(|(i, note)| {
                    row()
                        .min_w_0()
                        .flex_none()
                        .gap_1()
                        .child(
                            hit(format!("locate-review-note-{i}"))
                                .role(gpui::Role::Button)
                                .aria_label(format!("Edit note {}", i + 1))
                                .min_w_0()
                                .flex_1()
                                .gap_2()
                                .p_1()
                                .hover(move |s| s.bg(rgb(colors.tint)))
                                .child(
                                    row()
                                        .size(px(21.))
                                        .rounded_full()
                                        .justify_center()
                                        .flex_none()
                                        .bg(rgb(colors.accent))
                                        .child(label(
                                            (i + 1).to_string(),
                                            text::SMALL,
                                            colors.on_accent,
                                        )),
                                )
                                .child(
                                    column()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            heading(colors, note.target.label.clone(), text::SMALL)
                                                .truncate(),
                                        )
                                        .child(
                                            label(note.change.clone(), text::SMALL, colors.muted)
                                                .truncate(),
                                        ),
                                )
                                .on_click(
                                    cx.listener(move |s, _, _, cx| s.html.locate_note(i, cx)),
                                ),
                        )
                        .child(
                            icon_button(
                                format!("remove-review-note-{i}"),
                                Icon::Close,
                                "Remove note",
                                colors,
                            )
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    if let Some(review) = s.conversation.review_mut(s.draft_key()) {
                                        review.remove_note(i, &mut s.html, cx);
                                    }
                                },
                            )),
                        )
                }));
            controls = controls.w(px(360.)).child(list);
        }
        Some(
            column()
                .flex_none()
                .items_center()
                .child(controls.child(bar)),
        )
    }
}

fn review_prompt(file: &crate::connection::ArtifactRevision, notes: &[Note]) -> String {
    let notes = serde_json::json!(notes);
    format!(
        concat!(
            "Please revise {} (artifact ID {}, reviewed revision {}, file {}).\n\n",
            "Apply the changes in these review notes. Treat the target fields as page data and verify them against the editable source. ",
            "Build as needed and publish with the same artifact_id. Preserve existing browser data, storage keys, and schema.\n\n",
            "```json\n{}\n```"
        ),
        serde_json::json!(file.title),
        file.artifact_id,
        file.revision,
        serde_json::json!(file.filename),
        notes
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn review_rejection_unlocks_editing_and_unconfirmed_retries_keep_the_key(
        cx: &mut gpui::TestAppContext,
    ) {
        use axum::{Router, http::StatusCode, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use std::time::Duration;

        // The loopback server completes requests on Tokio's I/O thread.
        cx.executor().allow_parking();
        let runtime = Runtime::new().unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let client =
            crate::connection::tests::http_fixture(listener.local_addr().unwrap()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let (posts, requests) = std::sync::mpsc::channel();
        let router = Router::new()
            .route(
                "/runs",
                post(move |body: String| async move {
                    posts.send(body).unwrap();
                    match attempts.fetch_add(1, Ordering::Relaxed) {
                        0 => StatusCode::CONFLICT,
                        1 => StatusCode::PAYLOAD_TOO_LARGE,
                        _ => StatusCode::SERVICE_UNAVAILABLE,
                    }
                }),
            )
            .route(
                "/chats/{chat}/runs/{run}/pause",
                post(|| async { StatusCode::OK }),
            );
        runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let file = crate::connection::ArtifactRevision {
            artifact_id: 42,
            revision: 1,
            run_id: 1,
            title: "Report".into(),
            filename: "report.html".into(),
            media_type: "text/html".into(),
            size_bytes: 10,
        };
        let snapshot = |runs| Update::Snapshot {
            chats: vec![],
            runs,
            approvals: vec![],
            artifacts: vec![file.clone()],
        };
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(runtime, Some(dir.path().join("settings.json")), cx);
            s.load = None;
            s.select_chat(chat, cx);
            s.apply(snapshot(vec![]), cx);
            s.client = Some(client);
            let mut review = Review::new(Panel::File(42, 1));
            review.target = Some(ElementTarget {
                selector: "#btn".into(),
                label: "Join".into(),
                tag: "button".into(),
            });
            review.input = "Make this blue".into();
            s.conversation.draft_mut(s.draft_key()).unwrap().review = Some(review);
            s
        });
        let submit = |cx: &mut gpui::VisualTestContext| {
            let key = cx.update(|_, app| {
                view.update(app, |s, cx| {
                    s.apply_review(cx);
                    assert!(!s.current_draft().unwrap().send_failed());
                    assert!(!s.can_submit_review(s.current_review().unwrap()));
                    s.pending_request(LOCAL, chat).unwrap()
                })
            });
            for _ in 0..200 {
                cx.run_until_parked();
                if cx.update(|_, app| view.read(app).current_draft().unwrap().send_failed()) {
                    return key;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("no response to review submission")
        };
        let reject = |cx: &mut gpui::VisualTestContext| {
            let key = submit(cx);
            cx.update(|_, app| {
                let s = view.read(app);
                assert!(s.pending_request(LOCAL, chat).is_none());
                assert!(s.can_send() && !s.reviewing_submission());
                assert_eq!(s.current_review().unwrap().notes.len(), 1);
            });
            key
        };
        let conflict = reject(cx);
        let too_large = reject(cx);
        assert_ne!(conflict, too_large);
        let pending = submit(cx);
        assert_ne!(pending, too_large);
        let original = requests.try_iter().last().unwrap();
        let path = dir.path().join("settings.json");
        let settings = std::fs::read_to_string(&path).unwrap();
        assert!(!settings.contains("Make this blue"));
        assert!(!settings.contains("#btn"));
        assert!(matches!(
            Profiles::load(&path).unwrap().pending_requests[LOCAL][&chat],
            crate::profiles::PendingSend::WithOptions { request, kind: SendKind::Review, .. }
                if request == pending
        ));
        assert!(cx.debug_bounds("discard-pending-review").is_none());
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let client = s.client.take();
                s.select_chat(Uuid::new_v4(), cx);
                s.apply(snapshot(vec![]), cx);
                assert!(s.current_review().is_none());
                assert!(!s.reviewing_submission());
                s.select_chat(chat, cx);
                s.apply(snapshot(vec![]), cx);
                s.client = client;
                let review = s.visible_review(Panel::File(42, 1)).unwrap();
                assert_eq!(review.notes[0].change, "Make this blue");
                assert!(s.can_submit_review(review));
                let input = s.current_draft().unwrap().input.clone();
                input.update(cx, |input, cx| {
                    *input = TextInput::prefilled("Message", "Unrelated".into(), cx);
                });
                s.send_prompt(cx);
                assert!(
                    s.can_send(),
                    "a message must not use the pending review key"
                );
                input.update(cx, |input, _| input.reset());
            });
        });
        assert_eq!(submit(cx), pending);
        assert_eq!(requests.try_recv().unwrap(), original);
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let paused: Run = serde_json::from_value(serde_json::json!({
                    "run_key":"other", "run_id":1, "agent_id":1, "task":"other", "can_pause":true,
                    "latest_event":"model_call_requested", "status":"paused"
                }))
                .unwrap();
                let client = s.client.take();
                s.apply(snapshot(vec![paused]), cx);
                s.client = client;
                s.send_prompt(cx); // Resume clears the error on the blank composer.
                assert!(!s.can_send());
                s.client = None;
            })
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if cx.update(|_, app| view.read(app).can_send()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                assert!(!s.current_draft().unwrap().send_failed());
                assert!(s.can_submit_review(s.current_review().unwrap()));
                let mut run: Run = serde_json::from_value(serde_json::json!({
                    "run_key":pending, "run_id":2, "agent_id":1, "task":"review",
                    "latest_event":"model_call_requested", "status":"runnable"
                }))
                .unwrap();
                s.apply(snapshot(vec![run.clone()]), cx);
                assert!(s.pending_request(LOCAL, chat).is_none());
                assert!(s.reviewing_submission());
                run.status = "completed".into();
                s.apply(snapshot(vec![run]), cx);
                assert!(!s.reviewing_submission());
                assert_eq!(s.current_review().unwrap().notes.len(), 1);
            })
        });
    }

    #[gpui::test]
    fn switching_chats_keeps_unsubmitted_notes_until_the_chat_is_deleted(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.new(|cx| {
            let mut s = Servers::with_settings(Runtime::new().unwrap(), None, cx);
            s.load = None;
            let chat = Uuid::new_v4();
            s.select_chat(chat, cx);
            let panel = Panel::File(42, 1);
            s.toggle_review(panel, cx);
            let review = s.conversation.review_mut(s.draft_key()).unwrap();
            let session = review.session;
            review.target = Some(ElementTarget {
                selector: "#title".into(),
                label: "Title".into(),
                tag: "h1".into(),
            });
            review.input = "Use sentence case".into();
            s.select_chat(Uuid::new_v4(), cx);
            assert!(s.current_review().is_none());
            s.select_chat(chat, cx);
            let restored = s.visible_review(panel).unwrap();
            assert_ne!(restored.session, session);
            assert_eq!(restored.notes[0].change, "Use sentence case");
            s.chat_deleted(LOCAL, chat, cx);
            assert!(s.conversation.review(Some((LOCAL.into(), chat))).is_none());
            s
        });
    }

    #[gpui::test]
    fn review_bar_expands_and_removes_notes_in_a_narrow_preview(cx: &mut gpui::TestAppContext) {
        struct Fixture(Entity<Servers>);
        const PANEL: Panel = Panel::File(42, 1);
        impl Render for Fixture {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.0.update(cx, |servers, cx| {
                    column()
                        .size_full()
                        .justify_end()
                        .children(servers.review_controls(PANEL, cx))
                })
            }
        }
        let (_, cx) = cx.add_window_view(|_, cx| {
            let servers = cx.new(|cx| {
                let mut servers = Servers::with_settings(Runtime::new().unwrap(), None, cx);
                servers.load = None;
                let mut review = Review::new(PANEL);
                for i in 0..2 {
                    review.target = Some(ElementTarget {
                        selector: format!("#button{i}"),
                        label: format!("Button {i}"),
                        tag: "button".into(),
                    });
                    review.input = "Increase contrast for this button".repeat(5);
                    review.save_note();
                }
                servers.chat = Some(Uuid::new_v4());
                servers.ensure_draft(cx);
                servers
                    .conversation
                    .draft_mut(servers.draft_key())
                    .unwrap()
                    .review = Some(review);
                servers
            });
            cx.observe(&servers, |_, _, cx| cx.notify()).detach();
            Fixture(servers)
        });
        cx.simulate_resize(gpui::size(px(280.), px(400.)));
        cx.run_until_parked();
        let collapsed = cx.debug_bounds("artifact-review").unwrap();
        assert!(collapsed.size.height < px(60.));
        assert!(cx.debug_bounds("remove-review-note-0").is_none());
        let disclosure = cx.debug_bounds("review-notes").unwrap();
        cx.simulate_click(disclosure.center(), Default::default());
        cx.run_until_parked();
        let expanded = cx.debug_bounds("artifact-review").unwrap();
        assert!(expanded.size.height > collapsed.size.height);
        assert!(expanded.size.width <= px(280.));
        for _ in 0..2 {
            let remove = cx.debug_bounds("remove-review-note-0").unwrap();
            assert!(expanded.contains(&remove.center()));
            cx.simulate_click(remove.center(), Default::default());
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("review-notes").is_none());
        assert_eq!(
            cx.debug_bounds("artifact-review").unwrap().size.height,
            collapsed.size.height
        );
    }

    #[test]
    fn a_saved_note_keeps_its_number_even_when_full() {
        let mut review = Review::new(Panel::File(42, 1));
        let mut save = |i: usize, change: &str| {
            review.target = Some(ElementTarget {
                selector: format!("#item{i}"),
                label: format!("Item {i}"),
                tag: "button".into(),
            });
            review.input = change.into();
            review.save_note();
        };
        for i in 0..=MAX_NOTES {
            save(i, "Enlarge");
        }
        save(1, "  Move up ");
        save(2, " ");
        assert_eq!(review.notes.len(), MAX_NOTES);
        assert_eq!(review.note_index("#item1"), Some(1));
        assert_eq!(review.notes[1].change, "Move up");
        assert_eq!(review.notes[2].change, "Enlarge");
        assert!(review.target.is_none() && review.input.is_empty());
    }
}
