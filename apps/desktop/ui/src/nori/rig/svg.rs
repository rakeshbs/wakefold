//! SVG output for Nori’s web preview and pose sheets.
use super::*;

#[derive(Default)]
pub(super) struct SvgPen {
    pub(super) eyes: Option<Box<SvgPen>>,
    pub(super) body: String,
    pub(super) next: usize,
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
    fn eye_layer(&mut self) -> &mut dyn Pen {
        match self {
            Self {
                eyes: Some(eyes), ..
            } => eyes.as_mut(),
            pen => pen,
        }
    }

    fn fill(&mut self, path: &[Op], fill: Fill) {
        let paint = match fill {
            Fill::Solid(c) => Self::color(c),
            Fill::Linear {
                start,
                end,
                from,
                to,
            } => {
                self.next += 1;
                self.body += &format!(
                    r#"<linearGradient id="g{}" gradientUnits="userSpaceOnUse" x1="{:.2}" y1="{:.2}" x2="{:.2}" y2="{:.2}"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient>"#,
                    self.next,
                    start.0,
                    start.1,
                    end.0,
                    end.1,
                    Self::color(from),
                    Self::color(to)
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
        if pixels.write_to(&mut png, image::ImageFormat::Png).is_err() {
            return;
        }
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
