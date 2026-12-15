//! The project directory and the workspace for one project.
use super::*;

impl Servers {
    pub(in crate::servers) fn project_actions(&self, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        if state.draft.is_some() {
            return div();
        }
        let reload = icon_button("project-reload", Icon::Refresh, "Refresh projects", c)
            .hover(move |d| d.bg(rgb(c.tint)))
            .on_click(cx.listener(|s, _, _, cx| {
                s.load_projects(cx);
                s.load_project_files(cx);
                s.reports.refresh.notify_one();
                cx.notify();
            }));
        let controls = row().gap_2().child(reload);
        if state.selected.is_some() {
            controls.child(
                action(c, "projects-back", "All projects", false)
                    .flex_row_reverse()
                    .gap_2()
                    .child(Icon::Folder.draw(14., c.secondary))
                    .on_click(cx.listener(|s, _, _, cx| s.open_projects(None, cx))),
            )
        } else {
            controls.child(
                action(c, "project-new", "New project", true)
                    .flex_row_reverse()
                    .gap_2()
                    .child(Icon::Plus.draw(14., c.on_accent))
                    .on_click(cx.listener(|s, _, _, cx| s.edit_project(None, cx))),
            )
        }
    }

    pub(in crate::servers::reports) fn project_view(
        &self,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = crate::theme::palette(cx);
        let state = &self.reports.projects;
        let scroll = state.draft.as_ref().map_or(scroll, |draft| &draft.scroll);
        let width = self
            .viewport
            .map_or(900., |v| self.workspace_width(f32::from(v.width)));
        let mut body = column()
            .w_full()
            .max_w(px(if state.draft.is_some() { 760. } else { 1080. }))
            .flex_none()
            .p_6()
            .gap_4();
        if state.load_failed {
            body = body.child(label(
                "Couldn’t refresh projects. Check the server connection.",
                text::UI,
                c.warning,
            ));
        }
        if let Some(error) = &state.error {
            body = body.child(label(error.clone(), text::UI, c.warning));
        }
        if let Some(draft) = &state.draft {
            body = body.child(self.project_editor(draft, c, cx));
        } else if let Some(id) = state.selected {
            if let Some(project) = state.find(id) {
                body = body.child(self.project_detail(project, width, c, cx));
            } else {
                body = body.child(label(
                    "Project unavailable on this server.",
                    text::UI,
                    c.muted,
                ));
            }
        } else {
            body = body.child(self.project_directory(width, c, cx));
        }
        column().min_h_0().flex_1().child(scroll_pane(
            "project-scrollbar",
            column()
                .id("project-page")
                .min_h_0()
                .flex_1()
                .items_center()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(body),
            scroll,
        ))
    }

    fn project_directory(&self, width: f32, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        let mut body = column().gap_4();
        if state.entries.is_empty() {
            if state.loading.is_some() && state.tag.is_none() {
                return body.child(label("Loading projects…", text::UI, c.muted));
            }
            if state.load_failed {
                return body;
            }
            return body.child(empty(
                c,
                Icon::Folder,
                "Create your first project",
                "Share instructions, facts and tools across chats and schedules.",
            ));
        }
        let mut controls = row().gap_3();
        let mut query = String::new();
        if let Some(input) = &state.filter {
            query = input.read(cx).text().trim().to_lowercase();
            controls = controls.child(
                div().flex_1().min_w_0().child(
                    search_field(input, "clear-project-search", c, cx)
                        .debug_selector(|| "project-search-input".into()),
                ),
            );
        }
        controls = controls.child(
            action(
                c,
                "project-archive-filter",
                if state.archived {
                    "Active projects"
                } else {
                    "Archived"
                },
                false,
            )
            .on_click(cx.listener(|s, _, _, cx| {
                let state = &mut s.reports.projects;
                state.archived = !state.archived;
                cx.notify();
            })),
        );
        let mut sort = row().rounded_lg().p_1().gap_1().bg(rgb(c.tint));
        for (id, title, alpha) in [
            ("project-recent", "Recent", false),
            ("project-alpha", "A–Z", true),
        ] {
            let active = state.alphabetical == alpha;
            sort = sort.child(
                hit(id)
                    .role(gpui::Role::Button)
                    .aria_label(title)
                    .px_3()
                    .h(px(26.))
                    .when(active, |d| d.bg(rgb(c.surface)))
                    .child(
                        label(
                            title,
                            text::SMALL,
                            if active { c.text } else { c.secondary },
                        )
                        .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.reports.projects.alphabetical = alpha;
                        cx.notify();
                    })),
            );
        }
        body = body.child(controls.child(sort));
        let mut items: Vec<_> = state
            .entries
            .iter()
            .rev()
            .filter(|p| p.archived == state.archived)
            .filter(|p| query.is_empty() || p.name.to_lowercase().contains(&query))
            .collect();
        if state.alphabetical {
            items.sort_by_cached_key(|p| p.name.to_lowercase());
        }
        let total = state
            .entries
            .iter()
            .filter(|p| p.archived == state.archived)
            .count();
        if total == 0 {
            return body.child(empty(
                c,
                Icon::Folder,
                if state.archived {
                    "No archived projects"
                } else {
                    "No active projects"
                },
                "Switch views to see your other projects.",
            ));
        }
        if items.is_empty() {
            return body.child(empty(
                c,
                Icon::Search,
                "No matching projects",
                "Try another name or clear the search.",
            ));
        }
        let count = items.len();
        let summary = if query.is_empty() {
            format!(
                "{count} {}",
                if count == 1 { "project" } else { "projects" }
            )
        } else {
            format!("{count} of {total} projects")
        };
        body = body.child(
            row()
                .gap_2()
                .child(Icon::Computer.draw(14., c.muted))
                .child(
                    label(self.active.name.clone(), text::SMALL, c.secondary)
                        .min_w_0()
                        .truncate(),
                )
                .child(div().flex_1())
                .child(label(summary, text::SMALL, c.secondary).flex_none()),
        );
        // Project membership outlives deleted chats. Count only the chats shown in the project.
        let visible_chats: std::collections::HashSet<_> =
            self.chats.iter().map(|chat| chat.chat_id).collect();
        let mut schedules = std::collections::HashMap::new();
        for id in self.reports.schedules.iter().filter_map(|s| s.spec.project) {
            *schedules.entry(id).or_insert(0) += 1;
        }
        let columns = if width >= 1000. {
            3
        } else if width >= 680. {
            2
        } else {
            1
        };
        for chunk in items.chunks(columns) {
            let mut line = row().items_stretch().gap_4();
            for p in chunk {
                line = line.child(project_card(
                    p,
                    p.chats
                        .iter()
                        .filter(|id| visible_chats.contains(*id))
                        .count(),
                    schedules.get(&p.id).copied().unwrap_or(0),
                    c,
                    cx,
                ));
            }
            for _ in chunk.len()..columns {
                line = line.child(div().flex_1());
            }
            body = body.child(line);
        }
        body
    }
}

fn badge(icon: Icon, ink: u32) -> Div {
    row()
        .size(px(36.))
        .flex_none()
        .justify_center()
        .rounded_lg()
        .bg(gpui::rgba((ink << 8) | 0x1c))
        .child(icon.draw(20., ink))
}

fn empty(c: Palette, icon: Icon, title: &'static str, hint: &'static str) -> Div {
    column()
        .items_center()
        .gap_2()
        .py_8()
        .px_3()
        .text_center()
        .child(badge(icon, c.accent))
        .child(heading(c, title, text::BODY))
        .child(label(hint, text::UI, c.secondary))
}

fn project_card(
    p: &Project,
    chats: usize,
    schedules: usize,
    c: Palette,
    cx: &mut Context<Servers>,
) -> impl IntoElement {
    let id = p.id;
    let ink = project_ink(p, c);
    let preview = p
        .instructions
        .trim()
        .lines()
        .next()
        .unwrap_or("No instructions yet");
    let mut stats = row()
        .w_full()
        .pt_3()
        .border_t_1()
        .border_color(rgb(c.border))
        .gap_3()
        .flex_wrap();
    for (icon, value, noun) in [
        (Icon::Chat, chats, "chat"),
        (Icon::Pin, p.facts.len(), "fact"),
        (Icon::Calendar, schedules, "schedule"),
    ] {
        let caption = format!("{value} {noun}{}", if value == 1 { "" } else { "s" });
        stats = stats.child(row().gap_1().child(icon.draw(13., c.muted)).child(label(
            caption,
            text::SMALL,
            c.secondary,
        )));
    }
    hit(format!("project-open-{id}"))
        .role(gpui::Role::Button)
        .aria_label(p.name.clone())
        .flex_1()
        .min_w_0()
        .flex_col()
        .items_start()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(c.surface))
        .border_1()
        .border_color(rgb(c.border))
        .hover(move |d| d.border_color(rgb(ink)))
        .child(
            row()
                .w_full()
                .justify_between()
                .child(badge(project_icon(p.icon), ink))
                .when(p.pinned, |d| d.child(Icon::Pin.draw(15., ink)))
                .when(!p.pinned, |d| d.child(Icon::Right.draw(15., c.muted))),
        )
        .child(
            column()
                .w_full()
                .gap_1()
                .child(heading(c, p.name.clone(), text::TITLE).truncate())
                .child(label(preview.to_owned(), text::UI, c.secondary).truncate()),
        )
        .child(stats)
        .on_click(cx.listener(move |s, _, _, cx| s.open_projects(Some(id), cx)))
}

impl Servers {
    fn project_detail(&self, p: &Project, width: f32, c: Palette, cx: &mut Context<Self>) -> Div {
        let id = p.id;
        let title = row()
            .min_w_0()
            .gap_3()
            .child(badge(project_icon(p.icon), project_ink(p, c)))
            .child(
                heading(c, p.name.clone(), text::DISPLAY)
                    .min_w_0()
                    .flex_1()
                    .truncate(),
            );
        let actions = row()
            .gap_2()
            .flex_none()
            .child(
                icon_button("project-manage", Icon::More, "Manage project", c)
                    .hover(move |d| d.bg(rgb(c.tint)))
                    .on_click(cx.listener(|s, _, _, cx| {
                        let state = &mut s.reports.projects;
                        state.managing = !state.managing;
                        state.adding_chat = false;
                        cx.notify();
                    })),
            )
            .child(
                action(c, "project-settings", "Edit project", false)
                    .on_click(cx.listener(move |s, _, _, cx| s.edit_project(Some(id), cx))),
            )
            .child(
                action(c, "project-schedule", "New schedule", false).on_click(cx.listener(
                    move |s, _, _, cx| {
                        if s.reports.draft.is_some() || s.reports.saving.is_some() {
                            s.reports.projects.error =
                                Some("Finish or close the draft in Schedules first.".into());
                            cx.notify();
                            return;
                        }
                        s.show_reports(Page::Schedules, cx);
                        s.new_schedule(Some(id), cx);
                    },
                )),
            )
            .child(
                action(c, "project-chat", "New chat", true)
                    .flex_row_reverse()
                    .gap_2()
                    .child(Icon::Plus.draw(14., c.on_accent))
                    .on_click(cx.listener(move |s, _, _, cx| s.start_project_chat(id, cx))),
            );
        let header = if width >= 760. {
            row().gap_3().child(title.flex_1()).child(actions)
        } else {
            column().gap_3().child(title).child(actions)
        };
        let work = self.project_work(p, c, cx);
        let context = project_context(p, c);
        let content = if width >= 880. {
            row()
                .items_start()
                .gap_5()
                .child(work.flex_1().min_w_0())
                .child(context.w(px(304.)).flex_none())
        } else {
            column().gap_4().child(work).child(context)
        };
        column()
            .gap_5()
            .child(header)
            .when(p.archived, |d| {
                d.child(label(
                    "Archived · Existing schedules still run.",
                    text::UI,
                    c.secondary,
                ))
            })
            .when(self.reports.projects.managing, |d| {
                d.child(self.project_management(p, c, cx))
            })
            .child(content)
    }

    fn project_work(&self, p: &Project, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        let chats: Vec<_> = self
            .chats
            .iter()
            .filter(|chat| p.chats.contains(&chat.chat_id))
            .collect();
        let schedules: Vec<_> = self
            .reports
            .schedules
            .iter()
            .rev()
            .filter(|s| s.spec.project == Some(p.id))
            .collect();
        let files = (state.files_task.is_none() && !state.files_error)
            .then_some(state.files.len() + p.shared.len());
        let mut tabs = row()
            .gap_2()
            .flex_wrap()
            .border_b_1()
            .border_color(rgb(c.border));
        for (section, name, id, count) in [
            (Section::Overview, "Overview", "project-overview", None),
            (Section::Chats, "Chats", "project-chats", Some(chats.len())),
            (Section::Files, "Files", "project-files", files),
            (
                Section::Schedules,
                "Schedules",
                "project-schedules",
                Some(schedules.len()),
            ),
        ] {
            let active = state.section == section;
            tabs = tabs.child(
                hit(id)
                    .role(gpui::Role::Button)
                    .aria_label(name)
                    .rounded_none()
                    .gap_2()
                    .px_1()
                    .py_2()
                    .border_b_2()
                    .border_color(if active {
                        rgb(c.accent).into()
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(move |d| d.bg(rgb(c.tint)))
                    .child(
                        label(name, text::UI, if active { c.accent } else { c.secondary })
                            .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .when_some(count, |d, n| {
                        d.child(
                            label(n.to_string(), text::CAPTION, c.secondary)
                                .px_1()
                                .rounded_md()
                                .bg(rgb(c.tint)),
                        )
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.reports.projects.section = section;
                        cx.notify();
                    })),
            );
        }
        let mut work = column().gap_3().child(tabs);
        match state.section {
            Section::Overview => work.child(self.project_overview(p, c, cx)),
            Section::Chats => {
                if chats.is_empty() {
                    return work.child(empty(
                        c,
                        Icon::Chat,
                        "No chats yet",
                        "Start a new chat to use this project’s instructions and facts.",
                    ));
                }
                let mut list = column().gap_1();
                for chat in chats {
                    list = list.child(row().child(self.saved_chat_row(chat, "project", c, cx)));
                }
                work.child(list)
            }
            Section::Schedules => {
                if schedules.is_empty() {
                    return work.child(empty(
                        c,
                        Icon::Calendar,
                        "No schedules yet",
                        "Create a schedule to run a report using this project’s context.",
                    ));
                }
                for schedule in schedules {
                    work = work.child(self.schedule_card(schedule, c, cx));
                }
                work
            }
            Section::Files => work
                .child(self.shared_files(p, c, cx))
                .child(heading(c, "From chats", text::UI))
                .child(self.project_files(c, cx)),
        }
    }

    fn project_files(&self, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        if state.files_task.is_some() {
            return label("Loading files…", text::UI, c.muted);
        }
        if state.files_error {
            return label(
                "Couldn’t load files. Refresh to try again.",
                text::UI,
                c.warning,
            );
        }
        if state.files.is_empty() {
            return empty(
                c,
                Icon::Attach,
                "No files yet",
                "Attachments and published artifacts from project chats will appear here.",
            );
        }
        let mut list = column().gap_1();
        for (i, file) in state.files.iter().enumerate() {
            let (chat, run, source) = (file.chat, file.run, file.source);
            let (icon, kind) = match source {
                Link::Artifact { revision, .. } => (Icon::File, format!("Artifact r{revision}")),
                _ => (Icon::Attach, "Attachment".into()),
            };
            let mut line = row().child(
                hit(format!("project-file-{i}"))
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .p_3()
                    .hover(move |r| r.bg(rgb(c.tint)))
                    .child(icon.draw(16., c.secondary))
                    .child(
                        label(file.name.clone(), text::UI, c.text)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(label(kind, text::SMALL, c.secondary))
                    .child(Icon::Right.draw(14., c.secondary))
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.open_search_hit(chat, run, source, cx)),
                    ),
            );
            if let Link::Artifact {
                artifact_id,
                revision,
            } = source
                && let Some(id) = state.selected
            {
                line = line.child(self.overview_pin(
                    id,
                    format!("artifact-{chat}-{artifact_id}-{revision}"),
                    c,
                    cx,
                ));
            }
            list = list.child(line);
        }
        list
    }
}

fn project_context(p: &Project, c: Palette) -> Div {
    let title = |icon: Icon, name: &'static str| {
        row()
            .gap_2()
            .child(icon.draw(15., c.secondary))
            .child(heading(c, name, text::UI))
    };
    let divider = || div().h(px(1.)).bg(rgb(c.border));
    let mut context = panel(c)
        .child(title(Icon::File, "Instructions"))
        .child(if p.instructions.is_empty() {
            label("No instructions yet.", text::UI, c.muted)
        } else {
            label(p.instructions.clone(), text::UI, c.secondary)
        })
        .child(divider())
        .child(title(Icon::Pin, "Saved facts"));
    if p.facts.is_empty() {
        context = context.child(label(
            "Ask the agent to remember a fact in a project chat, or add one in Edit project.",
            text::UI,
            c.muted,
        ));
    }
    for (key, value) in &p.facts {
        context = context.child(
            column()
                .gap_1()
                .child(label(key.clone(), text::SMALL, c.secondary))
                .child(label(value.clone(), text::UI, c.text)),
        );
    }
    context = context
        .child(divider())
        .child(title(Icon::Plug, "Connected tools"));
    if p.sources.is_empty() {
        context = context.child(label("No connected tools allowed.", text::UI, c.muted));
    }
    for source in &p.sources {
        context = context.child(
            row().gap_2().child(Icon::Check.draw(14., c.accent)).child(
                label(source_name(source), text::UI, c.secondary)
                    .min_w_0()
                    .flex_1(),
            ),
        );
    }
    context
}
