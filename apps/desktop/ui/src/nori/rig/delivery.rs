//! A small sheet leaves Nori, unfolds into an agent, then carries a result home.
use super::*;
use crate::nori::{Intent, paper::Place};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Delegate,
    Report,
}

fn ease(start: f32, end: f32, progress: f32) -> f32 {
    let t = ((progress - start) / (end - start)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

impl Delivery {
    pub(crate) fn seconds(self) -> f32 {
        match self {
            Self::Delegate => 0.72,
            Self::Report => 0.86,
        }
    }

    /// Both endpoints are measured after layout, including scrolling and tab resizes.
    pub(crate) fn paint(
        self,
        t: f32,
        color: usize,
        nori: Bounds<Pixels>,
        card: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dark = crate::theme::current(cx) == crate::theme::Theme::Dark;
        let rig = Rig::for_child(color);
        let mut pen = WindowPen { window, cx };
        if !pen.window.content_mask().bounds.contains(&nori.center()) {
            rig.draw(
                &Snapshot::of(&Motion::new(Intent::default(), 0)),
                card,
                dark,
                Framing::Portrait,
                &mut pen,
            );
            return;
        }
        self.draw(t, &rig, (nori, card), dark, &mut pen);
    }

    fn draw(
        self,
        t: f32,
        rig: &Rig,
        (nori, card): (Bounds<Pixels>, Bounds<Pixels>),
        dark: bool,
        pen: &mut dyn Pen,
    ) {
        let (parent_scale, x, y) = Rig::fit(nori, Framing::Portrait);
        let (scale, tx, ty) = Rig::fit(card, Framing::Portrait);
        // Peel away from Nori's top right corner. The packet traces a short
        // arc even for a nearby card, without climbing out of a long turn.
        let (x, y) = (x + 39. * parent_scale, y - 31. * parent_scale);
        let position = |p: f32| {
            let lift = 4. * p * (1. - p);
            let arc = ((tx - x).hypot(ty - y) * 0.29).min(48.);
            (x + (tx - x) * p, y + (ty - y) * p - arc * lift)
        };
        let mut sheet = Snapshot::of(&Motion::new(Intent::default(), 0));
        match self {
            Self::Delegate => {
                let p = ease(0.02, 0.91, t);
                let (x, y) = position(p);
                let open = ease(0.38, 0.82, t);
                let size = scale * ease(0., 0.24, t) * (0.67 + 0.33 * open);
                if size < 0.001 {
                    return;
                }
                sheet.rotation = -32. * (1. - p) + 14. * (p * std::f32::consts::PI).sin();
                sheet.entrance = Some(Entrance {
                    unfolded: open,
                    eyes: ease(0.74, 0.96, t),
                    ..Default::default()
                });
                sheet.folds = vec![Fold::strip(Place::Left, 50., 0., open, 1.)];
                let settle = ease(0.84, 0.91, t) - ease(0.91, 1., t);
                sheet.sy -= 0.26 * settle;
                sheet.sx += 0.26 * settle;
                let parent = Rig::load();
                let tint = ease(0.08, 0.52, t);
                let mix = |from, to| u32::from(rgb(from).blend(rgb(to).alpha(tint))) >> 8;
                let paper = Rig {
                    front: (
                        mix(parent.front.0, rig.front.0),
                        mix(parent.front.1, rig.front.1),
                    ),
                    ink: rig.ink,
                };
                paper.draw_at(&sheet, (size, x, y), dark, false, pen);
            }
            Self::Report => {
                let p = ease(0.38, 1., t);
                let (x, y) = position(1. - p);
                let size = scale * (1. - ease(0.79, 1., t));
                if size < 0.001 {
                    return;
                }
                // Turn the bottom edge up over the smile, then seal the flap.
                let fold = ease(0., 0.27, t);
                let front = rgb(if dark { rig.front.1 } else { rig.front.0 });
                if fold < 1. {
                    sheet.closed = ease(0., 0.16, t);
                    sheet.smile = 1.;
                    sheet.folds = vec![Fold::strip(Place::Bottom, 34., 0., 1. - fold, 1.)];
                    let center = y + 17. * size * fold;
                    let flap = ease(0.14, 0.27, t);
                    if flap > 0. {
                        let top = center - 45. * size;
                        pen.fill(
                            &polygon(&[
                                point(px(x - 50. * size), px(top)),
                                point(px(x + 50. * size), px(top)),
                                point(px(x), px(top - 39. * size * flap)),
                            ]),
                            Fill::Solid(shade(front, 1.12)),
                        );
                    }
                    rig.draw_at(&sheet, (size, x, center), dark, false, pen);
                } else {
                    let angle = (p * std::f32::consts::PI).sin() * -0.38;
                    let (sin, cos) = angle.sin_cos();
                    let at = |u: f32, v: f32| {
                        point(
                            px(x + size * (cos * u - sin * v)),
                            px(y + size * (sin * u + cos * v)),
                        )
                    };
                    let (a, b, c, d) = (at(-50., -28.), at(50., -28.), at(50., 28.), at(-50., 28.));
                    let seal = ease(0.27, 0.48, t);
                    let tip = at(0., -28. - 39. * (seal * std::f32::consts::PI).cos());
                    pen.fill(&polygon(&[a, b, c, d]), Fill::Solid(shade(front, 0.85)));
                    pen.fill(&polygon(&[d, at(0., -9.), c]), Fill::Solid(front));
                    pen.fill(&polygon(&[a, b, tip]), Fill::Solid(shade(front, 1.12)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nori::rig::svg::SvgPen;

    #[test]
    fn contact_sheet_of_deliveries() {
        let card = Bounds::new(point(px(5.), px(5.)), size(px(118.), px(108.)));
        let nori = Bounds::new(point(px(-34.), px(36.)), card.size);
        let rig = Rig::for_child(0);
        let mut svg = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="288"><rect width="100%" height="100%" fill="#202322"/>"##,
        );
        for (row, leg) in [Delivery::Delegate, Delivery::Report]
            .into_iter()
            .enumerate()
        {
            for (column, t) in [0.0, 0.15, 0.27, 0.37, 0.52, 0.68, 0.84, 1.]
                .into_iter()
                .enumerate()
            {
                let mut pen = SvgPen {
                    body: String::new(),
                    next: (row * 8 + column) * 100,
                };
                leg.draw(t, &rig, (nori, card), true, &mut pen);
                let hidden = matches!(
                    (leg, column),
                    (Delivery::Delegate, 0) | (Delivery::Report, 7)
                );
                assert_eq!(pen.body.is_empty(), hidden);
                assert!(!pen.body.contains("NaN"));
                svg += &format!(
                    r#"<g transform="translate({} {})">{}</g>"#,
                    column * 128,
                    row * 144 + 23,
                    pen.body
                );
            }
        }
        if let Ok(dir) = std::env::var("NORI_SHEET") {
            std::fs::write(
                std::path::Path::new(&dir).join("delivery.svg"),
                svg + "</svg>",
            )
            .unwrap();
        }
    }
}
