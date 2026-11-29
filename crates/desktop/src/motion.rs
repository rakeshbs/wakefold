//! Playful motion shared by every screen. GPUI renders the final frame of
//! these springs at once when macOS Reduce Motion is on.
use gpui::{
    AnimationExt, Div, ElementId, IntoElement, MouseButton, SharedString, SpringAnimation,
    SpringConfig, Stateful, div, prelude::*, px,
};
use std::cell::RefCell;

/// Quick and bouncy: presses and toggles.
pub(crate) const SNAPPY: SpringConfig = SpringConfig::new(520., 22., 1.);
/// A lively swing for disclosures and panels.
pub(crate) const SWING: SpringConfig = SpringConfig::new(420., 17., 1.);
/// Big overshoot for things arriving: turns, replies and published files.
pub(crate) const POP: SpringConfig = SpringConfig::new(300., 13., 1.);

thread_local! {
    /// The control under a held mouse button, so it can stay pressed down.
    static PRESSED: RefCell<Option<SharedString>> = const { RefCell::new(None) };
}

/// Rise `rise` pixels into place and fade in with an overshoot. `first`
/// starts the spring from hidden; pass it only the first time the element is
/// ever shown, so content scrolled back into view does not replay.
pub(crate) fn pop_in(
    element: impl IntoElement,
    id: impl Into<ElementId>,
    first: bool,
    rise: f32,
) -> impl IntoElement {
    let spring = SpringAnimation::new(POP).to(1.);
    let spring = if first { spring.from(0.) } else { spring };
    rise_in(element, id, spring, rise)
}

/// Drop disclosed content down into place as it opens. `opening` plays the
/// slide; content that was already open just shows.
pub(crate) fn slide_open(
    element: impl IntoElement,
    id: impl Into<ElementId>,
    opening: bool,
) -> impl IntoElement {
    let spring = SpringAnimation::new(SWING).to(1.);
    let spring = if opening { spring.from(0.) } else { spring };
    rise_in(element, id, spring, -10.)
}

fn rise_in(
    element: impl IntoElement,
    id: impl Into<ElementId>,
    spring: SpringAnimation<f32>,
    rise: f32,
) -> impl IntoElement {
    // Wrapping keeps the element's own layout and styles untouched.
    div()
        .relative()
        .child(element)
        .with_spring(id, spring, move |wrapper, shown: f32| {
            wrapper
                .top(px((1. - shown) * rise))
                .opacity(shown.clamp(0., 1.))
        })
}

/// A disclosure arrow that swings between pointing right and down.
pub(crate) fn chevron(
    open: bool,
    id: impl Into<ElementId>,
    width: f32,
    color: u32,
) -> impl IntoElement {
    div().flex_none().size(px(width)).with_spring(
        id,
        SpringAnimation::new(SWING).to(if open { 1. } else { 0. }),
        move |frame, turn: f32| {
            frame.child(crate::icons::Icon::Right.draw_turned(width, color, turn))
        },
    )
}

/// Sink `depth` pixels while held and spring back with a bounce on release.
pub(crate) fn pressable(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    depth: f32,
) -> impl IntoElement {
    press(div(), control, id.into(), depth)
}

/// [`pressable`] for a control that grows to fill a flex row.
pub(crate) fn pressable_fill(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    depth: f32,
) -> impl IntoElement {
    press(div().flex().flex_1().min_w_0(), control, id.into(), depth)
}

fn press(wrapper: Div, control: Stateful<Div>, id: SharedString, depth: f32) -> impl IntoElement {
    let held = PRESSED.with(|p| p.borrow().as_ref() == Some(&id));
    let key = id.clone();
    let control = control
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            PRESSED.with(|p| *p.borrow_mut() = Some(key.clone()));
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, |_, window, _| release(window))
        .on_mouse_up_out(MouseButton::Left, |_, window, _| release(window));
    wrapper.relative().child(control).with_spring(
        ElementId::Name(format!("press-{id}").into()),
        SpringAnimation::new(SNAPPY).to(if held { 1. } else { 0. }),
        move |wrapper, sunk: f32| wrapper.top(px(sunk * depth)),
    )
}

/// Let go of whichever control is held. The root view calls this for
/// releases over no control, or after the held control disappeared.
pub(crate) fn release(window: &mut gpui::Window) {
    if PRESSED.with(|p| p.borrow_mut().take()).is_some() {
        window.refresh();
    }
}

#[cfg(test)]
pub(crate) fn is_pressed(id: &str) -> bool {
    PRESSED.with(|p| p.borrow().as_deref() == Some(id))
}
