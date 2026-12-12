//! Native comparison and choice blocks attached to a desktop chat turn.
use super::*;
use gpui::base::Button;
use wakefold_chat_ui::{Block, Choice, Comparison};

pub(super) enum Submission {
    Sending,
    Failed(String),
}

fn comparison_view(run: i64, comparison: &Comparison, colors: crate::theme::Palette) -> Div {
    let cells = |index: usize, values: Vec<&str>| {
        row()
            .id(format!("comparison-{run}-{}-{index}", comparison.id))
            .debug_selector(move || format!("comparison-row-{run}-{index}"))
            .w_full()
            .items_start()
            .gap(px(space::SM))
            .py(px(space::XS))
            .border_b_1()
            .border_color(rgb(colors.border))
            .children(values.into_iter().enumerate().map(|(col, value)| {
                let cell = if index == 0 {
                    chat_heading(("header", col), colors, value.to_owned(), text::UI)
                } else {
                    chat_label(("value", col), value.to_owned(), text::UI, colors.text)
                };
                cell.flex_1().min_w_0()
            }))
    };
    let headers = std::iter::once("Criterion")
        .chain(comparison.columns.iter().map(String::as_str))
        .collect();
    column()
        .w_full()
        .gap(px(space::XS))
        .child(chat_heading(
            format!("comparison-title-{run}-{}", comparison.id),
            colors,
            comparison.title.clone(),
            text::BODY,
        ))
        .child(cells(0, headers))
        .children(comparison.rows.iter().enumerate().map(|(index, r)| {
            let values = std::iter::once(r.criterion.as_str())
                .chain(r.values.iter().map(String::as_str))
                .collect();
            cells(index + 1, values)
        }))
}

impl Servers {
    pub(super) fn inline_openui_preview(
        &self,
        run: i64,
        draft: &wakefold_chat_ui::OpenUiDraft,
        cx: &mut Context<Self>,
    ) -> Div {
        #[cfg(target_os = "macos")]
        return self.openui_preview(run, draft, cx);
        #[cfg(not(target_os = "macos"))]
        {
            chat_label(
                format!("building-{run}-{}", draft.id),
                "Building reply…",
                text::UI,
                crate::theme::palette(cx).muted,
            )
        }
    }

    pub(super) fn inline_block(&self, run: &Run, block: &Block, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let content = match block {
            Block::OpenUi { reply } => {
                #[cfg(target_os = "macos")]
                return self.openui_block(run.run_id, reply, cx);
                #[cfg(not(target_os = "macos"))]
                return crate::markdown::markdown(
                    colors,
                    format!("openui-fallback-{}-{}", run.run_id, reply.id),
                    &reply.fallback,
                );
            }
            Block::Comparison { comparison } => comparison_view(run.run_id, comparison, colors),
            Block::Choice {
                wait_id,
                choice,
                selected,
            } => self.choice_block(run, wait_id, choice, selected.as_deref(), cx),
        };
        content
            .min_w_0()
            .p(px(space::MD))
            .rounded_lg()
            .bg(rgb(colors.surface))
            .border_1()
            .border_color(rgb(colors.border))
    }
    fn choice_block(
        &self,
        run: &Run,
        wait_id: &str,
        choice: &Choice,
        selected: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = column().gap(px(space::SM)).child(chat_heading(
            format!("choice-question-{wait_id}"),
            colors,
            choice.question.clone(),
            text::BODY,
        ));
        if let Some(answer) = choice
            .options
            .iter()
            .find(|o| Some(o.id.as_str()) == selected)
        {
            let receipt = format!("choice-receipt-{wait_id}");
            return body.child(
                chat_label(
                    receipt.clone(),
                    format!("You chose {}", answer.label),
                    text::UI,
                    colors.text,
                )
                .debug_selector(move || receipt.clone()),
            );
        }
        if run.finished() {
            return body.child(chat_label(
                format!("choice-closed-{wait_id}"),
                "Closed",
                text::UI,
                colors.muted,
            ));
        }
        let sending = self.conversation.choice_submissions.get(wait_id);
        let disabled = run.status == "paused"
            || matches!(sending, Some(Submission::Sending))
            || !matches!(self.status, Status::Connected);
        let run_id = run.run_id;
        body = body.child(row().flex_wrap().gap(px(space::SM)).children(
            choice.options.iter().map(|option| {
                let id = option.id.clone();
                let wait = wait_id.to_owned();
                let key = format!("choice-{wait}-{id}");
                Button::new(gpui::SharedString::from(key.clone()))
                    .accessibility_label(option.label.clone())
                    .disabled(disabled)
                    .px_3()
                    .h(px(height::BUTTON))
                    .rounded_md()
                    .bg(rgb(colors.tint))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(move |style| style.border_color(rgb(colors.accent)))
                    .active(move |style| style.bg(rgb(colors.border)))
                    .when(!disabled, |button| button.cursor_pointer())
                    .when(disabled, |button| button.opacity(0.6))
                    .child(chat_label(
                        "option",
                        option.label.clone(),
                        text::UI,
                        colors.text,
                    ))
                    .on_click(unless_selecting(cx.listener(move |s, _, _, cx| {
                        s.submit_choice(run_id, &wait, &id, cx)
                    })))
                    .debug_selector(move || key.clone())
            }),
        ));
        match sending {
            Some(Submission::Sending) => body.child(chat_label(
                format!("submitting-{wait_id}"),
                "Submitting…",
                text::SMALL,
                colors.muted,
            )),
            Some(Submission::Failed(error)) => body.child(chat_label(
                format!("choice-error-{wait_id}"),
                error.clone(),
                text::SMALL,
                colors.warning,
            )),
            None => body,
        }
    }

    fn submit_choice(&mut self, run: i64, wait: &str, option: &str, cx: &mut Context<Self>) {
        let (Some(chat), Some(client)) = (self.chat, self.client.clone()) else {
            return;
        };
        if matches!(
            self.conversation.choice_submissions.get(wait),
            Some(Submission::Sending)
        ) {
            return;
        }
        self.conversation
            .choice_submissions
            .insert(wait.to_owned(), Submission::Sending);
        let wait = wait.to_owned();
        let id = wait.clone();
        let option = option.to_owned();
        let server = self.active.url.clone();
        let post = self
            .runtime
            .spawn(async move { client.answer_choice(chat, run, &id, &option).await });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = view.update(cx, |s, cx| {
                if s.active.url != server || s.chat != Some(chat) {
                    return;
                }
                match result {
                    Ok(()) => s.watch(cx),
                    Err(e) => {
                        s.conversation.choice_submissions.insert(
                            wait,
                            Submission::Failed(format!("Could not submit choice. {e:#}")),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
