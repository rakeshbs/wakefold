use super::{pins::Tile, *};
use crate::{servers::artifacts::artifact_tab_icon, theme::Palette};
use gpui::{Empty, ExternalPaths, ObjectFit, SharedString, Stateful, img};

#[derive(Clone)]
struct DraggedPin(Uuid);

impl Servers {
    pub(in crate::servers) fn home_content(&mut self, width: f32, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        self.load_thumbnails(cx);
        let width = (width - space::XL * 2. - space::SM).max(1.);
        let (tiles, height) = pins::layout(
            width,
            self.home.pins.iter().map(|pin| {
                let open = self
                    .home
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.pin == pin.id);
                let size = if open && pin.size == Size::Small {
                    Size::Large
                } else {
                    pin.size
                };
                let options_height =
                    if self.home.options == Some(pin.id) {
                        if self.home.preview.as_ref().is_some_and(|active| {
                            active.pin == pin.id && active.published.is_some()
                        }) {
                            152.
                        } else {
                            100.
                        }
                    } else {
                        0.
                    };
                let extra = if size == Size::Small && thumbnail::supported(&pin.source) {
                    78.
                } else {
                    0.
                };
                (size, options_height + extra)
            }),
        );
        let mut grid = div().relative().flex_none().w(px(width)).h(px(height));
        for (index, (pin, tile)) in self.home.pins.iter().zip(tiles).enumerate() {
            grid = grid.child(self.home_tile(index, pin, tile, cx));
        }
        let mut recent = column().gap_2();
        if !self.chats.is_empty() {
            let mut list = column()
                .rounded_lg()
                .bg(rgb(colors.surface))
                .border_1()
                .border_color(rgb(colors.border));
            // Snapshot order is recency order. Keep it within each priority group.
            let mut chats: Vec<_> = self.chats.iter().collect();
            chats.sort_by_key(|c| c.group());
            for chat in chats.into_iter().take(4) {
                list = list.child(
                    row()
                        .min_w_0()
                        .child(self.saved_chat_row(chat, "resume", colors, cx)),
                );
            }
            recent = recent
                .child(heading(colors, "Continue working", text::TITLE))
                .child(list);
        } else {
            recent = recent.child(
                action(colors, "home-start-chat", "Start a new chat", true)
                    .self_start()
                    .on_click(cx.listener(|s, _, w, cx| s.new_chat(w, cx))),
            );
        }
        let page = column()
            .w_full()
            .p(px(space::XL))
            .gap(px(space::LG))
            .children(self.live_section(cx))
            .child(recent)
            .child(heading(colors, "Pinned files", text::TITLE).mt_2())
            .when_some(self.home.error.clone(), |page, error| {
                page.child(label(error, text::SMALL, colors.warning))
            })
            .when(self.home.pins.is_empty(), |page| {
                page.child(
                    column()
                        .gap_2()
                        .p_6()
                        .rounded_xl()
                        .border_1()
                        .border_color(rgb(colors.border))
                        .child(heading(colors, "Pin your first file", text::BODY))
                        .child(label(
                            "Drop files here or pin an artifact from Workspace.",
                            text::UI,
                            colors.muted,
                        )),
                )
            })
            .child(grid);
        column().flex_1().min_h_0().child(
            column()
                .id("home-content")
                .debug_selector(|| "home-content".into())
                .min_h_0()
                .flex_1()
                .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| {
                    s.pin_local_files(paths.paths().to_vec(), cx)
                }))
                .child(page_scroll("home-scroll", page)),
        )
    }

    fn home_tile(
        &self,
        index: usize,
        pin: &Pin,
        tile: Tile,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let colors = crate::theme::palette(cx);
        let id = pin.id;
        let active = self
            .home
            .preview
            .as_ref()
            .filter(|preview| preview.pin == id);
        let options = self.home.options == Some(id);
        let (icon, metadata) = pin.display(active);
        let local_path = match &pin.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        };
        let title = row()
            .gap_2()
            .min_w_0()
            .child(
                hit(format!("open-home-pin-{id}"))
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(workspace_icon(icon, 32., 17., colors))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(heading(colors, pin.title.clone(), text::BODY).truncate())
                            .child(label(metadata, text::SMALL, colors.muted).truncate()),
                    )
                    .on_drag(DraggedPin(id), |_, _, _, cx| cx.new(|_| Empty))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(path) = &local_path {
                            if path.is_file() {
                                cx.open_with_system(path);
                            } else {
                                s.home.options = Some(id);
                                s.home.error = Some(
                                    "This file has moved. Use Locate file to update its pin."
                                        .into(),
                                );
                                cx.notify();
                            }
                        } else if !s
                            .home
                            .preview
                            .as_ref()
                            .is_some_and(|preview| preview.pin == id)
                        {
                            s.load_home_preview(id, cx);
                        }
                    })),
            )
            .when(active.is_some(), |row| {
                row.child(
                    icon_button(
                        format!("close-home-preview-{id}"),
                        Icon::Close,
                        "Close preview",
                        colors,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.home.preview = None;
                        cx.notify();
                    })),
                )
            })
            .child(
                icon_button(
                    format!("home-pin-options-{id}"),
                    Icon::More,
                    "Pin options",
                    colors,
                )
                .hover(move |style| style.bg(rgb(colors.tint)))
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.home.options = (s.home.options != Some(id)).then_some(id);
                    cx.notify();
                })),
            );
        let mut card = column()
            .id(SharedString::from(format!("home-pin-{id}")))
            .absolute()
            .left(px(tile.x))
            .top(px(tile.y))
            .w(px(tile.width))
            .h(px(tile.height))
            .p_3()
            .gap_2()
            .overflow_hidden()
            .rounded_xl()
            .bg(rgb(colors.surface))
            .border_1()
            .border_color(rgb(if active.is_some() {
                colors.artifact_border
            } else {
                colors.border
            }))
            .drag_over::<DraggedPin>(move |style, _, _, _| style.border_color(rgb(colors.artifact)))
            .on_drop(cx.listener(move |s, drag: &DraggedPin, _, cx| {
                if drag.0 != id {
                    s.home.edit(|pins| {
                        pins::reorder(pins, drag.0, id);
                        Ok(())
                    });
                    cx.notify();
                }
            }))
            .child(title);
        if options {
            card = card.child(self.pin_options(index, pin, active, cx));
        }
        if let Some(active) = active {
            card = card.child(self.home_preview(active, cx));
        } else if pin.size != Size::Small || thumbnail::supported(&pin.source) {
            let tile = hit(format!("preview-home-pin-{id}"))
                .min_w_0()
                .min_h_0()
                .flex_1()
                .w_full()
                .overflow_hidden()
                .rounded_md()
                .bg(rgb(colors.background))
                .aria_label(format!("Preview {}", pin.title))
                .hover(move |s| s.bg(rgb(colors.tint)))
                .on_click(cx.listener(move |s, _, _, cx| s.load_home_preview(id, cx)));
            use thumbnail::TilePreview;
            let content = match self.home.thumbnails.get(&id) {
                Some(TilePreview::Text(excerpt)) => tile.items_start().p_2().child(
                    label(excerpt.clone(), text::SMALL, colors.muted)
                        .min_w_0()
                        .w_full(),
                ),
                Some(TilePreview::Image(image)) => tile.justify_center().child(
                    img(image.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
                Some(TilePreview::Loading { .. }) => tile.justify_center().child(label(
                    "Loading preview…",
                    text::SMALL,
                    colors.muted,
                )),
                _ => tile
                    .justify_center()
                    .gap_2()
                    .child(Icon::External.draw(14., colors.accent))
                    .child(label("Open preview", text::SMALL, colors.accent)),
            };
            card = card.child(content);
        }
        card
    }

    fn pin_options(
        &self,
        index: usize,
        pin: &Pin,
        active: Option<&OpenPreview>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let id = pin.id;
        let mut sizes = row().gap_1();
        for size in Size::ALL {
            sizes = sizes.child(
                option(
                    colors,
                    format!("home-size-{id}-{}", size.label()),
                    size.label(),
                    size == pin.size,
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.home.edit(|pins| {
                        if let Some(pin) = pins.iter_mut().find(|pin| pin.id == id) {
                            pin.size = size;
                        }
                        Ok(())
                    }) {
                        s.home.options = None;
                        if size == Size::Small
                            && s.home
                                .preview
                                .as_ref()
                                .is_some_and(|preview| preview.pin == id)
                        {
                            s.home.preview = None;
                        }
                    }
                    cx.notify();
                })),
            );
        }
        let mut order = row().gap_1();
        for (name, target) in [
            ("Move earlier", index.checked_sub(1)),
            ("Move later", Some(index + 1)),
        ] {
            if let Some(target) = target
                .and_then(|index| self.home.pins.get(index))
                .map(|pin| pin.id)
            {
                order = order.child(
                    option(colors, format!("home-order-{target}"), name, false).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.home.edit(|pins| {
                                pins::reorder(pins, id, target);
                                Ok(())
                            });
                            cx.notify();
                        }),
                    ),
                );
            }
        }
        let remove = option(colors, format!("unpin-{id}"), "Unpin", false).on_click(cx.listener(
            move |s, _, _, cx| {
                if s.home.edit(|pins| {
                    pins.retain(|pin| pin.id != id);
                    Ok(())
                }) {
                    s.home.options = None;
                    if s.home
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.pin == id)
                    {
                        s.home.preview = None;
                    }
                }
                cx.notify();
            },
        ));
        let mut links = row().gap_1().flex_wrap().child(remove);
        if let Some(origin) = pin.source.origin().cloned() {
            links = links.child(
                option(colors, format!("home-source-{id}"), "Source chat", false)
                    .on_click(cx.listener(move |s, _, _, cx| s.open_pin_chat(&origin, cx))),
            );
        } else {
            links = links.child(
                option(
                    colors,
                    format!("locate-home-file-{id}"),
                    "Locate file",
                    false,
                )
                .on_click(cx.listener(move |s, _, _, cx| s.choose_home_files(Some(id), cx))),
            );
        }
        if active.is_some_and(|preview| preview.result.is_some()) {
            order = order.child(
                option(colors, format!("refresh-home-pin-{id}"), "Refresh", false)
                    .on_click(cx.listener(move |s, _, _, cx| s.load_home_preview(id, cx))),
            );
            order = order.flex_wrap();
        }
        let mut menu = column()
            .flex_none()
            .gap_1()
            .child(sizes)
            .child(links)
            .child(order);
        if let Some(published) = active.and_then(|preview| preview.published.as_ref())
            && let Source::Artifact { revision, .. } = &pin.source
        {
            let revision = *revision;
            let mut versions = row().gap_1().flex_wrap().child(
                option(
                    colors,
                    format!("home-revision-{id}-latest"),
                    "Latest published",
                    revision.is_none(),
                )
                .on_click(cx.listener(move |s, _, _, cx| s.set_pin_revision(id, None, cx))),
            );
            for number in published.revisions.iter().copied() {
                versions = versions.child(
                    option(
                        colors,
                        format!("home-revision-{id}-{number}"),
                        format!("r{number}"),
                        revision == Some(number),
                    )
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.set_pin_revision(id, Some(number), cx)),
                    ),
                );
            }
            menu = menu.child(
                column()
                    .id(format!("home-revisions-{id}"))
                    .max_h(px(54.))
                    .overflow_y_scrollbar()
                    .child(versions),
            );
        }
        menu
    }

    fn home_preview(&self, active: &OpenPreview, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let id = active.pin;
        let preview = match active.result.as_ref() {
            None => label("Loading preview…", text::UI, colors.muted).p_3(),
            Some(Err(error)) => column()
                .gap_2()
                .p_3()
                .child(label(error.clone(), text::SMALL, colors.warning))
                .child(
                    action(colors, format!("retry-home-pin-{id}"), "Retry", false)
                        .self_start()
                        .on_click(cx.listener(move |s, _, _, cx| s.load_home_preview(id, cx))),
                ),
            Some(Ok(Preview::Html(document, _))) => {
                let document = document.clone();
                if self.html.can_review() {
                    self.html.element(cx)
                } else {
                    row().p_3().child(
                        action(
                            colors,
                            format!("browser-home-pin-{id}"),
                            "Open in browser",
                            false,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.open_html_in_browser(document.clone(), cx)
                        })),
                    )
                }
            }
            Some(Ok(Preview::Pdf(reader))) => column().flex_1().min_h_0().child(reader.clone()),
            Some(Ok(Preview::Image(image, _))) => row().flex_1().justify_center().min_h_0().child(
                img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            Some(Ok(Preview::Notice(message))) => {
                label(message.clone(), text::SMALL, colors.muted).p_3()
            }
            Some(Ok(Preview::Text { text, .. })) => column().flex_1().min_h_0().child(
                column()
                    .id(format!("home-preview-text-{id}"))
                    .overflow_y_scrollbar()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .child(label(text.clone(), text::SMALL, colors.text)),
            ),
        };
        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .rounded_lg()
            .bg(rgb(colors.background))
            .when(active.published.is_some(), |view| {
                view.child(
                    row().flex_none().justify_end().p_1().child(
                        option(colors, format!("download-home-pin-{id}"), "Download", false)
                            .on_click(cx.listener(move |s, _, _, cx| s.download_home_pin(id, cx))),
                    ),
                )
            })
            .child(preview)
    }
}

fn option(
    colors: Palette,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    hit(id)
        .px_2()
        .h(px(23.))
        .flex_none()
        .bg(rgb(if selected {
            colors.conversation_surface
        } else {
            colors.background
        }))
        .hover(move |style| style.bg(rgb(colors.tint)))
        .child(label(
            text,
            text::CAPTION,
            if selected { colors.accent } else { colors.text },
        ))
}

impl Pin {
    fn display(&self, active: Option<&OpenPreview>) -> (Icon, String) {
        match &self.source {
            Source::File { path } => {
                let location = path.parent().and_then(Path::file_name).map_or_else(
                    || "This computer".into(),
                    |name| name.to_string_lossy().into_owned(),
                );
                let icon = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map_or(Icon::File, artifact_tab_icon);
                (icon, format!("Local file · {location}"))
            }
            Source::Artifact {
                origin,
                filename,
                revision,
                ..
            } => {
                let resolved =
                    revision.or_else(|| active?.published.as_ref().map(|p| p.current.revision));
                let version = resolved.map_or_else(
                    || "Latest published".into(),
                    |rev| {
                        if revision.is_some() {
                            format!("Pinned r{rev}")
                        } else {
                            format!("Latest r{rev}")
                        }
                    },
                );
                (
                    artifact_tab_icon(filename),
                    format!("{version} · {}", origin.label),
                )
            }
            Source::Draft { origin, .. } => (
                Icon::Dashboard,
                format!("Dashboard draft · {}", origin.label),
            ),
        }
    }
}
