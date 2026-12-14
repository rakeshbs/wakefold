//! A desktop-local collection of files and links to live and published work.

mod live;
mod pins;
mod preview;
mod thumbnail;
mod view;

use super::{artifacts::Preview, html::HtmlDocument, pdf::PdfReader, *};
use crate::connection::{ArtifactRevision, DashboardDraft};
use gpui::{AsyncApp, PathPromptOptions};
use pins::{Origin, Pin, Size, Source};
use std::sync::Arc;

pub(super) struct Home {
    pub(super) visible: bool,
    pub(super) error: Option<String>,
    path: Option<PathBuf>,
    pins: Vec<Pin>,
    options: Option<Uuid>,
    preview: Option<OpenPreview>,
    live: live::Live,
    thumbnails: std::collections::HashMap<Uuid, thumbnail::TilePreview>,
}

struct OpenPreview {
    pin: Uuid,
    request: Uuid,
    task: Option<Task<()>>,
    result: Option<Result<Preview, String>>,
    published: Option<preview::Published>,
}

impl Home {
    pub(super) fn new(directory: Option<&Path>) -> Self {
        let path = directory.map(|path| path.join("home.json"));
        let mut home = Self {
            visible: false,
            error: None,
            path,
            pins: Vec::new(),
            options: None,
            preview: None,
            live: Default::default(),
            thumbnails: Default::default(),
        };
        home.reload();
        home
    }

    fn reload(&mut self) {
        if let Some(path) = &self.path {
            match pins::read(path) {
                Ok(pins) => {
                    self.pins = pins;
                    self.error = None;
                }
                Err(error) => self.error = Some(format!("Could not load Home pins. {error:#}")),
            }
        }
    }

    pub(super) fn leave(&mut self) {
        self.visible = false;
        self.live = Default::default();
        self.options = None;
        self.preview = None;
        self.thumbnails.clear();
    }

    pub(super) fn document(&self) -> Option<Arc<HtmlDocument>> {
        if let Some(document) = self.live.document() {
            return Some(document);
        }
        match self.preview.as_ref()?.result.as_ref()? {
            Ok(Preview::Html(document, _)) => Some(document.clone()),
            _ => None,
        }
    }

    fn edit(&mut self, edit: impl FnOnce(&mut Vec<Pin>) -> Result<()>) -> bool {
        let result = self
            .path
            .as_deref()
            .context("No local settings directory is available")
            .and_then(|path| pins::edit(path, edit));
        match result {
            Ok(pins) => {
                self.thumbnails.retain(|id, _| {
                    self.pins.iter().find(|p| p.id == *id).is_some_and(|old| {
                        pins.iter().any(|p| p.id == *id && p.source == old.source)
                    })
                });
                self.pins = pins;
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(format!("Could not save Home pins. {error:#}"));
                false
            }
        }
    }
}

impl Servers {
    pub(super) fn show_home(&mut self, cx: &mut Context<Self>) {
        self.enter_home(None, cx);
    }

    fn enter_home(&mut self, preferred: Option<Uuid>, cx: &mut Context<Self>) {
        self.history = None;
        self.home.reload();
        self.home.reload_dashboard_pins(&self.active.url);
        self.home.thumbnails.clear();
        self.home.visible = true;
        self.watch_live(cx);
        self.mcp = None;
        self.connections = None;
        self.form = None;
        self.save = None;
        if let Some(id) = preferred {
            self.load_home_preview(id, cx);
        }
        cx.notify();
    }

    fn pin_origin(&self) -> Option<Origin> {
        let chat = self.chat?;
        let title = self
            .chats
            .iter()
            .find(|saved| saved.chat_id == chat)
            .and_then(|saved| saved.title.as_deref())
            .unwrap_or("Chat");
        Some(Origin {
            server: self.active.url.clone(),
            chat,
            label: format!("{title} · {}", self.active.name),
        })
    }

    pub(super) fn pin_artifact_button(
        &self,
        file: &ArtifactRevision,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(origin) = self.pin_origin() else {
            return div();
        };
        let size = if file.filename.ends_with(".wakefold.zip") {
            Size::Large
        } else {
            Size::Medium
        };
        self.pin_button(
            format!("pin-artifact-{}-{}", file.artifact_id, file.revision),
            file.title.clone(),
            Source::Artifact {
                origin,
                artifact: file.artifact_id,
                filename: file.filename.clone(),
                revision: None,
            },
            size,
            cx,
        )
    }

    pub(super) fn pin_draft_button(&self, draft: &DashboardDraft, cx: &mut Context<Self>) -> Div {
        let Some(origin) = self.pin_origin() else {
            return div();
        };
        self.pin_button(
            format!("pin-draft-{}-{}", draft.agent_id, draft.dashboard_id),
            draft.title.clone(),
            Source::Draft {
                origin,
                agent: draft.agent_id,
                dashboard: draft.dashboard_id.clone(),
            },
            Size::Large,
            cx,
        )
    }

    fn pin_button(
        &self,
        id: String,
        title: String,
        source: Source,
        size: Size,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let pinned = self
            .home
            .pins
            .iter()
            .find(|pin| pin.source.same_item(&source))
            .map(|pin| pin.id);
        let button = icon_button(
            id,
            if pinned.is_some() {
                Icon::Check
            } else {
                Icon::Pin
            },
            if pinned.is_some() {
                "View pin on Home"
            } else {
                "Pin to Home"
            },
            colors,
        )
        .hover(move |style| style.bg(rgb(colors.tint)))
        .on_click(cx.listener(move |s, _, _, cx| {
            if let Some(pin) = pinned {
                s.enter_home(Some(pin), cx);
            } else {
                s.add_home_pins(
                    vec![Pin {
                        id: Uuid::new_v4(),
                        title: title.clone(),
                        size,
                        source: source.clone(),
                    }],
                    cx,
                );
            }
        }));
        div().flex_none().child(button)
    }

    fn add_home_pins(&mut self, additions: Vec<Pin>, cx: &mut Context<Self>) {
        self.home.edit(move |pins| {
            for pin in additions {
                if !pins.iter().any(|saved| saved.source.same_item(&pin.source)) {
                    pins.push(pin);
                }
            }
            Ok(())
        });
        cx.notify();
    }

    pub(super) fn choose_home_files(&mut self, replace: Option<Uuid>, cx: &mut Context<Self>) {
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: replace.is_none(),
            prompt: Some(
                if replace.is_some() {
                    "Locate file"
                } else {
                    "Pin files to Home"
                }
                .into(),
            ),
        });
        cx.spawn(async move |view, cx| {
            let selected = dialog
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = view.update(cx, |s, cx| match selected {
                Ok(Some(paths)) => {
                    if let Some(id) = replace {
                        if let Some(path) = paths.into_iter().next() {
                            s.relocate_pin(id, path, cx);
                        }
                    } else {
                        s.pin_local_files(paths, cx);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    s.home.error = Some(format!("Could not choose a file. {error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn pin_local_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let files: Vec<_> = paths
            .into_iter()
            .filter(|path| path.is_file())
            .map(Pin::file)
            .collect();
        if files.is_empty() {
            self.home.error = Some("Choose a file to pin.".into());
            cx.notify();
        } else {
            self.add_home_pins(files, cx);
        }
    }

    fn relocate_pin(&mut self, id: Uuid, path: PathBuf, cx: &mut Context<Self>) {
        let replacement = Pin::file(path);
        if self.home.edit(move |pins| {
            anyhow::ensure!(
                !pins
                    .iter()
                    .any(|pin| pin.id != id && pin.source.same_item(&replacement.source)),
                "That file already has a pin"
            );
            if let Some(pin) = pins.iter_mut().find(|pin| pin.id == id) {
                pin.title = replacement.title;
                pin.source = replacement.source;
            }
            Ok(())
        }) && self
            .home
            .preview
            .as_ref()
            .is_some_and(|preview| preview.pin == id)
        {
            self.load_home_preview(id, cx);
        }
        cx.notify();
    }

    fn profile_for_pin(&self, server: &str) -> Option<Profile> {
        if server == LOCAL {
            Some(Profile::local())
        } else {
            self.profiles
                .servers
                .iter()
                .find(|profile| profile.url == server)
                .cloned()
        }
    }

    async fn pin_client(
        connected: Option<Daemon>,
        profile: Option<Profile>,
        cx: &AsyncApp,
    ) -> Result<Daemon> {
        if let Some(client) = connected {
            return Ok(client);
        }
        let profile = profile.context("Add the source server to open this pin")?;
        let token = if profile.url == LOCAL {
            None
        } else {
            let (_, token) = cx
                .update(|app| app.read_credentials(&profile.credential_key()))
                .await?
                .context("Add the source server again to save its access token")?;
            Some(String::from_utf8(token)?)
        };
        Self::client(&profile, token.as_deref())
    }

    fn open_pin_chat(&mut self, origin: &Origin, cx: &mut Context<Self>) {
        if self.active.url != origin.server {
            let Some(profile) = self.profile_for_pin(&origin.server) else {
                self.home.error = Some("Add the source server to open this chat.".into());
                cx.notify();
                return;
            };
            self.connect(profile, cx);
        }
        self.select_chat(origin.chat, cx);
    }

    fn load_home_preview(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(pin) = self.home.pins.iter().find(|pin| pin.id == id) else {
            return;
        };
        self.home.live.close();
        let source = pin.source.clone();
        let server = source.origin().map(|origin| origin.server.as_str());
        let profile = server.and_then(|server| self.profile_for_pin(server));
        let connected = self
            .client
            .clone()
            .filter(|_| server == Some(self.active.url.as_str()));
        let runtime = self.runtime.handle().clone();
        let previews = self.app_previews.clone();
        let request = Uuid::new_v4();
        let task = cx.spawn(async move |view, cx| {
            let fetch = async {
                if let Source::File { path } = source {
                    return runtime
                        .spawn(async move { Ok((preview::local(path).await?, None)) })
                        .await?;
                }
                let client = Self::pin_client(connected, profile, cx).await?;
                runtime
                    .spawn(preview::remote(client, source, previews))
                    .await?
            }
            .await;
            let _ = view.update(cx, |s, cx| {
                let Some(active) = s
                    .home
                    .preview
                    .as_mut()
                    .filter(|active| active.request == request)
                else {
                    return;
                };
                active.task = None;
                active.result = Some(match fetch {
                    Ok((body, published)) => {
                        active.published = published;
                        Ok(match body {
                            preview::Body::Ready(body) => body,
                            preview::Body::Pdf(directory, path) => Preview::Pdf(cx.new(|cx| {
                                PdfReader::open(directory, path, String::new(), None, cx)
                            })),
                        })
                    }
                    Err(error) => Err(format!("{error:#}")),
                });
                cx.notify();
            });
        });
        self.home.preview = Some(OpenPreview {
            pin: id,
            request,
            task: Some(task),
            result: None,
            published: None,
        });
        cx.notify();
    }

    fn download_home_pin(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(file) = self
            .home
            .preview
            .as_ref()
            .filter(|active| active.pin == id)
            .and_then(|active| active.published.as_ref())
            .map(|published| published.current.clone())
        else {
            return;
        };
        let Some(origin) = self
            .home
            .pins
            .iter()
            .find(|pin| pin.id == id)
            .and_then(|pin| pin.source.origin())
        else {
            return;
        };
        let chat = origin.chat;
        let profile = self.profile_for_pin(&origin.server);
        let connected = self
            .client
            .clone()
            .filter(|_| self.active.url == origin.server);
        let directory = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
        let suggested = file.filename.replace(['/', '\\', ':'], "_");
        let dialog = cx.prompt_for_new_path(&directory, Some(&suggested));
        let runtime = self.runtime.handle().clone();
        cx.spawn(async move |view, cx| {
            let result = async {
                let Some(path) = dialog.await?? else {
                    return Ok(());
                };
                let client = Self::pin_client(connected, profile, cx).await?;
                runtime
                    .spawn(async move { client.download_revision(chat, &file, &path).await })
                    .await?
            }
            .await;
            if let Err(error) = result {
                let _ = view.update(cx, |s, cx| {
                    s.home.error = Some(format!("Could not download the artifact. {error:#}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn set_pin_revision(&mut self, id: Uuid, selected: Option<u64>, cx: &mut Context<Self>) {
        if self.home.edit(|pins| {
            if let Some(Pin {
                source: Source::Artifact { revision, .. },
                ..
            }) = pins.iter_mut().find(|pin| pin.id == id)
            {
                *revision = selected;
            }
            Ok(())
        }) {
            self.home.options = None;
            self.load_home_preview(id, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        ExternalPaths, FileDropEvent, MouseButton, TestAppContext, VisualTestContext, size,
    };

    #[gpui::test]
    fn pins_from_workspace_can_be_reordered_resized_and_reopened(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|app| app.set_reduce_motion(true));
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut servers = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("servers.json")),
                cx,
            );
            servers.load = None;
            servers.select_chat(Uuid::new_v4(), cx);
            servers.artifacts.revisions = (1..=2)
                .map(|id| ArtifactRevision {
                    artifact_id: id,
                    revision: 1,
                    run_id: 1,
                    title: format!("Report {id}"),
                    filename: format!("report-{id}.txt"),
                    media_type: "text/plain".into(),
                    size_bytes: 0,
                })
                .collect();
            servers
        });
        cx.simulate_resize(size(px(1320.), px(745.)));
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, id: &str| {
            let bounds = cx.debug_bounds(id.to_owned().leak()).unwrap();
            cx.simulate_click(bounds.center(), Default::default());
            cx.run_until_parked();
        };
        click(cx, "chat-workspace");
        click(cx, "pin-artifact-1-1");
        click(cx, "pin-artifact-2-1");
        let (first, second) = cx.update(|_, app| {
            let pins = &view.read(app).home.pins;
            (pins[0].id, pins[1].id)
        });
        click(cx, "pin-artifact-2-1");
        cx.update(|_, app| {
            let home = &view.read(app).home;
            assert!(home.visible);
            assert_eq!(home.preview.as_ref().unwrap().pin, second);
        });
        assert!(cx.debug_bounds("composer").is_none());
        click(cx, &format!("home-pin-options-{second}"));
        click(cx, &format!("home-size-{second}-Small"));

        let title_center = |cx: &mut VisualTestContext, id| {
            cx.debug_bounds(format!("open-home-pin-{id}").leak())
                .unwrap()
                .center()
        };
        let start = title_center(cx, first);
        let end = title_center(cx, second);
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.run_until_parked();
        let reloaded = Home::new(Some(directory.path()));
        assert_eq!(
            reloaded.pins.iter().map(|pin| pin.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(reloaded.pins[0].size, Size::Small);
        click(cx, &format!("home-pin-options-{second}"));
        click(cx, &format!("unpin-{second}"));
        assert_eq!(Home::new(Some(directory.path())).pins[0].id, first);

        let file = directory.path().join("notes.txt");
        std::fs::write(&file, "Field notes").unwrap();
        let position = cx.debug_bounds("home-content").unwrap().center();
        cx.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths([file.clone()].into_iter().collect()),
        });
        cx.simulate_event(FileDropEvent::Submit { position });
        cx.run_until_parked();
        let reloaded = Home::new(Some(directory.path()));
        assert_eq!(reloaded.pins[1].source, Source::File { path: file });
        assert_eq!(reloaded.pins[1].size, Size::Small);
        let id = reloaded.pins[1].id;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            cx.run_until_parked();
            if cx.update(|_, app| {
                matches!(view.read(app).home.thumbnails.get(&id),
                Some(thumbnail::TilePreview::Text(t)) if t == "Field notes")
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing local file preview"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        click(cx, &format!("preview-home-pin-{id}"));
        cx.update(|_, app| assert_eq!(view.read(app).home.preview.as_ref().unwrap().pin, id));
    }
}
