//! Nori's origami artwork, rigged so the motion simulation can pose it.
//!
//! The artwork is a square sheet with four triangular flaps, each hinged on
//! the edge it shares with the sheet. Its awake and asleep frames give the
//! shapes; everything else is drawn procedurally. The body keeps its cartoon
//! squash, stretch, bend and curl, while the paper reads as paper: flaps
//! swing on their creases in 3D and foreshorten, show the paper's other side
//! once they pass edge-on, catch the light by their angle, cast soft shadows
//! when lifted, and every edge stays straight and crisp.
use gpui::{Bounds, ContentMask, PathBuilder, Pixels, Point, Rgba, Window, point, px, rgb};
use roxmltree::{Document, Node};
use svgtypes::{PathParser, PathSegment};

use super::entrance::EDGE;
use super::motion::{Flap, Motion};

/// Seconds into the SVG's 8.8 s timeline for each pose used.
const REST: f32 = 0.;
const AWAKE: f32 = 2.05;
/// The paper's light front, seen on the sheet and on opened flaps.
const FRONT: u32 = 0xa0e3d0;

/// The awake figure's centre line and vertical extent in artwork units, and
/// how many artwork units one sheet unit of the motion simulation covers.
const CENTER_X: f32 = 173.3;
const TOP: f32 = 24.6;
const HEIGHT: f32 = 156.6;
const K: f32 = HEIGHT / 100.;
/// Where the body turns and scales: low on the figure, like a hand holding it.
const PIVOT: P = P {
    x: CENTER_X,
    y: TOP + (110. - 25.15) * K,
};
/// The artwork box drawn into a view, centred on the figure with headroom
/// for jumps and leans.
const VIEW: (f32, f32) = (240., 220.);
const VIEW_CENTER: P = P {
    x: CENTER_X,
    y: 103.,
};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
struct P {
    x: f32,
    y: f32,
}

impl P {
    fn lerp(self, other: P, t: f32) -> P {
        P {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
    fn add(self, other: P) -> P {
        P {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }
    fn sub(self, other: P) -> P {
        P {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Seg {
    Move(P),
    Quad(P, P),
    Cubic(P, P, P),
    Close,
}

#[derive(Clone, Debug)]
struct Shape(Vec<Seg>);

impl Shape {
    fn parse(d: &str) -> Self {
        let p = |x: f64, y: f64| P {
            x: x as f32,
            y: y as f32,
        };
        Shape(
            PathParser::from(d)
                .map(|s| match s.expect("valid artwork path") {
                    PathSegment::MoveTo { x, y, .. } => Seg::Move(p(x, y)),
                    PathSegment::Quadratic { x1, y1, x, y, .. } => Seg::Quad(p(x1, y1), p(x, y)),
                    PathSegment::CurveTo {
                        x1,
                        y1,
                        x2,
                        y2,
                        x,
                        y,
                        ..
                    } => Seg::Cubic(p(x1, y1), p(x2, y2), p(x, y)),
                    PathSegment::ClosePath { .. } => Seg::Close,
                    _ => unreachable!("unsupported segment in the Living Paper artwork"),
                })
                .collect(),
        )
    }
    fn points(&self) -> impl Iterator<Item = P> + '_ {
        self.0.iter().flat_map(|s| match *s {
            Seg::Move(a) => vec![a],
            Seg::Quad(a, b) => vec![a, b],
            Seg::Cubic(a, b, c) => vec![a, b, c],
            Seg::Close => vec![],
        })
    }
    fn center(&self) -> P {
        let (mut lo, mut hi) = (
            P {
                x: f32::MAX,
                y: f32::MAX,
            },
            P {
                x: f32::MIN,
                y: f32::MIN,
            },
        );
        for p in self.points() {
            lo = P {
                x: lo.x.min(p.x),
                y: lo.y.min(p.y),
            };
            hi = P {
                x: hi.x.max(p.x),
                y: hi.y.max(p.y),
            };
        }
        lo.lerp(hi, 0.5)
    }
    fn map(&self, f: impl Fn(P) -> P) -> Shape {
        Shape(
            self.0
                .iter()
                .map(|s| match *s {
                    Seg::Move(a) => Seg::Move(f(a)),
                    Seg::Quad(a, b) => Seg::Quad(f(a), f(b)),
                    Seg::Cubic(a, b, c) => Seg::Cubic(f(a), f(b), f(c)),
                    Seg::Close => Seg::Close,
                })
                .collect(),
        )
    }
    /// Replace curved edges with straight ones between the same corners, for
    /// crisp folded paper.
    fn straight(&self) -> Shape {
        let mut from = P::default();
        Shape(
            self.0
                .iter()
                .map(|s| {
                    let seg = match *s {
                        Seg::Quad(_, to) => Seg::Quad(from.lerp(to, 0.5), to),
                        other => other,
                    };
                    match seg {
                        Seg::Move(to) | Seg::Quad(_, to) | Seg::Cubic(_, _, to) => from = to,
                        Seg::Close => {}
                    }
                    seg
                })
                .collect(),
        )
    }
    /// The corner where segment `n` ends.
    fn corner(&self, n: usize) -> P {
        match self.0[n] {
            Seg::Move(p) | Seg::Quad(_, p) | Seg::Cubic(_, _, p) => p,
            Seg::Close => P::default(),
        }
    }
    /// Blend toward `other`, which has the same segments.
    fn lerp(&self, other: &Shape, t: f32) -> Shape {
        if t <= 0. {
            return self.clone();
        }
        Shape(
            self.0
                .iter()
                .zip(&other.0)
                .map(|(a, b)| match (*a, *b) {
                    (Seg::Move(a), Seg::Move(b)) => Seg::Move(a.lerp(b, t)),
                    (Seg::Quad(a1, a2), Seg::Quad(b1, b2)) => {
                        Seg::Quad(a1.lerp(b1, t), a2.lerp(b2, t))
                    }
                    (Seg::Cubic(a1, a2, a3), Seg::Cubic(b1, b2, b3)) => {
                        Seg::Cubic(a1.lerp(b1, t), a2.lerp(b2, t), a3.lerp(b3, t))
                    }
                    (a, _) => a,
                })
                .collect(),
        )
    }
}

/// A body part in its awake and asleep shapes, aligned to the awake pose.
/// A flap's shapes are stored folded flat onto the sheet, whatever pose the
/// artwork drew it in, so any openness can be posed from them.
struct Part {
    flap: Option<Flap>,
    awake: Shape,
    rest: Shape,
    /// The sheet's colour awake and asleep, or a flap's back side.
    color: (u32, u32),
}

/// Mirror `p` across the line through `a` and `b`.
fn reflect(p: P, a: P, b: P) -> P {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).max(1e-6);
    let t = ((p.x - a.x) * dx + (p.y - a.y) * dy) / len;
    let foot = P {
        x: a.x + dx * t,
        y: a.y + dy * t,
    };
    P {
        x: 2. * foot.x - p.x,
        y: 2. * foot.y - p.y,
    }
}

/// A flap's crease: its first corner and the corner two segments on.
fn hinge(shape: &Shape) -> (P, P) {
    (shape.corner(0), shape.corner(2))
}

/// Whether a flap lies opened out, away from the sheet centred at `inside`.
fn is_open(shape: &Shape, inside: P) -> bool {
    let (a, b) = hinge(shape);
    let side = |p: P| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    side(shape.corner(4)) * side(inside) < 0.
}

/// Fold `shape` flat onto the sheet centred at `inside`.
fn fold_onto(shape: Shape, inside: P) -> Shape {
    if is_open(&shape, inside) {
        let (a, b) = hinge(&shape);
        shape.map(|p| reflect(p, a, b))
    } else {
        shape
    }
}

/// Swing a flat-folded flap open by `openness` about its crease, as seen
/// from the front: points move toward the crease by the cosine of the turn
/// and cross to the far side once it passes edge-on.
fn swing(shape: &Shape, openness: f32) -> Shape {
    let (a, b) = hinge(shape);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let (ux, uy) = (dx / len, dy / len);
    let squeeze = (openness * std::f32::consts::PI).cos();
    shape.map(|p| {
        let (rx, ry) = (p.x - a.x, p.y - a.y);
        let along = rx * ux + ry * uy;
        let across = (-rx * uy + ry * ux) * squeeze;
        P {
            x: a.x + along * ux - across * uy,
            y: a.y + along * uy + across * ux,
        }
    })
}

pub struct Rig {
    /// Body parts in drawing order, with the face drawn after `face_after`.
    parts: Vec<Part>,
    face_after: usize,
    eyes: [Eye; 2],
    mouth: (P, P, u32),
}

/// An eye's open and closed shapes around their own centres, and where the
/// eye sits awake and asleep.
struct Eye {
    open: Shape,
    closed: Shape,
    awake: P,
    rest: P,
    color: u32,
}

fn samples<'a>(node: Node<'a, '_>, key: &str) -> Option<Vec<&'a str>> {
    node.children()
        .find(|n| n.attribute("attributeName") == Some(key))?
        .attribute("values")
        .map(|s| s.split(';').collect())
}

fn path_frames<'a>(node: Node<'a, '_>) -> Vec<&'a str> {
    samples(node, "d").expect("animated artwork path")
}

fn hex(color: &str) -> u32 {
    u32::from_str_radix(color.trim().trim_start_matches('#'), 16).expect("hex colour")
}

impl Rig {
    pub fn load() -> std::rc::Rc<Self> {
        let doc = Document::parse(include_str!("../../assets/living-paper.svg"))
            .expect("bundled artwork");
        let seconds: f32 = doc
            .descendants()
            .find_map(|n| n.attribute("dur"))
            .and_then(|d| d.trim_end_matches('s').parse().ok())
            .expect("artwork duration");
        let paths: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name("path"))
            .collect();
        let index = |len: usize, at: f32| ((at / seconds) * (len - 1) as f32).round() as usize;
        let part = |name: &str| {
            *paths
                .iter()
                .find(|p| p.attribute("data-part") == Some(name))
                .expect("named artwork part")
        };
        // Align each pose's sheet so its feet stand where the awake pose's do.
        let sheet = path_frames(part("sheet"));
        let feet = |at: f32| {
            let shape = Shape::parse(sheet[index(sheet.len(), at)]);
            let c = shape.center();
            let bottom = shape.points().map(|p| p.y).fold(f32::MIN, f32::max);
            P { x: c.x, y: bottom }
        };
        let awake_feet = feet(AWAKE);
        let shift = |at: f32| awake_feet.sub(feet(at));
        let rest_shift = shift(REST);
        let pose = |node: Node, at: f32, by: P| {
            let all = path_frames(node);
            Shape::parse(all[index(all.len(), at)]).map(|p| p.add(by))
        };
        let color = |node: Node, at: f32| match samples(node, "fill") {
            Some(colors) => hex(colors[index(colors.len(), at)]),
            None => hex(node.attribute("fill").unwrap_or("#000000")),
        };
        let sheet_awake = pose(part("sheet"), AWAKE, P::default()).center();
        let sheet_rest = pose(part("sheet"), REST, rest_shift).center();
        let mut parts = Vec::new();
        let mut face_after = 0;
        for node in &paths {
            let flap = match node.attribute("data-part") {
                Some("eye-left" | "eye-right" | "mouth") => {
                    face_after = parts.len();
                    continue;
                }
                Some("top") => Some(Flap::Top),
                Some("left") => Some(Flap::Left),
                Some("right") => Some(Flap::Right),
                Some("bottom") => Some(Flap::Bottom),
                Some(_) => None,
                None => continue,
            };
            let awake = pose(*node, AWAKE, P::default()).straight();
            let rest = pose(*node, REST, rest_shift).straight();
            parts.push(match flap {
                Some(flap) => {
                    // The back is whichever colour the artwork shows folded.
                    let open = is_open(&awake, sheet_awake);
                    let back = color(*node, if open { REST } else { AWAKE });
                    Part {
                        flap: Some(flap),
                        awake: fold_onto(awake, sheet_awake),
                        rest: fold_onto(rest, sheet_rest),
                        color: (back, back),
                    }
                }
                None => Part {
                    flap: None,
                    awake,
                    rest,
                    color: (color(*node, AWAKE), color(*node, REST)),
                },
            });
        }
        let eye = |name: &str| {
            let node = part(name);
            let open = pose(node, AWAKE, P::default());
            let closed = pose(node, REST, rest_shift);
            let (awake, rest) = (open.center(), closed.center());
            Eye {
                open: open.map(|p| p.sub(awake)),
                closed: closed.map(|p| p.sub(rest)),
                awake,
                rest,
                color: color(node, AWAKE),
            }
        };
        let mouth = part("mouth");
        let mouth_at = |at: f32, by: P| pose(mouth, at, by).center();
        std::rc::Rc::new(Self {
            parts,
            face_after,
            eyes: [eye("eye-left"), eye("eye-right")],
            mouth: (
                mouth_at(AWAKE, P::default()),
                mouth_at(REST, rest_shift),
                hex(mouth.attribute("stroke").unwrap_or("#183f38")),
            ),
        })
    }

    /// The scale and origin that fit the figure into `bounds`.
    fn fit(bounds: Bounds<Pixels>) -> (f32, Point<Pixels>) {
        let scale =
            (f32::from(bounds.size.width) / VIEW.0).min(f32::from(bounds.size.height) / VIEW.1);
        let origin = bounds.center() - point(px(VIEW_CENTER.x * scale), px(VIEW_CENTER.y * scale));
        (scale, origin)
    }

    /// The sheet point under a window position, ignoring the current lean.
    pub(crate) fn sheet_point(bounds: Bounds<Pixels>, position: Point<Pixels>) -> (f32, f32) {
        let (scale, origin) = Self::fit(bounds);
        let x = f32::from(position.x - origin.x) / scale;
        let y = f32::from(position.y - origin.y) / scale;
        ((x - CENTER_X) / K + 70., (y - TOP) / K + 25.15)
    }

    /// Paint Nori as `motion` currently poses it.
    pub(crate) fn paint(
        &self,
        pose: &Snapshot,
        bounds: Bounds<Pixels>,
        dark: bool,
        window: &mut Window,
    ) {
        let (scale, origin) = Self::fit(bounds);
        if pose.occluded {
            // Nori hides behind an edge just below where its sheet ends.
            let edge = origin.y + px((TOP + (EDGE - 25.15) * K) * scale);
            let above = Bounds::from_corners(
                point(bounds.left() - px(1000.), bounds.top() - px(1000.)),
                point(bounds.right() + px(1000.), edge),
            );
            window.with_content_mask(Some(ContentMask { bounds: above }), |window| {
                self.paint_posed(pose, scale, origin, dark, &mut WindowPen(window))
            });
        } else {
            self.paint_posed(pose, scale, origin, dark, &mut WindowPen(window));
        }
    }

    fn paint_posed(
        &self,
        pose: &Snapshot,
        scale: f32,
        origin: Point<Pixels>,
        dark: bool,
        pen: &mut dyn Pen,
    ) {
        let feed = pose.feed * K;
        let screen = |p: P| origin + point(px(p.x * scale), px((p.y + feed) * scale));
        let (sin, cos) = pose.rotation.to_radians().sin_cos();
        // Squash and stretch keep the sheet's area, so it never looks to
        // gain or lose paper.
        let (sx, sy) = ((pose.sx / pose.sy).sqrt(), (pose.sy / pose.sx).sqrt());
        let body = |p: P| {
            let d = p.sub(PIVOT);
            let (x, y) = (d.x * sx, d.y * sy);
            screen(P {
                x: PIVOT.x + pose.x * K + x * cos - y * sin,
                y: PIVOT.y + pose.y * K + x * sin + y * cos,
            })
        };
        // The sheet bends sideways and curls more toward its free lower edge.
        let paper = |p: P| {
            let q = ((p.y - TOP) / HEIGHT).clamp(0., 1.);
            let flex = q * q;
            P {
                x: p.x + pose.bend * K * flex,
                y: p.y + pose.curl * flex * (p.x - CENTER_X) / 38.,
            }
        };
        let fill =
            |shape: &Shape, color: Rgba, pen: &mut dyn Pen, f: &dyn Fn(P) -> Point<Pixels>| {
                pen.fill(&trace(shape, f), color)
            };
        let tone = |color: u32| shade(color, dark);
        let place = |p: P| body(paper(p));
        // The sheet catches the light as it leans and bends.
        let tilt = (pose.rotation * 0.005 + pose.bend * 0.003).clamp(-0.1, 0.1);
        let crease_ink = Rgba {
            a: if dark { 0.35 } else { 0.25 },
            ..tone(0x183f38)
        };
        for (i, part) in self.parts.iter().enumerate() {
            let shape = part.awake.lerp(&part.rest, pose.sleep);
            match part.flap {
                None => {
                    let color = mix(tone(part.color.0), tone(part.color.1), pose.sleep);
                    fill(&shape, brighten(color, 1. + tilt), pen, &place);
                }
                Some(flap) => {
                    let openness = pose.flaps[flap as usize];
                    let facing = (openness * std::f32::consts::PI).cos();
                    let posed = swing(&shape, openness);
                    // A flap lifted off the sheet throws a soft shadow onto it.
                    let lift = (openness * std::f32::consts::PI).sin();
                    if facing > 0. && lift > 0.02 && matches!(flap, Flap::Top | Flap::Bottom) {
                        let drop = P {
                            x: 1.5 + 4. * lift,
                            y: 2. + 6. * lift,
                        };
                        let shadow = Rgba {
                            a: 0.18 * lift,
                            ..rgb(0x0b1f1b)
                        };
                        fill(&swing(&shape, openness * 0.5), shadow, pen, &|p| {
                            place(p.add(drop))
                        });
                    }
                    // Past edge-on the paper's other side comes into view, and
                    // a flap turned toward edge-on catches less light.
                    let side = if facing >= 0. {
                        tone(part.color.0)
                    } else {
                        tone(FRONT)
                    };
                    // The crest faces up, toward the light.
                    let crest = if flap == Flap::Top { 0.07 } else { 0. };
                    let light = 0.72 + 0.28 * facing.abs() + crest - tilt * 0.5;
                    fill(&posed, brighten(side, light), pen, &place);
                    // The crease follows the sheet's edge through its corner.
                    pen.stroke(
                        &[
                            Op::Move(place(shape.corner(0))),
                            Op::Line(place(shape.corner(1))),
                            Op::Line(place(shape.corner(2))),
                        ],
                        scale.max(0.5),
                        crease_ink,
                    );
                }
            }
            if i + 1 == self.face_after.max(1) {
                self.paint_face(pose, scale, &paper, &body, dark, pen);
            }
        }
    }

    fn paint_face(
        &self,
        pose: &Snapshot,
        scale: f32,
        paper: &dyn Fn(P) -> P,
        body: &dyn Fn(P) -> Point<Pixels>,
        dark: bool,
        pen: &mut dyn Pen,
    ) {
        let center = self.eyes[0].awake.lerp(self.eyes[1].awake, 0.5);
        // The face rides the sheet: follow its bend where the face sits.
        let mount = paper(center).sub(center).add(P {
            x: pose.face_x * K,
            y: pose.face_y * K,
        });
        let gaze = P {
            x: (pose.tool * 2. + pose.gaze_x) * K,
            y: (-pose.tool + pose.gaze_y) * K,
        };
        let toward_right = pose.curiosity.max(0.);
        let toward_left = (-pose.curiosity).max(0.);
        for (i, eye) in self.eyes.iter().enumerate() {
            let (lift, turn, stretch) = if i == 0 {
                (
                    -toward_right * 0.8 + toward_left * 0.6,
                    -toward_right * 5. - toward_left * 3.,
                    1. - toward_right * 0.14 + toward_left * 0.06,
                )
            } else {
                (
                    toward_right * 0.6 - toward_left * 0.8,
                    toward_right * 3. + toward_left * 5.,
                    1. + toward_right * 0.06 - toward_left * 0.14,
                )
            };
            let home = eye.awake.lerp(eye.rest, pose.sleep);
            let at = P {
                x: center.x + (home.x - center.x) * pose.eye_width,
                y: home.y + lift * K,
            }
            .add(mount)
            .add(gaze);
            let (s, c) = turn.to_radians().sin_cos();
            let (wx, wy) = (
                pose.eye_width,
                (pose.eye_height * stretch * (1. - pose.tool * 0.08)).max(0.3),
            );
            let shape = eye.open.lerp(&eye.closed, pose.closed).map(|p| {
                let (x, y) = (p.x * wx, p.y * wy);
                P {
                    x: at.x + x * c - y * s,
                    y: at.y + x * s + y * c,
                }
            });
            pen.fill(&trace(&shape, body), shade(eye.color, dark));
            if pose.cheeks > 0.01 {
                let cheek = at.add(P { x: 0., y: 11. });
                let blush = Rgba {
                    a: pose.cheeks * 0.35,
                    ..rgb(0xff7b8c)
                };
                pen.fill(&ellipse(cheek, 5.2, 2.5, body), blush);
            }
        }
        let (awake, rest, ink) = self.mouth;
        let mid = awake.lerp(rest, pose.sleep).add(mount).add(P {
            x: pose.smirk * K,
            y: 0.,
        });
        let half = 4.4 * pose.mouth_width;
        let ink = shade(ink, dark);
        pen.stroke(
            &[
                Op::Move(body(P {
                    x: mid.x - half,
                    y: mid.y,
                })),
                Op::Quad(
                    body(P {
                        x: mid.x,
                        y: mid.y + pose.smile * 4.4,
                    }),
                    body(P {
                        x: mid.x + half,
                        y: mid.y,
                    }),
                ),
            ],
            2. * scale,
            Rgba {
                a: ink.a * pose.mouth,
                ..ink
            },
        );
    }
}

/// One step of a path, in window coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
    Move(Point<Pixels>),
    Line(Point<Pixels>),
    /// A quadratic curve: control point, then end.
    Quad(Point<Pixels>, Point<Pixels>),
    /// A cubic curve: two control points, then end.
    Cubic(Point<Pixels>, Point<Pixels>, Point<Pixels>),
    Close,
}

/// Where the rig draws: the window, or an SVG in tests.
pub(crate) trait Pen {
    fn fill(&mut self, path: &[Op], color: Rgba);
    fn stroke(&mut self, path: &[Op], width: f32, color: Rgba);
}

struct WindowPen<'a>(&'a mut Window);

impl WindowPen<'_> {
    fn paint(&mut self, mut builder: PathBuilder, path: &[Op], color: Rgba) {
        for op in path {
            match *op {
                Op::Move(p) => builder.move_to(p),
                Op::Line(p) => builder.line_to(p),
                Op::Quad(c, to) => builder.curve_to(to, c),
                Op::Cubic(c1, c2, to) => builder.cubic_bezier_to(to, c1, c2),
                Op::Close => builder.close(),
            }
        }
        if let Ok(path) = builder.build() {
            self.0.paint_path(path, color);
        }
    }
}

impl Pen for WindowPen<'_> {
    fn fill(&mut self, path: &[Op], color: Rgba) {
        self.paint(PathBuilder::fill(), path, color);
    }
    fn stroke(&mut self, path: &[Op], width: f32, color: Rgba) {
        self.paint(PathBuilder::stroke(px(width)), path, color);
    }
}

fn trace(shape: &Shape, f: &dyn Fn(P) -> Point<Pixels>) -> Vec<Op> {
    shape
        .0
        .iter()
        .map(|seg| match *seg {
            Seg::Move(a) => Op::Move(f(a)),
            Seg::Quad(c, to) => Op::Quad(f(c), f(to)),
            Seg::Cubic(c1, c2, to) => Op::Cubic(f(c1), f(c2), f(to)),
            Seg::Close => Op::Close,
        })
        .collect()
}

fn ellipse(c: P, rx: f32, ry: f32, f: &dyn Fn(P) -> Point<Pixels>) -> Vec<Op> {
    const K4: f32 = 0.5523;
    let at = |x: f32, y: f32| {
        f(P {
            x: c.x + x,
            y: c.y + y,
        })
    };
    vec![
        Op::Move(at(rx, 0.)),
        Op::Cubic(at(rx, ry * K4), at(rx * K4, ry), at(0., ry)),
        Op::Cubic(at(-rx * K4, ry), at(-rx, ry * K4), at(-rx, 0.)),
        Op::Cubic(at(-rx, -ry * K4), at(-rx * K4, -ry), at(0., -ry)),
        Op::Cubic(at(rx * K4, -ry), at(rx, -ry * K4), at(rx, 0.)),
        Op::Close,
    ]
}

/// In dark mode, map the artwork's shades between its ink and its front
/// face onto a warm paper that reads on a dark background.
fn shade(color: u32, dark: bool) -> Rgba {
    let paper = rgb(color);
    if !dark {
        return paper;
    }
    let (ink, face) = (rgb(0x183f38), rgb(0x9fe2cf));
    let depth = ((face.g - paper.g) / (face.g - ink.g)).clamp(0., 1.);
    rgb(0xf4ac82).blend(rgb(0x472e2a).alpha(depth))
}

fn brighten(color: Rgba, by: f32) -> Rgba {
    Rgba {
        r: (color.r * by).clamp(0., 1.),
        g: (color.g * by).clamp(0., 1.),
        b: (color.b * by).clamp(0., 1.),
        a: color.a,
    }
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    let m = |x: f32, y: f32| x + (y - x) * t;
    Rgba {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: m(a.a, b.a),
    }
}

/// Everything the rig needs from one moment of the motion.
#[derive(Clone, Copy, Debug)]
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
    /// How closed the eyes are, from a blink or sleep.
    closed: f32,
    smile: f32,
    mouth_width: f32,
    curiosity: f32,
    tool: f32,
    sleep: f32,
    cheeks: f32,
    smirk: f32,
    /// How open each flap is.
    flaps: [f32; 4],
    /// How far below its place the entrance holds Nori, in sheet units.
    feed: f32,
    occluded: bool,
    mouth: f32,
}

impl Snapshot {
    pub(crate) fn of(motion: &Motion) -> Self {
        let pose = motion.pose();
        let (bend, curl) = motion.paper();
        let f = &motion.face;
        let sleep = f.sleep.position.clamp(0., 1.);
        let blink = ((1. - motion.blink.position) / 0.92).clamp(0., 1.);
        let entrance = motion.entrance();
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
            // Sleep closes the eyes by shape, not by squashing them flat.
            eye_height: f.height.position.max(sleep),
            closed: blink.max(sleep),
            smile: f.smile.position,
            mouth_width: f.mouth_width.position,
            curiosity: f.curiosity.position,
            tool: f.tool.position,
            sleep,
            cheeks: f.cheeks.position.clamp(0., 1.),
            smirk: f.smirk.position,
            flaps: std::array::from_fn(|i| motion.flaps[i].position),
            feed: entrance.map_or(0., |e| e.feed),
            occluded: entrance.is_some_and(|e| e.occluded),
            mouth: entrance.map_or(1., |e| e.mouth),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_artwork_rigs_into_three_aligned_poses_and_a_face() {
        let rig = Rig::load();
        assert_eq!(rig.parts.len(), 5);
        assert_eq!(
            rig.face_after, 3,
            "the face sits between the sheet and its flaps"
        );
        let flaps: Vec<_> = rig.parts.iter().filter_map(|p| p.flap).collect();
        assert_eq!(flaps, [Flap::Left, Flap::Right, Flap::Top, Flap::Bottom]);
        for part in &rig.parts {
            assert_eq!(part.awake.0.len(), part.rest.0.len());
        }
        // Every flap is stored folded onto the sheet, back colour outward.
        let sheet = rig.parts.iter().find(|p| p.flap.is_none()).unwrap();
        for part in rig.parts.iter().filter(|p| p.flap.is_some()) {
            assert!(!is_open(&part.awake, sheet.awake.center()));
        }
        // Open eyes are much taller than the closed, sleeping ones.
        let height = |s: &Shape| {
            let ys: Vec<f32> = s.points().map(|p| p.y).collect();
            ys.iter().cloned().fold(f32::MIN, f32::max)
                - ys.iter().cloned().fold(f32::MAX, f32::min)
        };
        assert!(height(&rig.eyes[0].open) > 3. * height(&rig.eyes[0].closed));
    }

    #[test]
    fn a_flap_swings_through_edge_on_to_its_mirror_image() {
        let flap =
            Shape::parse("M0 0Q2 0 5 0Q7 0 10 0Q9 3 7.5 5Q6 8 5 10Q4 8 2.5 5Q1 3 0 0Z").straight();
        let edge_on = swing(&flap, 0.5);
        assert!(
            edge_on.points().all(|p| p.y.abs() < 1e-4),
            "flat onto the crease"
        );
        let open = swing(&flap, 1.);
        assert!(
            (open.corner(4).y + 10.).abs() < 1e-4,
            "mirrored across the crease"
        );
        assert_eq!(swing(&flap, 0.).corner(4), flap.corner(4));
    }

    struct SvgPen(String);

    impl SvgPen {
        fn d(path: &[Op]) -> String {
            let xy = |p: Point<Pixels>| format!("{:.2} {:.2}", f32::from(p.x), f32::from(p.y));
            path.iter()
                .map(|op| match *op {
                    Op::Move(p) => format!("M{}", xy(p)),
                    Op::Line(p) => format!("L{}", xy(p)),
                    Op::Quad(c, p) => format!("Q{} {}", xy(c), xy(p)),
                    Op::Cubic(a, b, p) => format!("C{} {} {}", xy(a), xy(b), xy(p)),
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
        fn fill(&mut self, path: &[Op], color: Rgba) {
            self.0 += &format!(
                r#"<path d="{}" fill="{}"/>"#,
                Self::d(path),
                Self::color(color)
            );
        }
        fn stroke(&mut self, path: &[Op], width: f32, color: Rgba) {
            self.0 += &format!(
                r#"<path d="{}" fill="none" stroke="{}" stroke-width="{width:.2}" stroke-linecap="round"/>"#,
                Self::d(path),
                Self::color(color)
            );
        }
    }

    /// Draw `snapshot` as one SVG cell of a contact sheet.
    fn cell(rig: &Rig, snapshot: &Snapshot, size: f32, dark: bool) -> String {
        let bounds = Bounds::new(point(px(0.), px(0.)), gpui::size(px(size), px(size)));
        let (scale, origin) = Rig::fit(bounds);
        let mut pen = SvgPen(String::new());
        rig.paint_posed(snapshot, scale, origin, dark, &mut pen);
        if snapshot.occluded {
            let edge = f32::from(origin.y) + (TOP + (EDGE - 25.15) * K) * scale;
            format!(
                r#"<clipPath id="e"><rect width="{size}" height="{edge}"/></clipPath><g clip-path="url(#e)">{}</g>"#,
                pen.0
            )
        } else {
            pen.0
        }
    }

    /// Render a contact sheet of Nori's poses into `$NORI_SHEET`, to look at
    /// the rig without a window: `NORI_SHEET=/tmp/nori cargo test contact`.
    #[test]
    fn contact_sheet_of_poses() {
        use super::super::gestures::Action;
        use super::super::motion::{Activity, Expression, Intent};
        let Ok(dir) = std::env::var("NORI_SHEET") else {
            return;
        };
        let rig = Rig::load();
        let run = |m: &mut Motion, seconds: f32| {
            for _ in 0..(seconds * 120.) as usize {
                m.advance(1. / 120.);
            }
        };
        let mut poses: Vec<(&str, Motion)> = Vec::new();
        poses.push(("awake", Motion::new(Intent::default(), 0)));
        let mut m = Motion::new(Intent::default(), 0);
        run(&mut m, 1.1);
        poses.push(("idle float", m));
        for (name, at) in [
            ("celebrate crouch", 0.25),
            ("celebrate jump", 0.6),
            ("celebrate land", 0.95),
        ] {
            let mut m = Motion::new(Intent::default(), 0);
            m.react("c", Action::Celebrate, 1.);
            run(&mut m, at);
            poses.push((name, m));
        }
        let mut m = Motion::new(Intent::default(), 0);
        m.react("a", Action::Acknowledge, 1.);
        run(&mut m, 0.45);
        poses.push(("acknowledge", m));
        for (name, expression, activity) in [
            ("curious", Expression::Curious, Activity::Waiting),
            ("concerned", Expression::Concerned, Activity::Stopped),
            ("asleep", Expression::Asleep, Activity::Idle),
            ("happy done", Expression::Happy, Activity::Stopped),
        ] {
            let mut m = Motion::new(Intent::default(), 0);
            m.set_intent(Intent {
                expression,
                activity,
                attentive: expression == Expression::Curious,
                ..Intent::default()
            });
            run(&mut m, 2.);
            poses.push((name, m));
        }
        let mut m = Motion::new(Intent::default(), 0);
        m.poke(102., 80.);
        run(&mut m, 0.12);
        poses.push(("poke side", m));
        for (name, at) in [("entrance peek", 2.), ("entrance launch", 3.95)] {
            let mut m = Motion::new(Intent::default(), 0);
            m.enter("w");
            run(&mut m, at);
            poses.push((name, m));
        }
        let size = 240.;
        for dark in [false, true] {
            let mut svg = String::new();
            for (i, (name, motion)) in poses.iter().enumerate() {
                let (x, y) = ((i % 4) as f32 * size, (i / 4) as f32 * (size + 24.));
                svg += &format!(
                    r#"<g transform="translate({x} {y})"><rect width="{size}" height="{size}" fill="{}"/>{}<text x="8" y="{}" font-family="sans-serif" font-size="14" fill="{}">{name}</text></g>"#,
                    if dark { "#1d1d1f" } else { "#f6f5f1" },
                    cell(&rig, &Snapshot::of(motion), size, dark),
                    size + 18.,
                    if dark { "#ddd" } else { "#333" },
                );
            }
            let rows = poses.len().div_ceil(4) as f32;
            let file = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" style="background:{}">{svg}</svg>"#,
                size * 4.,
                rows * (size + 24.),
                if dark { "#111" } else { "#fff" }
            );
            let name = if dark { "dark.svg" } else { "light.svg" };
            std::fs::write(std::path::Path::new(&dir).join(name), file).unwrap();
        }
    }

    #[test]
    fn a_click_maps_back_to_the_sheet() {
        let bounds = Bounds::new(point(px(0.), px(0.)), gpui::size(px(240.), px(220.)));
        let (x, y) = Rig::sheet_point(bounds, bounds.center());
        // The middle of the view lands on the middle of the sheet.
        assert!((x - 70.).abs() < 1. && (40. ..90.).contains(&y), "{x} {y}");
    }
}
