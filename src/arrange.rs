//! Pure layout maths for the canvas: grid / circular arrays, align,
//! distribute and snap-to-grid. World units are mm, Y up (see `geom`).
//! No egui here so everything is unit-testable.

use crate::geom::{Affine, BBox, P};
use crate::model::Project;

/// Largest number of items (original included) an array may produce.
pub const MAX_ARRAY_ITEMS: usize = 2500;

/// How the X/Y spacing of a grid array is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spacing {
    /// Empty space between neighbouring copies' bounding boxes.
    Gap,
    /// Distance between the same point of neighbouring copies (centre to centre).
    Pitch,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridArray {
    pub cols: u32,
    pub rows: u32,
    pub dx: f64,
    pub dy: f64,
    pub spacing: Spacing,
    /// Columns grow towards -X instead of +X.
    pub left: bool,
    /// Rows grow towards -Y (the front of the bed / down on screen) instead of +Y.
    pub down: bool,
}

impl Default for GridArray {
    fn default() -> Self {
        GridArray { cols: 3, rows: 2, dx: 5.0, dy: 5.0, spacing: Spacing::Gap, left: false, down: true }
    }
}

impl GridArray {
    /// Translation of every cell, row by row; the first is (0, 0) = the original.
    /// `size` is the (width, height) of the selection bounding box.
    pub fn offsets(&self, size: (f64, f64)) -> Vec<(f64, f64)> {
        let (px, py) = match self.spacing {
            Spacing::Gap => (size.0 + self.dx, size.1 + self.dy),
            Spacing::Pitch => (self.dx, self.dy),
        };
        let sx = if self.left { -px } else { px };
        let sy = if self.down { -py } else { py };
        let mut v = Vec::with_capacity((self.cols * self.rows) as usize);
        for r in 0..self.rows.max(1) {
            for c in 0..self.cols.max(1) {
                v.push((c as f64 * sx, r as f64 * sy));
            }
        }
        v
    }

    pub fn transforms(&self, size: (f64, f64)) -> Vec<Affine> {
        self.offsets(size).into_iter().map(|(x, y)| Affine::translate(x, y)).collect()
    }
}

/// Where the centre of a circular array is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CircleCentre {
    /// Centre is `radius` away from the selection centre, so that the
    /// original sits on the circle at the start angle.
    Radius(f64),
    /// Fixed centre point; radius and start angle follow from where the
    /// selection is.
    Point(P),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CircularArray {
    /// Total number of items, original included.
    pub count: u32,
    pub centre: CircleCentre,
    /// Angle (degrees, CCW from +X) of the original as seen from the centre.
    /// Only used with [`CircleCentre::Radius`].
    pub start_deg: f64,
    /// Rotate each copy so it keeps facing the centre (like a clock face);
    /// otherwise copies are only moved.
    pub rotate: bool,
}

impl Default for CircularArray {
    fn default() -> Self {
        CircularArray { count: 6, centre: CircleCentre::Radius(40.0), start_deg: 90.0, rotate: true }
    }
}

impl CircularArray {
    /// (centre, radius, angle of the original in degrees) for a selection centred at `c`.
    pub fn geometry(&self, c: P) -> (P, f64, f64) {
        match self.centre {
            CircleCentre::Radius(r) => {
                let (s, co) = self.start_deg.to_radians().sin_cos();
                (P::new(c.x - r * co, c.y - r * s), r, self.start_deg)
            }
            CircleCentre::Point(o) => {
                let r = o.dist(c);
                let a = if r > 1e-12 { (c.y - o.y).atan2(c.x - o.x).to_degrees() } else { 0.0 };
                (o, r, a)
            }
        }
    }

    /// One transform per item, evenly spaced over 360°, CCW; the first is the identity.
    pub fn transforms(&self, c: P) -> Vec<Affine> {
        let n = self.count.max(1);
        let (o, _, _) = self.geometry(c);
        let step = 360.0 / n as f64;
        (0..n)
            .map(|i| {
                if i == 0 {
                    return Affine::IDENTITY;
                }
                let rot = Affine::rotate_about(i as f64 * step, o);
                if self.rotate {
                    rot
                } else {
                    let nc = rot.apply(c);
                    Affine::translate(nc.x - c.x, nc.y - c.y)
                }
            })
            .collect()
    }
}

/// Copy the objects `ids` once for every transform after the first (which is
/// taken to be the original). Copies get new ids and are appended in order;
/// they are not part of a live-linked SVG. Returns the new ids.
pub fn apply_array(project: &mut Project, ids: &[u64], ts: &[Affine]) -> Vec<u64> {
    let src: Vec<_> = project.objects.iter().filter(|o| ids.contains(&o.id)).cloned().collect();
    let mut new_ids = Vec::new();
    for t in ts.iter().skip(1) {
        for o in &src {
            let mut c = o.clone();
            c.id = project.alloc_id();
            c.transform = t.then_after(&o.transform);
            c.link_base = None;
            new_ids.push(c.id);
            project.objects.push(c);
        }
    }
    new_ids
}

/// Bounding box of `bb` copied by each transform.
pub fn result_bbox(bb: &BBox, ts: &[Affine]) -> BBox {
    let mut out = BBox::empty();
    if bb.is_empty() {
        return out;
    }
    let corners = [bb.min, P::new(bb.max.x, bb.min.y), bb.max, P::new(bb.min.x, bb.max.y)];
    for t in ts {
        for c in corners {
            out.add(t.apply(c));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAlign {
    Top,
    Middle,
    Bottom,
}

/// Translation that aligns each box to `target` horizontally and/or vertically.
pub fn align_offsets(boxes: &[BBox], target: &BBox, h: Option<HAlign>, v: Option<VAlign>) -> Vec<(f64, f64)> {
    boxes
        .iter()
        .map(|b| {
            let dx = match h {
                None => 0.0,
                Some(HAlign::Left) => target.min.x - b.min.x,
                Some(HAlign::Center) => target.center().x - b.center().x,
                Some(HAlign::Right) => target.max.x - b.max.x,
            };
            let dy = match v {
                None => 0.0,
                Some(VAlign::Bottom) => target.min.y - b.min.y,
                Some(VAlign::Middle) => target.center().y - b.center().y,
                Some(VAlign::Top) => target.max.y - b.max.y,
            };
            (dx, dy)
        })
        .collect()
}

/// Shift along X (`horizontal`) or Y for each box so the gaps between
/// neighbours are equal. Boxes are ordered by their left (bottom) edge; the
/// first and last in that order stay put. Fewer than three boxes: no change.
pub fn distribute_offsets(boxes: &[BBox], horizontal: bool) -> Vec<f64> {
    let n = boxes.len();
    let mut out = vec![0.0; n];
    if n < 3 {
        return out;
    }
    let lo = |b: &BBox| if horizontal { b.min.x } else { b.min.y };
    let hi = |b: &BBox| if horizontal { b.max.x } else { b.max.y };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| lo(&boxes[a]).total_cmp(&lo(&boxes[b])).then(a.cmp(&b)));
    let (first, last) = (&boxes[order[0]], &boxes[order[n - 1]]);
    let sizes: f64 = boxes.iter().map(|b| hi(b) - lo(b)).sum();
    let gap = (hi(last) - lo(first) - sizes) / (n - 1) as f64;
    let mut pos = lo(first);
    for &i in &order {
        out[i] = pos - lo(&boxes[i]);
        pos += hi(&boxes[i]) - lo(&boxes[i]) + gap;
    }
    // Pin the last box exactly (avoid float drift).
    out[order[n - 1]] = 0.0;
    out
}

/// Round `v` to the nearest multiple of `grid` (no-op for a non-positive grid).
pub fn snap(v: f64, grid: f64) -> f64 {
    if grid > 1e-9 { (v / grid).round() * grid } else { v }
}

pub fn snap_point(p: P, grid: f64) -> P {
    P::new(snap(p.x, grid), snap(p.y, grid))
}

/// Adjust a move delta so the selection's bottom-left corner (`start_min`
/// before the move) lands on the grid.
pub fn snap_move(start_min: P, d: (f64, f64), grid: f64) -> (f64, f64) {
    (snap(start_min.x + d.0, grid) - start_min.x, snap(start_min.y + d.1, grid) - start_min.y)
}

/// A line along which something is aligned: at `at` on X (`vertical`) or Y,
/// spanning `from`..`to` on the other axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guide {
    pub vertical: bool,
    pub at: f64,
    pub from: f64,
    pub to: f64,
}

/// Min edge, centre and max edge of `b` on X (`vertical` guides) or Y.
fn lines(b: &BBox, vertical: bool) -> [f64; 3] {
    let c = b.center();
    if vertical { [b.min.x, c.x, b.max.x] } else { [b.min.y, c.y, b.max.y] }
}

/// Smallest shift within `threshold` that puts one of `values` on an edge or
/// centre of one of `targets`.
pub fn snap_shift(values: &[f64], targets: &[BBox], vertical: bool, threshold: f64) -> Option<f64> {
    targets
        .iter()
        .flat_map(|t| lines(t, vertical))
        .flat_map(|line| values.iter().map(move |v| line - v))
        .filter(|d| d.abs() <= threshold)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

/// [snap_shift] of the edges and centre of `moving`, separately for X and Y.
pub fn smart_snap(moving: &BBox, targets: &[BBox], threshold: f64) -> (Option<f64>, Option<f64>) {
    let axis = |vertical| snap_shift(&lines(moving, vertical), targets, vertical, threshold);
    (axis(true), axis(false))
}

/// Every line on which an edge or centre of `b` coincides with one of `targets`.
pub fn alignment_guides(b: &BBox, targets: &[BBox]) -> Vec<Guide> {
    const EPSILON: f64 = 1e-6;
    let mut out: Vec<Guide> = Vec::new();
    for vertical in [true, false] {
        let extent = |b: &BBox| if vertical { (b.min.y, b.max.y) } else { (b.min.x, b.max.x) };
        for at in lines(b, vertical) {
            for t in targets {
                if !lines(t, vertical).iter().any(|l| (l - at).abs() < EPSILON) {
                    continue;
                }
                let ((a0, a1), (b0, b1)) = (extent(b), extent(t));
                let (from, to) = (a0.min(b0), a1.max(b1));
                match out.iter_mut().find(|g| g.vertical == vertical && (g.at - at).abs() < EPSILON) {
                    Some(g) => (g.from, g.to) = (g.from.min(from), g.to.max(to)),
                    None => out.push(Guide { vertical, at, from, to }),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ObjKind, Object, PathData};

    fn bb(x0: f64, y0: f64, x1: f64, y1: f64) -> BBox {
        BBox { min: P::new(x0, y0), max: P::new(x1, y1) }
    }
    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn smart_snap_picks_the_nearest_edge_or_centre_per_axis() {
        let targets = [bb(0.0, 0.0, 10.0, 10.0), bb(30.0, 40.0, 50.0, 60.0)];
        // left edge 0.4 right of the first box's right edge, centre Y 0.3 below the second's
        let moving = bb(10.4, 45.7, 14.4, 53.7);
        let (dx, dy) = smart_snap(&moving, &targets, 0.5);
        assert!(close(dx.unwrap(), -0.4) && close(dy.unwrap(), 0.3));
        assert_eq!(smart_snap(&moving, &targets, 0.2), (None, None));
        assert_eq!(smart_snap(&moving, &[], 100.0), (None, None));
        // centre to centre beats a farther edge
        let (dx, _) = smart_snap(&bb(3.1, 100.0, 7.1, 101.0), &targets, 3.5);
        assert!(close(dx.unwrap(), -0.1));
    }

    #[test]
    fn alignment_guides_span_all_boxes_on_the_same_line() {
        let targets = [bb(0.0, 0.0, 10.0, 10.0), bb(0.0, 50.0, 4.0, 60.0)];
        let g = alignment_guides(&bb(0.0, 20.0, 6.0, 30.0), &targets);
        assert_eq!(g, vec![Guide { vertical: true, at: 0.0, from: 0.0, to: 60.0 }]);
        assert!(alignment_guides(&bb(100.0, 100.0, 101.0, 101.0), &targets).is_empty());
    }

    #[test]
    fn grid_gap_and_pitch() {
        let g = GridArray { cols: 3, rows: 2, dx: 2.0, dy: 1.0, spacing: Spacing::Gap, left: false, down: false };
        let o = g.offsets((10.0, 5.0));
        assert_eq!(o, vec![(0.0, 0.0), (12.0, 0.0), (24.0, 0.0), (0.0, 6.0), (12.0, 6.0), (24.0, 6.0)]);
        let p = GridArray { spacing: Spacing::Pitch, dx: 15.0, dy: 20.0, left: true, down: true, ..g };
        let o = p.offsets((10.0, 5.0));
        assert_eq!(o[1], (-15.0, 0.0));
        assert_eq!(o[5], (-30.0, -20.0));
        assert_eq!(o.len(), 6);
    }

    #[test]
    fn grid_one_by_one_is_identity_only() {
        let g = GridArray { cols: 1, rows: 1, ..Default::default() };
        assert_eq!(g.transforms((3.0, 3.0)), vec![Affine::IDENTITY]);
    }

    #[test]
    fn circular_radius_mode_positions() {
        // Original centred at (100, 140), start angle 90° → centre (100, 100).
        let c = P::new(100.0, 140.0);
        let a = CircularArray { count: 4, centre: CircleCentre::Radius(40.0), start_deg: 90.0, rotate: false };
        let (o, r, ang) = a.geometry(c);
        assert!(o.dist(P::new(100.0, 100.0)) < 1e-9 && close(r, 40.0) && close(ang, 90.0));
        let pos: Vec<P> = a.transforms(c).iter().map(|t| t.apply(c)).collect();
        let want = [P::new(100.0, 140.0), P::new(60.0, 100.0), P::new(100.0, 60.0), P::new(140.0, 100.0)];
        for (p, w) in pos.iter().zip(want) {
            assert!(p.dist(w) < 1e-9, "{p:?} != {w:?}");
        }
        // Without rotation copies are pure translations.
        for t in a.transforms(c) {
            assert!(close(t.a, 1.0) && close(t.b, 0.0) && close(t.c, 0.0) && close(t.d, 1.0));
        }
    }

    #[test]
    fn circular_point_mode_rotates_copies() {
        let c = P::new(30.0, 0.0);
        let a = CircularArray { count: 3, centre: CircleCentre::Point(P::new(0.0, 0.0)), start_deg: 999.0, rotate: true };
        let (_, r, ang) = a.geometry(c);
        assert!(close(r, 30.0) && close(ang, 0.0));
        let ts = a.transforms(c);
        assert_eq!(ts.len(), 3);
        assert_eq!(ts[0], Affine::IDENTITY);
        let p = ts[1].apply(c);
        assert!(p.dist(P::new(30.0 * (120f64).to_radians().cos(), 30.0 * (120f64).to_radians().sin())) < 1e-9);
        // a point right of the object centre turns with it (radial orientation kept)
        let q = ts[1].apply(P::new(40.0, 0.0));
        assert!(close(q.dist(P::new(0.0, 0.0)), 40.0));
    }

    #[test]
    fn apply_array_copies_and_bbox() {
        let mut p = Project::default();
        let sq = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0), P::new(0.0, 10.0)], closed: true };
        let id = p.alloc_id();
        p.objects.push(Object { id, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![sq]), nonzero_fill: false, link_base: Some(Affine::IDENTITY) });
        let g = GridArray { cols: 2, rows: 2, dx: 5.0, dy: 5.0, spacing: Spacing::Gap, left: false, down: false };
        let ts = g.transforms((10.0, 10.0));
        let new = apply_array(&mut p, &[id], &ts);
        assert_eq!(new.len(), 3);
        assert_eq!(p.objects.len(), 4);
        assert!(p.objects[1..].iter().all(|o| o.link_base.is_none()));
        let all = p.bbox_of(p.objects.iter().map(|o| &o.id).collect::<Vec<_>>());
        assert_eq!(all, bb(0.0, 0.0, 25.0, 25.0));
        assert_eq!(result_bbox(&bb(0.0, 0.0, 10.0, 10.0), &ts), all);
    }

    #[test]
    fn align_left_center_top() {
        let boxes = [bb(10.0, 10.0, 20.0, 30.0), bb(40.0, 0.0, 70.0, 5.0)];
        let target = bb(10.0, 0.0, 70.0, 30.0);
        assert_eq!(align_offsets(&boxes, &target, Some(HAlign::Left), None), vec![(0.0, 0.0), (-30.0, 0.0)]);
        assert_eq!(align_offsets(&boxes, &target, Some(HAlign::Right), Some(VAlign::Top)), vec![(50.0, 0.0), (0.0, 25.0)]);
        let c = align_offsets(&boxes, &target, Some(HAlign::Center), Some(VAlign::Middle));
        assert_eq!(c, vec![(25.0, -5.0), (-15.0, 12.5)]);
        // relative to the bed
        let bed = bb(0.0, 0.0, 400.0, 300.0);
        assert_eq!(align_offsets(&boxes[..1], &bed, None, Some(VAlign::Bottom)), vec![(0.0, -10.0)]);
    }

    #[test]
    fn distribute_unequal_widths() {
        // widths 10, 30, 5; given out of order
        let boxes = [bb(100.0, 0.0, 110.0, 1.0), bb(0.0, 0.0, 10.0, 1.0), bb(20.0, 0.0, 50.0, 1.0), bb(60.0, 0.0, 65.0, 1.0)];
        let d = distribute_offsets(&boxes, true);
        // span 0..110 = 110, sizes 10+10+30+5 = 55 → gap 55/3
        let gap = 55.0 / 3.0;
        assert!(close(d[1], 0.0) && close(d[0], 0.0));
        let moved: Vec<BBox> = boxes.iter().zip(&d).map(|(b, dx)| bb(b.min.x + dx, b.min.y, b.max.x + dx, b.max.y)).collect();
        assert!(close(moved[2].min.x - moved[1].max.x, gap));
        assert!(close(moved[3].min.x - moved[2].max.x, gap));
        assert!(close(moved[0].min.x - moved[3].max.x, gap));
        // vertical, and < 3 boxes does nothing
        let v = [bb(0.0, 0.0, 1.0, 2.0), bb(0.0, 3.0, 1.0, 4.0), bb(0.0, 10.0, 1.0, 20.0)];
        let dv = distribute_offsets(&v, false);
        assert!(close(dv[1], 2.5)); // gap (20-0-13)/2 = 3.5 → new min 5.5 (was 3)
        assert_eq!(distribute_offsets(&v[..2], false), vec![0.0, 0.0]);
    }

    #[test]
    fn snapping() {
        assert!(close(snap(12.4, 5.0), 10.0));
        assert!(close(snap(12.6, 5.0), 15.0));
        assert!(close(snap(-2.6, 5.0), -5.0));
        assert!(close(snap(3.3, 0.0), 3.3));
        assert_eq!(snap_point(P::new(0.26, 0.74), 0.5), P::new(0.5, 0.5));
        let d = snap_move(P::new(3.0, 7.0), (10.4, -1.0), 5.0);
        assert!(close(3.0 + d.0, 15.0) && close(7.0 + d.1, 5.0));
    }

    /// Grid + circular array demo project. Set `FF_ARRAY_DEMO=out.rcut` to
    /// write it (used for the PR preview: `rigelcut --preview-png x.png out.rcut`).
    #[test]
    fn array_demo_project() {
        let mut p = Project::default();
        let lid = p.layer_for_color([0, 0, 255], crate::model::LayerMode::Line);
        // an arrow so rotation is visible
        let arrow = PathData {
            pts: vec![P::new(0.0, 0.0), P::new(8.0, 0.0), P::new(8.0, 10.0), P::new(12.0, 10.0), P::new(4.0, 18.0), P::new(-4.0, 10.0), P::new(0.0, 10.0), P::new(0.0, 0.0)],
            closed: true,
        };
        let a = p.alloc_id();
        p.objects.push(Object { id: a, layer: lid, transform: Affine::translate(30.0, 160.0), kind: ObjKind::Vector(vec![arrow.clone()]), nonzero_fill: false, link_base: None });
        let g = GridArray { cols: 4, rows: 3, dx: 6.0, dy: 6.0, spacing: Spacing::Gap, left: false, down: true };
        let bb = p.bbox_of([&a]);
        let ts = g.transforms((bb.width(), bb.height()));
        assert_eq!(apply_array(&mut p, &[a], &ts).len(), 11);
        let b = p.alloc_id();
        p.objects.push(Object { id: b, layer: lid, transform: Affine::translate(196.0, 140.0), kind: ObjKind::Vector(vec![arrow]), nonzero_fill: false, link_base: None });
        let c = CircularArray { count: 8, centre: CircleCentre::Radius(45.0), start_deg: 90.0, rotate: true };
        let ts = c.transforms(p.bbox_of([&b]).center());
        assert_eq!(apply_array(&mut p, &[b], &ts).len(), 7);
        let all = p.output_bbox();
        assert!(BBox { min: P::new(0.0, 0.0), max: P::new(400.0, 400.0) }.contains_box(&all), "{all:?}");
        if let Ok(out) = std::env::var("FF_ARRAY_DEMO") {
            std::fs::write(out, serde_json::to_string_pretty(&p).unwrap()).unwrap();
        }
    }
}
