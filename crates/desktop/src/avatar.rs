// Paint the approved Living Paper SVG's sampled paths directly on the GPUI canvas.
use gpui::{
    Bounds, Context, PathBuilder, Pixels, Render, Window, canvas, div, point, prelude::*, px, rgb,
};
use roxmltree::{Document, Node};
use std::{rc::Rc, time::Instant};
use svgtypes::{PathParser, PathSegment};

struct Layer {
    segments: Vec<PathSegment>,
    color: u32,
    stroke: bool,
}
pub struct Artwork {
    frames: Vec<Vec<Layer>>,
    seconds: f32,
}
fn samples<'a>(node: Node<'a, '_>, key: &str) -> Option<Vec<&'a str>> {
    node.children()
        .find(|n| n.attribute("attributeName") == Some(key))?
        .attribute("values")
        .map(|s| s.split(';').collect())
}
impl Artwork {
    pub fn load() -> Rc<Self> {
        let doc = Document::parse(include_str!("../assets/living-paper.svg")).expect("bundled SVG");
        let mut frames: Vec<Vec<Layer>> = Vec::new();
        let duration = doc.descendants().find_map(|n| n.attribute("dur")).unwrap();
        for path in doc.descendants().filter(|n| n.has_tag_name("path")) {
            let shapes = samples(path, "d").expect("animated path");
            if frames.is_empty() {
                frames.resize_with(shapes.len(), Vec::new);
            }
            assert_eq!(shapes.len(), frames.len());
            let colors = samples(path, "fill");
            for (i, d) in shapes.iter().enumerate() {
                let stroke = path.attribute("stroke");
                let color = stroke
                    .or_else(|| colors.as_ref().map(|list| list[i]))
                    .or(path.attribute("fill"))
                    .unwrap();
                frames[i].push(Layer {
                    segments: PathParser::from(*d)
                        .collect::<Result<_, _>>()
                        .expect("valid vector data"),
                    color: u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap(),
                    stroke: stroke.is_some(),
                });
            }
        }
        Rc::new(Self {
            frames,
            seconds: duration.trim_end_matches('s').parse().unwrap(),
        })
    }
    fn index(&self, time: f32) -> usize {
        ((time / self.seconds).clamp(0., 1.) * (self.frames.len() - 1) as f32).round() as usize
    }
    pub fn picture(
        self: &Rc<Self>,
        time: f32,
        width: f32,
        height: f32,
    ) -> impl IntoElement + use<> {
        let art = self.clone();
        let index = self.index(time);
        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, win, cx| {
                let theme = crate::theme::current(cx);
                let scale =
                    (f32::from(bounds.size.width) / 292.).min(f32::from(bounds.size.height) / 252.);
                let origin = bounds.center() - point(px(146. * scale), px(126. * scale));
                let xy =
                    |x: f64, y: f64| origin + point(px(x as f32 * scale), px(y as f32 * scale));
                for layer in &art.frames[index] {
                    let mut builder = if layer.stroke {
                        PathBuilder::stroke(px(2. * scale))
                    } else {
                        PathBuilder::fill()
                    };
                    for segment in &layer.segments {
                        match *segment {
                            PathSegment::MoveTo { abs: true, x, y } => builder.move_to(xy(x, y)),
                            PathSegment::Quadratic {
                                abs: true,
                                x1,
                                y1,
                                x,
                                y,
                            } => builder.curve_to(xy(x, y), xy(x1, y1)),
                            PathSegment::CurveTo {
                                abs: true,
                                x1,
                                y1,
                                x2,
                                y2,
                                x,
                                y,
                            } => builder.cubic_bezier_to(xy(x, y), xy(x1, y1), xy(x2, y2)),
                            PathSegment::ClosePath { .. } => builder.close(),
                            _ => unreachable!(
                                "unsupported path segment in embedded Living Paper artwork"
                            ),
                        }
                    }
                    if let Ok(path) = builder.build() {
                        let mut paper = rgb(layer.color);
                        if theme == crate::theme::Theme::Dark {
                            // Map the SVG's animated shades between its ink and its front face.
                            let ink = rgb(0x183f38);
                            let face = rgb(0x9fe2cf);
                            let shade = ((face.g - paper.g) / (face.g - ink.g)).clamp(0., 1.);
                            paper = rgb(0xf4ac82).blend(rgb(0x472e2a).alpha(shade));
                        }
                        win.paint_path(path, paper);
                    }
                }
            },
        )
        .w(px(width))
        .h(px(height))
        .flex_none()
    }
}

/// Named stretches of the artwork's 8.8 s timeline. Times past the end wrap
/// to the start, so a move can run through the rest pose into waking up.
pub(crate) mod moves {
    /// A span of the timeline, in seconds.
    pub(crate) type Move = (f32, f32);
    /// Unfold from rest into the awake pose.
    pub(crate) const WAKE: Move = (0., 2.05);
    /// Lean back from awake and fold down to think.
    pub(crate) const SETTLE: Move = (2.05, 3.1);
    /// Unfold wide, glide tall, land and wake again.
    pub(crate) const CELEBRATE: Move = (3.1, 10.85);
    /// Stretch up from rest to ask for attention, then settle.
    pub(crate) const ATTENTION: Move = (0.9, 3.1);
    /// The rest pose's slow breathing, which loops seamlessly.
    pub(crate) const BREATHE: Move = (7.9, 9.7);
}

pub struct Character {
    art: Rc<Artwork>,
    size: (f32, f32),
    start: Instant,
    current: moves::Move,
    /// Loops after the current move ends, until cleared.
    idle: Option<moves::Move>,
}
impl Character {
    pub fn still(&self, width: f32, height: f32) -> impl IntoElement + use<> {
        self.art.picture(moves::WAKE.1, width, height)
    }

    pub fn new(art: Rc<Artwork>, size: (f32, f32)) -> Self {
        Self {
            art,
            size,
            start: Instant::now(),
            current: moves::WAKE,
            idle: None,
        }
    }
    pub fn play(&mut self, from: f32, until: f32, cx: &mut Context<Self>) {
        self.perform((from, until), cx);
    }
    /// Start `motion` now, interrupting whatever was playing.
    pub(crate) fn perform(&mut self, motion: moves::Move, cx: &mut Context<Self>) {
        self.start = Instant::now();
        self.current = motion;
        cx.notify();
    }
    /// Loop `motion` once the current move ends, or stop looping with `None`.
    pub(crate) fn idle(&mut self, motion: Option<moves::Move>, cx: &mut Context<Self>) {
        if self.idle != motion {
            self.idle = motion;
            cx.notify();
        }
    }
    /// The timeline position to draw, and whether it is still moving.
    fn time(&self, reduce_motion: bool) -> (f32, bool) {
        let (from, until) = self.current;
        let elapsed = self.start.elapsed().as_secs_f32();
        let t = from + elapsed;
        match self.idle {
            _ if t < until && !reduce_motion => (t, true),
            Some((a, b)) if !reduce_motion => (a + (t - until) % (b - a), true),
            Some((a, _)) => (a, false),
            None => (until, false),
        }
    }
}
impl Render for Character {
    fn render(&mut self, win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (t, moving) = self.time(cx.reduce_motion());
        if moving {
            win.request_animation_frame();
        }
        div()
            .id("living-paper")
            .cursor_pointer()
            .child(
                self.art
                    .picture(t % self.art.seconds, self.size.0, self.size.1),
            )
            .on_click(cx.listener(|this, _, _, cx| this.perform(moves::CELEBRATE, cx)))
    }
}

#[cfg(test)]
impl Character {
    pub(crate) fn motion(&self) -> (moves::Move, Option<moves::Move>) {
        (self.current, self.idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn moves_wrap_past_the_end_and_idle_loops_follow_them() {
        let mut avatar = Character::new(Artwork::load(), (40., 34.));
        let at = |avatar: &mut Character, seconds: f32| {
            avatar.start = Instant::now() - Duration::from_secs_f32(seconds);
        };
        avatar.current = moves::CELEBRATE;
        at(&mut avatar, 6.);
        let (t, moving) = avatar.time(false);
        assert!(moving && (t % avatar.art.seconds - 0.3).abs() < 0.05, "{t}");
        at(&mut avatar, 60.);
        assert_eq!(avatar.time(false), (moves::CELEBRATE.1, false));

        avatar.idle = Some(moves::BREATHE);
        let (t, moving) = avatar.time(false);
        assert!(moving && (moves::BREATHE.0..moves::BREATHE.1).contains(&t));
        // Reduce Motion holds a pose instead of looping.
        assert_eq!(avatar.time(true), (moves::BREATHE.0, false));
    }
}
