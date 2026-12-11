//! Nori, the assistant character that lives in the interface.
//!
//! Nori is a single sheet of origami paper with a face, which folds itself
//! into new shapes as it goes. The app says what Nori is doing and how it
//! feels ([`Intent`]) and tells it about events worth a reaction
//! ([`Nori::react`]). Nori blinks, glances where it is pointed, folds
//! with its moods, and answers pokes.
mod blink;
mod child;
mod entrance;
mod gestures;
mod motion;
mod paper;
mod rig;
mod shadow;
mod spring;
mod working;

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui::{
    Bounds, Context, MouseButton, MouseDownEvent, Pixels, Render, Window, canvas, div, prelude::*,
    px,
};

pub(crate) use child::ChildPortrait;
pub(crate) use entrance::Welcome;
pub(crate) use gestures::Action;
pub(crate) use motion::{Activity, Expression, Gaze, Intent};
pub use rig::Rig;
pub(crate) use working::Work;

use motion::Motion;
use rig::{Framing, Snapshot};
use spring::Spring;

pub struct Nori {
    rig: Rc<Rig>,
    motion: Motion,
    size: (f32, f32),
    /// When the last frame advanced the simulation, while it is moving.
    last: Option<Instant>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// A hop across the window, while Nori moves to a new home.
    travel: Option<Travel>,
}

/// Nori hopping from one place in the window to another: its centre and
/// scale ride springs, with an upward arc for the first half second, and it
/// keeps living (and leaning into the trip) on the way.
struct Travel {
    x: Spring,
    y: Spring,
    scale: Spring,
    arc: (f32, f32),
    elapsed: f32,
    /// Where it is going, measured each frame as the layout settles.
    target: Rc<Cell<Option<Bounds<Pixels>>>>,
    aimed: bool,
}

/// Slightly underdamped, so it lands with a small settle.
const HOP: spring::Settings = spring::Settings {
    mass: 1.,
    stiffness: 85.,
    damping: 14.,
};

impl Nori {
    /// A Nori drawn at `size`. `seed` gives each one its own rhythm.
    pub fn new(rig: Rc<Rig>, size: (f32, f32), seed: u32) -> Self {
        Self {
            rig,
            motion: Motion::new(Intent::default(), seed),
            size,
            last: None,
            bounds: Rc::default(),
            travel: None,
        }
    }

    /// Where this Nori is drawn, once laid out.
    pub(crate) fn bounds(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.bounds.clone()
    }

    /// Draw at a new size, as when Nori moves from the welcome to a turn.
    pub(crate) fn resize(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        self.size = size;
        cx.notify();
    }

    /// Hop from where Nori is now to wherever `target` is drawn. Returns
    /// false when there is nowhere to start from.
    pub(crate) fn hop_to(&mut self, target: Rc<Cell<Option<Bounds<Pixels>>>>) -> bool {
        let Some(from) = self.bounds.get() else {
            return false;
        };
        let (scale, x, y) = Rig::fit(from, framing_for(self.size.1));
        self.travel = Some(Travel {
            x: Spring::at(x),
            y: Spring::at(y),
            scale: Spring::at(scale),
            arc: (0., 0.),
            elapsed: 0.,
            target,
            aimed: false,
        });
        self.last = Some(Instant::now());
        true
    }

    /// Whether Nori is mid-hop.
    pub(crate) fn travelling(&self) -> bool {
        self.travel.is_some()
    }

    /// Move the hop on to now and return where to draw Nori, or `None` once it
    /// has landed.
    pub(crate) fn hop_frame(&mut self, reduce_motion: bool) -> Option<(Snapshot, (f32, f32), f32)> {
        let now = Instant::now();
        let delta = self
            .last
            .map_or(0., |last| (now - last).as_secs_f32())
            .min(0.06);
        self.last = Some(now);
        let travel = self.travel.as_mut()?;
        let destination = travel.target.get().map(|b| Rig::fit(b, Framing::Portrait));
        let Some((to_scale, to_x, to_y)) = destination else {
            // The destination isn't laid out yet: wait where we are.
            return Some((
                Snapshot::of(&self.motion),
                (travel.x.position, travel.y.position),
                travel.scale.position,
            ));
        };
        if reduce_motion {
            self.travel = None;
            return None;
        }
        if !travel.aimed {
            // An upward arc, bulging to the side away from where it heads.
            let (dx, dy) = (to_x - travel.x.position, to_y - travel.y.position);
            let distance = dx.hypot(dy).max(1.);
            let amount = (distance * 0.3).min(90.) / distance;
            let direction = if dx < 0. { 1. } else { -1. };
            travel.arc = (-dy * amount * direction, dx * amount * direction);
            travel.aimed = true;
        }
        let steps = ((delta * 240.).ceil() as usize).max(1);
        let dt = delta / steps as f32;
        for _ in 0..steps {
            travel.elapsed += dt;
            let lift = (std::f32::consts::PI * (travel.elapsed / 0.5).min(1.)).sin();
            travel.x.step(to_x + travel.arc.0 * lift, dt, HOP);
            travel.y.step(to_y + travel.arc.1 * lift, dt, HOP);
            travel.scale.step(to_scale, dt, HOP);
        }
        let scale = travel.scale.position.max(0.01);
        let velocity = (travel.x.velocity / scale, travel.y.velocity / scale);
        let landed = travel.elapsed > 0.5
            && travel.x.near(to_x, 0.3)
            && travel.y.near(to_y, 0.3)
            && travel.scale.near(to_scale, 0.002);
        let at = ((travel.x.position, travel.y.position), scale);
        if landed {
            self.travel = None;
            self.motion.carry((0., 0.), delta);
            self.last = None;
            return None;
        }
        self.motion.carry(velocity, delta);
        self.motion.advance(delta);
        Some((Snapshot::of(&self.motion), at.0, at.1))
    }

    pub(crate) fn rig(&self) -> Rc<Rig> {
        self.rig.clone()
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

    pub(crate) fn notice_agent(&mut self, cx: &mut Context<Self>) {
        self.motion.notice_agent();
        if self.motion.watching_agent() {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn watching_agent(&self) -> bool {
        self.motion.watching_agent()
    }

    /// React once to the event `id`; repeats of the same id are ignored.
    pub(crate) fn react(&mut self, id: &str, action: Action, cx: &mut Context<Self>) {
        if self.motion.react(id, action, 1.) {
            cx.notify();
        }
    }

    /// Play the welcome entrance once for `id`.
    pub(crate) fn enter(&mut self, id: &str, welcome: Welcome, cx: &mut Context<Self>) {
        if self.motion.enter(id, welcome) {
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

/// A child portrait uses the origami rig with its own paper and ink.
pub(crate) fn child_portrait(
    color: usize,
    intent: Intent,
    width: f32,
    height: f32,
) -> impl IntoElement {
    picture(
        Rig::for_child(color),
        Snapshot::of(&Motion::new(intent, 0)),
        (width, height),
        None,
    )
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
            rig.paint(&snapshot, b, dark, framing, window, cx);
        },
    )
    .w(px(width))
    .h(px(height))
    .flex_none()
}

impl Render for Nori {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.travel.is_some() {
            // In flight, Nori is drawn by the window's overlay instead.
            return div().id("nori").size(px(self.size.0)).h(px(self.size.1));
        }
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
