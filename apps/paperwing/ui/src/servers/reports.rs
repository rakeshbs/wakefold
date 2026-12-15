//! Schedules and the inbox belong to the selected daemon. Dropping Reports
//! on a server change also drops all pending GPUI response handlers.
mod alerts;
mod projects;
use super::*;
use crate::theme::Palette;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use wakefold_chat_ui::schedules::{
    Cadence, Calendar, Command, Occurrence, Schedule, Source, Spec, State as Phase,
    Status as ScheduleStatus, local_time, local_zone, now,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Projects,
    Schedules,
    Inbox,
}

impl Page {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Projects => "Projects",
            Self::Schedules => "Schedules",
            Self::Inbox => "Inbox",
        }
    }
}

struct Draft {
    project: Option<Uuid>,
    id: Uuid,
    title: Entity<TextInput>,
    prompt: Entity<TextInput>,
    start: Entity<TextInput>,
    zone: Entity<TextInput>,
    cadence: Cadence,
    source: Source,
    filter: Entity<TextInput>,
    selecting: bool,
}

impl Draft {
    fn spec(&self, cx: &Context<Servers>) -> Spec {
        let value = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
        Spec {
            project: self.project,
            id: self.id,
            title: value(&self.title),
            prompt: value(&self.prompt),
            calendar: Calendar {
                cadence: self.cadence,
                start: value(&self.start),
                zone: value(&self.zone),
            },
            source: self.source.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Reports {
    alerts: alerts::Inbox,
    projects: projects::Projects,
    pub(super) schedules: Vec<Schedule>,
    sources: Vec<Source>,
    draft: Option<Draft>,
    expanded: Option<Uuid>,
    cancelling: Option<Uuid>,
    poll: Option<Task<()>>,
    refresh: Arc<tokio::sync::Notify>,
    saving: Option<Task<()>>,
    loading_sources: Option<Task<()>>,
    error: Option<String>,
    unavailable: bool,
    loaded: bool,
    attention: BTreeSet<(Uuid, Option<i64>, &'static str)>,
    limit: usize,
}

fn alert(cx: &mut Context<Servers>, chat: Uuid, message: &'static str) {
    // Keep report contents, source names and chat titles off the lock screen.
    cx.show_system_notification(gpui::SystemNotification {
        tag: format!("paperwing-{chat}").into(),
        title: message.into(),
        body: "Open the Paperwing inbox to review it.".into(),
        actions: Vec::new(),
    });
}

impl Servers {
    /// Show the concrete operation the daemon is waiting to approve. Unrecognized
    /// arguments use the generic approval card with the complete JSON payload.
    pub(super) fn schedule_approval(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Option<(String, String, &'static str)> {
        use serde::Deserialize;
        use wakefold_chat_ui::schedules::{Action, CreateSchedule, ManageSchedule};

        let mut server = format!("{}  ·  {}", self.active.name, self.active.url);
        if let Some(project) = self.chat_project() {
            server.push_str(&format!("\nProject  ·  {}", project.name));
        }
        match name {
            "schedules.create" => {
                let CreateSchedule {
                    title,
                    prompt,
                    calendar,
                    source,
                } = CreateSchedule::deserialize(arguments).ok()?;
                let first = calendar.first().ok()?;
                let mut label = source.label();
                if let Source::Connection { account, .. } = &source {
                    label.push_str(&format!("  ·  {account}"));
                }
                let cadence = calendar.cadence.label();
                let zone = calendar.zone;
                let start = local_time(first, &zone);
                let tools = source.tools();
                Some((
                    format!("Schedule “{title}”"),
                    format!(
                        "{cadence}  ·  First run {start} {zone}\nServer  ·  {server}\nSource  ·  {label}\nAllowed tools  ·  {tools}\n\n{prompt}"
                    ),
                    "Create schedule",
                ))
            }
            "schedules.manage" => {
                let ManageSchedule { id, title, action } =
                    ManageSchedule::deserialize(arguments).ok()?;
                let (button, effect) = match action {
                    Action::RunNow => (
                        "Run now",
                        "Start one report and keep the existing schedule.",
                    ),
                    Action::Pause => ("Pause schedule", "Suspend future automatic runs."),
                    Action::Resume => (
                        "Resume schedule",
                        "Resume automatic runs and skip dates missed while paused.",
                    ),
                    Action::Cancel => (
                        "Cancel future runs",
                        "Permanently cancel future runs. History and work in progress will remain.",
                    ),
                };
                Some((
                    format!("{button}  ·  {title}"),
                    format!("{effect}\nServer  ·  {server}\nSchedule ID  ·  {id}"),
                    button,
                ))
            }
            _ => None,
        }
    }

    pub(super) fn report_page(&self) -> Option<Page> {
        self.history.as_ref().and_then(|h| h.page)
    }

    pub(super) fn show_reports(&mut self, page: Page, cx: &mut Context<Self>) {
        self.show_chat_history(cx);
        if let Some(h) = &mut self.history {
            h.page = Some(page);
        }
        self.reports.limit = 50;
        self.reports.cancelling = None;
        self.reports.refresh.notify_one();
        cx.notify();
    }

    fn notifications(&self) -> bool {
        self.profiles
            .notification_servers
            .contains(&self.active.url)
    }

    pub(super) fn update_inbox(&mut self, reconnected: bool, cx: &mut Context<Self>) {
        if reconnected || !self.reports.projects.requested {
            self.load_projects(cx);
        }
        let attention = self
            .chats
            .iter()
            .filter(|chat| chat.group() == history::Group::Attention)
            .filter_map(|chat| Some((chat.chat_id, chat.latest_run_id, chat.state_label()?)))
            .collect::<BTreeSet<_>>();
        if self.notifications() && !reconnected {
            for &(chat, _, status) in attention.difference(&self.reports.attention) {
                alert(
                    cx,
                    chat,
                    match status {
                        "Needs approval" => "Approval requested",
                        "Needs a choice" => "A choice is waiting",
                        _ => "A run failed",
                    },
                );
            }
        }
        self.reports.attention = attention;
        if !reconnected && self.reports.poll.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        let refresh = self.reports.refresh.clone();
        self.reports.poll = Some(cx.spawn(async move |view, cx| {
            let mut baseline = true;
            loop {
                let client = client.clone();
                let Ok((response, alerts)) = runtime
                    .spawn(async move {
                        tokio::join!(
                            client.get::<Vec<Schedule>>("schedules"),
                            client.dashboard_alerts()
                        )
                    })
                    .await
                else {
                    return;
                };
                let ok = response.is_ok();
                let updated = view.update(cx, |s, cx| {
                    s.receive_alerts(alerts, baseline, cx);
                    if s.reports.projects.tag.is_some() && !s.reports.projects.busy() {
                        s.load_projects(cx);
                    }
                    let changed = !s.reports.loaded || s.reports.unavailable == ok;
                    s.reports.loaded = true;
                    s.reports.unavailable = !ok;
                    if let Ok(data) = response {
                        if !baseline && s.notifications() && matches!(s.status, Status::Connected) {
                            s.notify_reports(&data, cx);
                        }
                        if data != s.reports.schedules {
                            s.reports.schedules = data;
                            cx.notify();
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                    s.report_page().is_some()
                });
                let Ok(visible) = updated else { return };
                baseline = !ok;
                let signal = refresh.clone();
                let delay = if visible && ok {
                    3
                } else if ok {
                    12
                } else {
                    30
                };
                if runtime
                    .spawn(async move {
                        tokio::select! {
                            _ = signal.notified() => (),
                            _ = tokio::time::sleep(Duration::from_secs(delay)) => (),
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

    fn notify_reports(&self, data: &[Schedule], cx: &mut Context<Self>) {
        let previous = self
            .reports
            .schedules
            .iter()
            .flat_map(|s| &s.history)
            .filter(|r| !r.state.busy())
            .map(|r| r.chat)
            .collect::<BTreeSet<_>>();
        for run in data
            .iter()
            .flat_map(|s| &s.history)
            .filter(|r| !previous.contains(&r.chat))
        {
            match run.state {
                Phase::Completed => alert(cx, run.chat, "Scheduled report ready"),
                // Failed chats already appear in the regular snapshot.
                Phase::Failed if run.run_id.is_none() => {
                    alert(cx, run.chat, "Scheduled report failed")
                }
                _ => {}
            }
        }
    }

    fn new_schedule(&mut self, project: Option<Uuid>, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let zone = local_zone();
        let start = local_time(now() + 3600, &zone);
        let draft = Draft {
            project,
            id: Uuid::new_v4(),
            title: cx.new(|cx| TextInput::with_placeholder("Weekly summary", cx)),
            prompt: cx.new(|cx| TextInput::multiline("What should the report cover?", cx)),
            start: cx.new(|cx| TextInput::prefilled("YYYY-MM-DD HH:MM", start, cx)),
            zone: cx.new(|cx| TextInput::prefilled("Asia/Kolkata", zone, cx)),
            cadence: Cadence::Once,
            source: Source::Prompt,
            filter: cx.new(|cx| TextInput::with_placeholder("Search accounts and tools", cx)),
            selecting: false,
        };
        for input in [&draft.start, &draft.zone, &draft.filter] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
        }
        self.reports.draft = Some(draft);
        self.reports.error = None;
        self.reports.sources.clear();
        let runtime = self.runtime.handle().clone();
        self.reports.loading_sources = Some(cx.spawn(async move |view, cx| {
            let response = runtime
                .spawn(async move { client.get("schedules/sources").await })
                .await;
            let _ = view.update(cx, |s, cx| {
                s.reports.loading_sources = None;
                match response {
                    Ok(Ok(sources)) => s.reports.sources = sources,
                    _ => {
                        s.reports.error = Some(
                            "Couldn’t load sources. Close and reopen this form to retry.".into(),
                        )
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_schedule(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &self.reports.draft else {
            return;
        };
        let spec = draft.spec(cx);
        let validation = if spec.title.is_empty() || spec.prompt.is_empty() {
            Err("Enter a title and a prompt.")
        } else {
            spec.calendar.first().and_then(|time| {
                if time > now() {
                    Ok(())
                } else {
                    Err("Choose a future start time.")
                }
            })
        };
        if let Err(error) = validation {
            self.reports.error = Some(error.into());
            cx.notify();
            return;
        }
        self.change_schedule(spec.id, None, cx);
    }

    fn change_schedule(&mut self, id: Uuid, command: Option<Command>, cx: &mut Context<Self>) {
        if self.reports.saving.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let spec = self.reports.draft.as_ref().map(|d| d.spec(cx));
        let runtime = self.runtime.handle().clone();
        self.reports.error = None;
        self.reports.saving = Some(cx.spawn(async move |view, cx| {
            let response = runtime
                .spawn(async move {
                    if let Some(command) = command {
                        client.control_schedule(id, command).await
                    } else if let Some(spec) = spec {
                        client.create_schedule(&spec).await
                    } else {
                        anyhow::bail!("No schedule to save.")
                    }
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                s.reports.saving = None;
                s.reports.cancelling = None;
                match response {
                    Ok(Ok(())) => {
                        if command.is_none() {
                            s.reports.draft = None;
                        }
                        s.reports.expanded = Some(id);
                    }
                    Ok(Err(e)) => s.reports.error = Some(e.to_string()),
                    Err(_) => s.reports.error = Some("Couldn’t reach the server.".into()),
                }
                s.reports.refresh.notify_one();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn report_view(
        &self,
        page: Page,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = crate::theme::palette(cx);
        if page == Page::Projects {
            return self.project_view(scroll, cx);
        }
        let notifications = self.notifications();
        let mut controls = row()
            .gap_2()
            .flex_wrap()
            .children([Page::Schedules, Page::Inbox].map(|tab| {
                action(
                    c,
                    format!("reports-{}", tab.title()),
                    tab.title(),
                    page == tab,
                )
                .on_click(cx.listener(move |s, _, _, cx| s.show_reports(tab, cx)))
            }))
            .child(div().flex_1());
        if page == Page::Inbox {
            controls = controls.child(
                action(
                    c,
                    "report-notifications",
                    if notifications {
                        "Notifications on"
                    } else {
                        "Enable notifications"
                    },
                    notifications,
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    let mut next = s.profiles.clone();
                    if notifications {
                        next.notification_servers.remove(&s.active.url);
                    } else {
                        next.notification_servers.insert(s.active.url.clone());
                    }
                    s.reports.error = s.save_profiles(next).err().map(|e| e.to_string());
                    cx.notify();
                })),
            );
        } else if self.reports.draft.is_none() && !self.reports.unavailable {
            controls = controls.child(
                action(c, "new-schedule", "New schedule", true)
                    .on_click(cx.listener(|s, _, _, cx| s.new_schedule(None, cx))),
            );
        }
        let mut body = column()
            .w_full()
            .max_w(px(940.))
            .flex_none()
            .p_6()
            .gap_3()
            .child(controls)
            .child(label(
                format!("{}  ·  {}", self.active.name, self.active.url),
                text::SMALL,
                c.muted,
            ));
        if self.reports.unavailable {
            body = body.child(label(
                "Can’t load scheduled reports. Check the connection and daemon version.",
                text::UI,
                c.warning,
            ));
        } else if !self.reports.loaded {
            body = body.child(label("Loading reports…", text::SMALL, c.muted));
        }
        if let Some(error) = &self.reports.error {
            body = body.child(label(error.clone(), text::UI, c.warning));
        }
        if page == Page::Inbox {
            body = body.child(self.inbox(c, cx));
        } else if let Some(draft) = &self.reports.draft {
            body = body.child(self.schedule_form(draft, c, cx));
        } else {
            body = body.child(label(
                "The server must stay running. You can close the desktop app.",
                text::UI,
                c.secondary,
            ));
            if self.reports.loaded && !self.reports.unavailable && self.reports.schedules.is_empty()
            {
                body = body.child(
                    panel(c)
                        .child(heading(c, "No schedules yet", text::UI))
                        .child(label(
                            "Create a private report to run once, daily or weekly.",
                            text::UI,
                            c.muted,
                        )),
                );
            }
            for schedule in self.reports.schedules.iter().rev() {
                body = body.child(self.schedule_card(schedule, c, cx));
            }
        }
        column().min_h_0().flex_1().child(scroll_pane(
            "report-scrollbar",
            column()
                .id("report-page")
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(body),
            scroll,
        ))
    }

    fn schedule_form(&self, draft: &Draft, c: Palette, cx: &mut Context<Self>) -> Div {
        let spec = draft.spec(cx);
        let preview = match spec.calendar.first() {
            Ok(t) if t > now() => format!(
                "Next run  ·  {}  ·  {}",
                local_time(t, &spec.calendar.zone),
                spec.calendar.zone
            ),
            Ok(_) => "Choose a future start time.".into(),
            Err(e) => e.into(),
        };
        let mut form =
            panel(c)
                .child(heading(c, "New private report", text::TITLE))
                .children(self.project_caption(draft.project, c))
                .child(row().child(mcp::field(
                    c,
                    "schedule-title".into(),
                    "Title",
                    &draft.title,
                )))
                .child(row().child(mcp::field(
                    c,
                    "schedule-prompt".into(),
                    "Prompt",
                    &draft.prompt,
                )))
                .child(row().gap_2().children(
                    [Cadence::Once, Cadence::Daily, Cadence::Weekly].map(|cadence| {
                        action(
                            c,
                            format!("schedule-{}", cadence.label()),
                            cadence.label(),
                            cadence == draft.cadence,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(draft) = &mut s.reports.draft {
                                draft.cadence = cadence;
                            }
                            cx.notify();
                        }))
                    }),
                ))
                .child(
                    row()
                        .gap_3()
                        .child(mcp::field(
                            c,
                            "schedule-start".into(),
                            "Start  ·  YYYY-MM-DD HH:MM",
                            &draft.start,
                        ))
                        .child(mcp::field(
                            c,
                            "schedule-zone".into(),
                            "Time zone",
                            &draft.zone,
                        )),
                )
                .child(label(preview, text::UI, c.secondary))
                .child(
                    row()
                        .gap_2()
                        .child(label("Source", text::SMALL, c.muted))
                        .child(
                            heading(c, draft.source.label(), text::UI)
                                .min_w_0()
                                .flex_1()
                                .truncate(),
                        )
                        .child(
                            action(
                                c,
                                "choose-source",
                                if draft.selecting { "Close" } else { "Change" },
                                false,
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(draft) = &mut s.reports.draft {
                                    draft.selecting = !draft.selecting;
                                }
                                cx.notify();
                            })),
                        ),
                );
        if draft.selecting {
            let query = draft.filter.read(cx).text().trim().to_lowercase();
            form = form.child(row().child(mcp::field(
                c,
                "schedule-filter".into(),
                "Available on this server",
                &draft.filter,
            )));
            if self.reports.loading_sources.is_some() {
                form = form.child(label("Loading sources…", text::SMALL, c.muted));
            } else if self.reports.sources.len() < 2 {
                form = form.child(label(
                    "Grant a read action in Connections or configure an MCP tool to add a source.",
                    text::UI,
                    c.muted,
                ));
            }
            let list = column()
                .id("schedule-sources")
                .gap_1()
                .max_h(px(180.))
                .overflow_y_scroll()
                .children(
                    self.reports
                        .sources
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| {
                            draft.project.is_none_or(|id| {
                                self.reports.projects.find(id).is_some_and(|p| p.permits(s))
                            })
                        })
                        .filter(|(_, s)| s.label().to_lowercase().contains(&query))
                        .map(|(i, source)| {
                            let selected = source.clone();
                            hit(format!("schedule-source-{i}"))
                                .px_2()
                                .py_1()
                                .flex_none()
                                .hover(move |r| r.bg(rgb(c.tint)))
                                .child(label(source.label(), text::UI, c.text))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(draft) = &mut s.reports.draft {
                                        draft.source = selected.clone();
                                        draft.selecting = false;
                                    }
                                    cx.notify();
                                }))
                        }),
                );
            form = form.child(list);
        }
        form = form.child(label(
            format!("Allowed tools  ·  {}", draft.source.tools()),
            text::SMALL,
            c.secondary,
        ));
        if self.reports.saving.is_some() {
            return form.child(label("Saving…", text::UI, c.muted));
        }
        form.child(
            row()
                .gap_2()
                .child(
                    action(c, "save-schedule", "Save schedule", true)
                        .on_click(cx.listener(|s, _, _, cx| s.save_schedule(cx))),
                )
                .child(
                    action(c, "discard-schedule", "Discard", false).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.reports.draft = None;
                            s.reports.error = None;
                            s.reports.loading_sources = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    fn schedule_card(&self, schedule: &Schedule, c: Palette, cx: &mut Context<Self>) -> Div {
        let spec = &schedule.spec;
        let id = spec.id;
        let zone = &spec.calendar.zone;
        let expanded = self.reports.expanded == Some(id);
        let status = match schedule.status {
            ScheduleStatus::Active => schedule
                .next
                .map(|t| format!("Next run  ·  {} {zone}", local_time(t, zone)))
                .unwrap_or_default(),
            ScheduleStatus::Paused => "Paused".into(),
            ScheduleStatus::Cancelled => "Cancelled".into(),
            ScheduleStatus::Finished => "No future runs".into(),
        };
        let mut card = panel(c)
            .child(
                row()
                    .gap_3()
                    .child(
                        heading(c, spec.title.clone(), text::TITLE)
                            .min_w_0()
                            .flex_1()
                            .truncate(),
                    )
                    .child(label(
                        spec.calendar.cadence.label(),
                        text::SMALL,
                        c.secondary,
                    )),
            )
            .children(self.project_caption(spec.project, c))
            .child(label(status, text::UI, c.text))
            .child(label(spec.source.label(), text::SMALL, c.muted));
        let mut buttons = row().gap_2().flex_wrap().child(
            action(
                c,
                format!("schedule-history-{id}"),
                if expanded {
                    "Hide details".into()
                } else {
                    format!("Run history ({})", schedule.history.len())
                },
                false,
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                s.reports.expanded = (!expanded).then_some(id);
                s.reports.limit = 50;
                cx.notify();
            })),
        );
        let control = |name: &'static str, command: Command| {
            action(c, format!("{name}-{id}"), name, false)
                .on_click(cx.listener(move |s, _, _, cx| s.change_schedule(id, Some(command), cx)))
        };
        if self.reports.saving.is_none() && schedule.status != ScheduleStatus::Cancelled {
            if schedule.busy() {
                buttons = buttons.child(label("In progress", text::SMALL, c.muted));
            } else {
                buttons = buttons.child(control(
                    "Run now",
                    Command::Run {
                        request: Uuid::new_v4(),
                    },
                ));
            }
            if schedule.status == ScheduleStatus::Active {
                buttons = buttons.child(control("Pause", Command::Pause));
            }
            if schedule.status == ScheduleStatus::Paused {
                buttons = buttons.child(control("Resume", Command::Resume));
            }
            if schedule.next.is_some() {
                if self.reports.cancelling == Some(id) {
                    buttons = buttons.child(control("Confirm cancellation", Command::Cancel));
                }
                buttons = buttons.child(
                    action(
                        c,
                        format!("cancel-schedule-{id}"),
                        if self.reports.cancelling == Some(id) {
                            "Keep schedule"
                        } else {
                            "Cancel future runs"
                        },
                        false,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.reports.cancelling = (s.reports.cancelling != Some(id)).then_some(id);
                        cx.notify();
                    })),
                );
            }
        }
        card = card.child(buttons);
        if expanded {
            card = card
                .child(label(spec.prompt.clone(), text::UI, c.secondary))
                .child(label(spec.source.tools(), text::SMALL, c.muted));
            if schedule.history.is_empty() {
                card = card.child(label("No runs yet.", text::SMALL, c.muted));
            }
            for run in schedule.history.iter().rev().take(self.reports.limit) {
                card = card.child(self.report_row(spec, run, false, c, cx));
            }
            if schedule.history.len() > self.reports.limit {
                card = card.child(more(c, cx));
            }
        }
        card
    }

    fn inbox(&self, c: Palette, cx: &mut Context<Self>) -> Div {
        let mut inbox = column().gap_3().child(heading(c, "Needs you", text::TITLE));
        let mut empty = true;
        for chat in self
            .chats
            .iter()
            .filter(|chat| chat.group() == history::Group::Attention)
        {
            empty = false;
            inbox = inbox.child(row().child(self.saved_chat_row(chat, "inbox", c, cx)));
        }
        let mut reports = self
            .reports
            .schedules
            .iter()
            .flat_map(|s| s.history.iter().map(|r| (&s.spec, r)))
            .filter(|(_, r)| matches!(r.state, Phase::Completed | Phase::Failed))
            .collect::<Vec<_>>();
        reports.sort_by_key(|(_, r)| std::cmp::Reverse(r.due));
        for &(spec, run) in &reports {
            if run.state == Phase::Failed
                && !self.chats.iter().any(|chat| {
                    chat.chat_id == run.chat && chat.group() == history::Group::Attention
                })
            {
                empty = false;
                inbox = inbox.child(self.report_row(spec, run, true, c, cx));
            }
        }
        if empty {
            inbox = inbox.child(label(
                "No pending approvals, choices or failures.",
                text::UI,
                c.muted,
            ));
        }
        inbox = inbox.children(self.dashboard_inbox(c, cx)).child(heading(
            c,
            "Completed reports",
            text::TITLE,
        ));
        reports.retain(|(_, r)| r.state == Phase::Completed);
        if reports.is_empty() {
            inbox = inbox.child(label(
                "Completed reports will appear here.",
                text::UI,
                c.muted,
            ));
        }
        for &(spec, run) in reports.iter().take(self.reports.limit) {
            inbox = inbox.child(self.report_row(spec, run, true, c, cx));
        }
        if reports.len() > self.reports.limit
            || self.reports.alerts.entries.len() > self.reports.limit
        {
            inbox = inbox.child(more(c, cx));
        }
        inbox
    }

    fn report_row(
        &self,
        spec: &Spec,
        run: &Occurrence,
        inbox: bool,
        c: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let chat = run.chat;
        let zone = &spec.calendar.zone;
        let status = match run.state {
            Phase::Completed => "Completed",
            Phase::Failed => "Failed",
            Phase::Skipped => "Skipped",
            Phase::Stopped => "Stopped",
            Phase::Deleted => "Deleted",
            Phase::Running => "Running",
            Phase::Waiting => "Waiting",
            Phase::Paused => "Paused",
            Phase::Queued => "Queued",
        };
        let title = if inbox {
            format!("{}  ·  {status}", spec.title)
        } else {
            status.into()
        };
        let manual = if run.manual.is_some() {
            "  ·  Manual"
        } else {
            ""
        };
        let mut item = row()
            .gap_3()
            .py_2()
            .border_t_1()
            .border_color(rgb(c.border))
            .child(
                column()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(heading(c, title, text::UI).truncate())
                    .child(label(
                        format!("{} {zone}{manual}", local_time(run.due, zone)),
                        text::SMALL,
                        c.muted,
                    ))
                    .when_some(run.detail.clone(), |r, detail| {
                        r.child(label(detail, text::SMALL, c.secondary))
                    }),
            );
        if let Some(id) = run.run_id {
            let complete = run.state == Phase::Completed;
            item = item.child(
                action(
                    c,
                    format!("open-report-{chat}"),
                    if complete { "Open report" } else { "Open chat" },
                    false,
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if complete {
                        s.open_search_hit(chat, id, wakefold_chat_ui::search::Source::Reply, cx);
                    } else {
                        s.select_chat(chat, cx);
                    }
                })),
            );
        }
        item
    }
}

fn more(c: Palette, cx: &mut Context<Servers>) -> impl IntoElement {
    action(c, "more-reports", "Show more", false).on_click(cx.listener(|s, _, _, cx| {
        s.reports.limit += 50;
        cx.notify();
    }))
}

fn panel(c: Palette) -> Div {
    column()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(c.border))
        .bg(rgb(c.surface))
}
