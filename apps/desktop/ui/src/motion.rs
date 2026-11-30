//! Playful motion shared by every screen. GPUI renders the final frame of
//! these springs at once when macOS Reduce Motion is on.
use gpui::{
    AnimationExt, Div, ElementId, IntoElement, MouseButton, Rgba, SharedString, SpringAnimation,
    SpringConfig, Stateful, TimedTransformation, assets::IconName, div, prelude::*, px, rgb, svg,
};
use std::cell::RefCell;

/// Quick and bouncy: presses and toggles.
pub(crate) const SNAPPY: SpringConfig = SpringConfig::new(520., 22., 1.);
/// A lively swing for disclosures.
pub(crate) const SWING: SpringConfig = SpringConfig::new(420., 17., 1.);
/// Critically damped: side panes glide into place without bouncing.
pub(crate) const SLIDE: SpringConfig = SpringConfig::new(400., 40., 1.);
/// Loose enough to shake back and forth a few times.
const WOBBLE: SpringConfig = SpringConfig::new(640., 9., 1.);
/// Soft and quick, so hovers never wobble.
const GLOW: SpringConfig = SpringConfig::new(380., 34., 1.);
/// Big overshoot for things arriving: turns, replies and published files.
pub(crate) const POP: SpringConfig = SpringConfig::new(300., 13., 1.);

thread_local! {
    /// The control under a held mouse button, so it can stay pressed down.
    static PRESSED: RefCell<Option<SharedString>> = const { RefCell::new(None) };
    /// The glowing control under the pointer.
    static HOVERED: RefCell<Option<SharedString>> = const { RefCell::new(None) };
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

/// The compositor turns the ring on a shared clock and holds it still in Reduce Motion.
pub(crate) fn run_spinner(color: u32) -> impl IntoElement {
    svg()
        .path(IconName::LoaderCircle.path())
        .size(px(14.))
        .flex_none()
        .text_color(rgb(color))
        .with_timed_transformation(TimedTransformation::rotation(
            std::time::Duration::from_millis(500),
            Default::default(),
        ))
}

/// Shake sideways to ask for attention. `first` plays it; pass it only
/// while the element has just appeared.
pub(crate) fn nudge(
    element: impl IntoElement,
    id: impl Into<ElementId>,
    first: bool,
) -> impl IntoElement {
    let spring = SpringAnimation::new(WOBBLE).to(0.);
    let spring = if first { spring.from(1.) } else { spring };
    div()
        .relative()
        .child(element)
        .with_spring(id, spring, |wrapper, away: f32| {
            wrapper
                .left(px(away * 18.))
                .opacity((1. - away).clamp(0., 1.).max(0.4))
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
    press(div(), control, id.into(), depth, None)
}

/// [`pressable`] for a control that grows to fill a flex row.
pub(crate) fn pressable_fill(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    depth: f32,
) -> impl IntoElement {
    press(
        div().flex().flex_1().min_w_0(),
        control,
        id.into(),
        depth,
        None,
    )
}

/// A background that blends from `rest` to `lit` while the pointer is over
/// a control, instead of switching at once.
#[derive(Clone, Copy)]
pub(crate) struct Glow {
    rest: Rgba,
    lit: Rgba,
}

impl Glow {
    pub(crate) fn new(rest: u32, lit: u32) -> Self {
        Self {
            rest: rgb(rest),
            lit: rgb(lit),
        }
    }

    /// Fade `lit` in over whatever is behind the control.
    pub(crate) fn clear(lit: u32) -> Self {
        let lit = rgb(lit);
        Self {
            rest: Rgba { a: 0., ..lit },
            lit,
        }
    }

    fn at(self, t: f32) -> Rgba {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Rgba {
            r: mix(self.rest.r, self.lit.r),
            g: mix(self.rest.g, self.lit.g),
            b: mix(self.rest.b, self.lit.b),
            a: mix(self.rest.a, self.lit.a).clamp(0., 1.),
        }
    }
}

/// [`pressable`] whose background glows while hovered. Give `control` no
/// `hover` style of its own; the glow replaces it.
pub(crate) fn glowing(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    depth: f32,
    glow: Glow,
) -> impl IntoElement {
    press(div(), control, id.into(), depth, Some(glow))
}

/// [`glowing`] for a control that grows to fill a flex row.
pub(crate) fn glowing_fill(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    depth: f32,
    glow: Glow,
) -> impl IntoElement {
    press(
        div().flex().flex_1().min_w_0(),
        control,
        id.into(),
        depth,
        Some(glow),
    )
}

/// Only the hover glow, for a control whose children handle presses.
pub(crate) fn hover_glow(
    control: Stateful<Div>,
    id: impl Into<SharedString>,
    glow: Glow,
) -> impl IntoElement {
    lit_up(control, &id.into(), glow)
}

fn lit_up(control: Stateful<Div>, id: &SharedString, glow: Glow) -> gpui::AnyElement {
    let lit = HOVERED.with(|h| h.borrow().as_ref() == Some(id));
    let key = id.clone();
    control
        .on_hover(move |&over, window, _| {
            HOVERED.with(|h| {
                let mut h = h.borrow_mut();
                if over {
                    *h = Some(key.clone());
                } else if h.as_ref() == Some(&key) {
                    *h = None;
                }
            });
            window.refresh();
        })
        .with_spring(
            ElementId::Name(format!("glow-{id}").into()),
            SpringAnimation::new(GLOW).to(if lit { 1. } else { 0. }),
            move |control, t: f32| control.bg(glow.at(t)),
        )
        .into_any_element()
}

fn press(
    wrapper: Div,
    control: Stateful<Div>,
    id: SharedString,
    depth: f32,
    glow: Option<Glow>,
) -> impl IntoElement {
    let held = PRESSED.with(|p| p.borrow().as_ref() == Some(&id));
    let key = id.clone();
    let control = control
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            PRESSED.with(|p| *p.borrow_mut() = Some(key.clone()));
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, |_, window, _| release(window))
        .on_mouse_up_out(MouseButton::Left, |_, window, _| release(window));
    let control = match glow {
        Some(glow) => lit_up(control, &id, glow),
        None => control.into_any_element(),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glows_blend_from_rest_to_lit_and_clear_ones_fade_in() {
        let glow = Glow::new(0x000000, 0xff8000);
        assert_eq!(glow.at(0.), rgb(0x000000));
        assert_eq!(glow.at(1.), rgb(0xff8000));
        let half = glow.at(0.5);
        assert!((half.r - 0.5).abs() < 1e-6 && (half.g - 0.251).abs() < 1e-3);
        let clear = Glow::clear(0xffffff);
        assert_eq!(clear.at(0.).a, 0.);
        // Spring overshoot never pushes alpha past opaque.
        assert_eq!(clear.at(1.2).a, 1.);
    }
}
