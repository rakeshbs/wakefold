//! Nori's origami artwork, rigged so the motion simulation can pose it.
//!
//! The bundled Living Paper SVG animates every part through the same path
//! structure, so poses blend point by point. Three of its frames are used:
//! the awake pose Nori normally holds, the folded rest pose it sinks into
//! asleep, and the wide pose it opens toward with joy. Everything else (the
//! float, lean, squash, bend, blink, gaze and smile) is drawn procedurally.
use gpui::{Bounds, ContentMask, PathBuilder, Pixels, Point, Rgba, Window, point, px, rgb};
use roxmltree::{Document, Node};
use svgtypes::{PathParser, PathSegment};

use super::entrance::EDGE;
use super::motion::Motion;

/// Seconds into the SVG's 8.8 s timeline for each pose used.
const REST: f32 = 0.;
const AWAKE: f32 = 2.05;
const WIDE: f32 = 4.;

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

/// One body part in the three poses, already aligned to the awake pose.
struct Part {
    awake: Shape,
    rest: Shape,
    wide: Shape,
    color: (u32, u32),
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
        let (rest_shift, wide_shift) = (shift(REST), shift(WIDE));
        let pose = |node: Node, at: f32, by: P| {
            let all = path_frames(node);
            Shape::parse(all[index(all.len(), at)]).map(|p| p.add(by))
        };
        let color = |node: Node, at: f32| match samples(node, "fill") {
            Some(colors) => hex(colors[index(colors.len(), at)]),
            None => hex(node.attribute("fill").unwrap_or("#000000")),
        };
        let mut parts = Vec::new();
        let mut face_after = 0;
        for node in &paths {
            match node.attribute("data-part") {
                Some("eye-left" | "eye-right" | "mouth") => face_after = parts.len(),
                Some(_) => parts.push(Part {
                    awake: pose(*node, AWAKE, P::default()),
                    rest: pose(*node, REST, rest_shift),
                    wide: pose(*node, WIDE, wide_shift),
                    color: (color(*node, AWAKE), color(*node, REST)),
                }),
                None => {}
            }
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
                self.paint_posed(pose, scale, origin, dark, window)
            });
        } else {
            self.paint_posed(pose, scale, origin, dark, window);
        }
    }

    fn paint_posed(
        &self,
        pose: &Snapshot,
        scale: f32,
        origin: Point<Pixels>,
        dark: bool,
        window: &mut Window,
    ) {
        let feed = pose.feed * K;
        let screen = |p: P| origin + point(px(p.x * scale), px((p.y + feed) * scale));
        let (sin, cos) = pose.rotation.to_radians().sin_cos();
        let body = |p: P| {
            let d = p.sub(PIVOT);
            let (x, y) = (d.x * pose.sx, d.y * pose.sy);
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
            |shape: &Shape, color: Rgba, window: &mut Window, f: &dyn Fn(P) -> Point<Pixels>| {
                let mut builder = PathBuilder::fill();
                trace(&mut builder, shape, f);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            };
        let tone = |color: u32| shade(color, dark);
        for (i, part) in self.parts.iter().enumerate() {
            let shape = part
                .awake
                .lerp(&part.rest, pose.sleep)
                .lerp(&part.wide, pose.unfold);
            let color = mix(tone(part.color.0), tone(part.color.1), pose.sleep);
            fill(&shape, color, window, &|p| body(paper(p)));
            if i + 1 == self.face_after.max(1) {
                self.paint_face(pose, scale, &paper, &body, dark, window);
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
        window: &mut Window,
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
            let mut builder = PathBuilder::fill();
            trace(&mut builder, &shape, body);
            if let Ok(path) = builder.build() {
                window.paint_path(path, shade(eye.color, dark));
            }
            if pose.cheeks > 0.01 {
                let cheek = at.add(P { x: 0., y: 11. });
                let mut builder = PathBuilder::fill();
                ellipse(&mut builder, cheek, 5.2, 2.5, body);
                if let Ok(path) = builder.build() {
                    let blush = rgb(0xff7b8c);
                    window.paint_path(
                        path,
                        Rgba {
                            a: pose.cheeks * 0.35,
                            ..blush
                        },
                    );
                }
            }
        }
        let (awake, rest, ink) = self.mouth;
        let mid = awake.lerp(rest, pose.sleep).add(mount).add(P {
            x: pose.smirk * K,
            y: 0.,
        });
        let half = 4.4 * pose.mouth_width;
        let mut builder = PathBuilder::stroke(px(2. * scale));
        builder.move_to(body(P {
            x: mid.x - half,
            y: mid.y,
        }));
        builder.curve_to(
            body(P {
                x: mid.x + half,
                y: mid.y,
            }),
            body(P {
                x: mid.x,
                y: mid.y + pose.smile * 4.4,
            }),
        );
        if let Ok(path) = builder.build() {
            let ink = shade(ink, dark);
            window.paint_path(
                path,
                Rgba {
                    a: ink.a * pose.mouth,
                    ..ink
                },
            );
        }
    }
}

fn trace(builder: &mut PathBuilder, shape: &Shape, f: &dyn Fn(P) -> Point<Pixels>) {
    for seg in &shape.0 {
        match *seg {
            Seg::Move(a) => builder.move_to(f(a)),
            Seg::Quad(c, to) => builder.curve_to(f(to), f(c)),
            Seg::Cubic(c1, c2, to) => builder.cubic_bezier_to(f(to), f(c1), f(c2)),
            Seg::Close => builder.close(),
        }
    }
}

fn ellipse(builder: &mut PathBuilder, c: P, rx: f32, ry: f32, f: &dyn Fn(P) -> Point<Pixels>) {
    const K4: f32 = 0.5523;
    let at = |x: f32, y: f32| {
        f(P {
            x: c.x + x,
            y: c.y + y,
        })
    };
    builder.move_to(at(rx, 0.));
    builder.cubic_bezier_to(at(0., ry), at(rx, ry * K4), at(rx * K4, ry));
    builder.cubic_bezier_to(at(-rx, 0.), at(-rx * K4, ry), at(-rx, ry * K4));
    builder.cubic_bezier_to(at(0., -ry), at(-rx, -ry * K4), at(-rx * K4, -ry));
    builder.cubic_bezier_to(at(rx, 0.), at(rx * K4, -ry), at(rx, -ry * K4));
    builder.close();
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
    unfold: f32,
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
            unfold: f.unfold.position.clamp(0., 1.),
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
        for part in &rig.parts {
            assert_eq!(part.awake.0.len(), part.rest.0.len());
            assert_eq!(part.awake.0.len(), part.wide.0.len());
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
    fn a_click_maps_back_to_the_sheet() {
        let bounds = Bounds::new(point(px(0.), px(0.)), gpui::size(px(240.), px(220.)));
        let (x, y) = Rig::sheet_point(bounds, bounds.center());
        // The middle of the view lands on the middle of the sheet.
        assert!((x - 70.).abs() < 1. && (40. ..90.).contains(&y), "{x} {y}");
    }
}
