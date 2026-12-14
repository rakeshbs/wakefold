//! Compare the displayed snapshot with its predecessor, even on a fixed pin.
//! Rules always apply to future refreshes of the dashboard.
use super::*;
use wakefold_chat_ui::live::{Comparison, Metric, Rule, RuleChange};

#[derive(Default)]
pub(super) struct Editor {
    draft: Option<Draft>,
    saving: Option<Task<()>>,
    error: Option<String>,
    expanded: bool,
}

struct Draft {
    field: String,
    comparison: Comparison,
    threshold: Entity<TextInput>,
}

fn metric_label(m: &Metric) -> String {
    if m.count {
        format!("{} count", m.field)
    } else {
        m.field.clone()
    }
}

fn delta(m: &Metric) -> Option<String> {
    let previous = m.previous?;
    if previous == m.current {
        return None;
    }
    let difference = m.current - previous;
    let amount = if difference.abs() < 0.000001 || !difference.is_finite() {
        String::new()
    } else {
        let rounded = format!("{difference:+.6}");
        format!(" ({})", rounded.trim_end_matches('0').trim_end_matches('.'))
    };
    Some(format!(
        "{}  {previous} → {}{amount}",
        metric_label(m),
        m.current
    ))
}

impl Servers {
    fn change_rule(&mut self, change: RuleChange, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(open) = &mut self.home.live.open else {
            return;
        };
        if open.alerts.saving.is_some() {
            return;
        }
        let runtime = self.runtime.handle().clone();
        let id = open.id;
        open.alerts.error = None;
        open.alerts.saving = Some(cx.spawn(async move |view, cx| {
            let result = runtime
                .spawn(async move { client.dashboard_rule(id, change).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let live = &mut s.home.live;
                let Some(open) = live.open.as_mut().filter(|o| o.id == id) else {
                    return;
                };
                open.alerts.saving = None;
                match result {
                    Ok(Ok(())) => live.wake.notify_one(),
                    Ok(Err(e)) => open.alerts.error = Some(e.to_string()),
                    Err(_) => open.alerts.error = Some("Could not save this rule.".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn live_changes(
        &self,
        board: &Dashboard,
        open: &Open,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let shown = open.shown.as_ref()?;
        let summary = shown.summary.as_ref()?;
        let c = crate::theme::palette(cx);
        let mut section = column().gap_2();
        let editor = &open.alerts;
        let mut bar = row().gap_2().flex_wrap();
        let title = if shown.revision == 1 {
            "First snapshot".into()
        } else {
            let count = summary.changed_fields;
            let prior = shown.revision - 1;
            match count {
                0 => format!("No changes since r{prior}"),
                1 => format!("1 field changed since r{prior}"),
                _ => format!("{count} fields changed since r{prior}"),
            }
        };
        bar = bar.child(heading(c, title, text::UI));
        if !summary.metrics.is_empty() || !board.rules.is_empty() {
            let name = if editor.draft.is_some() {
                "Close alerts".into()
            } else {
                format!("Alerts ({})", board.rules.len())
            };
            let field = summary
                .metrics
                .first()
                .map(|m| m.field.clone())
                .unwrap_or_default();
            bar = bar.child(action(c, "live-alerts", name, false).on_click(cx.listener(
                move |s, _, _, cx| {
                    let Some(open) = &mut s.home.live.open else {
                        return;
                    };
                    let editor = &mut open.alerts;
                    editor.error = None;
                    if editor.draft.take().is_none() {
                        let threshold =
                            cx.new(|cx| TextInput::with_placeholder("Enter a number", cx));
                        cx.observe(&threshold, |_, _, cx| cx.notify()).detach();
                        editor.draft = Some(Draft {
                            field: field.clone(),
                            comparison: Comparison::Above,
                            threshold,
                        });
                    }
                    cx.notify();
                },
            )));
        }
        let mut changes = summary.metrics.iter().filter_map(delta).peekable();
        let mut rows = column().gap_1();
        for line in changes
            .by_ref()
            .take(if editor.expanded { usize::MAX } else { 3 })
        {
            rows = rows.child(label(line, text::UI, c.secondary));
        }
        if changes.peek().is_some() || editor.expanded {
            bar = bar.child(
                action(
                    c,
                    "live-show-changes",
                    if editor.expanded {
                        "Show less"
                    } else {
                        "Show all changed metrics"
                    },
                    false,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    if let Some(open) = &mut s.home.live.open {
                        open.alerts.expanded = !open.alerts.expanded;
                        cx.notify();
                    }
                })),
            );
        }
        section = section.child(bar).child(
            rows.id("live-deltas")
                .max_h(px(145.))
                .overflow_y_scrollbar(),
        );
        if let Some(draft) = &editor.draft {
            section = section.child(self.rule_form(board, &summary.metrics, draft, editor, cx));
        }
        Some(section)
    }

    fn rule_form(
        &self,
        board: &Dashboard,
        metrics: &[Metric],
        draft: &Draft,
        editor: &Editor,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = crate::theme::palette(cx);
        let mut form = column()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(rgb(c.background))
            .child(label(
                "Alert me in the Inbox when a future refresh crosses a threshold.",
                text::UI,
                c.text,
            ));
        if let Some(error) = &editor.error {
            form = form.child(label(error.clone(), text::UI, c.warning));
        }
        if editor.saving.is_some() {
            return form.child(label("Saving…", text::SMALL, c.muted));
        }
        for (i, rule) in board.rules.iter().enumerate() {
            let rule = rule.clone();
            form = form.child(
                row()
                    .gap_2()
                    .child(heading(c, rule.label(), text::UI))
                    .child(
                        action(c, format!("live-rule-remove-{i}"), "Remove", false).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.change_rule(RuleChange::Remove { rule: rule.clone() }, cx)
                            }),
                        ),
                    ),
            );
        }
        if metrics.is_empty() {
            return form;
        }
        let fields = row()
            .gap_1()
            .flex_wrap()
            .children(metrics.iter().enumerate().map(|(i, m)| {
                let field = m.field.clone();
                action(
                    c,
                    format!("live-field-{i}"),
                    metric_label(m),
                    draft.field == field,
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(d) = s
                        .home
                        .live
                        .open
                        .as_mut()
                        .and_then(|o| o.alerts.draft.as_mut())
                    {
                        d.field.clone_from(&field);
                        cx.notify();
                    }
                }))
            }));
        form = form.child(
            column()
                .id("live-fields")
                .max_h(px(96.))
                .overflow_y_scrollbar()
                .child(fields),
        );
        let mut condition = row().gap_2().flex_wrap();
        for comparison in [Comparison::Above, Comparison::Below] {
            condition = condition.child(
                action(
                    c,
                    format!("live-{}", comparison.label()),
                    comparison.label(),
                    comparison == draft.comparison,
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(d) = s
                        .home
                        .live
                        .open
                        .as_mut()
                        .and_then(|o| o.alerts.draft.as_mut())
                    {
                        d.comparison = comparison;
                        cx.notify();
                    }
                })),
            );
        }
        condition = condition.child(row().w(px(160.)).child(mcp::field(
            c,
            "live-threshold".into(),
            "Threshold",
            &draft.threshold,
        )));
        let input = draft.threshold.read(cx).text().trim();
        let value = input.parse::<f64>().ok().filter(|v| v.is_finite());
        if let Some(threshold) = value {
            let rule = Rule {
                field: draft.field.clone(),
                comparison: draft.comparison,
                threshold,
            };
            if board.rules.contains(&rule) {
                condition = condition.child(label("Already added", text::SMALL, c.secondary));
            } else {
                condition =
                    condition.child(action(c, "live-add-rule", "Add alert", true).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.change_rule(RuleChange::Add { rule: rule.clone() }, cx)
                        }),
                    ));
            }
        } else if !input.is_empty() {
            condition = condition.child(label("Enter a finite number.", text::SMALL, c.warning));
        }
        form.child(condition)
    }
}

#[cfg(test)]
#[test]
fn formats_only_changed_metrics_with_a_baseline() {
    let mut metric = Metric {
        field: "tickets".into(),
        count: true,
        current: 20.0,
        previous: None,
    };
    assert_eq!(delta(&metric), None);
    metric.previous = Some(20.0);
    assert_eq!(delta(&metric), None);
    metric.previous = Some(10.0);
    assert_eq!(
        delta(&metric).as_deref(),
        Some("tickets count  10 → 20 (+10)")
    );
    metric.count = false;
    metric.field = "rate".into();
    metric.previous = Some(0.8);
    metric.current = 0.7;
    assert_eq!(delta(&metric).as_deref(), Some("rate  0.8 → 0.7 (-0.1)"));
}
