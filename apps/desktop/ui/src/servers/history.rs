//! Saved conversations on the active server.
use super::conversation::ChatDeletionFrame;
use super::*;
use crate::theme::Palette;

pub(super) struct History {
    query: Entity<TextInput>,
    scroll: ScrollHandle,
    pub(super) searching: bool,
    filter: Filter,
    limit: usize,
}

const PAGE: usize = 50;
const CHAT_ROW_HEIGHT: f32 = 54.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Attention,
    Completed,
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

impl SavedChat {
    pub(super) fn group(&self) -> Group {
        match self.latest_status.as_deref() {
            Some("approval" | "tool_approval" | "failed") => Group::Attention,
            Some(
                "paused" | "runnable" | "reserved" | "timer" | "message" | "mailbox_message"
                | "webhook" | "waiting",
            ) => Group::Ongoing,
            _ => Group::Recent,
        }
    }

    pub(super) fn state_style(&self, colors: Palette) -> (Icon, u32) {
        match self.latest_status.as_deref() {
            Some("approval" | "tool_approval") => (Icon::Gate, colors.warning),
            Some("failed") => (Icon::Alert, colors.icon_coral),
            Some("runnable") => (Icon::Refresh, colors.accent),
            Some("paused") => (Icon::Pause, colors.secondary),
            Some("stopped") => (Icon::Stop, colors.secondary),
            Some("completed") => (Icon::Check, colors.secondary),
            _ => (Icon::Chat, colors.secondary),
        }
    }

    pub(super) fn state_label(&self) -> Option<&'static str> {
        match self.latest_status.as_deref()? {
            "approval" | "tool_approval" => Some("Needs approval"),
            "failed" => Some("Failed"),
            "completed" => Some("Completed"),
            "stopped" => Some("Stopped"),
            "paused" => Some("Paused"),
            "runnable" => Some("Working"),
            "reserved" => Some("Queued"),
            "timer" | "message" | "mailbox_message" | "webhook" | "waiting" => Some("Waiting"),
            _ => None,
        }
    }
}

impl Servers {
    pub(super) fn search_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_none() {
            self.show_chat_history(cx);
        }
        if let Some(history) = self.history.as_mut() {
            history.searching = true;
            window.focus(&history.query.focus_handle(cx), cx);
            cx.notify();
        }
    }

    pub(super) fn show_chat_history(&mut self, cx: &mut Context<Self>) {
        self.home.leave();
        self.mcp = None;
        self.connections = None;
        self.form = None;
        self.save = None;
        let query = cx.new(|cx| TextInput::with_placeholder("Search chats…", cx));
        cx.observe(&query, |s, _, cx| {
            if let Some(history) = &mut s.history {
                history.scroll.set_offset(Default::default());
                history.limit = PAGE;
            }
            cx.notify();
        })
        .detach();
        self.history = Some(History {
            query,
            scroll: ScrollHandle::new(),
            searching: false,
            filter: Filter::All,
            limit: PAGE,
        });
        cx.notify();
    }

    pub(super) fn history_view(
        &self,
        history: &History,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
                self.chats.iter().any(|c| c.latest_status.is_some()),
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
                                cx.notify();
                            }
                        }))
                    })))
                },
            );
        let mut matches = self.chats_with_deletions(cx).into_iter().filter(|chat| {
            let title = chat.title.as_deref().unwrap_or("Empty chat");
            (query.is_empty() || title.to_lowercase().contains(&query))
                && match history.filter {
                    Filter::All => true,
                    Filter::Attention => chat.group() == Group::Attention,
                    Filter::Completed => chat.latest_status.as_deref() == Some("completed"),
                }
        });
        let mut rows = column().w_full().max_w(px(1040.)).px_6().pb_6();
        let mut shown = 0;
        for chat in matches.by_ref().take(history.limit) {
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
            shown += 1;
        }
        if shown == 0 {
            rows = rows.child(
                label(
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
        } else if matches.next().is_some() {
            rows = rows.child(
                action(colors, "more-chats", "Show more", false)
                    .mt_3()
                    .self_start()
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(history) = &mut s.history {
                            history.limit += PAGE;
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
                heading(
                    colors,
                    chat.title.clone().unwrap_or_else(|| "Empty chat".into()),
                    text::UI,
                )
                .flex_1()
                .min_w_0()
                .truncate(),
            )
            .when_some(chat.state_label(), |row, status| {
                row.child(label(status, text::SMALL, ink).flex_none())
            })
            .child(Icon::Right.draw(14., colors.secondary))
            .when(!self.chat_deleting(id), |row| {
                row.on_click(cx.listener(move |s, _, _, cx| s.select_chat(id, cx)))
            })
    }
}
