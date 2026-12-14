//! Inbox entries are daemon-owned and point to the revision that crossed.
use super::*;
use wakefold_chat_ui::live::DashboardAlert;

#[derive(Default)]
pub(super) struct Inbox {
    pub(super) entries: Vec<DashboardAlert>,
    unavailable: bool,
    dismissing: Option<Task<()>>,
    error: Option<String>,
}

impl Servers {
    pub(super) fn receive_alerts(
        &mut self,
        response: Result<Vec<DashboardAlert>>,
        baseline: bool,
        cx: &mut Context<Self>,
    ) {
        let notify = !baseline && self.notifications() && matches!(self.status, Status::Connected);
        let inbox = &mut self.reports.alerts;
        let Ok(entries) = response else {
            if !inbox.unavailable {
                inbox.unavailable = true;
                cx.notify();
            }
            return;
        };
        if !inbox.unavailable && entries == inbox.entries {
            return;
        }
        if notify && !inbox.unavailable {
            let seen = inbox.entries.iter().map(|a| a.id).collect::<BTreeSet<_>>();
            if let Some(new) = entries.iter().find(|a| !seen.contains(&a.id)) {
                alert(cx, new.id, "Dashboard threshold crossed");
            }
        }
        inbox.entries = entries;
        inbox.unavailable = false;
        cx.notify();
    }

    fn dismiss_dashboard_alert(&mut self, board: Uuid, id: Uuid, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        let inbox = &mut self.reports.alerts;
        if inbox.dismissing.is_some() {
            return;
        }
        inbox.error = None;
        inbox.dismissing = Some(cx.spawn(async move |view, cx| {
            let result = runtime
                .spawn(async move { client.dismiss_alert(board, id).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let inbox = &mut s.reports.alerts;
                inbox.dismissing = None;
                match result {
                    Ok(Ok(())) => s.reports.refresh.notify_one(),
                    Ok(Err(err)) => inbox.error = Some(err.to_string()),
                    Err(_) => inbox.error = Some("Dismissal interrupted.".into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn dashboard_inbox(&self, c: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let inbox = &self.reports.alerts;
        if inbox.entries.is_empty() && !inbox.unavailable && inbox.error.is_none() {
            return None;
        }
        let mut group = column()
            .gap_2()
            .child(heading(c, "Dashboard alerts", text::TITLE));
        if inbox.unavailable {
            group = group.child(label(
                "Could not check for dashboard alerts.",
                text::SMALL,
                c.warning,
            ));
        }
        if let Some(err) = &inbox.error {
            group = group.child(label(err.clone(), text::SMALL, c.warning));
        }
        let zone = local_zone();
        for entry in inbox.entries.iter().take(self.reports.limit) {
            let id = entry.id;
            let board = entry.dashboard;
            let revision = entry.revision;
            let stamp = local_time(entry.updated, &zone);
            let details = format!(
                "{}  ·  {} → {}",
                entry.rule.label(),
                entry.previous,
                entry.current
            );
            group = group.child(
                panel(c)
                    .child(heading(c, entry.title.clone(), text::BODY))
                    .child(label(details, text::UI, c.text))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(label(stamp, text::SMALL, c.muted))
                            .child(
                                action(
                                    c,
                                    format!("open-dashboard-alert-{id}"),
                                    format!("Open r{revision}"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        s.open_dashboard_revision(board, revision, cx)
                                    },
                                )),
                            )
                            .when(inbox.dismissing.is_none(), |r| {
                                r.child(
                                    action(
                                        c,
                                        format!("dismiss-dashboard-alert-{id}"),
                                        "Dismiss",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |s, _, _, cx| s.dismiss_dashboard_alert(board, id, cx),
                                    )),
                                )
                            }),
                    ),
            );
        }
        Some(group)
    }
}
