// Adapted from Zed GPUI 0.2.2 examples/input.rs, Apache-2.0.
mod multiline;
use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill,
    point, prelude::*, px, relative, rgb, rgba, size,
};
use unicode_segmentation::*;

actions!(
    text_input,
    [
        Newline,
        MoveUp,
        MoveDown,
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
    ]
);

/// An embedded WebKit view can hold keyboard input even while GPUI still
/// considers the text field focused. Reconcile both on an explicit focus
/// request, never on every paint (which would interrupt typing in the card).
pub(crate) fn focus(input: &impl Focusable, window: &mut Window, cx: &mut App) {
    let handle = input.focus_handle(cx);
    window.focus(&handle, cx);

    #[cfg(target_os = "macos")]
    if handle.is_focused(window) {
        use objc2_app_kit::{NSResponder, NSView};
        use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(raw) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = raw.as_raw() else {
            return;
        };
        // SAFETY: The borrowed window handle keeps GPUI's NSView alive.
        // GPUI dispatches input and focus requests on the AppKit main thread.
        let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        let responder: &NSResponder = view;
        if let Some(native) = view.window()
            && native.firstResponder().as_deref() != Some(responder)
        {
            native.makeFirstResponder(Some(responder));
        }
    }
}

pub struct TextInput {
    multiline: Option<multiline::Multiline>,
    masked: bool,
    focus_handle: FocusHandle,
    content: SharedString,
    pub(crate) edit_revision: u64,
    scroll_x: Pixels,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
}

impl TextInput {
    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        focus(self, window, cx);
        self.is_selecting = true;

        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let text = if self.multiline.is_some() || self.masked {
                text
            } else {
                text.replace('\n', " ")
            };
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.copy(&Copy, window, cx);
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.multiline {
            m.reveal_caret = true;
        }
        self.selected_range = offset..offset;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        if let Some(layout) = self.multiline.as_ref().and_then(|m| m.layout.as_ref()) {
            return layout
                .index_for_position(position)
                .unwrap_or_else(|nearest| nearest)
                .min(self.content.len());
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        self.content_index(line.closest_index_for_x(position.x - bounds.left() + self.scroll_x))
    }

    fn display_content(&self) -> SharedString {
        if self.masked {
            "•".repeat(self.content.chars().count()).into()
        } else {
            self.content.clone()
        }
    }

    fn display_index(&self, content_index: usize) -> usize {
        if self.masked {
            self.content[..content_index].chars().count() * '•'.len_utf8()
        } else {
            content_index
        }
    }

    fn content_index(&self, display_index: usize) -> usize {
        if self.masked {
            self.content
                .char_indices()
                .nth(display_index / '•'.len_utf8())
                .map_or(self.content.len(), |(index, _)| index)
        } else {
            display_index
        }
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    pub fn reset(&mut self) {
        self.content = "".into();
        self.scroll_x = px(0.);
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.last_bounds = None;
        self.is_selecting = false;
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        let value = &self.content[range];
        Some(if self.masked {
            "•".repeat(value.encode_utf16().count())
        } else {
            value.to_owned()
        })
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        if let Some(m) = &mut self.multiline {
            m.reveal_caret = true;
        }
        self.marked_range.take();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.edit_revision = self.edit_revision.wrapping_add(1);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|selection| {
                let base = self.offset_to_utf16(range.start);
                self.range_from_utf16(&(base + selection.start..base + selection.end))
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());

        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        if let Some(layout) = self.multiline.as_ref().and_then(|m| m.layout.as_ref()) {
            let start = layout.position_for_index(range.start)?;
            let end = layout.position_for_index(range.end)?;
            let right = if start.y == end.y {
                end.x.max(start.x + px(1.))
            } else {
                layout.bounds().right()
            };
            return Some(Bounds::from_corners(
                start,
                point(right, start.y + layout.line_height()),
            ));
        }
        let last_layout = self.last_layout.as_ref()?;
        Some(Bounds::from_corners(
            point(
                bounds.left() - self.scroll_x
                    + last_layout.x_for_index(self.display_index(range.start)),
                bounds.top(),
            ),
            point(
                bounds.left() - self.scroll_x
                    + last_layout.x_for_index(self.display_index(range.end)),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.multiline.is_some() {
            return Some(self.offset_to_utf16(self.index_for_mouse_position(point)));
        }
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        if self.content.is_empty() {
            return Some(0);
        }
        if last_layout.text != self.display_content() {
            return None;
        }
        let utf8_index = last_layout.index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(self.content_index(utf8_index)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    scroll_x: Pixels,
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let colors = crate::theme::palette(cx);
        let input = self.input.read(cx);
        let content = input.display_content();
        let selected_range = input.display_index(input.selected_range.start)
            ..input.display_index(input.selected_range.end);
        let cursor = input.display_index(input.cursor_offset());
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), rgb(colors.secondary).into())
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref() {
            let start = input.display_index(marked_range.start);
            let end = input.display_index(marked_range.end);
            vec![
                TextRun {
                    len: start,
                    ..run.clone()
                },
                TextRun {
                    len: end - start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(cursor);
        let visible = (bounds.size.width - px(3.)).max(px(0.));
        let scroll_x = input
            .scroll_x
            .max(cursor_pos - visible)
            .min(cursor_pos)
            .min((line.width - visible).max(px(0.)));
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() - scroll_x + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    rgb(colors.accent),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() - scroll_x + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() - scroll_x + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    rgba(colors.selection),
                )),
                None,
            )
        };
        PrepaintState {
            scroll_x,
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        line.paint(
            bounds.origin - point(prepaint.scroll_x, px(0.)),
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        )
        .unwrap();

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.scroll_x = prepaint.scroll_x;
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        let field = if self.multiline.is_some() {
            self.wrapped(window, cx).into_any_element()
        } else {
            div()
                .h(px(32.))
                .w_full()
                .p(px(4.))
                .bg(rgb(colors.surface))
                .text_color(rgb(colors.text))
                .child(TextElement { input: cx.entity() })
                .into_any_element()
        };
        div()
            .flex()
            .key_context(if self.multiline.is_some() {
                "TextInput Multiline"
            } else {
                "TextInput"
            })
            .on_action(
                cx.listener(|s, _: &Newline, w, cx| s.replace_text_in_range(None, "\n", w, cx)),
            )
            .on_action(cx.listener(|s, _: &MoveUp, _, cx| s.vertical_move(-1., cx)))
            .on_action(cx.listener(|s, _: &MoveDown, _, cx| s.vertical_move(1., cx)))
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .overflow_hidden()
            .line_height(px(24.))
            .text_size(px(crate::style::text::BODY))
            .child(field)
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::multiline("Message Nori…", cx)
    }
    pub(crate) fn multiline(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::with_placeholder(placeholder, cx);
        field.multiline = Some(Default::default());
        field
    }
    pub fn with_placeholder(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            multiline: None,
            masked: false,
            focus_handle: cx.focus_handle(),
            content: "".into(),
            edit_revision: 0,
            scroll_x: px(0.),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
        }
    }
    pub fn prefilled(
        placeholder: impl Into<SharedString>,
        value: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::with_placeholder(placeholder, cx);
        input.selected_range = value.len()..value.len();
        input.content = value.into();
        input
    }

    pub(crate) fn credential(
        placeholder: String,
        default: String,
        multiline: bool,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::prefilled(
            placeholder,
            if masked { String::new() } else { default },
            cx,
        );
        input.masked = masked;
        input.multiline = (multiline && !masked).then(Default::default);
        input
    }
    pub fn append_reference(
        &mut self,
        reference: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = self.content.encode_utf16().count();
        let separator = if self.content.is_empty() { "" } else { "\n" };
        self.replace_text_in_range(
            Some(end..end),
            &format!("{separator}{reference} "),
            window,
            cx,
        );
        focus(self, window, cx);
    }

    /// Where the caret sits in the composer, for Nori's gaze: x from -1 at
    /// the left edge to 1 at the right, and y from 0.65 on the first line to
    /// 1 on the last, since the composer is below Nori.
    pub fn caret_gaze(&self) -> Option<(f32, f32)> {
        let layout = self.multiline.as_ref()?.layout.as_ref()?;
        let caret = layout.position_for_index(self.cursor_offset())?;
        let bounds = layout.bounds();
        let line = f32::from(layout.line_height()).max(1.);
        let width = f32::from(bounds.size.width).max(1.);
        let x = (f32::from(caret.x - bounds.left()) / width).clamp(0., 1.);
        let height = (f32::from(bounds.size.height) - line).max(line);
        let y = (f32::from(caret.y - bounds.top()) / height).clamp(0., 1.);
        Some((x * 2. - 1., 0.65 + y * 0.35))
    }

    pub fn text(&self) -> &str {
        self.content.as_ref()
    }
}
pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("shift-enter", Newline, Some("Multiline")),
        KeyBinding::new("up", MoveUp, Some("Multiline")),
        KeyBinding::new("down", MoveDown, Some("Multiline")),
        KeyBinding::new("backspace", Backspace, Some("TextInput")),
        KeyBinding::new("delete", Delete, Some("TextInput")),
        KeyBinding::new("left", Left, Some("TextInput")),
        KeyBinding::new("right", Right, Some("TextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("TextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("TextInput")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            SelectAll,
            Some("TextInput"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-v"
            } else {
                "ctrl-v"
            },
            Paste,
            Some("TextInput"),
        ),
        KeyBinding::new("ctrl-c", Copy, Some("TextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", Copy, Some("TextInput")),
        // GPUI supplies only Command-C on macOS for the window selection.
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-c", gpui::base::input::Copy, Some("Root")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-x"
            } else {
                "ctrl-x"
            },
            Cut,
            Some("TextInput"),
        ),
        KeyBinding::new("home", Home, Some("TextInput")),
        KeyBinding::new("end", End, Some("TextInput")),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, Some("TextInput")),
    ]);
}

#[cfg(test)]
mod password_tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn credential_mask_preserves_multibyte_selection_offsets(cx: &mut TestAppContext) {
        cx.update(|app| {
            let value = "aé🗝\nb";
            let field =
                app.new(|cx| TextInput::credential(String::new(), value.into(), true, true, cx));
            field.update(app, |field, _| {
                assert!(
                    field.text().is_empty(),
                    "provider metadata never prefills a secret"
                );
                field.content = value.into();
                assert_eq!(field.display_content().as_ref(), "•••••");
                for index in value
                    .char_indices()
                    .map(|(index, _)| index)
                    .chain([value.len()])
                {
                    assert_eq!(field.content_index(field.display_index(index)), index);
                }
                assert_eq!(field.text(), value);
            });
        });
    }
}
