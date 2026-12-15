//! Keep the draft separate from the last saved revision, including tool access.
use super::*;

struct Fact {
    key: Entity<TextInput>,
    value: Entity<TextInput>,
}

impl Fact {
    fn new(key: String, value: String, cx: &mut Context<Servers>) -> Self {
        Self {
            key: cx.new(|cx| TextInput::prefilled("Reopened ticket", key, cx)),
            value: cx.new(|cx| TextInput::prefilled("A reply after closure", value, cx)),
        }
    }
}

pub(super) struct Draft {
    pub(super) scroll: ScrollHandle,
    project: Project,
    name: Entity<TextInput>,
    instructions: Entity<TextInput>,
    facts: Vec<Fact>,
    query: Entity<TextInput>,
    sources: Vec<Source>,
    loading: Option<Task<()>>,
    unavailable: bool,
}

impl Draft {
    fn read(&self, cx: &Context<Servers>) -> Result<Project> {
        let mut project = self.project.clone();
        project.name = self.name.read(cx).text().trim().into();
        anyhow::ensure!(!project.name.is_empty(), "Enter a project name.");
        project.instructions = self.instructions.read(cx).text().trim().into();
        project.facts.clear();
        for fact in &self.facts {
            let key = fact.key.read(cx).text().trim();
            let value = fact.value.read(cx).text().trim();
            if key.is_empty() && value.is_empty() {
                continue;
            }
            anyhow::ensure!(
                !key.is_empty() && !value.is_empty(),
                "Enter both a name and a value for each fact."
            );
            anyhow::ensure!(
                project.facts.insert(key.into(), value.into()).is_none(),
                "Give each fact a different name."
            );
        }
        Ok(project)
    }
}

impl Servers {
    pub(super) fn edit_project(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        self.begin_project_edit(id, false, cx);
    }

    pub(super) fn begin_project_edit(
        &mut self,
        id: Option<Uuid>,
        duplicate: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        let state = &mut self.reports.projects;
        if state.saving.is_some() {
            return;
        }
        let mut project = match id {
            Some(id) => {
                let Some(project) = state.find(id).cloned() else {
                    return;
                };
                project
            }
            None => Project {
                id: Uuid::new_v4(),
                ..Project::default()
            },
        };
        if duplicate {
            project.id = Uuid::new_v4();
            project.name = format!("{} copy", project.name.chars().take(95).collect::<String>());
            project.revision = 0;
            project.chats.clear();
            project.shared.clear();
            project.pinned = false;
            project.archived = false;
        }
        let query = cx.new(|cx| TextInput::with_placeholder("Find an account or tool", cx));
        cx.observe(&query, |_, _, cx| cx.notify()).detach();
        let loading = cx.spawn(async move |view, cx| {
            let result = runtime
                .spawn(async move { client.get::<Vec<Source>>("projects/sources").await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let Some(draft) = &mut s.reports.projects.draft else {
                    return;
                };
                draft.loading = None;
                match result {
                    Ok(Ok(sources)) => {
                        for source in sources {
                            if !draft.project.permits(&source) {
                                draft.sources.push(source);
                            }
                        }
                    }
                    _ => draft.unavailable = true,
                }
                cx.notify();
            });
        });
        state.error = None;
        state.draft = Some(Draft {
            scroll: ScrollHandle::new(),
            name: cx.new(|cx| TextInput::prefilled("Support tickets", project.name.clone(), cx)),
            instructions: cx.new(|cx| {
                TextInput::credential(
                    "How should the agent work on this project?".into(),
                    project.instructions.clone(),
                    true,
                    false,
                    cx,
                )
            }),
            facts: project
                .facts
                .iter()
                .map(|(k, v)| Fact::new(k.clone(), v.clone(), cx))
                .collect(),
            sources: project.sources.clone(),
            project,
            query,
            loading: Some(loading),
            unavailable: false,
        });
        cx.notify();
    }

    fn save_project(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let state = &mut self.reports.projects;
        if state.saving.is_some() {
            return;
        }
        let Some(draft) = &state.draft else {
            return;
        };
        let project = match draft.read(cx) {
            Ok(p) => p,
            Err(e) => {
                state.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let runtime = self.runtime.handle().clone();
        state.error = None;
        state.saving = Some(cx.spawn(async move |view, cx| {
            let result = runtime
                .spawn(async move { client.save_project(&project).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.saving = None;
                match result {
                    Ok(Ok(p)) => {
                        state.loading = None;
                        if state.selected != Some(p.id) {
                            state.folder = Some(cx.new(|cx| {
                                TextInput::with_placeholder("Optional folder, e.g. Sales/2026", cx)
                            }));
                            state.archived = false;
                            state.section = Section::Overview;
                            state.filter = None;
                        }
                        state.selected = Some(p.id);
                        state.managing = false;
                        state.draft = None;
                        state.upsert(p);
                        s.load_project_files(cx);
                    }
                    Ok(Err(e)) => state.error = Some(e.to_string()),
                    Err(_) => state.error = Some("Couldn’t save the project. Try again.".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn project_editor(&self, draft: &Draft, c: Palette, cx: &mut Context<Self>) -> Div {
        let new = draft.project.revision == 0;
        let mut controls = row()
            .gap_2()
            .flex_wrap()
            .child(heading(
                c,
                if new { "New project" } else { "Edit project" },
                text::TITLE,
            ))
            .child(div().flex_1());
        if self.reports.projects.saving.is_some() {
            return controls.child(label("Saving…", text::UI, c.muted));
        }
        controls = controls
            .child(action(c, "project-cancel", "Cancel", false).on_click(
                cx.listener(|s, _, _, cx| s.open_projects(s.reports.projects.selected, cx)),
            ))
            .child(
                action(
                    c,
                    "project-save",
                    if new {
                        "Create project"
                    } else {
                        "Save changes"
                    },
                    true,
                )
                .on_click(cx.listener(|s, _, _, cx| s.save_project(cx))),
            );
        let basics = panel(c)
            .child(appearance(&draft.project, c, cx))
            .child(row().child(mcp::field(
                c,
                "project-name".into(),
                "Project name",
                &draft.name,
            )))
            .child(row().child(mcp::field(
                c,
                "project-instructions".into(),
                "Instructions for chats and scheduled reports",
                &draft.instructions,
            )));
        let mut facts =
            panel(c)
                .child(
                    row()
                        .gap_2()
                        .child(heading(c, "Saved facts", text::UI))
                        .child(div().flex_1())
                        .child(action(c, "project-add-fact", "Add fact", false).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(d) = &mut s.reports.projects.draft {
                                    d.facts.push(Fact::new(String::new(), String::new(), cx));
                                    cx.notify();
                                }
                            }),
                        )),
                )
                .child(label(
                    "Forgetting a fact leaves earlier chats and reports intact.",
                    text::SMALL,
                    c.secondary,
                ));
        for (i, fact) in draft.facts.iter().enumerate() {
            facts = facts.child(
                row()
                    .gap_2()
                    .child(mcp::field(c, format!("fact-key-{i}"), "Name", &fact.key))
                    .child(mcp::field(
                        c,
                        format!("fact-value-{i}"),
                        "Value",
                        &fact.value,
                    ))
                    .child(action(c, format!("forget-{i}"), "Forget", false).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if let Some(d) = &mut s.reports.projects.draft
                                && i < d.facts.len()
                            {
                                d.facts.remove(i);
                                cx.notify();
                            }
                        }),
                    )),
            );
        }
        let mut form = panel(c)
            .child(heading(
                c,
                format!(
                    "Connected tools  ·  {} allowed",
                    draft.project.sources.len()
                ),
                text::UI,
            ))
            .child(label(
                "Server permissions and approval rules still apply.",
                text::SMALL,
                c.secondary,
            ));
        if draft.loading.is_some() {
            form = form.child(label("Loading connected tools…", text::SMALL, c.muted));
        } else if draft.unavailable {
            form = form.child(label(
                "Couldn’t check available tools. Saved selections are shown.",
                text::SMALL,
                c.warning,
            ));
        } else if draft.sources.is_empty() {
            form = form.child(label(
                "Add a connection or an MCP tool to make it available here.",
                text::SMALL,
                c.muted,
            ));
        }
        if !draft.sources.is_empty() {
            let query = draft.query.read(cx).text().trim().to_lowercase();
            form = form.child(row().child(mcp::field(
                c,
                "project-search".into(),
                "Filter tools",
                &draft.query,
            )));
            let mut list = column()
                .id("project-tools")
                .gap_1()
                .max_h(px(220.))
                .overflow_y_scrollbar();
            for (i, source) in draft.sources.iter().enumerate() {
                let name = source_name(source);
                if !name.to_lowercase().contains(&query) {
                    continue;
                }
                let selected = draft.project.permits(source);
                let source = source.clone();
                list = list.child(
                    row()
                        .gap_2()
                        .flex_none()
                        .py_1()
                        .child(label(name, text::UI, c.text).flex_1().min_w_0())
                        .child(
                            action(
                                c,
                                format!("project-tool-{i}"),
                                if selected { "Allowed" } else { "Allow" },
                                selected,
                            )
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    if let Some(d) = &mut s.reports.projects.draft {
                                        if d.project.permits(&source) {
                                            d.project.sources.retain(|item| item != &source);
                                        } else {
                                            d.project.sources.push(source.clone());
                                        }
                                        cx.notify();
                                    }
                                },
                            )),
                        ),
                );
            }
            form = form.child(list);
        }
        column()
            .gap_4()
            .child(controls)
            .child(basics)
            .child(facts)
            .child(form)
    }
}

fn appearance(p: &Project, c: Palette, cx: &mut Context<Servers>) -> Div {
    let mut row = row()
        .gap_1()
        .flex_wrap()
        .child(heading(c, "Icon", text::UI).mr_2());
    for (i, (symbol, title)) in [
        (Symbol::Folder, "Folder"),
        (Symbol::Chart, "Dashboard"),
        (Symbol::Calendar, "Calendar"),
        (Symbol::Book, "Library"),
        (Symbol::Chat, "Chat"),
        (Symbol::Code, "Computer"),
    ]
    .into_iter()
    .enumerate()
    {
        row = row.child(
            icon_button(format!("project-icon-{i}"), project_icon(symbol), title, c)
                .when(p.icon == symbol, |d| {
                    d.bg(rgb(c.tint))
                        .border_1()
                        .border_color(rgb(project_ink(p, c)))
                })
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(d) = &mut s.reports.projects.draft {
                        d.project.icon = symbol;
                        cx.notify();
                    }
                })),
        );
    }
    row = row
        .child(div().flex_1())
        .child(heading(c, "Color", text::UI).mx_2());
    for (i, (color, title, ink)) in [
        (Color::Auto, "Automatic", c.secondary),
        (Color::Accent, "Green", c.accent),
        (Color::Blue, "Blue", c.icon_blue),
        (Color::Purple, "Purple", c.artifact),
        (Color::Coral, "Coral", c.icon_coral),
    ]
    .into_iter()
    .enumerate()
    {
        row = row.child(
            hit(format!("project-color-{i}"))
                .role(gpui::Role::Button)
                .aria_label(title)
                .justify_center()
                .size(px(25.))
                .rounded_full()
                .when(color == p.color, |d| d.border_1().border_color(rgb(ink)))
                .when(color == Color::Auto, |d| d.child(label("A", text::UI, ink)))
                .when(color != Color::Auto, |d| d.child(dot(ink).size(px(15.))))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(d) = &mut s.reports.projects.draft {
                        d.project.color = color;
                        cx.notify();
                    }
                })),
        );
    }
    row
}
