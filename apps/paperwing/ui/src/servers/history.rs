//! Saved conversations on the active server.
use super::conversation::ChatDeletionFrame;
use super::*;
use crate::theme::Palette;
mod search;

pub(super) struct History {
    pub(super) page: Option<reports::Page>,
    query: Entity<TextInput>,
    scroll: ScrollHandle,
    pub(super) searching: bool,
    filter: Filter,
    limit: usize,
    results: search::Results,
}

const PAGE: usize = 50;
const CHAT_ROW_HEIGHT: f32 = 54.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Attention,
    Completed,
}

impl Filter {
    fn includes(self, chat: &SavedChat) -> bool {
        match self {
            Self::All => true,
            Self::Attention => chat.group() == Group::Attention,
            Self::Completed => chat.is_completed(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Attention,
    Ongoing,
    Recent,
}

impl Group {
    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::Attention => "Needs you",
            Self::Ongoing => "In progress",
            Self::Recent => "Recent chats",
        }
    }
}

enum ChatState {
    Approval,
    Choice,
    Failed,
    Working,
    Paused,
    Queued,
    Waiting,
    Stopped,
    Completed,
    Unknown,
}

impl SavedChat {
    fn state(&self) -> ChatState {
        // Older daemons report only the root wait in latest_status.
        match (
            self.pending_action.as_deref(),
            self.latest_status.as_deref(),
        ) {
            (Some("approval"), _) | (_, Some("approval" | "tool_approval")) => ChatState::Approval,
            (Some("choice"), _) | (_, Some("message")) => ChatState::Choice,
            (_, Some("failed")) => ChatState::Failed,
            (_, Some("runnable")) => ChatState::Working,
            (_, Some("paused")) => ChatState::Paused,
            (_, Some("reserved")) => ChatState::Queued,
            (_, Some("timer" | "mailbox_message" | "webhook" | "waiting")) => ChatState::Waiting,
            (_, Some("stopped")) => ChatState::Stopped,
            (_, Some("completed")) => ChatState::Completed,
            _ => ChatState::Unknown,
        }
    }

    pub(super) fn is_completed(&self) -> bool {
        matches!(self.state(), ChatState::Completed)
    }

    pub(super) fn group(&self) -> Group {
        match self.state() {
            ChatState::Approval | ChatState::Choice | ChatState::Failed => Group::Attention,
            ChatState::Working | ChatState::Paused | ChatState::Queued | ChatState::Waiting => {
                Group::Ongoing
            }
            ChatState::Stopped | ChatState::Completed | ChatState::Unknown => Group::Recent,
        }
    }

    pub(super) fn state_style(&self, colors: Palette) -> (Icon, u32) {
        match self.state() {
            ChatState::Approval | ChatState::Choice => (Icon::Gate, colors.warning),
            ChatState::Failed => (Icon::Alert, colors.icon_coral),
            ChatState::Working => (Icon::Refresh, colors.accent),
            ChatState::Paused => (Icon::Pause, colors.secondary),
            ChatState::Stopped => (Icon::Stop, colors.secondary),
            ChatState::Completed => (Icon::Check, colors.secondary),
            ChatState::Queued | ChatState::Waiting | ChatState::Unknown => {
                (Icon::Chat, colors.secondary)
            }
        }
    }

    pub(super) fn state_label(&self) -> Option<&'static str> {
        Some(match self.state() {
            ChatState::Approval => "Needs approval",
            ChatState::Choice => "Needs a choice",
            ChatState::Failed => "Failed",
            ChatState::Completed => "Completed",
            ChatState::Stopped => "Stopped",
            ChatState::Paused => "Paused",
            ChatState::Working => "Working",
            ChatState::Queued => "Queued",
            ChatState::Waiting => "Waiting",
            ChatState::Unknown => return None,
        })
    }
}

impl Servers {
    pub(super) fn search_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_none() || self.report_page().is_some() {
            self.show_chat_history(cx);
        }
        if let Some(history) = self.history.as_mut() {
            history.searching = true;
            crate::input::focus(&history.query, window, cx);
            cx.notify();
        }
    }

    pub(super) fn show_chat_history(&mut self, cx: &mut Context<Self>) {
        self.home.leave();
        self.mcp = None;
        self.connections = None;
        self.form = None;
        self.save = None;
        let query =
            cx.new(|cx| TextInput::with_placeholder("Search titles, messages and file names…", cx));
        let mut previous = String::new();
        cx.observe(&query, move |s, input, cx| {
            let text = input.read(cx).text().trim();
            if let Some(history) = &mut s.history
                && history.query == input
                && text != previous
            {
                previous = text.to_owned();
                history.scroll.set_offset(Default::default());
                history.limit = PAGE;
                s.refresh_search(cx);
                cx.notify();
            }
        })
        .detach();
        self.history = Some(History {
            page: None,
            query,
            scroll: ScrollHandle::new(),
            searching: false,
            filter: Filter::All,
            limit: PAGE,
            results: Default::default(),
        });
        cx.notify();
    }

    pub(super) fn history_view(
        &self,
        history: &History,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(page) = history.page {
            return self.report_view(page, &history.scroll, cx);
        }
        let colors = crate::theme::palette(cx);
        let query = history.query.read(cx).text().trim().to_lowercase();
        let filters = [
            (Filter::All, "All chats"),
            (Filter::Attention, "Needs attention"),
            (Filter::Completed, "Completed"),
        ];
        let controls = column()
            .w_full()
            .max_w(px(1040.))
            .p_6()
            .gap_3()
            .child(
                search_field(&history.query, "clear-history-search", colors, cx)
                    .debug_selector(|| "chat-search-input".into()),
            )
            .when(
                self.chats.iter().any(|c| c.state_label().is_some()),
                |controls| {
                    controls.child(row().gap_2().children(filters.map(|(filter, title)| {
                        action(
                            colors,
                            format!("filter-{title}"),
                            title,
                            filter == history.filter,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(history) = &mut s.history {
                                history.filter = filter;
                                history.limit = PAGE;
                                history.scroll.set_offset(Default::default());
                                s.refresh_search(cx);
                                cx.notify();
                            }
                        }))
                    })))
                },
            );
        let matches = self.chats_with_deletions(cx).into_iter().filter(|chat| {
            let title = chat.title.as_deref().unwrap_or("Empty chat");
            history.filter.includes(chat)
                && (query.is_empty()
                    || (!self.chat_deleting(chat.chat_id)
                        && (title.to_lowercase().contains(&query)
                            || history.results.hits.contains_key(&chat.chat_id))))
        });
        let mut rows = column().w_full().max_w(px(1040.)).px_6().pb_6();
        let mut shown = 0;
        let mut more = false;
        for chat in matches {
            if shown >= history.limit {
                more = true;
                break;
            }
            let deletion = self.chat_deletion_frame(chat.chat_id, window, cx);
            let remaining = deletion.as_ref().map_or(1., |frame| frame.remaining);
            rows = rows.child(
                row()
                    .w_full()
                    .min_w_0()
                    .h(px((CHAT_ROW_HEIGHT + 1.) * remaining))
                    .opacity(remaining)
                    .overflow_hidden()
                    .flex_none()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .child(self.saved_chat_row(chat, "history", colors, cx))
                    .when(
                        deletion.is_some() || self.can_delete_chat(chat.chat_id),
                        |row| {
                            row.child(self.delete_chat_button(
                                chat.chat_id,
                                colors,
                                deletion.as_ref(),
                                false,
                                cx,
                            ))
                        },
                    ),
            );
            if let Some(hits) = history.results.hits.get(&chat.chat_id) {
                for hit in hits {
                    if shown >= history.limit {
                        more = true;
                        break;
                    }
                    rows = rows.child(search::result_row(hit, colors, cx));
                    shown += 1;
                }
            } else {
                shown += 1;
            }
        }
        if let Some(message) = history.results.message() {
            rows = rows.child(label(message, text::UI, colors.muted).py_4());
        } else if shown == 0 {
            rows = rows.child(
                chat_label(
                    "empty-history",
                    if self.chats.is_empty() {
                        "No saved chats yet."
                    } else {
                        "No matching chats."
                    },
                    text::BODY,
                    colors.muted,
                )
                .py_4(),
            );
        }
        if more || history.results.has_more() {
            rows = rows.child(
                action(colors, "more-chats", "Show more", false)
                    .mt_3()
                    .self_start()
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(history) = &mut s.history {
                            history.limit += PAGE;
                            s.load_search_page(false, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        column()
            .min_h_0()
            .flex_1()
            .child(controls)
            .child(scroll_pane(
                "history-scrollbar",
                column()
                    .id("history-list")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&history.scroll)
                    .child(rows.flex_none()),
                &history.scroll,
            ))
    }

    pub(super) fn delete_chat_button(
        &self,
        id: Uuid,
        colors: Palette,
        deletion: Option<&ChatDeletionFrame>,
        animate_entrance: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let glyph = div()
            .debug_selector(move || format!("trash-glyph-{id}"))
            .child(crate::icons::trash(
                colors.text,
                deletion.map_or(0., |frame| frame.lid),
            ));
        let icon = if animate_entrance {
            crate::motion::pop_in(glyph, format!("trash-entrance-{id}"), true, 3.)
                .into_any_element()
        } else {
            glyph.into_any_element()
        };
        icon_button_content(format!("delete-chat-{id}"), icon, "Delete conversation")
            .when(deletion.is_some(), |button| {
                button
                    .cursor_default()
                    .aria_label("Conversation deletion pending")
                    .bg(rgb(colors.warning_surface))
            })
            .when(deletion.is_none(), |button| {
                button
                    .hover(move |s| s.bg(rgb(colors.warning_surface)))
                    .on_click(
                        cx.listener(move |s, _, window, cx| {
                            s.confirm_chat_deletion(id, window, cx)
                        }),
                    )
            })
    }

    pub(super) fn saved_chat_row(
        &self,
        chat: &SavedChat,
        location: &'static str,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let id = chat.chat_id;
        let (icon, ink) = chat.state_style(colors);
        hit(format!("{location}-{id}"))
            .flex_1()
            .min_w_0()
            .gap_3()
            .px_3()
            .h(px(CHAT_ROW_HEIGHT))
            .hover(move |row| row.bg(rgb(colors.tint)))
            .child(icon.draw(17., ink))
            .child(
                chat_heading(
                    "saved-title",
                    colors,
                    chat.title.clone().unwrap_or_else(|| "Empty chat".into()),
                    text::UI,
                )
                .flex_1()
                .min_w_0()
                .truncate(),
            )
            .when_some(chat.state_label(), |row, status| {
                row.child(chat_label("saved-status", status, text::SMALL, ink).flex_none())
            })
            .child(Icon::Right.draw(14., colors.secondary))
            .when(!self.chat_deleting(id), |row| {
                row.on_click(unless_selecting(
                    cx.listener(move |s, _, _, cx| s.select_chat(id, cx)),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_you_distinguishes_user_input_from_background_waits() {
        let colors = crate::theme::Theme::Dark.palette();
        let mut chat: SavedChat = serde_json::from_value(serde_json::json!({
            "chat_id": Uuid::new_v4(), "root_agent_id": 1, "latest_status": "mailbox_message"
        }))
        .unwrap();
        assert_eq!(chat.group(), Group::Ongoing);
        assert_eq!(chat.state_label(), Some("Waiting"));
        for (action, label) in [("approval", "Needs approval"), ("choice", "Needs a choice")] {
            chat.pending_action = Some(action.into());
            assert_eq!(chat.group(), Group::Attention);
            assert_eq!(chat.state_label(), Some(label));
            assert!(matches!(chat.state_style(colors), (Icon::Gate, ink) if ink == colors.warning));
        }
        // A legacy listing has only the root wait.
        chat.pending_action = None;
        chat.latest_status = Some("message".into());
        assert_eq!(chat.group(), Group::Attention);
        assert_eq!(chat.state_label(), Some("Needs a choice"));
        chat.latest_status = Some("paused".into());
        assert_eq!(chat.group(), Group::Ongoing);
        assert_eq!(chat.state_label(), Some("Paused"));
    }
}
