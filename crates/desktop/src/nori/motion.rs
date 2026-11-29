//! Nori's body, sheet and face, simulated on one clock. Ported from the
//! Statement avatar's character motion: a continuous state (what Nori is
//! doing and how it feels) sets resting targets, gentle loops keep it alive,
//! and one-off moves play over the top.
//!
//! Positions are in sheet units: the sheet spans x 32 to 106 around x 70,
//! and y 25 at the top to 125 at the bottom edge. The body turns and scales
//! around (70, 110), and the face sits at (70, 51).
use std::collections::VecDeque;

use super::blink::BlinkSchedule;
use super::entrance::{self, Entrance};
use super::gestures::{Action, Pose};
use super::spring::{self, Spring};
use super::working::{Work, WorkingBeats};

/// What Nori is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Activity {
    #[default]
    Idle,
    Working,
    Waiting,
    Stopped,
}

/// How Nori feels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Expression {
    #[default]
    Neutral,
    Curious,
    Happy,
    Concerned,
    Asleep,
}

/// Where Nori looks, from -1 to 1 on each axis. Positive y is down.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Gaze {
    pub x: f32,
    pub y: f32,
}

/// Everything the app tells Nori about the moment it is in.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Intent {
    pub activity: Activity,
    pub expression: Expression,
    pub looking_at: Gaze,
    /// Paying attention to the person, as when they type or Nori asks them.
    pub attentive: bool,
    /// Running a tool, which squints the eyes a little.
    pub tool: bool,
    /// Holding still, as on a turn that has finished.
    pub frozen: bool,
    pub work: Option<Work>,
}

/// The four flaps folded around the square sheet, each hinged on the edge
/// it shares with the sheet. Openness runs from 0, folded flat onto the
/// sheet, through edge-on at 0.5, to 1, opened flat beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flap {
    /// Stands open above the sheet like a crest; folds down over the face.
    Top = 0,
    /// Tucked behind the sheet; opens out as a wing.
    Left = 1,
    Right = 2,
    /// Folded up in front of the sheet's lower edge.
    Bottom = 3,
}

impl Flap {
    pub(crate) const ALL: [Flap; 4] = [Flap::Top, Flap::Left, Flap::Right, Flap::Bottom];
    /// How far each flap opens back past flat, and how it rests awake.
    fn range(self) -> (f32, f32) {
        match self {
            Flap::Top => (0., 1.12),
            _ => (0., 1.),
        }
    }
}

/// One part of the sheet a poke can land on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Zone {
    Face,
    Middle,
    Side,
    Edge,
    Corner,
}

impl Zone {
    pub(crate) fn at(x: f32, y: f32) -> Self {
        let x = x.clamp(31.9, 106.05);
        let y = y.clamp(25.15, 125.4);
        let side = (x - 70.).abs();
        if side > 24. && !(38. ..=107.).contains(&y) {
            Zone::Corner
        } else if y > 107. {
            Zone::Edge
        } else if side > 27. {
            Zone::Side
        } else if y < 68. {
            Zone::Face
        } else {
            Zone::Middle
        }
    }
}

/// Deterministic randomness, so each character has its own repeatable rhythm.
pub(crate) struct Rng(u32);

impl Rng {
    pub(crate) fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0 as f32 / 4294967296.
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Body {
    pub x: Spring,
    pub y: Spring,
    pub rotation: Spring,
    pub sx: Spring,
    pub sy: Spring,
}

/// The face's springs. All targets come from [`Motion::face_targets`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Face {
    pub x: Spring,
    pub y: Spring,
    pub gaze_x: Spring,
    pub gaze_y: Spring,
    pub width: Spring,
    pub height: Spring,
    pub smile: Spring,
    pub mouth_width: Spring,
    pub curiosity: Spring,
    pub tool: Spring,
    pub sleep: Spring,
    pub cheeks: Spring,
    pub smirk: Spring,
}

#[derive(Clone, Copy)]
struct FaceTargets([f32; 13]);

impl Face {
    fn springs(&mut self) -> [&mut Spring; 13] {
        [
            &mut self.x,
            &mut self.y,
            &mut self.gaze_x,
            &mut self.gaze_y,
            &mut self.width,
            &mut self.height,
            &mut self.smile,
            &mut self.mouth_width,
            &mut self.curiosity,
            &mut self.tool,
            &mut self.sleep,
            &mut self.cheeks,
            &mut self.smirk,
        ]
    }
}

struct Playing {
    action: Action,
    strength: f32,
    started: f32,
}

pub(crate) struct Motion {
    pub intent: Intent,
    pub body: Body,
    pub bend: Spring,
    pub curl: Spring,
    /// A poke's dent, added to the sheet and body until it springs back.
    contact: Body,
    contact_point: (f32, f32),
    touch_attention_until: f32,
    pub face: Face,
    pub blink: Spring,
    pub time: f32,
    pub reduced: bool,
    phase: f32,
    cue: Option<Playing>,
    seen: VecDeque<String>,
    blinks: BlinkSchedule,
    tilt_direction: f32,
    happy_until: f32,
    happy_strength: f32,
    rng: Rng,
    beats: WorkingBeats,
    /// How open each [`Flap`] is.
    pub flaps: [Spring; 4],
    /// The body's velocity a substep ago, so flaps can lag its changes.
    last_velocity: (f32, f32),
    /// When the welcome entrance started, while it plays.
    entered_at: Option<f32>,
}

const SUBSTEPS_PER_SECOND: f32 = 240.;
/// The longest frame gap integrated; longer pauses resume without a jump.
const MAX_FRAME: f32 = 0.06;

impl Motion {
    pub(crate) fn new(intent: Intent, phase: u32) -> Self {
        let mut rng = Rng((phase + 1).wrapping_mul(9127));
        let blinks = BlinkSchedule::new(&mut rng);
        let mut motion = Self {
            intent,
            body: Body {
                sx: Spring::at(1.),
                sy: Spring::at(1.),
                ..Body::default()
            },
            bend: Spring::default(),
            curl: Spring::default(),
            contact: Body::default(),
            contact_point: (70., 80.),
            touch_attention_until: 0.,
            face: Face::default(),
            blink: Spring::at(1.),
            time: 0.,
            reduced: false,
            phase: phase as f32,
            cue: None,
            seen: VecDeque::new(),
            blinks,
            tilt_direction: 1.,
            happy_until: 0.,
            happy_strength: 0.,
            rng,
            beats: WorkingBeats::default(),
            flaps: [
                Spring::at(1.),
                Spring::default(),
                Spring::default(),
                Spring::default(),
            ],
            last_velocity: (0., 0.),
            entered_at: None,
        };
        motion.settle();
        motion
    }

    /// Change what Nori is doing. A new activity or mood ends the current move.
    pub(crate) fn set_intent(&mut self, next: Intent) {
        if next == self.intent {
            return;
        }
        if (next.activity != self.intent.activity || next.expression != self.intent.expression)
            && self.cue.is_some()
        {
            self.end_cue(false);
        }
        if next.expression == Expression::Concerned
            || (next.activity == Activity::Working && self.intent.activity != Activity::Working)
        {
            self.happy_until = 0.;
        }
        self.intent = next;
        self.update_beats();
        if self.reduced {
            self.settle();
        }
    }

    /// Play `action` once for the event `id`. Repeated ids are ignored, so
    /// redrawing or replaying history cannot repeat a reaction.
    pub(crate) fn react(&mut self, id: &str, action: Action, strength: f32) -> bool {
        if self.seen.iter().any(|s| s == id) {
            return false;
        }
        self.seen.push_back(id.to_owned());
        if self.seen.len() > 64 {
            self.seen.pop_front();
        }
        if self.cue.is_some() {
            self.end_cue(false);
        }
        self.happy_until = 0.;
        if self.reduced {
            return false;
        }
        self.blinks.react(action, self.time);
        if action == Action::Tilt {
            self.tilt_direction = if self.intent.looking_at.x.abs() > 0.15 {
                self.intent.looking_at.x.signum()
            } else if self.rng.next() < 0.5 {
                -1.
            } else {
                1.
            };
        }
        self.cue = Some(Playing {
            action,
            strength,
            started: self.time,
        });
        true
    }

    /// Play the welcome entrance once for `id`, peeking over an edge before
    /// springing into view. Repeated ids are ignored.
    pub(crate) fn enter(&mut self, id: &str) -> bool {
        let key = format!("enter:{id}");
        if self.seen.iter().any(|s| *s == key) || self.reduced {
            return false;
        }
        self.seen.push_back(key);
        self.entered_at = Some(self.time);
        true
    }

    /// The entrance pose, while the entrance plays.
    pub(crate) fn entrance(&self) -> Option<Entrance> {
        self.entered_at.map(|at| entrance::pose(self.time - at))
    }

    /// React to a poke at a point on the sheet: the paper dents and Nori
    /// answers with the move for that zone. Returns that move.
    pub(crate) fn poke(&mut self, x: f32, y: f32) -> Action {
        let zone = Zone::at(x, y);
        let strength = 0.85 + self.rng.next() * 0.3;
        let action = match zone {
            Zone::Face => Action::Flinch,
            Zone::Middle => Action::Ripple,
            Zone::Side => Action::Nudge,
            Zone::Edge => Action::Flick,
            Zone::Corner => Action::Curl,
        };
        if !self.reduced {
            self.contact_point = (x.clamp(31.9, 106.05), y.clamp(25.15, 125.4));
            self.touch_attention_until = self.time + 0.8;
            let side = if x < 70. { 1. } else { -1. };
            let [bend, curl, rotation] = match zone {
                Zone::Face => [70., 20., 65.],
                Zone::Middle => [155., 70., 25.],
                Zone::Side => [230., 35., 105.],
                Zone::Edge => [100., -125., 20.],
                Zone::Corner => [190., 175., 75.],
            };
            self.contact.x.velocity += bend * side * strength;
            self.contact.y.velocity += curl * side * strength;
            self.contact.rotation.velocity += rotation * side * strength;
            // The nearest flap flips and springs back, like a flicked corner.
            let (flap, kick) = match zone {
                Zone::Face => (Flap::Top, -6.),
                Zone::Middle => (Flap::Bottom, 5.),
                Zone::Edge => (Flap::Bottom, 7.),
                Zone::Side if x < 70. => (Flap::Left, 9.),
                Zone::Side => (Flap::Right, 9.),
                Zone::Corner if y < 70. => (Flap::Top, -6.),
                Zone::Corner => (Flap::Bottom, 7.),
            };
            self.flaps[flap as usize].velocity += kick * strength;
            if zone == Zone::Face {
                self.blinks.close_until(self.time + 0.14);
            }
        }
        let id = format!("poke:{}", self.time);
        self.react(&id, action, strength);
        action
    }

    fn end_cue(&mut self, completed: bool) {
        let previous = self.cue.take();
        self.blinks.cancel_cue();
        match previous {
            Some(p)
                if completed
                    && p.action == Action::Celebrate
                    && self.intent.expression != Expression::Concerned
                    && !self.reduced =>
            {
                self.happy_strength = 0.6 * p.strength.clamp(0., 1.5);
                self.happy_until = self.time + 0.4;
            }
            _ => self.happy_until = 0.,
        }
    }

    pub(crate) fn set_reduced(&mut self, reduced: bool) {
        if reduced == self.reduced {
            return;
        }
        self.reduced = reduced;
        if reduced {
            self.touch_attention_until = 0.;
            self.entered_at = None;
            self.blinks.reset();
            self.end_cue(false);
            self.settle();
        }
        self.update_beats();
    }

    fn update_beats(&mut self) {
        let active = !self.reduced
            && !self.intent.frozen
            && self.intent.activity == Activity::Working
            && self.intent.expression != Expression::Asleep;
        self.beats.update(
            self.intent.work.as_ref(),
            active,
            self.intent.tool,
            self.time,
        );
    }

    #[cfg(test)]
    pub(crate) fn playing(&self) -> Option<Action> {
        self.cue.as_ref().map(|c| c.action)
    }

    /// The body's pose, including a poke's dent.
    pub(crate) fn pose(&self) -> Pose {
        Pose {
            x: self.body.x.position,
            y: self.body.y.position,
            rotation: self.body.rotation.position + self.contact.rotation.position,
            sx: self.body.sx.position,
            sy: self.body.sy.position,
            joy: 0.,
        }
    }

    /// The sheet's bend and curl, including a poke's dent.
    pub(crate) fn paper(&self) -> (f32, f32) {
        (
            self.bend.position + self.contact.x.position * 0.5,
            self.curl.position + self.contact.y.position * 0.5,
        )
    }

    fn lingering_happy(&self) -> bool {
        self.time < self.happy_until
    }

    pub(crate) fn sleeping(&self) -> bool {
        self.intent.expression == Expression::Asleep
            && self.cue.is_none()
            && !self.lingering_happy()
    }

    fn progress(&self, playing: &Playing) -> f32 {
        ((self.time - playing.started) / playing.action.duration()).clamp(0., 1.)
    }

    /// The working beat in progress, which quiets the thinking sway.
    fn work_gesture(&self) -> Option<(Action, f32)> {
        self.cue
            .as_ref()
            .filter(|c| c.action.is_work())
            .map(|c| (c.action, self.progress(c)))
    }

    /// Where attention is: a recent poke, or wherever the app points Nori.
    fn attention(&self) -> Gaze {
        if self.time < self.touch_attention_until {
            Gaze {
                x: ((self.contact_point.0 - 70.) / 38.).clamp(-1., 1.),
                y: ((self.contact_point.1 - 75.) / 50.).clamp(-1., 1.),
            }
        } else {
            self.intent.looking_at
        }
    }

    fn attention_direction(&self) -> f32 {
        if self.intent.looking_at.x < 0. {
            -1.
        } else {
            1.
        }
    }

    /// How much Nori is reading what the person types below it.
    fn reading(&self) -> f32 {
        if self.intent.attentive && self.time >= self.touch_attention_until {
            ((self.intent.looking_at.y - 0.35) / 0.3).clamp(0., 1.)
        } else {
            0.
        }
    }

    fn moving(&self) -> bool {
        !self.reduced
            && !self.intent.frozen
            && self.intent.activity != Activity::Stopped
            && !self.sleeping()
    }

    fn targets(&self) -> Pose {
        let intent = &self.intent;
        let moving = self.moving();
        let (t, p) = (self.time, self.phase * 0.47);
        let float = if moving { (t * 1.3 + p).sin() } else { 0. };
        let working = moving && intent.activity == Activity::Working;
        let work = working && intent.work.is_some();
        let quiet = self.work_gesture().map_or(1., |(_, progress)| {
            1. - 0.85 * (progress * std::f32::consts::PI).sin()
        });
        let consider = if working { (t * 0.88 + p).sin() } else { 0. };
        let action = self.cue.as_ref().map_or(Pose::NEUTRAL, |c| {
            c.action.sample(self.progress(c), c.strength.clamp(0., 1.5))
        });
        let curious = intent.expression == Expression::Curious;
        let concerned = intent.expression == Expression::Concerned;
        let direction = self.attention_direction();
        let gesture_direction = match self.cue.as_ref().map(|c| c.action) {
            Some(Action::Peek) => direction,
            Some(Action::Tilt) => self.tilt_direction,
            _ => 1.,
        };
        let reading = self.reading();
        let gaze_x = intent.looking_at.x.clamp(-1., 1.);
        let entrance = self.entrance();
        let awake = entrance.map_or(1., |e| e.awaken);
        let weight = entrance.map_or(1., |e| e.gesture_weight);
        let head = entrance.map_or(0., |e| e.head);
        let rest_y = if self.sleeping() {
            5.
        } else if curious {
            -3.
        } else if concerned {
            3.
        } else if intent.activity == Activity::Stopped {
            2.
        } else {
            0.
        };
        let lean = if self.sleeping() {
            -6.
        } else if curious {
            11. * direction
        } else if concerned {
            -7.
        } else if intent.activity == Activity::Stopped {
            -3.
        } else if intent.attentive {
            (5. * direction + gaze_x * 3.) * (1. - reading) + reading * gaze_x * 9.
        } else {
            0.
        };
        let rotation = (lean + consider * 3.2 * (1. - reading) * quiet + float * 0.9 * quiet)
            * awake
            + action.rotation * weight * gesture_direction
            + entrance.map_or(0., |e| e.tilt)
            + head * 9.;
        Pose {
            x: ((if moving {
                (t * 0.73 + p).sin() * 0.9
            } else {
                0.
            }) + reading * gaze_x * 3.)
                * awake
                + action.x * weight * gesture_direction
                + entrance.map_or(0., |e| e.sway)
                + head * 4.5,
            y: (float * if work { 3.4 } else { 2.6 }
                + rest_y
                + if intent.attentive {
                    -2. + reading * 6.
                } else {
                    0.
                })
                * awake
                + action.y * weight
                + entrance.map_or(0., |e| e.lift),
            rotation: if work {
                rotation.clamp(-8., 8.)
            } else {
                rotation
            },
            sx: (1. + (action.sx - 1.) * weight) * entrance.map_or(1., |e| e.sx),
            sy: (1. + (action.sy - 1.) * weight) * entrance.map_or(1., |e| e.sy),
            joy: action.joy * (0.45 + weight * 0.55) + entrance.map_or(0., |e| e.joy),
        }
    }

    fn face_targets(&self, pose: &Pose) -> FaceTargets {
        let intent = &self.intent;
        let sleeping = self.sleeping();
        let working =
            !self.reduced && !intent.frozen && intent.activity == Activity::Working && !sleeping;
        let cue = self.cue.as_ref().map(|c| c.action);
        let curious = intent.expression == Expression::Curious;
        let concerned = intent.expression == Expression::Concerned
            || (intent.expression == Expression::Asleep && cue == Some(Action::Concern));
        let happy = intent.expression == Expression::Happy
            || (intent.expression == Expression::Asleep && cue == Some(Action::Celebrate));
        let attention = self.attention();
        let direction = if attention.x < 0. { -1. } else { 1. };
        let reading = self.reading();
        let gesture = self.work_gesture();
        let look = gesture.map_or(Pose::NEUTRAL, |(action, progress)| {
            let strength = self.cue.as_ref().map_or(1., |c| c.strength);
            action.sample((progress + 0.14).min(1.), strength)
        });
        let scan = if matches!(gesture, Some((Action::Scan, _))) {
            look.rotation / 6. * 4.
        } else {
            0.
        };
        let nod = if matches!(gesture, Some((Action::Nod, _))) {
            look.y.max(0.) / 6.5
        } else {
            0.
        };
        let tilt = if matches!(gesture, Some((Action::Tilt, _))) {
            look.rotation / 4.5 * self.tilt_direction
        } else {
            0.
        };
        let early = self
            .cue
            .as_ref()
            .map_or(0., |c| (self.progress(c) / 0.35).clamp(0., 1.));
        let retained = if self.lingering_happy() {
            self.happy_strength
        } else if cue == Some(Action::Celebrate) {
            let strength = self.cue.as_ref().map_or(1., |c| c.strength.clamp(0., 1.5));
            0.6 * strength * early * early * (3. - 2. * early)
        } else {
            0.
        };
        let joy = pose.joy.max(retained);
        let cheerful = !concerned && !sleeping;
        let entrance = self.entrance().unwrap_or_default();
        let (ax, ay) = (attention.x.clamp(-1., 1.), attention.y.clamp(-1., 1.));
        FaceTargets([
            // x: where the face sits on the sheet
            ax * 4.
                + if sleeping {
                    -6. / 7. * 0.8
                } else if curious {
                    3. * direction
                } else if working {
                    (self.time * 0.88 + self.phase * 0.47 - 0.2).sin()
                        * 2.7
                        * (1. - reading)
                        * if gesture.is_some() { 0.25 } else { 1. }
                } else {
                    0.
                }
                + entrance.head * 2.6,
            // y
            ay * 4.
                + if sleeping {
                    3.
                } else if curious {
                    1.
                } else if working {
                    -2. * (1. - reading)
                } else {
                    0.
                },
            // gaze x: the eyes within the face
            ax * 3. * reading + (scan + tilt * 0.75) * (1. - reading) + entrance.gaze * 6.2,
            // gaze y
            ay * 2.4 * reading + nod * 0.9 * (1. - reading),
            // eye width
            if curious { 1.08 } else { 1. } + joy * 0.13 + entrance.surprise * 0.1,
            // eye height
            (if sleeping {
                0.12
            } else if curious {
                1.13
            } else if concerned {
                0.8
            } else if happy {
                0.78
            } else {
                1.
            }) * (1. - joy * 0.65)
                * (1. - reading * 0.08)
                * (1. + tilt.abs() * 0.1 + entrance.surprise * 0.22),
            // smile
            if sleeping {
                0.25
            } else if concerned {
                -0.85
            } else {
                (if happy {
                    1.1
                } else if curious {
                    0.45
                } else {
                    0.8
                }) + joy * 0.6
            },
            // mouth width
            if sleeping {
                0.65
            } else if curious {
                0.78
            } else if happy {
                1.1
            } else {
                1.
            },
            // curiosity: one eye lifts toward what Nori looks at
            (if curious {
                1.
            } else if intent.attentive {
                0.55
            } else {
                0.
            }) * direction
                + tilt * 0.45
                + entrance.gaze * 0.6,
            if intent.tool { 1. } else { 0. },
            if sleeping { 1. } else { 0. },
            // cheeks
            if cheerful {
                ((joy.max(if happy { 0.55 } else { 0. }) - 0.25) / 0.75).clamp(0., 1.)
            } else {
                0.
            },
            // smirk
            if cheerful { joy * 0.55 * direction } else { 0. },
        ])
    }

    /// Where each flap wants to be: the crest breathes with the float, each
    /// move adds its paper accent, joy opens the wings, and a bending sheet
    /// gives first at its creases.
    fn flap_targets(&self, pose: &Pose) -> [f32; 4] {
        if self.sleeping() {
            // Folded shut: the crest closes down over the face.
            return [0.; 4];
        }
        let moving = self.moving();
        let (t, p) = (self.time, self.phase * 0.47);
        let breathe = if moving {
            ((t * 1.3 + p).sin() + 1.) * 0.5
        } else {
            0.
        };
        let cue = self.cue.as_ref().map(|c| (c.action, self.progress(c)));
        let accent = |action: Action| {
            cue.filter(|(a, _)| *a == action)
                .map_or(0., |(_, progress)| (progress * std::f32::consts::PI).sin())
        };
        let joy = pose.joy.max(0.);
        let mut top = 1.
            - 0.07 * breathe
            - 0.3 * accent(Action::Nod)
            - 0.25 * accent(Action::Acknowledge)
            - 0.2 * accent(Action::Settle);
        let mut wings = joy * 0.85 + 0.6 * accent(Action::Greet);
        let mut bottom = 0.04 * breathe + joy * 0.45 + 0.35 * accent(Action::Acknowledge);
        if moving && self.intent.activity == Activity::Working {
            bottom += 0.035 * (t * 2.6 + p).sin().abs();
        }
        match self.intent.expression {
            Expression::Concerned => {
                top = top.min(0.62);
                bottom += 0.2;
            }
            Expression::Curious => top -= 0.06,
            _ => {}
        }
        bottom += (self.bend.position.abs() * 0.015).min(0.18);
        top -= (self.curl.position.abs() * 0.03).min(0.15);
        if let Some(e) = self.entrance() {
            // Nori peeks in tucked up and unfolds as it springs out.
            top = 0.7 + (top - 0.7) * e.unfolded;
            wings *= e.unfolded;
            bottom *= e.unfolded;
        }
        [top, wings, wings, bottom]
    }

    fn paper_targets(&self) -> (f32, f32) {
        if self.reduced {
            return (0., 0.);
        }
        let working =
            !self.intent.frozen && self.intent.activity == Activity::Working && !self.sleeping();
        let reading = self.reading();
        let bend = (if self.intent.expression == Expression::Curious {
            -4.5 * self.attention_direction()
        } else {
            0.
        }) - reading * self.intent.looking_at.x.clamp(-1., 1.) * 3.2
            + if working {
                (self.time * 0.88 + self.phase * 0.47 - 0.6).sin() * 2.2 * (1. - reading)
            } else {
                0.
            }
            + (-self.body.rotation.velocity * 0.16 - self.body.x.velocity * 0.4).clamp(-9., 9.);
        let curl = (self.body.y.velocity * 0.065 + self.body.sy.velocity * 8.).clamp(-5.5, 5.5);
        (bend, curl)
    }

    /// Move the simulation on by `delta` seconds.
    pub(crate) fn advance(&mut self, delta: f32) {
        if self.reduced {
            return;
        }
        self.update_beats();
        let duration = delta.clamp(0., MAX_FRAME);
        let steps = (duration * SUBSTEPS_PER_SECOND).ceil().max(1.);
        let dt = duration / steps;
        if dt <= 0. {
            return;
        }
        for _ in 0..steps as usize {
            self.time += dt;
            if self
                .cue
                .as_ref()
                .is_some_and(|c| self.time - c.started >= c.action.duration())
            {
                self.end_cue(true);
            }
            if self
                .entered_at
                .is_some_and(|at| self.time - at >= entrance::DURATION)
            {
                self.entered_at = None;
            }
            let busy = self.cue.is_some() || self.lingering_happy() || self.entered_at.is_some();
            if let Some((id, action)) = self.beats.next(self.time, busy) {
                self.react(&id, action, 1.);
            }
            let target = self.targets();
            let carry = if self.entered_at.is_some() {
                spring::ENTRANCE_BODY
            } else {
                spring::BODY
            };
            let body = &mut self.body;
            body.x.step(target.x, dt, carry);
            body.y.step(target.y, dt, carry);
            body.rotation.step(target.rotation, dt, carry);
            body.sx.step(target.sx, dt, spring::STRETCH);
            body.sy.step(target.sy, dt, spring::STRETCH);
            let (bend, curl) = self.paper_targets();
            self.bend.step(bend, dt, spring::PAPER);
            self.curl.step(curl, dt, spring::PAPER);
            // Follow-through: light flaps lag every change in the body's speed.
            let (vy, vr) = (self.body.y.velocity, self.body.rotation.velocity);
            let (dy, dr) = (vy - self.last_velocity.0, vr - self.last_velocity.1);
            self.last_velocity = (vy, vr);
            let goals = self.flap_targets(&target);
            for flap in Flap::ALL {
                let spring = &mut self.flaps[flap as usize];
                spring.velocity += match flap {
                    Flap::Top => dy * 0.035,
                    Flap::Bottom => -dy * 0.035,
                    Flap::Left => dr * 0.01,
                    Flap::Right => -dr * 0.01,
                };
                spring.step(goals[flap as usize], dt, spring::FLAP);
                // Paper cannot fold through itself: it seats with a crisp tap.
                let (lo, hi) = flap.range();
                if spring.position < lo || spring.position > hi {
                    spring.position = spring.position.clamp(lo, hi);
                    spring.velocity *= -0.35;
                }
            }
            let face = self.face_targets(&target);
            for (spring, goal) in self.face.springs().into_iter().zip(face.0) {
                spring.step(goal, dt, spring::FACE);
            }
            let resting = !self.intent.frozen && !self.sleeping();
            let closing = self.blinks.closing(self.time, resting, &mut self.rng);
            let (goal, settings) = if closing {
                (0.08, spring::BLINK_CLOSE)
            } else {
                (1., spring::BLINK_OPEN)
            };
            self.blink.step(goal, dt, settings);
            for dent in [
                &mut self.contact.x,
                &mut self.contact.y,
                &mut self.contact.rotation,
            ] {
                dent.step(0., dt, spring::CONTACT);
            }
        }
        // Once leftover movement is invisible, land exactly on the rest pose.
        if !self.active() {
            self.settle();
        }
    }

    /// Jump every spring to its target.
    pub(crate) fn settle(&mut self) {
        let target = self.targets();
        self.body.x.settle(target.x);
        self.body.y.settle(target.y);
        self.body.rotation.settle(target.rotation);
        self.body.sx.settle(target.sx);
        self.body.sy.settle(target.sy);
        let (bend, curl) = self.paper_targets();
        self.bend.settle(bend);
        self.curl.settle(curl);
        let face = self.face_targets(&target);
        for (spring, goal) in self.face.springs().into_iter().zip(face.0) {
            spring.settle(goal);
        }
        self.blink.settle(1.);
        self.contact = Body::default();
        let goals = self.flap_targets(&target);
        for (spring, goal) in self.flaps.iter_mut().zip(goals) {
            spring.settle(goal);
        }
        self.last_velocity = (0., 0.);
    }

    /// Whether anything is still moving, so the view keeps drawing frames.
    pub(crate) fn active(&self) -> bool {
        if self.reduced {
            return false;
        }
        if self.time < self.touch_attention_until
            || self.entered_at.is_some()
            || self.cue.is_some()
            || self.lingering_happy()
            || self.moving()
        {
            return true;
        }
        let target = self.targets();
        let mut face = self.face;
        let goals = self.face_targets(&target);
        let (bend, curl) = self.paper_targets();
        !self.body.x.near(target.x, 0.025)
            || !self.body.y.near(target.y, 0.025)
            || !self.body.rotation.near(target.rotation, 0.025)
            || !self.body.sx.near(target.sx, 0.002)
            || !self.body.sy.near(target.sy, 0.002)
            || !self.bend.near(bend, 0.025)
            || !self.curl.near(curl, 0.025)
            || face
                .springs()
                .into_iter()
                .zip(goals.0)
                .any(|(spring, goal)| !spring.near(goal, 0.025))
            || !self.blink.near(1., 0.025)
            || self
                .flaps
                .iter()
                .zip(self.flap_targets(&target))
                .any(|(spring, goal)| !spring.near(goal, 0.005))
            || [self.contact.x, self.contact.y, self.contact.rotation]
                .iter()
                .any(|dent| !dent.near(0., 0.002))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(motion: &mut Motion, seconds: f32) {
        for _ in 0..(seconds * 60.) as usize {
            motion.advance(1. / 60.);
        }
    }

    #[test]
    fn idle_nori_floats_and_blinks_but_a_frozen_one_holds_still() {
        let mut motion = Motion::new(Intent::default(), 0);
        let start = motion.body.y.position;
        let mut closed = false;
        let mut moved = false;
        for _ in 0..(8. * 60.) as usize {
            motion.advance(1. / 60.);
            closed |= motion.blink.position < 0.5;
            moved |= (motion.body.y.position - start).abs() > 1.;
        }
        assert!(moved && closed && motion.active());

        motion.set_intent(Intent {
            frozen: true,
            activity: Activity::Stopped,
            ..Intent::default()
        });
        run(&mut motion, 3.);
        assert!(!motion.active());
        let held = motion.body.y.position;
        run(&mut motion, 1.);
        assert_eq!(motion.body.y.position, held);
    }

    #[test]
    fn a_reaction_plays_once_per_event_and_lifts_the_body() {
        let mut motion = Motion::new(Intent::default(), 0);
        assert!(motion.react("answer-1", Action::Celebrate, 1.));
        assert!(!motion.react("answer-1", Action::Celebrate, 1.));
        let mut highest = 0f32;
        for _ in 0..60 {
            motion.advance(1. / 60.);
            highest = highest.min(motion.body.y.position);
        }
        // The celebration jumps up (negative y) well past the idle float.
        assert!(highest < -8., "{highest}");
    }

    #[test]
    fn working_beats_come_every_few_seconds_and_progress_queues_a_nod() {
        let work = |progress| Work {
            identity: "run-7".into(),
            progress,
        };
        let mut motion = Motion::new(
            Intent {
                activity: Activity::Working,
                work: Some(work(1)),
                ..Intent::default()
            },
            0,
        );
        run(&mut motion, 4.9);
        assert!(motion.cue.is_none(), "no beat before five seconds");
        motion.set_intent(Intent {
            activity: Activity::Working,
            work: Some(work(2)),
            ..Intent::default()
        });
        let mut beats = Vec::new();
        for _ in 0..(3.2 * 60.) as usize {
            motion.advance(1. / 60.);
            if let Some(action) = motion.playing()
                && beats.last() != Some(&action)
            {
                beats.push(action);
            }
        }
        assert_eq!(beats, [Action::Nod]);
    }

    #[test]
    fn pokes_answer_by_zone_and_dent_the_sheet() {
        let mut motion = Motion::new(Intent::default(), 0);
        assert_eq!(motion.poke(70., 50.), Action::Flinch);
        motion.advance(1. / 60.);
        assert!(motion.contact.rotation.position.abs() > 0.1);
        assert_eq!(Zone::at(100., 30.), Zone::Corner);
        assert_eq!(Zone::at(70., 115.), Zone::Edge);
        assert_eq!(Zone::at(100., 80.), Zone::Side);
        assert_eq!(Zone::at(70., 90.), Zone::Middle);
    }

    #[test]
    fn the_welcome_entrance_plays_once_and_wakes_into_the_idle_float() {
        let mut motion = Motion::new(Intent::default(), 0);
        assert!(motion.enter("chat-1"));
        assert!(!motion.enter("chat-1"));
        run(&mut motion, 2.);
        let peeking = motion.entrance().unwrap();
        assert!(peeking.occluded && peeking.feed > 15.);
        run(&mut motion, 3.5);
        assert!(motion.entrance().is_none());
        assert!(motion.enter("chat-2"), "a new empty chat greets again");
    }

    #[test]
    fn asleep_closes_the_eyes_and_reduce_motion_settles_at_once() {
        let mut motion = Motion::new(Intent::default(), 0);
        motion.set_intent(Intent {
            expression: Expression::Asleep,
            ..Intent::default()
        });
        run(&mut motion, 2.);
        assert!(motion.face.sleep.position > 0.95);
        motion.set_reduced(true);
        assert!(!motion.active());
        assert!(!motion.react("x", Action::Wiggle, 1.));
    }
}
