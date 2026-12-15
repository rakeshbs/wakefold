//! Project browsing and editing on the selected server.
mod editor;
mod library;
mod manage;
mod overview;
#[cfg(test)]
mod tests;
mod view;
use super::*;
use wakefold_chat_ui::projects::{Change, Color, FileLink, Project, Symbol};
use wakefold_chat_ui::search::Source as Link;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Overview,
    Chats,
    Files,
    Schedules,
}

#[derive(Default)]
pub(super) struct Projects {
    pub(super) requested: bool,
    pub(super) tag: Option<reqwest::header::HeaderValue>,
    load_failed: bool,
    entries: Vec<Project>,
    filter: Option<Entity<TextInput>>,
    alphabetical: bool,
    archived: bool,
    managing: bool,
    adding_chat: bool,
    folder: Option<Entity<TextInput>>,
    versions: Option<Uuid>,
    transfer: Option<Task<()>>,
    section: Section,
    selected: Option<Uuid>,
    files: Vec<FileLink>,
    boards: Vec<wakefold_chat_ui::live::Dashboard>,
    boards_task: Option<Task<()>>,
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
    fn sidebar(&self) -> impl Iterator<Item = &Project> {
        let active = self.entries.iter().rev().filter(|p| !p.archived);
        active
            .clone()
            .filter(|p| p.pinned)
            .chain(active.filter(|p| !p.pinned).take(3))
    }

    fn upsert(&mut self, saved: Project) {
        self.entries.retain(|p| p.id != saved.id);
        self.entries.push(saved);
    }
}

fn project_ink(p: &Project, c: Palette) -> u32 {
    match p.color {
        Color::Auto => {
            [c.accent, c.icon_blue, c.artifact, c.icon_coral][usize::from(p.id.as_bytes()[15] % 4)]
        }
        Color::Accent => c.accent,
        Color::Blue => c.icon_blue,
        Color::Purple => c.artifact,
        Color::Coral => c.icon_coral,
    }
}
fn project_icon(icon: Symbol) -> Icon {
    match icon {
        Symbol::Folder => Icon::Folder,
        Symbol::Chart => Icon::Dashboard,
        Symbol::Book => Icon::Library,
        Symbol::Calendar => Icon::Calendar,
        Symbol::Chat => Icon::Chat,
        Symbol::Code => Icon::Computer,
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
                || !projects.sidebar().any(|p| Some(p.id) == active)),
        )
        .flex_1()
        .on_click(cx.listener(|s, _, _, cx| s.open_projects(None, cx)));
        if projects.sidebar().next().is_none() {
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
            for p in projects.sidebar() {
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
                        .child(project_icon(p.icon).draw(14., project_ink(p, c)))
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
                        .when(p.pinned, |d| d.child(Icon::Pin.draw(12., c.muted)))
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
        if id.is_none() && self.reports.projects.filter.is_none() {
            let filter = cx.new(|cx| TextInput::with_placeholder("Search projects", cx));
            cx.observe(&filter, |_, _, cx| cx.notify()).detach();
            self.reports.projects.filter = Some(filter);
        }
        self.reports.projects.managing = false;
        self.reports.projects.adding_chat = false;
        self.reports.projects.section = Section::Overview;
        self.reports.projects.folder = id.map(|_| {
            cx.new(|cx| TextInput::with_placeholder("Optional folder, e.g. Sales/2026", cx))
        });
        self.reports.projects.versions = None;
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
        state.boards.clear();
        state.boards_task = None;
        state.files.clear();
        state.files_error = false;
        state.files_task = None;
        let (Some(id), Some(client)) = (state.selected, self.client.clone()) else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        let api = client.clone();
        let handle = runtime.clone();
        state.boards_task = Some(cx.spawn(async move |view, cx| {
            let result = handle
                .spawn(async move { api.get("live-dashboards").await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.boards_task = None;
                if let Ok(Ok(boards)) = result {
                    state.boards = boards;
                    cx.notify();
                }
            });
        }));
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
}

fn source_name(source: &Source) -> String {
    match source {
        Source::Connection { account, .. } => format!("{}  ·  {account}", source.label()),
        _ => source.label(),
    }
}
