//! User-facing progress and delegated work in the conversation timeline.
use super::*;
use crate::nori::{Activity as AvatarActivity, Expression, Intent};
use std::collections::BTreeSet;

pub(super) enum Entry<'a> {
    Progress(u64, &'a str),
    Children(Vec<&'a Run>),
}

pub(super) fn timeline<'a>(root: &'a Run, children: &[&'a Run]) -> Vec<Entry<'a>> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    let mut group = None;
    let mut launching = false;
    for item in &root.activity {
        if let Some(tool) = item.tool.as_deref() {
            launching = tool == "agents.spawn";
            if !launching {
                group = None;
            }
        }
        if let Some(text) = item.text.as_deref().filter(|text| !text.trim().is_empty()) {
            entries.push(Entry::Progress(item.sequence, text));
        }
        if launching
            && let Some(id) = item.child_run
            && let Some(&child) = children.iter().find(|child| child.run_id == id)
            && seen.insert(id)
        {
            let index = *group.get_or_insert_with(|| {
                entries.push(Entry::Children(Vec::new()));
                entries.len() - 1
            });
            if let Entry::Children(agents) = &mut entries[index] {
                agents.push(child);
            }
        }
    }
    let remaining: Vec<_> = children
        .iter()
        .copied()
        .filter(|child| !seen.contains(&child.run_id))
        .collect();
    if !remaining.is_empty() {
        entries.push(Entry::Children(remaining));
    }
    entries
}

pub(super) fn status(run: &Run) -> &'static str {
    match run.status.as_str() {
        "completed" => "Complete",
        "failed" => "Failed",
        "waiting" => "Waiting",
        _ if matches!(run.latest_event.as_str(), "run_started" | "startup_context") => "Queued",
        _ => "Working",
    }
}

pub(super) fn tool_label(name: &str) -> String {
    match name {
        "agents.spawn" => "Starting a subagent".into(),
        "mailbox.receive" => "Waiting for a message".into(),
        "mailbox.send" => "Sending a message".into(),
        "artifacts.publish" => "Publishing a file".into(),
        "load_skill" => "Loading a skill".into(),
        _ => format!(
            "Using {}",
            name.rsplit('.').next().unwrap_or(name).replace('_', " ")
        ),
    }
}

pub(super) fn summary(run: &Run) -> String {
    if !run.finished()
        && run.latest_event == "tool_call_started"
        && let Some(tool) = run
            .activity
            .iter()
            .rev()
            .find_map(|entry| entry.tool.as_deref())
    {
        return tool_label(tool);
    }
    status(run).into()
}

impl Servers {
    fn child_index(&self, child: &Run) -> usize {
        // Runs are returned in increasing ID order, and a chat keeps its whole run history.
        self.runs
            .iter()
            .filter(|run| run.parent_agent_id.is_some())
            .position(|run| run.agent_id == child.agent_id)
            .unwrap_or_default()
    }

    pub(super) fn child_name(&self, child: &Run) -> String {
        const NAMES: [&str; 16] = [
            "Lumen", "Moss", "Pico", "Brio", "Fern", "Oren", "Wren", "Cleo", "Rill", "Sable",
            "Tess", "Rune", "Pip", "Fenn", "Iris", "Remy",
        ];
        let index = self.child_index(child);
        let name = NAMES[index % NAMES.len()];
        if index < NAMES.len() {
            name.into()
        } else {
            format!("{name} {}", index / NAMES.len() + 1)
        }
    }

    pub(super) fn child_avatar(
        &self,
        child: &Run,
        width: f32,
        height: f32,
    ) -> impl IntoElement + use<> {
        let intent = match status(child) {
            "Queued" | "Waiting" => Intent {
                activity: AvatarActivity::Waiting,
                expression: Expression::Curious,
                ..Intent::default()
            },
            _ => super::nori_intent(child, false),
        };
        crate::nori::child_portrait(self.child_index(child), intent, width, height)
    }

    pub(super) fn child_cards(&self, agents: Vec<&Run>, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut cards = row().flex_wrap().gap_2();
        for child in agents {
            let id = child.run_id;
            let selected = self.dock.active == Some(Panel::Child(id));
            cards = cards.child(crate::motion::glowing(
                hit(format!("child-{id}"))
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if selected {
                        colors.accent
                    } else {
                        colors.border
                    }))
                    .child(self.child_avatar(child, 34., 30.))
                    .child(
                        column()
                            .min_w_0()
                            .max_w(px(154.))
                            .child(heading(colors, self.child_name(child), text::SMALL))
                            .child(
                                label(
                                    child.task.lines().next().unwrap_or_default().to_owned(),
                                    text::CAPTION,
                                    colors.text,
                                )
                                .truncate(),
                            )
                            .child(label(status(child), text::CAPTION, colors.muted)),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| s.open_panel(Panel::Child(id), cx))),
                format!("child-{id}"),
                2.,
                Glow::new(
                    if selected {
                        colors.tint
                    } else {
                        colors.surface
                    },
                    colors.tint,
                ),
            ));
        }
        cards
    }
}
