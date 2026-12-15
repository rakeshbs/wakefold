//! Desktop pins are scoped to both server and project. Resolve them against
//! current membership so moved or deleted chats never leave clickable links.
use super::*;

impl Servers {
    fn pinned_here(&self, id: Uuid, key: &str) -> bool {
        self.profiles
            .project_pins
            .contains(&(self.active.url.clone(), id, key.to_owned()))
    }

    pub(super) fn overview_pin(
        &self,
        id: Uuid,
        key: String,
        c: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pinned = self.pinned_here(id, &key);
        icon_button(
            format!("overview-pin-{key}"),
            Icon::Pin,
            if pinned {
                "Unpin from overview"
            } else {
                "Pin to overview"
            },
            c,
        )
        .when(pinned, |d| d.bg(rgb(c.tint)))
        .hover(move |d| d.bg(rgb(c.tint)))
        .on_click(cx.listener(move |s, _, _, cx| {
            let item = (s.active.url.clone(), id, key.clone());
            if !s.profiles.project_pins.remove(&item) {
                s.profiles.project_pins.insert(item);
            }
            s.persist_current_profiles();
            cx.notify();
        }))
    }

    pub(super) fn project_overview(&self, p: &Project, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        let id = p.id;
        let mut body = column().gap_4();
        let mut pins = column().gap_1();
        let mut dashboards = column().gap_1();
        let mut pinned = false;
        let mut other = false;
        for board in state.boards.iter().filter(|b| p.chats.contains(&b.chat)) {
            let (dashboard, rev) = (board.id, board.revision);
            let key = format!("dashboard-{dashboard}");
            let line = row()
                .child(
                    hit(format!("project-dashboard-{dashboard}"))
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .p_2()
                        .hover(move |d| d.bg(rgb(c.tint)))
                        .child(Icon::Dashboard.draw(16., c.accent))
                        .child(
                            label(board.title.clone(), text::UI, c.text)
                                .min_w_0()
                                .flex_1()
                                .truncate(),
                        )
                        .child(label(format!("Live · r{rev}"), text::SMALL, c.secondary))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.open_dashboard_revision(dashboard, rev, cx)
                        })),
                )
                .child(self.overview_pin(id, key.clone(), c, cx));
            if self.pinned_here(id, &key) {
                pinned = true;
                pins = pins.child(line);
            } else {
                other = true;
                dashboards = dashboards.child(line);
            }
        }
        let mut recent = column().gap_1();
        let mut shown = 0;
        for (i, f) in state.files.iter().enumerate() {
            let (chat, run, source) = (f.chat, f.run, f.source);
            if !p.chats.contains(&chat) {
                continue;
            }
            let key = match source {
                Link::Artifact {
                    artifact_id,
                    revision,
                } => Some(format!("artifact-{chat}-{artifact_id}-{revision}")),
                _ => None,
            };
            let fixed = key.as_ref().is_some_and(|k| self.pinned_here(id, k));
            if !fixed && shown >= 3 {
                continue;
            }
            let mut line = row().child(
                hit(format!("overview-file-{i}"))
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .p_2()
                    .hover(move |d| d.bg(rgb(c.tint)))
                    .child(Icon::File.draw(15., c.artifact))
                    .child(
                        label(f.name.clone(), text::UI, c.text)
                            .min_w_0()
                            .flex_1()
                            .truncate(),
                    )
                    .when_some(
                        match source {
                            Link::Artifact { revision, .. } => Some(revision),
                            _ => None,
                        },
                        |d, rev| d.child(label(format!("r{rev}"), text::SMALL, c.secondary)),
                    )
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.open_search_hit(chat, run, source, cx)),
                    ),
            );
            if let Some(key) = key {
                line = line.child(self.overview_pin(id, key, c, cx));
            }
            if fixed {
                pins = pins.child(line);
                pinned = true;
            } else {
                recent = recent.child(line);
                shown += 1;
            }
        }
        if pinned {
            body = body.child(panel(c).child(heading(c, "Pinned", text::BODY)).child(pins));
        }
        if other {
            body = body.child(
                column()
                    .gap_1()
                    .child(heading(c, "Live dashboards", text::BODY))
                    .child(dashboards),
            );
        }
        let mut upcoming: Vec<_> = self
            .reports
            .schedules
            .iter()
            .filter(|s| s.spec.project == Some(id) && s.status == ScheduleStatus::Active)
            .filter_map(|s| Some((s.next?, s)))
            .collect();
        upcoming.sort_by_key(|(time, _)| *time);
        if !upcoming.is_empty() {
            let mut reports = column()
                .gap_1()
                .child(heading(c, "Upcoming reports", text::BODY));
            for (time, s) in upcoming.iter().take(3) {
                let zone = &s.spec.calendar.zone;
                reports = reports.child(
                    hit(format!("overview-schedule-{}", s.spec.id))
                        .p_2()
                        .gap_2()
                        .hover(move |d| d.bg(rgb(c.tint)))
                        .child(Icon::Calendar.draw(16., c.accent))
                        .child(
                            label(s.spec.title.clone(), text::UI, c.text)
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                        .child(label(
                            format!("{} {zone}", local_time(*time, zone)),
                            text::SMALL,
                            c.secondary,
                        ))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.reports.projects.section = Section::Schedules;
                            cx.notify();
                        })),
                );
            }
            body = body.child(reports);
        }
        let mut chats: Vec<_> = self
            .chats
            .iter()
            .filter(|chat| p.chats.contains(&chat.chat_id))
            .collect();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.latest_run_id));
        if !chats.is_empty() {
            let mut timeline = column()
                .gap_1()
                .child(heading(c, "Recent activity", text::BODY));
            for chat in chats.into_iter().take(5) {
                timeline = timeline.child(
                    row()
                        .gap_2()
                        .child(dot(c.accent))
                        .child(self.saved_chat_row(chat, "overview", c, cx)),
                );
            }
            body = body.child(timeline);
        }
        let mut shared: Vec<_> = p
            .shared
            .iter()
            .filter_map(|f| Some((f.versions.last()?.uploaded_at, f)))
            .collect();
        shared.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        for (_, f) in shared.iter().take(3) {
            recent = recent.child(
                hit(format!("overview-shared-{}", f.versions.last().unwrap().id))
                    .p_2()
                    .gap_2()
                    .hover(move |d| d.bg(rgb(c.tint)))
                    .child(Icon::Folder.draw(15., c.accent))
                    .child(
                        label(f.name.clone(), text::UI, c.text)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(label(
                        format!("Shared · v{}", f.versions.len()),
                        text::SMALL,
                        c.secondary,
                    ))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.reports.projects.section = Section::Files;
                        cx.notify();
                    })),
            );
        }
        if shown > 0 || !shared.is_empty() {
            body = body.child(
                column()
                    .gap_1()
                    .child(heading(c, "Recent files", text::BODY))
                    .child(recent),
            );
        }
        let (title, hint) = if p.instructions.is_empty() {
            (
                "Add instructions",
                "Give every chat a common goal and preferred style.",
            )
        } else if p.shared.is_empty() {
            (
                "Share a file",
                "Upload a reference file for all project chats.",
            )
        } else if p.chats.is_empty() {
            (
                "Start a chat",
                "Ask about the files and facts in this project.",
            )
        } else {
            ("Review schedules", "Keep recurring reports up to date.")
        };
        body.child(
            panel(c)
                .child(label("Suggested next step", text::SMALL, c.secondary))
                .child(label(hint, text::UI, c.text))
                .child(
                    row().child(
                        action(c, "overview-suggest", title, false).on_click(cx.listener(
                            move |s, _, _, cx| {
                                let Some(p) = s.reports.projects.find(id) else {
                                    return;
                                };
                                if p.instructions.is_empty() {
                                    s.edit_project(Some(id), cx);
                                } else if p.shared.is_empty() {
                                    s.reports.projects.section = Section::Files;
                                } else if p.chats.is_empty() {
                                    s.start_project_chat(id, cx);
                                } else {
                                    s.reports.projects.section = Section::Schedules;
                                }
                                cx.notify();
                            },
                        )),
                    ),
                ),
        )
    }
}
