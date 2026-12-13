//! When the eyes close. The character integrates the eyelid spring.
use super::{gestures::Action, motion::Rng};

pub(crate) struct BlinkSchedule {
    next_at: f32,
    until: f32,
    cue_at: f32,
}

impl BlinkSchedule {
    pub(crate) fn new(rng: &mut Rng) -> Self {
        Self {
            next_at: 3.4 + rng.next() * 1.4,
            until: 0.,
            cue_at: f32::INFINITY,
        }
    }
    /// Blink as part of `action`, if that move has a blink.
    pub(crate) fn react(&mut self, action: Action, time: f32) {
        self.cue_at = action.blink().map_or(f32::INFINITY, |delay| time + delay);
    }
    pub(crate) fn cancel_cue(&mut self) {
        self.cue_at = f32::INFINITY;
    }
    pub(crate) fn close_until(&mut self, time: f32) {
        self.until = self.until.max(time);
    }
    pub(crate) fn reset(&mut self) {
        self.until = 0.;
        self.cancel_cue();
    }
    /// Give a gesture time to settle before the next spontaneous blink.
    pub(crate) fn defer(&mut self, until: f32) {
        self.next_at = self.next_at.max(until);
    }

    /// Whether the eyes should be closing at `time`. `resting` allows the
    /// idle blinks every few seconds, sometimes doubled.
    pub(crate) fn closing(&mut self, time: f32, resting: bool, rng: &mut Rng) -> bool {
        let reaction = time >= self.cue_at;
        if reaction || (resting && time >= self.next_at) {
            self.cue_at = f32::INFINITY;
            self.until = self.until.max(time + 0.12);
            // Leave room for the gentle reopen before an occasional second blink.
            self.next_at = time
                + if !reaction && rng.next() < 0.12 {
                    0.48
                } else {
                    3.8 + rng.next() * 3.4
                };
        }
        time < self.until
    }
}
