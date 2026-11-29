//! Playful motion shared by every screen. GPUI renders the final frame of
//! these springs at once when macOS Reduce Motion is on.
use gpui::{
    AnimationExt, ElementId, IntoElement, SpringAnimation, SpringConfig, div, prelude::*, px,
};

/// Big overshoot for things arriving: turns, replies and published files.
pub(crate) const POP: SpringConfig = SpringConfig::new(300., 13., 1.);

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
