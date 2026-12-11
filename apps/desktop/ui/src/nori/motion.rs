//! Nori's body, paper, and face share one simulation clock.
//! Activity and expression set the resting pose. Idle motion and short
//! gestures blend with that pose.
//!
//! Positions are in sheet units: the sheet spans x 32 to 106 around x 70,
//! and y 25 at the top to 125 at the bottom edge. The body turns and scales
//! around (70, 110), and the face sits at (70, 51).
use std::collections::VecDeque;

use super::blink::BlinkSchedule;
use super::entrance::{Entrance, Welcome};
use super::gestures::{Action, Pose};
use super::paper::{self, Fold, Paper, Place};
use super::spring::{self, Spring};
use super::working::{Work, WorkingBeats};

/// What Nori is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Activity {
    #[default]
    Idle,
    Working,
    Waiting,
    Paused,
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
    /// Also detects edits that leave the caret in the same position.
    pub composer_edit: u64,
    /// Running a tool, which squints the eyes a little.
    pub tool: bool,
    /// Holding still, as on a turn that has finished.
    pub frozen: bool,
    pub work: Option<Work>,
}

impl Intent {
    fn asking(&self) -> bool {
        self.activity == Activity::Waiting
            && self.attentive
            && self.expression == Expression::Curious
    }

    fn listening(&self) -> bool {
        self.activity == Activity::Idle && self.attentive && self.expression == Expression::Neutral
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
    pub smiling_eyes: Spring,
    pub smirk: Spring,
}

#[derive(Clone, Copy)]
struct FaceTargets([f32; 14]);

impl Face {
    fn springs(&mut self) -> [&mut Spring; 14] {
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
            &mut self.smiling_eyes,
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
    /// When the gaze shifted to a new task, independent of progress updates.
    focus_at: f32,
    listen_until: f32,
    agent_until: f32,
    cue: Option<Playing>,
    seen: VecDeque<String>,
    blinks: BlinkSchedule,
    happy_until: f32,
    happy_strength: f32,
    rng: Rng,
    beats: WorkingBeats,
    /// The sheet's folds as they move.
    paper: Paper,
    clicked: Vec<Fold>,
    clicked_until: f32,
    /// Alternate a small shift of weight and a flick of the dog-ear.
    idle_at: f32,
    adjust_corner: bool,
    /// How fast Nori is travelling across the window, in sheet units per
    /// second, and how fast that is changing: it leans into the trip and
    /// the paper flexes with it.
    transport: (f32, f32),
    transport_accel: f32,
    /// When the welcome entrance started, while it plays.
    entered_at: Option<(f32, Welcome)>,
    /// Where Nori is looking, eased toward its attention so the sheet turns
    /// smoothly however the attention jumps.
    look: (Spring, Spring),
    /// Which side Nori's attention leans to. While it reads along, it keeps
    /// the side it started on, so the caret wrapping a line doesn't flip it.
    side: f32,
}

const SUBSTEPS_PER_SECOND: f32 = 240.;
const IDLE_GESTURE: f32 = 0.95;
/// Look at the decision briefly, then wait for the person to respond.
const DECISION_GLANCE: f32 = 0.78;

/// The sheet folded in half, its left half laid over its right; `open` 1 is flat.
fn half_fold(open: f32) -> Fold {
    Fold::strip(Place::Left, paper::HALF_WIDTH, 0., open, 1.)
}
/// The longest frame gap integrated; longer pauses resume without a jump.
const MAX_FRAME: f32 = 0.06;

impl Motion {
    pub(crate) fn new(intent: Intent, phase: u32) -> Self {
        let mut rng = Rng((phase + 1).wrapping_mul(9127));
        let blinks = BlinkSchedule::new(&mut rng);
        let side = if intent.looking_at.x < 0. { -1. } else { 1. };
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
            focus_at: f32::NEG_INFINITY,
            listen_until: f32::NEG_INFINITY,
            agent_until: 0.,
            cue: None,
            seen: VecDeque::new(),
            blinks,
            happy_until: 0.,
            happy_strength: 0.,
            rng,
            beats: WorkingBeats::default(),
            paper: Paper::default(),
            clicked: Vec::new(),
            clicked_until: 0.,
            idle_at: 5.8,
            adjust_corner: false,
            transport: (0., 0.),
            transport_accel: 0.,
            entered_at: None,
            look: (Spring::default(), Spring::default()),
            side,
        };
        motion.update_beats();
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
        if next.activity != self.intent.activity
            || next.tool != self.intent.tool
            || next.attentive != self.intent.attentive
            || next.expression != self.intent.expression
        {
            self.focus_at = if self.reduced {
                f32::NEG_INFINITY
            } else {
                self.time
            };
            self.blinks
                .defer(self.time + if next.asking() { 2.5 } else { 1. });
        }
        if next.listening() && !self.reduced {
            if self.time >= self.listen_until {
                self.focus_at = self.time;
            }
            self.listen_until = self.time + 0.85;
        } else {
            self.listen_until = f32::NEG_INFINITY;
        }
        if next.activity != Activity::Idle {
            self.entered_at = None;
        }
        if next.expression == Expression::Concerned || next.activity != self.intent.activity {
            self.happy_until = 0.;
        }
        // Reading along keeps one side; anything else turns to the new attention.
        if !(next.attentive && self.intent.attentive) {
            self.side = if next.looking_at.x < 0. { -1. } else { 1. };
        }
        if next.attentive || !matches!(next.activity, Activity::Working | Activity::Waiting) {
            self.agent_until = 0.;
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
        self.cue = Some(Playing {
            action,
            strength,
            started: self.time,
        });
        true
    }

    /// Play the welcome entrance once for `id`: the sheet drifts down folded
    /// in half, opens, and wakes. Repeated ids are ignored.
    pub(crate) fn enter(&mut self, id: &str, welcome: Welcome) -> bool {
        let key = format!("enter:{id}");
        if self.seen.iter().any(|s| *s == key) || self.reduced {
            return false;
        }
        self.seen.push_back(key);
        self.entered_at = Some((self.time, welcome));
        self.clicked.clear();
        self.paper.hold(half_fold(0.));
        true
    }

    /// Tell Nori how fast it is being carried across the window, in sheet
    /// units per second, over the last `dt` seconds.
    pub(crate) fn carry(&mut self, velocity: (f32, f32), dt: f32) {
        if dt > 0. {
            self.transport_accel = (velocity.0 - self.transport.0) / dt;
        }
        self.transport = velocity;
    }

    /// The sheet's folds as they are now.
    pub(crate) fn folds(&self) -> Vec<Fold> {
        self.paper.folds()
    }

    /// Fold the corner nearest a click, or open it again.
    fn toggle_corner(&mut self, place: Place) {
        if self.clicked.iter().any(|f| f.place == place) {
            self.clicked.retain(|f| f.place != place);
        } else {
            self.clicked.push(Fold::corner(place, 22., 22., 0.08, 1.));
        }
        self.clicked_until = self.time + 5.;
    }

    fn schedule_idle(&mut self, busy: bool) {
        if self.time >= self.clicked_until {
            self.clicked.clear();
        }
        if busy
            || !self.moving()
            || self.intent.activity != Activity::Idle
            || self.time < self.listen_until + 0.22
            || !self.clicked.is_empty()
            || self.transport != (0., 0.)
        {
            self.idle_at = self.idle_at.max(self.time + 4.);
        } else if self.time >= self.idle_at + IDLE_GESTURE {
            self.idle_at = self.time + 5. + self.rng.next() * 4.;
            self.adjust_corner = !self.adjust_corner;
        } else if self.time >= self.idle_at {
            if self.blink.position < 0.99 {
                self.idle_at = self.time + 1.;
            } else {
                self.blinks.defer(self.time + 1.5);
            }
        }
    }

    fn idle_amount(&self) -> f32 {
        if self.time < self.idle_at || !self.moving() {
            return 0.;
        }
        let t = ((self.time - self.idle_at) / IDLE_GESTURE).min(1.);
        (t * std::f32::consts::PI).sin().powi(2)
    }

    /// Keep the same small dog-ear as Nori perks up or relaxes. The welcome
    /// fold and nightcap take over the whole top edge.
    fn fold_plan(&self, pose: &Pose) -> Vec<Fold> {
        let intent = &self.intent;
        if let Some(e) = self.entrance()
            && e.unfolded < 0.97
        {
            return vec![half_fold(e.unfolded)];
        }
        if self.sleeping() {
            return vec![Fold::strip(Place::Top, 15., 2.5, 0.08, 1.)];
        }
        if intent.expression == Expression::Concerned {
            return vec![
                Fold::corner(Place::TopLeft, 18., 18., 0.45, 1.),
                Fold::corner(Place::TopRight, 18., 18., 0.45, 1.),
            ];
        }

        let (span, open) = if intent.asking() && self.focus_age() < 0.22 {
            (12., 0.21)
        } else if intent.asking() && self.focus_age() >= DECISION_GLANCE + 0.22 {
            (18., 0.26)
        } else if intent.expression == Expression::Curious {
            (22., 0.32)
        } else if self
            .cue
            .as_ref()
            .is_some_and(|c| c.action == Action::Celebrate && self.progress(c) < 0.74)
        {
            // Let the dog-ear settle after the landing.
            (15., 0.23)
        } else if intent.expression == Expression::Happy || self.lingering_happy() {
            (10., 0.15)
        } else if self.following_caret(0.22) {
            (16., 0.3)
        } else if self.reading_tool() && self.focus_age() >= 0.22 {
            (19., 0.32)
        } else if intent.activity == Activity::Working && self.focus_age() >= 0.22 {
            (17., 0.28)
        } else {
            let lift = if self.adjust_corner {
                self.idle_amount()
            } else {
                0.
            };
            (12. + 6. * lift, 0.21 + 0.16 * lift)
        };
        let mut folds = if intent.activity == Activity::Paused {
            vec![Fold::strip(Place::Bottom, 14., 0., 0.12, 1.)]
        } else if intent.activity == Activity::Idle && !self.following_caret(0.) {
            self.clicked.clone()
        } else {
            Vec::new()
        };
        if !folds.iter().any(|f| f.place == Place::TopRight) {
            let joy = pose.joy.clamp(0., 1.);
            folds.push(Fold::corner(
                Place::TopRight,
                span,
                span,
                open + joy * 0.22,
                1.,
            ));
        }
        folds
    }

    /// The entrance pose, while the entrance plays.
    pub(crate) fn entrance(&self) -> Option<Entrance> {
        self.entered_at
            .map(|(at, welcome)| welcome.sample(self.time - at))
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
            // Clicking a corner folds it, or opens it again.
            if zone == Zone::Corner {
                self.toggle_corner(match (y < 75., x < 70.) {
                    (true, true) => Place::TopLeft,
                    (true, false) => Place::TopRight,
                    (false, true) => Place::BottomLeft,
                    (false, false) => Place::BottomRight,
                });
            }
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
                self.happy_until = self.time + 1.25;
            }
            _ => self.happy_until = 0.,
        }
    }

    pub(super) fn finish_gesture(&mut self) {
        self.end_cue(false);
        self.settle();
    }

    pub(crate) fn set_reduced(&mut self, reduced: bool) {
        if reduced == self.reduced {
            return;
        }
        self.reduced = reduced;
        if reduced {
            self.focus_at = f32::NEG_INFINITY;
            self.listen_until = f32::NEG_INFINITY;
            self.touch_attention_until = 0.;
            self.agent_until = 0.;
            self.entered_at = None;
            self.blinks.reset();
            self.finish_gesture();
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

    fn focus_age(&self) -> f32 {
        self.time - self.focus_at
    }

    fn reading_tool(&self) -> bool {
        self.intent.tool || self.cue.as_ref().is_some_and(|c| c.action == Action::Scan)
    }

    /// Follow the disappearing bar with just the eyes. Keep the current
    /// activity and any ongoing gesture intact, including the next fixation.
    pub(super) fn notice_agent(&mut self) {
        if self.moving()
            && !self.intent.attentive
            && matches!(self.intent.activity, Activity::Working | Activity::Waiting)
            && self.time >= self.touch_attention_until
        {
            self.agent_until = self.time + 0.34;
            self.blinks.defer(self.agent_until + 0.3);
        }
    }

    pub(super) fn watching_agent(&self) -> bool {
        self.time < self.agent_until && self.time >= self.touch_attention_until
    }

    /// Where attention is: a recent poke, or wherever the app points Nori.
    pub(crate) fn attention(&self) -> Gaze {
        if self.time < self.touch_attention_until {
            Gaze {
                x: ((self.contact_point.0 - 70.) / 38.).clamp(-1., 1.),
                y: ((self.contact_point.1 - 75.) / 50.).clamp(-1., 1.),
            }
        } else if (self.intent.listening() && !self.following_caret(0.))
            || (self.intent.asking() && self.focus_age() >= DECISION_GLANCE)
        {
            Gaze::default()
        } else if let Some((x, y)) = self
            .cue
            .as_ref()
            .and_then(|c| c.action.fixation(self.time - c.started))
        {
            Gaze { x, y }
        } else {
            self.intent.looking_at
        }
    }

    fn attention_direction(&self) -> f32 {
        if self.time < self.touch_attention_until {
            if self.attention().x < 0. { -1. } else { 1. }
        } else {
            self.side
        }
    }

    /// Where Nori is looking now, eased toward its attention.
    pub(crate) fn look(&self) -> Gaze {
        Gaze {
            x: self.look.0.position,
            y: self.look.1.position,
        }
    }

    /// The eyes lead the turn to the caret and the return to eye contact.
    fn following_caret(&self, delay: f32) -> bool {
        self.focus_age() >= delay
            && self.time < self.listen_until + delay
            && self.time >= self.touch_attention_until
    }

    fn moving(&self) -> bool {
        !self.reduced
            && !self.intent.frozen
            && !matches!(self.intent.activity, Activity::Stopped | Activity::Paused)
            && !self.sleeping()
    }

    fn targets(&self) -> Pose {
        let intent = &self.intent;
        let working = intent.activity == Activity::Working;
        let thinking = working && !self.reading_tool() && self.focus_age() >= 0.10;
        let shift = if self.adjust_corner {
            0.
        } else {
            self.idle_amount()
        };
        let action = self.cue.as_ref().map_or(Pose::NEUTRAL, |c| {
            c.action.sample(self.progress(c), c.strength.clamp(0., 1.5))
        });
        let curious = intent.expression == Expression::Curious;
        let concerned = intent.expression == Expression::Concerned;
        let direction = self.attention_direction();
        let gesture_direction = match self.cue.as_ref().map(|c| c.action) {
            Some(Action::Peek) => direction,
            _ => 1.,
        };
        let listening = self.following_caret(0.1);
        let gaze_x = if listening {
            intent.looking_at.x.clamp(-1., 1.)
        } else {
            0.
        };
        let entrance = self.entrance();
        let awake = entrance.map_or(1., |e| e.awaken);
        let weight = entrance.map_or(1., |e| e.gesture_weight);
        let rest_y = if self.sleeping() {
            5.
        } else if intent.asking() && self.focus_age() < DECISION_GLANCE + 0.1 {
            if self.focus_age() < 0.1 { 0. } else { 1.5 }
        } else if curious {
            -3.
        } else if concerned {
            3.
        } else if intent.activity == Activity::Paused {
            7.
        } else if intent.activity == Activity::Stopped {
            2.
        } else if listening {
            3.
        } else if thinking {
            -1.5
        } else {
            0.
        };
        let lean = if self.sleeping() {
            -6.
        } else if intent.asking() {
            if self.focus_age() < 0.1 {
                0.
            } else if self.focus_age() < DECISION_GLANCE + 0.1 {
                9. * direction
            } else {
                5. * direction
            }
        } else if curious {
            11. * direction
        } else if concerned {
            -7.
        } else if intent.expression == Expression::Happy {
            -3.
        } else if thinking {
            5. * direction
        } else if listening {
            gaze_x * 5.
        } else {
            0.
        };
        let rotation = lean * awake
            + action.rotation * weight * gesture_direction
            + entrance.map_or(0., |e| e.tilt)
            + shift * 1.6
            // Leaning into a trip across the window.
            + (self.transport.0 * 0.006).clamp(-12., 12.);
        Pose {
            x: gaze_x * 2. * awake
                + action.x * weight * gesture_direction
                + entrance.map_or(0., |e| e.sway)
                + shift * 1.2,
            y: (rest_y - shift * 1.8) * awake + action.y * weight,
            rotation: if working {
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
        let cue = self.cue.as_ref().map(|c| c.action);
        let curious = intent.expression == Expression::Curious;
        let concerned = intent.expression == Expression::Concerned
            || (intent.expression == Expression::Asleep && cue == Some(Action::Concern));
        let happy = intent.expression == Expression::Happy
            || (intent.expression == Expression::Asleep && cue == Some(Action::Celebrate));
        let attention = if self.watching_agent() {
            Gaze { x: 0.95, y: 0.95 }
        } else {
            self.attention()
        };
        let direction = self.attention_direction();
        let waiting = intent.asking() && self.focus_age() >= DECISION_GLANCE;
        let listening = self.following_caret(0.);
        let scanning = self.reading_tool();
        let nod = self
            .cue
            .as_ref()
            .filter(|c| c.action == Action::Nod)
            .map_or(0., |c| {
                // Let the eyes lead the nod by a tenth of a second.
                let ahead = (self.progress(c) + 0.1 / c.action.duration()).min(1.);
                c.action.sample(ahead, c.strength).y.max(0.) / 6.5
            });
        let early = self
            .cue
            .as_ref()
            .map_or(0., |c| (self.progress(c) / 0.35).clamp(0., 1.));
        let retained = if self.lingering_happy() {
            let fade = ((self.happy_until - self.time) / 0.85).min(1.);
            self.happy_strength * fade * fade * (3. - 2. * fade)
        } else if cue == Some(Action::Celebrate) {
            let strength = self.cue.as_ref().map_or(1., |c| c.strength.clamp(0., 1.5));
            0.6 * strength * early * early * (3. - 2. * early)
        } else {
            0.
        };
        let joy = pose.joy.max(retained);
        let smiling_eyes = self.cue.as_ref().is_some_and(|c| {
            c.action == Action::Celebrate && (0.12..0.74).contains(&self.progress(c))
        });
        let cheerful = !concerned && !sleeping;
        let surprised = matches!(cue, Some(Action::Flinch | Action::Peek));
        let considering =
            intent.activity == Activity::Working && !scanning && !self.watching_agent();
        let (ax, ay) = (attention.x.clamp(-1., 1.), attention.y.clamp(-1., 1.));
        FaceTargets([
            // x: where the face sits on the sheet
            (self.transport.0 * 0.002).clamp(-2., 2.)
                + ax * 4.
                + if sleeping {
                    -6. / 7. * 0.8
                } else if curious && !waiting {
                    3. * direction
                } else {
                    0.
                },
            // y
            ay * 4.
                + if sleeping {
                    3.
                } else if curious && !waiting {
                    1.
                } else if considering {
                    -1.5
                } else {
                    0.
                },
            // gaze x: the eyes within the face
            ax * if scanning || listening { 3. } else { 1.5 },
            // gaze y
            ay * if listening { 2.4 } else { 1.6 } + nod * 0.9,
            // eye width
            if curious { 1.08 } else { 1. } + joy * 0.13,
            // eye height
            (if sleeping {
                0.12
            } else if curious {
                1.13
            } else if concerned {
                0.8
            } else if intent.activity == Activity::Paused {
                0.52
            } else if surprised {
                1.12
            } else if considering {
                0.94
            } else if happy {
                0.89
            } else {
                1.
            }) * (1. - joy * 0.32)
                * if listening { 0.92 } else { 1. },
            // smile
            if sleeping {
                0.25
            } else if concerned {
                -0.85
            } else if !happy && matches!(intent.activity, Activity::Stopped | Activity::Paused) {
                0.
            } else {
                (if happy {
                    1.1
                } else if waiting {
                    0.7
                } else if curious || considering || scanning {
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
            (if waiting {
                0.5
            } else if curious {
                1.
            } else if considering {
                0.55
            } else if listening {
                0.4
            } else {
                0.
            }) * direction,
            if scanning { 1. } else { 0. },
            if sleeping { 1. } else { 0. },
            // Cheek opacity follows the expression, independently of blinks.
            if cheerful {
                let warmth = if surprised {
                    0.6
                } else if happy {
                    0.4
                } else {
                    0.
                };
                0.12 + 0.37 * joy.max(warmth).min(1.)
            } else {
                0.06
            },
            if smiling_eyes { 1. } else { 0. },
            // smirk
            if cheerful { joy * 0.55 * direction } else { 0. },
        ])
    }

    fn paper_targets(&self) -> (f32, f32) {
        if self.reduced {
            return (0., 0.);
        }
        let bend = (if self.intent.asking() && self.focus_age() < 0.22 {
            0.
        } else if self.intent.expression == Expression::Curious {
            -4.5 * self.attention_direction()
        } else if self.following_caret(0.22) {
            -self.intent.looking_at.x.clamp(-1., 1.) * 2.
        } else {
            0.
        }) + (-self.body.rotation.velocity * 0.16
            - self.body.x.velocity * 0.4
            - self.transport_accel * 0.0002)
            .clamp(-9., 9.);
        let curl = (self.body.y.velocity * 0.065 + self.body.sy.velocity * 8.).clamp(-5.5, 5.5);
        (bend, curl)
    }

    /// Move the simulation on by `delta` seconds.
    pub(crate) fn advance(&mut self, delta: f32) {
        if self.reduced {
            return;
        }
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
                .is_some_and(|(at, welcome)| self.time - at >= welcome.duration())
            {
                self.entered_at = None;
            }
            let busy = self.cue.is_some() || self.lingering_happy() || self.entered_at.is_some();
            let settling = !self.intent.tool && self.focus_age() < 0.65;
            if let Some((id, action)) = self
                .beats
                .next(self.time, busy || settling || self.watching_agent())
            {
                self.react(&id, action, 1.);
            }
            self.schedule_idle(busy);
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
            let plan = self.fold_plan(&target);
            match self.entrance() {
                // The entrance's unfolding follows its own timing exactly.
                Some(e) if e.unfolded < 0.97 => self.paper.hold(half_fold(e.unfolded)),
                _ => self.paper.step(&plan, dt),
            }
            let face = self.face_targets(&target);
            for (spring, goal) in self.face.springs().into_iter().zip(face.0) {
                spring.step(goal, dt, spring::FACE);
            }
            if busy {
                self.blinks.defer(self.time + 0.8);
            }
            let resting = self.moving() && !busy;
            let closing = self.blinks.closing(self.time, resting, &mut self.rng);
            let (goal, settings) = if closing {
                (0.08, spring::BLINK_CLOSE)
            } else {
                (1., spring::BLINK_OPEN)
            };
            self.blink.step(goal, dt, settings);
            let attention = self.attention();
            self.look.0.step(attention.x, dt, spring::LOOK);
            self.look.1.step(attention.y, dt, spring::LOOK);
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
        let attention = self.attention();
        self.look.0.settle(attention.x);
        self.look.1.settle(attention.y);
        self.contact = Body::default();
        let plan = self.fold_plan(&target);
        self.paper.settle(&plan);
    }

    /// Whether anything is still moving, so the view keeps drawing frames.
    pub(crate) fn active(&self) -> bool {
        if self.reduced {
            return false;
        }
        if self.time < self.touch_attention_until
            || self.entered_at.is_some()
            || self.transport != (0., 0.)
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
            || !self.look.0.near(self.attention().x, 0.01)
            || !self.look.1.near(self.attention().y, 0.01)
            || self.paper.moving()
            || [self.contact.x, self.contact.y, self.contact.rotation]
                .iter()
                .any(|dent| !dent.near(0., 0.002))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noticing_an_agent_only_moves_the_face_and_yields_to_a_question() {
        let mut m = Motion::new(
            Intent {
                activity: Activity::Working,
                looking_at: Gaze { x: 0.32, y: -0.8 },
                ..Intent::default()
            },
            0,
        );
        let body = m.pose();
        m.notice_agent();
        run(&mut m, 0.25);
        assert!(m.face.gaze_y.position > 1. && m.face.x.position > 3.);
        assert_eq!(m.pose(), body);
        run(&mut m, 0.55);
        assert!(m.face.gaze_y.position < -1. && !m.watching_agent());
        m.notice_agent();
        m.set_intent(Intent {
            activity: Activity::Waiting,
            attentive: true,
            expression: Expression::Curious,
            ..Intent::default()
        });
        m.notice_agent();
        assert!(!m.watching_agent());
        m.set_intent(Intent {
            activity: Activity::Waiting,
            ..Intent::default()
        });
        m.set_reduced(true);
        m.notice_agent();
        assert!(!m.watching_agent());
    }

    #[test]
    fn asking_glances_at_the_decision_then_holds_eye_contact() {
        let mut m = Motion::new(Intent::default(), 0);
        let asking = Intent {
            activity: Activity::Waiting,
            expression: Expression::Curious,
            attentive: true,
            looking_at: Gaze { x: 0.75, y: 0.65 },
            ..Intent::default()
        };
        m.set_intent(asking.clone());
        run(&mut m, 0.0834);
        assert!(m.face.x.position > 1. && m.face.y.position > 0.5);
        assert_eq!(m.body.rotation.position, 0.);
        run(&mut m, 0.6);
        assert!(m.look().x > 0.7 && m.look().y > 0.6);
        assert!(m.body.rotation.position > 8.);
        run(&mut m, 1.5);
        assert!(m.face.x.near(0., 0.01) && m.face.y.near(0., 0.01));
        assert!(m.body.rotation.near(5., 0.01));
        for _ in 0..360 {
            m.set_intent(asking.clone());
            m.advance(1. / 60.);
            assert_eq!(m.attention(), Gaze::default());
        }
        m.set_intent(Intent::default());
        m.set_reduced(true);
        m.set_intent(asking);
        assert_eq!(m.look(), Gaze::default());
        assert!(!m.active());
    }

    #[test]
    fn listening_returns_to_eye_contact_even_while_the_composer_has_focus() {
        let mut m = Motion::new(Intent::default(), 0);
        let mut typed = Intent {
            attentive: true,
            composer_edit: 1,
            looking_at: Gaze { x: -0.8, y: 0.7 },
            ..Intent::default()
        };
        m.set_intent(typed.clone());
        run(&mut m, 0.0834);
        assert!(m.face.gaze_x.position < -0.7);
        assert_eq!(m.body.rotation.position, 0.);
        run(&mut m, 0.6);
        assert!(m.body.rotation.position < -3.);
        // A replacement at the same column is still typing.
        typed.composer_edit += 1;
        m.set_intent(typed.clone());
        run(&mut m, 0.5);
        assert!(m.look().x < -0.7);
        for _ in 0..90 {
            m.set_intent(typed.clone());
            m.advance(1. / 60.);
        }
        assert!(m.look().x.abs() < 0.01 && m.look().y.abs() < 0.01);
        assert!(m.body.rotation.near(0., 0.01));
        typed.composer_edit += 1;
        m.set_intent(typed);
        run(&mut m, 0.5);
        assert!(m.look().x < -0.7);
    }

    #[test]
    fn reading_along_turns_smoothly_and_keeps_its_corner() {
        let mut m = Motion::new(Intent::default(), 0);
        let read = |x: f32| Intent {
            attentive: true,
            looking_at: Gaze { x, y: 0.8 },
            ..Intent::default()
        };
        m.set_intent(read(-1.));
        for _ in 0..240 {
            m.advance(1. / 120.);
        }
        let corner = |m: &Motion| {
            m.folds()
                .iter()
                .filter(|f| f.open < 0.9)
                .map(|f| f.place)
                .collect::<Vec<_>>()
        };
        let start = corner(&m);
        assert_eq!(start, vec![Place::TopRight]);
        // Type two lines: the caret walks right a character at a time, then wraps.
        let mut last = m.look();
        for frame in 0..(2 * 40 * 15) {
            if frame % 15 == 0 {
                let column = (frame / 15) % 40;
                m.set_intent(read(-1. + 2. * column as f32 / 39.));
            }
            m.advance(1. / 120.);
            let look = m.look();
            assert!(
                (look.x - last.x).abs() < 0.06,
                "the turn jumped at frame {frame}: {} to {}",
                last.x,
                look.x
            );
            last = look;
            assert_eq!(corner(&m), start, "the corner changed at frame {frame}");
        }
        // Done reading, attention elsewhere turns it freely again.
        m.set_intent(Intent {
            expression: Expression::Curious,
            looking_at: Gaze { x: 0.8, y: -0.5 },
            ..Intent::default()
        });
        for _ in 0..480 {
            m.advance(1. / 120.);
        }
        assert_eq!(corner(&m), vec![Place::TopRight]);
    }

    fn run(motion: &mut Motion, seconds: f32) {
        for _ in 0..(seconds * 60.) as usize {
            motion.advance(1. / 60.);
        }
    }

    #[test]
    fn idle_gestures_leave_room_for_stillness_and_stop_when_frozen() {
        let mut motion = Motion::new(Intent::default(), 0);
        let start = (motion.pose(), motion.paper(), motion.folds(), motion.blink);
        for _ in 0..180 {
            motion.advance(1. / 60.);
            assert_eq!(
                (motion.pose(), motion.paper(), motion.folds(), motion.blink),
                start
            );
        }
        let (mut closed, mut shifted, mut perked) = (false, false, false);
        for _ in 0..(18 * 60) {
            motion.advance(1. / 60.);
            let blinking = motion.blink.position < 0.5;
            let shifting = motion.body.y.position < -1.;
            let perking = motion.folds()[0].first > 14.;
            assert!(u8::from(blinking) + u8::from(shifting) + u8::from(perking) <= 1);
            closed |= blinking;
            shifted |= shifting;
            perked |= perking;
        }
        assert!(shifted && closed && perked && motion.active());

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
    fn success_hops_once_with_smiling_eyes_then_lingers_and_settles() {
        let mut m = Motion::new(Intent::default(), 0);
        m.set_intent(Intent {
            activity: Activity::Stopped,
            frozen: true,
            expression: Expression::Happy,
            ..Intent::default()
        });
        m.react("answer", Action::Celebrate, 1.);
        let mut airborne = false;
        let mut hops = 0;
        for _ in 0..60 {
            m.advance(1. / 60.);
            let lifted = m.body.y.position < -3.;
            if lifted {
                assert!(m.face.smiling_eyes.position > 0.9);
                hops += usize::from(!airborne);
            }
            airborne = lifted;
            assert!(m.body.y.position >= -8.);
        }
        assert_eq!(hops, 1);
        assert!(m.face.smiling_eyes.position < 0.05);
        assert!(m.face.smile.position > 1.3 && m.face.cheeks.position > 0.3);
        run(&mut m, 2.);
        assert!(!m.active());
        assert!(m.face.smile.near(1.1, 0.01));
        assert_eq!(m.folds()[0].first, 10.);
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
        assert!(highest < -8., "{highest}");
    }

    #[test]
    fn thinking_looks_up_then_tilts_then_settles_until_progress() {
        let mut m = Motion::new(Intent::default(), 0);
        m.set_intent(Intent {
            activity: Activity::Working,
            looking_at: Gaze { x: 0.32, y: -0.8 },
            work: Some(Work {
                identity: "think".into(),
                progress: 1,
            }),
            ..Intent::default()
        });
        run(&mut m, 0.0834);
        assert!(m.face.gaze_y.position < -0.4);
        assert_eq!(m.body.rotation.position, 0.);
        run(&mut m, 0.117);
        assert!(m.body.rotation.position > 1.);
        assert_eq!(m.folds()[0].first, 12.);
        run(&mut m, 1.8);
        assert!(m.body.rotation.near(5., 0.01));
        assert!((m.folds()[0].first - 17.).abs() < 0.01);
        let held = m.pose();
        for _ in 0..(10 * 60) {
            m.advance(1. / 60.);
            assert_eq!(m.pose(), held);
            assert_eq!(m.playing(), None);
        }
    }

    #[test]
    fn progress_queues_one_nod() {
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
    fn reading_holds_between_fixations_and_blinks_on_the_line_break() {
        let mut m = Motion::new(
            Intent {
                activity: Activity::Working,
                tool: true,
                ..Intent::default()
            },
            0,
        );
        m.react("read", Action::Scan, 1.);
        run(&mut m, 0.20);
        let left = m.face.gaze_x.position;
        assert!(left < -2.5);
        run(&mut m, 0.05);
        assert!((m.face.gaze_x.position - left).abs() < 0.15);
        run(&mut m, 0.20);
        assert!((-1.2..-0.7).contains(&m.face.gaze_x.position));
        run(&mut m, 0.45);
        assert!(m.face.gaze_x.position > 2. && m.blink.position > 0.95);
        run(&mut m, 0.12);
        assert!(m.blink.position < 0.4 && m.attention().x < 0.);
        run(&mut m, 0.2);
        assert!(m.face.gaze_x.position < -2. && m.face.gaze_y.position > 0.9);
        assert!(m.blink.position > 0.95);
        run(&mut m, 0.6);
        assert!(m.face.gaze_x.position > 1.5);
    }

    #[test]
    fn tools_prompt_a_scan_and_bursts_do_not_interrupt_it() {
        let working = |progress, tool| Intent {
            activity: Activity::Working,
            tool,
            work: Some(Work {
                identity: "7".into(),
                progress,
            }),
            ..Intent::default()
        };
        let mut m = Motion::new(working(1, false), 0);
        run(&mut m, 0.1);
        m.set_intent(working(2, true));
        run(&mut m, 0.15);
        assert_eq!(m.playing(), Some(Action::Scan));
        for n in 3..20 {
            m.set_intent(working(n, false));
            run(&mut m, 0.05);
            assert_eq!(m.playing(), Some(Action::Scan));
        }
        assert!(
            m.folds()
                .iter()
                .any(|f| f.place == Place::TopRight && f.first > 18.)
        );
        run(&mut m, 1.3);
        assert_eq!(m.playing(), Some(Action::Nod));
    }

    #[test]
    fn paused_paper_folds_then_stops_drawing_and_unfolds_on_stop() {
        let mut m = Motion::new(Intent::default(), 0);
        m.set_intent(Intent {
            activity: Activity::Paused,
            ..Intent::default()
        });
        run(&mut m, 3.);
        assert!(!m.active());
        assert!(m.folds().iter().any(|f| f.place == Place::Bottom));
        m.set_intent(Intent {
            activity: Activity::Stopped,
            frozen: true,
            ..Intent::default()
        });
        run(&mut m, 3.);
        assert!(!m.active());
        assert_eq!(m.folds(), Motion::new(Intent::default(), 0).folds());
        assert_eq!(m.face.smile.position, 0.);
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
    fn the_welcome_entrance_plays_once_and_wakes_into_idle() {
        let mut motion = Motion::new(Intent::default(), 0);
        assert!(motion.enter("chat-1", Welcome::First));
        assert!(!motion.enter("chat-1", Welcome::Repeat));
        run(&mut motion, 0.6);
        let falling = motion.entrance().unwrap();
        assert!(falling.height > 5. && falling.unfolded == 0.);
        assert_eq!(motion.folds().len(), 1, "it falls folded in half");
        run(&mut motion, 3.4);
        assert!(motion.entrance().is_none());
        assert!(motion.enter("chat-2", Welcome::Repeat));
        run(&mut motion, 1.4);
        assert!(motion.entrance().is_some_and(|e| e.eyes == 1.));
        run(&mut motion, 0.12);
        assert!(motion.entrance().is_none());
    }

    #[test]
    fn blush_warms_on_surprise_and_joy_then_fades() {
        let mut m = Motion::new(Intent::default(), 0);
        let rest = m.face.cheeks.position;
        assert!(rest < 0.15);
        m.poke(70., 50.);
        run(&mut m, 0.3);
        let surprised = m.face.cheeks.position;
        assert!(surprised > 2. * rest);
        run(&mut m, 1.);
        assert!(m.face.cheeks.near(rest, 0.01));
        m.react("success", Action::Celebrate, 1.);
        run(&mut m, 0.5);
        assert!(m.face.cheeks.position > surprised);
        m.set_intent(Intent {
            expression: Expression::Concerned,
            ..Intent::default()
        });
        run(&mut m, 0.5);
        assert!(m.face.cheeks.position < rest);
    }

    #[test]
    fn thinking_narrows_one_eye_on_the_side_away_from_the_gaze() {
        for x in [-0.5, 0.5] {
            let mut m = Motion::new(
                Intent {
                    activity: Activity::Working,
                    looking_at: Gaze { x, y: -0.8 },
                    ..Intent::default()
                },
                0,
            );
            assert_eq!(m.face.curiosity.position.signum(), x.signum());
            assert!((0.4..0.7).contains(&m.face.curiosity.position.abs()));
            m.set_intent(Intent {
                tool: true,
                ..m.intent.clone()
            });
            run(&mut m, 0.5);
            assert!(m.face.curiosity.near(0., 0.01));
        }
    }

    #[test]
    fn the_dog_ear_perks_up_and_relaxes_without_going_flat() {
        let mut m = Motion::new(Intent::default(), 0);
        let rest = m.folds()[0];
        assert_eq!(rest.place, Place::TopRight);
        for (expression, span) in [(Expression::Curious, 22.), (Expression::Happy, 10.)] {
            m.set_intent(Intent {
                expression,
                ..Intent::default()
            });
            for _ in 0..60 {
                m.advance(1. / 60.);
                let folds = m.folds();
                assert_eq!(folds.len(), 1);
                assert_eq!(folds[0].place, rest.place);
                assert!(folds[0].open < 0.5);
            }
            assert!((m.folds()[0].first - span).abs() < 0.1);
        }
    }

    #[test]
    fn moods_are_folds_and_a_clicked_corner_stays_folded() {
        let mut motion = Motion::new(Intent::default(), 0);
        motion.set_intent(Intent {
            expression: Expression::Asleep,
            ..Intent::default()
        });
        run(&mut motion, 2.);
        assert_eq!(
            motion.folds()[0].place,
            Place::Top,
            "asleep wears a nightcap fold"
        );
        let mut motion = Motion::new(Intent::default(), 0);
        motion.poke(104., 28.);
        run(&mut motion, 2.);
        let folds = motion.folds();
        assert!(
            folds
                .iter()
                .any(|f| f.place == Place::TopRight && f.open < 0.2),
            "{folds:?}"
        );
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
