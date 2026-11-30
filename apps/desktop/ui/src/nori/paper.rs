//! Nori is one rectangular sheet of origami paper that folds itself anywhere,
//! always inward. A fold is any straight fold line across the sheet: across a
//! corner at any angle, or a strip along an edge tilted like a hand fold. The
//! smaller part beyond the line turns over onto the sheet, toward the viewer
//! or tucked behind; paper never folds outward past its own edges.
//!
//! Mid-fold the paper curls like a page turning, and it lies flat again once
//! fully open or folded. Distances are in sheet units: the sheet spans x -50
//! to 50 and y -45 to 45.
use super::spring::Spring;

pub(crate) const HALF_WIDTH: f32 = 50.;
pub(crate) const HALF_HEIGHT: f32 = 45.;
const W: f32 = 2. * HALF_WIDTH;
const H: f32 = 2. * HALF_HEIGHT;
const PERIMETER: f32 = 2. * W + 2. * H;
/// Above this openness the flap is rendered as part of the flat sheet.
pub(super) const FLAT_OPEN: f32 = 0.97;
/// How strongly a fold in motion curls.
const CURL: f32 = 0.9;
/// Fold speed: critically damped, so folds settle without bouncing.
const FOLD_STIFFNESS: f32 = 180.;
const FOLD_MASS: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl V3 {
    pub(crate) const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    pub(crate) fn add(self, o: V3) -> V3 {
        V3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    pub(crate) fn sub(self, o: V3) -> V3 {
        V3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    pub(crate) fn scale(self, k: f32) -> V3 {
        V3::new(self.x * k, self.y * k, self.z * k)
    }
    pub(crate) fn dot(self, o: V3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub(crate) fn cross(self, o: V3) -> V3 {
        V3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub(crate) fn unit(self) -> V3 {
        let len = self.dot(self).sqrt();
        if len > 0. { self.scale(1. / len) } else { self }
    }
}

/// Where a fold crosses the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Place {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
    Top,
    Right,
    Bottom,
    Left,
}

impl Place {
    pub(crate) const CORNERS: [Place; 4] = [
        Place::TopLeft,
        Place::TopRight,
        Place::BottomRight,
        Place::BottomLeft,
    ];
    pub(crate) const EDGES: [Place; 4] = [Place::Top, Place::Right, Place::Bottom, Place::Left];
    fn is_corner(self) -> bool {
        Place::CORNERS.contains(&self)
    }
}

/// One fold: where its line crosses the sheet, how open it is (1 flat, 0
/// folded flat), and which way it turns (+1 toward the viewer, -1 behind).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fold {
    pub place: Place,
    /// A corner's legs along its top-or-bottom edge and its side edge, or a
    /// strip's depth and tilt.
    pub first: f32,
    pub second: f32,
    pub open: f32,
    pub side: f32,
}

impl Fold {
    pub(crate) fn corner(place: Place, a: f32, b: f32, open: f32, side: f32) -> Self {
        debug_assert!(place.is_corner());
        Self {
            place,
            first: a,
            second: b,
            open,
            side,
        }
    }
    pub(crate) fn strip(place: Place, depth: f32, tilt: f32, open: f32, side: f32) -> Self {
        debug_assert!(!place.is_corner());
        Self {
            place,
            first: depth,
            second: tilt,
            open,
            side,
        }
    }
    /// Whether two folds have the same line and side, so one can move into
    /// the other without first opening flat.
    fn same_crease(&self, other: &Fold) -> bool {
        self.place == other.place
            && self.side == other.side
            && (self.first - other.first).abs() < 0.5
            && (self.place.is_corner() && (self.second - other.second).abs() < 0.5
                || !self.place.is_corner())
    }
    /// Where the fold line meets the sheet's edge, as distances along the
    /// clockwise perimeter from the top-left; the part between is what turns.
    fn chord(&self) -> (f32, f32) {
        let (a, b) = (self.first, self.second);
        let (start, end) = match self.place {
            Place::TopLeft => (PERIMETER - b, a),
            Place::TopRight => (W - a, W + b),
            Place::BottomRight => (W + H - b, W + H + a),
            Place::BottomLeft => (2. * W + H - a, 2. * W + H + b),
            Place::Top => (PERIMETER - (a - b), W + a + b),
            Place::Right => (W - (a - b), W + H + a + b),
            Place::Bottom => (W + H - (a - b), 2. * W + H + a + b),
            Place::Left => (2. * W + H - (a - b), a + b),
        };
        let mut end = end;
        while end <= start {
            end += PERIMETER;
        }
        (start, end)
    }
}

/// The point at distance `s` clockwise around the sheet's edge.
fn edge_point(s: f32) -> (f32, f32) {
    let mut s = s.rem_euclid(PERIMETER);
    if s < W {
        return (-HALF_WIDTH + s, -HALF_HEIGHT);
    }
    s -= W;
    if s < H {
        return (HALF_WIDTH, -HALF_HEIGHT + s);
    }
    s -= H;
    if s < W {
        return (HALF_WIDTH - s, HALF_HEIGHT);
    }
    s -= W;
    (-HALF_WIDTH, HALF_HEIGHT - s)
}

/// Points along the edge from `s0` to `s1`, through any corners between.
fn along_edge(s0: f32, s1: f32, detail: usize) -> Vec<(f32, f32)> {
    let mut stops = vec![s0];
    for k in 0..8 {
        let corner = [0., W, W + H, 2. * W + H][k % 4] + PERIMETER * (k / 4) as f32;
        if corner > s0 + 1e-4 && corner < s1 - 1e-4 {
            stops.push(corner);
        }
    }
    stops.push(s1);
    let mut out = Vec::new();
    for (i, pair) in stops.windows(2).enumerate() {
        let (a, b) = (edge_point(pair[0]), edge_point(pair[1]));
        let steps = ((detail as f32 * (pair[1] - pair[0]) / 40.).round() as usize).max(1);
        for k in usize::from(i > 0)..=steps {
            let t = k as f32 / steps as f32;
            out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
        }
    }
    out
}

/// The curl shared by a flap's geometry and shading.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flap {
    /// In the sheet's plane, pointing from the crease into the flap.
    pub outward: V3,
    pub side: f32,
    /// How far the flap has turned at its crease and at its tip, in radians
    /// from flat open; the difference is its curl.
    pub turn: f32,
    pub tip_turn: f32,
    pub open: f32,
}

impl Flap {
    fn new(fold: Fold, outward: V3) -> Self {
        let open = fold.open.clamp(0., 1.);
        let turn = (1. - open) * std::f32::consts::PI;
        let curl = CURL * turn.sin().max(0.) * turn;
        let tip_turn = if fold.place.is_corner() && fold.side > 0. {
            // A forward corner leads the crease. Its tip levels with the sheet as it closes.
            (turn + curl).min(std::f32::consts::PI)
        } else {
            turn - curl
        };
        Self {
            outward,
            side: fold.side,
            turn,
            tip_turn,
            open,
        }
    }

    /// Follow the circular arc of the paper a distance `out` from its crease.
    fn offset_from_crease(&self, out: f32, height: f32) -> V3 {
        let half_angle = 0.5 * (self.tip_turn - self.turn) * (out / height);
        let chord = if half_angle.abs() < 1e-4 {
            out
        } else {
            out * (half_angle.sin() / half_angle)
        };
        let (up, across) = (self.turn + half_angle).sin_cos();
        self.outward
            .scale(chord * across)
            .add(V3::new(0., 0., self.side * chord * up))
    }
}

/// One flat piece of paper to draw: the sheet, or a fold's flap.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub pts: Vec<V3>,
    /// Three points that span the piece: for a flap, both crease ends and its tip.
    pub reference: [V3; 3],
    pub flap: Option<Flap>,
    /// Where a flap's paper lies, to cut it into bands for shading.
    pub frame: Option<Frame>,
}

/// A flap's crease and how its paper bends away from it.
#[derive(Clone, Debug)]
pub(crate) struct Frame {
    a: V3,
    hinge: V3,
    height: f32,
    flap: Flap,
    /// The flat flap's outline: how far along the crease, and how far out from it.
    outline: Vec<(f32, f32)>,
}

impl Frame {
    /// The posed point `along` the crease (0 to 1) and `out` from it, as a
    /// fraction of the flap's height.
    pub(crate) fn at(&self, along: f32, out: f32) -> V3 {
        self.a
            .add(self.hinge.scale(along))
            .add(self.flap.offset_from_crease(out * self.height, self.height))
    }

    /// A tapered strip of paper straddling the crease, inside the two adjoining faces.
    pub(super) fn crease_backing(&self) -> [V3; 6] {
        let into_sheet = self.flap.outward.scale(-0.15 * self.height);
        [
            self.at(0., 0.),
            self.at(0.2, 0.).add(into_sheet),
            self.at(0.8, 0.).add(into_sheet),
            self.at(1., 0.),
            self.at(0.8, 0.2),
            self.at(0.2, 0.2),
        ]
    }

    /// The posed part of the flap between `from` and `to`, as fractions of its
    /// height out from the crease.
    pub(crate) fn slice(&self, from: f32, to: f32) -> Vec<V3> {
        let (lo, hi) = (from * self.height, to * self.height);
        let band = clip_half(&self.outline, |p| p.1 - lo);
        let band = clip_half(&band, |p| hi - p.1);
        band.into_iter()
            .map(|(along, out)| {
                self.a
                    .add(self.hinge.scale(along))
                    .add(self.flap.offset_from_crease(out, self.height))
            })
            .collect()
    }
}

/// The part of a convex polygon where `keep` is not negative.
fn clip_half(poly: &[(f32, f32)], keep: impl Fn((f32, f32)) -> f32) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(poly.len() + 2);
    for (i, &p) in poly.iter().enumerate() {
        let q = poly[(i + 1) % poly.len()];
        let (kp, kq) = (keep(p), keep(q));
        if kp >= 0. {
            out.push(p);
        }
        if (kp >= 0.) != (kq >= 0.) {
            let t = kp / (kp - kq);
            out.push((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
        }
    }
    out
}

impl Piece {
    /// Stacking order: the sheet, then flaps by how far in front they sit.
    pub(crate) fn depth(&self) -> f32 {
        match self.flap {
            None => 0.,
            Some(f) => {
                self.pts.iter().map(|p| p.z).sum::<f32>() / self.pts.len() as f32 + f.side * 1e-3
            }
        }
    }
}

/// The sheet and its flaps as posed by `folds`. `map` places flat sheet
/// coordinates on the character, and `detail` sets how finely edges are cut.
pub(crate) fn pieces(folds: &[Fold], map: &dyn Fn((f32, f32)) -> V3, detail: usize) -> Vec<Piece> {
    // A flat fold is just sheet.
    let mut cuts: Vec<(Fold, (f32, f32))> = folds
        .iter()
        .filter(|f| f.open < FLAT_OPEN)
        .map(|f| (*f, f.chord()))
        .collect();
    cuts.sort_by(|x, y| {
        x.1.0
            .rem_euclid(PERIMETER)
            .total_cmp(&y.1.0.rem_euclid(PERIMETER))
    });
    let mut sheet: Vec<V3> = Vec::new();
    if cuts.is_empty() {
        sheet.extend(along_edge(0., PERIMETER, detail).into_iter().map(map));
    } else {
        let mut s = cuts.last().unwrap().1.1.rem_euclid(PERIMETER);
        for (_, (c0, c1)) in &cuts {
            let mut start = *c0;
            while start < s - 1e-4 {
                start += PERIMETER;
            }
            sheet.extend(along_edge(s, start, detail).into_iter().map(map));
            let (a, b) = (edge_point(*c0), edge_point(*c1));
            for k in 1..=detail {
                let t = k as f32 / detail as f32;
                sheet.push(map((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)));
            }
            s = start + (c1 - c0);
        }
    }
    sheet.pop();
    let mut out = vec![Piece {
        pts: sheet,
        reference: [
            V3::new(0., 0., 0.),
            V3::new(10., 0., 0.),
            V3::new(0., 10., 0.),
        ],
        flap: None,
        frame: None,
    }];
    for (fold, (c0, c1)) in cuts {
        let (a, b) = (map(edge_point(c0)), map(edge_point(c1)));
        let hinge = b.sub(a);
        let length = hinge.dot(hinge);
        if length < 1e-6 {
            continue; // a fold line too short to fold along
        }
        let outward = {
            let u = hinge.unit();
            V3::new(u.y, -u.x, 0.)
        };
        let local = |q: V3| (q.sub(a).dot(hinge) / length, q.sub(a).dot(outward));
        let edge: Vec<V3> = along_edge(c0, c1, detail).into_iter().map(map).collect();
        let height = edge.iter().map(|q| local(*q).1).fold(1., f32::max);
        let tip = edge
            .iter()
            .copied()
            .max_by(|p, q| local(*p).1.total_cmp(&local(*q).1))
            .unwrap_or(b);
        let flap = Flap::new(fold, outward);
        let at = |along: f32, out: f32| {
            a.add(hinge.scale(along))
                .add(flap.offset_from_crease(out, height))
        };
        // The crease is shared exactly with the sheet, so the paper never parts.
        let mut pts: Vec<V3> = (0..=detail)
            .map(|k| at(k as f32 / detail as f32, 0.))
            .collect();
        for q in edge.iter().rev().skip(1).take(edge.len().saturating_sub(2)) {
            let (al, ou) = local(*q);
            pts.push(at(al, ou));
        }
        let (tip_along, tip_out) = local(tip);
        let outline = (0..=detail)
            .map(|k| (k as f32 / detail as f32, 0.))
            .chain(
                edge.iter()
                    .rev()
                    .skip(1)
                    .take(edge.len().saturating_sub(2))
                    .map(|q| local(*q)),
            )
            .collect();
        out.push(Piece {
            pts,
            reference: [at(0., 0.), at(1., 0.), at(tip_along, tip_out)],
            flap: Some(flap),
            frame: Some(Frame {
                a,
                hinge,
                height,
                flap,
                outline,
            }),
        });
    }
    out
}

/// The sheet's folds as they move: each opens flat before it goes, before it
/// changes line, or before it switches sides, as real paper must.
#[derive(Clone, Debug, Default)]
pub(crate) struct Paper {
    folds: Vec<Live>,
}

#[derive(Clone, Debug)]
struct Live {
    fold: Fold,
    open: Spring,
    target: f32,
}

impl Paper {
    /// The folds as they are now.
    pub(crate) fn folds(&self) -> Vec<Fold> {
        self.folds
            .iter()
            .map(|l| Fold {
                open: l.open.position,
                ..l.fold
            })
            .collect()
    }

    /// Move toward `want` by `dt` seconds.
    pub(crate) fn step(&mut self, want: &[Fold], dt: f32) {
        for w in want {
            match self.folds.iter_mut().find(|l| l.fold.place == w.place) {
                Some(l) if l.fold.same_crease(w) => {
                    l.target = w.open;
                    l.fold.second = w.second;
                }
                Some(l) => {
                    if l.open.position >= 0.97 {
                        l.fold = *w;
                    }
                    l.target = 1.;
                }
                None => self.folds.push(Live {
                    fold: *w,
                    open: Spring::at(1.),
                    target: w.open,
                }),
            }
        }
        for l in &mut self.folds {
            if !want.iter().any(|w| w.place == l.fold.place) {
                l.target = 1.;
            }
            // Folding to the back is slower, so it's seen turning away.
            let stiffness = FOLD_STIFFNESS * if l.fold.side < 0. { 0.45 } else { 1. };
            let damping = 2. * (stiffness * FOLD_MASS).sqrt();
            l.open.step(
                l.target,
                dt,
                super::spring::Settings {
                    mass: FOLD_MASS,
                    stiffness,
                    damping,
                },
            );
            if !(0. ..=1.).contains(&l.open.position) {
                l.open.settle(l.open.position.clamp(0., 1.));
            }
        }
        self.folds
            .retain(|l| want.iter().any(|w| w.place == l.fold.place) || l.open.position < 0.985);
    }

    /// Jump straight to `want`.
    pub(crate) fn settle(&mut self, want: &[Fold]) {
        self.folds = want
            .iter()
            .map(|w| Live {
                fold: *w,
                open: Spring::at(w.open),
                target: w.open,
            })
            .collect();
    }

    /// Set a fold's openness directly, as the entrance's unfolding does.
    pub(crate) fn hold(&mut self, fold: Fold) {
        self.folds.retain(|l| l.fold.place == fold.place);
        match self.folds.first_mut() {
            Some(l) => {
                l.fold = fold;
                l.open.settle(fold.open);
                l.target = fold.open;
            }
            None => self.folds.push(Live {
                fold,
                open: Spring::at(fold.open),
                target: fold.open,
            }),
        }
    }

    /// Whether any fold is still moving.
    pub(crate) fn moving(&self) -> bool {
        self.folds.iter().any(|l| !l.open.near(l.target, 0.004))
    }
}

/// A fresh fold somewhere on the sheet, from `random` draws in 0..1: across a
/// corner at any angle, a matched pair of corners, or a strip along an edge.
pub(crate) fn whim(random: &mut dyn FnMut() -> f32, working: bool) -> Vec<Fold> {
    let r = random();
    let side = if random() < 0.65 { 1. } else { -1. };
    let rest = if side > 0. {
        if random() < 0.35 { 0.45 } else { 0.08 }
    } else {
        0.
    };
    if r < 0.45 {
        let place = Place::CORNERS[(random() * 4.) as usize % 4];
        return vec![Fold::corner(
            place,
            12. + random() * 22.,
            12. + random() * 22.,
            rest,
            side,
        )];
    }
    if r < 0.7 {
        let a = 14. + random() * 12.;
        return if random() < 0.55 {
            // Soft ears on top.
            let open = if side > 0. { 0.42 } else { 0. };
            vec![
                Fold::corner(Place::TopLeft, a, a, open, side),
                Fold::corner(Place::TopRight, a, a, open, side),
            ]
        } else {
            // Feet tucked behind.
            vec![
                Fold::corner(Place::BottomLeft, a, a * 0.9, 0., -1.),
                Fold::corner(Place::BottomRight, a, a * 0.9, 0., -1.),
            ]
        };
    }
    let place = Place::EDGES[(random() * 4.) as usize % 4];
    let depth = 8. + random() * if working { 8. } else { 12. };
    vec![Fold::strip(place, depth, (random() - 0.5) * 8., rest, side)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat((x, y): (f32, f32)) -> V3 {
        V3::new(x, y, 0.)
    }

    #[test]
    fn slices_cover_a_flap_exactly() {
        let area = |pts: &[V3]| {
            (0..pts.len())
                .map(|i| {
                    let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                    a.x * b.y - b.x * a.y
                })
                .sum::<f32>()
                .abs()
                / 2.
        };
        // Folded flat, the flap lies in the sheet's plane, so areas compare.
        let fold = Fold::corner(Place::BottomLeft, 30., 24., 0., 1.);
        let pieces = pieces(&[fold], &flat, 8);
        let frame = pieces[1].frame.as_ref().unwrap();
        let whole = area(&pieces[1].pts);
        let parts = area(&frame.slice(0., 0.3)) + area(&frame.slice(0.3, 1.));
        assert!((whole - 30. * 24. / 2.).abs() < 0.5, "{whole}");
        assert!((parts - whole).abs() < 0.5, "{parts} vs {whole}");
    }

    #[test]
    fn an_unfolded_sheet_is_the_whole_rectangle() {
        let pieces = pieces(&[], &flat, 6);
        assert_eq!(pieces.len(), 1);
        let xs: Vec<f32> = pieces[0].pts.iter().map(|p| p.x).collect();
        assert_eq!(xs.iter().cloned().fold(f32::MAX, f32::min), -HALF_WIDTH);
        assert_eq!(xs.iter().cloned().fold(f32::MIN, f32::max), HALF_WIDTH);
    }

    #[test]
    fn a_folded_corner_lands_inside_the_sheet_and_shares_its_crease() {
        let fold = Fold::corner(Place::TopRight, 20., 20., 0., 1.);
        let pieces = pieces(&[fold], &flat, 6);
        let flap = &pieces[1];
        // Folded flat forward: the corner's tip lands inward, on the sheet.
        let tip = flap.reference[2];
        assert!(tip.x < HALF_WIDTH && tip.y > -HALF_HEIGHT, "{tip:?}");
        assert!(tip.z.abs() < 0.01);
        // The flap's crease points are the sheet's own.
        for p in &flap.pts[..=6] {
            assert!(
                pieces[0]
                    .pts
                    .iter()
                    .any(|q| q.sub(*p).dot(q.sub(*p)) < 1e-6),
                "{p:?}"
            );
        }
    }

    #[test]
    fn forward_corners_curl_inward_and_stay_above_the_sheet() {
        for place in Place::CORNERS {
            for step in 1..97 {
                let open = step as f32 / 100.;
                let fold = Fold::corner(place, 22., 30., open, 1.);
                let pieces = pieces(&[fold], &flat, 6);
                let corner = &pieces[1];
                let flap = corner.flap.unwrap();
                assert!(flap.tip_turn > flap.turn);
                assert!(corner.pts.iter().all(|p| p.z >= -1e-5));
                if step == 50 {
                    // With the crease upright, the free tip is over the body of the sheet.
                    let [a, _, tip] = corner.reference;
                    assert!(tip.sub(a).dot(flap.outward) < 0.);
                }
            }
        }
    }

    #[test]
    fn edge_strips_and_back_tucks_trail_the_crease() {
        for fold in [
            Fold::strip(Place::Bottom, 15., 0., 0.5, 1.),
            Fold::corner(Place::BottomRight, 20., 20., 0.5, -1.),
        ] {
            let flap = pieces(&[fold], &flat, 6)[1].flap.unwrap();
            assert!(flap.tip_turn < flap.turn);
            let folded = pieces(&[Fold { open: 0., ..fold }], &flat, 6)[1]
                .flap
                .unwrap();
            assert!((folded.turn - folded.tip_turn).abs() < 1e-4);
        }
    }

    #[test]
    fn a_fold_opens_flat_before_switching_sides() {
        let mut paper = Paper::default();
        let front = Fold::corner(Place::BottomRight, 20., 20., 0., 1.);
        paper.settle(&[front]);
        let behind = Fold { side: -1., ..front };
        paper.step(&[behind], 1. / 120.);
        assert_eq!(
            paper.folds()[0].side,
            1.,
            "still in front until it opens flat"
        );
        for _ in 0..480 {
            paper.step(&[behind], 1. / 120.);
        }
        let now = paper.folds()[0];
        assert_eq!(now.side, -1.);
        assert!(now.open < 0.05 && !paper.moving());
    }

    #[test]
    fn folds_settle_without_bouncing_past_their_target() {
        let mut paper = Paper::default();
        let fold = Fold::corner(Place::TopLeft, 20., 20., 0.08, 1.);
        let mut lowest = 1f32;
        for _ in 0..240 {
            paper.step(&[fold], 1. / 120.);
            lowest = lowest.min(paper.folds()[0].open);
        }
        assert!(lowest >= 0.079, "no overshoot: {lowest}");
    }

    #[test]
    fn whims_fold_somewhere_new() {
        let mut seed = 3u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as f32 / 4294967296.
        };
        let places: std::collections::BTreeSet<_> = (0..40)
            .flat_map(|_| whim(&mut random, false))
            .map(|f| f.place)
            .collect();
        assert!(places.len() >= 6, "{places:?}");
    }
}
