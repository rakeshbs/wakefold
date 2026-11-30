//! Draws Nori: one sheet of origami paper, the same colour on both sides,
//! with no lines on it. Folds show only through light and shadow: each facet
//! is lit by its angle, a fold in motion is shaded along its curl, a rounded
//! crease catches the light, lifted paper casts a soft shadow onto the sheet,
//! paper folded behind shows faintly through, and a soft shadow on the floor
//! grounds it. The face sits on the sheet.
use std::sync::Arc;

use gpui::{
    App, Bounds, BoxShadow, Corners, PathBuilder, Pixels, Point, RenderImage, Rgba, Window,
    linear_color_stop, linear_gradient, point, px, rgb, size,
};

use super::entrance::Entrance;
use super::motion::Motion;
use super::paper::{self, Fold, V3};
use super::shadow::FoldShadow;

/// Light comes from the upper left, in front.
const LIGHT: V3 = V3::new(-0.45, -0.7, 0.9);
const AMBIENT: f32 = 0.58;
const SHEEN: f32 = 0.1;
/// How quickly paper facing the light pales toward white.
const HIGHLIGHT: f32 = 3.;
/// How much richer the colour grows as paper turns into shade.
const DEEPEN: f32 = 0.6;
/// The tone of shadows and show-through, in the paper's own hue.
const SHADOW_SATURATION: f32 = 0.72;
const SHADOW_VALUE: f32 = 0.275;
/// How round the paper's corners are, in sheet units.
const SOFT: f32 = 1.6;
const CREASE_LIGHT: f32 = 0.3;
const SHOW_THROUGH: f32 = 0.12;
const SHADOW: f32 = 0.3;
const FLOOR: f32 = 0.2;
/// How far Nori turns toward what it looks at.
const TURN: f32 = 0.3;
/// Squash and stretch, kept gentle on paper.
const SQUASH: f32 = 0.4;
/// A touch of skew, as if folded by hand.
const SKEW: f32 = 0.6;
/// Where the body turns and scales, low on the sheet.
const PIVOT: f32 = 35.;
const DETAIL: usize = 12;

const FACE_Y: f32 = 1.;
const EYE_GAP: f32 = 27.;
const EYE_W: f32 = 6.;
const EYE_H: f32 = 8.;
const MOUTH_Y: f32 = 10.;
const MOUTH_W: f32 = 3.2;
const BLUSH: f32 = 0.45;
const ALWAYS_BLUSHING: f32 = 0.55;
const SPARKLE: f32 = 0.85;

/// The paper's look: one sheet, one colour on both sides, and its ink.
pub struct Rig {
    front: (u32, u32),
    ink: (u32, u32),
}

type Posed = (paper::Piece, Vec<V3>, V3);

/// How much room Nori is given around its sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Framing {
    /// Room to jump, with the floor shadow below.
    Stage,
    /// The sheet filling a small slot, as beside a turn.
    Portrait,
}

impl Rig {
    pub fn load() -> std::rc::Rc<Self> {
        std::rc::Rc::new(Self {
            front: (0xb9f0df, 0xffc6a5),
            ink: (0x1d4a41, 0x3a2420),
        })
    }

    pub(super) fn for_child(color: usize) -> std::rc::Rc<Self> {
        // Cornflower, lilac, honey, and rose. Dark and light paper use the same ink.
        const PAPER: [((u32, u32), u32); 4] = [
            ((0xa6bde9, 0xadc8ff), 0x253861),
            ((0xc8b2e3, 0xd6bdf6), 0x442d61),
            ((0xe4cc7d, 0xf0d98f), 0x53401b),
            ((0xdfa3b5, 0xf1b3c5), 0x632d42),
        ];
        let (front, ink) = PAPER[color % PAPER.len()];
        std::rc::Rc::new(Self {
            front,
            ink: (ink, ink),
        })
    }

    /// The scale and the point the sheet's centre maps to in `bounds`. A
    /// stage leaves room above for jumps and below for the floor shadow; a
    /// portrait frames the sheet snugly.
    pub(crate) fn fit(bounds: Bounds<Pixels>, framing: Framing) -> (f32, f32, f32) {
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let c = bounds.center();
        match framing {
            Framing::Stage => {
                let scale = (w / 200.).min(h / 245.);
                (scale, f32::from(c.x), f32::from(c.y) + 22. * scale)
            }
            Framing::Portrait => {
                let scale = (w / 118.).min(h / 108.);
                (scale, f32::from(c.x), f32::from(c.y))
            }
        }
    }

    /// The sheet point under a window position, as the motion's poke zones
    /// measure it.
    pub(crate) fn sheet_point(
        bounds: Bounds<Pixels>,
        framing: Framing,
        position: Point<Pixels>,
        body: (f32, f32),
    ) -> (f32, f32) {
        let (scale, cx, cy) = Self::fit(bounds, framing);
        let x = (f32::from(position.x) - cx) / scale - body.0;
        let y = (f32::from(position.y) - cy) / scale - body.1;
        (
            70. + x / paper::HALF_WIDTH * 37.,
            25.15 + (y + paper::HALF_HEIGHT) / (2. * paper::HALF_HEIGHT) * 100.,
        )
    }

    pub(crate) fn paint(
        &self,
        s: &Snapshot,
        bounds: Bounds<Pixels>,
        dark: bool,
        framing: Framing,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.draw(s, bounds, dark, framing, &mut WindowPen { window, cx });
    }

    /// Paint Nori with its sheet centred at `center` and `scale` pixels per
    /// sheet unit, as while it travels across the window.
    pub(crate) fn paint_at(
        &self,
        s: &Snapshot,
        center: (f32, f32),
        scale: f32,
        dark: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.draw_at(
            s,
            (scale, center.0, center.1),
            dark,
            false,
            &mut WindowPen { window, cx },
        );
    }

    fn draw(
        &self,
        s: &Snapshot,
        bounds: Bounds<Pixels>,
        dark: bool,
        framing: Framing,
        pen: &mut dyn Pen,
    ) {
        let frame = Self::fit(bounds, framing);
        self.draw_at(s, frame, dark, framing == Framing::Stage, pen);
    }

    fn draw_at(
        &self,
        s: &Snapshot,
        (scale, cx, cy): (f32, f32, f32),
        dark: bool,
        floor: bool,
        pen: &mut dyn Pen,
    ) {
        let pick = |(light, night): (u32, u32)| rgb(if dark { night } else { light });
        let (front, ink) = (pick(self.front), pick(self.ink));
        let entrance = s.entrance;
        let feed = -entrance.map_or(0., |e| e.height);
        // Squash and stretch keep the paper's area, so it never seems to gain paper.
        let (sx0, sy0) = (1. + (s.sx - 1.) * SQUASH, 1. + (s.sy - 1.) * SQUASH);
        let (sx, sy) = ((sx0 / sy0).sqrt(), (sy0 / sx0).sqrt());
        let (rs, rc) = s.rotation.to_radians().sin_cos();
        let yaw = ((s.attention.0 * 10. + s.curiosity * 4.) * TURN).to_radians()
            + entrance.map_or(0., |e| e.yaw);
        let pitch = ((s.face_y * 0.8 + s.attention.1 * 4.) * TURN).to_radians();
        let (ys, yc) = yaw.sin_cos();
        let (ps, pc) = pitch.sin_cos();
        let (hw, hh) = (paper::HALF_WIDTH, paper::HALF_HEIGHT);
        // One transform for every point, so pieces that share a crease always meet.
        let world = |p: V3| {
            // Paper can't shear or stretch: bending flexes it in depth, which
            // changes how it catches the light but never its outline.
            let q = ((p.y + hh) / (2. * hh)).clamp(0., 1.4);
            let across = p.x / hw;
            let z = p.z + s.bend * 0.35 * (1. - across * across) + s.curl * 1.2 * q * q;
            let (x, z) = (p.x * yc + z * ys, -p.x * ys + z * yc);
            let (y, z) = (p.y * pc - z * ps, p.y * ps + z * pc);
            let (x, y) = (x * sx, (y - PIVOT) * sy);
            V3::new(
                x * rc - y * rs + s.x,
                x * rs + y * rc + PIVOT + s.y + feed,
                z,
            )
        };
        let screen = |w: V3| point(px(cx + w.x * scale), px(cy + w.y * scale));
        let map = |(x, y): (f32, f32)| V3::new(x + SKEW * y / 50., y - SKEW * x / 50. * 0.6, 0.);
        let light = LIGHT.unit();
        let flat_light = AMBIENT + (1. - AMBIENT) * light.z.max(0.);
        let lit = |n: V3| (AMBIENT + (1. - AMBIENT) * n.dot(light).max(0.)) / flat_light;

        // A soft shadow on the floor; it shrinks and fades while Nori is in the air.
        let ground = hh + 9.;
        let lift = (-s.y / 30. + entrance.map_or(0., |e| e.height / 90.)).clamp(-0.3, 1.);
        let rx = hw * 1.05 * (1. - lift * 0.35) * scale;
        let alpha = FLOOR * (1. - lift * 0.6) * if dark { 1.6 } else { 1. };
        if floor {
            pen.soft_ellipse(
                (cx + s.x * scale, cy + ground * scale),
                (rx, rx * 0.16),
                black(alpha.clamp(0., 1.)),
            );
        }

        let mut pieces: Vec<Posed> = paper::pieces(&s.folds, &map, DETAIL)
            .into_iter()
            .map(|piece| {
                let posed: Vec<V3> = piece.pts.iter().map(|p| world(*p)).collect();
                let r = piece.reference.map(world);
                let mut n = r[1].sub(r[0]).cross(r[2].sub(r[0])).unit();
                if piece.flap.is_some() {
                    // An open flap's crease runs the other way round its triangle.
                    n = n.scale(-1.);
                }
                (piece, posed, n)
            })
            .collect();
        pieces.sort_by(|a, b| a.0.depth().total_cmp(&b.0.depth()));
        // Shadow on paper is the paper's own colour, deep and rich, never grey.
        let tint = retone(front, SHADOW_SATURATION, SHADOW_VALUE);
        let tinted = |a: f32| Rgba { a, ..tint };

        for (piece, posed, n) in &pieces {
            let outline: Vec<Point<Pixels>> = posed.iter().map(|w| screen(*w)).collect();
            match piece.flap {
                None => {
                    let seen = if n.z >= 0. { *n } else { n.scale(-1.) };
                    let flex = 1. + (s.bend * 0.006 - s.curl * 0.008).clamp(-0.08, 0.08);
                    let path = rounded(&outline, SOFT * scale);
                    pen.fill(&path, Fill::Solid(shade(front, lit(seen) * flex)));
                    // Paper is never perfectly flat: it brightens toward the light.
                    let away = css_angle(-light.x, -light.y);
                    pen.fill(&path, Fill::fade(away, white(SHEEN), 0., 0.55));
                    pen.fill(&path, Fill::fade(away + 180., black(SHEEN * 0.7), 0., 0.45));
                    // Lifted paper in front casts a shadow onto the sheet.
                    for (other, _, _) in &pieces {
                        let Some(flap) = other.flap.filter(|f| f.side > 0.) else {
                            continue;
                        };
                        let lift = other.pts.iter().map(|p| p.z).fold(0., f32::max);
                        if lift < 0.15 || flap.open > 0.97 {
                            continue;
                        }
                        let strength = SHADOW
                            * (0.6 + lift / 12.).clamp(0., 1.3)
                            * (1.2 - lift / 40.).clamp(0.3, 1.);
                        pen.fold_shadow(&FoldShadow {
                            flap: &other.pts,
                            sheet: &path,
                            center_slope: (-light.x / light.z, -light.y / light.z),
                            project: &|p| screen(world(p)),
                            color: tinted(strength),
                        });
                    }
                    // Paper folded behind: the doubled layer shows faintly through,
                    // and the rounded fold edge catches the light along its crease.
                    for (other, other_posed, _) in &pieces {
                        let Some(flap) = other.flap.filter(|f| f.side < 0.) else {
                            continue;
                        };
                        let tucked = (flap.turn / std::f32::consts::PI).clamp(0., 1.);
                        if tucked < 0.05 {
                            continue;
                        }
                        let ghost: Vec<Point<Pixels>> =
                            other_posed.iter().map(|w| screen(*w)).collect();
                        let ghost = clip(&ghost, &outline);
                        if ghost.len() > 2 {
                            pen.fill(
                                &polygon(&ghost),
                                Fill::Solid(tinted(SHOW_THROUGH * tucked * tucked)),
                            );
                        }
                        let (a, b) = (
                            screen(world(other.reference[0])),
                            screen(world(other.reference[1])),
                        );
                        let inward = (-flap.outward.x, -flap.outward.y);
                        let facing = flap.outward.x * light.x + flap.outward.y * light.y;
                        let band = 4.5 * scale;
                        let edge = [
                            a,
                            b,
                            point(b.x + px(inward.0 * band), b.y + px(inward.1 * band)),
                            point(a.x + px(inward.0 * band), a.y + px(inward.1 * band)),
                        ];
                        let edge = clip(&edge, &outline);
                        if edge.len() > 2 {
                            let k = CREASE_LIGHT * tucked;
                            let color = if facing > 0. {
                                white(k * 0.8)
                            } else {
                                black(k * 0.45)
                            };
                            pen.fill(
                                &polygon(&edge),
                                Fill::fade(css_angle(inward.0, inward.1), color, 0., 1.),
                            );
                        }
                    }
                    // Folded in half on arrival, the face is inside the fold.
                    if entrance.is_none_or(|e| e.unfolded >= 0.98) {
                        self.face(s, entrance, ink, scale, &|p| screen(world(p)), pen);
                    }
                }
                Some(flap) => {
                    let path = polygon(&outline);
                    // Light follows the curl from the crease out to the tip.
                    let at = |turn: f32| {
                        let normal = V3::new(
                            -turn.sin() * flap.side * flap.outward.x,
                            -turn.sin() * flap.side * flap.outward.y,
                            turn.cos(),
                        );
                        let normal = if normal.z >= 0. {
                            normal
                        } else {
                            normal.scale(-1.)
                        };
                        shade(front, lit(normal))
                    };
                    let r = piece.reference.map(world);
                    let mid = ((r[0].x + r[1].x) / 2., (r[0].y + r[1].y) / 2.);
                    let angle = css_angle(r[2].x - mid.0, r[2].y - mid.1);
                    pen.fill(
                        &path,
                        Fill::Gradient {
                            angle,
                            from: (at(flap.turn), 0.),
                            to: (at(flap.tip_turn), 1.),
                        },
                    );
                    // A fold is never a knife edge: its rounded crease catches the
                    // light when it faces it, and sits in shade when it doesn't.
                    if flap.turn > std::f32::consts::FRAC_PI_4 {
                        let facing = flap.outward.x * light.x + flap.outward.y * light.y;
                        let k = CREASE_LIGHT * (flap.turn / std::f32::consts::PI * 1.3).min(1.);
                        let color = if facing > 0. {
                            white(k * (0.55 + facing * 0.5))
                        } else {
                            black(k * (0.35 - facing * 0.4))
                        };
                        pen.fill(&path, Fill::fade(angle, color, 0., 0.16));
                    }
                }
            }
        }
    }

    fn face(
        &self,
        s: &Snapshot,
        entrance: Option<Entrance>,
        ink: Rgba,
        scale: f32,
        place: &dyn Fn(V3) -> Point<Pixels>,
        pen: &mut dyn Pen,
    ) {
        let closed = s
            .closed
            .max(s.sleep)
            .max(entrance.map_or(0., |e| 1. - e.eyes));
        let (fx, fy) = (s.face_x, FACE_Y + s.face_y);
        let at = |x: f32, y: f32| place(V3::new(x, y, 0.05));
        let toward_right = s.curiosity.max(0.);
        let toward_left = (-s.curiosity).max(0.);
        let gaze = (s.tool * 2. + s.gaze_x, -s.tool + s.gaze_y);
        for (i, side) in [-1f32, 1.].into_iter().enumerate() {
            let (lift, stretch) = if i == 0 {
                (
                    -toward_right * 0.8 + toward_left * 0.6,
                    1. - toward_right * 0.14 + toward_left * 0.06,
                )
            } else {
                (
                    toward_right * 0.6 - toward_left * 0.8,
                    1. + toward_right * 0.06 - toward_left * 0.14,
                )
            };
            let ex = fx + side * EYE_GAP / 2. * s.eye_width + gaze.0;
            let ey = fy + lift + gaze.1;
            let rx = EYE_W * s.eye_width;
            let ry = (EYE_H * s.eye_height * stretch * (1. - s.tool * 0.08)).max(0.3)
                * (1. - closed * 0.86);
            if closed > 0.55 {
                // A closed eye is a soft curve, smiling when asleep.
                let dip = EYE_H * 0.35 * if s.sleep > 0.5 { 1. } else { 0.2 };
                pen.stroke(
                    &[
                        Op::Move(at(ex - rx, ey)),
                        Op::Quad(at(ex, ey + dip), at(ex + rx, ey)),
                    ],
                    (scale * 1.3).max(1.),
                    ink,
                );
            } else {
                pen.fill(&ellipse(&at, (ex, ey), (rx, ry)), Fill::Solid(ink));
                // Catch-lights bring the eyes to life.
                if ry > EYE_H * 0.45 {
                    let r = rx.min(ry) * 0.34 * SPARKLE;
                    pen.fill(
                        &ellipse(&at, (ex - rx * 0.32, ey - ry * 0.38), (r, r)),
                        Fill::Solid(white(0.94)),
                    );
                    pen.fill(
                        &ellipse(&at, (ex + rx * 0.3, ey + ry * 0.35), (r * 0.45, r * 0.45)),
                        Fill::Solid(white(0.7)),
                    );
                }
            }
            let blush = BLUSH * 1.1 * s.cheeks.max(ALWAYS_BLUSHING * (1. - closed * 0.5));
            let cheek = Rgba {
                r: 1.,
                g: 96. / 255.,
                b: 128. / 255.,
                a: blush.clamp(0., 1.),
            };
            pen.fill(
                &ellipse(
                    &at,
                    (ex + side * 3., fy + EYE_H + 2.),
                    (EYE_W * 1.05, EYE_W * 0.5),
                ),
                Fill::Solid(cheek),
            );
        }
        let my = fy + MOUTH_Y;
        let mw = MOUTH_W * s.mouth_width;
        let mx = fx + s.smirk;
        let dip = s.smile * MOUTH_W * 0.75;
        let alpha = entrance.map_or(1., |e| e.eyes);
        pen.stroke(
            &[
                Op::Move(at(mx - mw, my)),
                Op::Quad(at(mx, my + dip), at(mx + mw, my)),
            ],
            (scale * 1.35).max(1.),
            Rgba {
                a: ink.a * alpha,
                ..ink
            },
        );
    }
}

fn white(a: f32) -> Rgba {
    Rgba {
        r: 1.,
        g: 1.,
        b: 1.,
        a,
    }
}

fn black(a: f32) -> Rgba {
    Rgba {
        r: 0.,
        g: 0.,
        b: 0.,
        a,
    }
}

/// The paper's colour at a brightness `k`, where 1 is the sheet lying flat.
/// Light mixes it toward a paler tone and shade toward a deeper, richer one,
/// so it always keeps its hue.
fn shade(c: Rgba, k: f32) -> Rgba {
    let high = c.r.max(c.g).max(c.b);
    let low = c.r.min(c.g).min(c.b);
    if high <= 0. {
        return c;
    }
    let (saturation, value) = ((high - low) / high, high);
    let (saturation, value) = if k >= 1. {
        let t = ((k - 1.) * HIGHLIGHT).min(1.);
        (saturation * (1. - t), value + (1. - value) * t)
    } else {
        let t = 1. - k.max(0.);
        (
            saturation + (1. - saturation) * t * DEEPEN,
            value * k.max(0.),
        )
    };
    retone(c, saturation, value)
}

/// `c` with the same hue at a new saturation and brightness.
fn retone(c: Rgba, saturation: f32, value: f32) -> Rgba {
    let high = c.r.max(c.g).max(c.b);
    let low = c.r.min(c.g).min(c.b);
    // Each channel keeps its place between the lowest and the highest.
    let spread = high - low;
    let channel = |x: f32| {
        let at = if spread > 0. { (x - low) / spread } else { 0. };
        value * (1. - saturation * (1. - at))
    };
    Rgba {
        r: channel(c.r),
        g: channel(c.g),
        b: channel(c.b),
        a: c.a,
    }
}

/// A gradient direction as CSS measures it: degrees clockwise from up.
fn css_angle(dx: f32, dy: f32) -> f32 {
    dx.atan2(-dy).to_degrees().rem_euclid(360.)
}

/// How to fill a path.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fill {
    Solid(Rgba),
    /// A linear gradient across the path, between two colour stops.
    Gradient {
        angle: f32,
        from: (Rgba, f32),
        to: (Rgba, f32),
    },
}

impl Fill {
    /// `color` fading to nothing between two stops.
    fn fade(angle: f32, color: Rgba, from: f32, to: f32) -> Self {
        Fill::Gradient {
            angle,
            from: (color, from),
            to: (Rgba { a: 0., ..color }, to),
        }
    }
}

/// One step of a path, in window coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
    Move(Point<Pixels>),
    Line(Point<Pixels>),
    /// A quadratic curve: control point, then end.
    Quad(Point<Pixels>, Point<Pixels>),
    Close,
}

/// Where the rig draws: the window, or an SVG in tests.
pub(crate) trait Pen {
    fn fill(&mut self, path: &[Op], fill: Fill);
    fn stroke(&mut self, path: &[Op], width: f32, color: Rgba);
    fn fold_shadow(&mut self, shadow: &FoldShadow<'_>);
    /// A blurred ellipse, for the floor shadow.
    fn soft_ellipse(&mut self, center: (f32, f32), radii: (f32, f32), color: Rgba);
}

fn polygon(points: &[Point<Pixels>]) -> Vec<Op> {
    let mut ops: Vec<Op> = points
        .iter()
        .enumerate()
        .map(|(i, p)| if i == 0 { Op::Move(*p) } else { Op::Line(*p) })
        .collect();
    ops.push(Op::Close);
    ops
}

/// Round only the outline's real corners, never by more than its edges
/// allow, so nearly straight runs of points stay straight.
fn rounded(points: &[Point<Pixels>], radius: f32) -> Vec<Op> {
    let k = points.len();
    let f = |p: Point<Pixels>| (f32::from(p.x), f32::from(p.y));
    let at = |p: (f32, f32)| point(px(p.0), px(p.1));
    let mut ops = Vec::new();
    for i in 0..k {
        let (a, b, c) = (
            f(points[(i + k - 1) % k]),
            f(points[i]),
            f(points[(i + 1) % k]),
        );
        let (ux, uy, vx, vy) = (b.0 - a.0, b.1 - a.1, c.0 - b.0, c.1 - b.1);
        let (lu, lv) = (ux.hypot(uy), vx.hypot(vy));
        let turn = if lu > 0. && lv > 0. {
            ((ux * vx + uy * vy) / (lu * lv)).clamp(-1., 1.).acos()
        } else {
            0.
        };
        if turn < 0.35 || radius <= 0. {
            ops.push(if i == 0 {
                Op::Move(at(b))
            } else {
                Op::Line(at(b))
            });
            continue;
        }
        let cut = (radius * (turn / 2.).tan()).min(lu * 0.45).min(lv * 0.45);
        let p0 = (b.0 - ux / lu * cut, b.1 - uy / lu * cut);
        let p1 = (b.0 + vx / lv * cut, b.1 + vy / lv * cut);
        ops.push(if i == 0 {
            Op::Move(at(p0))
        } else {
            Op::Line(at(p0))
        });
        ops.push(Op::Quad(at(b), at(p1)));
    }
    ops.push(Op::Close);
    ops
}

fn ellipse(at: &dyn Fn(f32, f32) -> Point<Pixels>, c: (f32, f32), r: (f32, f32)) -> Vec<Op> {
    let points: Vec<Point<Pixels>> = (0..24)
        .map(|k| {
            let a = k as f32 / 24. * std::f32::consts::TAU;
            at(c.0 + a.cos() * r.0, c.1 + a.sin() * r.1)
        })
        .collect();
    polygon(&points)
}

/// Keep the part of `subject` inside the convex `within` outline.
fn clip(subject: &[Point<Pixels>], within: &[Point<Pixels>]) -> Vec<Point<Pixels>> {
    let f = |p: Point<Pixels>| (f32::from(p.x), f32::from(p.y));
    let area: f32 = (0..within.len())
        .map(|i| {
            let (a, b) = (f(within[i]), f(within[(i + 1) % within.len()]));
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    let orient = area.signum();
    let mut out: Vec<(f32, f32)> = subject.iter().map(|p| f(*p)).collect();
    for i in 0..within.len() {
        let (a, b) = (f(within[i]), f(within[(i + 1) % within.len()]));
        if (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3 {
            continue;
        }
        let inside =
            |p: (f32, f32)| ((b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)) * orient >= 0.;
        let cross = |p: (f32, f32), q: (f32, f32)| {
            let (dx, dy, ex, ey) = (q.0 - p.0, q.1 - p.1, b.0 - a.0, b.1 - a.1);
            let denom = dx * ey - dy * ex;
            if denom.abs() < 1e-9 {
                return p; // parallel edges: no single crossing
            }
            let t = ((a.0 - p.0) * ey - (a.1 - p.1) * ex) / denom;
            (p.0 + dx * t, p.1 + dy * t)
        };
        let input = std::mem::take(&mut out);
        for j in 0..input.len() {
            let (p, q) = (input[j], input[(j + 1) % input.len()]);
            match (inside(p), inside(q)) {
                (true, true) => out.push(q),
                (true, false) => out.push(cross(p, q)),
                (false, true) => {
                    out.push(cross(p, q));
                    out.push(q);
                }
                (false, false) => {}
            }
        }
        if out.is_empty() {
            break;
        }
    }
    out.into_iter().map(|(x, y)| point(px(x), px(y))).collect()
}

struct WindowPen<'a> {
    window: &'a mut Window,
    cx: &'a mut App,
}

impl WindowPen<'_> {
    fn build(mut builder: PathBuilder, path: &[Op]) -> Option<gpui::Path> {
        // A degenerate frame must never take the app down: skip any path
        // with a point that isn't a real number.
        let finite = |p: &Point<Pixels>| f32::from(p.x).is_finite() && f32::from(p.y).is_finite();
        if !path.iter().all(|op| match op {
            Op::Move(p) | Op::Line(p) => finite(p),
            Op::Quad(c, p) => finite(c) && finite(p),
            Op::Close => true,
        }) {
            return None;
        }
        for op in path {
            match *op {
                Op::Move(p) => builder.move_to(p),
                Op::Line(p) => builder.line_to(p),
                Op::Quad(c, to) => builder.curve_to(to, c),
                Op::Close => builder.close(),
            }
        }
        builder.build().ok()
    }
}

impl Pen for WindowPen<'_> {
    fn fill(&mut self, path: &[Op], fill: Fill) {
        let Some(path) = Self::build(PathBuilder::fill(), path) else {
            return;
        };
        match fill {
            Fill::Solid(color) => self.window.paint_path(path, color),
            Fill::Gradient { angle, from, to } => self.window.paint_path(
                path,
                linear_gradient(
                    angle,
                    linear_color_stop(from.0, from.1),
                    linear_color_stop(to.0, to.1),
                ),
            ),
        }
    }
    fn stroke(&mut self, path: &[Op], width: f32, color: Rgba) {
        if let Some(path) = Self::build(PathBuilder::stroke(px(width)), path) {
            self.window.paint_path(path, color);
        }
    }
    fn fold_shadow(&mut self, shadow: &FoldShadow<'_>) {
        let Some((bounds, mut pixels)) = shadow.rasterize(self.window.scale_factor()) else {
            return;
        };
        // GPUI uploads straight-alpha BGRA to the sprite atlas.
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
        if self
            .window
            .paint_image(bounds, bounds, Corners::default(), image.clone(), 0, false)
            .is_ok()
        {
            // A cached paint can replay the tile across frames. Its element state
            // is retained on replay and released when the tile leaves the scene.
            self.window
                .use_keyed_state(("nori-fold-shadow", image.id.0), self.cx, |_, cx| {
                    cx.on_release(move |_, cx| cx.drop_image(image, None))
                        .detach();
                });
        }
    }
    fn soft_ellipse(&mut self, center: (f32, f32), radii: (f32, f32), color: Rgba) {
        // A blurred pill-shaped drop shadow makes a soft oval.
        let bounds = Bounds::new(
            point(px(center.0 - radii.0 * 0.7), px(center.1 - radii.1 * 0.5)),
            size(px(radii.0 * 1.4), px(radii.1)),
        );
        let shadow = BoxShadow {
            color: color.into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(radii.1 * 1.6),
            spread_radius: px(0.),
            inset: false,
        };
        self.window
            .paint_drop_shadows(bounds, Corners::all(px(radii.1 * 0.5)), &[shadow]);
    }
}

/// Everything the rig needs from one moment of the motion.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    x: f32,
    y: f32,
    rotation: f32,
    sx: f32,
    sy: f32,
    bend: f32,
    curl: f32,
    face_x: f32,
    face_y: f32,
    gaze_x: f32,
    gaze_y: f32,
    eye_width: f32,
    eye_height: f32,
    /// How closed a blink has the eyes.
    closed: f32,
    sleep: f32,
    smile: f32,
    mouth_width: f32,
    curiosity: f32,
    tool: f32,
    cheeks: f32,
    smirk: f32,
    attention: (f32, f32),
    folds: Vec<Fold>,
    entrance: Option<Entrance>,
}

impl Snapshot {
    pub(crate) fn of(motion: &Motion) -> Self {
        let pose = motion.pose();
        let (bend, curl) = motion.paper();
        let f = &motion.face;
        let attention = motion.attention();
        Self {
            x: pose.x,
            y: pose.y,
            rotation: pose.rotation,
            sx: pose.sx,
            sy: pose.sy,
            bend,
            curl,
            face_x: f.x.position,
            face_y: f.y.position,
            gaze_x: f.gaze_x.position,
            gaze_y: f.gaze_y.position,
            eye_width: f.width.position,
            eye_height: f.height.position,
            closed: ((1. - motion.blink.position) / 0.92).clamp(0., 1.),
            sleep: f.sleep.position.clamp(0., 1.),
            smile: f.smile.position,
            mouth_width: f.mouth_width.position,
            curiosity: f.curiosity.position,
            tool: f.tool.position,
            cheeks: f.cheeks.position.clamp(0., 1.),
            smirk: f.smirk.position,
            attention: (attention.x.clamp(-1., 1.), attention.y.clamp(-1., 1.)),
            folds: motion.folds(),
            entrance: motion.entrance(),
        }
    }

    /// The body's offset, for mapping clicks onto the sheet.
    pub(crate) fn body(&self) -> (f32, f32) {
        (self.x, self.y)
    }
}

#[cfg(test)]
mod tests {
    use super::super::gestures::Action;
    use super::super::motion::{Activity, Expression, Intent};
    use super::*;

    struct SvgPen {
        body: String,
        next: usize,
    }

    impl SvgPen {
        fn d(path: &[Op]) -> String {
            let xy = |p: Point<Pixels>| format!("{:.2} {:.2}", f32::from(p.x), f32::from(p.y));
            path.iter()
                .map(|op| match *op {
                    Op::Move(p) => format!("M{}", xy(p)),
                    Op::Line(p) => format!("L{}", xy(p)),
                    Op::Quad(c, p) => format!("Q{} {}", xy(c), xy(p)),
                    Op::Close => "Z".into(),
                })
                .collect()
        }
        fn color(c: Rgba) -> String {
            let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
            format!("rgba({},{},{},{:.3})", byte(c.r), byte(c.g), byte(c.b), c.a)
        }
    }

    impl Pen for SvgPen {
        fn fill(&mut self, path: &[Op], fill: Fill) {
            let paint = match fill {
                Fill::Solid(c) => Self::color(c),
                Fill::Gradient { angle, from, to } => {
                    self.next += 1;
                    let (s, c) = angle.to_radians().sin_cos();
                    self.body += &format!(
                        r#"<linearGradient id="g{}" x1="{:.3}" y1="{:.3}" x2="{:.3}" y2="{:.3}"><stop offset="{}" stop-color="{}"/><stop offset="{}" stop-color="{}"/></linearGradient>"#,
                        self.next,
                        0.5 - 0.5 * s,
                        0.5 + 0.5 * c,
                        0.5 + 0.5 * s,
                        0.5 - 0.5 * c,
                        from.1,
                        Self::color(from.0),
                        to.1,
                        Self::color(to.0)
                    );
                    format!("url(#g{})", self.next)
                }
            };
            self.body += &format!(r#"<path d="{}" fill="{}"/>"#, Self::d(path), paint);
        }
        fn stroke(&mut self, path: &[Op], width: f32, color: Rgba) {
            self.body += &format!(
                r#"<path d="{}" fill="none" stroke="{}" stroke-width="{width:.2}" stroke-linecap="round"/>"#,
                Self::d(path),
                Self::color(color)
            );
        }
        fn fold_shadow(&mut self, shadow: &FoldShadow<'_>) {
            use base64::Engine as _;
            let Some((b, pixels)) = shadow.rasterize(2.) else {
                return;
            };
            let mut png = std::io::Cursor::new(Vec::new());
            pixels
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("encode the fold shadow");
            let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
            self.body += &format!(
                r#"<image x="{}" y="{}" width="{}" height="{}" href="data:image/png;base64,{data}"/>"#,
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width),
                f32::from(b.size.height)
            );
        }
        fn soft_ellipse(&mut self, center: (f32, f32), radii: (f32, f32), color: Rgba) {
            self.body += &format!(
                r#"<ellipse cx="{:.1}" cy="{:.1}" rx="{:.1}" ry="{:.1}" fill="{}" filter="url(#soft)"/>"#,
                center.0,
                center.1,
                radii.0,
                radii.1,
                Self::color(color)
            );
        }
    }

    fn pts(list: &[(f32, f32)]) -> Vec<Point<Pixels>> {
        list.iter().map(|(x, y)| point(px(*x), px(*y))).collect()
    }

    #[test]
    fn rounding_leaves_nearly_straight_runs_straight() {
        let outline = pts(&[(0., 0.), (10., 0.1), (20., 0.), (20., 20.), (0., 20.)]);
        let quads = rounded(&outline, 3.)
            .iter()
            .filter(|op| matches!(op, Op::Quad(..)))
            .count();
        assert_eq!(quads, 4, "only the four real corners round");
    }

    #[test]
    fn shadows_take_the_paper_colour() {
        let hue = |c: Rgba| gpui::Hsla::from(c).h;
        // Mint, peach, and every portrait paper.
        for paper in [0xb9f0df, 0xffc6a5, 0xa6bde9, 0xc8b2e3, 0xe4cc7d, 0xdfa3b5] {
            let paper = rgb(paper);
            let shadow = retone(paper, SHADOW_SATURATION, SHADOW_VALUE);
            assert!((hue(shadow) - hue(paper)).abs() < 0.01, "{paper:?}");
            assert!((shadow.r.max(shadow.g).max(shadow.b) - SHADOW_VALUE).abs() < 1e-5);
        }
    }

    #[test]
    fn shading_keeps_the_paper_hue() {
        let mint = rgb(0xb9f0df);
        let hue = |c: Rgba| {
            let h: gpui::Hsla = c.into();
            h.h
        };
        let flat = shade(mint, 1.);
        assert!((flat.r - mint.r).abs() < 1e-5 && (flat.g - mint.g).abs() < 1e-5);
        for k in [0.6, 0.8, 1.05, 1.13] {
            let c = shade(mint, k);
            assert!(
                [c.r, c.g, c.b].iter().all(|x| (0. ..=1.).contains(x)),
                "{k}: {c:?}"
            );
            assert!((hue(c) - hue(mint)).abs() < 0.01, "{k} changed the hue");
        }
        let (lit, deep) = (shade(mint, 1.13), shade(mint, 0.7));
        assert!(lit.r > mint.r && lit.b > mint.b, "light pales the paper");
        let chroma = |c: Rgba| (c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b)) / c.g;
        assert!(chroma(deep) > chroma(mint), "shade deepens the colour");
    }

    #[test]
    fn clipping_keeps_a_shadow_on_the_sheet() {
        let square = pts(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.)]);
        let shifted = pts(&[(5., 0.), (15., 0.), (15., 10.), (5., 10.)]);
        let kept = clip(&shifted, &square);
        assert!(kept.len() >= 4 && kept.iter().all(|p| f32::from(p.x) <= 10.001));
    }

    /// Records where a frame fails to be drawable.
    #[derive(Default)]
    struct CheckPen(Vec<String>);

    impl CheckPen {
        fn check(&mut self, path: &[Op], what: &str) {
            let finite =
                |p: &Point<Pixels>| f32::from(p.x).is_finite() && f32::from(p.y).is_finite();
            if !path.iter().all(|op| match op {
                Op::Move(p) | Op::Line(p) => finite(p),
                Op::Quad(c, p) => finite(c) && finite(p),
                Op::Close => true,
            }) {
                self.0.push(what.to_owned());
            }
        }
    }

    impl Pen for CheckPen {
        fn fill(&mut self, path: &[Op], _: Fill) {
            self.check(path, "fill");
        }
        fn stroke(&mut self, path: &[Op], _: f32, _: Rgba) {
            self.check(path, "stroke");
        }
        fn fold_shadow(&mut self, shadow: &FoldShadow<'_>) {
            self.check(shadow.sheet, "shadow receiver");
            let projected: Vec<_> = shadow
                .flap
                .iter()
                .map(|p| Op::Line(shadow.project_vertex(*p, shadow.center_slope)))
                .collect();
            self.check(&projected, "flap projection");
        }
        fn soft_ellipse(&mut self, c: (f32, f32), r: (f32, f32), _: Rgba) {
            if !(c.0.is_finite() && c.1.is_finite() && r.0.is_finite() && r.1.is_finite()) {
                self.0.push("floor".into());
            }
        }
    }

    #[test]
    fn every_moment_draws_with_real_numbers() {
        let rig = Rig::load();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(180.), px(140.)));
        let small = Bounds::new(point(px(0.), px(0.)), size(px(40.), px(34.)));
        for seed in 0..6 {
            let mut m = Motion::new(Intent::default(), seed);
            m.enter("welcome");
            let intents = [
                Intent::default(),
                Intent {
                    activity: Activity::Working,
                    ..Intent::default()
                },
                Intent {
                    expression: Expression::Curious,
                    activity: Activity::Waiting,
                    attentive: true,
                    ..Intent::default()
                },
                Intent {
                    expression: Expression::Concerned,
                    activity: Activity::Stopped,
                    frozen: true,
                    ..Intent::default()
                },
                Intent {
                    expression: Expression::Asleep,
                    ..Intent::default()
                },
                Intent::default(),
            ];
            for (step, intent) in intents.iter().enumerate() {
                m.set_intent(intent.clone());
                if step == 1 {
                    m.react("c", Action::Celebrate, 1.);
                }
                for frame in 0..(12. * 60.) as usize {
                    m.advance(1. / 60.);
                    if frame % 97 == 0 {
                        m.poke(
                            32. + (frame % 7) as f32 * 12.,
                            26. + (frame % 5) as f32 * 24.,
                        );
                    }
                    let mut pen = CheckPen::default();
                    let snapshot = Snapshot::of(&m);
                    rig.draw(&snapshot, bounds, false, Framing::Stage, &mut pen);
                    rig.draw(&snapshot, small, true, Framing::Portrait, &mut pen);
                    assert!(
                        pen.0.is_empty(),
                        "seed {seed} step {step} frame {frame}: {:?} with folds {:?}",
                        pen.0,
                        m.folds()
                    );
                }
            }
        }
    }

    /// Render a contact sheet of Nori's moments into `$NORI_SHEET`, to look
    /// at the paper without a window: `NORI_SHEET=/tmp cargo test contact`.
    #[test]
    fn contact_sheet_of_poses() {
        let Ok(dir) = std::env::var("NORI_SHEET") else {
            return;
        };
        let rig = Rig::load();
        let run = |m: &mut Motion, seconds: f32| {
            for _ in 0..(seconds * 120.) as usize {
                m.advance(1. / 120.);
            }
        };
        let mut moments: Vec<(&str, Motion)> = vec![("awake", Motion::new(Intent::default(), 0))];
        let mut m = Motion::new(Intent::default(), 0);
        m.react("c", Action::Celebrate, 1.);
        run(&mut m, 0.55);
        moments.push(("celebrate", m));
        for (name, expression, activity, attentive) in [
            ("asking you", Expression::Curious, Activity::Waiting, true),
            ("concerned", Expression::Concerned, Activity::Stopped, false),
            ("asleep", Expression::Asleep, Activity::Idle, false),
        ] {
            let mut m = Motion::new(Intent::default(), 0);
            m.set_intent(Intent {
                expression,
                activity,
                attentive,
                ..Intent::default()
            });
            run(&mut m, 2.);
            moments.push((name, m));
        }
        let mut m = Motion::new(Intent::default(), 0);
        m.poke(104., 28.);
        run(&mut m, 1.5);
        moments.push(("corner clicked", m));
        for (name, at) in [
            ("entrance falling", 0.7),
            ("entrance opening", 2.1),
            ("entrance waking", 3.),
        ] {
            let mut m = Motion::new(Intent::default(), 0);
            m.enter("w");
            run(&mut m, at);
            moments.push((name, m));
        }
        let mut m = Motion::new(Intent::default(), 0);
        run(&mut m, 20.);
        moments.push(("after 20 s", m));
        let cell = 240.;
        for dark in [false, true] {
            let mut svg = String::new();
            for (i, (name, motion)) in moments.iter().enumerate() {
                let (x, y) = ((i % 5) as f32 * cell, (i / 5) as f32 * (cell + 24.));
                let mut pen = SvgPen {
                    body: String::new(),
                    next: i * 100,
                };
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(cell), px(cell)));
                rig.draw(
                    &Snapshot::of(motion),
                    bounds,
                    dark,
                    Framing::Stage,
                    &mut pen,
                );
                svg += &format!(
                    r#"<g transform="translate({x} {y})"><rect width="{cell}" height="{cell}" fill="{}"/>{}<text x="8" y="{}" font-family="sans-serif" font-size="14" fill="{}">{name}</text></g>"#,
                    if dark { "#1d1d1f" } else { "#f6f5f1" },
                    pen.body,
                    cell + 18.,
                    if dark { "#ddd" } else { "#333" },
                );
            }
            let rows = moments.len().div_ceil(5) as f32;
            let file = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}"><defs><filter id="soft" x="-50%" y="-200%" width="200%" height="500%"><feGaussianBlur stdDeviation="5"/></filter></defs>{svg}</svg>"#,
                cell * 5.,
                rows * (cell + 24.)
            );
            let name = if dark { "dark.svg" } else { "light.svg" };
            std::fs::write(std::path::Path::new(&dir).join(name), file).unwrap();
        }
    }
}
