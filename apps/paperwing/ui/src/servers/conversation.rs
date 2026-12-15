//! Chat commands and presentation for the selected daemon.
use super::{activity, *};
use crate::markdown::CardPlacement;
use crate::profiles::SendKind;
use gpui::{App, PromptButton, PromptLevel};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use wakefold_chat_ui::Block;
mod attachments;
mod events;
mod models;
mod submission;

#[cfg(test)]
thread_local! { static TURNS_RENDERED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) struct Draft {
    files: Vec<crate::connection::uploads::LocalFile>,
    selecting_files: bool,
    transfer: Option<attachments::Transfer>,
    pub(super) input: Entity<TextInput>,
    pub(super) review: Option<review::Review>,
    sending: bool,
    changing_pause: Option<bool>,
    error: Option<String>,
}

impl Draft {
    fn is_idle_and_empty(&self, cx: &App) -> bool {
        !self.sending
            && self.files.is_empty()
            && !self.selecting_files
            && self.review.is_none()
            && self.changing_pause.is_none()
            && self.error.is_none()
            && self.input.read(cx).text().is_empty()
    }

    #[cfg(test)]
    pub(super) fn send_failed(&self) -> bool {
        self.error.is_some()
    }
}

#[derive(Default)]
pub(super) struct Conversation {
    drafts: BTreeMap<(String, Uuid), Draft>,
    #[cfg(target_os = "macos")]
    pub(super) openui: super::openui::Replies,
    pub(super) choice_submissions: BTreeMap<String, super::chat_ui::Submission>,
    decisions: BTreeSet<(String, String)>,
    deletions: BTreeMap<(String, Uuid), ChatDeletion>,
    pub(super) child_portraits: BTreeMap<i64, Entity<crate::nori::ChildPortrait>>,
    pub(super) agent_bars: super::subagents::AgentBars,
    activity_expanded: BTreeMap<(i64, bool), bool>,
    tool_history: BTreeSet<i64>,
    show_events: bool,
    event_detail: Option<(i64, u64)>,
    tool_detail: Option<(i64, u64)>,
    loaded: bool,
    live_reply: Option<(i64, wakefold_chat_ui::ReplyDraft)>,
    accepted_previews: BTreeSet<String>,
    /// When each turn, reply and file first appeared, so arrivals animate
    /// once instead of every time they scroll back into view.
    revealed: std::cell::RefCell<BTreeMap<String, std::time::Instant>>,
    pub(super) transcript: super::transcript::Transcript,
}
/// Turns and the composer share a readable line length on wide windows.
const CHAT_WIDTH: f32 = 760.;
const TRASH_LID_DURATION: Duration = Duration::from_millis(240);
const DELETED_ROW_DURATION: Duration = Duration::from_millis(180);

enum DeletionPhase {
    Confirming,
    Deleting {
        lid_started: Instant,
    },
    Exiting {
        lid_started: Instant,
        collapse_at: Instant,
    },
}

struct ChatDeletion {
    saved: SavedChat,
    index: usize,
    sidebar_selected: bool,
    phase: DeletionPhase,
}

pub(super) struct ChatDeletionFrame {
    pub lid: f32,
    pub remaining: f32,
    pub sidebar_selected: bool,
}

fn copy_message(id: String, title: &'static str, message: &str) -> Div {
    use gpui::component::{Sizable, clipboard::Clipboard};
    let button = Clipboard::new(gpui::SharedString::from(id.clone()))
        .small()
        .accessibility_label(title)
        .tooltip(title)
        .value(message.to_owned());
    row().debug_selector(move || id.clone()).child(button)
}

fn reply_actions(run: &Run, outcome: &str, colors: crate::theme::Palette) -> Div {
    row()
        .gap_2()
        .child(copy_message(
            format!("copy-reply-{}", run.run_id),
            "Copy reply",
            outcome,
        ))
        .when_some(
            run.model.as_deref().filter(|_| run.status == "completed"),
            |row, model| {
                row.child(chat_label(
                    "reply-model",
                    models::model_label(model),
                    text::CAPTION,
                    colors.muted,
                ))
            },
        )
}

pub(super) fn follow_if_near_bottom(scroll: &gpui::ScrollHandle) {
    if scroll.max_offset().y + scroll.offset().y < px(100.) {
        scroll.scroll_to_bottom();
    }
}

impl Conversation {
    pub(super) fn review(&self, key: Option<(String, Uuid)>) -> Option<&review::Review> {
        self.drafts.get(&key?)?.review.as_ref()
    }

    pub(super) fn draft_mut(&mut self, key: Option<(String, Uuid)>) -> Option<&mut Draft> {
        self.drafts.get_mut(&key?)
    }

    pub(super) fn review_mut(
        &mut self,
        key: Option<(String, Uuid)>,
    ) -> Option<&mut review::Review> {
        self.draft_mut(key)?.review.as_mut()
    }

    pub(super) fn follow_if_near_bottom(&self) {
        self.transcript.follow_if_near_bottom();
    }

    pub(super) fn reset_view(&mut self) {
        self.choice_submissions.clear();
        #[cfg(target_os = "macos")]
        self.openui.clear();
        self.child_portraits.clear();
        self.agent_bars = Default::default();
        self.activity_expanded.clear();
        self.tool_history.clear();
        self.show_events = false;
        self.event_detail = None;
        self.tool_detail = None;
        self.loaded = false;
        self.live_reply = None;
        self.accepted_previews.clear();
        self.revealed.get_mut().clear();
        self.transcript = Default::default();
    }

    /// Whether the open chat's first snapshot has arrived.
    pub(super) fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Whether `key` appeared recently enough to still be popping in.
    pub(super) fn arriving(&self, key: String) -> bool {
        let now = std::time::Instant::now();
        let mut revealed = self.revealed.borrow_mut();
        now.duration_since(*revealed.entry(key).or_insert(now)) < ARRIVAL
    }

    /// Start `key`'s opening animation, as when a disclosure is clicked open.
    fn open(&mut self, key: String) {
        self.revealed
            .get_mut()
            .insert(key, std::time::Instant::now());
    }

    /// Whether `key` was opened recently enough to still be sliding in.
    /// Unlike [`Self::arriving`], content that was open from the start never
    /// counts.
    pub(super) fn just_opened(&self, key: &str) -> bool {
        self.revealed
            .borrow()
            .get(key)
            .is_some_and(|at| at.elapsed() < ARRIVAL)
    }

    /// Mark content that was already there when the chat opened as settled.
    fn settle(&mut self, keys: impl IntoIterator<Item = String>) {
        let long_ago = std::time::Instant::now()
            .checked_sub(ARRIVAL * 2)
            .unwrap_or_else(std::time::Instant::now);
        let revealed = self.revealed.get_mut();
        for key in keys {
            revealed.entry(key).or_insert(long_ago);
        }
    }

    pub(super) fn set_live_reply(
        &mut self,
        run: i64,
        draft: Option<wakefold_chat_ui::ReplyDraft>,
    ) -> bool {
        let reply = draft.map(|draft| (run, draft));
        if reply == self.live_reply
            || (reply.is_none()
                && self
                    .live_reply
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != run))
        {
            return false;
        }
        if reply.is_some() {
            self.settle([format!("reply-{run}")]);
        }
        self.live_reply = reply;
        self.accepted_previews.clear();
        true
    }

    pub(super) fn prune_live_reply(&mut self, runs: &[Run]) {
        let Some((id, draft)) = &mut self.live_reply else {
            return;
        };
        let id = *id;
        let Some(run) = runs
            .iter()
            .find(|run| run.run_id == id && run.status == "runnable")
        else {
            self.set_live_reply(id, None);
            return;
        };
        if run.latest_event == "model_call_requested"
            && run.latest_sequence != draft.request_sequence
        {
            self.set_live_reply(id, None);
            return;
        }
        // A snapshot can pass the model completion while its WebSocket event is
        // still queued. Keep card previews until their individual calls resolve.
        if run.latest_sequence > draft.request_sequence {
            draft.commentary.clear();
            if run.latest_event != "model_call_completed" {
                draft.text.clear();
            }
        }
        draft.openui.retain(|preview| {
            !self.accepted_previews.contains(&preview.call_id)
                || !run.ui_blocks.iter().any(|block| {
                    matches!(block,
                    wakefold_chat_ui::Block::OpenUi { reply } if reply.id == preview.id)
                })
        });
    }

    pub(super) fn reply_event(&mut self, event: &crate::connection::Event) {
        let Some((id, draft)) = &mut self.live_reply else {
            return;
        };
        if *id != event.run_id || event.sequence <= draft.request_sequence {
            return;
        }
        let data = &event.event.data;
        match event.event.kind.as_str() {
            "model_call_requested" => {
                self.set_live_reply(event.run_id, None);
            }
            "model_call_completed" => {
                if let Some(final_text) = data
                    .pointer("/response/Final")
                    .and_then(serde_json::Value::as_str)
                {
                    draft.text = final_text.to_owned();
                } else {
                    draft.text.clear();
                }
                draft.commentary.clear();
                let calls = data
                    .pointer("/response/ToolCalls/calls")
                    .and_then(serde_json::Value::as_array);
                draft.openui.retain(|preview| {
                    calls
                        .is_some_and(|calls| calls.iter().any(|call| call["id"] == preview.call_id))
                });
            }
            "tool_call_completed" | "tool_call_rejected" => {
                if let Some(call_id) = data["call_id"].as_str() {
                    if data["value"]["kind"] == "ui_openui" {
                        self.accepted_previews.insert(call_id.to_owned());
                    } else {
                        draft.openui.retain(|preview| preview.call_id != call_id);
                    }
                }
            }
            "wait_started" | "run_finished" | "run_stopped" | "run_failed" => {
                self.set_live_reply(event.run_id, None);
            }
            _ => {}
        }
    }

    fn live_reply(&self, run: &Run) -> Option<&wakefold_chat_ui::ReplyDraft> {
        self.live_reply
            .as_ref()
            .filter(|(id, _)| *id == run.run_id && run.status == "runnable")
            .map(|(_, draft)| draft)
    }
}

/// The arrival key for an approval card, so it shakes once when it appears.
fn approval_key(approval: &Approval) -> Option<String> {
    Some(format!("approval-{}", approval.wait["id"].as_str()?))
}

/// How long new content keeps its entrance if it remounts mid-animation.
const ARRIVAL: std::time::Duration = std::time::Duration::from_millis(1500);

impl Servers {
    pub(super) fn draft_key(&self) -> Option<(String, Uuid)> {
        Some((self.active.url.clone(), self.chat?))
    }
    pub(super) fn current_draft(&self) -> Option<&Draft> {
        self.conversation.drafts.get(&self.draft_key()?)
    }

    pub(super) fn reset_chat_view(&mut self, next: Option<Uuid>, cx: &App) {
        // The outgoing draft still belongs to the previous server and chat here.
        if let Some(key) = self.draft_key()
            && let Some(draft) = self.conversation.drafts.get_mut(&key)
        {
            draft.review = draft.review.take().and_then(review::Review::leave_chat);
            if draft.is_idle_and_empty(cx)
                && self.pending_request(&key.0, key.1).is_none()
                && !self.busy()
            {
                self.conversation.drafts.remove(&key);
            }
        }
        self.chat = next;
        self.run = None;
        self.runs.clear();
        self.events.clear();
        self.welcomed = None;
        self.busy_seen = None;
        self.conversation.reset_view();
        self.dock.clear();
        self.dashboard.reset();
        self.artifacts = Default::default();
        self.google_docs = Default::default();
    }

    pub(super) fn ensure_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.draft_key() {
            self.conversation
                .drafts
                .entry(key.clone())
                .or_insert_with(|| {
                    let input = cx.new(TextInput::new);
                    cx.observe(&input, move |s, _, cx| {
                        if s.draft_key().as_ref() == Some(&key)
                            && s.active_root().is_some_and(|run| run.status == "paused")
                        {
                            cx.notify();
                        }
                    })
                    .detach();
                    Draft {
                        files: Vec::new(),
                        selecting_files: false,
                        transfer: None,
                        input,
                        review: None,
                        sending: false,
                        changing_pause: None,
                        error: None,
                    }
                });
        }
    }
    pub(super) fn remember_chat(&mut self, child: Option<i64>) {
        let Some(chat_id) = self.chat else { return };
        let location = ChatLocation {
            chat_id,
            inspected_child: child,
        };
        if self.profiles.locations.get(&self.active.url) == Some(&location) {
            return;
        }
        let mut next = self.profiles.clone();
        next.locations.insert(self.active.url.clone(), location);
        if let Err(e) = self.save_profiles(next) {
            self.config_error = Some(e.to_string());
        }
    }
    pub(super) fn follow_run(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        if self.run != id {
            self.run = id;
            self.events.clear();
            self.conversation.show_events = false;
            self.watch(cx);
            cx.notify();
        }
    }

    fn is_child_run(&self, id: i64) -> bool {
        self.runs
            .iter()
            .any(|r| r.run_id == id && r.parent_agent_id.is_some())
    }

    pub(super) fn inspected_run(&self) -> Option<i64> {
        if self.conversation.show_events
            && let Some(id) = self.run
            && self.runs.iter().any(|r| r.run_id == id)
        {
            return Some(id);
        }
        match self.dock.active {
            Some(Panel::Child(id)) if self.is_child_run(id) => Some(id),
            _ => None,
        }
    }

    fn follow_conversation(&mut self, cx: &mut Context<Self>) {
        let target = self.inspected_run().or_else(|| self.latest_root());
        self.follow_run(target, cx);
    }

    pub(super) fn latest_root(&self) -> Option<i64> {
        self.runs
            .iter()
            .rev()
            .find(|r| r.parent_agent_id.is_none())
            .map(|r| r.run_id)
    }
    pub(super) fn sync_conversation(&mut self, cx: &mut Context<Self>) {
        let Some((server, chat)) = self.draft_key() else {
            return;
        };
        self.ensure_draft(cx);
        let opening = !self.conversation.loaded;
        if opening {
            self.conversation.transcript.follow_latest();
            let keys = self
                .runs
                .iter()
                .flat_map(|r| {
                    let reply = r.outcome.is_some().then(|| format!("reply-{}", r.run_id));
                    std::iter::once(format!("turn-{}", r.run_id)).chain(reply)
                })
                .chain(
                    self.artifacts
                        .revisions
                        .iter()
                        .map(|f| format!("file-{}-{}", f.artifact_id, f.revision)),
                )
                .chain(self.approvals.iter().filter_map(approval_key))
                .collect::<Vec<_>>();
            self.conversation.settle(keys);
            #[cfg(target_os = "macos")]
            self.conversation.settle(self.runs.iter().flat_map(|run| {
                run.ui_blocks.iter().filter_map(move |block| {
                    let wakefold_chat_ui::Block::OpenUi { reply } = block else {
                        return None;
                    };
                    Some(super::openui::arrival_key(run.run_id, &reply.id))
                })
            }));
        }
        self.conversation.loaded = true;
        self.confirm_submission(&server, chat, cx);
        // Restore a saved panel once. From then on the visible UI owns the selection.
        if opening
            && let Some(location) = self.profiles.locations.get(&server)
            && location.chat_id == chat
            && let Some(child) = location.inspected_child
            && self.is_child_run(child)
        {
            self.open_panel(Panel::Child(child), cx);
        } else {
            self.follow_conversation(cx);
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.active_root().is_some()
    }

    fn active_root(&self) -> Option<&Run> {
        let root = self
            .chats
            .iter()
            .find(|c| Some(c.chat_id) == self.chat)
            .map(|c| c.root_agent_id)
            .or_else(|| {
                self.runs
                    .iter()
                    .rev()
                    .find(|r| r.parent_agent_id.is_none())
                    .map(|r| r.agent_id)
            });
        self.runs
            .iter()
            .rfind(|r| Some(r.agent_id) == root && !r.finished())
    }
    fn composer_ready(&self) -> bool {
        self.form.is_none()
            && matches!(self.status, Status::Connected)
            && self.conversation.loaded
            && self
                .current_draft()
                .is_some_and(|d| !d.sending && d.changing_pause.is_none())
    }
    pub(super) fn can_send(&self) -> bool {
        self.composer_ready() && self.active_root().is_none_or(|run| run.status == "paused")
    }
    fn can_send_message(&self) -> bool {
        self.can_send()
            && self.current_draft().is_some_and(|d| {
                !d.selecting_files
                    && (!d.files.is_empty() || self.pending_kind() != Some(SendKind::Attachments))
            })
            && !self.reviewing_submission()
            && self.pending_kind() != Some(SendKind::Review)
    }
    pub(super) fn send_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.can_send() {
            return;
        }
        let pending = self.pending_kind();
        let Some(draft) = self.conversation.draft_mut(self.draft_key()) else {
            return;
        };
        if draft.selecting_files
            || (pending == Some(SendKind::Attachments) && draft.files.is_empty())
        {
            return;
        }
        let prompt = draft.input.read(cx).text().trim().to_string();
        if prompt.is_empty() && !draft.files.is_empty() {
            draft.error = Some("Add a message to send the selected files.".into());
            cx.notify();
            return;
        }
        if prompt.is_empty()
            && let Some(run) = self.active_root().filter(|r| r.status == "paused")
        {
            self.set_paused(run.run_id, false, cx);
        } else if self.can_send_message() {
            self.submit_prompt(SendKind::Message, prompt, cx);
        }
    }
    #[cfg(target_os = "macos")]
    pub(super) fn send_openui_followup(
        &mut self,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_visible() {
            return;
        }
        let Some(draft) = self.current_draft() else {
            return;
        };
        let send = self.can_send_message()
            && self.active_root().is_none()
            && draft.files.is_empty()
            && draft.input.read(cx).text().is_empty();
        draft
            .input
            .update(cx, |input, cx| input.append_reference(message, window, cx));
        if send {
            self.send_prompt(cx);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn compose_openui_question(
        &mut self,
        question: &str,
        details: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_visible() {
            return;
        }
        let Some(draft) = self.current_draft() else {
            return;
        };
        draft.input.update(cx, |input, cx| {
            let text = if input.text().trim().is_empty() {
                format!("{question}\n\n{details}")
            } else {
                details.to_owned()
            };
            input.append_reference(&text, window, cx);
        });
    }

    fn set_paused(&mut self, run_id: i64, paused: bool, cx: &mut Context<Self>) {
        if !self.composer_ready()
            || !self.active_root().is_some_and(|r| {
                r.run_id == run_id && r.can_pause && (r.status == "paused") != paused
            })
        {
            return;
        }
        let Some(key) = self.draft_key() else { return };
        let Some(client) = self.client.clone() else {
            return;
        };
        let draft = self
            .conversation
            .drafts
            .get_mut(&key)
            .expect("selected draft");
        draft.changing_pause = Some(paused);
        draft.error = None;
        let chat = key.1;
        let post = self
            .runtime
            .spawn(async move { client.set_paused(chat, run_id, paused).await });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = view.update(cx, |s, cx| {
                if let Some(draft) = s.conversation.drafts.get_mut(&key) {
                    draft.changing_pause = None;
                    draft.error = result.err().map(|e| format!("{e:#}"));
                }
                if s.draft_key().as_ref() == Some(&key) {
                    s.watch(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn decide(&mut self, id: String, approved: bool, cx: &mut Context<Self>) {
        let Some(key) = self.draft_key() else { return };
        let Some(client) = self.client.clone() else {
            return;
        };
        if !matches!(self.status, Status::Connected)
            || !self.approvals.iter().any(|a| {
                a.wait["id"].as_str() == Some(&id)
                    && self
                        .runs
                        .iter()
                        .any(|r| r.agent_id == a.agent_id && r.status == "waiting")
            })
        {
            return;
        }
        let decision = (key.0.clone(), id.clone());
        if !self.conversation.decisions.insert(decision.clone()) {
            return;
        }
        let post = self
            .runtime
            .spawn(async move { client.decide_approval(&id, approved).await });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                s.conversation.decisions.remove(&decision);
                if let Err(e) = &result
                    && let Some(draft) = s.conversation.drafts.get_mut(&key)
                {
                    draft.error = Some(format!("{e:#}"));
                }
                if s.draft_key().as_ref() == Some(&key) {
                    if result.is_ok() {
                        s.approvals
                            .retain(|a| a.wait["id"].as_str() != Some(&decision.1));
                    }
                    s.watch(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn can_delete_chat(&self, chat: Uuid) -> bool {
        matches!(self.status, Status::Connected)
            && self.client.is_some()
            && !self.chat_deleting(chat)
    }

    pub(super) fn chat_deleting(&self, chat: Uuid) -> bool {
        self.conversation
            .deletions
            .contains_key(&(self.active.url.clone(), chat))
    }

    pub(super) fn chats_with_deletions(&self, cx: &App) -> Vec<&SavedChat> {
        let mut chats: Vec<_> = self.chats.iter().collect();
        if cx.reduce_motion() {
            return chats;
        }
        let mut deletions: Vec<_> = self
            .conversation
            .deletions
            .iter()
            .filter(|((server, _), _)| server == &self.active.url)
            .map(|(_, deletion)| deletion)
            .filter(|deletion| {
                !matches!(deletion.phase, DeletionPhase::Confirming)
                    && !self
                        .chats
                        .iter()
                        .any(|saved| saved.chat_id == deletion.saved.chat_id)
            })
            .collect();
        deletions.sort_by_key(|deletion| deletion.index);
        for deletion in deletions {
            chats.insert(deletion.index.min(chats.len()), &deletion.saved);
        }
        chats
    }

    pub(super) fn chat_deletion_frame(
        &self,
        chat: Uuid,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<ChatDeletionFrame> {
        let deletion = self
            .conversation
            .deletions
            .get(&(self.active.url.clone(), chat))?;
        let mut frame = ChatDeletionFrame {
            lid: 0.,
            remaining: 1.,
            sidebar_selected: deletion.sidebar_selected,
        };
        if cx.reduce_motion() {
            return Some(frame);
        }
        let now = cx.background_executor().now();
        let (lid_started, collapse_at) = match deletion.phase {
            DeletionPhase::Confirming => return Some(frame),
            DeletionPhase::Deleting { lid_started } => (lid_started, None),
            DeletionPhase::Exiting {
                lid_started,
                collapse_at,
            } => (lid_started, Some(collapse_at)),
        };
        let lid_progress = (now - lid_started).as_secs_f32() / TRASH_LID_DURATION.as_secs_f32();
        if lid_progress < 1. {
            // Ease the lid upward, pause briefly, then accelerate into the close.
            let lift = (lid_progress / 0.4).min(1.);
            let close = ((lid_progress - 0.55) / 0.45).max(0.);
            frame.lid = (1. - (1. - lift).powi(3)) * (1. - close.powi(2));
        }
        let mut animating = lid_progress < 1.;
        if let Some(collapse_at) = collapse_at {
            let progress = now.saturating_duration_since(collapse_at).as_secs_f32()
                / DELETED_ROW_DURATION.as_secs_f32();
            frame.remaining = (1. - progress.min(1.)).powi(2);
            animating |= progress < 1.;
        }
        if animating {
            let entity = cx.entity_id();
            window.on_next_frame(move |_, cx| cx.notify(entity));
        }
        Some(frame)
    }

    pub(super) fn confirm_chat_deletion(
        &mut self,
        chat: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, saved)) = self
            .chats
            .iter()
            .enumerate()
            .find(|(_, saved)| saved.chat_id == chat)
        else {
            return;
        };
        let Some(client) = self.client.clone().filter(|_| self.can_delete_chat(chat)) else {
            return;
        };
        let title = saved.title.as_deref().unwrap_or("Empty chat");
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Delete “{title}”?"),
            Some("This permanently deletes the conversation’s saved history. You can still access its files on disk."),
            &[PromptButton::cancel("Cancel"), PromptButton::new("Delete")],
            cx,
        );
        let key = (self.active.url.clone(), chat);
        self.conversation.deletions.insert(
            key.clone(),
            ChatDeletion {
                saved: saved.clone(),
                index,
                sidebar_selected: self.chat_visible() && self.chat == Some(chat),
                phase: DeletionPhase::Confirming,
            },
        );
        self.config_error = None;
        let runtime = self.runtime.handle().clone();
        cx.spawn(async move |view, cx| {
            let result = if answer.await == Ok(1) {
                let _ = view.update(cx, |s, cx| s.begin_chat_deletion(&key, cx));
                Some(
                    runtime
                        .spawn(async move { client.delete_chat(chat).await })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result),
                )
            } else {
                None
            };
            let _ = view.update(cx, |s, cx| {
                s.finish_chat_deletion_request(&key, result, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn begin_chat_deletion(&mut self, key: &(String, Uuid), cx: &mut Context<Self>) {
        if let Some(deletion) = self.conversation.deletions.get_mut(key) {
            deletion.phase = DeletionPhase::Deleting {
                lid_started: cx.background_executor().now(),
            };
            cx.notify();
        }
    }

    fn finish_chat_deletion_request(
        &mut self,
        key: &(String, Uuid),
        result: Option<Result<()>>,
        cx: &mut Context<Self>,
    ) {
        if !self.conversation.deletions.contains_key(key) {
            return;
        }
        if result.as_ref().is_some_and(Result::is_ok) {
            self.chat_deleted(&key.0, key.1, cx);
        } else if self
            .conversation
            .deletions
            .get(key)
            .is_some_and(|deletion| !matches!(deletion.phase, DeletionPhase::Exiting { .. }))
        {
            self.conversation.deletions.remove(key);
            if self.active.url == key.0
                && let Some(Err(error)) = result
            {
                self.config_error = Some(format!("Could not delete conversation. {error:#}"));
            }
        }
        cx.notify();
    }

    pub(super) fn chat_deleted(&mut self, server: &str, chat: Uuid, cx: &mut Context<Self>) {
        let key = (server.to_owned(), chat);
        if let Some(deletion) = self.conversation.deletions.get_mut(&key) {
            match deletion.phase {
                DeletionPhase::Exiting { .. } => return,
                DeletionPhase::Deleting { lid_started } if !cx.reduce_motion() => {
                    let now = cx.background_executor().now();
                    let collapse_at = now.max(lid_started + TRASH_LID_DURATION);
                    deletion.phase = DeletionPhase::Exiting {
                        lid_started,
                        collapse_at,
                    };
                    let timer = cx
                        .background_executor()
                        .timer(collapse_at - now + DELETED_ROW_DURATION);
                    let key = key.clone();
                    cx.spawn(async move |view, cx| {
                        timer.await;
                        let _ = view.update(cx, |s, cx| {
                            s.conversation.deletions.remove(&key);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                _ => {
                    self.conversation.deletions.remove(&key);
                }
            }
        }
        self.remove_deleted_chat(server, chat, cx);
        cx.notify();
    }

    fn remove_deleted_chat(&mut self, server: &str, chat: Uuid, cx: &mut Context<Self>) {
        self.conversation.drafts.remove(&(server.to_owned(), chat));
        let profiles = &mut self.profiles;
        let mut changed = profiles
            .locations
            .get(server)
            .is_some_and(|l| l.chat_id == chat);
        if changed {
            profiles.locations.remove(server);
        }
        if let Some(models) = profiles.chat_models.get_mut(server) {
            changed |= models.remove(&chat).is_some();
            if models.is_empty() {
                profiles.chat_models.remove(server);
            }
        }
        changed |= profiles.remove_pending_request(server, chat);
        changed |= profiles.remove_chat_reply_choices(server, chat);
        if changed {
            self.persist_current_profiles();
        }
        if self.active.url == server {
            self.chats.retain(|saved| saved.chat_id != chat);
            if self.chat == Some(chat) {
                let history = self.history.take();
                self.select_chat(Uuid::new_v4(), cx);
                self.history = history;
            } else {
                self.watch(cx);
            }
        }
    }

    fn approval_card(&self, approval: &Approval, run: &Run, cx: &mut Context<Self>) -> Option<Div> {
        let colors = crate::theme::palette(cx);
        let id = approval.wait["id"].as_str()?;
        let tool = &approval.wait["on"]["ToolApproval"];
        let name = tool["tool_name"].as_str()?;
        let arguments = tool.get("arguments")?;
        let (heading, args, accept) = match self.schedule_approval(name, arguments) {
            Some(preview) => preview,
            None if name == "project.update" => {
                let project = self
                    .chat_project()
                    .map_or("Current project", |p| p.name.as_str());
                let key = arguments["key"].as_str()?;
                let forget = arguments["action"] == "forget";
                let button = if forget { "Forget fact" } else { "Save fact" };
                let detail = if forget {
                    "Remove this fact from future project context. Earlier conversations and reports will remain.".to_string()
                } else {
                    format!(
                        "Save for all chats and reports in this project.\n\n{}",
                        arguments["value"].as_str()?
                    )
                };
                (
                    format!("{button}  ·  {key}"),
                    format!("{}  ·  {project}\n{detail}", self.active.name),
                    button,
                )
            }
            None if matches!(name, "dashboard.create" | "dashboard.schedule") => {
                let create = name == "dashboard.create";
                let (effect, button) = if create {
                    ("Read this source and save the query, Python script, view and snapshots on Home.".to_owned(), "Create dashboard")
                } else {
                    (
                        "Change automatic refreshes for this saved dashboard.".to_owned(),
                        "Apply schedule change",
                    )
                };
                let timing = if create {
                    &arguments["timing"]
                } else {
                    &arguments["change"]["timing"]
                };
                let detail = if let Ok(timing) =
                    serde_json::from_value::<wakefold_chat_ui::live::Timing>(timing.clone())
                {
                    format!(
                        "Automatic refresh · {}\nThe daemon will repeat the saved read and Python script while the app is closed.",
                        timing.label()
                    )
                } else if create {
                    "Manual refresh only".into()
                } else {
                    match arguments["change"]["action"].as_str() {
                        Some("pause") => "Pause automatic refreshes.",
                        Some("resume") => "Resume automatic refreshes and skip paused runs.",
                        Some("remove") => {
                            "Remove the schedule and keep the dashboard and snapshots."
                        }
                        _ => "Review the requested schedule below.",
                    }
                    .into()
                };
                (
                    effect,
                    format!(
                        "{}  ·  {}\n{}\n\n{}",
                        self.active.name,
                        self.active.url,
                        detail,
                        serde_json::to_string_pretty(arguments).ok()?
                    ),
                    button,
                )
            }
            None if name == "dashboard.alert" => (
                "Change dashboard alerts".into(),
                format!(
                    "{} · {}\nAlerts appear in the Inbox when a successful refresh crosses the threshold.\n\n{}",
                    self.active.name,
                    self.active.url,
                    serde_json::to_string_pretty(arguments).ok()?
                ),
                "Apply alert change",
            ),
            None if name == "dashboard.refresh" => (
                "Refresh a live dashboard".to_owned(),
                format!(
                    "Run the saved query and Python script once on {}. Keep earlier snapshots.\n\n{}",
                    self.active.name,
                    serde_json::to_string_pretty(arguments).ok()?
                ),
                "Refresh now",
            ),
            None => (
                name.to_owned(),
                serde_json::to_string_pretty(arguments).ok()?,
                "Approve once",
            ),
        };
        let requester = if run.parent_agent_id.is_some() {
            self.child_name(run)
        } else {
            "Nori".into()
        };
        let pending = self
            .conversation
            .decisions
            .contains(&(self.active.url.clone(), id.to_string()));
        let mut card = column()
            .p_3()
            .gap_2()
            .border_1()
            .border_color(rgb(colors.warning_border))
            .rounded_lg()
            .bg(rgb(colors.warning_surface))
            .child(
                row()
                    .gap_2()
                    .child(Icon::Gate.draw(16., colors.warning))
                    .child(chat_heading(
                        format!("approval-requester-{id}"),
                        colors,
                        format!("{requester} requests approval"),
                        text::BODY,
                    )),
            )
            .child(chat_heading(
                format!("approval-name-{id}"),
                colors,
                heading,
                text::UI,
            ))
            .child(chat_label(
                format!("approval-args-{id}"),
                args,
                text::UI,
                colors.text,
            ));
        if pending {
            card = card.child(chat_label(
                format!("decision-{id}"),
                "Sending decision…",
                text::SMALL,
                colors.muted,
            ));
        } else if matches!(self.status, Status::Connected) {
            let mut buttons = row().gap_2();
            for (approved, text) in [(true, accept), (false, "Decline")] {
                let id = id.to_string();
                buttons = buttons.child(
                    hit(format!(
                        "{}-{id}",
                        if approved { "approve" } else { "decline" }
                    ))
                    .px_3()
                    .py_1()
                    .bg(rgb(if approved {
                        colors.accent
                    } else {
                        colors.surface
                    }))
                    .child(chat_label(
                        "decision",
                        text,
                        text::UI,
                        if approved {
                            colors.on_accent
                        } else {
                            colors.text
                        },
                    ))
                    .on_click(unless_selecting(
                        cx.listener(move |s, _, _, cx| s.decide(id.clone(), approved, cx)),
                    )),
                );
            }
            card = card.child(buttons);
        }
        Some(card)
    }
    fn events_open(&self, run: i64) -> bool {
        self.run == Some(run) && self.conversation.show_events
    }
    fn toggle_events(&mut self, run: i64, cx: &mut Context<Self>) {
        if self.events_open(run) {
            self.conversation.show_events = false;
            self.follow_conversation(cx);
        } else {
            self.follow_run(Some(run), cx);
            self.conversation.show_events = true;
            self.conversation.open(format!("events-{run}"));
        }
        cx.notify();
    }
    fn event_entries(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut entries = column()
            .flex_none()
            .p_2()
            .gap_1()
            .rounded_md()
            .bg(rgb(colors.sidebar));
        for (event, entry) in events::rows(&self.events) {
            let key = (event.run_id, event.sequence);
            let expanded = self.conversation.event_detail == Some(key);
            let title = gpui::SharedString::from(entry.title);
            let line = row()
                .min_w_0()
                .gap_2()
                .child(
                    chat_label(
                        ("event-number", event.sequence),
                        event.sequence.to_string(),
                        text::SMALL,
                        colors.secondary,
                    )
                    .flex_none(),
                )
                .child(
                    chat_label(
                        ("event-title", event.sequence),
                        title.clone(),
                        text::SMALL,
                        colors.text,
                    )
                    .min_w_0()
                    .flex_1(),
                );
            if let Some((name, value)) = entry.detail {
                let toggle = hit(format!("event-detail-{}-{}", key.0, key.1))
                    .role(gpui::Role::Button)
                    .aria_label(format!("{title}, {name}"))
                    .aria_expanded(expanded)
                    .w_full()
                    .gap_1()
                    .py_1()
                    .hover(move |row| row.bg(rgb(colors.tint)))
                    .child(line.flex_1())
                    .child(if expanded { Icon::Down } else { Icon::Right }.draw(12., colors.muted))
                    .on_click(unless_selecting(cx.listener(move |s, _, _, cx| {
                        s.conversation.event_detail = (!expanded).then_some(key);
                        cx.notify();
                    })));
                entries = entries.child(toggle);
                if expanded {
                    let data = &event.event.data;
                    let call_id = data
                        .pointer("/call/id")
                        .or_else(|| data.get("call_id"))
                        .and_then(|id| id.as_str());
                    entries = entries.child(
                        column()
                            .pl_4()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .child(chat_heading(
                                        "event-detail-name",
                                        colors,
                                        name,
                                        text::SMALL,
                                    ))
                                    .when_some(call_id, |row, id| {
                                        row.child(
                                            chat_label(
                                                "event-call-id",
                                                id.to_owned(),
                                                text::CAPTION,
                                                colors.secondary,
                                            )
                                            .truncate(),
                                        )
                                    }),
                            )
                            .child(
                                chat_code("event-content", events::detail_text(value), colors.text)
                                    .id(format!("event-content-{}-{}", key.0, key.1))
                                    .max_h(px(240.))
                                    .overflow_y_scroll()
                                    .debug_selector(move || {
                                        format!("event-payload-{}-{}", key.0, key.1)
                                    }),
                            ),
                    );
                }
            } else {
                entries = entries.child(line.py_1());
            }
        }
        entries
    }
    fn event_list(&self, run: i64, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let active = self.events_open(run);
        let list = column().gap_1().child(
            hit(format!("events-{run}"))
                .role(gpui::Role::Button)
                .aria_label("Run events")
                .aria_expanded(active)
                .py_1()
                .gap_2()
                .child(crate::motion::chevron(
                    active,
                    format!("events-turn-{run}"),
                    12.,
                    colors.muted,
                ))
                .child(chat_label(
                    "event-list-title",
                    "Run events",
                    text::SMALL,
                    colors.muted,
                ))
                .on_click(unless_selecting(
                    cx.listener(move |s, _, _, cx| s.toggle_events(run, cx)),
                )),
        );
        list.when(active, |list| list.child(self.disclosed_events(run, cx)))
    }
    /// The run's events, sliding open when the user just opened them.
    fn disclosed_events(&self, run: i64, cx: &mut Context<Self>) -> impl IntoElement {
        let key = format!("events-{run}");
        crate::motion::slide_open(
            self.event_entries(cx),
            format!("{key}-slide"),
            self.conversation.just_opened(&key),
        )
    }
    fn reply_blocks(
        &self,
        mut body: Div,
        run: &Run,
        placements: &[CardPlacement],
        cx: &mut Context<Self>,
    ) -> Div {
        let previews = self
            .conversation
            .live_reply(run)
            .map(|draft| draft.openui.as_slice())
            .unwrap_or_default();
        let placed = |id: &str| placements.iter().any(|placement| placement.id == id);
        for block in &run.ui_blocks {
            if let Block::OpenUi { reply } = block {
                if placed(&reply.id) {
                    continue;
                }
                if let Some(preview) = previews.iter().rfind(|preview| preview.id == reply.id) {
                    body = body.child(self.inline_openui_preview(run.run_id, preview, cx));
                    continue;
                }
            }
            body = body.child(self.inline_block(run, block, cx));
        }
        for (index, preview) in previews.iter().enumerate() {
            if !placed(&preview.id)
                && !previews[index + 1..]
                    .iter()
                    .any(|newer| newer.id == preview.id)
                && !run
                    .ui_blocks
                    .iter()
                    .any(|block| matches!(block, Block::OpenUi { reply } if reply.id == preview.id))
            {
                body = body.child(self.inline_openui_preview(run.run_id, preview, cx));
            }
        }
        body
    }

    fn reply_content(
        &self,
        root: &Run,
        source: &str,
        placements: &[CardPlacement],
        cx: &mut Context<Self>,
    ) -> Div {
        let id = root.run_id;
        let colors = crate::theme::palette(cx);
        let view = cx.weak_entity();
        let chat = self.chat;
        let streaming = root.outcome.is_none();
        let prose = |key, text: &str| {
            let view = view.clone();
            crate::markdown::reply_markdown(
                colors,
                key,
                text,
                streaming,
                move |artifact_id, app| {
                    let _ = view.update(app, |server, cx| {
                        if server.chat == chat {
                            server.open_artifact_link(artifact_id, id, cx);
                        }
                    });
                },
            )
        };
        if placements.is_empty() {
            return prose(format!("reply-{id}"), source);
        }

        let mut reply = column()
            .gap_3()
            .debug_selector(move || format!("reply-{id}"));
        let mut seen = BTreeSet::new();
        let mut offset = 0;
        for (index, placement) in placements.iter().enumerate() {
            let preceding = &source[offset..placement.range.start];
            if !preceding.trim().is_empty() {
                reply = reply.child(prose(format!("reply-{id}-part-{index}"), preceding));
            }
            offset = placement.range.end;
            if !seen.insert(&placement.id) {
                continue;
            }
            if let Some(preview) = self.conversation.live_reply(root).and_then(|draft| {
                draft
                    .openui
                    .iter()
                    .rfind(|preview| preview.id == placement.id)
            }) {
                reply = reply.child(self.inline_openui_preview(id, preview, cx));
            } else if let Some(block) = root
                .ui_blocks
                .iter()
                .find(|block| matches!(block, Block::OpenUi { reply } if reply.id == placement.id))
            {
                reply = reply.child(self.inline_block(root, block, cx));
            } else if streaming {
                reply = reply.child(chat_label(
                    ("building", index),
                    "Building reply…",
                    text::UI,
                    colors.muted,
                ));
            } else {
                reply = reply.child(prose(
                    format!("reply-{id}-link-{index}"),
                    &source[placement.range.clone()],
                ));
            }
        }
        let still_to_show = &source[offset..];
        reply.when(!still_to_show.trim().is_empty(), |reply| {
            reply.child(prose(
                format!("reply-{id}-part-{}", placements.len()),
                still_to_show,
            ))
        })
    }

    fn turn(
        &self,
        root: &Run,
        children: &[&Run],
        latest: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        #[cfg(test)]
        TURNS_RENDERED.with(|count| count.set(count.get() + 1));
        let id = root.run_id;
        let live = self.conversation.live_reply(root);
        let key = (id, root.finished());
        let expanded = self
            .conversation
            .activity_expanded
            .get(&key)
            .copied()
            .unwrap_or(false);
        let phase = self.phase(root);
        let steps = root
            .activity
            .iter()
            .filter(|item| {
                item.tool.is_some() || item.text.as_ref().is_some_and(|s| !s.trim().is_empty())
            })
            .count();
        let summary = match steps {
            0 => "Activity".to_owned(),
            1 => "1 step".to_owned(),
            n => format!("{n} steps"),
        };
        let disclosure = hit(format!("activity-{id}"))
            .role(gpui::Role::Button)
            .aria_label(format!(
                "{} activity, {summary}",
                if expanded { "Hide" } else { "Show" }
            ))
            .flex_none()
            .gap_1()
            .px_1()
            .py_1()
            .hover(move |s| s.bg(rgb(colors.tint)))
            .child(crate::motion::chevron(
                expanded,
                format!("activity-turn-{id}"),
                12.,
                colors.secondary,
            ))
            .child(chat_label("steps", summary, text::SMALL, colors.secondary))
            .on_click(unless_selecting(cx.listener(move |s, _, _, cx| {
                s.conversation.activity_expanded.insert(key, !expanded);
                if !expanded {
                    s.conversation.open(format!("activity-{id}"));
                }
                s.conversation
                    .transcript
                    .invalidate_hidden_turn(&s.runs, id);
                cx.notify();
            })));
        let mut body = column().gap_2().flex_1().min_w_0().child(
            row()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(
                    chat_heading("author", colors, "Nori", text::BODY)
                        .flex_none()
                        .debug_selector(move || format!("author-{id}")),
                )
                .child(
                    phase
                        .status_line(colors, text::SMALL)
                        .debug_selector(move || format!("phase-{id}")),
                )
                .child(div().flex_1())
                .child(disclosure),
        );
        let commentary = live
            .map(|d| d.commentary.as_str())
            .filter(|s| !s.trim().is_empty());
        if expanded {
            let mut timeline = column()
                .gap_2()
                .pl_3()
                .border_l_1()
                .border_color(rgb(colors.border));
            // The live strip stays in one place as the log opens. The timeline
            // keeps a compact link to each finished assignment.
            let archived: Vec<_> = children
                .iter()
                .copied()
                .filter(|child| {
                    child.finished() && !self.conversation.agent_bars.leaving(child.run_id)
                })
                .collect();
            for entry in activity::timeline(root, &archived) {
                timeline = match entry {
                    activity::Entry::Progress(sequence, text) => timeline.child(
                        chat_label(
                            ("progress", sequence),
                            text.to_owned(),
                            text::UI,
                            colors.muted,
                        )
                        .debug_selector(move || format!("activity-progress-{id}-{sequence}")),
                    ),
                    activity::Entry::Children(agents) => timeline
                        .children(agents.into_iter().map(|child| self.agent_result(child, cx))),
                };
            }
            if let Some(commentary) = commentary {
                timeline = timeline.child(chat_label(
                    "commentary",
                    commentary.to_owned(),
                    text::UI,
                    colors.muted,
                ));
            }
            let key = format!("activity-{id}");
            body = body.child(crate::motion::slide_open(
                timeline.child(self.event_list(id, cx)),
                format!("{key}-slide"),
                self.conversation.just_opened(&key),
            ));
        } else if !root.finished() {
            // Decisions and live collaborators must stay reachable with the log closed.
            if let Some(text) = commentary {
                body = body.child(chat_label(
                    "commentary",
                    text.to_owned(),
                    text::UI,
                    colors.muted,
                ));
            } else if matches!(phase, activity::Phase::Thinking | activity::Phase::Tool(_))
                && let Some((sequence, text)) = root.activity.iter().rev().find_map(|item| {
                    Some((
                        item.sequence,
                        item.text.as_deref().filter(|s| !s.trim().is_empty())?,
                    ))
                })
            {
                body = body.child(
                    chat_label(
                        ("progress", sequence),
                        text.to_owned(),
                        text::UI,
                        colors.muted,
                    )
                    .debug_selector(move || format!("activity-progress-{id}-{sequence}")),
                );
            }
        }
        if let Some(bars) = self.agent_strip(root, children, cx) {
            body = body.child(bars);
        }
        let draft_text = live
            .map(|draft| draft.text.as_str())
            .filter(|text| !text.trim().is_empty());
        let outcome = root.outcome.as_deref().or(draft_text);
        let placements = outcome
            .map(crate::markdown::card_placements)
            .unwrap_or_default();
        body = self.reply_blocks(body, root, &placements, cx);
        for child in children {
            body = self.reply_blocks(body, child, &[], cx);
        }
        if let Some(outcome) = outcome {
            if root.status == "failed" {
                body = body.child(chat_heading("run-failed", colors, "Run failed", text::UI));
            }
            body = body
                .child(crate::motion::pop_in(
                    self.reply_content(root, outcome, &placements, cx),
                    format!("reply-pop-{id}"),
                    self.conversation.arriving(format!("reply-{id}")),
                    12.,
                ))
                .when(root.outcome.is_some(), |body| {
                    body.child(reply_actions(root, outcome, colors))
                });
        }
        for a in &self.approvals {
            if let Some(requester) = std::iter::once(root)
                .chain(children.iter().copied())
                .find(|r| r.status == "waiting" && r.agent_id == a.agent_id)
                && let Some(card) = self.approval_card(a, requester, cx)
                && let Some(key) = approval_key(a)
            {
                let first = self.conversation.arriving(key.clone());
                body = body.child(crate::motion::nudge(card, format!("{key}-nudge"), first));
            }
        }
        for file in self
            .artifacts
            .revisions
            .iter()
            .filter(|a| a.run_id == id || children.iter().any(|child| child.run_id == a.run_id))
        {
            body = body.child(self.artifact_card(file, cx));
        }
        let figure = if Some(id) == latest {
            // While Nori hops in from the welcome, its landing spot stays empty.
            let arriving = self.character.read(cx).travelling();
            div()
                .opacity(if arriving { 0. } else { 1. })
                .child(self.portrait.clone())
                .into_any_element()
        } else {
            // Finished turns hold the pose their run ended in.
            self.character
                .read(cx)
                .still(
                    self.phase(root).intent(root),
                    PORTRAIT_SIZE.0,
                    PORTRAIT_SIZE.1,
                )
                .into_any_element()
        };
        let arriving = self.conversation.arriving(format!("turn-{id}"));
        let prompt = column()
            .w_full()
            .min_w_0()
            .items_end()
            .children(attachments::sent_files(root, colors))
            .child(user_message(
                crate::markdown::markdown(colors, format!("prompt-{id}"), &root.task),
                colors,
            ))
            .child(row().pr(px(32. + space::MD)).child(copy_message(
                format!("copy-prompt-{id}"),
                "Copy message",
                &root.task,
            )));
        let answer = row()
            .w_full()
            .min_w_0()
            .items_start()
            .justify_start()
            .gap(px(space::MD))
            .child(
                div()
                    .w(px(PORTRAIT_SIZE.0))
                    .h(px(PORTRAIT_SIZE.1))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(figure),
            )
            .child(body);
        column()
            .w_full()
            .min_w_0()
            // A prompt sits closer to its own answer than to the next turn.
            .gap(px(space::XL))
            .flex_none()
            .when(!root.prompt_deleted, |turn| {
                turn.child(crate::motion::pop_in(
                    prompt,
                    format!("prompt-pop-{id}"),
                    arriving,
                    14.,
                ))
            })
            .child(crate::motion::pop_in(
                answer,
                format!("answer-pop-{id}"),
                arriving,
                22.,
            ))
    }
    pub(super) fn child_panel(&self, child: &Run, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut panel = column()
            .debug_selector(|| "child-panel".into())
            .p(px(space::XL))
            .gap_4()
            .min_w_0()
            .child(agent_header(
                colors,
                self.child_avatar(child, 46., 42.),
                self.child_name(child),
                self.phase(child).agent_status(colors),
            ))
            .child(
                column()
                    .gap_2()
                    .child(
                        row()
                            .justify_between()
                            .child(
                                chat_heading("assignment-title", colors, "Assignment", text::UI)
                                    .debug_selector(|| "child-assignment".into()),
                            )
                            .when(!child.prompt_deleted, |line| {
                                line.child(copy_message(
                                    format!("copy-prompt-{}", child.run_id),
                                    "Copy assignment",
                                    &child.task,
                                ))
                            }),
                    )
                    .child(crate::markdown::markdown(
                        colors,
                        format!("assignment-{}", child.run_id),
                        &child.task,
                    )),
            );
        let id = child.run_id;
        if let Some(events) = self.dock.child_events(id) {
            let calls: Vec<_> = events
                .iter()
                .filter(|e| e.event.kind == "tool_call_started")
                .collect();
            if !calls.is_empty() {
                let open = self.conversation.tool_history.contains(&id);
                panel = panel.child(
                    hit(format!("child-tools-{id}"))
                        .gap_2()
                        .py_1()
                        .child(if open { Icon::Down } else { Icon::Right }.draw(12., colors.muted))
                        .child(chat_heading(
                            "tool-details",
                            colors,
                            "Tool details",
                            text::SMALL,
                        ))
                        .on_click(unless_selecting(cx.listener(move |s, _, _, cx| {
                            if open {
                                s.conversation.tool_history.remove(&id);
                            } else {
                                s.conversation.tool_history.insert(id);
                            }
                            cx.notify();
                        }))),
                );
                if open {
                    let results: BTreeMap<_, _> = events
                        .iter()
                        .filter(|e| e.event.kind == "tool_call_completed")
                        .filter_map(|e| {
                            Some((
                                e.event.data["call_id"].as_str()?,
                                e.event.data.get("value")?,
                            ))
                        })
                        .collect();
                    for call in calls {
                        let data = &call.event.data;
                        let key = (id, call.sequence);
                        let expanded = self.conversation.tool_detail == Some(key);
                        let mut tool = column().pl_4().gap_1().child(
                            hit(format!("child-tool-{id}-{}", call.sequence))
                                .gap_2()
                                .child(
                                    if expanded { Icon::Down } else { Icon::Right }
                                        .draw(12., colors.muted),
                                )
                                .child(chat_label(
                                    "call",
                                    events::call_label(&data["call"]),
                                    text::SMALL,
                                    colors.text,
                                ))
                                .on_click(unless_selecting(cx.listener(move |s, _, _, cx| {
                                    s.conversation.tool_detail = (!expanded).then_some(key);
                                    cx.notify();
                                }))),
                        );
                        if expanded {
                            let result = data
                                .pointer("/call/id")
                                .and_then(|id| id.as_str())
                                .and_then(|id| results.get(id).copied());
                            for (name, value) in [
                                ("Input", events::arguments(&data["call"])),
                                ("Result", result),
                            ] {
                                if let Some(value) = value {
                                    let value =
                                        serde_json::to_string_pretty(value).unwrap_or_default();
                                    tool = tool
                                        .child(chat_heading(
                                            (name, call.sequence),
                                            colors,
                                            name,
                                            text::SMALL,
                                        ))
                                        .child(
                                            chat_code(
                                                format!("tool-{name}-{}", call.sequence),
                                                value,
                                                colors.text,
                                            )
                                            .p_2()
                                            .bg(rgb(colors.sidebar)),
                                        );
                                }
                            }
                        }
                        panel = panel.child(tool);
                    }
                }
            }
        }
        for (index, update) in child
            .activity
            .iter()
            .filter_map(|item| item.text.as_deref())
            .filter(|text| !text.trim().is_empty())
            .enumerate()
        {
            panel = panel.child(chat_label(
                ("agent-progress", index),
                update.to_owned(),
                text::UI,
                colors.muted,
            ));
        }
        panel = panel.child(self.event_list(id, cx));
        if let Some(outcome) = &child.outcome {
            panel = panel
                .child(chat_heading(
                    "agent-result",
                    colors,
                    if child.status == "failed" {
                        "Failure"
                    } else {
                        "Final result"
                    },
                    text::BODY,
                ))
                .child(crate::markdown::markdown(
                    colors,
                    format!("child-reply-{}", child.run_id),
                    outcome,
                ))
                .child(reply_actions(child, outcome, colors));
        }
        for file in self
            .artifacts
            .revisions
            .iter()
            .filter(|f| f.run_id == child.run_id)
        {
            panel = panel.child(self.artifact_card(file, cx));
        }
        panel
    }
    pub(super) fn chat_view(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let viewport = column()
            .id("conversation")
            .debug_selector(|| "conversation".into())
            .flex_1()
            .min_h_0()
            .min_w_0();
        let transcript = &self.conversation.transcript;
        let composer = self.composer(cx);
        if transcript.turns.is_empty() {
            use gpui::component::scroll::ScrollableElement;
            return column().flex_1().min_h_0().min_w_0().child(
                viewport.overflow_y_scrollbar().child(
                    column()
                        .my_auto()
                        .w_full()
                        .flex_none()
                        .items_center()
                        .py(px(space::LG))
                        .gap(px(space::LG))
                        .child(self.character.clone())
                        .child(chat_heading(
                            "welcome",
                            colors,
                            if self.conversation.loaded {
                                "What would you like to work on?"
                            } else {
                                "Opening chat…"
                            },
                            text::DISPLAY,
                        ))
                        .children(composer)
                        .when(
                            self.conversation.loaded
                                && self.current_draft().is_some_and(|d| {
                                    d.input.read(cx).text().is_empty()
                                        && !d.sending
                                        && d.files.is_empty()
                                }),
                            |welcome| welcome.child(self.starter_actions(cx)),
                        ),
                ),
            );
        }

        transcript.apply_follow();
        let view = cx.entity().downgrade();
        let list = gpui::list(transcript.list.clone(), move |index, _, app| {
            view.update(app, |server, cx| {
                let rows = &server.conversation.transcript.turns;
                let row = &rows[index];
                let root = &server.runs[row.root];
                let children: Vec<_> = row.children.iter().map(|i| &server.runs[*i]).collect();
                column()
                    .w_full()
                    .px(px(server.chat_gutter()))
                    .items_center()
                    .when(index == 0, |e| e.pt(px(space::XL)))
                    .pb(px(if index + 1 == rows.len() {
                        space::XL
                    } else {
                        space::XXL
                    }))
                    .child(
                        column()
                            .id(("turn", root.run_id as u64))
                            .w_full()
                            .min_w_0()
                            .max_w(px(CHAT_WIDTH))
                            .when(
                                server.conversation.transcript.matched_turn == Some(root.run_id),
                                |turn| {
                                    let id = root.run_id;
                                    let colors = crate::theme::palette(cx);
                                    turn.debug_selector(move || format!("matched-turn-{id}"))
                                        .relative()
                                        .child(
                                            div()
                                                .absolute()
                                                .left(-px(8.))
                                                .top_0()
                                                .bottom_0()
                                                .w(px(3.))
                                                .rounded_full()
                                                .bg(rgb(colors.accent)),
                                        )
                                },
                            )
                            .child(server.turn(
                                root,
                                &children,
                                rows.last().map(|row| server.runs[row.root].run_id),
                                cx,
                            )),
                    )
                    .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full();
        let state = transcript.list.clone();
        // Reflow wrapped turns when pane width changes so the scrollbar stays accurate.
        let measure_width = gpui::canvas(
            move |bounds, _, _| {
                if state.viewport_bounds().size.width != bounds.size.width {
                    state.clone().measure_all();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let viewport = viewport
            .relative()
            .overflow_hidden()
            .child(measure_width)
            .child(list);
        #[cfg(target_os = "macos")]
        let viewport = viewport.child(Self::openui_end_frame(cx));
        let feed = scroll_pane("chat-scrollbar", viewport, &transcript.list);
        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(feed)
            .children(composer)
    }

    fn starter_actions(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let starters = [
            (
                "summarize-file",
                Icon::File,
                "Summarize a file",
                "Summarize this file: ",
            ),
            (
                "research-topic",
                Icon::Search,
                "Research a topic",
                "Research this topic: ",
            ),
            (
                "create-report",
                Icon::Dashboard,
                "Create a report",
                "Create a report about ",
            ),
        ];

        row()
            .w_full()
            .px_3()
            .flex_wrap()
            .justify_center()
            .gap_2()
            .children(starters.map(|(id, icon, title, prompt)| {
                hit(id)
                    .role(gpui::Role::Button)
                    .aria_label(title)
                    .px_3()
                    .h(px(height::BUTTON))
                    .gap_2()
                    .bg(rgb(colors.surface))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .hover(move |style| style.bg(rgb(colors.tint)))
                    .child(icon.draw(14., colors.muted))
                    .child(chat_heading("starter", colors, title, text::SMALL))
                    .on_click(unless_selecting(cx.listener(move |s, _, w, cx| {
                        if let Some(draft) = s.current_draft() {
                            draft.input.update(cx, |input, cx| {
                                use gpui::EntityInputHandler;
                                if input.text().is_empty() {
                                    input.replace_text_in_range(None, prompt, w, cx);
                                }
                                crate::input::focus(input, w, cx);
                            });
                        }
                    })))
            }))
    }

    fn composer(&self, cx: &mut Context<Self>) -> Option<Div> {
        let draft = self.current_draft()?;
        let colors = crate::theme::palette(cx);
        let status = if let Some(paused) = draft.changing_pause {
            if paused { "Pausing…" } else { "Resuming…" }
        } else if draft.selecting_files {
            "Checking selection…"
        } else if draft.transfer.is_some() {
            "Preparing attachments…"
        } else if draft.sending {
            "Sending…"
        } else if let Some(run) = self.active_root() {
            match self.phase(run) {
                activity::Phase::Paused => "Chat paused",
                activity::Phase::Choice => "Nori is waiting for your choice",
                activity::Phase::Approval => "Nori is waiting for your approval",
                activity::Phase::WaitingForMessage => "Nori is waiting for a message",
                activity::Phase::Waiting => "Nori is waiting",
                activity::Phase::Queued => "Nori is queued",
                // Active work is already described next to the portrait.
                _ => "",
            }
        } else if !self.conversation.loaded {
            "Loading chat…"
        } else {
            match self.pending_kind() {
                Some(SendKind::Review) if self.reviewing_submission() => {
                    "Review unconfirmed. Reopen the artifact to retry."
                }
                Some(SendKind::Message) => {
                    "Previous send unconfirmed. Send the same message to retry."
                }
                Some(SendKind::Attachments) => {
                    "Retry with the same message and files. Discarding won't stop an accepted run."
                }
                _ => "",
            }
        };
        let mut footer = column().w_full().max_w(px(CHAT_WIDTH)).min_w_0().gap_1();
        if let Some(error) = self
            .config_error
            .as_ref()
            .or(draft.error.as_ref())
            .or(self.home.error.as_ref())
        {
            footer = footer.child(chat_label(
                "composer-error",
                error.clone(),
                text::SMALL,
                colors.warning,
            ));
        }
        if let Status::Reconnecting(e) | Status::Attention(e) = &self.status {
            footer = footer.child(chat_label(
                "connection-error",
                e.clone(),
                text::SMALL,
                colors.warning,
            ));
        }
        if let Some(request) = self.review_without_notes() {
            let warning = chat_label(
                "unconfirmed-review",
                "Review unconfirmed. Notes weren’t saved. Discarding won’t stop a run.",
                text::SMALL,
                colors.warning,
            );
            let discard = action(colors, "discard-pending-review", "Discard review", false)
                .on_click(cx.listener(move |s, _, _, cx| s.discard_pending_review(request, cx)));
            footer = footer.child(
                row()
                    .gap_2()
                    .child(warning.flex_1().min_w_0())
                    .child(discard.flex_none()),
            );
        }
        let can_send = self.can_send_message();
        let active = self.active_root().filter(|r| r.can_pause);
        let resume = active.is_some_and(|r| r.status == "paused")
            && draft.files.is_empty()
            && self.pending_kind() != Some(SendKind::Attachments)
            && draft.input.read(cx).text().trim().is_empty();
        let stop = active.is_some_and(|r| r.status != "paused");
        let (id, icon, title) = if stop {
            ("stop", Icon::Pause, "Pause response")
        } else if resume {
            ("resume", Icon::Resume, "Resume response")
        } else {
            ("send", Icon::Arrow, "Send message")
        };
        let enabled = if stop || resume {
            self.composer_ready()
        } else {
            can_send
        };
        let mut send = hit(id)
            .role(gpui::Role::Button)
            .aria_label(title)
            .tooltip(move |w, cx| gpui::component::tooltip::Tooltip::new(title).build(w, cx))
            .size(px(33.))
            .justify_center()
            .bg(rgb(if enabled { colors.accent } else { colors.muted }))
            .child(icon.draw(17., colors.on_accent));
        if enabled {
            if let Some(run) = active.filter(|_| stop || resume) {
                let id = run.run_id;
                send = send.on_click(cx.listener(move |s, _, _, cx| s.set_paused(id, stop, cx)));
            } else {
                send = send.on_click(cx.listener(|s, _, _, cx| s.send_prompt(cx)));
            }
        }
        let welcome = self.conversation.transcript.turns.is_empty();
        let controls = row()
            .gap_2()
            .when(welcome, |row| row.w_full().justify_between())
            .child(
                row()
                    .gap_1()
                    .child(crate::motion::glowing(
                        icon_button("attach-files", Icon::Attach, "Attach files", colors).when(
                            !draft.sending && !draft.selecting_files,
                            |button| {
                                button.on_click(cx.listener(|s, _, _, cx| s.choose_attachments(cx)))
                            },
                        ),
                        "attach-files",
                        2.,
                        Glow::clear(colors.tint),
                    ))
                    .child(crate::motion::glowing(
                        icon_button(
                            "reference-artifact",
                            Icon::Library,
                            "Reference a chat artifact",
                            colors,
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.open_panel(Panel::Artifacts, cx))),
                        "reference-artifact",
                        2.,
                        Glow::clear(colors.tint),
                    )),
            )
            .child(crate::motion::glowing(
                send,
                id,
                2.,
                if enabled {
                    Glow::new(colors.accent, colors.accent_hover)
                } else {
                    Glow::new(colors.muted, colors.muted)
                },
            ));
        let composer = row()
            .min_h(px(54.))
            .when(welcome, |row| {
                row.flex_col().items_stretch().p_3().min_h(px(88.))
            })
            .gap_2()
            .when(!welcome, |row| row.p_2())
            .rounded_xl()
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface))
            .child(
                div()
                    .id("composer")
                    .debug_selector(|| "composer".into())
                    .flex_1()
                    .min_w_0()
                    .child(draft.input.clone()),
            )
            .child(controls);
        footer = footer
            .children(self.attachment_list(draft, cx))
            .child(composer);
        let picker = self.chat.and_then(|chat| self.model_picker(chat, cx));
        if !status.is_empty() || can_send || picker.is_some() {
            let ready = status.is_empty();
            footer = footer.child(
                row()
                    .px_1()
                    .gap_2()
                    .justify_end()
                    .when(!ready || can_send, |row| {
                        row.child(dot(if ready { colors.accent } else { colors.warning }))
                            .child(
                                chat_label(
                                    "composer-status",
                                    if ready { "Ready" } else { status },
                                    text::CAPTION,
                                    colors.muted,
                                )
                                .debug_selector(|| "composer-status".into())
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                            )
                    })
                    .children(picker)
                    .when(can_send, |row| {
                        row.child(chat_label(
                            "composer-hint",
                            if resume {
                                "Return to resume"
                            } else {
                                "Return to send"
                            },
                            text::CAPTION,
                            colors.secondary,
                        ))
                    }),
            );
        }
        Some(
            column()
                .w_full()
                .items_center()
                .flex_none()
                .px(px(self.chat_gutter()))
                .pt(px(space::SM))
                .pb(px(space::LG))
                .child(footer.id("message-drop").on_drop(cx.listener(
                    |s, paths: &gpui::ExternalPaths, _, cx| {
                        s.attach_files(paths.paths().to_vec(), cx)
                    },
                ))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        ListState, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext, point,
        size,
    };

    fn run(run_id: i64) -> Run {
        Run {
            run_id,
            turn_context: None,
            model: None,
            can_pause: true,
            agent_id: 1,
            parent_agent_id: None,
            spawned_by_run_id: None,
            run_key: run_id.to_string(),
            latest_event: "run_finished".into(),
            latest_sequence: 0,
            activity: vec![],
            ui_blocks: vec![],
            google_docs: vec![],
            task: format!("Summarize report {run_id}"),
            outcome: Some(
                "## Findings\n\n- **Storage** stays local.\n- Uploads resume after reconnecting."
                    .into(),
            ),
            status: "completed".into(),
            prompt_deleted: false,
        }
    }

    fn snapshot(runs: Vec<Run>) -> Update {
        Update::Snapshot {
            chats: vec![],
            runs,
            approvals: vec![],
            artifacts: vec![],
        }
    }

    fn save_pending_review(path: &Path, chat: Uuid, request: Uuid) {
        let mut profiles = Profiles::default();
        profiles.locations.insert(
            LOCAL.into(),
            ChatLocation {
                chat_id: chat,
                inspected_child: None,
            },
        );
        profiles
            .pending_requests
            .entry(LOCAL.into())
            .or_default()
            .insert(
                chat,
                crate::profiles::PendingSend::WithOptions {
                    request,
                    kind: SendKind::Review,
                    replace_paused: Some(7),
                    time_zone: None,
                },
            );
        profiles.save(path).unwrap();
    }

    #[gpui::test]
    fn restart_confirms_an_accepted_review_and_keeps_the_composer_text(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let request = Uuid::new_v4();
        save_pending_review(&path, Uuid::new_v4(), request);
        cx.new(|cx| {
            let mut s = Servers::with_settings(Runtime::new().unwrap(), Some(path.clone()), cx);
            s.load = None;
            assert!(s.review_without_notes().is_none());
            let mut accepted = run(8);
            accepted.run_key = request.to_string();
            let input = s.current_draft().unwrap().input.clone();
            input.update(cx, |input, cx| {
                *input = TextInput::prefilled("Message", accepted.task.clone(), cx);
            });
            s.apply(snapshot(vec![accepted.clone()]), cx);
            assert!(s.pending_kind().is_none());
            assert!(s.can_send_message());
            assert_eq!(input.read(cx).text(), accepted.task);
            assert!(Profiles::load(&path).unwrap().pending_requests.is_empty());
            s
        });
    }

    #[gpui::test]
    fn restart_blocks_messages_until_an_unconfirmed_review_is_discarded(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let chat = Uuid::new_v4();
        let request = Uuid::new_v4();
        save_pending_review(&path, chat, request);
        let runtime = Runtime::new().unwrap();
        let (client, rx) = crate::connection::tests::unconfirmed_runs(&runtime);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(runtime, Some(path.clone()), cx);
            s.load = None;
            assert!(s.review_without_notes().is_none());
            s.apply(snapshot(vec![run(7)]), cx);
            s.client = Some(client);
            assert_eq!(s.review_without_notes(), Some(request));
            s.current_draft().unwrap().input.update(cx, |input, cx| {
                *input = TextInput::prefilled("Message", "New message".into(), cx);
            });
            s.send_prompt(cx);
            assert!(!s.current_draft().unwrap().sending);
            // A failed settings write must leave the same recovery action available.
            let settings = s.settings.take();
            s.discard_pending_review(request, cx);
            assert!(s.config_error.is_some());
            s.settings = settings;
            assert_eq!(s.pending_request(LOCAL, chat), Some(request));
            s
        });
        cx.run_until_parked();
        let discard = cx.debug_bounds("discard-pending-review").unwrap();
        cx.simulate_click(discard.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("discard-pending-review").is_none());
        assert!(Profiles::load(&path).unwrap().pending_requests.is_empty());
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                assert!(s.can_send_message());
                s.send_prompt(cx);
                let sent = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                let next = s.pending_request(LOCAL, chat).unwrap();
                assert_ne!(next, request);
                assert_eq!(sent["run_key"], next.to_string());
                assert_eq!(sent["prompt"], "New message");
                assert!(sent.get("replace_paused").is_none());
            })
        });
    }

    #[test]
    fn snapshots_and_tool_events_retire_streamed_text_in_either_order() {
        let mut turn = run(1);
        turn.status = "runnable".into();
        turn.outcome = None;
        let draft = |sequence| wakefold_chat_ui::ReplyDraft {
            request_sequence: sequence,
            text: "Partial".into(),
            commentary: "Looking".into(),
            ..Default::default()
        };
        let event = |sequence, kind| {
            serde_json::from_value(serde_json::json!({
                "run_id":1, "sequence":sequence, "event":{"kind":kind, "data":{}}
            }))
            .unwrap()
        };
        for kind in [
            "tool_call_started",
            "tool_call_completed",
            "tool_call_rejected",
            "artifact_published",
        ] {
            turn.latest_sequence = 4;
            turn.latest_event = kind.into();
            for snapshot_first in [true, false] {
                let mut conversation = Conversation::default();
                conversation.set_live_reply(1, Some(draft(2)));
                if !snapshot_first {
                    conversation.reply_event(&event(3, "model_call_completed"));
                }
                conversation.prune_live_reply(std::slice::from_ref(&turn));
                assert!(
                    conversation
                        .live_reply(&turn)
                        .is_none_or(|live| live.text.is_empty() && live.commentary.is_empty()),
                    "{kind}"
                );
                conversation.set_live_reply(1, Some(draft(8)));
                conversation.reply_event(&event(3, "model_call_completed"));
                conversation.reply_event(&event(2, "model_call_requested"));
                assert_eq!(conversation.live_reply(&turn), Some(&draft(8)));
            }
        }
    }

    #[gpui::test]
    fn keeps_an_openui_preview_until_its_saved_card_arrives(cx: &mut TestAppContext) {
        use wakefold_chat_ui::{Block, OpenUi, OpenUiDraft, ReplyDraft};
        let event = |sequence, kind, data| {
            Update::Event(
                serde_json::from_value(serde_json::json!({
                    "run_id":1, "sequence":sequence, "event":{"kind":kind,"data":data}
                }))
                .unwrap(),
            )
        };
        let card = Block::OpenUi {
            reply: OpenUi {
                id: "forecast".into(),
                program: "root = Card([])".into(),
                fallback: "Forecast.".into(),
            },
        };
        for snapshot_first in [false, true] {
            cx.new(|cx| {
                let mut s = Servers::with_settings(Runtime::new().unwrap(), None, cx);
                s.load = None;
                s.chat = Some(Uuid::new_v4());
                let mut turn = run(1);
                turn.status = "runnable".into();
                turn.outcome = None;
                turn.latest_event = "model_call_requested".into();
                turn.latest_sequence = 2;
                s.apply(snapshot(vec![turn.clone()]), cx);
                s.conversation.set_live_reply(
                    1,
                    Some(ReplyDraft {
                        request_sequence: 2,
                        openui: vec![OpenUiDraft {
                            call_id: "call".into(),
                            id: "forecast".into(),
                            program: "root = Card([".into(),
                        }],
                        ..Default::default()
                    }),
                );
                turn.latest_event = "tool_call_completed".into();
                turn.latest_sequence = 4;
                turn.ui_blocks.push(card.clone());
                if snapshot_first {
                    s.apply(snapshot(vec![turn.clone()]), cx);
                }
                s.apply(
                    event(
                        3,
                        "model_call_completed",
                        serde_json::json!({
                            "response":{"ToolCalls":{"calls":[{"id":"call"}]}}
                        }),
                    ),
                    cx,
                );
                assert_eq!(s.conversation.live_reply(&turn).unwrap().openui.len(), 1);
                assert_eq!(
                    s.runs[0].latest_sequence,
                    if snapshot_first { 4 } else { 3 }
                );
                s.apply(
                    event(
                        4,
                        "tool_call_completed",
                        serde_json::json!({
                            "call_id":"call","value":{"kind":"ui_openui","id":"forecast"}
                        }),
                    ),
                    cx,
                );
                if !snapshot_first {
                    assert_eq!(s.conversation.live_reply(&turn).unwrap().openui.len(), 1);
                    s.apply(snapshot(vec![turn.clone()]), cx);
                }
                assert!(s.conversation.live_reply(&turn).unwrap().openui.is_empty());
                s
            });
        }
    }

    #[gpui::test]
    fn a_saved_reply_places_a_card_between_two_markdown_sections(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let mut turn = run(1);
        let diagram = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 20"><title>A small diagram</title><rect width="120" height="20" fill="blue"/></svg>"#;
        turn.outcome = Some(format!(
            "First, read the inputs.\n\n```svg diagram\n{diagram}\n```\n\n[Forecast](openui:forecast)\n\nThen check the loss.\n\n```svg diagram\n{diagram}\n```"
        ));
        turn.ui_blocks.push(Block::OpenUi {
            reply: wakefold_chat_ui::OpenUi {
                id: "forecast".into(),
                program: "root = Card([])".into(),
                fallback: "Forecast goes here.".into(),
            },
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![turn]), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let before = cx.debug_bounds("reply-1-part-0").unwrap();
        let card = cx.debug_bounds("openui-fallback-1-forecast").unwrap();
        let after = cx.debug_bounds("reply-1-part-1").unwrap();
        assert!(before.bottom() <= card.top());
        assert!(card.bottom() <= after.top());
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_chart_followup_stays_editable_in_the_current_composer(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.select_chat(chat, cx);
            server.apply(snapshot(vec![run(1)]), cx);
            server
        });
        cx.update(|window, app| {
            view.update(app, |server, cx| {
                server.compose_openui_question(
                    "Why is Delhi higher?",
                    "Selected label: Delhi\nValue: 62.4",
                    window,
                    cx,
                );
                let draft = server.current_draft().unwrap();
                assert_eq!(
                    draft.input.read(cx).text().trim(),
                    "Why is Delhi higher?\n\nSelected label: Delhi\nValue: 62.4"
                );
                assert!(!draft.sending);
                assert_eq!(server.chat, Some(chat));
            })
        });
    }

    #[gpui::test]
    fn reacquires_a_resumed_draft_once_on_the_same_watcher(cx: &mut TestAppContext) {
        use wakefold_chat_ui::{LiveReply, ReplyDraft};
        cx.new(|cx| {
            let mut s = Servers::with_settings(Runtime::new().unwrap(), None, cx);
            s.load = None;
            s.chat = Some(Uuid::new_v4());
            let mut turn = run(1);
            turn.outcome = None;
            turn.status = "runnable".into();
            turn.latest_event = "model_call_requested".into();
            turn.latest_sequence = 3;
            let reply = |text: &str| {
                Update::LiveReply(LiveReply {
                    run_id: 1,
                    live_reply: Some(ReplyDraft {
                        request_sequence: 3,
                        text: text.into(),
                        ..Default::default()
                    }),
                })
            };
            s.apply(snapshot(vec![turn.clone()]), cx);
            s.apply(reply("First"), cx);
            let version = s.watch_version;
            turn.status = "paused".into();
            s.apply(snapshot(vec![turn.clone()]), cx);
            s.apply(reply("New prefix"), cx);
            assert!(s.conversation.live_reply.is_none());
            assert_eq!(s.watch_version, version);
            turn.status = "runnable".into();
            s.apply(snapshot(vec![turn.clone()]), cx);
            s.apply(snapshot(vec![turn.clone()]), cx);
            assert_eq!(s.watch_version, version + 1);
            s.apply(reply("New prefix"), cx);
            assert_eq!(s.conversation.live_reply(&turn).unwrap().text, "New prefix");

            turn.status = "paused".into();
            s.apply(snapshot(vec![turn.clone()]), cx);
            s.watch(cx); // The local Resume callback already started a fresh reader.
            let version = s.watch_version;
            turn.status = "runnable".into();
            s.apply(snapshot(vec![turn]), cx);
            assert_eq!(s.watch_version, version);
            s
        });
    }

    #[gpui::test]
    fn follows_new_turns_unless_inspecting_a_run(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        cx.new(|cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            s.load = None;
            let chat = Uuid::new_v4();
            s.select_chat(chat, cx);
            s.apply(snapshot(vec![run(1)]), cx);
            assert_eq!(s.run, Some(1));
            let version = s.watch_version;

            let mut next = run(2);
            next.status = "runnable".into();
            next.outcome = None;
            next.latest_event = "model_call_requested".into();
            next.latest_sequence = 2;
            s.apply(snapshot(vec![run(1), next.clone()]), cx);
            assert_eq!(s.run, Some(2));
            s.apply(snapshot(vec![run(1), next]), cx);
            assert_eq!(s.watch_version, version + 1);
            s.apply(
                Update::LiveReply(wakefold_chat_ui::LiveReply {
                    run_id: 2,
                    live_reply: Some(wakefold_chat_ui::ReplyDraft {
                        request_sequence: 2,
                        text: "From another client".into(),
                        ..Default::default()
                    }),
                }),
                cx,
            );
            assert_eq!(
                s.conversation.live_reply(&s.runs[1]).unwrap().text,
                "From another client"
            );

            s.toggle_events(1, cx);
            s.apply(snapshot(vec![run(1), run(2), run(3)]), cx);
            assert!(s.events_open(1));
            s.toggle_events(1, cx);
            assert_eq!(s.run, Some(3));

            let mut child = run(4);
            child.agent_id = 2;
            child.parent_agent_id = Some(1);
            child.spawned_by_run_id = Some(3);
            s.apply(snapshot(vec![run(3), child.clone()]), cx);
            s.open_panel(Panel::Child(4), cx);
            let turns = vec![run(3), child, run(5)];
            let mut published = snapshot(turns.clone());
            if let Update::Snapshot { artifacts, .. } = &mut published {
                artifacts.push(crate::connection::ArtifactRevision {
                    artifact_id: 1,
                    revision: 1,
                    run_id: 5,
                    title: "Report".into(),
                    filename: "report.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 0,
                });
            }
            s.apply(published, cx);
            assert_eq!(s.dock.active, Some(Panel::Child(4)));
            assert_eq!(s.run, Some(4));
            s.toggle_events(3, cx);
            s.apply(snapshot(turns.clone()), cx);
            assert!(s.events_open(3));
            s.toggle_events(3, cx);
            assert_eq!(s.run, Some(4));

            s.reset_chat_view(Some(chat), cx);
            s.apply(snapshot(turns), cx);
            assert_eq!(s.dock.active, Some(Panel::Child(4)));
            assert_eq!(s.run, Some(4));
            s.apply(snapshot(vec![run(5)]), cx);
            assert_eq!(s.run, Some(5));
            s
        });
    }

    #[gpui::test]
    fn reply_bubble_switches_from_live_text_to_the_saved_answer(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let mut turn = run(1);
        turn.status = "runnable".into();
        turn.outcome = None;
        turn.latest_event = "model_call_requested".into();
        turn.latest_sequence = 2;
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![turn]), cx);
            server.follow_run(Some(1), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        let draft = |request_sequence| {
            Update::LiveReply(wakefold_chat_ui::LiveReply {
                run_id: 1,
                live_reply: Some(wakefold_chat_ui::ReplyDraft {
                    request_sequence,
                    text: "A **partial** answer.".into(),
                    commentary: "Here’s an outline.".into(),
                    openui: Vec::new(),
                }),
            })
        };
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.apply(draft(1), cx);
                assert!(s.conversation.live_reply.is_none());
                s.apply(draft(2), cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("reply-1").is_some());
        assert!(cx.debug_bounds("copy-reply-1").is_none());

        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let event = serde_json::from_value(serde_json::json!({
                    "run_id":1, "sequence":3, "event":{"kind":"run_finished","data":"The final answer."}
                })).unwrap();
                s.apply(Update::Event(event), cx);
                s.apply(draft(2), cx);
                assert!(s.conversation.live_reply.is_none());
                assert_eq!(s.runs[0].outcome.as_deref(), Some("The final answer."));
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("reply-1").is_some());
        assert!(cx.debug_bounds("copy-reply-1").is_some());
    }

    #[gpui::test]
    fn run_event_payload_opens_and_closes_from_the_transcript(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.select_chat(Uuid::new_v4(), cx);
            server.apply(snapshot(vec![run(1)]), cx);
            server.follow_run(Some(1), cx);
            let call =
                serde_json::json!({"id":"load-1","name":"load_skill","arguments":{"name":"web"}});
            server.apply(Update::Event(serde_json::from_value(serde_json::json!({
                "run_id":1,"sequence":1,"event":{"kind":"tool_call_started","data":{"call":call}}
            })).unwrap()),cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        for id in ["activity-1", "events-1", "event-detail-1-1"] {
            let toggle = cx.debug_bounds(id).unwrap();
            cx.simulate_click(toggle.center(), Default::default());
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("event-payload-1-1").is_some());
        let toggle = cx.debug_bounds("event-detail-1-1").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("event-payload-1-1").is_none());
    }

    #[gpui::test]
    fn paused_composer_switches_between_resume_and_send_while_editing(cx: &mut TestAppContext) {
        cx.update(crate::input::bind);
        let directory = tempfile::tempdir().unwrap();
        let mut turn = run(1);
        turn.status = "runnable".into();
        turn.outcome = None;
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![turn.clone()]), cx);
            server
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("stop").is_some());
        turn.status = "paused".into();
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.apply(snapshot(vec![turn]), cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("resume").is_some());
        let composer = cx.debug_bounds("composer").unwrap();
        cx.simulate_click(composer.center(), Default::default());
        cx.simulate_input(" ");
        cx.run_until_parked();
        assert!(cx.debug_bounds("resume").is_some());
        cx.simulate_input("x");
        cx.run_until_parked();
        assert!(cx.debug_bounds("send").is_some());
        assert!(cx.debug_bounds("resume").is_none());
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(cx.debug_bounds("resume").is_some());
    }

    #[gpui::test]
    fn messages_keep_their_sides_at_wide_and_narrow_widths(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.select_chat(Uuid::new_v4(), cx);
            let mut long = run(2);
            long.task = concat!(
                "Compare the final report with the earlier draft and explain which changes ",
                "should be kept. Include examples from the notes to show how they affect the outcome. ",
            )
            .repeat(2);
            server.apply(snapshot(vec![run(1), long]), cx);
            server
        });
        for width in [1180., 584.] {
            cx.simulate_resize(size(px(width), px(745.)));
            cx.run_until_parked();
            let short = cx.debug_bounds("prompt-1").unwrap();
            let long = cx.debug_bounds("prompt-2").unwrap();
            let first_reply = cx.debug_bounds("reply-1").unwrap();
            let second_reply = cx.debug_bounds("reply-2").unwrap();
            let conversation = cx.debug_bounds("conversation").unwrap();
            assert_eq!(short.right(), long.right(), "user edge at width {width}");
            assert_eq!(
                first_reply.left(),
                second_reply.left(),
                "assistant edge at width {width}",
            );
            assert!(
                short.left() > first_reply.left() && long.left() > second_reply.left(),
                "opposite sides at width {width}"
            );
            assert!(
                long.size.height > short.size.height,
                "wrap at width {width}"
            );
            assert!(long.right() < conversation.right(), "fit at width {width}");
        }
    }

    #[gpui::test]
    fn switching_chats_drops_only_idle_empty_drafts(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            s.load = None;
            s
        });
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                for _ in 0..20 {
                    s.select_chat(Uuid::new_v4(), cx);
                }
                assert_eq!(s.conversation.drafts.len(), 1);
                let written = s.chat.unwrap();
                s.current_draft().unwrap().input.update(cx, |input, cx| {
                    *input = TextInput::prefilled("Message", "Keep this".into(), cx);
                });
                let pending = Uuid::new_v4();
                s.select_chat(pending, cx);
                s.profiles
                    .pending_requests
                    .entry(LOCAL.into())
                    .or_default()
                    .insert(
                        pending,
                        crate::profiles::PendingSend::NewTurn(Uuid::new_v4()),
                    );
                let failed = Uuid::new_v4();
                s.select_chat(failed, cx);
                s.conversation
                    .drafts
                    .get_mut(&(LOCAL.into(), failed))
                    .unwrap()
                    .error = Some("failure".into());
                let pausing = Uuid::new_v4();
                s.select_chat(pausing, cx);
                s.conversation
                    .drafts
                    .get_mut(&(LOCAL.into(), pausing))
                    .unwrap()
                    .changing_pause = Some(true);
                s.select_chat(written, cx);
                assert_eq!(
                    s.current_draft().unwrap().input.read(cx).text(),
                    "Keep this"
                );
                assert_eq!(s.conversation.drafts.len(), 4);
                s.select_chat(Uuid::new_v4(), cx);
                s.connect(
                    Profile::remote("Other", "https://home.example").unwrap(),
                    cx,
                );
                s.load = None;
                assert_eq!(s.conversation.drafts.len(), 4);
            })
        });
    }

    #[gpui::test]
    fn deletion_forgets_an_outstanding_send_even_if_settings_cannot_be_saved(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.select_chat(chat, cx);
            server
                .profiles
                .pending_requests
                .entry(LOCAL.into())
                .or_default()
                .insert(chat, crate::profiles::PendingSend::NewTurn(Uuid::new_v4()));
            // A settings file cannot replace a directory.
            server.settings = Some(directory.path().to_owned());
            server.apply(Update::ChatDeleted(chat), cx);
            server
        });
        cx.update(|_, app| {
            let server = view.read(app);
            assert!(server.config_error.is_some());
            assert_ne!(server.chat, Some(chat));
            assert!(server.pending_request(LOCAL, chat).is_none());
            assert!(!server.profiles.locations.contains_key(LOCAL));
            assert!(
                !server
                    .conversation
                    .drafts
                    .contains_key(&(LOCAL.into(), chat))
            );
        });
    }

    #[gpui::test]
    fn deleting_the_open_chat_clears_its_transcript_and_leaves_other_chats(
        cx: &mut TestAppContext,
    ) {
        use gpui::Modifiers;
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.sidebar_expanded = Some(true);
            server.select_chat(chat, cx);
            server.apply(
                Update::Snapshot {
                    chats: vec![
                        SavedChat {
                            chat_id: chat,
                            root_agent_id: 2,
                            title: Some("Old report".into()),
                            latest_run_id: None,
                            latest_status: None,
                            pending_action: None,
                        },
                        SavedChat {
                            chat_id: other,
                            root_agent_id: 1,
                            title: Some("Other chat".into()),
                            latest_run_id: None,
                            latest_status: None,
                            pending_action: None,
                        },
                    ],
                    runs: vec![run(2)],
                    approvals: vec![],
                    artifacts: vec![],
                },
                cx,
            );
            server.client = Some(Daemon::new(&Profile::local(), None, None).unwrap());
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let delete = "delete-chat-00000000-0000-0000-0000-000000000001";
        let button = cx.debug_bounds(delete).unwrap();
        let selected = cx
            .debug_bounds("chat-row-00000000-0000-0000-0000-000000000001")
            .unwrap();
        let unselected = cx
            .debug_bounds("chat-row-00000000-0000-0000-0000-000000000002")
            .unwrap();
        let title = cx
            .debug_bounds("chat-00000000-0000-0000-0000-000000000001")
            .unwrap();
        assert_eq!(selected.size, unselected.size);
        assert_eq!(button.center().y, selected.center().y);
        assert_eq!(button.right() + px(space::XS), selected.right());
        assert!(title.right() <= button.left());
        cx.simulate_click(button.center(), Modifiers::default());
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(cx.debug_bounds(delete).is_some());
        assert!(cx.debug_bounds("reply-2").is_some());

        cx.update(|_, app| {
            view.update(app, |server, cx| {
                server.client = None;
                let key = (server.active.url.clone(), chat);
                server.conversation.deletions.insert(
                    key.clone(),
                    ChatDeletion {
                        saved: server.chats[0].clone(),
                        index: 0,
                        sidebar_selected: true,
                        phase: DeletionPhase::Confirming,
                    },
                );
                server.begin_chat_deletion(&key, cx);
                server.apply(Update::ChatDeleted(chat), cx);
                assert!(!server.chat_deleting(chat));
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("reply-2").is_none());
        cx.update(|_, app| {
            let server = view.read(app);
            assert_ne!(server.chat, Some(chat));
            assert_eq!(
                server
                    .chats
                    .iter()
                    .map(|saved| saved.chat_id)
                    .collect::<Vec<_>>(),
                [other]
            );
            assert!(
                !server
                    .conversation
                    .drafts
                    .contains_key(&(LOCAL.to_owned(), chat))
            );
        });
    }

    #[gpui::test]
    fn sidebar_delete_bounces_and_collapses_only_after_success(cx: &mut TestAppContext) {
        const ROW: &str = "chat-row-00000000-0000-0000-0000-000000000001";
        const NEXT: &str = "chat-row-00000000-0000-0000-0000-000000000002";
        const BUTTON: &str = "delete-chat-00000000-0000-0000-0000-000000000001";
        const GLYPH: &str = "trash-glyph-00000000-0000-0000-0000-000000000001";
        let directory = tempfile::tempdir().unwrap();
        let chat = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let settings = directory.path().join("settings.json");
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(settings), cx);
            server.load = None;
            server.sidebar_expanded = Some(true);
            server.select_chat(chat, cx);
            server.apply(
                Update::Snapshot {
                    chats: [(chat, 2, "Selected"), (other, 1, "Next")]
                        .into_iter()
                        .map(|(chat_id, run_id, title)| SavedChat {
                            chat_id,
                            root_agent_id: run_id,
                            title: Some(title.into()),
                            latest_run_id: Some(run_id),
                            latest_status: Some("completed".into()),
                            pending_action: None,
                        })
                        .collect(),
                    runs: vec![run(2)],
                    approvals: vec![],
                    artifacts: vec![],
                },
                cx,
            );
            server
        });
        let advance = |cx: &mut gpui::VisualTestContext, millis| {
            cx.executor().advance_clock(Duration::from_millis(millis));
            cx.update(|window, app| window.draw(app).clear(app));
            cx.run_until_parked();
        };
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.update(|window, app| {
            app.set_reduce_motion(false);
            view.update(app, |server, cx| {
                server.client = Some(Daemon::new(&Profile::local(), None, None).unwrap());
                cx.notify();
            });
            window.draw(app).clear(app);
        });
        let button = cx.debug_bounds(BUTTON).unwrap();
        let started = cx.debug_bounds(GLYPH).unwrap().center().y;
        assert!(started > button.center().y);
        advance(cx, 450);
        assert_eq!(cx.debug_bounds(BUTTON), Some(button));
        assert!((cx.debug_bounds(GLYPH).unwrap().center().y - button.center().y).abs() <= px(1.));
        let next_top = cx.debug_bounds(NEXT).unwrap().top();
        let row_height = cx.debug_bounds(ROW).unwrap().size.height;

        let key = (LOCAL.to_owned(), chat);
        let begin = |server: &mut Servers, cx: &mut Context<Servers>| {
            server.conversation.deletions.insert(
                key.clone(),
                ChatDeletion {
                    saved: server.chats[0].clone(),
                    index: 0,
                    sidebar_selected: true,
                    phase: DeletionPhase::Confirming,
                },
            );
            server.begin_chat_deletion(&key, cx);
        };
        cx.update(|_, app| view.update(app, begin));
        advance(cx, 100);
        cx.update(|window, app| {
            view.update(app, |server, cx| {
                let frame = server.chat_deletion_frame(chat, window, cx).unwrap();
                assert!(frame.lid > 0.9);
                assert_eq!(frame.remaining, 1.);
                server.finish_chat_deletion_request(&key, Some(Err(anyhow::anyhow!("retry"))), cx);
                assert!(server.can_delete_chat(chat));
                assert_eq!(server.chats[0].chat_id, chat);
                begin(server, cx);
                server.client = None;
                server.apply(Update::ChatDeleted(chat), cx);
                assert_eq!(server.chats[0].chat_id, other);
            });
        });
        advance(cx, 100);
        assert_eq!(cx.debug_bounds(ROW).unwrap().size.height, row_height);
        advance(cx, 210);
        let collapsing = cx.debug_bounds(ROW).unwrap().size.height;
        assert!(collapsing < row_height && collapsing > px(0.));
        assert!(cx.debug_bounds(NEXT).unwrap().top() < next_top);
        advance(cx, 140);
        assert!(cx.debug_bounds(ROW).is_none());
        assert!(cx.debug_bounds(BUTTON).is_none());
        cx.update(|_, app| assert!(!view.read(app).chat_deleting(chat)));

        let other_key = (LOCAL.to_owned(), other);
        cx.update(|_, app| {
            view.update(app, |server, cx| {
                server.select_chat(other, cx);
                server.show_chat_history(cx);
                server.conversation.deletions.insert(
                    other_key.clone(),
                    ChatDeletion {
                        saved: server.chats[0].clone(),
                        index: 0,
                        sidebar_selected: false,
                        phase: DeletionPhase::Confirming,
                    },
                );
                server.begin_chat_deletion(&other_key, cx);
                server.finish_chat_deletion_request(&other_key, Some(Ok(())), cx);
                assert!(server.history.is_some());
                assert!(server.chats.is_empty());
            });
        });
        let history_row = "history-00000000-0000-0000-0000-000000000002";
        advance(cx, 300);
        assert!(cx.debug_bounds(history_row).is_some());
        advance(cx, 150);
        assert!(cx.debug_bounds(history_row).is_none());
    }

    fn copy_drag(
        v: &mut VisualTestContext,
        from: gpui::Point<gpui::Pixels>,
        to: gpui::Point<gpui::Pixels>,
    ) -> String {
        use gpui::{ClipboardItem, Modifiers, MouseButton};
        let draw = |v: &mut VisualTestContext| v.update(|window, app| window.draw(app).clear(app));
        v.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("unchanged".into())));
        v.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        draw(v);
        v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        draw(v);
        v.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(v);
        v.simulate_keystrokes("ctrl-c");
        v.update(|_, app| {
            app.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap()
        })
    }

    // Exercise the real window selection layer, which add_window_view omits.
    fn selection_window(
        cx: &mut TestAppContext,
        prepare: impl FnOnce(&mut Servers, &mut Context<Servers>),
    ) -> (VisualTestContext, Entity<Servers>) {
        let (window, servers) = cx.update(|app| {
            gpui::init(app);
            app.set_reduce_motion(true);
            crate::input::bind(app);
            gpui::open_window(gpui::WindowOptions::default(), app, |_, app| {
                app.new(|cx| {
                    let mut server = Servers::with_settings(Runtime::new().unwrap(), None, cx);
                    server.load = None;
                    server.chat = Some(Uuid::new_v4());
                    prepare(&mut server, cx);
                    server
                })
            })
            .unwrap()
        });
        let view = VisualTestContext::from_window(window, cx);
        view.simulate_resize(size(px(1180.), px(745.)));
        view.run_until_parked();
        (view, servers)
    }

    #[gpui::test]
    fn drag_and_copy_chat_text(cx: &mut TestAppContext) {
        use gpui::{ClipboardItem, Modifiers};
        const REPLY: &str = "[Read the guide](https://example.com/guide) and compare **café**.\n\nThen run `cargo test`.";
        let (mut view, _) = selection_window(cx, |server, cx| {
            let mut turn = run(1);
            turn.task = "Compare two options".into();
            turn.activity.push(crate::connection::Activity {
                sequence: 1,
                text: Some("  <tag> & café\n    **both** options".into()),
                tool: None,
                child_run: None,
            });
            turn.outcome = Some(REPLY.into());
            let mut worker = run(2);
            worker.parent_agent_id = Some(1);
            worker.agent_id = 2;
            worker.spawned_by_run_id = Some(1);
            worker.task = "Independent assignment".into();
            worker.outcome = Some("```\n    return value;\n```".into());
            server.apply(snapshot(vec![turn, worker]), cx);
            server.open_panel(Panel::Child(2), cx);
        });
        let draw = |v: &mut VisualTestContext| v.update(|window, app| window.draw(app).clear(app));
        draw(&mut view);
        let prompt = view.debug_bounds("prompt-1").unwrap();
        let reply = view.debug_bounds("reply-1").unwrap();
        let composer = view.debug_bounds("composer").unwrap();
        view.simulate_click(composer.center(), Modifiers::default());

        let prompt_start = point(prompt.left() + px(1.), prompt.top() + px(10.));
        let prompt_end = point(prompt.left() + px(47.), prompt_start.y);
        let partial = copy_drag(&mut view, prompt_end, prompt_start);
        assert!(
            "Compare two options".starts_with(&partial) && (2..10).contains(&partial.len()),
            "{partial:?}"
        );

        let reply_start = point(reply.left() + px(1.), reply.top() + px(10.));
        let reply_end = point(reply.left() + px(240.), reply.bottom() - px(9.));
        let text = copy_drag(&mut view, reply_start, reply_end);
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>().join(" "),
            "Read the guide and compare café. Then run cargo test."
        );
        assert!(text.contains('\n'));
        assert!(cx.opened_url().is_none());
        let both = copy_drag(&mut view, prompt_start, reply_end);
        assert!(!both.contains("Independent"), "{both:?}");
        assert!(
            both.contains("Nori") && both.contains("Complete"),
            "{both:?}"
        );
        assert!(
            both.starts_with("Compare two options") && both.ends_with("Then run cargo test."),
            "{both:?}"
        );
        view.simulate_click(
            point(reply_start.x + px(15.), reply_start.y),
            Modifiers::default(),
        );
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://example.com/guide")
        );
        let code = view.debug_bounds("child-reply-2").unwrap();
        let from = point(code.left() + px(13.), code.center().y);
        let to = point(code.right() - px(8.), code.center().y);
        assert_eq!(copy_drag(&mut view, from, to), "    return value;");
        #[cfg(target_os = "macos")]
        {
            view.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string(String::new())));
            view.simulate_keystrokes("cmd-c");
            let code = view.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(code.as_deref(), Some("    return value;"));
        }
        view.simulate_click(composer.center(), Modifiers::default());
        view.simulate_input("draft café");
        view.simulate_keystrokes("shift-left shift-left shift-left shift-left ctrl-c");
        let draft = view.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(draft.as_deref(), Some("café"));

        // Dragging across the step count must neither copy the focused draft
        // nor open the activity log. A normal click should still open it.
        let toggle = view.debug_bounds("activity-1").unwrap();
        let start = point(toggle.left() + px(21.), toggle.center().y);
        let end = point(toggle.right() - px(4.), toggle.center().y);
        assert_eq!(copy_drag(&mut view, start, end), "1 step");
        assert!(view.debug_bounds("activity-progress-1-1").is_none());
        view.simulate_click(toggle.center(), Modifiers::default());
        view.run_until_parked();
        draw(&mut view);
        let progress = view.debug_bounds("activity-progress-1-1").unwrap();
        let start = point(progress.left() + px(0.1), progress.top() + px(8.));
        let end = point(progress.right() - px(1.), progress.bottom() - px(8.));
        assert_eq!(
            copy_drag(&mut view, start, end),
            "  <tag> & café\n    **both** options"
        );
        for (button, original) in [
            ("copy-prompt-1", "Compare two options"),
            ("copy-reply-1", REPLY),
            ("copy-prompt-2", "Independent assignment"),
            ("copy-reply-2", "```\n    return value;\n```"),
        ] {
            let bounds = view.debug_bounds(button).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            let copied =
                view.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(copied.as_deref(), Some(original), "{button}");
        }
    }

    #[gpui::test]
    fn typing_after_copy_and_server_switch_updates_only_the_visible_draft(cx: &mut TestAppContext) {
        let remote = Profile::remote("Second", "https://second.example").unwrap();
        let (mut view, servers) = selection_window(cx, |s, cx| {
            s.apply(snapshot(vec![run(1)]), cx);
            // Even the same chat id on two servers must have independent drafts.
            for profile in [Profile::local(), remote.clone()] {
                s.profiles.locations.insert(
                    profile.url,
                    ChatLocation {
                        chat_id: s.chat.unwrap(),
                        inspected_child: None,
                    },
                );
            }
        });
        let switch = |view: &mut VisualTestContext, profile| {
            view.update(|_, app| {
                servers.update(app, |s, cx| {
                    s.connect(profile, cx);
                    s.load = None;
                    s.apply(snapshot(vec![run(1)]), cx);
                })
            });
            view.run_until_parked();
        };
        let type_in_draft = |view: &mut VisualTestContext, text: &str, expected: &str| {
            let composer = view.debug_bounds("composer").unwrap();
            view.simulate_click(composer.center(), Default::default());
            view.simulate_input(text);
            view.update(|window, app| {
                let field = &servers.read(app).current_draft().unwrap().input;
                assert!(field.focus_handle(app).is_focused(window));
                assert_eq!(field.read(app).text(), expected);
            });
        };
        type_in_draft(&mut view, "local", "local");
        switch(&mut view, remote.clone());
        type_in_draft(&mut view, "remote", "remote");
        switch(&mut view, Profile::local());
        let prompt = view.debug_bounds("prompt-1").unwrap();
        let start = point(prompt.left() + px(1.), prompt.top() + px(10.));
        let end = point(prompt.right() - px(1.), start.y);
        assert_eq!(copy_drag(&mut view, start, end), run(1).task);
        type_in_draft(&mut view, " again", "local again");
        switch(&mut view, remote);
        type_in_draft(&mut view, " again", "remote again");
    }

    #[gpui::test]
    fn drag_and_copy_saved_chat_without_opening_it(cx: &mut TestAppContext) {
        let id = Uuid::from_u128(2);
        let (mut view, _) = selection_window(cx, |server, cx| {
            server.sidebar_expanded = Some(true);
            server.apply(snapshot(vec![run(1)]), cx);
            server.chats.push(SavedChat {
                chat_id: id,
                root_agent_id: 2,
                title: Some("Other chat".into()),
                latest_run_id: None,
                latest_status: None,
                pending_action: None,
            });
        });
        let row = view
            .debug_bounds("chat-title-00000000-0000-0000-0000-000000000002")
            .unwrap();
        let start = point(row.left() + px(0.1), row.center().y);
        let end = point(row.right() - px(4.), row.center().y);
        assert_eq!(copy_drag(&mut view, start, end), "Other chat");
        assert!(view.debug_bounds("prompt-1").is_some());
        view.simulate_click(row.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(view.debug_bounds("prompt-1").is_none());
    }

    #[gpui::test]
    fn drag_and_copy_comparison_and_choice(cx: &mut TestAppContext) {
        use wakefold_chat_ui::{Choice, ChoiceOption, Comparison, ComparisonRow};
        let mut turn = run(1);
        turn.status = "waiting".into();
        turn.outcome = None;
        turn.ui_blocks = vec![
            Block::Comparison {
                comparison: Comparison {
                    id: "trips".into(),
                    title: "Itineraries".into(),
                    columns: vec!["North".into(), "South".into()],
                    rows: vec![ComparisonRow {
                        criterion: "Fare".into(),
                        values: vec!["€20".into(), "€30".into()],
                    }],
                },
            },
            Block::Choice {
                wait_id: "plan".into(),
                selected: None,
                choice: Choice {
                    question: "Which route?".into(),
                    options: vec![
                        ChoiceOption {
                            id: "a".into(),
                            label: "Go north".into(),
                        },
                        ChoiceOption {
                            id: "b".into(),
                            label: "Go south".into(),
                        },
                    ],
                },
            },
        ];
        let (mut view, _) = selection_window(cx, |server, cx| {
            server.apply(snapshot(vec![turn]), cx);
        });
        let row = view.debug_bounds("comparison-row-1-1").unwrap();
        let start = point(row.left() + px(1.), row.center().y);
        let end = point(row.right() - px(1.), row.center().y);
        let text = copy_drag(&mut view, start, end);
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            ["Fare", "€20", "€30"]
        );
        let option = view.debug_bounds("choice-plan-a").unwrap();
        let start = point(option.left() + px(13.), option.center().y);
        let end = point(option.right() - px(13.), option.center().y);
        assert_eq!(copy_drag(&mut view, start, end), "Go north");
    }

    #[gpui::test]
    fn nori_works_through_a_run_and_celebrates_the_answer(cx: &mut TestAppContext) {
        use crate::nori::{Action, Activity, Expression};
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![run(1)]), cx);
            server
        });
        let step = |cx: &mut VisualTestContext, id, status: &str| {
            cx.update(|_, app| {
                view.update(app, |s, cx| {
                    let mut second = run(id);
                    second.status = status.into();
                    if status == "runnable" {
                        second.outcome = None;
                    }
                    s.apply(snapshot(vec![run(1), second]), cx);
                    let nori = s.portrait.read(cx);
                    (
                        nori.intent().activity,
                        nori.intent().expression,
                        nori.playing(),
                    )
                })
            })
        };
        // Opening a finished chat sets Nori's mood without a reaction.
        let opened = cx.update(|_, app| {
            let nori = view.read(app).portrait.read(app);
            (
                nori.intent().activity,
                nori.intent().expression,
                nori.playing(),
            )
        });
        assert_eq!(opened, (Activity::Stopped, Expression::Happy, None));
        step(cx, 2, "runnable");
        assert_eq!(
            step(cx, 2, "paused"),
            (Activity::Paused, Expression::Neutral, None)
        );
        assert_eq!(step(cx, 2, "runnable").0, Activity::Working);
        assert_eq!(
            step(cx, 2, "stopped"),
            (Activity::Stopped, Expression::Neutral, None),
            "stopping should leave the sheet neutral"
        );
        assert_eq!(
            step(cx, 3, "runnable"),
            (
                Activity::Working,
                Expression::Neutral,
                Some(Action::Acknowledge)
            )
        );
        assert_eq!(
            step(cx, 3, "completed"),
            (
                Activity::Stopped,
                Expression::Happy,
                Some(Action::Celebrate)
            )
        );
    }

    #[gpui::test]
    fn watched_events_drive_the_portrait_and_distinguish_each_agents_wait(cx: &mut TestAppContext) {
        use crate::{
            connection::EventBody,
            nori::{Activity, Expression},
        };
        use serde_json::json;
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            let mut root = run(1);
            root.status = "runnable".into();
            root.outcome = None;
            root.latest_event = "startup_context".into();
            let mut child = root.clone();
            child.run_id = 2;
            child.agent_id = 2;
            child.parent_agent_id = Some(1);
            child.spawned_by_run_id = Some(1);
            child.status = "waiting".into();
            child.latest_event = "wait_started".into();
            let mut initial = snapshot(vec![root, child]);
            if let Update::Snapshot { approvals, .. } = &mut initial {
                approvals.push(Approval {
                    agent_id: 2,
                    wait: json!({"on":"Approval"}),
                });
            }
            server.apply(initial, cx);
            server
        });
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                assert_eq!(s.phase(&s.runs[0]).label(), "Queued");
                assert!(s.phase(&s.runs[0]).shows_spinner());
                assert_eq!(s.portrait.read(cx).intent().activity, Activity::Waiting);
                assert_eq!(s.phase(&s.runs[1]).label(), "Waiting for your approval");
                assert!(!s.phase(&s.runs[1]).shows_spinner());
                for (index, (kind, data, label)) in [
                    ("model_call_requested", json!(null), "Thinking"),
                    (
                        "tool_call_started",
                        json!({"call":{"name":"mailbox.receive"}}),
                        "Waiting for a message",
                    ),
                    (
                        "wait_started",
                        json!({"on":{"MailboxMessage":{"from_agent_id":2}}}),
                        "Waiting for a message",
                    ),
                    ("woken", json!({"wait_id":"mail"}), "Thinking"),
                    (
                        "wait_started",
                        json!({"on":{"ToolApproval":{"tool_name":"artifacts.publish"}}}),
                        "Waiting for your approval",
                    ),
                    ("run_failed", json!("The run ended."), "Failed"),
                ]
                .into_iter()
                .enumerate()
                {
                    s.apply(
                        Update::Event(Event {
                            sequence: index as u64 + 1,
                            run_id: 1,
                            event: EventBody {
                                kind: kind.into(),
                                data,
                            },
                        }),
                        cx,
                    );
                    let phase = s.phase(&s.runs[0]);
                    assert_eq!(phase.label(), label);
                    assert_eq!(
                        phase.shows_spinner(),
                        matches!(label, "Thinking" | "Waiting for a message")
                    );
                    let intent = s.portrait.read(cx).intent();
                    assert_eq!(intent.tool, kind == "tool_call_started");
                    assert_eq!(intent.attentive, label == "Waiting for your approval");
                    assert_eq!(intent, &s.phase(&s.runs[0]).intent(&s.runs[0]));
                }
                assert_eq!(
                    s.portrait.read(cx).intent().expression,
                    Expression::Concerned
                );
            })
        });
    }

    #[gpui::test]
    fn report_starter_fills_an_editable_draft(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(dir.path().join("settings.json")),
                cx,
            );
            s.load = None;
            s.apply(snapshot(vec![]), cx);
            s
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let button = cx.debug_bounds("create-report").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.simulate_input("library visits");
        cx.run_until_parked();
        cx.update(|_, app| {
            let draft = view.read(app).current_draft().unwrap();
            assert_eq!(
                draft.input.read(app).text(),
                "Create a report about library visits"
            );
            assert!(!draft.sending);
        });
    }

    #[gpui::test]
    fn nori_reads_along_as_the_person_types_a_first_message(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.apply(snapshot(vec![]), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let gaze = |cx: &mut VisualTestContext| {
            cx.update(|_, app| {
                let intent = view.read(app).character.read(app).intent().clone();
                (intent.attentive, intent.looking_at.x)
            })
        };
        // The first snapshot opens a draft with focus, even before a sidebar click.
        let (attentive, start) = gaze(cx);
        assert!(attentive);
        cx.simulate_input("Plan a three day trip to Kyoto in spring");
        cx.run_until_parked();
        let (_, end) = gaze(cx);
        assert!(
            end > start + 0.2,
            "the eyes follow the caret: {start} -> {end}"
        );
    }

    #[gpui::test]
    fn nori_hops_from_the_welcome_into_the_first_turn(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![]), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let welcome = cx.update(|_, app| view.read(app).character.entity_id());
        cx.update(|_, app| view.update(app, |s, cx| s.apply(snapshot(vec![run(1)]), cx)));
        cx.run_until_parked();
        cx.update(|_, app| {
            let s = view.read(app);
            // The welcome's own Nori is the one in flight, or already the turn's.
            let flying = s.character.entity_id() == welcome && s.character.read(app).travelling();
            let landed = s.portrait.entity_id() == welcome;
            assert!(flying || landed);
        });
    }

    #[gpui::test]
    fn opening_a_chat_with_turns_does_not_hop(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![run(1)]), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        cx.update(|_, app| assert!(!view.read(app).character.read(app).travelling()));
    }

    #[test]
    fn only_content_that_arrives_after_opening_pops_in() {
        let mut conversation = Conversation::default();
        conversation.settle(["turn-1".to_owned()]);
        assert!(!conversation.arriving("turn-1".into()));
        assert!(conversation.arriving("turn-2".into()));
        // Still arriving when it is drawn again during its entrance.
        assert!(conversation.arriving("turn-2".into()));
        conversation.reset_view();
        assert!(conversation.arriving("turn-1".into()));
    }

    #[gpui::test]
    fn agent_bars_open_in_place_and_close_independently(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut root = run(1);
        root.status = "runnable".into();
        root.outcome = None;
        let mut first = root.clone();
        first.run_id = 2;
        first.agent_id = 2;
        first.parent_agent_id = Some(1);
        first.spawned_by_run_id = Some(1);
        first.task = "Check the budget and confirm the dates ".repeat(12);
        let mut second = first.clone();
        second.run_id = 3;
        second.agent_id = 3;
        second.status = "waiting".into();
        second.latest_event = "wait_started".into();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(dir.path().join("settings.json")),
                cx,
            );
            s.load = None;
            s.sidebar_expanded = Some(false);
            s.chat = Some(Uuid::new_v4());
            s.apply(snapshot(vec![root.clone()]), cx);
            s
        });
        cx.simulate_resize(size(px(660.), px(745.)));
        let update = |cx: &mut VisualTestContext, first: &Run, second: &Run| {
            cx.update(|_, app| {
                view.update(app, |s, cx| {
                    s.apply(
                        snapshot(vec![root.clone(), first.clone(), second.clone()]),
                        cx,
                    );
                    cx.notify();
                })
            });
            cx.run_until_parked();
        };
        let advance = |cx: &mut VisualTestContext, millis| {
            cx.executor().advance_clock(Duration::from_millis(millis));
            cx.update(|window, app| {
                window.simulate_next_frame(app);
                window.draw(app).clear(app);
            });
            cx.run_until_parked();
        };

        update(cx, &first, &second);
        advance(cx, 80);
        let watching = |cx: &mut VisualTestContext| {
            cx.update(|_, app| view.read(app).portrait.read(app).watching_agent())
        };
        assert!(!watching(cx));
        let opening = cx.debug_bounds("agent-bar-2").unwrap();
        assert!(opening.size.height > cx.debug_bounds("agent-bar-3").unwrap().size.height);
        advance(cx, 260);
        let a = cx.debug_bounds("agent-bar-2").unwrap();
        let b = cx.debug_bounds("agent-bar-3").unwrap();
        assert!(a.size.height > opening.size.height);
        assert_eq!(a.size, b.size);
        assert_eq!(a.left(), b.left());
        assert_eq!(a.bottom(), b.top());
        assert!(
            cx.debug_bounds("child-name-2").unwrap().right()
                < cx.debug_bounds("child-status-2").unwrap().left()
        );
        assert!(cx.debug_bounds("child-task-2").unwrap().right() <= a.right());

        first.status = "completed".into();
        first.outcome = Some("Verified".into());
        update(cx, &first, &second);
        advance(cx, 240);
        assert!(watching(cx));
        let closing = cx.debug_bounds("agent-bar-2").unwrap();
        assert!(closing.size.height < a.size.height);
        assert_eq!(cx.debug_bounds("agent-bar-3").unwrap().size, b.size);
        update(cx, &first, &second);
        advance(cx, 160);
        assert!(cx.debug_bounds("child-2").is_none());
        assert_eq!(cx.debug_bounds("agent-bar-3").unwrap(), a);
        let activity = cx.debug_bounds("activity-1").unwrap();
        cx.simulate_click(activity.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("child-result-2").is_some());
        assert!(cx.debug_bounds("child-3").is_some());
        assert!(cx.debug_bounds("child-result-3").is_none());

        cx.update(|_, app| app.set_reduce_motion(true));
        second.status = "stopped".into();
        update(cx, &first, &second);
        assert!(cx.debug_bounds("child-3").is_none());
        assert!(cx.debug_bounds("child-result-3").is_some());
        assert!(!watching(cx));
    }

    #[gpui::test]
    fn activity_collapses_after_completion_and_reopens_to_the_saved_agents(
        cx: &mut TestAppContext,
    ) {
        use crate::connection::Activity;
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let mut root = run(1);
        root.activity = vec![
            Activity {
                sequence: 2,
                text: Some("I’ll verify the totals.".into()),
                tool: None,
                child_run: None,
            },
            Activity {
                sequence: 3,
                text: None,
                tool: Some("agents.spawn".into()),
                child_run: None,
            },
            Activity {
                sequence: 4,
                text: None,
                tool: None,
                child_run: Some(2),
            },
        ];
        let mut child = run(2);
        child.agent_id = 2;
        child.parent_agent_id = Some(1);
        child.spawned_by_run_id = Some(1);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            let mut active = root.clone();
            active.status = "runnable".into();
            active.outcome = None;
            let mut live_child = child.clone();
            live_child.status = "runnable".into();
            live_child.outcome = None;
            server.apply(snapshot(vec![active, live_child]), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let author = cx.debug_bounds("author-1").unwrap();
        let phase = cx.debug_bounds("phase-1").unwrap();
        let summary = cx.debug_bounds("activity-1").unwrap();
        assert!(author.right() < phase.left() && phase.right() < summary.left());
        assert!((author.center().y - phase.center().y).abs() <= px(1.));
        assert!(cx.debug_bounds("events-1").is_none());
        assert!(cx.debug_bounds("composer-status").is_none());
        assert!(cx.debug_bounds("activity-progress-1-2").is_some());
        assert!(cx.debug_bounds("child-2").is_some());

        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.apply(snapshot(vec![root, child]), cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("composer-status").is_some());
        assert!(cx.debug_bounds("activity-progress-1-2").is_none());
        assert!(cx.debug_bounds("child-2").is_none());
        let disclosure = cx.debug_bounds("activity-1").unwrap();
        cx.simulate_click(disclosure.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-progress-1-2").is_some());
        let card = cx.debug_bounds("child-result-2").unwrap();
        cx.simulate_click(card.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("child-panel").is_some());
        let assignment = cx.debug_bounds("child-assignment").unwrap();
        let copy = cx.debug_bounds("copy-prompt-2").unwrap();
        assert!(copy.left() > assignment.right());
        assert!((copy.center().y - assignment.center().y).abs() <= px(1.));
        cx.update(|_, app| {
            let server = view.read(app);
            assert_eq!(server.dock.active, Some(Panel::Child(2)));
            assert_eq!(server.child_name(&server.runs[1]), "Lumen");
        });
    }

    #[test]
    fn nearby_launches_anchor_at_the_first_child_and_new_work_starts_a_new_group() {
        let mut root = run(1);
        root.activity = serde_json::from_value(serde_json::json!([
            {"sequence": 1, "tool": "agents.spawn"},
            {"sequence": 2, "child_run": 2},
            {"sequence": 3, "text": "I’ll check a second source."},
            {"sequence": 4, "tool": "agents.spawn"},
            {"sequence": 5, "child_run": 3},
            {"sequence": 6, "tool": "mailbox.receive"},
            {"sequence": 7, "text": "I’ll verify the combined result."},
            {"sequence": 8, "tool": "agents.spawn"},
            {"sequence": 9, "child_run": 4}
        ]))
        .unwrap();
        let children = [run(2), run(3), run(4)];
        let refs: Vec<_> = children.iter().collect();
        let entries = activity::timeline(&root, &refs);
        let [
            activity::Entry::Children(first),
            activity::Entry::Progress(3, _),
            activity::Entry::Progress(7, _),
            activity::Entry::Children(second),
        ] = entries.as_slice()
        else {
            panic!("expected two groups with the progress updates in sequence");
        };
        assert_eq!(
            first.iter().map(|child| child.run_id).collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(
            second.iter().map(|child| child.run_id).collect::<Vec<_>>(),
            [4]
        );
    }

    #[gpui::test]
    fn a_search_hit_overrides_bottom_follow_on_open_and_in_the_current_chat(
        cx: &mut TestAppContext,
    ) {
        use wakefold_chat_ui::search::Source;
        let dir = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.open_search_hit(chat, 8, Source::Reply, cx);
            assert!(server.conversation.transcript.pending_hit.is_some());
            server.apply(snapshot((1..=50).map(run).collect()), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let list = cx.update(|_, app| view.read(app).conversation.transcript.list.clone());
        assert_eq!(list.logical_scroll_top().item_ix, 7);
        assert!(cx.debug_bounds("matched-turn-8").is_some());
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.open_panel(Panel::Artifacts, cx);
                s.open_search_hit(chat, 21, Source::Prompt, cx)
            })
        });
        cx.run_until_parked();
        assert!(cx.update(|_, app| view.read(app).dock.active.is_none()));
        assert_eq!(list.logical_scroll_top().item_ix, 20);
        assert!(cx.debug_bounds("matched-turn-21").is_some());
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.apply(snapshot((1..=51).map(run).collect()), cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(list.logical_scroll_top().item_ix, 20);
    }

    #[gpui::test]
    fn scrolling_long_chat_only_renders_nearby_turns(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let path = dir.path().join("settings.json");
            let mut server = Servers::with_settings(Runtime::new().unwrap(), Some(path), cx);
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot((1..=100).map(run).collect()), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let list = cx.update(|_, app| view.read(app).conversation.transcript.list.clone());
        let gap_to_bottom = |list: &ListState| {
            list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y
        };
        assert!(
            gap_to_bottom(&list).abs() < px(1.),
            "gap {:?}",
            gap_to_bottom(&list)
        );
        let position = cx.debug_bounds("conversation").unwrap().center();
        let wheel = |cx: &mut VisualTestContext, dy: f32, phase| {
            cx.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                touch_phase: phase,
                ..Default::default()
            })
        };

        TURNS_RENDERED.with(|count| count.set(0));
        for _ in 0..20 {
            wheel(cx, 38., TouchPhase::Moved);
        }
        let rendered = TURNS_RENDERED.with(|count| count.get());
        assert!(
            (1..400).contains(&rendered),
            "turns rebuilt during 20 scroll updates: {rendered}"
        );
        assert!((gap_to_bottom(&list) - px(760.)).abs() < px(1.));

        let before = list.logical_scroll_top();
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let mut runs = s.runs.clone();
                runs.push(run(101));
                s.apply(snapshot(runs), cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(list.logical_scroll_top().item_ix, before.item_ix);
        assert_eq!(
            list.logical_scroll_top().offset_in_item,
            before.offset_in_item
        );

        let track = cx.debug_bounds("chat-scrollbar").unwrap();
        cx.simulate_click(
            point(track.right() - px(6.), track.top() + px(1.)),
            Default::default(),
        );
        cx.run_until_parked();
        assert_eq!(list.scroll_px_offset_for_scrollbar().y, px(0.));

        cx.simulate_click(
            point(track.right() - px(6.), track.bottom() - px(1.)),
            Default::default(),
        );
        cx.run_until_parked();
        assert!(
            gap_to_bottom(&list).abs() < px(1.),
            "gap {:?}",
            gap_to_bottom(&list)
        );
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let mut runs = s.runs.clone();
                runs.push(run(102));
                s.apply(snapshot(runs), cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(
            gap_to_bottom(&list).abs() < px(1.),
            "gap {:?}",
            gap_to_bottom(&list)
        );
        assert!(cx.debug_bounds("activity-102").is_some());
    }
}
