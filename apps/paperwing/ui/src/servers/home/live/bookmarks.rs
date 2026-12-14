//! Desktop-local links to dashboards. Never persist a snapshot or query here.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Bookmark {
    server: String,
    dashboard: Uuid,
    revision: Option<u64>,
}

#[derive(Default)]
pub(super) struct Bookmarks {
    items: Vec<Bookmark>,
    error: Option<String>,
}

impl Bookmarks {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.error.is_none()
    }

    pub(super) fn preferred(&self, boards: &[Dashboard]) -> Option<(Uuid, Option<u64>)> {
        self.items.iter().find_map(|pin| {
            boards
                .iter()
                .find(|board| {
                    board.id == pin.dashboard
                        && pin
                            .revision
                            .is_none_or(|r| (1..=board.revision).contains(&r))
                })
                .map(|board| (board.id, pin.revision))
        })
    }

    fn loaded(&mut self, server: &str, mut items: Vec<Bookmark>) {
        items.retain(|pin| pin.server == server);
        self.items = items;
        self.error = None;
    }
}

impl Home {
    fn dashboard_pin_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("dashboard-pins.json"))
    }

    pub(in crate::servers::home) fn reload_dashboard_pins(&mut self, server: &str) {
        let Some(path) = self.dashboard_pin_path() else {
            return;
        };
        let bookmarks = &mut self.live.bookmarks;
        match pins::read(&path) {
            Ok(items) => bookmarks.loaded(server, items),
            Err(error) => {
                bookmarks.items.clear();
                bookmarks.error = Some(format!("Could not load dashboard pins. {error:#}"));
            }
        }
    }

    fn save_dashboard_pin(&mut self, pin: &Bookmark, add: bool) {
        let result = self
            .dashboard_pin_path()
            .context("No local settings directory is available")
            .and_then(|path| {
                pins::edit(&path, |items| {
                    // Edit the latest file while locked. A stale click from another
                    // window must never reverse a pin or lose another server's pins.
                    if add {
                        if !items.contains(pin) {
                            items.insert(0, pin.clone());
                        }
                    } else {
                        items.retain(|saved| saved != pin);
                    }
                    Ok(())
                })
            });
        let bookmarks = &mut self.live.bookmarks;
        match result {
            Ok(items) => bookmarks.loaded(&pin.server, items),
            Err(error) => {
                bookmarks.error = Some(format!("Could not save dashboard pins. {error:#}"))
            }
        }
    }
}

impl Servers {
    pub(super) fn dashboard_pin_button(
        &self,
        dashboard: Uuid,
        revision: Option<u64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        let pin = Bookmark {
            server: self.active.url.clone(),
            dashboard,
            revision,
        };
        let pinned = self.home.live.bookmarks.items.contains(&pin);
        let version = revision.map_or_else(|| "latest".to_owned(), |r| format!("r{r}"));
        let verb = if pinned { "Unpin" } else { "Pin" };
        action(
            colors,
            format!("live-pin-{version}"),
            format!("{verb} {version}"),
            false,
        )
        .on_click(cx.listener(move |s, _, _, cx| {
            s.home.save_dashboard_pin(&pin, !pinned);
            if !pinned && s.home.live.bookmarks.error.is_none() {
                s.live_revision(pin.revision, cx);
            }
            cx.notify();
        }))
    }

    pub(super) fn dashboard_bookmarks(&self, cx: &mut Context<Self>) -> Option<Div> {
        let live = &self.home.live;
        let bookmarks = &live.bookmarks;
        if bookmarks.is_empty() {
            return None;
        }
        let colors = crate::theme::palette(cx);
        let mut section = column().gap_2();
        if let Some(error) = &bookmarks.error {
            section = section.child(label(error.clone(), text::UI, colors.warning));
        }
        if bookmarks.items.is_empty() {
            return Some(section);
        }
        if !live.loaded && !live.unavailable {
            return Some(section.child(label(
                "Loading pinned dashboards…",
                text::SMALL,
                colors.muted,
            )));
        }
        let mut links = row().gap_2().flex_wrap();
        for pin in &bookmarks.items {
            let id = pin.dashboard;
            let revision = pin.revision;
            let board = live.boards.iter().find(|b| b.id == id);
            let key = revision.map_or_else(|| format!("{id}-latest"), |r| format!("{id}-r{r}"));
            let selected = live
                .open
                .as_ref()
                .is_some_and(|o| o.id == id && o.fixed == revision);
            let available =
                board.is_some_and(|b| revision.is_none_or(|r| (1..=b.revision).contains(&r)));
            let version = match (board, revision) {
                (_, Some(r)) => format!("Fixed r{r}"),
                (Some(b), None) => format!("Latest · r{}", b.revision),
                (None, None) => "Latest".into(),
            };
            let title = board.map_or_else(
                || format!("Dashboard {:.8}", id.to_string()),
                |b| b.title.clone(),
            );
            let warning =
                !available || (revision.is_none() && board.is_some_and(|b| b.error.is_some()));
            let status = if !available {
                format!("{version} · Unavailable")
            } else if warning {
                format!("{version} · Refresh failed")
            } else {
                version
            };
            let link = hit(format!("live-bookmark-{key}"))
                .gap_2()
                .px_2()
                .py_1()
                .min_w_0()
                .aria_label(format!("{title} · {status}"))
                .child(Icon::Pin.draw(14., colors.accent))
                .child(
                    column()
                        .min_w_0()
                        .max_w(px(220.))
                        .child(heading(colors, title, text::UI).truncate())
                        .child(label(
                            status,
                            text::SMALL,
                            if warning {
                                colors.warning
                            } else {
                                colors.muted
                            },
                        )),
                )
                .when(available, |link| {
                    link.hover(move |style| style.bg(rgb(colors.tint)))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.home.preview = None;
                            s.home.live.choose(id, revision);
                            s.home.live.wake.notify_one();
                            cx.notify();
                        }))
                });
            let target = pin.clone();
            links = links.child(
                row()
                    .rounded_lg()
                    .p_1()
                    .min_w_0()
                    .border_1()
                    .border_color(rgb(if selected {
                        colors.accent
                    } else {
                        colors.border
                    }))
                    .bg(rgb(if selected {
                        colors.tint
                    } else {
                        colors.surface
                    }))
                    .child(link)
                    .child(
                        icon_button(
                            format!("live-unpin-{key}"),
                            Icon::Close,
                            "Unpin dashboard",
                            colors,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.home.save_dashboard_pin(&target, false);
                            cx.notify();
                        })),
                    ),
            );
        }
        Some(
            section
                .child(links)
                .when(!live.boards.is_empty(), |section| {
                    section.child(label("All dashboards", text::SMALL, colors.muted))
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_server_scoped_and_merge_concurrent_edits() {
        let dir = tempfile::tempdir().unwrap();
        let mut home = Home::new(Some(dir.path()));
        let mut other = Home::new(Some(dir.path()));
        let id = Uuid::new_v4();
        let latest = Bookmark {
            server: LOCAL.into(),
            dashboard: id,
            revision: None,
        };
        let fixed = Bookmark {
            revision: Some(1),
            ..latest.clone()
        };
        let remote = Bookmark {
            server: "https://example.test".into(),
            ..latest.clone()
        };
        home.save_dashboard_pin(&latest, true);
        other.save_dashboard_pin(&remote, true);
        home.save_dashboard_pin(&fixed, true);
        other.save_dashboard_pin(&fixed, true);
        let mut reloaded = Home::new(Some(dir.path()));
        reloaded.reload_dashboard_pins(LOCAL);
        let pins = &reloaded.live.bookmarks;
        assert_eq!(pins.items.len(), 2);
        assert_eq!(pins.items[0], fixed);
        assert_eq!(pins.items[1], latest);
        reloaded.reload_dashboard_pins(&remote.server);
        assert_eq!(reloaded.live.bookmarks.items.len(), 1);
        assert_eq!(reloaded.live.bookmarks.items[0], remote);
        reloaded.save_dashboard_pin(&remote, false);
        assert!(reloaded.live.bookmarks.is_empty());
        reloaded.reload_dashboard_pins(LOCAL);
        assert_eq!(reloaded.live.bookmarks.items.len(), 2);
        assert!(!dir.path().join("home.json").exists());
    }
}
