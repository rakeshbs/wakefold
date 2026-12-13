//! Local selections stay in the server/chat draft until the run is confirmed.
use super::{
    Context, Div, Draft, Icon, PathBuf, SendKind, Servers, action, column, icon_button, label, px,
    rgb, row, text,
};
use crate::connection::uploads::{LocalFile, Progress};
use crate::theme::Palette;
use gpui::{PathPromptOptions, prelude::*};
use tokio::task::AbortHandle;

pub(super) struct Transfer {
    pub progress: Progress,
    pub abort: AbortHandle,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1000.),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.),
    }
}

fn file_row(name: &str, bytes: u64, colors: Palette) -> Div {
    row()
        .min_w_0()
        .flex_none()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(colors.tint))
        .child(Icon::File.draw(15., colors.accent))
        .child(
            label(
                name.replace(char::is_control, " "),
                text::SMALL,
                colors.text,
            )
            .min_w_0()
            .flex_1()
            .truncate(),
        )
        .child(label(size(bytes), text::CAPTION, colors.secondary).flex_none())
}

pub(super) fn sent_files(
    run: &crate::connection::Run,
    colors: Palette,
) -> impl Iterator<Item = Div> {
    run.turn_context
        .iter()
        .flat_map(|c| &c.attachments)
        .enumerate()
        .map(move |(i, file)| {
            let id = run.run_id;
            file_row(&file.name, file.size_bytes, colors)
                .w_full()
                .max_w(px(340.))
                .mb_1()
                .debug_selector(move || format!("sent-attachment-{id}-{i}"))
        })
}

impl Servers {
    pub(super) fn choose_attachments(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.draft_key() else { return };
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn(async move |view, cx| {
            let result = dialog.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                if s.draft_key().as_ref() != Some(&key) {
                    return;
                }
                match result {
                    Ok(Some(paths)) => s.attach_files(paths, cx),
                    Ok(None) => {}
                    Err(error) => {
                        if let Some(draft) = s.conversation.drafts.get_mut(&key) {
                            draft.error = Some(format!("Could not choose files. {error:#}"));
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::servers) fn attach_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(key) = self.draft_key() else { return };
        let pending = self.pending_kind();
        let Some(draft) = self.conversation.drafts.get_mut(&key) else {
            return;
        };
        if draft.sending || draft.selecting_files {
            return;
        }
        if pending == Some(SendKind::Message) {
            draft.error = Some("Resolve the previous message before attaching files.".into());
            cx.notify();
            return;
        }
        draft.selecting_files = true;
        draft.error = None;
        let select = self.runtime.spawn_blocking(move || {
            paths
                .into_iter()
                .map(LocalFile::select)
                .collect::<anyhow::Result<Vec<_>>>()
        });
        cx.spawn(async move |view, cx| {
            let result = select.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                let Some(draft) = s.conversation.drafts.get_mut(&key) else {
                    return;
                };
                draft.selecting_files = false;
                match result {
                    Ok(files) => {
                        for file in files {
                            if !draft.files.iter().any(|f| f.path == file.path) {
                                draft.files.push(file);
                            }
                        }
                    }
                    Err(error) => draft.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn attachment_list(&self, draft: &Draft, cx: &mut Context<Self>) -> Option<Div> {
        let pending = self.pending_kind() == Some(SendKind::Attachments);
        if draft.files.is_empty() && !pending {
            return None;
        }
        let colors = crate::theme::palette(cx);
        let total = draft
            .files
            .iter()
            .fold(0u64, |sum, f| sum.saturating_add(f.size_bytes));
        let mut header = row().w_full().min_w_0().gap_2().child(
            label(
                format!("To {}", self.active.name),
                text::SMALL,
                colors.secondary,
            )
            .flex_1()
            .min_w_0()
            .truncate(),
        );
        if let Some(transfer) = &draft.transfer {
            let (phase, bytes) = match transfer.progress {
                Progress::Checking(n) => ("Checking", n),
                Progress::Uploading(n) => ("Uploading", n),
            };
            header = header.child(label(
                format!("{phase} {} / {}", size(bytes), size(total)),
                text::CAPTION,
                colors.accent,
            ));
        }
        if draft.transfer.is_some() || (pending && !draft.sending) {
            let caption = if draft.sending {
                "Cancel upload"
            } else {
                "Discard retry"
            };
            header = header.child(
                action(colors, "cancel-upload", caption, false)
                    .on_click(cx.listener(|s, _, _, cx| s.cancel_attachments(cx))),
            );
        }
        let files = column()
            .id("selected-attachments")
            .w_full()
            .gap_1()
            .max_h(px(144.))
            .overflow_y_scroll()
            .children(draft.files.iter().enumerate().map(|(index, file)| {
                file_row(&file.name, file.size_bytes, colors)
                    .w_full()
                    .debug_selector(move || format!("attachment-{index}"))
                    .when(!draft.sending, |row| {
                        row.child(
                            icon_button(
                                format!("remove-attachment-{index}"),
                                Icon::Close,
                                "Remove attachment",
                                colors,
                            )
                            .hover(move |s| s.bg(rgb(colors.surface)))
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    let key = s.draft_key();
                                    if let Some(draft) = s.conversation.draft_mut(key)
                                        && !draft.sending
                                        && index < draft.files.len()
                                    {
                                        draft.files.remove(index);
                                        draft.error = None;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
            }));
        Some(
            column()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(header)
                .child(files),
        )
    }
}
