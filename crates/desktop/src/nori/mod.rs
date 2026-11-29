//! Nori, the assistant character that lives in the interface.
//!
//! Nori is a single sheet of origami paper with a face, which folds itself
//! into new shapes as it goes. The app says what Nori is doing and how it
//! feels ([`Intent`]) and tells it about events worth a reaction
//! ([`Nori::react`]); Nori's own simulation does the rest: floating while it
//! waits, swaying while it thinks, blinking, glancing where it is pointed,
//! folding with its moods, and answering pokes.
mod blink;
mod entrance;
mod gestures;
mod motion;
mod paper;
mod rig;
mod spring;
mod working;

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui::{
    Bounds, Context, MouseButton, MouseDownEvent, Pixels, Render, Window, canvas, div, prelude::*,
    px,
};

pub(crate) use gestures::Action;
pub(crate) use motion::{Activity, Expression, Gaze, Intent};
pub use rig::Rig;
pub(crate) use working::Work;

use motion::Motion;
use rig::{Framing, Snapshot};

pub struct Nori {
    rig: Rc<Rig>,
    motion: Motion,
    size: (f32, f32),
    /// When the last frame advanced the simulation, while it is moving.
    last: Option<Instant>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Nori {
    /// A Nori drawn at `size`. `seed` gives each one its own rhythm.
    pub fn new(rig: Rc<Rig>, size: (f32, f32), seed: u32) -> Self {
        Self {
            rig,
            motion: Motion::new(Intent::default(), seed),
            size,
            last: None,
            bounds: Rc::default(),
        }
    }

    /// Tell Nori what it is doing now.
    pub(crate) fn set_intent(&mut self, intent: Intent, cx: &mut Context<Self>) {
        if self.motion.intent != intent {
            self.motion.set_intent(intent);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn intent(&self) -> &Intent {
        &self.motion.intent
    }

    /// React once to the event `id`; repeats of the same id are ignored.
    pub(crate) fn react(&mut self, id: &str, action: Action, cx: &mut Context<Self>) {
        if self.motion.react(id, action, 1.) {
            cx.notify();
        }
    }

    /// Play the welcome entrance once for `id`.
    pub(crate) fn enter(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.motion.enter(id) {
            cx.notify();
        }
    }

    /// A still Nori, settled into `intent`, for places that do not animate.
    pub(crate) fn still(
        &self,
        intent: Intent,
        width: f32,
        height: f32,
    ) -> impl IntoElement + use<> {
        picture(
            self.rig.clone(),
            Snapshot::of(&Motion::new(intent, 0)),
            (width, height),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn playing(&self) -> Option<Action> {
        self.motion.playing()
    }
}

/// Small slots frame the sheet snugly, so the face stays readable.
fn framing_for(height: f32) -> Framing {
    if height < 60. {
        Framing::Portrait
    } else {
        Framing::Stage
    }
}

fn picture(
    rig: Rc<Rig>,
    snapshot: Snapshot,
    (width, height): (f32, f32),
    bounds: Option<Rc<Cell<Option<Bounds<Pixels>>>>>,
) -> impl IntoElement {
    let framing = framing_for(height);
    canvas(
        move |b, _, _| {
            if let Some(cell) = &bounds {
                cell.set(Some(b));
            }
        },
        move |b, _, window, cx| {
            let dark = crate::theme::current(cx) == crate::theme::Theme::Dark;
            rig.paint(&snapshot, b, dark, framing, window);
        },
    )
    .w(px(width))
    .h(px(height))
    .flex_none()
}

impl Render for Nori {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.set_reduced(cx.reduce_motion());
        let now = Instant::now();
        if let Some(last) = self.last {
            self.motion.advance((now - last).as_secs_f32());
        }
        let moving = self.motion.active();
        self.last = moving.then_some(now);
        if moving {
            window.request_animation_frame();
        }
        let snapshot = Snapshot::of(&self.motion);
        div()
            .id("nori")
            .cursor_pointer()
            .child(picture(
                self.rig.clone(),
                snapshot,
                self.size,
                Some(self.bounds.clone()),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    if let Some(bounds) = this.bounds.get() {
                        let body = Snapshot::of(&this.motion).body();
                        let (x, y) =
                            Rig::sheet_point(bounds, framing_for(this.size.1), e.position, body);
                        this.motion.poke(x, y);
                        cx.notify();
                    }
                }),
            )
    }
}
