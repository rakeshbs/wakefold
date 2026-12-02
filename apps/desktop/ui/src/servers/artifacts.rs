//! Immutable publications in the selected chat.
use super::html::HtmlDocument;
use super::web_app::{self, AppFiles, AppId, AppPreviews, AppTarget};
use super::*;
use crate::connection::ArtifactRevision;
use std::{collections::BTreeMap, path::Path, sync::Arc};

#[derive(Default)]
pub(super) struct Artifacts {
    pub(super) revisions: Vec<ArtifactRevision>,
    transfer: Option<(i64, u64, String)>,
}

impl Artifacts {
    /// A single refresh can deliver several revisions of the same file.
    pub(super) fn new_publications(&self, incoming: &[ArtifactRevision]) -> BTreeMap<i64, u64> {
        let mut newest = BTreeMap::<i64, u64>::new();
        for file in incoming {
            let revision = newest.entry(file.artifact_id).or_default();
            *revision = (*revision).max(file.revision);
        }
        for known in &self.revisions {
            if newest
                .get(&known.artifact_id)
                .is_some_and(|rev| *rev <= known.revision)
            {
                newest.remove(&known.artifact_id);
            }
        }
        newest
    }
}

fn document_extension(name: &str) -> Option<String> {
    if name == web_app::FILENAME {
        return None;
    }
    if name.ends_with(".wakefold.zip") {
        return Some("html".into());
    }
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "csv"
            | "tsv"
            | "pdf"
            | "xlsx"
            | "docx"
            | "pptx"
            | "ods"
            | "odt"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "json"
            | "html"
            | "htm"
    )
    .then_some(ext)
}

pub(super) fn artifact_tab_icon(filename: &str) -> Icon {
    if filename.ends_with(".wakefold.zip") {
        return Icon::Dashboard;
    }
    match document_extension(filename).as_deref() {
        Some("pdf") => Icon::Pdf,
        Some("csv" | "tsv" | "xlsx" | "ods") => Icon::Spreadsheet,
        _ => Icon::File,
    }
}

impl Servers {
    pub(super) fn open_artifact_link(&mut self, id: i64, turn: i64, cx: &mut Context<Self>) {
        let revision = self
            .artifacts
            .revisions
            .iter()
            .filter(|file| file.artifact_id == id)
            .max_by_key(|file| {
                let from_reply = file.run_id == turn
                    || self.runs.iter().any(|run| {
                        run.run_id == file.run_id && run.spawned_by_run_id == Some(turn)
                    });
                (from_reply, file.revision)
            });
        if let Some(file) = revision {
            self.open_panel(Panel::File(id, file.revision), cx);
        }
    }

    fn transfer_artifact(&mut self, file: ArtifactRevision, open: bool, cx: &mut Context<Self>) {
        let (Some(client), Some(chat)) = (self.client.clone(), self.chat) else {
            return;
        };
        let url = self.active.url.clone();
        let directory = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
        let suggested = file.filename.replace(['/', '\\', ':'], "_");
        let choose = (!open).then(|| cx.prompt_for_new_path(&directory, Some(&suggested)));
        let id = file.artifact_id;
        let revision = file.revision;
        let runtime = self.runtime.handle().clone();
        self.artifacts.transfer = Some((id, revision, "Downloading…".into()));
        cx.spawn(async move |view, cx| {
            let transfer = async {
                let (directory, path) = if let Some(dialog) = choose {
                    let Some(path) = dialog.await?? else {
                        return Ok(None);
                    };
                    (None, path)
                } else {
                    let extension = document_extension(&file.filename)
                        .context("Choose Download for this file type")?;
                    let directory = tempfile::tempdir()?;
                    let path = directory
                        .path()
                        .join(format!("artifact-{id}-r{revision}.{extension}"));
                    (Some(directory), path)
                };
                runtime
                    .spawn(async move {
                        if open && file.filename.ends_with(".wakefold.zip") {
                            tokio::fs::write(
                                &path,
                                package_document(&client, chat, &file).await?.page(),
                            )
                            .await?;
                        } else {
                            client.download_revision(chat, &file, &path).await?;
                        }
                        Ok::<_, anyhow::Error>(Some((directory, path)))
                    })
                    .await?
            }
            .await;
            let _ = view.update(cx, |s, cx| {
                if s.active.url != url || s.chat != Some(chat) {
                    return;
                }
                s.artifacts.transfer = match transfer {
                    Ok(Some((temp, path))) => {
                        if let Some(temp) = temp {
                            s.opened_files.push(temp);
                            cx.open_with_system(&path);
                        }
                        Some((
                            id,
                            revision,
                            if open {
                                "Opened".into()
                            } else {
                                format!("Saved to {}", path.display())
                            },
                        ))
                    }
                    Ok(None) => None,
                    Err(e) => Some((id, revision, format!("{e:#}"))),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn artifact_card(&self, file: &ArtifactRevision, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let panel = Panel::File(file.artifact_id, file.revision);
        let is_pdf = Path::new(&file.filename)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
        let file_icon = row()
            .relative()
            .size(px(35.))
            .justify_center()
            .flex_none()
            .child(if is_pdf { Icon::Pdf } else { Icon::File }.draw(35., colors.icon_coral))
            .when(is_pdf, |icon| {
                icon.child(
                    label("PDF", 9., colors.icon_coral)
                        .absolute()
                        .top(px(14.))
                        .font_weight(gpui::FontWeight::BOLD),
                )
            });
        let key = format!("{}-{}", file.artifact_id, file.revision);
        let card = row()
            .id(format!("card-{key}"))
            .min_w_0()
            .flex_none()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(colors.artifact_border))
            .child(crate::motion::pressable_fill(
                hit(format!("view-{}-{}", file.artifact_id, file.revision))
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(file_icon)
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .child(heading(colors, file.title.clone(), text::BODY).truncate())
                            .child(
                                label(
                                    format!("{} · Revision {}", file.filename, file.revision),
                                    text::SMALL,
                                    colors.muted,
                                )
                                .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .rounded_full()
                            .flex_none()
                            .h(px(28.))
                            .px_3()
                            .items_center()
                            .bg(rgb(colors.accent))
                            .child(label("Open", text::UI, colors.on_accent)),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| s.open_panel(panel, cx))),
                format!("view-{}-{}", file.artifact_id, file.revision),
                2.,
            ))
            .child(self.download_button(file, cx));
        let card = crate::motion::hover_glow(
            card,
            format!("card-{key}"),
            Glow::new(colors.artifact_surface, colors.tint),
        );
        let mut body = column().flex_none().child(crate::motion::pop_in(
            card,
            format!("file-pop-{key}"),
            self.conversation.arriving(format!("file-{key}")),
            18.,
        ));
        if let Some((id, rev, message)) = &self.artifacts.transfer
            && (*id, *rev) == (file.artifact_id, file.revision)
        {
            body = body.child(label(message.clone(), text::SMALL, colors.muted));
        }
        body
    }
    pub(super) fn download_button(
        &self,
        file: &ArtifactRevision,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        let file = file.clone();
        let id = format!("Download-{}-{}", file.artifact_id, file.revision);
        crate::motion::glowing(
            icon_button(id.clone(), Icon::Download, "Download file", colors).on_click(
                cx.listener(move |s, _, _, cx| s.transfer_artifact(file.clone(), false, cx)),
            ),
            id,
            2.,
            Glow::clear(colors.tint),
        )
    }
    pub(super) fn artifact_library(&self, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        // Each file and its reference link form one group, spaced apart
        // from the next.
        let mut list = column().gap(px(space::LG)).p(px(space::LG));
        if self.artifacts.revisions.is_empty()
            && self.dashboard.drafts.is_empty()
            && self.google_docs.tabs.is_empty()
        {
            list = list.child(label(
                "This chat has no artifacts yet.",
                text::BODY,
                colors.muted,
            ));
        }
        for (slot, doc) in self.google_docs.tabs.iter().enumerate() {
            list = list.child(
                hit(format!("view-google-doc-{slot}"))
                    .min_w_0()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(colors.artifact_border))
                    .hover(|style| style.bg(rgb(colors.tint)))
                    .child(workspace_icon(Icon::File, 35., 18., colors))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(heading(colors, doc.title.clone(), text::BODY).truncate())
                            .child(label("Google Docs", text::SMALL, colors.muted)),
                    )
                    .child(Icon::Right.draw(14., colors.muted))
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.open_panel(Panel::GoogleDoc(slot), cx)),
                    ),
            );
        }
        for (index, draft) in self.dashboard.drafts.iter().cloned().enumerate() {
            let pin = self.pin_draft_button(&draft, cx);
            list = list.child(
                row()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(colors.artifact_border))
                    .pr_2()
                    .child(
                        hit(format!("view-dashboard-{index}"))
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .hover(|style| style.bg(rgb(colors.tint)))
                            .child(workspace_icon(Icon::Dashboard, 35., 18., colors))
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        heading(colors, draft.title.clone(), text::BODY).truncate(),
                                    )
                                    .child(label("Live draft", text::SMALL, colors.muted)),
                            )
                            .child(Icon::Right.draw(14., colors.muted))
                            .on_click(cx.listener(move |s, _, _, cx| s.open_dashboard(&draft, cx))),
                    )
                    .child(pin),
            );
        }
        for file in &self.artifacts.revisions {
            let reference = format!(
                "[{} (artifact {}, revision {})]",
                file.filename, file.artifact_id, file.revision
            );
            list = list.child(
                column()
                    .gap(px(space::XS))
                    .child(self.artifact_card(file, cx))
                    .child(
                        row()
                            .justify_between()
                            .child(
                                hit(format!("reference-{}-{}", file.artifact_id, file.revision))
                                    .self_start()
                                    .h(px(height::ICON_BUTTON))
                                    // Lines the link up with the card's file icon.
                                    .px(px(space::MD))
                                    .gap(px(space::SM))
                                    .child(Icon::Attach.draw(13., colors.muted))
                                    .child(label("Reference in chat", text::SMALL, colors.muted))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        if let Some(draft) = s.current_draft() {
                                            draft.input.update(cx, |input, cx| {
                                                input.append_reference(&reference, w, cx)
                                            });
                                        }
                                    })),
                            )
                            .child(self.pin_artifact_button(file, cx)),
                    ),
            );
        }
        list
    }
    pub(super) fn load_preview(&mut self, file: ArtifactRevision, cx: &mut Context<Self>) {
        let (Some(client), Some(chat)) = (self.client.clone(), self.chat) else {
            return;
        };
        let url = self.active.url.clone();
        let panel = Panel::File(file.artifact_id, file.revision);
        if Path::new(&file.filename)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            self.load_pdf(client, chat, file, cx);
            return;
        }
        let previews = self.app_previews.clone();
        let server = url.clone();
        let task = self
            .runtime
            .spawn(async move { preview_revision(&client, chat, &file, &previews, server).await });
        cx.spawn(async move |view, cx| {
            let preview = match task.await {
                Ok(Ok(preview)) => preview,
                Ok(Err(e)) => Preview::Notice(format!("Could not preview this revision: {e:#}")),
                Err(e) => Preview::Notice(format!("Preview interrupted: {e}")),
            };
            let _ = view.update(cx, |s, cx| {
                if s.active.url == url && s.chat == Some(chat) {
                    s.dock.preview_loaded(panel, preview);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub(super) fn open_external_button(
        &self,
        file: &ArtifactRevision,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file = file.clone();
        let colors = crate::theme::palette(cx);
        let button = match document_extension(&file.filename).as_deref() {
            Some("htm" | "html") => action(colors, "open-externally", "Open in browser", false),
            _ => icon_button("open-externally", Icon::External, "Open in app", colors),
        };
        crate::motion::glowing(
            button.on_click(
                cx.listener(move |s, _, _, cx| s.transfer_artifact(file.clone(), true, cx)),
            ),
            "open-externally",
            2.,
            Glow::clear(colors.tint),
        )
    }
    pub(super) fn file_preview(
        &self,
        id: i64,
        rev: u64,
        preview: Option<&Preview>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let Some(file) = self
            .artifacts
            .revisions
            .iter()
            .find(|f| (f.artifact_id, f.revision) == (id, rev))
        else {
            return label("Loading revision…", text::BODY, colors.muted);
        };
        let pdf = matches!(preview, Some(Preview::Pdf(_)));
        let panel = Panel::File(id, rev);
        let mut body = column().min_w_0();
        if !pdf {
            let mut actions = row()
                .gap_1()
                .when(
                    matches!(preview, Some(Preview::Html(_, HtmlMode::Page)))
                        && self.html.can_review(),
                    |actions| actions.child(self.review_button(panel, cx)),
                )
                .child(self.pin_artifact_button(file, cx))
                .child(self.download_button(file, cx))
                .when(document_extension(&file.filename).is_some(), |r| {
                    r.child(self.open_external_button(file, cx))
                });
            if let Some(Preview::Html(document, _)) = preview
                && document.app.is_some()
            {
                let document = document.clone();
                actions = actions.child(
                    action(colors, "open-app-browser", "Open in browser", false).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.open_html_in_browser(document.clone(), cx)
                        }),
                    ),
                );
            }
            body = body.p_4().gap_3().child(
                row()
                    .child(
                        heading(colors, file.filename.clone(), text::BODY)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(actions),
            );
        }
        if let Some((a, r, msg)) = &self.artifacts.transfer
            && (*a, *r) == (id, rev)
        {
            body = body.child(label(msg.clone(), text::SMALL, colors.muted));
        }
        match preview {
            Some(Preview::Html(doc, mode)) => {
                if doc.app.is_some() {
                    return body
                        .children(self.review_controls(panel, cx))
                        .flex_1()
                        .min_h_0()
                        .child(self.html.element(cx));
                }
                let mut tabs = row().gap_1();
                for (choice, title) in [
                    (HtmlMode::Page, "Preview"),
                    (
                        HtmlMode::Source,
                        if doc.input.is_some() {
                            "dashboard.html"
                        } else {
                            "View source"
                        },
                    ),
                    (HtmlMode::Input, "input.json"),
                ] {
                    if choice == HtmlMode::Input && doc.input.is_none() {
                        continue;
                    }
                    tabs = tabs.child(action(colors, title, title, *mode == choice).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.dock.set_html_mode(choice);
                            cx.notify();
                        }),
                    ));
                }
                body = body.child(tabs);
                if *mode == HtmlMode::Page {
                    return body
                        .children(self.review_controls(panel, cx))
                        .flex_1()
                        .min_h_0()
                        .child(self.html.element(cx));
                }
                let content = if *mode == HtmlMode::Input {
                    doc.input.as_deref().unwrap_or_default()
                } else {
                    &doc.source
                };
                if doc.input.is_some() {
                    let doc = doc.clone();
                    let member = *mode;
                    body = body.child(action(colors, "save-member", "Save file", false).on_click(
                        cx.listener(move |s, _, _, cx| {
                            let name = if member == HtmlMode::Input {
                                "input.json"
                            } else {
                                "dashboard.html"
                            };
                            let dialog = cx.prompt_for_new_path(
                                &dirs::download_dir().unwrap_or_else(std::env::temp_dir),
                                Some(name),
                            );
                            let doc = doc.clone();
                            let runtime = s.runtime.handle().clone();
                            let chat = s.chat;
                            cx.spawn(async move |this, cx| {
                                let result: Result<()> = async {
                                    if let Some(path) = dialog.await?? {
                                        runtime
                                            .spawn(async move {
                                                let data = if member == HtmlMode::Input {
                                                    doc.input.as_deref().unwrap_or_default()
                                                } else {
                                                    &doc.source
                                                };
                                                tokio::fs::write(path, data).await
                                            })
                                            .await??;
                                    }
                                    Ok(())
                                }
                                .await;
                                if let Err(e) = result {
                                    let _ = this.update(cx, |s, cx| {
                                        if s.chat == chat {
                                            s.artifacts.transfer = Some((id, rev, e.to_string()));
                                            cx.notify();
                                        }
                                    });
                                }
                            })
                            .detach();
                        }),
                    ));
                }
                body.child(
                    label(content.to_owned(), text::UI, colors.text).font_family("monospace"),
                )
            }
            Some(Preview::Pdf(reader)) => body.p_0().flex_1().min_h_0().child(reader.clone()),
            None => body.child(label("Loading preview…", text::BODY, colors.muted)),
            Some(Preview::Notice(message)) => {
                body.child(label(message.clone(), text::BODY, colors.muted))
            }
            Some(Preview::Text {
                text,
                markdown: true,
            }) => body.child(crate::markdown::markdown(
                colors,
                format!("artifact-{id}-{rev}"),
                text,
            )),
            Some(Preview::Text { text, .. }) => body.child(
                label(text.clone(), text::UI, colors.text)
                    .font_family("monospace")
                    .line_height(px(20.)),
            ),
            Some(Preview::Image(image, caption)) => {
                if let Some(caption) = caption {
                    body = body.child(label(*caption, text::SMALL, colors.muted));
                }
                body.child(
                    gpui::img(image.clone())
                        .w_full()
                        .h(px(420.))
                        .object_fit(gpui::ObjectFit::Contain),
                )
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HtmlMode {
    Input,
    Page,
    Source,
}

pub(super) enum Preview {
    Html(Arc<HtmlDocument>, HtmlMode),
    Pdf(Entity<super::pdf::PdfReader>),
    Text { text: String, markdown: bool },
    Image(std::sync::Arc<gpui::Image>, Option<&'static str>),
    Notice(String),
}
async fn package_document(
    client: &Daemon,
    chat: Uuid,
    file: &ArtifactRevision,
) -> Result<HtmlDocument> {
    let (source, input) = tokio::try_join!(
        client.package_member(chat, file, "dashboard.html"),
        client.package_member(chat, file, "input.json")
    )?;
    Ok(HtmlDocument {
        source,
        input: Some(input),
        app: None,
    })
}
pub(super) async fn preview_revision(
    client: &Daemon,
    chat: Uuid,
    file: &ArtifactRevision,
    previews: &AppPreviews,
    server: String,
) -> Result<Preview> {
    use gpui::ImageFormat;
    if file.filename == web_app::FILENAME {
        let bundle = client.artifact_bundle(chat, file).await?;
        let files = tokio::task::spawn_blocking(move || AppFiles::read(bundle)).await??;
        let app = previews
            .open(
                AppId {
                    server,
                    chat,
                    target: AppTarget::Artifact(file.artifact_id),
                },
                files,
            )
            .await?;
        return Ok(Preview::Html(
            Arc::new(HtmlDocument::web_app(Arc::new(app))),
            HtmlMode::Page,
        ));
    }
    if file.filename.ends_with(".wakefold.zip") {
        return Ok(Preview::Html(
            Arc::new(package_document(client, chat, file).await?),
            HtmlMode::Page,
        ));
    }
    let ext = Path::new(&file.filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let html = file.media_type.eq_ignore_ascii_case("text/html")
        || (file.media_type.is_empty() && matches!(ext.as_str(), "html" | "htm"));
    let image = match ext.as_str() {
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "webp" => Some(ImageFormat::Webp),
        "gif" => Some(ImageFormat::Gif),
        _ => None,
    };
    let text = matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "log"
            | "html"
            | "htm"
            | "xml"
            | "svg"
            | "rs"
            | "py"
            | "js"
            | "css"
    );
    let document = cfg!(target_os = "macos")
        && matches!(ext.as_str(), "docx" | "pptx" | "xlsx" | "odt" | "ods");
    if !(html || text || image.is_some() || document) {
        return Ok(Preview::Notice("Download this file to view it.".into()));
    }
    let limit = if html {
        8 * 1024 * 1024
    } else if text {
        256 * 1024
    } else {
        16 * 1024 * 1024
    };
    if file.size_bytes > limit {
        return Ok(Preview::Notice(
            "This file is too large for an inline preview. Download it to see the full revision."
                .into(),
        ));
    }
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(format!("preview.{ext}"));
    client.download_revision(chat, file, &path).await?;
    #[cfg(target_os = "macos")]
    if document {
        let mut command = tokio::process::Command::new("/usr/bin/qlmanage");
        command
            .args(["-t", "-s", "1400", "-o"])
            .arg(directory.path())
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        if tokio::time::timeout(std::time::Duration::from_secs(12), command.status())
            .await
            .is_ok_and(|r| r.is_ok_and(|s| s.success()))
            && let Ok(bytes) =
                tokio::fs::read(directory.path().join(format!("preview.{ext}.png"))).await
        {
            return Ok(Preview::Image(
                gpui::Image::from_bytes(ImageFormat::Png, bytes).into(),
                Some("Quick Look preview"),
            ));
        }
        return Ok(Preview::Notice("Open in app to view this document.".into()));
    }
    let bytes = tokio::fs::read(path).await?;
    if html {
        return Ok(Preview::Html(
            Arc::new(HtmlDocument {
                source: String::from_utf8(bytes)?,
                input: None,
                app: None,
            }),
            HtmlMode::Page,
        ));
    }
    if let Some(format) = image {
        Ok(Preview::Image(
            gpui::Image::from_bytes(format, bytes).into(),
            None,
        ))
    } else {
        let text = String::from_utf8(bytes).context("File is not UTF-8 text")?;
        Ok(Preview::Text {
            text,
            markdown: matches!(ext.as_str(), "md" | "markdown"),
        })
    }
}
