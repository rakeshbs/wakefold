//! Search stays scoped to the current history view and its selected daemon.
use super::*;
use gpui::{FontWeight, HighlightStyle, StyledText};
use std::{collections::BTreeMap, time::Duration};
use wakefold_chat_ui::search::{CHAT_BATCH, SearchHit, SearchRequest, Source};

#[derive(Default)]
pub(super) struct Results {
    pub(super) hits: BTreeMap<Uuid, Vec<SearchHit>>,
    pending: VecDeque<Uuid>,
    before_run: Option<i64>,
    notice: Option<&'static str>,
    // Dropping the view (including on a server change) cancels the response handler.
    task: Option<Task<()>>,
}

impl Results {
    pub(super) fn message(&self) -> Option<&'static str> {
        if self.task.is_some() {
            Some("Searching messages and file names…")
        } else {
            self.notice
        }
    }

    pub(super) fn has_more(&self) -> bool {
        !self.pending.is_empty() && self.task.is_none() && self.notice.is_none()
    }
}

impl Servers {
    pub(in crate::servers) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let Some(history) = &mut self.history else {
            return;
        };
        history.results = Results::default();
        let query = history.query.read(cx).text().trim();
        if query.is_empty() {
            return;
        }
        if query.chars().count() > 256 {
            history.results.notice =
                Some("Use up to 256 characters to search messages and file names.");
            return;
        }
        history.results.pending = self
            .chats
            .iter()
            .filter(|chat| history.filter.includes(chat))
            .map(|chat| chat.chat_id)
            .collect();
        self.load_search_page(true, cx);
    }

    pub(super) fn load_search_page(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(history) = &mut self.history else {
            return;
        };
        let results = &mut history.results;
        if !results.has_more()
            || results.hits.values().map(Vec::len).sum::<usize>() >= history.limit
        {
            return;
        }
        let Some(client) = self.client.clone() else {
            results.notice = Some("Connect to search messages and file names.");
            return;
        };
        let request = SearchRequest {
            query: history.query.read(cx).text().trim().to_owned(),
            chats: results.pending.iter().take(CHAT_BATCH).copied().collect(),
            before_run: results.before_run,
        };
        let batch_len = request.chats.len();
        let runtime = self.runtime.handle().clone();
        let delay = debounce.then(|| cx.background_executor().timer(Duration::from_millis(200)));
        results.task = Some(cx.spawn(async move |view, cx| {
            if let Some(delay) = delay {
                delay.await;
            }
            let response = runtime
                .spawn(async move { client.search_chats(request).await })
                .await;
            let _ = view.update(cx, |s, cx| {
                let Some(history) = &mut s.history else { return };
                let results = &mut history.results;
                results.task = None;
                match response {
                    Ok(Ok(Some(page))) => {
                        for hit in page.matches {
                            results.hits.entry(hit.chat_id).or_default().push(hit);
                        }
                        if let Some(cursor) = page.resume {
                            while results.pending.front().is_some_and(|id| *id != cursor.chat_id) {
                                results.pending.pop_front();
                            }
                            results.before_run = Some(cursor.before_run);
                        } else {
                            results.pending.drain(..batch_len);
                            results.before_run = None;
                        }
                        s.load_search_page(false, cx);
                    }
                    Ok(Ok(None)) => {
                        results.notice = Some("Only titles are searchable on this server. Update its daemon to search messages and file names.");
                    }
                    _ => {
                        results.notice = Some("Couldn’t finish searching this server. Try again.");
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(in crate::servers) fn open_search_hit(
        &mut self,
        chat: Uuid,
        run: i64,
        source: Source,
        cx: &mut Context<Self>,
    ) {
        self.select_chat(chat, cx);
        self.conversation.transcript.pending_hit = Some((run, source));
        self.reveal_search_hit(cx);
    }

    pub(in crate::servers) fn reveal_search_hit(&mut self, cx: &mut Context<Self>) {
        if !self.conversation.is_loaded() {
            return;
        }
        let Some((run, source)) = self.conversation.transcript.pending_hit.take() else {
            return;
        };
        if let Source::Artifact {
            artifact_id,
            revision,
        } = source
        {
            self.open_panel(Panel::File(artifact_id, revision), cx);
        } else if self.dock.active.is_some() {
            // A dock overlay can cover the result when reopening the current chat.
            self.toggle_workspace(cx);
        }
        self.conversation.transcript.reveal(&self.runs, run);
        cx.notify();
    }
}

pub(super) fn result_row(
    found: &SearchHit,
    colors: Palette,
    cx: &mut Context<Servers>,
) -> gpui::Stateful<Div> {
    let (chat, run, source) = (found.chat_id, found.run_id, found.source);
    let (key, title, icon) = match source {
        Source::Prompt => (format!("prompt-{run}"), "You".into(), Icon::Person),
        Source::Reply => (format!("reply-{run}"), "Reply".into(), Icon::Chat),
        Source::Attachment { index } => (
            format!("attachment-{run}-{index}"),
            "Attachment".into(),
            Icon::Attach,
        ),
        Source::Artifact {
            artifact_id,
            revision,
        } => (
            format!("artifact-{artifact_id}-{revision}"),
            format!("Artifact · r{revision}"),
            Icon::File,
        ),
    };
    let snippet = StyledText::new(found.snippet.clone()).with_highlights([(
        found.highlight.clone(),
        HighlightStyle {
            font_weight: Some(FontWeight::SEMIBOLD),
            color: Some(rgb(colors.accent).into()),
            background_color: Some(rgb(colors.tint).into()),
            ..Default::default()
        },
    )]);
    hit(format!("search-{key}"))
        .role(gpui::Role::Button)
        .aria_label(format!("{title} · {}", found.snippet))
        .w_full()
        .min_w_0()
        .flex_none()
        .gap_3()
        .pl_4()
        .pr_3()
        .py_2()
        .hover(move |row| row.bg(rgb(colors.tint)))
        .child(
            row()
                .w(px(122.))
                .flex_none()
                .gap_2()
                .child(icon.draw(15., colors.secondary))
                .child(label(title, text::SMALL, colors.secondary)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(text::UI))
                .text_color(rgb(colors.text))
                .child(snippet),
        )
        .child(Icon::Right.draw(13., colors.secondary))
        .on_click(cx.listener(move |s, _, _, cx| s.open_search_hit(chat, run, source, cx)))
}
