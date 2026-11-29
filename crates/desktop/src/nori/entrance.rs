//! The welcome entrance: Nori peeks over an edge, looks one way and the
//! other, meets the person's eye, then crouches and springs up into view.

pub(crate) const DURATION: f32 = 5.2;
/// The edge Nori hides behind, in sheet units, until it springs out.
pub(crate) const EDGE: f32 = 128.;

fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let t = ((value - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Look, hold, look the other way a little longer, then back to centre.
fn glance(time: f32) -> f32 {
    -smooth(0.82, 1.1, time) + 2. * smooth(1.62, 2., time) - smooth(2.62, 2.88, time)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Entrance {
    /// How far below its place Nori is, in sheet units.
    pub feed: f32,
    pub gaze: f32,
    pub head: f32,
    pub surprise: f32,
    pub sx: f32,
    pub sy: f32,
    pub joy: f32,
    /// How much of the usual float and lean has woken up.
    pub awaken: f32,
    /// How much gestures show through.
    pub gesture_weight: f32,
    pub mouth: f32,
    pub sway: f32,
    pub lift: f32,
    pub tilt: f32,
    /// Whether the edge still hides what is below it.
    pub occluded: bool,
    /// How far the flaps have unfolded from the tucked shape Nori peeks in.
    pub unfolded: f32,
}

pub(crate) fn pose(elapsed: f32) -> Entrance {
    let peek = smooth(0.02, 0.56, elapsed);
    let reveal = smooth(3.7, 4.22, elapsed);
    let settle = smooth(4.22, 4.95, elapsed);
    let head = glance(elapsed - 0.12);
    let anticipation = smooth(3.28, 3.52, elapsed) * (1. - smooth(3.52, 3.78, elapsed));
    let launch = smooth(3.7, 3.96, elapsed) * (1. - smooth(3.96, 4.35, elapsed));
    let landing = smooth(4.43, 4.6, elapsed) * (1. - smooth(4.6, 4.82, elapsed));
    let rebound = smooth(4.77, 4.92, elapsed) * (1. - smooth(4.92, 5.16, elapsed));
    Entrance {
        // Lift the eyes clear of the edge (Nori's face sits lower on its sheet
        // than Boo's), then crouch and spring into view.
        feed: 105. - 77. * peek - 4. * head * head + 9. * anticipation - 41. * reveal
            + 13. * settle,
        gaze: glance(elapsed),
        head,
        surprise: smooth(3.02, 3.16, elapsed) * (1. - smooth(3.25, 3.42, elapsed)),
        sx: 1. + 0.2 * anticipation - 0.13 * launch + 0.12 * landing - 0.035 * rebound,
        sy: 1. - 0.22 * anticipation + 0.22 * launch - 0.13 * landing + 0.055 * rebound,
        joy: 0.45 * launch + 0.18 * landing,
        awaken: smooth(3.85, DURATION, elapsed),
        gesture_weight: 0.35 * smooth(0.32, 0.62, elapsed) + 0.65 * smooth(3.65, 4.5, elapsed),
        mouth: smooth(3.7, 3.92, elapsed),
        sway: -5. * anticipation + 4. * launch - 3. * landing + rebound,
        lift: 5. * landing - 2. * rebound,
        tilt: -4. * anticipation + 8. * launch - 5. * landing + 1.8 * rebound,
        occluded: elapsed < 4.28,
        unfolded: smooth(3.7, 4.4, elapsed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nori_starts_hidden_peeks_then_lands_in_place() {
        assert!(pose(0.).feed > 100.);
        let peeking = pose(2.);
        assert!((20. ..35.).contains(&peeking.feed) && peeking.occluded);
        let done = pose(DURATION);
        assert!(done.feed.abs() < 0.5 && !done.occluded && (done.awaken - 1.).abs() < 1e-6);
    }
}
