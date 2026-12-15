use super::*;
use crate::connection::uploads::LocalFile;
use wakefold_chat_ui::projects::FileVersion;

impl Servers {
    pub(super) fn shared_files(&self, p: &Project, c: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.reports.projects;
        let id = p.id;
        let mut body=panel(c).child(heading(c,"Shared files",text::BODY))
            .child(label("Available to every chat in this project. Replace a file to keep its previous versions.",text::SMALL,c.secondary));
        let mut controls = row().gap_2();
        if let Some(folder) = &state.folder {
            controls = controls.child(mcp::field(
                c,
                "shared-folder".into(),
                "Folder for uploads and moves",
                folder,
            ));
        }
        if state.transfer.is_some() {
            controls = controls.child(label("Transferring…", text::UI, c.secondary));
        } else {
            controls = controls.child(
                action(c, "shared-upload", "Upload file", true)
                    .on_click(cx.listener(move |s, _, _, cx| s.choose_shared(id, None, cx))),
            );
        }
        body = body.child(controls);
        let mut folder = None;
        for file in &p.shared {
            let Some(latest) = file.versions.last() else {
                continue;
            };
            if folder != Some(&file.folder) {
                folder = Some(&file.folder);
                body = body.child(
                    row().gap_2().child(Icon::Folder.draw(15., c.accent)).child(
                        heading(
                            c,
                            if file.folder.is_empty() {
                                "Project root".to_string()
                            } else {
                                file.folder.clone()
                            },
                            text::UI,
                        )
                        .min_w_0()
                        .truncate(),
                    ),
                );
            }
            let key = latest.id;
            let expanded = state.versions == Some(key);
            let mut line = row()
                .gap_2()
                .child(Icon::File.draw(14., c.muted))
                .child(
                    label(file.name.clone(), text::UI, c.text)
                        .min_w_0()
                        .flex_1()
                        .truncate(),
                )
                .child(
                    action(
                        c,
                        format!("versions-{key}"),
                        format!("v{} ▾", file.versions.len()),
                        false,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.reports.projects.versions = (!expanded).then_some(key);
                        cx.notify();
                    })),
                );
            if state.transfer.is_none() {
                line = line
                    .child(
                        icon_button(
                            format!("move-file-{key}"),
                            Icon::Folder,
                            "Move all versions to the folder entered above",
                            c,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            let Some(client) = s.client.clone() else {
                                return;
                            };
                            let Some(input) = &s.reports.projects.folder else {
                                return;
                            };
                            let folder = input.read(cx).text().to_owned();
                            let runtime = s.runtime.handle().clone();
                            s.transfer_shared(
                                id,
                                async move {
                                    runtime
                                        .spawn(async move {
                                            client.relocate_shared(id, key, folder).await
                                        })
                                        .await?
                                },
                                cx,
                            );
                        })),
                    )
                    .child(
                        action(c, format!("replace-{key}"), "Replace", false).on_click(
                            cx.listener(move |s, _, _, cx| s.choose_shared(id, Some(key), cx)),
                        ),
                    );
            }
            body = body.child(line);
            if expanded {
                for (i, v) in file.versions.iter().enumerate().rev() {
                    let version = v.clone();
                    let name = file.name.clone();
                    body = body.child(
                        row()
                            .gap_2()
                            .pl_4()
                            .child(
                                label(
                                    format!("Version {}  ·  {} bytes", i + 1, v.size_bytes),
                                    text::SMALL,
                                    c.secondary,
                                )
                                .flex_1(),
                            )
                            .child(
                                icon_button(
                                    format!("download-{}", v.id),
                                    Icon::Download,
                                    "Download this version",
                                    c,
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        s.download_shared(id, name.clone(), version.clone(), cx)
                                    },
                                )),
                            ),
                    );
                }
            }
        }
        body
    }

    fn choose_shared(&mut self, id: Uuid, replace: Option<Uuid>, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let state = &self.reports.projects;
        let folder = if replace.is_some() {
            String::new()
        } else {
            state
                .folder
                .as_ref()
                .map(|f| f.read(cx).text().trim().to_owned())
                .unwrap_or_default()
        };
        let dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Upload to project".into()),
        });
        let runtime = self.runtime.handle().clone();
        self.transfer_shared(
            id,
            async move {
                let Some(path) = dialog.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(());
                };
                let file = LocalFile::select(path)?;
                runtime
                    .spawn(
                        async move { client.upload_project_file(id, folder, replace, file).await },
                    )
                    .await?
            },
            cx,
        );
    }

    fn download_shared(&mut self, id: Uuid, name: String, v: FileVersion, cx: &mut Context<Self>) {
        if self.reports.projects.transfer.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
        let dialog = cx.prompt_for_new_path(&dir, Some(&name.replace(['/', '\\', ':'], "_")));
        let runtime = self.runtime.handle().clone();
        self.transfer_shared(
            id,
            async move {
                let Some(path) = dialog.await?? else {
                    return Ok(());
                };
                runtime
                    .spawn(async move {
                        client
                            .download_file(
                                &format!("projects/{id}/library/{}", v.id),
                                v.size_bytes,
                                &path,
                            )
                            .await
                    })
                    .await?
            },
            cx,
        );
    }

    fn transfer_shared(
        &mut self,
        id: Uuid,
        operation: impl Future<Output = Result<()>> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.reports.projects.error = None;
        self.reports.projects.transfer = Some(cx.spawn(async move |view, cx| {
            let result = operation.await;
            let _ = view.update(cx, |s, cx| {
                let state = &mut s.reports.projects;
                state.transfer = None;
                if state.selected == Some(id) {
                    state.error = result.err().map(|e| e.to_string());
                }
                s.load_projects(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
}
