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
        .gap(px(space::ICON_GAP))
        .h(px(height::ROW))
        .flex_none()
        .px(px(ROW_INSET))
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

/// A muted label that heads a group of sidebar rows, with room for one
/// trailing control.
pub(crate) fn section(title: &'static str, colors: crate::theme::Palette) -> Div {
    row()
        .h(px(height::ICON_BUTTON))
        .flex_none()
        .mt(px(space::XL - space::XS))
        .mb(px(space::XS))
        .pl(px(ROW_INSET))
        .justify_between()
        .child(label(title, text::SMALL, colors.muted).font_weight(FontWeight::MEDIUM))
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
