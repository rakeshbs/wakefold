//! Short keyframed body moves. Each moves, turns, squashes and stretches the
//! body and can add joy to the face; the character blends it over its
//! current state instead of replacing that state.

/// A body offset in sheet units, a turn in degrees, a scale, and joy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pose {
    pub x: f32,
    pub y: f32,
    pub rotation: f32,
    pub sx: f32,
    pub sy: f32,
    pub joy: f32,
}

impl Pose {
    pub(crate) const NEUTRAL: Self = Self {
        x: 0.,
        y: 0.,
        rotation: 0.,
        sx: 1.,
        sy: 1.,
        joy: 0.,
    };
}

/// Nori's keyframed moves for work, reactions, and touch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub(crate) enum Action {
    Greet,
    Acknowledge,
    Resume,
    Celebrate,
    Peek,
    Settle,
    Concern,
    Boop,
    Wiggle,
    Stretch,
    Dangle,
    Flinch,
    Ripple,
    Nudge,
    Flick,
    Curl,
    Nod,
    Scan,
}

/// time, x, y, rotation, sx, sy, joy
type Frame = [f32; 7];
const N: Frame = [0., 0., 0., 0., 1., 1., 0.];
const END: Frame = [1., 0., 0., 0., 1., 1., 0.];

/// Seconds into the scan when the gaze returns to the start of the next line.
const LINE_BREAK: f32 = 1.;

impl Action {
    /// How long the move lasts, in seconds, and its keyframes.
    fn timeline(self) -> (f32, &'static [Frame]) {
        use Action::*;
        match self {
            Nod => (
                1.3,
                &[
                    N,
                    [0.28, 0., 6.5, -2., 1., 1., 0.1],
                    [0.43, 0., 6.5, -2., 1., 1., 0.1],
                    [0.72, 0., -1.5, 0.6, 1., 1., 0.25],
                    END,
                ],
            ),
            Scan => (
                1.9,
                &[
                    N,
                    [0.08, 0., 0., 0., 1., 1., 0.],
                    [0.19, -0.5, 1., -2.8, 1., 1., 0.],
                    [0.50, 0.5, 1., 2.4, 1., 1., 0.],
                    [0.64, -0.5, 2., -2.6, 1., 1., 0.],
                    [0.89, 0.5, 1.5, 1.8, 1., 1., 0.],
                    END,
                ],
            ),
            Flinch => (
                0.6,
                &[
                    N,
                    [0.2, 0., 1., 0., 1.025, 0.975, 0.],
                    [0.55, 0., -2., 0., 1., 1., 0.25],
                    END,
                ],
            ),
            Ripple => (
                0.7,
                &[
                    N,
                    [0.3, 0., 1., 0., 1.04, 0.96, 0.3],
                    [0.6, 0., -2., 0., 1., 1., 0.5],
                    END,
                ],
            ),
            Nudge => (0.65, &[N, [0.35, 0., 0., 0., 1., 1., 0.25], END]),
            Flick => (0.6, &[N, [0.3, 0., -2., 0., 1., 1., 0.3], END]),
            Curl => (0.7, &[N, [0.4, 0., 0., 0., 1., 1., 0.4], END]),
            Boop => (
                0.8,
                &[
                    N,
                    [0.18, 0., 3., -3., 1.15, 0.83, 0.3],
                    [0.45, 0., -12., 5., 0.93, 1.12, 0.8],
                    [0.72, 0., 1., -2., 1.04, 0.97, 0.4],
                    END,
                ],
            ),
            Wiggle => (
                1.05,
                &[
                    N,
                    [0.2, -3., -2., -14., 1.06, 0.96, 0.4],
                    [0.42, 3., -4., 14., 0.97, 1.04, 0.7],
                    [0.64, -2., -2., -9., 1.03, 0.98, 0.5],
                    [0.82, 1., 0., 4., 1., 1., 0.2],
                    END,
                ],
            ),
            Stretch => (
                1.15,
                &[
                    N,
                    [0.2, 0., 2., -4., 1.1, 0.88, 0.2],
                    [0.48, 0., -8., 3., 0.88, 1.19, 0.6],
                    [0.7, 0., 0., -2., 1.08, 0.93, 0.4],
                    END,
                ],
            ),
            Dangle => (
                1.2,
                &[
                    N,
                    [0.18, -2., 2., -11., 0.94, 1.1, 0.1],
                    [0.4, 2., 3., 13., 0.92, 1.13, 0.35],
                    [0.64, -1., 2., -8., 0.97, 1.05, 0.5],
                    END,
                ],
            ),
            Greet => (
                1.25,
                &[
                    N,
                    [0.16, 0., 4., 2., 1.13, 0.84, 0.2],
                    [0.38, -4., -11., -7., 0.91, 1.14, 0.65],
                    [0.62, 3., -3., 4., 1.05, 0.96, 0.4],
                    [0.84, -1., 1., -2., 1.02, 0.98, 0.1],
                    END,
                ],
            ),
            Acknowledge => (
                0.7,
                &[
                    N,
                    [0.16, 0., 0., 0., 1., 1., 0.],
                    [0.42, 0., 2., 0., 1.04, 0.96, 0.05],
                    [0.7, 0., -1., 0., 0.99, 1.01, 0.12],
                    END,
                ],
            ),
            Resume => (
                1.1,
                &[
                    N,
                    [0.18, 0., 4., -5., 1.12, 0.84, 0.1],
                    [0.45, 0., -13., 5., 0.88, 1.19, 0.45],
                    [0.72, 0., 1., -3., 1.06, 0.94, 0.15],
                    END,
                ],
            ),
            Celebrate => (
                0.84,
                &[
                    N,
                    [0.16, 0., 4., -1.5, 1.09, 0.9, 0.2],
                    [0.32, 0., -8., 2., 0.97, 1.05, 0.85],
                    [0.43, 0., -11., 4., 0.98, 1.04, 1.],
                    [0.54, 0., -8., 3., 1., 1., 1.],
                    [0.72, 0., 2., -0.5, 1.05, 0.95, 0.8],
                    END,
                ],
            ),
            Peek => (
                1.2,
                &[
                    N,
                    [0.15, -2., 2., -3., 1.04, 0.96, 0.],
                    [0.38, 6., -5., 12., 1.04, 1.02, 0.3],
                    [0.6, 6., -5., 12., 1.04, 1.02, 0.3],
                    [0.82, -1., 1., -3., 1.02, 0.99, 0.],
                    END,
                ],
            ),
            Settle => (
                0.85,
                &[
                    N,
                    [0.28, 0., 4., 4., 1.06, 0.94, 0.],
                    [0.6, 0., -2., -2., 0.99, 1.025, 0.],
                    END,
                ],
            ),
            Concern => (
                0.95,
                &[
                    N,
                    [0.24, 0., -3., 5., 0.99, 1.02, 0.],
                    [0.55, 0., 3., -4., 1.03, 0.96, 0.],
                    END,
                ],
            ),
        }
    }

    pub(crate) fn duration(self) -> f32 {
        self.timeline().0
    }

    /// Fixations in reading order. The eyes' springs ease each short jump
    /// while the slower body follows the overall direction of each line.
    pub(crate) fn fixation(self, elapsed: f32) -> Option<(f32, f32)> {
        if self != Self::Scan {
            return None;
        }
        Some(match elapsed {
            t if t < 0.27 => (-0.92, 0.04),
            t if t < 0.52 => (-0.3, 0.04),
            t if t < 0.76 => (0.35, 0.04),
            t if t < LINE_BREAK => (0.9, 0.04),
            t if t < 1.31 => (-0.84, 0.68),
            t if t < 1.60 => (-0.12, 0.68),
            _ => (0.6, 0.68),
        })
    }

    /// When this move closes the eyes for a short blink, in seconds.
    pub(crate) fn blink(self) -> Option<f32> {
        match self {
            Action::Greet => Some(0.08),
            Action::Nod => Some(0.12),
            Action::Scan => Some(LINE_BREAK - 0.07),
            Action::Settle => Some(0.16),
            _ => None,
        }
    }

    /// The pose `progress` (0 to 1) of the way through, scaled by `strength`.
    pub(crate) fn sample(self, progress: f32, strength: f32) -> Pose {
        let frames = self.timeline().1;
        let right = frames
            .iter()
            .position(|f| f[0] >= progress)
            .unwrap_or(frames.len() - 1)
            .max(1);
        let (a, b) = (frames[right - 1], frames[right]);
        let t = ((progress - a[0]) / (b[0] - a[0])).clamp(0., 1.);
        let smooth = t * t * (3. - 2. * t);
        let mix = |i: usize| a[i] + (b[i] - a[i]) * smooth;
        Pose {
            x: mix(1) * strength,
            y: mix(2) * strength,
            rotation: mix(3) * strength,
            sx: 1. + (mix(4) - 1.) * strength,
            sy: 1. + (mix(5) - 1.) * strength,
            joy: mix(6) * strength,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_start_and_end_neutral_and_peak_between() {
        let celebrate = Action::Celebrate;
        assert_eq!(celebrate.sample(0., 1.), Pose::NEUTRAL);
        assert_eq!(celebrate.sample(1., 1.), Pose::NEUTRAL);
        let peak = celebrate.sample(0.43, 1.);
        assert_eq!((peak.y, peak.joy), (-11., 1.));
        // Strength scales the offsets around a neutral scale.
        assert!((celebrate.sample(0.43, 0.5).sy - 1.02).abs() < 1e-6);
    }
}
