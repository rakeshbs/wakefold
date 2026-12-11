//! Live subagents share a strip inside the reply. Finished assignments remain
//! available as links in Activity, even after their rows have closed.
use super::*;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const HEIGHT: f32 = 58.;
const AVATAR_WIDTH: f32 = 38.;
const OPEN: Duration = Duration::from_millis(230);
const HOLD: Duration = Duration::from_millis(160);
const CLOSE: Duration = Duration::from_millis(180);

#[derive(Default)]
pub(super) struct AgentBars(BTreeMap<i64, Transition>);

struct Transition {
    entered: Option<Instant>,
    closing: Option<Instant>,
    shown: f32,
}

impl AgentBars {
    pub(super) fn sync(&mut self, previous: &[Run], runs: &[Run], now: Instant) {
        let mut stagger = 0;
        for child in runs.iter().filter(|r| r.parent_agent_id.is_some()) {
            let id = child.run_id;
            // Snapshots are ordered by run id. Opening an existing chat bypasses
            // this diff, and a job first seen finished needs no flash of a row.
            let old = previous
                .binary_search_by_key(&id, |r| r.run_id)
                .ok()
                .map(|i| &previous[i]);
            if child.finished() {
                if old.is_some_and(|r| !r.finished()) {
                    self.finish(id, now);
                }
            } else if old.is_none_or(Run::finished) {
                self.0.insert(
                    id,
                    Transition {
                        entered: Some(now + Duration::from_millis(stagger)),
                        closing: None,
                        shown: 0.,
                    },
                );
                stagger = (stagger + 45).min(135);
            }
        }
    }

    pub(super) fn finish(&mut self, id: i64, now: Instant) {
        let bar = self.0.entry(id).or_insert(Transition {
            entered: None,
            closing: None,
            shown: 1.,
        });
        // Let a just-started row finish opening before folding it away.
        let end = bar.entered.map_or(now, |start| now.max(start + OPEN));
        bar.closing.get_or_insert(end + HOLD);
    }

    pub(super) fn advance(&mut self, now: Instant) -> bool {
        let progress = |start, duration: Duration| {
            (now.saturating_duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.)
        };
        self.0.retain(|_, bar| {
            if let Some(start) = bar.closing.filter(|start| now >= *start) {
                let t = progress(start, CLOSE);
                bar.shown = 1. - t * t * (3. - 2. * t);
                return t < 1.;
            }
            if let Some(start) = bar.entered {
                bar.shown = 1. - (1. - progress(start, OPEN)).powi(3);
            }
            bar.closing.is_some() || bar.shown < 1.
        });
        !self.0.is_empty()
    }

    pub(super) fn leaving(&self, id: i64) -> bool {
        self.0.get(&id).is_some_and(|bar| bar.closing.is_some())
    }
}

fn assignment(run: &Run) -> &str {
    run.task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Assignment")
}

impl Servers {
    pub(super) fn agent_strip(
        &self,
        root: &Run,
        children: &[&Run],
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let bars = &self.conversation.agent_bars;
        let colors = crate::theme::palette(cx);
        let mut group = column()
            .w_full()
            .min_w_0()
            .flex_none()
            .rounded_lg()
            .overflow_hidden()
            .bg(rgb(colors.surface));
        let mut extent = 0_f32;
        for child in children {
            let id = child.run_id;
            if (child.finished() || root.finished()) && !bars.leaving(id) {
                continue;
            }
            let shown = bars.0.get(&id).map_or(1., |bar| bar.shown);
            if shown <= 0. {
                continue;
            }
            let selected = self.dock.active == Some(Panel::Child(id));
            let phase = self.phase(child);
            let name = self.child_name(child);
            let task = assignment(child);
            let row = hit(format!("child-{id}"))
                .role(gpui::Role::Button)
                .aria_label(format!("Open {name}, {task}, {}", phase.label()))
                .relative()
                .w_full()
                .min_w_0()
                .flex_none()
                .h(px(HEIGHT))
                .px_3()
                .gap(px(space::ICON_GAP))
                .rounded_none()
                .when(selected, |row| row.bg(rgb(colors.conversation_surface)))
                .hover(move |row| row.bg(rgb(colors.tint)))
                .when(extent > 0., |row| {
                    row.child(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(space::MD + AVATAR_WIDTH + space::ICON_GAP))
                            .right_3()
                            .h(px(1.))
                            .bg(rgb(colors.border)),
                    )
                })
                .child(self.child_avatar(child, AVATAR_WIDTH, 34.))
                .child(
                    column()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            row()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .child(
                                    heading(colors, name, text::UI)
                                        .flex_none()
                                        .debug_selector(move || format!("child-name-{id}")),
                                )
                                .child(div().flex_1())
                                .child(
                                    phase
                                        .agent_status(colors)
                                        .debug_selector(move || format!("child-status-{id}")),
                                ),
                        )
                        .child(
                            label(task.to_owned(), text::SMALL, colors.muted)
                                .min_w_0()
                                .truncate()
                                .debug_selector(move || format!("child-task-{id}")),
                        ),
                )
                .child(Icon::Right.draw(
                    13.,
                    if selected {
                        colors.accent
                    } else {
                        colors.secondary
                    },
                ))
                .on_click(cx.listener(move |s, _, _, cx| s.open_panel(Panel::Child(id), cx)));
            // Reveal the whole row from its centre. The portrait and text stay
            // full size, clipped together as the surrounding layout closes up.
            group = group.child(
                column()
                    .justify_center()
                    .w_full()
                    .flex_none()
                    .debug_selector(move || format!("agent-bar-{id}"))
                    .h(px(HEIGHT * shown))
                    .overflow_hidden()
                    // Fade the text before the closing edge reaches the glyphs.
                    .opacity(((shown - 0.45) / 0.55).clamp(0., 1.))
                    .child(row),
            );
            extent += shown;
        }
        (extent > 0.).then(|| group.mb(px(-space::SM * (1. - extent.min(1.)))))
    }

    pub(super) fn agent_result(
        &self,
        child: &Run,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = crate::theme::palette(cx);
        let id = child.run_id;
        let name = self.child_name(child);
        let task = assignment(child);
        let (icon, ink) = match child.status.as_str() {
            "failed" => (Icon::Alert, colors.icon_coral),
            "stopped" => (Icon::Stop, colors.secondary),
            _ => (Icon::Check, colors.accent),
        };
        hit(format!("child-result-{id}"))
            .role(gpui::Role::Button)
            .aria_label(format!(
                "Open {name}, {task}, {}",
                self.phase(child).label()
            ))
            .w_full()
            .min_w_0()
            .h(px(height::ROW))
            .px_2()
            .gap_2()
            .hover(move |s| s.bg(rgb(colors.tint)))
            .child(icon.draw(14., ink))
            .child(heading(colors, name, text::SMALL).flex_none())
            .child(
                label(task.to_owned(), text::SMALL, colors.muted)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .child(Icon::Right.draw(12., colors.secondary))
            .on_click(cx.listener(move |s, _, _, cx| s.open_panel(Panel::Child(id), cx)))
    }
}
