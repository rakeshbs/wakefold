use crate::icons::Icon;
use gpui::{Div, FontWeight, SharedString, Stateful, div, prelude::*, px, rgb};

/// The type scale every screen draws from. Message text is `BODY`.
pub(crate) mod text {
    pub(crate) const CAPTION: f32 = 11.;
    pub(crate) const SMALL: f32 = 12.;
    pub(crate) const UI: f32 = 13.;
    pub(crate) const BODY: f32 = 15.;
    pub(crate) const TITLE: f32 = 17.;
    pub(crate) const DISPLAY: f32 = 20.;
}
/// Shared control heights, so rows and buttons line up across panes.
pub(crate) mod height {
    pub(crate) const ICON_BUTTON: f32 = 28.;
    pub(crate) const BUTTON: f32 = 32.;
    pub(crate) const ROW: f32 = 34.;
    pub(crate) const HEADER: f32 = 48.;
}

pub(crate) fn column() -> Div {
    div().flex().flex_col()
}
pub(crate) fn row() -> Div {
    div().flex().items_center()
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
pub(crate) fn action(
    colors: crate::theme::Palette,
    id: &'static str,
    text: &'static str,
    primary: bool,
) -> Stateful<Div> {
    hit(id)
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
        .gap_3()
        .h(px(height::ROW))
        .px_3()
        .bg(rgb(if selected {
            colors.tint
        } else {
            colors.sidebar
        }))
        .child(icon.draw(16., colors.text))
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
    hit(id)
        .size(px(height::ICON_BUTTON))
        .flex_none()
        .justify_center()
        .child(icon.draw(16., colors.text))
        .tooltip(move |w, cx| gpui::component::tooltip::Tooltip::new(title).build(w, cx))
}
