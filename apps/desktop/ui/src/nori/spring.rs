//! Damped springs, integrated in small fixed substeps by [`super::motion`].

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Settings {
    pub mass: f32,
    pub stiffness: f32,
    pub damping: f32,
}

const fn settings(mass: f32, stiffness: f32, damping: f32) -> Settings {
    Settings {
        mass,
        stiffness,
        damping,
    }
}

/// The body's float, lean and gestures.
pub(crate) const BODY: Settings = settings(1., 155., 19.);
/// Squash and stretch, quicker than the body.
pub(crate) const STRETCH: Settings = settings(1., 330., 23.);
/// The face: where it sits, its eyes and mouth.
pub(crate) const FACE: Settings = settings(1., 310., 30.);
/// The sheet bending and curling as the body moves.
pub(crate) const PAPER: Settings = settings(0.9, 100., 16.);
/// Where Nori looks: critically damped, so its turn eases without a wobble.
pub(crate) const LOOK: Settings = settings(1., 60., 15.5);
/// A poke's dent, springing back out.
pub(crate) const CONTACT: Settings = settings(0.8, 210., 20.);
/// Critically damped, so the entrance lands with one crisp stop.
pub(crate) const ENTRANCE_BODY: Settings = settings(1., 420., 41.);
pub(crate) const BLINK_CLOSE: Settings = settings(1., 1800., 76.);
pub(crate) const BLINK_OPEN: Settings = settings(1., 800., 50.);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Spring {
    pub position: f32,
    pub velocity: f32,
}

impl Spring {
    pub(crate) const fn at(position: f32) -> Self {
        Self {
            position,
            velocity: 0.,
        }
    }
    pub(crate) fn step(&mut self, target: f32, dt: f32, s: Settings) {
        self.velocity +=
            ((target - self.position) * s.stiffness - self.velocity * s.damping) / s.mass * dt;
        self.position += self.velocity * dt;
    }
    pub(crate) fn settle(&mut self, target: f32) {
        *self = Self::at(target);
    }
    pub(crate) fn near(&self, target: f32, epsilon: f32) -> bool {
        (self.position - target).abs() < epsilon && self.velocity.abs() < epsilon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_come_to_rest_on_their_target() {
        let mut spring = Spring::default();
        for _ in 0..2400 {
            spring.step(3., 1. / 240., BODY);
        }
        assert!(spring.near(3., 0.001), "{spring:?}");
    }
}
