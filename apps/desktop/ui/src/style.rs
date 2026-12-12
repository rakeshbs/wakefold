use crate::{icons::Icon, theme::Palette};
use gpui::{Div, FontWeight, SharedString, Stateful, div, prelude::*, px, rgb, rgba};

/// The type scale every screen draws from. Message text is `BODY`.
pub(crate) mod text {
    pub(crate) const CAPTION: f32 = 11.;
    pub(crate) const SMALL: f32 = 12.;
    pub(crate) const UI: f32 = 13.;
    pub(crate) const BODY: f32 = 15.;
    pub(crate) const TITLE: f32 = 17.;
    pub(crate) const DISPLAY: f32 = 24.;
}
/// Shared control heights, so rows and buttons line up across panes.
pub(crate) mod height {
    pub(crate) const ICON_BUTTON: f32 = 28.;
    pub(crate) const BUTTON: f32 = 32.;
    pub(crate) const ROW: f32 = 34.;
    pub(crate) const HEADER: f32 = 48.;
}

/// The spacing scale, on a 4 pt grid. Related things sit closer together
/// than unrelated ones: use the small steps inside a group and the large
/// steps between groups.
pub(crate) mod space {
    /// Between rows of one list.
    pub(crate) const HAIRLINE: f32 = 2.;
    pub(crate) const XS: f32 = 4.;
    pub(crate) const SM: f32 = 8.;
    /// Between an icon and its text.
    pub(crate) const ICON_GAP: f32 = 10.;
    pub(crate) const MD: f32 = 12.;
    pub(crate) const LG: f32 = 16.;
    /// Between sections, and the padding around a page.
    pub(crate) const XL: f32 = 24.;
    /// Between chat turns.
    pub(crate) const XXL: f32 = 36.;
}
/// Horizontal padding inside every sidebar row and section label, so their
/// icons and text share one left edge.
pub(crate) const ROW_INSET: f32 = 10.;
/// The widest a page of settings or forms grows, for comfortable reading.
pub(crate) const PAGE_WIDTH: f32 = 720.;

/// A settings or form page: a title, then sections spaced apart, inside the
/// page margin and no wider than [`PAGE_WIDTH`].
pub(crate) fn page(colors: crate::theme::Palette, title: impl Into<SharedString>) -> Div {
    column()
        .w_full()
        .max_w(px(PAGE_WIDTH))
        .p(px(space::XL))
        .gap(px(space::LG))
        .child(heading(colors, title, text::DISPLAY))
}
/// Scroll a [`page`] within the space below the header.
pub(crate) fn page_scroll(id: &'static str, page: Div) -> impl IntoElement {
    use gpui::component::scroll::ScrollableElement;
    column()
        .id(id)
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scrollbar()
        .child(page)
}

pub(crate) fn column() -> Div {
    div().flex().flex_col()
}
pub(crate) fn row() -> Div {
    div().flex().items_center()
}

/// The inspector shares the live row's portrait, name and status alignment.
pub(crate) fn agent_header(
    colors: Palette,
    portrait: impl IntoElement,
    name: impl Into<SharedString>,
    status: Div,
) -> Div {
    row()
        .w_full()
        .min_w_0()
        .gap_3()
        .pb_4()
        .border_b_1()
        .border_color(rgb(colors.border))
        .child(portrait)
        .child(
            chat_heading("agent-name", colors, name, text::TITLE)
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(status)
}

/// A finished assignment takes one line in the activity log.
pub(crate) fn agent_link(
    id: String,
    colors: Palette,
    name: &str,
    task: &str,
    outcome: &str,
    icon: Icon,
    ink: u32,
) -> Stateful<Div> {
    hit(id)
        .role(gpui::Role::Button)
        .aria_label(format!("Open {name}, {task}, {outcome}"))
        .w_full()
        .min_w_0()
        .h(px(height::ROW))
        .px_2()
        .gap_2()
        .hover(move |s| s.bg(rgb(colors.tint)))
        .child(icon.draw(14., ink))
        .child(chat_heading("agent-name", colors, name.to_owned(), text::SMALL).flex_none())
        .child(
            chat_label("agent-task", task.to_owned(), text::SMALL, colors.muted)
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(Icon::Right.draw(12., colors.secondary))
}

/// Anchors the message and its avatar to the right edge of the conversation.
pub(crate) fn user_message(content: impl IntoElement, colors: Palette) -> Div {
    row()
        .w_full()
        .min_w_0()
        .items_start()
        .justify_end()
        .gap(px(space::MD))
        .child(
            div()
                .max_w(gpui::relative(0.75))
                .min_w_0()
                .rounded_xl()
                .rounded_tr_sm()
                .px_3()
                .py_2()
                .bg(rgb(colors.conversation_surface))
                .line_height(px(22.))
                .child(content),
        )
        .child(
            row()
                .size(px(32.))
                .flex_none()
                .rounded_full()
                .justify_center()
                .bg(rgb(colors.tint))
                .child(Icon::Person.draw(17., colors.text)),
        )
}

/// Keeps the library scrollbar fixed beside its independently scrolling content.
pub(crate) fn scroll_pane(
    id: &'static str,
    content: impl IntoElement,
    handle: &(impl gpui::component::scroll::ScrollbarHandle + Clone),
) -> Stateful<Div> {
    use gpui::component::scroll::ScrollableElement;
    column()
        .id(id)
        .debug_selector(move || id.into())
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .child(gpui::base::ScrollBounce::new("bounce", handle, content))
        .vertical_scrollbar(handle)
}

/// Keep indentation and trailing spaces when a selection spans plain text and Markdown.
/// GPUI's default copy handlers trim both ends of the selection.
pub(crate) fn copy_selection(
    _: &gpui::base::input::Copy,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let text = gpui::base::TextSelection::selected_text(window, cx);
    if !text.is_empty() {
        // Markdown blocks contribute one layout newline.
        let text = text.strip_suffix('\n').unwrap_or(&text);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
        cx.stop_propagation();
    }
}

/// Plain text and Markdown must both use TextView to participate in the
/// same document order. Escape all markup, including tool and agent output.
pub(crate) fn chat_label(
    id: impl Into<gpui::ElementId>,
    s: impl Into<SharedString>,
    sz: f32,
    c: u32,
) -> Div {
    chat_text(id, s.into(), sz, c, None)
}

pub(crate) fn chat_code(id: impl Into<gpui::ElementId>, text: String, c: u32) -> Div {
    chat_text(id, text.into(), text::SMALL, c, Some("monospace"))
}

fn chat_text(
    id: impl Into<gpui::ElementId>,
    text: SharedString,
    sz: f32,
    c: u32,
    font: Option<&'static str>,
) -> Div {
    use gpui::base::text::{TextView, TextViewStyle};
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut style = TextViewStyle::default().with_foreground(rgb(c).into());
    // The normal paragraph renderer collapses white space. Reset the default
    // code block chrome when exact line breaks and indentation matter.
    let html = if font.is_some()
        || text.contains(['\n', '\t'])
        || text.contains("  ")
        || text.trim() != text.as_ref()
    {
        style = style
            .with_code_background(gpui::transparent_black())
            .with_code_block(
                gpui::StyleRefinement::default()
                    .p_0()
                    .border_0()
                    .font_family(font.unwrap_or(".SystemUIFont"))
                    .text_size(px(sz))
                    .line_height(gpui::relative(1.4)),
            );
        format!("<pre><code>{escaped}</code>\n</pre>")
    } else {
        format!("<p>{escaped}</p>")
    };
    let view = TextView::html(id, html)
        .style(style)
        .text_size(px(sz))
        .selectable(true)
        .scrollable(false);
    div().capture_action(copy_selection).child(view)
}

pub(crate) fn chat_heading(
    id: impl Into<gpui::ElementId>,
    colors: Palette,
    s: impl Into<SharedString>,
    sz: f32,
) -> Div {
    chat_label(id, s, sz, colors.text).font_weight(FontWeight::SEMIBOLD)
}

/// GPUI fires a click even when a drag starts and ends within the same control.
pub(crate) fn unless_selecting(
    click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) {
    move |event, window, cx| {
        if matches!(event, gpui::ClickEvent::Mouse(_))
            && gpui::base::TextSelection::has_selection(window, cx)
            && !gpui::base::TextSelection::selected_text(window, cx).is_empty()
        {
            return;
        }
        click(event, window, cx);
    }
}

pub(crate) fn label(s: impl Into<SharedString>, sz: f32, c: u32) -> Div {
    div().text_size(px(sz)).text_color(rgb(c)).child(s.into())
}
pub(crate) fn heading(colors: crate::theme::Palette, s: impl Into<SharedString>, sz: f32) -> Div {
    label(s, sz, colors.text).font_weight(FontWeight::SEMIBOLD)
}
pub(crate) fn dot(c: u32) -> Div {
    div().size(px(6.)).rounded_full().flex_none().bg(rgb(c))
}
pub(crate) fn hit(id: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    row()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .cursor_pointer()
        .rounded_md()
}

pub(crate) fn tab_strip(id: &'static str) -> Stateful<Div> {
    row()
        .id(id)
        .flex_1()
        .h(px(height::HEADER))
        .items_end()
        .min_w_0()
        .overflow_x_scroll()
        .gap(px(7.))
        .px(px(space::MD))
}

pub(crate) fn tab_rail(strip: Stateful<Div>, colors: Palette) -> Div {
    row()
        .relative()
        .min_w_0()
        .flex_none()
        .bg(rgb(colors.background))
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(1.))
                .bg(rgb(colors.border)),
        )
        .child(strip)
}

pub(crate) fn raised_tab(selected: bool, colors: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .h(px(36.))
        .rounded_t_lg()
        .bg(rgb(if selected {
            colors.surface
        } else {
            colors.tint
        }))
        .border_1()
        .border_color(rgb(colors.border))
        .when(selected, |tab| {
            tab.border_b_0().child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(5.))
                    .right(px(5.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(rgb(colors.accent)),
            )
        })
}

pub(crate) fn tab_button(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    icon: Icon,
    selected: bool,
    colors: Palette,
) -> Stateful<Div> {
    let title = title.into();
    hit(id)
        .h_full()
        .pl_2()
        .gap(px(7.))
        .max_w(px(166.))
        .child(workspace_icon(icon, 20., 13., colors))
        .child(
            label(
                title.clone(),
                text::SMALL,
                if selected { colors.text } else { colors.muted },
            )
            .min_w_0()
            .when(selected, |label| label.font_weight(FontWeight::SEMIBOLD))
            .truncate(),
        )
        .tooltip(move |window, cx| {
            gpui::component::tooltip::Tooltip::new(title.clone()).build(window, cx)
        })
}

pub(crate) fn workspace_icon(icon: Icon, size: f32, glyph: f32, colors: Palette) -> Div {
    let ink = match icon {
        Icon::Pdf => colors.icon_coral,
        Icon::Dashboard => colors.icon_blue,
        Icon::Spreadsheet | Icon::Chat => colors.accent,
        _ => colors.artifact,
    };
    tinted_icon(icon, size, glyph, ink)
}

/// Keeps icons aligned across the sidebar's expanded rows and collapsed controls.
pub(crate) fn sidebar_icon(icon: Icon, ink: u32) -> Div {
    row()
        .size(px(22.))
        .justify_center()
        .flex_none()
        .child(icon.draw(16., ink))
}

fn tinted_icon(icon: Icon, size: f32, glyph: f32, ink: u32) -> Div {
    row()
        .size(px(size))
        .flex_none()
        .justify_center()
        .rounded_md()
        .bg(rgba((ink << 8) | 0x26))
        .child(icon.draw(glyph, ink))
}

pub(crate) fn action(
    colors: crate::theme::Palette,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    let text = text.into();
    hit(id)
        .role(gpui::Role::Button)
        .aria_label(text.clone())
        .px_3()
        .h(px(height::BUTTON))
        .justify_center()
        .text_size(px(text::SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(rgb(if primary {
            colors.accent
        } else {
            colors.surface
        }))
        .border_1()
        .border_color(rgb(if primary {
            colors.accent
        } else {
            colors.border
        }))
        .text_color(rgb(if primary {
            colors.on_accent
        } else {
            colors.text
        }))
        .hover(move |s| {
            s.bg(rgb(if primary {
                colors.accent_hover
            } else {
                colors.tint
            }))
        })
        .child(text)
}
/// A sidebar row. Wrap it in [`crate::motion::glowing`] with [`nav_glow`]
/// so it lights up under the pointer.
pub(crate) fn nav(
    colors: crate::theme::Palette,
    id: &'static str,
    icon: Icon,
    text: &'static str,
    selected: bool,
) -> Stateful<Div> {
    hit(id)
        .role(gpui::Role::Button)
        .aria_label(text)
        .gap(px(space::ICON_GAP))
        .h(px(height::ROW))
        .flex_none()
        .px(px(ROW_INSET))
        .bg(rgb(if selected {
            colors.tint
        } else {
            colors.sidebar
        }))
        .border_l_2()
        .border_color(if selected {
            rgb(colors.accent)
        } else {
            rgba(0)
        })
        .child(sidebar_icon(
            icon,
            if selected {
                colors.accent
            } else {
                colors.muted
            },
        ))
        .child(label(text, text::UI, colors.text))
}
pub(crate) fn tile(icon: Icon, tint: u32, ink: u32) -> Div {
    row()
        .size(px(31.))
        .justify_center()
        .rounded_md()
        .bg(rgb(tint))
        .flex_none()
        .child(icon.draw(17., ink))
}

/// The glow for a [`nav`] row.
pub(crate) fn nav_glow(colors: crate::theme::Palette, selected: bool) -> crate::motion::Glow {
    crate::motion::Glow::new(
        if selected {
            colors.tint
        } else {
            colors.sidebar
        },
        colors.tint,
    )
}

/// A square icon control. Wrap it in [`crate::motion::glowing`] with
/// `Glow::clear(colors.tint)` so it lights up under the pointer.
pub(crate) fn icon_button(
    id: impl Into<SharedString>,
    icon: Icon,
    title: &'static str,
    colors: crate::theme::Palette,
) -> Stateful<Div> {
    icon_button_content(id, icon.draw(16., colors.text), title)
}

pub(crate) fn icon_button_content(
    id: impl Into<SharedString>,
    icon: impl IntoElement,
    title: &'static str,
) -> Stateful<Div> {
    hit(id)
        .role(gpui::Role::Button)
        .aria_label(title)
        .size(px(height::ICON_BUTTON))
        .flex_none()
        .justify_center()
        .child(icon)
        .tooltip(move |w, cx| gpui::component::tooltip::Tooltip::new(title).build(w, cx))
}

pub(crate) fn search_field(
    input: &gpui::Entity<crate::input::TextInput>,
    clear_id: &'static str,
    colors: Palette,
    cx: &gpui::App,
) -> Div {
    use gpui::{EntityInputHandler, Focusable};
    row()
        .w_full()
        .min_w_0()
        .gap_2()
        .px_3()
        .py_1()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.surface))
        .child(Icon::Search.draw(16., colors.secondary))
        .child(div().flex_1().min_w_0().child(input.clone()))
        .when(!input.read(cx).text().is_empty(), |field| {
            let input = input.clone();
            field.child(
                icon_button(clear_id, Icon::Close, "Clear search", colors).on_click(
                    move |_, window, cx| {
                        input.update(cx, |field, cx| {
                            let length = field.text().encode_utf16().count();
                            field.replace_text_in_range(Some(0..length), "", window, cx);
                            field.focus_handle(cx).focus(window, cx);
                        })
                    },
                ),
            )
        })
}
