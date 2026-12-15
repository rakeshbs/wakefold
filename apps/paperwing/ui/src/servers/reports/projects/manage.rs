use super::*;
use gpui::{PromptButton, PromptLevel, Window};

enum Mutation {
    Save(Box<Project>),
    Apply(Change),
}
impl Servers {
    pub(super) fn project_management(
        &self,
        p: &Project,
        c: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = p.id;
        let revision = p.revision;
        let mut actions = row().gap_2().flex_wrap();
        for (name, title) in [
            ("pin", if p.pinned { "Unpin" } else { "Pin" }),
            ("archive", if p.archived { "Restore" } else { "Archive" }),
        ] {
            if name == "pin" && p.archived {
                continue;
            }
            actions = actions.child(action(c, format!("project-{name}"), title, false).on_click(
                cx.listener(move |s, _, _, cx| {
                    if let Some(mut p) = s.reports.projects.find(id).cloned() {
                        if name == "pin" {
                            p.pinned = !p.pinned;
                        } else {
                            p.archived = !p.archived;
                        }
                        s.change_membership(
                            Mutation::Save(Box::new(p)),
                            std::future::ready(true),
                            cx,
                        );
                    }
                }),
            ));
        }
        actions = actions
            .child(action(c, "project-duplicate", "Duplicate", false).on_click(
                cx.listener(move |s, _, _, cx| s.begin_project_edit(Some(id), true, cx)),
            ));
        if !p.archived {
            actions = actions.child(
                action(c, "project-add-chat", "Move chat here", false).on_click(cx.listener(
                    |s, _, _, cx| {
                        let state = &mut s.reports.projects;
                        state.adding_chat = !state.adding_chat;
                        cx.notify();
                    },
                )),
            );
        }
        actions=actions.child(div().flex_1()).child(action(c,"project-delete","Delete project",false).text_color(rgb(c.warning))
            .on_click(cx.listener(move |s,_,w,cx|{
                let answer=w.prompt(PromptLevel::Warning,"Delete this project?",Some("Permanently remove its shared file versions, settings and memory. Move or delete remaining chats and cancel active schedules first."),
                    &[PromptButton::cancel("Cancel"),PromptButton::new("Delete")],cx);
                s.change_membership(Mutation::Apply(Change::Delete{id,revision}),async move {answer.await==Ok(1)},cx);
            })));
        let mut panel = panel(c).child(actions);
        if self.reports.projects.adding_chat {
            let mut list = column()
                .id("move-chats")
                .max_h(px(216.))
                .overflow_y_scrollbar();
            for chat in self
                .chats
                .iter()
                .filter(|chat| !p.chats.contains(&chat.chat_id))
            {
                let chat_id = chat.chat_id;
                let owner = self
                    .reports
                    .projects
                    .entries
                    .iter()
                    .find(|p| p.chats.contains(&chat_id));
                list = list.child(
                    hit(format!("move-chat-{chat_id}"))
                        .gap_2()
                        .h(px(35.))
                        .flex_none()
                        .px_2()
                        .hover(move |d| d.bg(rgb(c.tint)))
                        .child(
                            label(
                                chat.title.clone().unwrap_or_else(|| "Empty chat".into()),
                                text::UI,
                                c.text,
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .child(
                            label(
                                owner.map_or_else(|| "Standalone".into(), |p| p.name.clone()),
                                text::SMALL,
                                c.secondary,
                            )
                            .max_w(px(180.))
                            .truncate(),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.confirm_project_move(chat_id, id, w, cx)
                        })),
                );
            }
            panel=panel.child(label("Choose an idle chat to move. Scheduled reports stay in their original project.",text::SMALL,c.secondary)).child(list);
        }
        panel
    }

    pub(in crate::servers) fn confirm_project_move(
        &mut self,
        chat: Uuid,
        to: Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &self.reports.projects;
        let Some(dest) = state.find(to) else {
            return;
        };
        let from = state
            .entries
            .iter()
            .find(|p| p.chats.contains(&chat))
            .map(|p| p.id);
        if from == Some(to) || dest.archived {
            return;
        }
        let answer=w.prompt(PromptLevel::Warning,&format!("Move chat to “{}”?",dest.name),
            Some("The transcript, workspace files and dashboards move with this chat. Old content may include private project data. Future turns use the destination’s memory and tool permissions."),
            &[PromptButton::cancel("Cancel"),PromptButton::new("Move chat")],cx);
        self.change_membership(
            Mutation::Apply(Change::Move { chat, from, to }),
            async move { answer.await == Ok(1) },
            cx,
        );
    }

    fn change_membership(
        &mut self,
        change: Mutation,
        confirm: impl Future<Output = bool> + 'static,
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
        state.error = None;
        let refresh = match &change {
            Mutation::Save(p) => Some(p.id),
            Mutation::Apply(Change::Delete { .. }) => None,
            Mutation::Apply(Change::Move { to, .. }) => Some(*to),
        };
        let selected = state.selected;
        state.saving = Some(cx.spawn(async move |view, cx| {
            if !confirm.await {
                let _ = view.update(cx, |s, cx| {
                    s.reports.projects.saving = None;
                    cx.notify();
                });
                return;
            }
            let result = runtime
                .spawn(async move {
                    match change {
                        Mutation::Save(p) => client.save_project(&p).await.map(|_| ()),
                        Mutation::Apply(change) => client.change_project(change).await,
                    }
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.saving = None;
                match result {
                    Ok(Ok(())) => {
                        state.adding_chat = false;
                        if state.selected == selected && s.report_page() == Some(Page::Projects) {
                            s.open_projects(refresh, cx);
                        } else {
                            s.load_projects(cx);
                        }
                    }
                    Ok(Err(e)) => state.error = Some(e.to_string()),
                    Err(_) => state.error = Some("Couldn’t update project.".into()),
                }
                cx.notify();
            });
        }));
    }
}
