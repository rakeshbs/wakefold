//! Chat commands and presentation for the selected daemon.
use super::*;
use crate::connection::ChatMessage;
use gpui::{PromptButton, PromptLevel, Stateful};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
thread_local! { static TURNS_RENDERED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) struct Draft {
    pub(super) input: Entity<TextInput>,
    sending: bool,
    error: Option<String>,
}

#[derive(Default)]
pub(super) struct Conversation {
    drafts: BTreeMap<(String, Uuid), Draft>,
    decisions: BTreeSet<(String, String)>,
    deletions: BTreeSet<(String, Uuid, i64, ChatMessage)>,
    activity_expanded: BTreeMap<i64, bool>,
    show_events: bool,
    tool_detail: Option<(i64, u64)>,
    loaded: bool,
    /// When each turn, reply and file first appeared, so arrivals animate
    /// once instead of every time they scroll back into view.
    revealed: std::cell::RefCell<BTreeMap<String, std::time::Instant>>,
    pub(super) transcript: super::transcript::Transcript,
}
/// Turns and the composer share a readable line length on wide windows.
const CHAT_WIDTH: f32 = 760.;

pub(super) fn follow_if_near_bottom(scroll: &gpui::ScrollHandle) {
    if scroll.max_offset().y + scroll.offset().y < px(100.) {
        scroll.scroll_to_bottom();
    }
}

impl Conversation {
    pub(super) fn follow_if_near_bottom(&self) {
        self.transcript.follow_if_near_bottom();
    }

    pub(super) fn reset_view(&mut self) {
        self.activity_expanded.clear();
        self.show_events = false;
        self.tool_detail = None;
        self.loaded = false;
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
}

/// The arrival key for an approval card, so it shakes once when it appears.
fn approval_key(approval: &Approval) -> Option<String> {
    Some(format!("approval-{}", approval.wait["id"].as_str()?))
}

/// How long new content keeps its entrance if it remounts mid-animation.
const ARRIVAL: std::time::Duration = std::time::Duration::from_millis(1500);

impl Servers {
    fn draft_key(&self) -> Option<(String, Uuid)> {
        Some((self.active.url.clone(), self.chat?))
    }
    pub(super) fn current_draft(&self) -> Option<&Draft> {
        self.conversation.drafts.get(&self.draft_key()?)
    }
    pub(super) fn ensure_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.draft_key() {
            self.conversation
                .drafts
                .entry(key)
                .or_insert_with(|| Draft {
                    input: cx.new(TextInput::new),
                    sending: false,
                    error: None,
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
        }
        cx.notify();
    }
    pub(super) fn latest_root(&self) -> Option<i64> {
        self.runs
            .iter()
            .rev()
            .find(|r| r.parent_agent_id.is_none())
            .map(|r| r.run_id)
    }
    fn pending_request(&self, server: &str, chat: Uuid) -> Option<Uuid> {
        self.profiles
            .pending_requests
            .get(server)?
            .get(&chat)
            .copied()
    }
    pub(super) fn sync_conversation(&mut self, cx: &mut Context<Self>) {
        let Some((server, chat)) = self.draft_key() else {
            return;
        };
        self.ensure_draft(cx);
        if !self.conversation.loaded {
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
        }
        self.conversation.loaded = true;
        if let Some(key) = self.pending_request(&server, chat).map(|id| id.to_string())
            && let Some(accepted) = self.runs.iter().find(|r| r.run_key == key)
        {
            let accepted_id = accepted.run_id;
            if let Some(draft) = self.conversation.drafts.get_mut(&(server.clone(), chat)) {
                if draft.input.read(cx).text().trim() == accepted.task {
                    draft.input.update(cx, |input, cx| {
                        input.reset();
                        cx.notify();
                    });
                }
                draft.sending = false;
                draft.error = None;
            }
            let mut next = self.profiles.clone();
            if let Some(pending) = next.pending_requests.get_mut(&server) {
                pending.remove(&chat);
                if pending.is_empty() {
                    next.pending_requests.remove(&server);
                }
            }
            if let Err(e) = self.save_profiles(next) {
                self.config_error = Some(e.to_string());
            }
            if self
                .profiles
                .locations
                .get(&server)
                .and_then(|l| l.inspected_child)
                .is_none()
            {
                self.follow_run(Some(accepted_id), cx);
            }
        }
        if self
            .run
            .is_none_or(|id| !self.runs.iter().any(|r| r.run_id == id))
        {
            let child = self
                .profiles
                .locations
                .get(&server)
                .and_then(|l| l.inspected_child)
                .filter(|id| {
                    self.runs
                        .iter()
                        .any(|r| r.run_id == *id && r.parent_agent_id.is_some())
                });
            if let Some(id) = child {
                self.open_panel(Panel::Child(id), cx);
            } else {
                self.follow_run(self.latest_root(), cx);
            }
        }
    }
    pub(super) fn busy(&self) -> bool {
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
            .any(|r| Some(r.agent_id) == root && !r.finished())
    }
    pub(super) fn can_send(&self) -> bool {
        self.form.is_none()
            && matches!(self.status, Status::Connected)
            && self.conversation.loaded
            && !self.busy()
            && self.current_draft().is_some_and(|d| !d.sending)
    }
    pub(super) fn send_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.can_send() {
            return;
        }
        let Some((url, chat)) = self.draft_key() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let prompt = self
            .current_draft()
            .expect("selected chat has a draft")
            .input
            .read(cx)
            .text()
            .trim()
            .to_string();
        if prompt.is_empty() {
            return;
        }
        let request = match self.pending_request(&url, chat) {
            Some(request) => request,
            None => {
                let request = Uuid::new_v4();
                let mut next = self.profiles.clone();
                next.pending_requests
                    .entry(url.clone())
                    .or_default()
                    .insert(chat, request);
                if let Err(e) = self.save_profiles(next) {
                    self.config_error = Some(e.to_string());
                    cx.notify();
                    return;
                }
                request
            }
        };
        let inspected_at_send = self.run;
        let key = (url, chat);
        let draft = self
            .conversation
            .drafts
            .get_mut(&key)
            .expect("selected chat has a draft");
        draft.sending = true;
        draft.error = None;
        self.conversation.transcript.follow_latest();
        let post = self
            .runtime
            .spawn(async move { client.send_prompt(chat, request, &prompt).await });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                // A snapshot can confirm this submission before the POST returns.
                if s.pending_request(&key.0, chat) != Some(request) {
                    return;
                }
                let visible = s.draft_key().as_ref() == Some(&key);
                let draft = s
                    .conversation
                    .drafts
                    .get_mut(&key)
                    .expect("submitted draft exists");
                match result {
                    Ok(run) if visible && s.run == inspected_at_send => {
                        s.run = Some(run);
                        s.events.clear();
                        s.remember_chat(None);
                        s.watch(cx);
                    }
                    Ok(_) => {
                        draft.sending = false;
                    }
                    Err(e) => {
                        draft.sending = false;
                        draft.error = Some(format!("{e:#}"));
                    }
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
    fn confirm_message_deletion(
        &mut self,
        run: i64,
        message: ChatMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.draft_key() else { return };
        let Some(client) = self.client.clone() else {
            return;
        };
        let deletion = (key.0.clone(), key.1, run, message);
        if !matches!(self.status, Status::Connected)
            || !self.conversation.deletions.insert(deletion.clone())
        {
            return;
        }
        if let Some(draft) = self.conversation.drafts.get_mut(&key) {
            draft.error = None;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            match message {
                ChatMessage::Prompt => "Delete your message?",
                ChatMessage::Reply => "Delete Nori’s reply?",
            },
            Some("Wakefold keeps the message in the run journal. The agent may still use it as context."),
            &[PromptButton::cancel("Cancel"), PromptButton::new("Delete")],
            cx,
        );
        let runtime = self.runtime.handle().clone();
        cx.spawn(async move |view, cx| {
            let result = if answer.await == Ok(1) {
                let chat = key.1;
                Some(
                    runtime
                        .spawn(async move { client.delete_chat_message(chat, run, message).await })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result),
                )
            } else {
                None
            };
            let _ = view.update(cx, |s, cx| {
                s.conversation.deletions.remove(&deletion);
                match result {
                    Some(Ok(())) if s.draft_key().as_ref() == Some(&key) => {
                        if let Some(target) = s.runs.iter_mut().find(|r| r.run_id == run) {
                            match message {
                                ChatMessage::Prompt => {
                                    target.prompt_deleted = true;
                                    target.task.clear();
                                }
                                ChatMessage::Reply => {
                                    target.reply_deleted = true;
                                    target.outcome = None;
                                }
                            }
                            s.conversation
                                .transcript
                                .invalidate_hidden_turn(&s.runs, run);
                        }
                        s.watch(cx);
                    }
                    Some(Err(error)) => {
                        if let Some(draft) = s.conversation.drafts.get_mut(&key) {
                            draft.error = Some(format!("Could not delete message: {error:#}"));
                        }
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn delete_message_button(
        &self,
        run: i64,
        message: ChatMessage,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (server, chat) = self.draft_key()?;
        if !matches!(self.status, Status::Connected)
            || self.client.is_none()
            || self
                .conversation
                .deletions
                .contains(&(server, chat, run, message))
        {
            return None;
        }
        let title = match message {
            ChatMessage::Prompt => "Delete your message",
            ChatMessage::Reply => "Delete Nori’s reply",
        };
        let id = format!("delete-{}-{run}", message.path());
        Some(
            icon_button(id.clone(), Icon::Trash, title, crate::theme::palette(cx))
                .debug_selector(move || id)
                .on_click(cx.listener(move |s, _, window, cx| {
                    s.confirm_message_deletion(run, message, window, cx);
                })),
        )
    }

    fn approval_card(&self, approval: &Approval, cx: &mut Context<Self>) -> Option<Div> {
        let colors = crate::theme::palette(cx);
        let id = approval.wait["id"].as_str()?;
        let tool = &approval.wait["on"]["ToolApproval"];
        let name = tool["tool_name"].as_str()?;
        let args = serde_json::to_string_pretty(tool.get("arguments")?).ok()?;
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
                    .child(heading(
                        colors,
                        format!("Agent {} requests approval", approval.agent_id),
                        text::BODY,
                    )),
            )
            .child(heading(colors, name.to_string(), text::UI))
            .child(label(args, text::UI, colors.text));
        if pending {
            card = card.child(label("Sending decision…", text::SMALL, colors.muted));
        } else if matches!(self.status, Status::Connected) {
            let mut buttons = row().gap_2();
            for (approved, text) in [(true, "Approve once"), (false, "Decline")] {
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
                    .child(label(
                        text,
                        text::UI,
                        if approved {
                            colors.on_accent
                        } else {
                            colors.text
                        },
                    ))
                    .on_click(cx.listener(move |s, _, _, cx| s.decide(id.clone(), approved, cx))),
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
        let open = self.events_open(run);
        self.follow_run(Some(run), cx);
        self.conversation.show_events = !open;
        if !open {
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
        for e in self.events.iter().rev() {
            entries = entries.child(label(
                format!("{}  ·  {}", e.sequence, e.event.kind.replace('_', " ")),
                text::SMALL,
                colors.muted,
            ));
        }
        entries
    }
    fn event_list(&self, run: i64, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let active = self.events_open(run);
        let list = column().gap_1().child(
            hit(format!("events-{run}"))
                .py_1()
                .gap_2()
                .child(crate::motion::chevron(
                    active,
                    format!("events-turn-{run}"),
                    12.,
                    colors.muted,
                ))
                .child(label("Run events", text::SMALL, colors.muted))
                .on_click(cx.listener(move |s, _, _, cx| s.toggle_events(run, cx))),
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
        let count = children.len();
        // Without child agents the events are the only detail, so the Activity
        // row opens them directly instead of nesting a second disclosure.
        let expanded = if count == 0 {
            self.events_open(id)
        } else {
            self.conversation
                .activity_expanded
                .get(&id)
                .copied()
                .unwrap_or(true)
        };
        let mut body = column()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(
                row()
                    .gap_2()
                    .child(heading(colors, "Nori", text::BODY))
                    .when_some(
                        root.outcome
                            .as_ref()
                            .and_then(|_| self.delete_message_button(id, ChatMessage::Reply, cx)),
                        |header, button| header.child(button),
                    ),
            )
            .child(
                hit(format!("activity-{id}"))
                    .gap_2()
                    .py_1()
                    .child(crate::motion::chevron(
                        expanded,
                        format!("activity-turn-{id}"),
                        13.,
                        colors.muted,
                    ))
                    .child(heading(colors, "Activity", text::SMALL))
                    .child({
                        let summary = label(
                            match count {
                                0 => root.status.clone(),
                                1 => "1 child agent".into(),
                                n => format!("{n} child agents"),
                            },
                            text::SMALL,
                            colors.muted,
                        );
                        if root.finished() {
                            summary.into_any_element()
                        } else {
                            crate::motion::pulse(summary, format!("activity-pulse-{id}"))
                                .into_any_element()
                        }
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if count == 0 {
                            s.toggle_events(id, cx);
                        } else {
                            s.conversation.activity_expanded.insert(id, !expanded);
                            if !expanded {
                                s.conversation.open(format!("activity-{id}"));
                            }
                            cx.notify()
                        }
                    })),
            );
        if expanded && count == 0 {
            body = body.child(self.disclosed_events(id, cx));
        } else if expanded {
            let mut cards = row().flex_wrap().gap_2();
            for r in children {
                let child_id = r.run_id;
                cards =
                    cards.child(crate::motion::glowing(
                        hit(format!("child-{child_id}"))
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(colors.border))
                            .child(tile(Icon::Branch, colors.tint, colors.accent))
                            .child(
                                column()
                                    .child(heading(
                                        colors,
                                        format!("Agent {}", r.agent_id),
                                        text::SMALL,
                                    ))
                                    .child(label(r.status.clone(), text::CAPTION, colors.muted)),
                            )
                            .child(Icon::Right.draw(12., colors.muted))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.open_panel(Panel::Child(child_id), cx)
                            })),
                        format!("child-{child_id}"),
                        2.,
                        Glow::new(
                            if self.dock.active == Some(Panel::Child(child_id)) {
                                colors.tint
                            } else {
                                colors.surface
                            },
                            colors.tint,
                        ),
                    ));
            }
            let key = format!("activity-{id}");
            body = body.child(crate::motion::slide_open(
                column().gap_2().child(cards).child(self.event_list(id, cx)),
                format!("{key}-slide"),
                self.conversation.just_opened(&key),
            ));
        }
        if let Some(outcome) = &root.outcome {
            if root.status == "failed" {
                body = body.child(heading(colors, "Run failed", text::UI));
            }
            body = body.child(crate::motion::pop_in(
                crate::markdown::markdown(colors, format!("reply-{id}"), outcome),
                format!("reply-pop-{id}"),
                self.conversation.arriving(format!("reply-{id}")),
                12.,
            ));
        } else if !root.finished() {
            body = body.child(crate::motion::pulse(
                label(
                    format!("{} · {}", root.status, root.latest_event.replace('_', " ")),
                    text::SMALL,
                    colors.muted,
                ),
                format!("status-pulse-{id}"),
            ));
        }
        for a in &self.approvals {
            if std::iter::once(root)
                .chain(children.iter().copied())
                .any(|r| r.status == "waiting" && r.agent_id == a.agent_id)
                && let Some(card) = self.approval_card(a, cx)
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
                .still(super::nori_intent(root, false), 40., 34.)
                .into_any_element()
        };
        let arriving = self.conversation.arriving(format!("turn-{id}"));
        // Avatars sit on the first line of their message, not its middle.
        let prompt = row()
            .items_start()
            .gap(px(space::MD))
            .child(
                row()
                    .size(px(32.))
                    .flex_none()
                    .rounded_full()
                    .justify_center()
                    .bg(rgb(colors.tint))
                    .child(Icon::Person.draw(17., colors.text)),
            )
            .child(
                div()
                    .child(crate::markdown::markdown(
                        colors,
                        format!("prompt-{id}"),
                        &root.task,
                    ))
                    .max_w(gpui::relative(0.75))
                    .min_w_0()
                    .rounded_xl()
                    .px_3()
                    .py_2()
                    .bg(rgb(colors.conversation_surface))
                    .line_height(px(22.)),
            )
            .when_some(
                self.delete_message_button(id, ChatMessage::Prompt, cx),
                |prompt, button| prompt.child(button),
            );
        let answer = div()
            .flex()
            .min_w_0()
            .items_start()
            .gap(px(space::MD))
            .child(
                div()
                    .size(px(32.))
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
            .gap(px(space::LG))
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
            .p_4()
            .gap_4()
            .min_w_0()
            .child(
                row()
                    .gap_3()
                    .child(tile(Icon::Branch, colors.tint, colors.accent))
                    .child(heading(colors, format!("Agent {}", child.agent_id), 16.))
                    .child(label(child.status.clone(), text::SMALL, colors.muted)),
            )
            .child(
                column()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .bg(rgb(colors.sidebar))
                    .child(heading(colors, "Assignment", text::SMALL))
                    .child(crate::markdown::markdown(
                        colors,
                        format!("assignment-{}", child.run_id),
                        &child.task,
                    )),
            )
            .child(self.event_list(child.run_id, cx));
        if let Some(events) = self.dock.child_events(child.run_id) {
            for e in events {
                let data = &e.event.data;
                if e.event.kind == "model_call_completed"
                    && let Some(text) = data
                        .pointer("/response/ToolCalls/text")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                {
                    panel = panel.child(crate::markdown::markdown(
                        colors,
                        format!("child-message-{}-{}", e.run_id, e.sequence),
                        text,
                    ));
                }
                let (label_text, details) = match e.event.kind.as_str() {
                    "tool_call_started" => {
                        let name = data
                            .pointer("/call/name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Tool");
                        (format!("Called {name}"), data.pointer("/call/arguments"))
                    }
                    "tool_call_completed" => ("Tool result".into(), data.get("value")),
                    _ => continue,
                };
                let key = (e.run_id, e.sequence);
                let expanded = self.conversation.tool_detail == Some(key);
                let mut tool = column().gap_1().child(
                    hit(format!("child-tool-{}-{}", e.run_id, e.sequence))
                        .gap_2()
                        .child(
                            if expanded { Icon::Down } else { Icon::Right }.draw(12., colors.muted),
                        )
                        .child(label(label_text, text::SMALL, colors.muted))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.conversation.tool_detail = (!expanded).then_some(key);
                            cx.notify();
                        })),
                );
                if expanded && let Some(details) = details {
                    let value = serde_json::to_string_pretty(details).unwrap_or_default();
                    tool = tool.child(
                        label(value, text::SMALL, colors.text)
                            .font_family("monospace")
                            .p_2()
                            .bg(rgb(colors.sidebar)),
                    );
                }
                panel = panel.child(tool);
            }
        }
        if let Some(outcome) = &child.outcome {
            panel = panel
                .child(heading(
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
                ));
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
        let feed = if transcript.turns.is_empty() {
            use gpui::component::scroll::ScrollableElement;
            viewport
                .overflow_y_scrollbar()
                .items_center()
                .justify_center()
                .gap(px(30.))
                .child(self.character.clone())
                .child(heading(
                    colors,
                    if self.conversation.loaded {
                        "What would you like to work on?"
                    } else {
                        "Opening chat…"
                    },
                    text::DISPLAY,
                ))
                .into_any_element()
        } else {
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
                        .px(px(space::XL))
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
            scroll_pane(
                "chat-scrollbar",
                viewport
                    .relative()
                    .overflow_hidden()
                    .child(measure_width)
                    .child(list),
                &transcript.list,
            )
            .into_any_element()
        };
        let mut main = column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(feed);
        if let Some(draft) = self.current_draft() {
            let status = if draft.sending {
                "Sending…"
            } else if self.busy() {
                "Run in progress"
            } else if !self.conversation.loaded {
                "Loading chat…"
            } else if self
                .chat
                .is_some_and(|chat| self.pending_request(&self.active.url, chat).is_some())
            {
                "Previous send unconfirmed. Send the same message to retry."
            } else {
                ""
            };
            let mut footer = column().w_full().max_w(px(CHAT_WIDTH)).min_w_0().gap_1();
            if let Some(error) = self.config_error.as_ref().or(draft.error.as_ref()) {
                footer = footer.child(label(error.clone(), text::SMALL, colors.warning));
            }
            if let Status::Reconnecting(e) | Status::Attention(e) = &self.status {
                footer = footer.child(label(e.clone(), text::SMALL, colors.warning));
            }
            if !status.is_empty() {
                footer = footer.child(label(status, text::SMALL, colors.muted));
            }
            let mut send = hit("send")
                .size(px(33.))
                .justify_center()
                .bg(rgb(if self.can_send() {
                    colors.accent
                } else {
                    colors.muted
                }))
                .child(Icon::Arrow.draw(17., colors.on_accent));
            if self.can_send() {
                send = send.on_click(cx.listener(|s, _, _, cx| s.send_prompt(cx)));
            }
            main = main.child(
                column()
                    .items_center()
                    .flex_none()
                    .px(px(space::XL))
                    .pt(px(space::SM))
                    .pb(px(space::LG))
                    .child(
                        footer.child(
                            row()
                                .min_h(px(54.))
                                .gap_2()
                                .p_2()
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
                                .child(crate::motion::glowing(
                                    icon_button(
                                        "reference-artifact",
                                        Icon::Attach,
                                        "Reference a chat artifact",
                                        colors,
                                    )
                                    .on_click(
                                        cx.listener(|s, _, _, cx| {
                                            s.open_panel(Panel::Artifacts, cx)
                                        }),
                                    ),
                                    "reference-artifact",
                                    2.,
                                    Glow::clear(colors.tint),
                                ))
                                .child(crate::motion::glowing(
                                    send,
                                    "send",
                                    2.,
                                    if self.can_send() {
                                        Glow::new(colors.accent, colors.accent_hover)
                                    } else {
                                        Glow::new(colors.muted, colors.muted)
                                    },
                                )),
                        ),
                    ),
            );
        }
        main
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
            agent_id: 1,
            parent_agent_id: None,
            spawned_by_run_id: None,
            run_key: run_id.to_string(),
            latest_event: "run_finished".into(),
            task: format!("Summarize report {run_id}"),
            outcome: Some(
                "## Findings\n\n- **Storage** stays local.\n- Uploads resume after reconnecting."
                    .into(),
            ),
            status: "completed".into(),
            prompt_deleted: false,
            reply_deleted: false,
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

    #[gpui::test]
    fn deleted_messages_disappear_individually_and_cancel_keeps_the_reply(cx: &mut TestAppContext) {
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("settings.json")),
                cx,
            );
            server.load = None;
            server.chat = Some(Uuid::new_v4());
            server.apply(snapshot(vec![run(1), run(2)]), cx);
            server.client = Some(Daemon::new(&Profile::local(), None, None).unwrap());
            server
        });
        vcx.simulate_resize(size(px(1180.), px(745.)));
        vcx.run_until_parked();
        let button = vcx.debug_bounds("delete-reply-2").unwrap();
        vcx.simulate_click(button.center(), gpui::Modifiers::default());
        assert!(vcx.has_pending_prompt());
        vcx.simulate_prompt_answer("Cancel");
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("reply-2").is_some());
        assert!(vcx.debug_bounds("delete-reply-2").is_some());

        vcx.update(|_, app| {
            view.update(app, |server, cx| {
                let mut first = run(1);
                first.prompt_deleted = true;
                first.task.clear();
                let mut second = run(2);
                second.reply_deleted = true;
                second.outcome = None;
                server.apply(snapshot(vec![first, second]), cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("prompt-1").is_none());
        assert!(vcx.debug_bounds("reply-1").is_some());
        assert!(vcx.debug_bounds("prompt-2").is_some());
        assert!(vcx.debug_bounds("reply-2").is_none());
    }

    #[gpui::test]
    fn drag_and_copy_chat_text(cx: &mut TestAppContext) {
        // Measure the settled layout, not the pane mid-spring.
        cx.update(|app| app.set_reduce_motion(true));
        use gpui::{ClipboardItem, Modifiers, MouseButton, WindowOptions};
        const REPLY: &str = "[Read the guide](https://example.com/guide) and compare **café**.\n\nThen run `cargo test`.";
        let dir = tempfile::tempdir().unwrap();
        let (window, _) = cx.update(|app| {
            gpui::init(app);
            crate::input::bind(app);
            gpui::open_window(WindowOptions::default(), app, |_, app| {
                app.new(|cx| {
                    let settings = dir.path().join("settings.json");
                    let mut server =
                        Servers::with_settings(Runtime::new().unwrap(), Some(settings), cx);
                    server.load = None;
                    server.chat = Some(Uuid::new_v4());
                    let mut turn = run(1);
                    turn.task = "Compare two options".into();
                    turn.outcome = Some(REPLY.into());
                    let mut worker = run(2);
                    worker.parent_agent_id = Some(1);
                    worker.agent_id = 2;
                    worker.spawned_by_run_id = Some(1);
                    worker.task = "Independent assignment".into();
                    worker.outcome = Some("```\n    return value;\n```".into());
                    server.apply(snapshot(vec![turn, worker]), cx);
                    server.open_panel(Panel::Child(2), cx);
                    server
                })
            })
            .unwrap()
        });
        let mut view = VisualTestContext::from_window(window, cx);
        view.simulate_resize(size(px(1180.), px(745.)));
        view.run_until_parked();
        let draw = |v: &mut VisualTestContext| v.update(|window, app| window.draw(app).clear(app));
        draw(&mut view);
        let prompt = view.debug_bounds("prompt-1").unwrap();
        let reply = view.debug_bounds("reply-1").unwrap();
        let composer = view.debug_bounds("composer").unwrap();
        view.simulate_click(composer.center(), Modifiers::default());

        let copy_drag = |v: &mut VisualTestContext, from, to| {
            v.update(|_, app| {
                app.write_to_clipboard(ClipboardItem::new_string("unchanged".into()))
            });
            v.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            draw(v);
            v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
            draw(v);
            v.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            draw(v);
            v.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            });
            v.update(|_, app| {
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap()
            })
        };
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
        let step = |cx: &mut VisualTestContext, status: &str| {
            cx.update(|_, app| {
                view.update(app, |s, cx| {
                    let mut second = run(2);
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
        assert_eq!(
            step(cx, "runnable"),
            (
                Activity::Working,
                Expression::Neutral,
                Some(Action::Acknowledge)
            )
        );
        assert_eq!(
            step(cx, "completed"),
            (
                Activity::Stopped,
                Expression::Happy,
                Some(Action::Celebrate)
            )
        );
    }

    #[gpui::test]
    fn nori_reads_along_as_the_person_types_a_first_message(cx: &mut TestAppContext) {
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
        let gaze = |cx: &mut VisualTestContext| {
            cx.update(|_, app| {
                let intent = view.read(app).character.read(app).intent().clone();
                (intent.attentive, intent.looking_at.x)
            })
        };
        assert_eq!(gaze(cx), (false, 0.));
        let composer = cx.debug_bounds("composer").unwrap();
        cx.simulate_click(composer.center(), Default::default());
        cx.run_until_parked();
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
    fn activity_opens_events_directly_without_child_agents(cx: &mut TestAppContext) {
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
        assert!(cx.debug_bounds("events-1").is_none());
        let activity = cx.debug_bounds("activity-1").unwrap();
        cx.simulate_click(activity.center(), Default::default());
        cx.run_until_parked();
        cx.update(|_, app| {
            let s = view.read(app);
            assert!(s.events_open(1));
            // Clicking open slides the events in; closing does not.
            assert!(s.conversation.just_opened("events-1"));
        });
        assert!(cx.debug_bounds("events-1").is_none());
        cx.simulate_click(activity.center(), Default::default());
        cx.run_until_parked();
        cx.update(|_, app| assert!(!view.read(app).events_open(1)));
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
