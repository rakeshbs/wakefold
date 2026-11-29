//! Soft shadows cast onto the sheet by a disk-shaped light.
use std::sync::LazyLock;

use gpui::{Bounds, Pixels, Point, Rgba, point, px, size};
use image::RgbaImage;
use tiny_skia::{BlendMode, FillRule, Mask, Paint, Path, PathBuilder, Pixmap, Transform};

use super::{paper::V3, rig::Op};

/// At one sheet unit of lift, the projected edge spreads half a unit to either side.
const LIGHT_RADIUS: f32 = 0.5;
/// Each direction contributes exactly five levels to an eight-bit coverage mask.
const SAMPLES: usize = 51;
static LIGHT_DISK: LazyLock<[(f32, f32); SAMPLES]> = LazyLock::new(|| {
    let golden_angle = std::f32::consts::PI * (3. - 5f32.sqrt());
    std::array::from_fn(|i| {
        let radius = LIGHT_RADIUS * ((i as f32 + 0.5) / SAMPLES as f32).sqrt();
        let (sin, cos) = (i as f32 * golden_angle).sin_cos();
        (radius * cos, radius * sin)
    })
});

pub(super) struct FoldShadow<'a> {
    pub flap: &'a [V3],
    pub sheet: &'a [Op],
    pub center_slope: (f32, f32),
    pub project: &'a dyn Fn(V3) -> Point<Pixels>,
    pub color: Rgba,
}

impl FoldShadow<'_> {
    pub(super) fn project_vertex(&self, p: V3, slope: (f32, f32)) -> Point<Pixels> {
        (self.project)(V3::new(p.x + p.z * slope.0, p.y + p.z * slope.1, 0.))
    }

    /// Return the visible shadow in window coordinates, sampled at display resolution.
    pub(super) fn rasterize(&self, scale: f32) -> Option<(Bounds<Pixels>, RgbaImage)> {
        let sheet = sheet_path(self.sheet)?;
        let mut projections = Vec::with_capacity(SAMPLES);
        for &(dx, dy) in &*LIGHT_DISK {
            let slope = (self.center_slope.0 + dx, self.center_slope.1 + dy);
            let mut path = PathBuilder::new();
            for (i, &vertex) in self.flap.iter().enumerate() {
                let p = self.project_vertex(vertex, slope);
                let (x, y) = (f32::from(p.x), f32::from(p.y));
                if i == 0 {
                    path.move_to(x, y);
                } else {
                    path.line_to(x, y);
                }
            }
            path.close();
            if let Some(path) = path.finish() {
                projections.push(path);
            }
        }
        let extent = |p: &Path| {
            let r = p.bounds();
            Bounds::from_corners(point(r.left(), r.top()), point(r.right(), r.bottom()))
        };
        let bounds = projections
            .iter()
            .map(extent)
            .reduce(|a, b| a.union(&b))?
            .intersect(&extent(&sheet));
        if bounds.size.width <= 0. || bounds.size.height <= 0. {
            return None;
        }
        let left = (bounds.left() * scale).floor();
        let top = (bounds.top() * scale).floor();
        let width = ((bounds.right() * scale).ceil() - left) as u32;
        let height = ((bounds.bottom() * scale).ceil() - top) as u32;
        let local = Transform::from_row(scale, 0., 0., scale, -left, -top);
        let mut coverage = Pixmap::new(width, height)?;
        let mut sample = Paint {
            blend_mode: BlendMode::Plus,
            ..Paint::default()
        };
        sample.set_color_rgba8(0, 0, 0, (255 / SAMPLES) as u8);
        for path in &projections {
            coverage.fill_path(path, &sample, FillRule::Winding, local, None);
        }
        let mut receiver = Mask::new(width, height)?;
        receiver.fill_path(&sheet, FillRule::Winding, true, local);
        coverage.apply_mask(&receiver);

        let mut pixels = RgbaImage::from_raw(width, height, coverage.take())?;
        let c = self.color;
        let rgb = [c.r, c.g, c.b].map(|v| (v * 255.).round() as u8);
        for p in pixels.pixels_mut() {
            p.0[..3].copy_from_slice(&rgb);
            p.0[3] = (f32::from(p.0[3]) * c.a).round() as u8;
        }
        Some((
            Bounds::new(
                point(px(left / scale), px(top / scale)),
                size(px(width as f32 / scale), px(height as f32 / scale)),
            ),
            pixels,
        ))
    }
}

fn sheet_path(ops: &[Op]) -> Option<Path> {
    let mut path = PathBuilder::new();
    for &op in ops {
        match op {
            Op::Move(p) => path.move_to(p.x.into(), p.y.into()),
            Op::Line(p) => path.line_to(p.x.into(), p.y.into()),
            Op::Quad(c, p) => path.quad_to(c.x.into(), c.y.into(), p.x.into(), p.y.into()),
            Op::Close => path.close(),
        }
    }
    path.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lifted_edge_softens_while_contact_and_the_sheet_boundary_stay_crisp() {
        let xy = |x, y| point(px(x), px(y));
        let sheet = [
            Op::Move(xy(0., 0.)),
            Op::Line(xy(40., 0.)),
            Op::Line(xy(40., 40.)),
            Op::Line(xy(8., 40.)),
            Op::Quad(xy(0., 40.), xy(0., 32.)),
            Op::Close,
        ];
        let flap = [
            V3::new(0., 4., 0.),
            V3::new(24., 4., 0.),
            V3::new(24., 36., 12.),
            V3::new(0., 36., 12.),
        ];
        let shadow = FoldShadow {
            flap: &flap,
            sheet: &sheet,
            center_slope: (0., 0.),
            project: &|p| xy(p.x, p.y),
            color: gpui::rgb(0x14463c),
        };
        for scale in [1., 2.] {
            let (bounds, pixels) = shadow.rasterize(scale).expect("shadow falls on the sheet");
            let alpha = |x, y| {
                let p = (xy(x, y) - bounds.origin) * scale;
                pixels
                    .get_pixel_checked(f32::from(p.x).floor() as u32, f32::from(p.y).floor() as u32)
                    .map_or(0, |p| p.0[3])
            };
            assert_eq!(alpha(12., 12.), 255, "the whole light is blocked");
            assert_eq!(alpha(25., 5.), 0, "the crease is in contact");
            assert!(
                (1..250).contains(&alpha(25., 32.)),
                "the lifted edge partly blocks the light"
            );
            assert_eq!(alpha(0., 39.), 0, "the rounded corner receives no shadow");
            assert_eq!(
                pixels,
                shadow.rasterize(scale).unwrap().1,
                "steady light samples"
            );
        }
    }
}
