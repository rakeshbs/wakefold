//! The welcome entrance: the sheet arrives folded in half, drifting down like
//! a falling piece of paper, swaying and tilting. It lands softly, opens
//! inward, then wakes with a blink and a little greeting.

const DURATION: f32 = 3.7;

#[derive(Clone, Copy)]
pub(crate) enum Welcome {
    First,
    Repeat,
}

impl Welcome {
    pub(super) fn duration(self) -> f32 {
        match self {
            Self::First => DURATION,
            Self::Repeat => 1.5,
        }
    }

    pub(super) fn sample(self, elapsed: f32) -> Entrance {
        let mut frame = pose(elapsed * DURATION / self.duration());
        if matches!(self, Self::Repeat) {
            // Shorter fall keeps the quick greeting gentle.
            frame.height *= 0.4;
            frame.sway *= 0.45;
            frame.tilt *= 0.5;
        }
        frame
    }
}

fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let t = ((value - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Entrance {
    /// How far above its place the sheet still is, in sheet units.
    pub height: f32,
    pub sway: f32,
    pub tilt: f32,
    /// A turn about the vertical, as paper tumbles while it falls.
    pub yaw: f32,
    pub sx: f32,
    pub sy: f32,
    pub joy: f32,
    /// How much of the usual float and lean has woken up.
    pub awaken: f32,
    /// How much gestures show through.
    pub gesture_weight: f32,
    /// How far the sheet has opened out of its half fold.
    pub unfolded: f32,
    /// How open the eyes are.
    pub eyes: f32,
}

pub(crate) fn pose(elapsed: f32) -> Entrance {
    let fall = smooth(0., 1.35, elapsed);
    let land = smooth(1.3, 1.45, elapsed) * (1. - smooth(1.45, 1.7, elapsed));
    let drift = 1. - fall;
    let hop = smooth(2.95, 3.2, elapsed) * (1. - smooth(3.2, 3.55, elapsed));
    Entrance {
        height: 150. * drift * drift + 6. * hop,
        sway: (elapsed * 4.2).sin() * 14. * drift,
        tilt: (elapsed * 4.2).cos() * 16. * drift,
        yaw: (elapsed * 4.2 + 0.8).sin() * 0.35 * drift,
        sx: 1. + 0.1 * land - 0.05 * hop,
        sy: 1. - 0.1 * land + 0.07 * hop,
        joy: 0.3 * hop,
        awaken: smooth(3.1, DURATION, elapsed),
        gesture_weight: smooth(2.9, 3.4, elapsed),
        unfolded: smooth(1.7, 2.6, elapsed),
        eyes: smooth(2.7, 2.95, elapsed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sheet_falls_folded_then_opens_and_wakes() {
        let start = pose(0.);
        assert!(start.height > 140. && start.unfolded == 0. && start.eyes == 0.);
        let landed = pose(1.6);
        assert!(
            landed.height < 1. && landed.unfolded == 0.,
            "lands still folded"
        );
        let open = pose(2.65);
        assert!(
            open.unfolded > 0.99 && open.eyes < 0.1,
            "opens before waking"
        );
        let done = pose(DURATION);
        assert!(done.height.abs() < 1e-3 && done.eyes == 1. && (done.awaken - 1.).abs() < 1e-6);
    }
}
