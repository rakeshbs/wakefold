use super::*;
use wakefold_chat_ui::{
    live::{Change, RefreshSchedule, Timing},
    schedules::{Cadence, Calendar, now},
};

#[derive(Default)]
pub(super) struct Editor {
    draft: Option<Draft>,
    saving: Option<Task<()>>,
    error: Option<String>,
}

struct Draft {
    cadence: Option<Cadence>,
    minutes: Entity<TextInput>,
    start: Entity<TextInput>,
    zone: Entity<TextInput>,
}

impl Draft {
    fn new(schedule: Option<&RefreshSchedule>, cx: &mut Context<Servers>) -> Self {
        let mut zone = local_zone();
        let mut start = now() + 3600;
        let mut minutes = 15;
        let mut cadence = None;
        if let Some(s) = schedule {
            match &s.timing {
                Timing::Interval { minutes: every } => minutes = every.get(),
                Timing::Calendar { calendar } => {
                    cadence = Some(calendar.cadence);
                    zone.clone_from(&calendar.zone);
                    let mut upcoming = s.clone();
                    upcoming.advance(now());
                    if let Some(next) = upcoming.next {
                        start = next;
                    }
                }
            }
        }
        let start = local_time(start, &zone);
        let draft = Self {
            cadence,
            minutes: cx.new(|cx| TextInput::prefilled("15", minutes.to_string(), cx)),
            start: cx.new(|cx| TextInput::prefilled("YYYY-MM-DD HH:MM", start, cx)),
            zone: cx.new(|cx| TextInput::prefilled("Asia/Kolkata", zone, cx)),
        };
        for field in [&draft.minutes, &draft.start, &draft.zone] {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
        }
        draft
    }

    fn timing(&self, cx: &Context<Servers>) -> Result<Timing, &'static str> {
        let value = |field: &Entity<TextInput>| field.read(cx).text().trim().to_owned();
        match self.cadence {
            Some(cadence) => Ok(Timing::Calendar {
                calendar: Calendar {
                    cadence,
                    start: value(&self.start),
                    zone: value(&self.zone),
                },
            }),
            None => Ok(Timing::Interval {
                minutes: value(&self.minutes)
                    .parse()
                    .map_err(|_| "Enter a whole number of minutes, at least 1.")?,
            }),
        }
    }
}

fn status(schedule: &RefreshSchedule) -> String {
    let (label, zone) = match &schedule.timing {
        Timing::Interval { .. } => (schedule.timing.label(), local_zone()),
        Timing::Calendar { calendar } => {
            (calendar.cadence.label().to_owned(), calendar.zone.clone())
        }
    };
    let next = match schedule.next {
        None => "Finished".into(),
        Some(_) if schedule.paused => "Paused".into(),
        Some(t) if t <= now() => "Due now".into(),
        Some(t) => format!("Next {} {zone}", local_time(t, &zone)),
    };
    format!("{label}  ·  {next}")
}

impl Servers {
    fn change_live_schedule(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(open) = &mut self.home.live.open else {
            return;
        };
        let id = open.id;
        let editor = &mut open.schedule;
        if editor.saving.is_some() {
            return;
        }
        let runtime = self.runtime.handle().clone();
        editor.error = None;
        editor.saving = Some(cx.spawn(async move |view, cx| {
            let result = runtime
                .spawn(async move { client.schedule_dashboard(id, change).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let live = &mut s.home.live;
                let Some(open) = live.open.as_mut().filter(|o| o.id == id) else {
                    return;
                };
                let editor = &mut open.schedule;
                editor.saving = None;
                match result {
                    Ok(Ok(())) => {
                        editor.draft = None;
                        live.wake.notify_one();
                    }
                    Ok(Err(error)) => editor.error = Some(error.to_string()),
                    Err(_) => editor.error = Some("Could not update the schedule.".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn live_schedule(
        &self,
        board: &Dashboard,
        open: &Open,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let editor = &open.schedule;
        let mut area = column().gap_2();
        if let Some(error) = &editor.error {
            area = area.child(label(error.clone(), text::UI, colors.warning));
        }
        if editor.saving.is_some() {
            return area.child(label("Saving schedule…", text::UI, colors.muted));
        }
        if let Some(draft) = &editor.draft {
            return area.child(self.live_schedule_form(draft, cx));
        }
        let schedule = board.schedule.as_ref();
        let mut controls = row()
            .flex_wrap()
            .gap_2()
            .child(label(
                schedule
                    .map(status)
                    .unwrap_or_else(|| "Manual refresh".into()),
                text::SMALL,
                colors.secondary,
            ))
            .child(
                action(
                    colors,
                    "live-schedule",
                    if schedule.is_some() {
                        "Edit schedule"
                    } else {
                        "Schedule"
                    },
                    false,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    let draft = s
                        .home
                        .live
                        .selected()
                        .map(|(b, _)| Draft::new(b.schedule.as_ref(), cx));
                    if let Some(open) = &mut s.home.live.open {
                        open.schedule.draft = draft;
                        open.schedule.error = None;
                        cx.notify();
                    }
                })),
            );
        if let Some(schedule) = schedule {
            if schedule.next.is_some() {
                let paused = schedule.paused;
                controls = controls.child(
                    action(
                        colors,
                        "live-pause",
                        if paused { "Resume" } else { "Pause" },
                        false,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.change_live_schedule(
                            if paused {
                                Change::Resume
                            } else {
                                Change::Pause
                            },
                            cx,
                        )
                    })),
                );
            }
            controls = controls.child(
                action(colors, "live-remove", "Remove schedule", false).on_click(
                    cx.listener(|s, _, _, cx| s.change_live_schedule(Change::Remove, cx)),
                ),
            );
        }
        area.child(controls)
    }

    fn live_schedule_form(&self, draft: &Draft, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut form = column()
            .gap_2()
            .child(heading(colors, "Automatic refresh", text::BODY));
        let modes = [
            None,
            Some(Cadence::Once),
            Some(Cadence::Daily),
            Some(Cadence::Weekly),
        ];
        form = form.child(row().gap_2().flex_wrap().children(modes.map(|cadence| {
            let name = cadence.map_or("Interval", Cadence::label);
            action(
                colors,
                format!("live-mode-{name}"),
                name,
                draft.cadence == cadence,
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                if let Some(edit) = s
                    .home
                    .live
                    .open
                    .as_mut()
                    .and_then(|o| o.schedule.draft.as_mut())
                {
                    edit.cadence = cadence;
                    cx.notify();
                }
            }))
        })));
        form = form.child(if draft.cadence.is_some() {
            row()
                .gap_3()
                .child(mcp::field(
                    colors,
                    "live-start".into(),
                    "Start  ·  YYYY-MM-DD HH:MM",
                    &draft.start,
                ))
                .child(mcp::field(
                    colors,
                    "live-zone".into(),
                    "Time zone",
                    &draft.zone,
                ))
        } else {
            row().max_w(px(240.)).child(mcp::field(
                colors,
                "live-minutes".into(),
                "Refresh every (minutes)",
                &draft.minutes,
            ))
        });
        let mut buttons = row().gap_2();
        match draft
            .timing(cx)
            .and_then(|t| RefreshSchedule::new(t, now()))
        {
            Ok(schedule) => {
                form = form.child(label(status(&schedule), text::SMALL, colors.secondary));
                buttons =
                    buttons.child(action(colors, "live-save", "Save schedule", true).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.change_live_schedule(
                                Change::Set {
                                    timing: schedule.timing.clone(),
                                },
                                cx,
                            )
                        }),
                    ));
            }
            Err(message) => form = form.child(label(message, text::UI, colors.warning)),
        }
        buttons = buttons.child(action(colors, "live-cancel", "Cancel", false).on_click(
            cx.listener(|s, _, _, cx| {
                if let Some(open) = &mut s.home.live.open {
                    open.schedule = Editor::default();
                    cx.notify();
                }
            }),
        ));
        form.child(label(
            "The daemon runs the saved query and Python script even when Paperwing is closed.",
            text::SMALL,
            colors.muted,
        ))
        .child(buttons)
    }
}
