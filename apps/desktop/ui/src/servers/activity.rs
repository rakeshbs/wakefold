//! User-facing progress and delegated work in the conversation timeline.
use super::*;
use crate::nori::{Activity as AvatarActivity, ChildPortrait, Expression, Gaze, Intent, Work};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase<'a> {
    Queued,
    Thinking,
    Tool(Option<&'a str>),
    Waiting,
    WaitingForMessage,
    Choice,
    Approval,
    Complete,
    Failed,
    Paused,
    Stopped,
}

impl<'a> Phase<'a> {
    fn of(run: &'a Run, asking: bool) -> Self {
        let last_tool = || {
            run.activity
                .iter()
                .rev()
                .find_map(|entry| entry.tool.as_deref())
        };
        match run.status.as_str() {
            "paused" => Self::Paused,
            "stopped" => Self::Stopped,
            "completed" => Self::Complete,
            "failed" => Self::Failed,
            "waiting" if asking => Self::Approval,
            "waiting"
                if run.ui_blocks.iter().any(|block| {
                    matches!(
                        block,
                        wakefold_chat_ui::Block::Choice { selected: None, .. }
                    )
                }) =>
            {
                Self::Choice
            }
            "waiting" if last_tool() == Some("mailbox.receive") => Self::WaitingForMessage,
            "waiting" => Self::Waiting,
            _ => match run.latest_event.as_str() {
                "run_started" | "startup_context" => Self::Queued,
                "tool_call_started"
                | "artifact_published"
                | "skill_loaded"
                | "mailbox_message_sent" => Self::Tool(last_tool()),
                _ => Self::Thinking,
            },
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Queued => "Queued",
            Self::Thinking => "Thinking",
            Self::Tool(Some(name)) => return tool_label(name),
            Self::Tool(None) => "Using a tool",
            Self::Waiting => "Waiting",
            Self::WaitingForMessage => "Waiting for a message",
            Self::Choice => "Waiting for your choice",
            Self::Approval => "Waiting for your approval",
            Self::Complete => "Complete",
            Self::Failed => "Failed",
            Self::Paused => "Paused",
            Self::Stopped => "Stopped",
        }
        .into()
    }

    pub(super) fn shows_spinner(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Thinking | Self::Tool(_) | Self::WaitingForMessage
        )
    }

    pub(super) fn status_line(self, colors: crate::theme::Palette, size: f32) -> Div {
        let (caption, ink) = match self {
            Self::Approval => ("Needs approval".into(), colors.warning),
            Self::Choice => ("Needs a choice".into(), colors.warning),
            Self::Failed => (self.label(), colors.icon_coral),
            Self::Complete => (self.label(), colors.accent),
            _ => (self.label(), colors.muted),
        };
        row()
            .min_w_0()
            .gap_1()
            .when(self.shows_spinner(), |line| {
                line.child(crate::motion::run_spinner(colors.accent))
            })
            .child(label(caption, size, ink).min_w_0().truncate())
    }

    pub(super) fn intent(self, run: &Run) -> Intent {
        let mut intent = Intent::default();
        match self {
            Self::Paused => intent.activity = AvatarActivity::Paused,
            Self::Queued
            | Self::Waiting
            | Self::WaitingForMessage
            | Self::Choice
            | Self::Approval => {
                intent.activity = AvatarActivity::Waiting;
                if matches!(self, Self::Approval | Self::Choice) {
                    intent.attentive = true;
                    intent.looking_at = Gaze { x: 0.75, y: 0.65 };
                    intent.expression = Expression::Curious;
                } else if self != Self::Queued {
                    intent.looking_at = Gaze { x: -0.65, y: 0.2 };
                }
            }
            Self::Thinking | Self::Tool(_) => {
                intent.activity = AvatarActivity::Working;
                intent.work = Some(Work {
                    identity: run.run_id.to_string(),
                    progress: run.activity.last().map_or(0, |item| item.sequence),
                });
                if matches!(self, Self::Tool(_)) {
                    intent.tool = true;
                    intent.looking_at = Gaze { x: 0.6, y: 0.35 };
                } else {
                    intent.looking_at = Gaze { x: 0.32, y: -0.8 };
                }
            }
            Self::Complete | Self::Failed | Self::Stopped => {
                intent.activity = AvatarActivity::Stopped;
                intent.frozen = true;
                intent.expression = match (self, run.parent_agent_id) {
                    (Self::Failed, _) => Expression::Concerned,
                    (Self::Stopped, _) => Expression::Neutral,
                    (_, Some(_)) => Expression::Asleep,
                    _ => Expression::Happy,
                };
            }
        }
        intent
    }
}

pub(super) fn tool_label(name: &str) -> String {
    match name {
        "web.search" => "Searching the web".into(),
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

impl Servers {
    pub(super) fn phase<'a>(&self, run: &'a Run) -> Phase<'a> {
        let asking = run.status == "waiting"
            && self
                .events
                .back()
                .filter(|e| {
                    e.run_id == run.run_id
                        && e.sequence == run.latest_sequence
                        && e.event.kind == "wait_started"
                })
                .map_or_else(
                    || self.approvals.iter().any(|a| a.agent_id == run.agent_id),
                    |e| {
                        let on = &e.event.data["on"];
                        on.as_str() == Some("Approval") || on.get("ToolApproval").is_some()
                    },
                );
        Phase::of(run, asking)
    }

    pub(super) fn sync_children(&mut self, cx: &mut Context<Self>) {
        let mut previous = std::mem::take(&mut self.conversation.child_portraits);
        for child in self.runs.iter().filter(|run| run.parent_agent_id.is_some()) {
            let portrait = if let Some(portrait) = previous.remove(&child.run_id) {
                if child.finished() && portrait.read(cx).resting() {
                    continue;
                }
                let intent = self.phase(child).intent(child);
                portrait.update(cx, |view, cx| view.set_intent(intent, cx));
                portrait
            } else if !child.finished() {
                let index = self.child_index(child);
                let intent = self.phase(child).intent(child);
                cx.new(|_| ChildPortrait::new(index, intent))
            } else {
                continue;
            };
            self.conversation
                .child_portraits
                .insert(child.run_id, portrait);
        }
    }

    pub(super) fn child_index(&self, child: &Run) -> usize {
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
        if let Some(portrait) = self.conversation.child_portraits.get(&child.run_id) {
            div()
                .w(px(width))
                .h(px(height))
                .flex_none()
                .child(portrait.clone())
                .into_any_element()
        } else {
            crate::nori::child_portrait(
                self.child_index(child),
                self.phase(child).intent(child),
                width,
                height,
            )
            .into_any_element()
        }
    }

    pub(super) fn child_cards(&self, agents: &[&Run], cx: &mut Context<Self>) -> Div {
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
                    .child(
                        if let Some(slot) = self.conversation.flights.placeholder(id) {
                            div()
                                .flex_none()
                                .w(px(34.))
                                .h(px(30.))
                                .child(slot)
                                .into_any_element()
                        } else {
                            self.child_avatar(child, 34., 30.).into_any_element()
                        },
                    )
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
                            .child(self.phase(child).status_line(colors, text::CAPTION)),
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
