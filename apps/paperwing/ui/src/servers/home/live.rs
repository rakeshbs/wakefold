//! Home follows metadata on the selected daemon. The daemon runs scheduled
//! refreshes independently. A historical selection stays put.
mod alerts;
mod bookmarks;
mod schedule;
use super::*;
use std::time::Duration;
use tokio::sync::Notify;
use wakefold_chat_ui::{
    live::{Dashboard, Snapshot, SourceRun, Summary},
    schedules::{local_time, local_zone},
};

#[derive(Default)]
pub(super) struct Live {
    bookmarks: bookmarks::Bookmarks,
    boards: Vec<Dashboard>,
    open: Option<Open>,
    poll: Option<Task<()>>,
    wake: Arc<Notify>,
    loaded: bool,
    unavailable: bool,
}

struct Open {
    id: Uuid,
    fixed: Option<u64>,
    shown: Option<Shown>,
    refresh: Option<Task<()>>,
    schedule: schedule::Editor,
    alerts: alerts::Editor,
    error: Option<String>,
}

struct Shown {
    summary: Option<Summary>,
    source_run: Option<SourceRun>,
    revision: u64,
    updated: i64,
    document: Arc<HtmlDocument>,
}

impl Live {
    pub(super) fn close(&mut self) {
        self.open = None;
    }

    pub(super) fn document(&self) -> Option<Arc<HtmlDocument>> {
        Some(self.open.as_ref()?.shown.as_ref()?.document.clone())
    }

    fn choose(&mut self, id: Uuid, fixed: Option<u64>) {
        if let Some(open) = self.open.as_mut().filter(|open| open.id == id) {
            open.fixed = fixed;
            open.error = None;
            return;
        }
        self.open = Some(Open {
            id,
            fixed,
            shown: None,
            refresh: None,
            schedule: Default::default(),
            alerts: Default::default(),
            error: None,
        });
    }

    fn selected(&self) -> Option<(&Dashboard, &Open)> {
        let open = self.open.as_ref()?;
        Some((self.boards.iter().find(|b| b.id == open.id)?, open))
    }

    fn pending(&self) -> Option<(Uuid, u64)> {
        let (board, open) = self.selected()?;
        let revision = open.fixed.unwrap_or(board.revision);
        if open.shown.as_ref().is_some_and(|s| s.revision == revision) {
            return None;
        }
        Some((board.id, revision))
    }

    fn update_list(&mut self, boards: Vec<Dashboard>, auto_open: bool) {
        if auto_open
            && self.open.is_none()
            && self.boards.is_empty()
            && let Some(first) = boards.first()
        {
            let (id, revision) = self
                .bookmarks
                .preferred(&boards)
                .unwrap_or((first.id, None));
            self.choose(id, revision);
        }
        self.boards = boards;
        if self.selected().is_none() {
            self.close();
        }
    }
}

impl Servers {
    pub(in crate::servers) fn open_dashboard_revision(
        &mut self,
        id: Uuid,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        self.show_home(cx);
        self.home.preview = None;
        self.home.live.choose(id, Some(revision));
        self.home.live.wake.notify_one();
        cx.notify();
    }

    pub(in crate::servers) fn watch_live(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        // A previous poller may still be sleeping on the Tokio runtime.
        self.home.live.wake = Arc::new(Notify::new());
        let wake = self.home.live.wake.clone();
        self.home.live.poll = Some(cx.spawn(async move |view, cx| {
            loop {
                let api = client.clone();
                let list = runtime
                    .spawn(async move { api.get::<Vec<Dashboard>>("live-dashboards").await })
                    .await;
                // A daemon without live dashboard support doesn't need polling.
                let missing = matches!(&list, Ok(Err(e)) if e.downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status) == Some(reqwest::StatusCode::NOT_FOUND));
                let Ok(pending) = view.update(cx, |s, cx| {
                    let live = &mut s.home.live;
                    let Ok(Ok(boards)) = list else {
                        if !live.unavailable {
                            live.unavailable = true;
                            cx.notify();
                        }
                        return None;
                    };
                    if !live.loaded || live.unavailable || boards != live.boards {
                        live.loaded = true;
                        live.unavailable = false;
                        live.update_list(boards, s.home.preview.is_none());
                        cx.notify();
                    }
                    live.pending()
                }) else {
                    return;
                };
                if missing {
                    return;
                }
                if let Some((id, revision)) = pending {
                    let api = client.clone();
                    let result = runtime
                        .spawn(async move {
                            api.get::<Snapshot>(&format!(
                                "live-dashboards/{id}?revision={revision}"
                            ))
                            .await
                        })
                        .await;
                    let _ = view.update(cx, |s, cx| {
                        let live = &mut s.home.live;
                        if live.pending() != Some((id, revision)) {
                            return;
                        }
                        let Some(open) = &mut live.open else { return };
                        match result {
                            Ok(Ok(snapshot)) if snapshot.revision == revision => {
                                open.shown = Some(Shown {
                                    summary: snapshot.summary,
                                    source_run: snapshot.source_run,
                                    revision,
                                    updated: snapshot.updated,
                                    document: Arc::new(HtmlDocument {
                                        source: snapshot.html,
                                        input: Some(snapshot.input),
                                        offline: true,
                                        app: None,
                                    }),
                                });
                                open.error = None;
                            }
                            _ => {
                                open.error = Some("Could not load this snapshot. Retrying…".into())
                            }
                        }
                        cx.notify();
                    });
                }
                let signal = wake.clone();
                if runtime
                    .spawn(async move {
                        tokio::select! {
                            _ = signal.notified() => (),
                            _ = tokio::time::sleep(Duration::from_secs(5)) => (),
                        }
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn refresh_live(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(open) = &mut self.home.live.open else {
            return;
        };
        if open.refresh.is_some() {
            return;
        }
        let id = open.id;
        let runtime = self.runtime.handle().clone();
        open.error = None;
        open.refresh = Some(cx.spawn(async move |view, cx| {
            let response = runtime
                .spawn(async move { client.refresh_dashboard(id).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let live = &mut s.home.live;
                if let Some(open) = live.open.as_mut().filter(|open| open.id == id) {
                    open.refresh = None;
                    open.error = match response {
                        Ok(Ok(())) => None,
                        Ok(Err(err)) => Some(err.to_string()),
                        Err(_) => Some("Refresh interrupted.".into()),
                    };
                }
                live.wake.notify_one();
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn live_revision(&mut self, revision: Option<u64>, cx: &mut Context<Self>) {
        if let Some(open) = self.home.live.open.as_mut() {
            open.fixed = revision;
            open.error = None;
            self.home.live.wake.notify_one();
            cx.notify();
        }
    }

    pub(super) fn live_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let live = &self.home.live;
        if live.boards.is_empty() && live.bookmarks.is_empty() {
            return None;
        }
        let colors = crate::theme::palette(cx);
        let mut section = column()
            .gap_2()
            .flex_none()
            .child(heading(colors, "Live dashboards", text::TITLE))
            .children(self.dashboard_bookmarks(cx));
        let mut tabs = row().flex_wrap().gap_2();
        for board in &live.boards {
            let id = board.id;
            let selected = live
                .open
                .as_ref()
                .is_some_and(|o| o.id == id && o.fixed.is_none());
            tabs = tabs.child(
                hit(format!("live-tab-{id}"))
                    .max_w(px(285.))
                    .px_3()
                    .py_2()
                    .gap_2()
                    .bg(rgb(if selected {
                        colors.tint
                    } else {
                        colors.surface
                    }))
                    .hover(move |style| style.bg(rgb(colors.tint)))
                    .when(board.error.is_some(), |tab| tab.child(dot(colors.warning)))
                    .child(heading(colors, board.title.clone(), text::UI).truncate())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if selected {
                            s.home.live.close();
                        } else {
                            s.home.preview = None;
                            s.home.live.choose(id, None);
                            s.home.live.wake.notify_one();
                        }
                        cx.notify();
                    })),
            );
        }
        section = section.child(tabs);
        if live.unavailable {
            section = section.child(label(
                "Cannot reach live dashboards. Showing saved data.",
                text::SMALL,
                colors.warning,
            ));
        }
        let Some((board, open)) = live.selected() else {
            return Some(section);
        };
        let chat = board.chat;
        let mut controls = row().gap_2().flex_wrap();
        if let Some(shown) = &open.shown {
            let revision = shown.revision;
            let stamp = local_time(shown.updated, &local_zone());
            controls = controls.child(label(
                format!("Updated {stamp}  ·  r{revision} of {}", board.revision),
                text::SMALL,
                colors.muted,
            ));
            if revision > 1 {
                controls =
                    controls.child(action(colors, "live-previous", "Previous", false).on_click(
                        cx.listener(move |s, _, _, cx| s.live_revision(Some(revision - 1), cx)),
                    ));
            }
            if board.revision.saturating_sub(revision) > 1 {
                controls = controls.child(action(colors, "live-next", "Next", false).on_click(
                    cx.listener(move |s, _, _, cx| s.live_revision(Some(revision + 1), cx)),
                ));
            }
        }
        if open.fixed.is_some() {
            controls = controls.child(
                action(colors, "live-latest", "Latest", true)
                    .on_click(cx.listener(|s, _, _, cx| s.live_revision(None, cx))),
            );
        } else if open.refresh.is_some() {
            controls = controls.child(label("Refreshing…", text::UI, colors.muted));
        } else {
            controls = controls.child(
                action(colors, "live-refresh", "Refresh now", true)
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_live(cx))),
            );
        }
        if let Some(run) = open.shown.as_ref().and_then(|s| s.source_run)
            && self.chats.iter().any(|c| c.chat_id == run.chat)
        {
            controls = controls.child(
                action(colors, "live-source-run", "Source run", false).on_click(cx.listener(
                    move |s, _, _, cx| {
                        s.open_search_hit(
                            run.chat,
                            run.run,
                            wakefold_chat_ui::search::Source::Reply,
                            cx,
                        )
                    },
                )),
            );
        } else if self.chats.iter().any(|c| c.chat_id == chat) {
            controls = controls.child(
                action(colors, "live-chat", "Source chat", false)
                    .on_click(cx.listener(move |s, _, _, cx| s.select_chat(chat, cx))),
            );
        }
        controls = controls.child(self.dashboard_pin_button(board.id, None, cx));
        if let Some(shown) = &open.shown {
            controls =
                controls.child(self.dashboard_pin_button(board.id, Some(shown.revision), cx));
        }
        let mut card = column()
            .rounded_lg()
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface))
            .p_3()
            .gap_2()
            .child(label(board.source.clone(), text::SMALL, colors.muted).truncate())
            .child(controls)
            .child(self.live_schedule(board, open, cx))
            .children(self.live_changes(board, open, cx));
        if let Some(error) = open.error.as_ref().or(board.error.as_ref()) {
            card = card.child(label(error.clone(), text::UI, colors.warning));
        }
        if live.pending().is_some() {
            card = card.child(label("Loading snapshot…", text::SMALL, colors.muted));
        }
        if let Some(shown) = &open.shown {
            let doc = shown.document.clone();
            card = card.child(if self.html.can_review() {
                column()
                    .flex_none()
                    .h(px(400.))
                    .w_full()
                    .child(self.html.element(cx))
            } else {
                row().child(
                    action(colors, "live-browser", "Open in browser", false).on_click(
                        cx.listener(move |s, _, _, cx| s.open_html_in_browser(doc.clone(), cx)),
                    ),
                )
            });
        }
        Some(section.child(card))
    }
}

#[cfg(test)]
mod tests;
