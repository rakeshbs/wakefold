// Small line icons are drawn in the same logical coordinate system at every display scale.
use gpui::{Bounds, PathBuilder, Pixels, canvas, point, prelude::*, px, rgb};
use svgtypes::{PathParser, PathSegment};

#[derive(Clone, Copy)]
pub enum Icon {
    Plus,
    Chat,
    Computer,
    Person,
    Download,
    External,
    Attach,
    Sidebar,
    Search,
    Refresh,
    New,
    Home,
    Pin,
    More,
    Library,
    History,
    Calendar,
    Folder,
    File,
    Pdf,
    Dashboard,
    Spreadsheet,
    Down,
    Right,
    Close,
    Arrow,
    Stop,
    Pause,
    Alert,
    Resume,
    Check,
    Plug,
    Gate,
    Copy,
    Sun,
    Moon,
}

impl Icon {
    fn path(self) -> &'static str {
        match self {
            Self::Plus => "M12 4 L12 20 M4 12 L20 12",
            Self::Chat => "M3 4 L21 4 L21 17 L8 17 L3 21 Z",
            Self::Computer => "M5 4 L19 4 L19 16 L5 16 Z M2 20 L22 20 L19 16 M2 20 L5 16",
            Self::Person => {
                "M16 8 C16 13 8 13 8 8 C8 3 16 3 16 8 Z M4 21 L4 19 Q4 15 9 15 L15 15 Q20 15 20 19 L20 21 Z"
            }
            Self::Download => "M12 3 L12 16 M6 10 L12 16 L18 10 M4 20 L20 20",
            Self::External => "M13 3 L21 3 L21 11 M21 3 L11 13 M10 5 L4 5 L4 20 L19 20 L19 14",
            Self::Attach => {
                "M8 14 L15 7 Q18 4 20 7 Q21 9 19 11 L10 20 Q6 24 3 20 Q1 17 5 13 L15 3 Q18 0 21 3"
            }
            Self::Sidebar => "M3 4 L21 4 L21 20 L3 20 Z M9 4 L9 20",
            Self::Search => {
                "M16 16 L21 21 M18 10.5 C18 14.65 14.65 18 10.5 18 C6.35 18 3 14.65 3 10.5 C3 6.35 6.35 3 10.5 3 C14.65 3 18 6.35 18 10.5 Z"
            }
            Self::Refresh => {
                "M20 5 L20 10 L15 10 M20 10 C19 5 14 3 10 4 C4 5 2 11 5 16 C8 22 17 21 20 15"
            }
            Self::New => {
                "M4 12 L4 19 Q4 21 6 21 L18 21 Q20 21 20 19 L20 13 M4 10 L4 6 Q4 4 6 4 L13 4 M10 15 L11 11 L18.5 3.5 Q19.5 2.5 20.5 3.5 L21 4 Q22 5 21 6 L13.5 13.5 Z"
            }
            Self::Home => {
                "M3 11 L12 3 L21 11 M5 10 L5 21 L10 21 L10 15 L14 15 L14 21 L19 21 L19 10"
            }
            Self::Pin => "M9 3 L15 3 L15 9 L18 13 L18 15 L6 15 L6 13 L9 9 Z M12 15 L12 22",
            Self::More => "M4 12 L6 12 M11 12 L13 12 M18 12 L20 12",
            Self::Library => {
                "M3 5 L7 5 L7 20 L3 20 Z M10 5 L13.5 5 L13.5 20 L10 20 Z M16 6 L19.2 5 L23 19.2 L19.6 20 Z"
            }
            Self::Calendar => {
                "M5 5 L19 5 Q21 5 21 7 L21 19 Q21 21 19 21 L5 21 Q3 21 3 19 L3 7 Q3 5 5 5 Z M7 3 L7 7 M17 3 L17 7 M3 10 L21 10 M8 15 L11 18 L16 13"
            }
            Self::History => {
                "M3 11 C3.5 6 7 3 12 3 C17 3 21 7 21 12 C21 17 17 21 12 21 C8.5 21 5.5 19 4 16.5 M2 6 L2.8 11.4 L8 10.5 M12 7 L12 12 L15.6 14.5"
            }
            Self::Folder => {
                "M3 7 Q3 5 5 5 L10 5 L12 8 L19 8 Q21 8 21 10 L21 17 Q21 19 19 19 L5 19 Q3 19 3 17 Z"
            }
            Self::File => {
                "M5 3 L14 3 L19 8 L19 21 L5 21 Z M14 3 L14 8 L19 8 M8 12 L16 12 M8 15.5 L14 15.5"
            }
            Self::Pdf => "M3 1.5 L15 1.5 L21 7.5 L21 22.5 L3 22.5 Z M15 1.5 L15 7.5 L21 7.5",
            Self::Dashboard => {
                "M3 3 L10 3 L10 14 L3 14 Z M14 3 L21 3 L21 9 L14 9 Z M3 18 L10 18 L10 21 L3 21 Z M14 13 L21 13 L21 21 L14 21 Z"
            }
            Self::Spreadsheet => "M3 4 L21 4 L21 20 L3 20 Z M3 9 L21 9 M3 14 L21 14 M10 9 L10 20",
            Self::Down => "M6 9 L12 15 L18 9",
            Self::Right => "M9 6 L15 12 L9 18",
            Self::Close => "M6 6 L18 18 M18 6 L6 18",
            Self::Stop => "M6 6 L18 6 L18 18 L6 18 Z",
            Self::Pause => "M8 5 L8 19 M16 5 L16 19",
            Self::Alert => "M12 3 C24 3 24 21 12 21 C0 21 0 3 12 3 Z M12 7 L12 13 M12 16 L12 16.5",
            Self::Resume => "M7 4 L20 12 L7 20 Z",
            Self::Arrow => "M12 20 L12 4 M5.5 10.5 L12 4 L18.5 10.5",
            Self::Check => "M4 12 L9 17 L20 6",
            Self::Plug => "M8 3 L8 8 M16 3 L16 8 M5 8 L19 8 L19 10 Q19 15 14 16 L12 16 L12 21",
            Self::Gate => {
                "M12 3 L20 6 L20 12 Q20 17 12 21 Q4 17 4 12 L4 6 Z M8.5 11.5 L11 14 L15.8 9"
            }
            Self::Sun => {
                "M16 12 C16 17.4 8 17.4 8 12 C8 6.6 16 6.6 16 12 Z M12 2 L12 4 M12 20 L12 22 M2 12 L4 12 M20 12 L22 12 M5 5 L6.5 6.5 M17.5 17.5 L19 19 M19 5 L17.5 6.5 M6.5 17.5 L5 19"
            }
            Self::Moon => "M20 14 Q18 20 12 20 C2 20 1 7 10 4 C6 12 13 18 20 14 Z",
            Self::Copy => "M8 7 L20 7 L20 21 L8 21 Z M5 17 L3 17 L3 3 L15 3 L15 5",
        }
    }
    pub fn draw(self, width: f32, color: u32) -> impl IntoElement {
        self.draw_turned(width, color, 0.)
    }
    /// Draw turned clockwise by `quarters` of a right angle around the center.
    pub fn draw_turned(self, width: f32, color: u32, quarters: f32) -> impl IntoElement {
        draw_paths(
            width,
            color,
            [(
                self.path(),
                quarters * std::f32::consts::FRAC_PI_2,
                (12., 12.),
            )],
        )
    }
}

pub(crate) fn trash(color: u32, open: f32) -> impl IntoElement {
    draw_paths(
        16.,
        color,
        [
            (
                "M6 6 L7 21 L17 21 L18 6 M10 10 L10 17 M14 10 L14 17",
                0.,
                (12., 12.),
            ),
            ("M4 6 L20 6 M9 6 L9 3 L15 3 L15 6", -0.42 * open, (4., 6.)),
        ],
    )
}

fn draw_paths<const N: usize>(
    width: f32,
    color: u32,
    paths: [(&'static str, f32, (f32, f32)); N],
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b: Bounds<Pixels>, _, w, _| {
            let mut p = PathBuilder::stroke(px(width * 0.075));
            for (path, angle, (pivot_x, pivot_y)) in paths {
                let (sin, cos) = angle.sin_cos();
                let xy = |x: f64, y: f64| {
                    let (x, y) = (x as f32 - pivot_x, y as f32 - pivot_y);
                    let (x, y) = (x * cos - y * sin + pivot_x, x * sin + y * cos + pivot_y);
                    b.origin + point(px(x * width / 24.), px(y * width / 24.))
                };
                for s in PathParser::from(path) {
                    match s.expect("bundled icon path") {
                        PathSegment::MoveTo { x, y, .. } => p.move_to(xy(x, y)),
                        PathSegment::LineTo { x, y, .. } => p.line_to(xy(x, y)),
                        PathSegment::Quadratic { x1, y1, x, y, .. } => {
                            p.curve_to(xy(x, y), xy(x1, y1))
                        }
                        PathSegment::CurveTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x,
                            y,
                            ..
                        } => p.cubic_bezier_to(xy(x, y), xy(x1, y1), xy(x2, y2)),
                        PathSegment::ClosePath { .. } => p.close(),
                        _ => unreachable!("unsupported icon segment"),
                    }
                }
            }
            if let Ok(path) = p.build() {
                w.paint_path(path, rgb(color));
            }
        },
    )
    .size(px(width))
    .flex_none()
}
