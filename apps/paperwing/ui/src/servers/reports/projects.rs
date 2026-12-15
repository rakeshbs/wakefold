//! Project browsing and editing on the selected server.
mod editor;
#[cfg(test)]
mod tests;
use super::*;
use wakefold_chat_ui::projects::{FileLink, Project};
use wakefold_chat_ui::search::Source as Link;

#[derive(Default)]
pub(super) struct Projects {
    pub(super) requested: bool,
    pub(super) tag: Option<reqwest::header::HeaderValue>,
    load_failed: bool,
    entries: Vec<Project>,
    selected: Option<Uuid>,
    files: Vec<FileLink>,
    draft: Option<editor::Draft>,
    loading: Option<Task<()>>,
    files_task: Option<Task<()>>,
    saving: Option<Task<()>>,
    error: Option<String>,
    files_error: bool,
}

impl Projects {
    pub(super) fn busy(&self) -> bool {
        self.loading.is_some() || self.saving.is_some()
    }
    pub(super) fn find(&self, id: Uuid) -> Option<&Project> {
        self.entries.iter().find(|p| p.id == id)
    }
    fn upsert(&mut self, saved: Project) {
        self.entries.retain(|p| p.id != saved.id);
        self.entries.push(saved);
    }
}

fn project_ink(id: Uuid, c: Palette) -> u32 {
    match id.as_bytes()[15] % 4 {
        0 => c.accent,
        1 => c.icon_blue,
        2 => c.artifact,
        _ => c.icon_coral,
    }
}

impl Servers {
    pub(in crate::servers) fn project_tree(&self, c: Palette, cx: &mut Context<Self>) -> Div {
        let projects = &self.reports.projects;
        let page = self.report_page() == Some(Page::Projects);
        let active = if page {
            projects.selected
        } else if self.chat_visible() {
            self.chat_project().map(|p| p.id)
        } else {
            None
        };
        let collapsed = self.profiles.projects_collapsed;
        let parent = nav(
            c,
            "show-projects",
            Icon::Folder,
            "Projects",
            page && (active.is_none()
                || collapsed
                || !projects
                    .entries
                    .iter()
                    .rev()
                    .take(3)
                    .any(|p| Some(p.id) == active)),
        )
        .flex_1()
        .on_click(cx.listener(|s, _, _, cx| s.open_projects(None, cx)));
        if projects.entries.is_empty() {
            return row().flex_none().child(parent);
        }
        let toggle = icon_button(
            "toggle-projects",
            if collapsed { Icon::Right } else { Icon::Down },
            if collapsed {
                "Expand projects"
            } else {
                "Collapse projects"
            },
            c,
        )
        .hover(move |d| d.bg(rgb(c.tint)))
        .on_click(cx.listener(|s, _, _, cx| {
            s.profiles.projects_collapsed = !s.profiles.projects_collapsed;
            s.persist_current_profiles();
            cx.notify();
        }));
        let mut tree = column()
            .flex_none()
            .child(row().child(parent).child(toggle));
        if !collapsed {
            let mut branch = column()
                .ml(px(21.))
                .pl_2()
                .border_l_1()
                .border_color(rgb(c.border))
                .mb_1();
            for p in projects.entries.iter().rev().take(3) {
                let id = p.id;
                let selected = active == Some(id);
                let name = p.name.clone();
                branch = branch.child(
                    hit(format!("recent-project-{id}"))
                        .role(gpui::Role::Button)
                        .aria_label(name.clone())
                        .h(px(30.))
                        .gap_2()
                        .px_2()
                        .min_w_0()
                        .when(selected, |d| d.bg(rgb(c.tint)))
                        .hover(move |d| d.bg(rgb(c.tint)))
                        .child(Icon::Folder.draw(14., project_ink(id, c)))
                        .child(
                            label(
                                name.clone(),
                                text::UI,
                                if selected { c.text } else { c.secondary },
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .tooltip(move |w, cx| {
                            gpui::component::tooltip::Tooltip::new(name.clone()).build(w, cx)
                        })
                        .on_click(cx.listener(move |s, _, _, cx| s.open_projects(Some(id), cx))),
                );
            }
            tree = tree.child(branch);
        }
        tree
    }

    pub(in crate::servers) fn chat_project(&self) -> Option<&Project> {
        let chat = self.chat?;
        self.reports
            .projects
            .entries
            .iter()
            .find(|p| p.chats.contains(&chat))
    }

    pub(super) fn project_caption(&self, id: Option<Uuid>, c: Palette) -> Option<Div> {
        let id = id?;
        let name = self
            .reports
            .projects
            .find(id)
            .map_or_else(|| id.to_string(), |p| p.name.clone());
        Some(label(
            format!("Project  ·  {name}  ·  Uses current instructions and facts"),
            text::SMALL,
            c.secondary,
        ))
    }

    pub(in crate::servers) fn open_projects(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        self.show_reports(Page::Projects, cx);
        self.reports.projects.selected = id;
        self.reports.projects.draft = None;
        self.reports.projects.error = None;
        self.load_projects(cx);
        self.load_project_files(cx);
    }

    pub(super) fn load_projects(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        let state = &mut self.reports.projects;
        state.requested = true;
        let tag = state.tag.clone();
        state.loading = Some(cx.spawn(async move |view, cx| {
            let reply = runtime
                .spawn(async move { client.projects(tag).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.loading = None;
                let failed = state.load_failed;
                state.load_failed = !matches!(reply, Ok(Ok(_)));
                if let Ok(Ok(Some((entries, tag)))) = reply {
                    state.tag = tag;
                    state.entries = entries;
                } else if !failed && !state.load_failed && !state.entries.is_empty() {
                    return;
                }
                cx.notify();
            });
        }));
    }

    fn load_project_files(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.reports.projects;
        state.files.clear();
        state.files_error = false;
        state.files_task = None;
        let (Some(id), Some(client)) = (state.selected, self.client.clone()) else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        state.files_task = Some(cx.spawn(async move |view, cx| {
            let reply = runtime
                .spawn(async move { client.get(&format!("projects/{id}/files")).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.files_task = None;
                match reply {
                    Ok(Ok(files)) => state.files = files,
                    _ => state.files_error = true,
                }
                cx.notify();
            });
        }));
    }

    fn start_project_chat(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let state = &mut self.reports.projects;
        if state.saving.is_some() {
            return;
        }
        let runtime = self.runtime.handle().clone();
        state.error = None;
        state.saving = Some(cx.spawn(async move |view, cx| {
            let reply = runtime
                .spawn(async move { client.project_chat(id).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let visible = s.report_page() == Some(Page::Projects);
                let state = &mut s.reports.projects;
                state.saving = None;
                match reply {
                    Ok(Ok(chat)) => {
                        state.loading = None;
                        if let Some(index) = state.entries.iter().position(|p| p.id == id) {
                            state.entries[index].chats.insert(chat);
                            state.entries[index..].rotate_left(1);
                        }
                        if visible && state.selected == Some(id) {
                            s.select_chat(chat, cx);
                        }
                    }
                    _ => state.error = Some("Couldn’t start a project chat. Try again.".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn project_view(&self, scroll: &ScrollHandle, cx: &mut Context<Self>) -> Div {
        let c = crate::theme::palette(cx);
        let state = &self.reports.projects;
        let mut body = column()
            .w_full()
            .max_w(px(940.))
            .flex_none()
            .p_6()
            .gap_3()
            .child(label(
                format!("{}  ·  {}", self.active.name, self.active.url),
                text::SMALL,
                c.muted,
            ));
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
        } else if let Some(project) = state.selected.and_then(|id| state.find(id)) {
            body = body.child(self.project_detail(project, c, cx));
        } else {
            body = body
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(heading(c, "Your projects", text::TITLE))
                        .child(div().flex_1())
                        .child(
                            action(c, "project-reload", "Refresh", false)
                                .on_click(cx.listener(|s, _, _, cx| s.open_projects(None, cx))),
                        )
                        .child(
                            action(c, "project-new", "New project", true)
                                .on_click(cx.listener(|s, _, _, cx| s.edit_project(None, cx))),
                        ),
                )
                .child(label(
                    "Share instructions and facts across chats and scheduled reports.",
                    text::UI,
                    c.secondary,
                ));
            if state.loading.is_some() && state.entries.is_empty() && state.tag.is_none() {
                body = body.child(label("Loading projects…", text::UI, c.muted));
            } else if state.entries.is_empty() && state.error.is_none() {
                body = body.child(
                    panel(c)
                        .child(heading(c, "Start a project", text::BODY))
                        .child(label(
                            "Name your project, add facts and choose connected tools.",
                            text::UI,
                            c.secondary,
                        )),
                );
            }
            for project in state.entries.iter().rev() {
                let id = project.id;
                let chats = self
                    .chats
                    .iter()
                    .filter(|chat| project.chats.contains(&chat.chat_id))
                    .count();
                let reports = self
                    .reports
                    .schedules
                    .iter()
                    .filter(|s| s.spec.project == Some(id))
                    .count();
                let stats = format!(
                    "Chats  {chats}    ·    Facts  {}    ·    Schedules  {reports}    ·    Tools  {}",
                    project.facts.len(),
                    project.sources.len()
                );
                body = body.child(
                    panel(c)
                        .child(
                            row()
                                .gap_3()
                                .child(Icon::Folder.draw(18., c.accent))
                                .child(
                                    heading(c, project.name.clone(), text::BODY)
                                        .flex_1()
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(
                                    action(c, format!("project-open-{id}"), "Open", false)
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.open_projects(Some(id), cx)
                                        })),
                                ),
                        )
                        .child(label(stats, text::SMALL, c.secondary)),
                );
            }
        }
        column().min_h_0().flex_1().child(scroll_pane(
            "project-scrollbar",
            column()
                .id("project-page")
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(body),
            scroll,
        ))
    }

    fn project_detail(&self, p: &Project, c: Palette, cx: &mut Context<Self>) -> Div {
        let id = p.id;
        let state = &self.reports.projects;
        let mut detail = column()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        action(c, "projects-back", "All projects", false)
                            .on_click(cx.listener(|s, _, _, cx| s.open_projects(None, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        action(c, "project-settings", "Edit project", false)
                            .on_click(cx.listener(move |s, _, _, cx| s.edit_project(Some(id), cx))),
                    )
                    .child(
                        action(c, "project-schedule", "New schedule", false).on_click(cx.listener(
                            move |s, _, _, cx| {
                                if s.reports.draft.is_some() || s.reports.saving.is_some() {
                                    s.reports.projects.error = Some(
                                        "Finish or close the draft in Schedules first.".into(),
                                    );
                                    cx.notify();
                                    return;
                                }
                                s.show_reports(Page::Schedules, cx);
                                s.new_schedule(Some(id), cx);
                            },
                        )),
                    )
                    .child(
                        action(c, "project-chat", "New project chat", true)
                            .on_click(cx.listener(move |s, _, _, cx| s.start_project_chat(id, cx))),
                    ),
            )
            .child(heading(c, p.name.clone(), text::TITLE));
        let mut memory = panel(c)
            .child(heading(c, "Instructions", text::UI))
            .child(label(
                if p.instructions.is_empty() {
                    "No project instructions yet.".into()
                } else {
                    p.instructions.clone()
                },
                text::UI,
                c.secondary,
            ))
            .child(heading(c, "Saved facts", text::UI));
        if p.facts.is_empty() {
            memory = memory.child(label(
                "Ask the agent to remember a fact in a project chat, or add one in Edit project.",
                text::UI,
                c.muted,
            ));
        }
        for (key, value) in &p.facts {
            memory = memory.child(label(format!("{key}  ·  {value}"), text::UI, c.text));
        }
        memory = memory.child(heading(c, "Connected tools", text::UI));
        if p.sources.is_empty() {
            memory = memory.child(label("No connected tools allowed.", text::UI, c.secondary));
        }
        for source in &p.sources {
            memory = memory.child(label(source_name(source), text::UI, c.secondary));
        }
        detail = detail.child(memory).child(heading(c, "Chats", text::TITLE));
        let mut chats = self
            .chats
            .iter()
            .filter(|chat| p.chats.contains(&chat.chat_id))
            .peekable();
        if chats.peek().is_none() {
            detail = detail.child(label(
                "Start a project chat to use this context.",
                text::UI,
                c.muted,
            ));
        }
        for chat in chats {
            detail = detail.child(row().child(self.saved_chat_row(chat, "project", c, cx)));
        }
        detail = detail.child(heading(c, "Files and artifacts", text::TITLE));
        if state.files_task.is_some() {
            detail = detail.child(label("Loading files…", text::UI, c.muted));
        } else if state.files_error {
            detail = detail.child(label(
                "Couldn’t load files. Reopen the project to retry.",
                text::UI,
                c.warning,
            ));
        } else if state.files.is_empty() {
            detail = detail.child(label(
                "Attachments and published artifacts from these chats will appear here.",
                text::UI,
                c.muted,
            ));
        }
        for (i, file) in state.files.iter().enumerate() {
            let (chat, run, source) = (file.chat, file.run, file.source);
            let kind = match source {
                Link::Artifact { revision, .. } => format!("Artifact r{revision}"),
                _ => "Attachment".into(),
            };
            detail = detail.child(
                hit(format!("project-file-{i}"))
                    .gap_2()
                    .py_2()
                    .px_2()
                    .hover(move |r| r.bg(rgb(c.tint)))
                    .child(label(kind, text::SMALL, c.secondary))
                    .child(
                        label(file.name.clone(), text::UI, c.text)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(label("Open", text::SMALL, c.accent))
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.open_search_hit(chat, run, source, cx)),
                    ),
            );
        }
        detail = detail.child(heading(c, "Schedules", text::TITLE));
        let mut schedules = self
            .reports
            .schedules
            .iter()
            .rev()
            .filter(|s| s.spec.project == Some(id))
            .peekable();
        if schedules.peek().is_none() {
            detail = detail.child(label("No project schedules yet.", text::UI, c.muted));
        }
        for schedule in schedules {
            detail = detail.child(self.schedule_card(schedule, c, cx));
        }
        detail
    }
}

fn source_name(source: &Source) -> String {
    match source {
        Source::Connection { account, .. } => format!("{}  ·  {account}", source.label()),
        _ => source.label(),
    }
}
