//! Respond to meaningful progress after a short coalescing window. Only the
//! quiet thinking tilt runs on a timer when no progress arrives.
use super::gestures::Action;

/// The run Nori is working on, and how far it has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Work {
    pub identity: String,
    pub progress: u64,
}

const RESPONSE_DELAY: f32 = 0.12;
const MIN_INTERVAL: f32 = 2.1;

#[derive(Default)]
pub(crate) struct WorkingBeats {
    identity: Option<String>,
    progress: Option<u64>,
    tool: bool,
    enabled: bool,
    random: u32,
    available_at: f32,
    serial: u64,
    pending: Option<Action>,
    next_at: f32,
}

impl WorkingBeats {
    fn delay(&mut self) -> f32 {
        self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
        5. + self.random as f32 / 4294967296. * 3.
    }

    pub(crate) fn update(&mut self, work: Option<&Work>, active: bool, tool: bool, time: f32) {
        let identity = work.map(|w| w.identity.clone());
        if identity != self.identity {
            // Each run gets its own, repeatable rhythm.
            let mut hash: u32 = 2166136261;
            for byte in identity.as_deref().unwrap_or("").bytes() {
                hash = (hash ^ u32::from(byte)).wrapping_mul(16777619);
            }
            self.identity = identity;
            self.random = hash;
            self.available_at = time;
            self.enabled = false;
        }
        match work {
            Some(_) if active && !self.enabled => {
                self.enabled = true;
                self.pending = tool.then_some(Action::Scan);
                self.available_at = time;
                self.next_at = time + if tool { RESPONSE_DELAY } else { self.delay() };
            }
            Some(w) if active => {
                if Some(w.progress) != self.progress || tool != self.tool {
                    // Give tool calls priority without postponing an earlier cue.
                    self.next_at = self
                        .next_at
                        .min((time + RESPONSE_DELAY).max(self.available_at));
                    if tool {
                        self.pending = Some(Action::Scan);
                    } else if self.pending != Some(Action::Scan) {
                        self.pending = Some(Action::Nod);
                    }
                }
            }
            _ => {
                self.enabled = false;
                self.pending = None;
                self.next_at = f32::INFINITY;
            }
        }
        self.progress = work.map(|w| w.progress);
        self.tool = tool;
    }

    /// The beat due at `time`, unless Nori is `busy` with another move.
    pub(crate) fn next(&mut self, time: f32, busy: bool) -> Option<(String, Action)> {
        if !self.enabled || busy || time < self.next_at {
            return None;
        }
        let action = self.pending.take().unwrap_or(Action::Tilt);
        self.available_at = time + MIN_INTERVAL;
        self.next_at = time + self.delay();
        self.serial += 1;
        let id = format!(
            "work:{}:{}",
            self.identity.as_deref().unwrap_or(""),
            self.serial
        );
        Some((id, action))
    }
}
