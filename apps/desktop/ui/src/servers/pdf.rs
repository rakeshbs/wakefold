//! A reader owns one downloaded revision for the lifetime of its tab.
use super::*;
use crate::connection::ArtifactRevision;
use gpui_pdf::PdfView;
use std::rc::Rc;

impl Servers {
    pub(super) fn load_pdf(
        &mut self,
        client: Daemon,
        chat: Uuid,
        file: ArtifactRevision,
        cx: &mut Context<Self>,
    ) {
        let panel = Panel::File(file.artifact_id, file.revision);
        if file.size_bytes > 64 * 1024 * 1024 {
            self.dock.preview_loaded(panel, super::artifacts::Preview::Notice("This PDF exceeds the 64 MiB reader limit. Download it to open the full revision.".into()));
            cx.notify();
            return;
        }
        let server = self.active.url.clone();
        let file_ref = format!(
            "{} (artifact {}, revision {})",
            file.filename, file.artifact_id, file.revision
        );
        let download = self.runtime.spawn(async move {
            let directory = tempfile::tempdir()?;
            let path = directory.path().join("document.pdf");
            client.download_revision(chat, &file, &path).await?;
            // The reader shows the cache file's basename. Keep the fallback for
            // published names the local filesystem cannot represent.
            let name = std::path::Path::new(&file.filename);
            let path = if name.file_name() == Some(name.as_os_str())
                && !file.filename.contains(['/', '\\', ':'])
            {
                let named = directory.path().join(name);
                match std::fs::rename(&path, &named) {
                    Ok(()) => named,
                    Err(_) => path,
                }
            } else {
                path
            };
            Ok::<_, anyhow::Error>((directory, path))
        });
        cx.spawn(async move |servers, cx| {
            let result = download.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = servers.update(cx, |s, cx| {
                if s.chat != Some(chat) || s.active.url != server {
                    return;
                }
                let preview = match result {
                    Ok((directory, path)) => {
                        let draft = s.current_draft().map(|d| d.input.downgrade());
                        super::artifacts::Preview::Pdf(
                            cx.new(|cx| PdfReader::open(directory, path, file_ref, draft, cx)),
                        )
                    }
                    Err(error) => super::artifacts::Preview::Notice(format!(
                        "Could not load PDF revision: {error:#}"
                    )),
                };
                s.dock.preview_loaded(panel, preview);
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) struct PdfReader {
    _directory: tempfile::TempDir,
    pub(super) view: Entity<PdfView>,
    window: Option<gpui::AnyWindowHandle>,
}

impl PdfReader {
    pub(super) fn open(
        directory: tempfile::TempDir,
        path: PathBuf,
        file_ref: String,
        draft: Option<gpui::WeakEntity<TextInput>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.new(|cx| {
            let mut view = PdfView::new(path, crate::theme::pdf_style(cx), Rc::new(|| 1.0), cx);
            if let Some(input) = draft {
                // This ink is drawn over the document page in either app appearance.
                let iris = crate::theme::IRIS;
                view.set_highlight_palette(vec![("Iris".into(), rgb(iris).into())], cx);
                let add_reference =
                    move |page: usize, quote: &str, window: &mut Window, app: &mut gpui::App| {
                        let reference = format!("[{file_ref}, page {}]{quote}", page + 1);
                        let _ = input.update(app, |input, cx| {
                            input.append_reference(&reference, window, cx)
                        });
                    };
                let area = add_reference.clone();
                view.set_on_create_area(
                    Rc::new(move |page, _, _, win, cx| area(page, "", win, cx)),
                    cx,
                );
                view.set_on_create_highlight(Rc::new(move |page, quote, _, _, win, cx| {
                    add_reference(page, &format!(" “{quote}”"), win, cx)
                }));
            }
            // The viewer's scroll area cannot shrink below its page, so a fit
            // computed against a page wider than the pane only narrows by a
            // few points per frame, which shows as a slow zoom out. Starting
            // from the smallest zoom keeps the page narrower than any pane,
            // so the first fit lands at once.
            view.set_zoom(0.5, cx);
            view.fit_width(cx);
            view
        });
        cx.subscribe(&view, |_, _, _: &gpui_pdf::PdfEvent, cx| cx.notify())
            .detach();
        cx.on_release(|reader: &mut Self, cx| {
            if let Some(window) = reader.window {
                let view = reader.view.clone();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        view.update(cx, |v, cx| v.release(window, cx))
                    });
                });
            }
        })
        .detach();
        Self {
            _directory: directory,
            view,
            window: None,
        }
    }
}
impl Render for PdfReader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window = Some(window.window_handle());
        let body = column()
            .id("pdf-reader")
            .debug_selector(|| "pdf-reader".into())
            .flex_1()
            .min_h_0()
            .overflow_hidden();
        if self.view.read(cx).is_locked() {
            body.child(label(
                "This PDF is password protected. Use Open in app to unlock it.",
                text::UI,
                crate::theme::palette(cx).muted,
            ))
        } else {
            body.child(self.view.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, size};

    #[gpui::test]
    fn opens_and_navigates_a_multipage_revision(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.pdf");
        std::fs::write(&path, include_bytes!("../../tests/fixtures/reader.pdf")).unwrap();
        let (reader, cx) = cx.add_window_view(move |_, cx| {
            PdfReader::open(
                directory,
                path,
                "report.pdf (artifact 4, revision 2)".into(),
                None,
                cx,
            )
        });
        cx.simulate_resize(size(px(520.), px(640.)));
        cx.run_until_parked();
        cx.update(|_, app| {
            let document = reader.read(app).view.clone();
            // The outline is installed only after the revision has been parsed.
            assert!(document.read(app).has_outline());
            document.update(app, |view, cx| {
                view.go_to_page(1, cx);
                view.zoom_in(cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("pdf-reader").unwrap().size.height > px(400.));
    }
}
