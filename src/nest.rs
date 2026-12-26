//! "Fill empty space": place as many copies of one filler artwork as fit into
//! the free area of the bed (or a material outline) without touching the
//! existing art. Pure geometry, no egui, so everything is unit-testable.
//!
//! # Algorithm
//!
//! Shapes are compared on a fine occupancy grid (cell size `res`, picked
//! automatically from the area so the grid stays around 2.5 M cells), but the
//! rasterisation uses the true outlines, not bounding boxes, and is
//! conservative in both directions so the result is exact in the safe sense:
//!
//! * a copy's **footprint** is every cell whose centre lies within half a cell
//!   diagonal (`h`) of the copy's shape – that is every cell the shape touches;
//! * **blocked** cells are those whose centre lies within `gap + h` of the
//!   existing art, of a copy already placed, or of the outside of the material
//!   area (`margin + h` there).
//!
//! If a footprint shares no cell with the blocked set, every point of the copy is
//! at least `gap` from all other art and `margin` inside the area. The price is
//! that gaps come out up to about one cell (`res`) bigger than asked.
//!
//! Placement is a deterministic bottom-left greedy scan: grid positions are
//! visited row by row from the front-left corner of the bed; at the first
//! position where any of the allowed rotations fits, the rotation whose
//! footprint reaches the least far up (then right) is placed, its blocked
//! area is stamped into the grid and the scan continues. Translations are whole
//! cells, so footprints are rasterised once per rotation.
//!
//! What counts as occupied:
//! * images: their whole rectangle;
//! * Fill-layer vectors (engraving): everything inside their outer outlines, implicitly closed;
//! * Line-layer vectors (cut / score): the inside of closed outlines with the
//!   even-odd rule over all of them, so the hole of a cut-out (a closed outline
//!   inside another) is free space when `use_holes` is on; otherwise solid like Fill;
//! * open line-layer paths: the line itself (plus the gap).
//!
//! The filler itself is always treated as solid (its own holes are not used).

use std::collections::{HashMap, HashSet};

use crate::geom::{Affine, BBox, P, point_in_polygon, segments_touch};
use crate::model::{LayerMode, LeadKind, ObjKind, Object, PathData, Project};

/// Largest number of copies a single fill may add.
pub const MAX_COPIES: usize = 5000;
/// Target number of grid cells for the automatic resolution.
const TARGET_CELLS: f64 = 2.5e6;

/// How a set of outlines encloses area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    /// Inside any closed outline.
    Solid,
    /// Even-odd over all closed outlines of the group (holes stay free).
    EvenOdd,
}

/// A group of polylines with one fill rule. Open polylines only count as lines.
#[derive(Clone, Debug)]
pub struct Shape {
    pub paths: Vec<PathData>,
    pub rule: FillRule,
}

impl Shape {
    pub fn bbox(&self) -> BBox {
        let mut b = BBox::empty();
        for p in &self.paths {
            for q in &p.pts {
                b.add(*q);
            }
        }
        b
    }
    fn transformed(&self, t: &Affine) -> Shape {
        Shape {
            paths: self.paths.iter().map(|p| PathData { pts: p.pts.iter().map(|q| t.apply(*q)).collect(), closed: p.closed }).collect(),
            rule: self.rule,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NestOptions {
    /// Minimum empty space between a copy and any other art (mm).
    pub gap: f64,
    /// Minimum distance from the edge of the area (mm).
    pub margin: f64,
    /// Rotations to try, degrees CCW, in order of preference.
    pub rotations: Vec<f64>,
    /// Stop after this many copies (0 = as many as fit, capped at [`MAX_COPIES`]).
    pub max_copies: usize,
    /// Grid cell size (mm); `None` picks one from the area size.
    pub resolution: Option<f64>,
}

impl Default for NestOptions {
    fn default() -> Self {
        NestOptions { gap: 2.0, margin: 2.0, rotations: rotation_steps(90.0), max_copies: 0, resolution: None }
    }
}

/// Rotations 0, step, 2·step … below 360° (just 0° when `step` ≤ 0 or ≥ 360).
pub fn rotation_steps(step: f64) -> Vec<f64> {
    if !(step > 0.0 && step < 360.0) {
        return vec![0.0];
    }
    let n = ((360.0 / step) - 1e-9).ceil().max(1.0) as usize;
    (0..n).map(|i| i as f64 * step).collect()
}

/// Everything the solver needs; plain data so it can be sent to a worker thread.
#[derive(Clone, Debug)]
pub struct NestInput {
    /// Material outline(s): copies must stay inside (even-odd over the loops).
    pub area: Vec<Vec<P>>,
    /// Existing art to keep clear of.
    pub obstacles: Vec<Shape>,
    /// The artwork to copy, in world coordinates as imported.
    pub filler: Vec<Shape>,
    pub opts: NestOptions,
}

#[derive(Clone, Debug, Default)]
pub struct NestResult {
    /// One transform per copy, applied on top of the filler's world geometry.
    pub placements: Vec<Affine>,
    /// Rotation (degrees) used by each copy.
    pub angles: Vec<f64>,
    /// Grid cell size actually used (mm).
    pub resolution: f64,
}

/// A rectangle as an area outline.
pub fn rect_area(b: &BBox) -> Vec<Vec<P>> {
    vec![vec![b.min, P::new(b.max.x, b.min.y), b.max, P::new(b.min.x, b.max.y)]]
}

/// The shape(s) an object occupies, following the rules in the module docs.
pub fn object_shape(o: &Object, mode: LayerMode, use_holes: bool) -> Shape {
    match &o.kind {
        ObjKind::Image(_) => Shape { paths: vec![PathData { pts: o.image_corners().to_vec(), closed: true }], rule: FillRule::Solid },
        ObjKind::Vector(_) => {
            let rule = if mode.is_path() && use_holes { FillRule::EvenOdd } else { FillRule::Solid };
            let mut paths = o.world_paths();
            if mode == LayerMode::Fill {
                for path in &mut paths {
                    path.closed |= path.pts.len() >= 3;
                }
            }
            Shape { paths, rule }
        }
    }
}

/// Obstacles for a fill: every object on an output layer except `skip`
/// (e.g. the objects used as the material outline). Line-layer outlines are
/// merged into one even-odd group so holes cut by separate paths work.
pub fn project_obstacles(project: &Project, skip: &[u64], use_holes: bool) -> Vec<Shape> {
    let mut out = Vec::new();
    let mut cut = Shape { paths: Vec::new(), rule: FillRule::EvenOdd };
    for o in &project.objects {
        if skip.contains(&o.id) {
            continue;
        }
        let Some(layer) = project.layer(o.layer) else { continue };
        if !layer.output {
            continue;
        }
        let s = object_shape(o, layer.mode, use_holes);
        if s.rule == FillRule::EvenOdd {
            cut.paths.extend(s.paths);
        } else {
            out.push(s);
        }
    }
    if !cut.paths.is_empty() {
        out.push(cut);
    }
    out
}

/// Closed outlines of the given objects (for "keep inside the selected outline").
pub fn outline_loops(project: &Project, ids: &[u64]) -> Vec<Vec<P>> {
    let mut loops = Vec::new();
    for o in project.objects.iter().filter(|o| ids.contains(&o.id)) {
        match &o.kind {
            ObjKind::Vector(_) => loops.extend(o.world_paths().into_iter().filter(|p| p.closed && p.pts.len() >= 3).map(|p| p.pts)),
            ObjKind::Image(_) => loops.push(o.image_corners().to_vec()),
        }
    }
    loops
}

// ---------------------------------------------------------------- grid

/// Occupancy bitmap with per-row prefix sums for O(1) span queries.
struct Grid {
    w: usize,
    h: usize,
    /// Cell (i, j) covers [ox + i·res, ox + (i+1)·res) × [oy + j·res, …).
    ox: f64,
    oy: f64,
    res: f64,
    cells: Vec<bool>,
}

impl Grid {
    fn new(w: usize, h: usize, ox: f64, oy: f64, res: f64) -> Grid {
        Grid { w, h, ox, oy, res, cells: vec![false; w * h] }
    }
    fn cy(&self, j: usize) -> f64 {
        self.oy + (j as f64 + 0.5) * self.res
    }
    /// Columns whose centre x lies in [lo, hi].
    fn col_range(&self, lo: f64, hi: f64) -> Option<(i64, i64)> {
        let a = ((lo - self.ox) / self.res - 0.5).ceil() as i64;
        let b = ((hi - self.ox) / self.res - 0.5).floor() as i64;
        let a = a.max(0);
        let b = b.min(self.w as i64 - 1);
        (a <= b).then_some((a, b))
    }
    fn fill_span(&mut self, j: usize, lo: f64, hi: f64) {
        if let Some((a, b)) = self.col_range(lo, hi) {
            for i in a..=b {
                self.cells[j * self.w + i as usize] = true;
            }
        }
    }

    /// Mark cells whose centre is inside the closed loops (by `rule`).
    fn fill_loops(&mut self, loops: &[&[P]], rule: FillRule) {
        if loops.is_empty() {
            return;
        }
        let mut bb = BBox::empty();
        for l in loops {
            for p in l.iter() {
                bb.add(*p);
            }
        }
        let j0 = (((bb.min.y - self.oy) / self.res - 0.5).ceil() as i64).max(0);
        let j1 = (((bb.max.y - self.oy) / self.res - 0.5).floor() as i64).min(self.h as i64 - 1);
        let mut xs: Vec<f64> = Vec::new();
        for j in j0..=j1 {
            let j = j as usize;
            let y = self.cy(j);
            match rule {
                FillRule::EvenOdd => {
                    xs.clear();
                    for l in loops {
                        crossings(l, y, &mut xs);
                    }
                    xs.sort_by(f64::total_cmp);
                    for c in xs.as_chunks::<2>().0 {
                        self.fill_span(j, c[0], c[1]);
                    }
                }
                FillRule::Solid => {
                    for l in loops {
                        xs.clear();
                        crossings(l, y, &mut xs);
                        xs.sort_by(f64::total_cmp);
                        for c in xs.as_chunks::<2>().0 {
                            self.fill_span(j, c[0], c[1]);
                        }
                    }
                }
            }
        }
    }

    /// Mark cells whose (slightly shrunk, see [`HALF`]) square comes within `d` of the segment a–b.
    fn stroke_segment(&mut self, a: P, b: P, d: f64) {
        let s = self.res * HALF;
        let j0 = (((a.y.min(b.y) - d - s - self.oy) / self.res - 0.5).ceil() as i64).max(0);
        let j1 = (((a.y.max(b.y) + d + s - self.oy) / self.res - 0.5).floor() as i64).min(self.h as i64 - 1);
        for j in j0..=j1 {
            let j = j as usize;
            if let Some((lo, hi)) = square_capsule_row(a, b, d, s, self.cy(j)) {
                self.fill_span(j, lo, hi);
            }
        }
    }

    /// Mark every cell whose square comes within `d` of the shape (cells with the centre inside
    /// count too, so this is every cell the shape grown by `d` overlaps).
    fn mark_shape(&mut self, s: &Shape, d: f64) {
        self.mark_shape_with_open_pad(s, d, 0.0);
    }

    fn mark_auto_shape(&mut self, s: &Shape, d: f64) {
        self.mark_shape_with_open_pad(s, d, (0.5 - HALF + FOOT_EPS) * self.res);
    }

    fn mark_shape_with_open_pad(&mut self, s: &Shape, d: f64, open_pad: f64) {
        let loops: Vec<&[P]> = s.paths.iter().filter(|p| p.closed && p.pts.len() >= 3).map(|p| p.pts.as_slice()).collect();
        self.fill_loops(&loops, s.rule);
        for p in &s.paths {
            let d = if p.closed && p.pts.len() >= 3 { d } else { d.max(open_pad) };
            if p.pts.len() == 1 {
                self.stroke_segment(p.pts[0], p.pts[0], d);
            }
            for w in p.pts.windows(2) {
                self.stroke_segment(w[0], w[1], d);
            }
            if p.closed && p.pts.len() >= 3 {
                self.stroke_segment(*p.pts.last().unwrap(), p.pts[0], d);
            }
        }
    }

    fn blocked_area(area: &[Vec<P>], margin: f64, w: usize, h: usize, ox: f64, oy: f64, res: f64) -> Grid {
        let mut grid = Grid::new(w, h, ox, oy, res);
        let loops: Vec<&[P]> = area.iter().filter(|l| l.len() >= 3).map(|l| l.as_slice()).collect();
        grid.fill_loops(&loops, FillRule::EvenOdd);
        for cell in &mut grid.cells {
            *cell = !*cell;
        }
        for l in loops {
            for k in 0..l.len() {
                grid.stroke_segment(l[k], l[(k + 1) % l.len()], margin);
            }
        }
        grid
    }

    fn rebuild_row(&self, pre: &mut [u32], j: usize) {
        let base = j * (self.w + 1);
        let row = &self.cells[j * self.w..(j + 1) * self.w];
        let mut acc = 0;
        pre[base] = 0;
        for (i, c) in row.iter().enumerate() {
            acc += *c as u32;
            pre[base + i + 1] = acc;
        }
    }

    fn prefix(&self) -> Vec<u32> {
        let mut pre = vec![0; self.h * (self.w + 1)];
        for j in 0..self.h {
            self.rebuild_row(&mut pre, j);
        }
        pre
    }

    fn fits(&self, pre: &[u32], v: &Variant, i: i64, j: i64) -> bool {
        if i + (v.u_lo as i64) < 0 || j + (v.v_lo as i64) < 0 || i + v.u_hi as i64 >= self.w as i64 || j + v.v_hi as i64 >= self.h as i64 {
            return false;
        }
        v.spans.iter().all(|&(r, a, b)| {
            let base = (j + r as i64) as usize * (self.w + 1);
            let (a, b) = ((i + a as i64) as usize, (i + b as i64) as usize);
            pre[base + b + 1] == pre[base + a]
        })
    }

    fn stamp(&mut self, pre: &mut [u32], v: &Variant, i: i64, j: i64) -> Affine {
        let mut row = None;
        for &(r, a, b) in &v.stamp {
            let gj = j + r as i64;
            let lo = (i + a as i64).max(0);
            let hi = (i + b as i64).min(self.w as i64 - 1);
            if gj < 0 || gj >= self.h as i64 || lo > hi {
                continue;
            }
            let gj = gj as usize;
            if row != Some(gj) {
                if let Some(prev) = row {
                    self.rebuild_row(pre, prev);
                }
                row = Some(gj);
            }
            self.cells[gj * self.w + lo as usize..=gj * self.w + hi as usize].fill(true);
        }
        if let Some(last) = row {
            self.rebuild_row(pre, last);
        }
        Affine::translate(self.ox + i as f64 * self.res, self.oy + j as f64 * self.res).then_after(&v.local)
    }
}

/// x of the crossings of the closed loop with the horizontal line y (half-open rule).
fn crossings(l: &[P], y: f64, out: &mut Vec<f64>) {
    let n = l.len();
    for k in 0..n {
        let a = l[k];
        let b = l[(k + 1) % n];
        if (a.y <= y) != (b.y <= y) {
            out.push(a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x));
        }
    }
}

/// Cells are compared as open squares: a hair smaller than the cell so shapes that only
/// touch a grid line (an axis-aligned edge on a cell boundary) don't claim the neighbour.
const HALF: f64 = 0.5 - 1e-6;
/// Footprint grow distance in cells: tiny, so open paths lying on a grid line still count.
const FOOT_EPS: f64 = 1e-7;

/// Centres x on the horizontal line y whose square of half-size s comes within d of
/// the segment a–b: the capsule grown by the square. The set is convex, so the
/// interval is the hull of the capsule rows over [y - s, y + s] (extremes at the ends
/// of that range or at the end points' heights), widened by s.
fn square_capsule_row(a: P, b: P, d: f64, s: f64, y: f64) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for yy in [y - s, y + s, a.y, b.y] {
        if yy < y - s || yy > y + s {
            continue;
        }
        if let Some((l, h)) = capsule_row(a, b, d, yy) {
            lo = lo.min(l);
            hi = hi.max(h);
        }
    }
    (lo <= hi).then_some((lo - s, hi + s))
}

/// The x interval where the horizontal line y meets the capsule (segment a–b grown by d).
fn capsule_row(a: P, b: P, d: f64, y: f64) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for e in [a, b] {
        let dy = y - e.y;
        if dy.abs() <= d {
            let r = (d * d - dy * dy).max(0.0).sqrt();
            lo = lo.min(e.x - r);
            hi = hi.max(e.x + r);
        }
    }
    let (vx, vy) = (b.x - a.x, b.y - a.y);
    let len = (vx * vx + vy * vy).sqrt();
    if len > 1e-12 {
        let (ux, uy) = (vx / len, vy / len);
        // 0 <= (x - a.x)·ux + (y - a.y)·uy <= len   and   |-(x - a.x)·uy + (y - a.y)·ux| <= d
        let mut l = f64::NEG_INFINITY;
        let mut h = f64::INFINITY;
        let mut ok = true;
        let mut clip = |k: f64, c: f64, min: f64, max: f64| {
            // min <= k·(x - a.x) + c <= max
            if k.abs() < 1e-12 {
                if c < min || c > max {
                    ok = false;
                }
            } else {
                let (p, q) = ((min - c) / k + a.x, (max - c) / k + a.x);
                l = l.max(p.min(q));
                h = h.min(p.max(q));
            }
        };
        clip(ux, (y - a.y) * uy, 0.0, len);
        clip(-uy, (y - a.y) * ux, -d, d);
        if ok && l <= h {
            lo = lo.min(l);
            hi = hi.max(h);
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// One rotation of the filler rasterised on a local grid aligned with the global one.
struct Variant {
    angle: f64,
    /// Filler world -> local frame (local cell (u, v) = global (i + u, j + v) after a whole-cell shift).
    local: Affine,
    /// Footprint: (row v, u0, u1 inclusive) spans.
    spans: Vec<(usize, usize, usize)>,
    /// Blocked area to stamp after placing: same format.
    stamp: Vec<(usize, usize, usize)>,
    /// Footprint extents (inclusive).
    u_lo: usize,
    v_lo: usize,
    u_hi: usize,
    v_hi: usize,
}

fn spans_of(g: &Grid) -> Vec<(usize, usize, usize)> {
    let mut v = Vec::new();
    for j in 0..g.h {
        let row = &g.cells[j * g.w..(j + 1) * g.w];
        let mut i = 0;
        while i < g.w {
            if row[i] {
                let s = i;
                while i < g.w && row[i] {
                    i += 1;
                }
                v.push((j, s, i - 1));
            } else {
                i += 1;
            }
        }
    }
    v
}

fn make_variant(
    filler: &[Shape], fb: &BBox, angle: f64, res: f64, footprint_pad: f64, stamp_pad: f64, limit: Option<(f64, f64)>,
) -> Option<Variant> {
    let rot = Affine::rotate_about(angle, fb.center());
    let shapes: Vec<Shape> = filler.iter().map(|s| s.transformed(&rot)).collect();
    let mut rb = BBox::empty();
    for s in &shapes {
        rb.union(&s.bbox());
    }
    if rb.is_empty() || limit.is_some_and(|(w, h)| {
        rb.width() + 2.0 * footprint_pad > w + res * FOOT_EPS || rb.height() + 2.0 * footprint_pad > h + res * FOOT_EPS
    }) {
        return None;
    }
    // whole cells, so axis-aligned edges land on grid lines (no wasted cell)
    let pad = ((stamp_pad / res).ceil() + 2.0) * res;
    let shift = Affine::translate(pad - rb.min.x, pad - rb.min.y);
    let local = shift.then_after(&rot);
    let shapes: Vec<Shape> = shapes.iter().map(|s| s.transformed(&shift)).collect();
    let w = ((rb.width() + 2.0 * pad) / res).ceil() as usize + 1;
    let h = ((rb.height() + 2.0 * pad) / res).ceil() as usize + 1;
    let mut foot = Grid::new(w, h, 0.0, 0.0, res);
    let mut stamp = Grid::new(w, h, 0.0, 0.0, res);
    for s in &shapes {
        if limit.is_some() {
            foot.mark_auto_shape(s, footprint_pad + FOOT_EPS * res);
            stamp.mark_auto_shape(s, stamp_pad);
        } else {
            foot.mark_shape(s, footprint_pad + FOOT_EPS * res);
            stamp.mark_shape(s, stamp_pad);
        }
    }
    let spans = spans_of(&foot);
    if spans.is_empty() {
        return None;
    }
    let u_lo = spans.iter().map(|s| s.1).min().unwrap();
    let v_lo = spans[0].0;
    let u_hi = spans.iter().map(|s| s.2).max().unwrap();
    let v_hi = spans.iter().map(|s| s.0).max().unwrap();
    Some(Variant { angle, local, spans, stamp: spans_of(&stamp), u_lo, v_lo, u_hi, v_hi })
}

/// Run the fill. Deterministic for a given input.
pub fn nest(input: &NestInput) -> NestResult {
    let o = &input.opts;
    let gap = o.gap.max(0.0);
    let margin = o.margin.max(0.0);
    let mut ab = BBox::empty();
    for l in &input.area {
        for p in l {
            ab.add(*p);
        }
    }
    let mut fb = BBox::empty();
    for s in &input.filler {
        fb.union(&s.bbox());
    }
    if ab.is_empty() || fb.is_empty() || ab.width() <= 0.0 || ab.height() <= 0.0 {
        return NestResult::default();
    }
    let res = o.resolution.unwrap_or_else(|| (ab.width() * ab.height() / TARGET_CELLS).sqrt()).clamp(0.05, 5.0);
    let ox = (ab.min.x / res).floor() * res;
    let oy = (ab.min.y / res).floor() * res;
    let w = ((ab.max.x - ox) / res).ceil() as usize + 1;
    let h = ((ab.max.y - oy) / res).ceil() as usize + 1;

    // Blocked = outside the area (grown by margin) ∪ obstacles (grown by gap).
    let mut grid = Grid::blocked_area(&input.area, margin, w, h, ox, oy, res);
    for s in &input.obstacles {
        grid.mark_shape(s, gap);
    }

    let mut pre = grid.prefix();

    let variants: Vec<Variant> = {
        let mut seen: Vec<f64> = Vec::new();
        let mut v = Vec::new();
        for a in &o.rotations {
            let a = a.rem_euclid(360.0);
            if seen.iter().any(|s| (s - a).abs() < 1e-9) {
                continue;
            }
            seen.push(a);
            if let Some(x) = make_variant(&input.filler, &fb, a, res, 0.0, gap, None) {
                v.push(x);
            }
        }
        v
    };
    let limit = if o.max_copies == 0 { MAX_COPIES } else { o.max_copies.min(MAX_COPIES) };
    let mut out = NestResult { resolution: res, ..Default::default() };
    if variants.is_empty() {
        return out;
    }
    // Positions are the local grid origin in global cells; it may sit left of / below the
    // grid since the footprint starts a few cells into the local grid.
    let lead = variants.iter().map(|v| v.u_lo.max(v.v_lo)).max().unwrap() as i64;
    'scan: for j in -lead..h as i64 {
        for i in -lead..w as i64 {
            let mut best: Option<(i64, i64, usize)> = None; // (top, right, index)
            for (k, v) in variants.iter().enumerate() {
                if grid.fits(&pre, v, i, j) {
                    let key = (j + v.v_hi as i64, i + v.u_hi as i64, k);
                    if best.is_none_or(|b| key < b) {
                        best = Some(key);
                    }
                }
            }
            let Some((_, _, k)) = best else { continue };
            let v = &variants[k];
            out.placements.push(grid.stamp(&mut pre, v, i, j));
            out.angles.push(v.angle);
            if out.placements.len() >= limit {
                break 'scan;
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutoNestOptions {
    pub gap: f64,
    pub margin: f64,
    pub kerf: f64,
    pub use_layer_kerf: bool,
    pub rotations: Vec<f64>,
    pub resolution: Option<f64>,
}

impl Default for AutoNestOptions {
    fn default() -> Self {
        Self { gap: 2.0, margin: 2.0, kerf: 0.2, use_layer_kerf: true, rotations: rotation_steps(90.0), resolution: None }
    }
}

#[derive(Clone, Debug)]
pub struct AutoNestItem {
    pub ids: Vec<u64>,
    pub shapes: Vec<Shape>,
    pub bbox: BBox,
    pub kerf_expand: f64,
}

#[derive(Clone, Debug)]
pub struct AutoNestInput {
    pub area: Vec<Vec<P>>,
    pub obstacles: Vec<Shape>,
    pub obstacle_kerfs: Vec<f64>,
    pub items: Vec<AutoNestItem>,
    pub opts: AutoNestOptions,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AutoNestPlacement {
    pub ids: Vec<u64>,
    pub transform: Affine,
    pub angle: f64,
}

#[derive(Clone, Debug)]
pub struct AutoNestResult {
    pub placements: Vec<AutoNestPlacement>,
    pub unplaced: usize,
    pub before_bbox: BBox,
    pub after_bbox: BBox,
    pub resolution: f64,
}

impl AutoNestResult {
    pub fn area_saved_pct(&self) -> f64 {
        let before = self.before_bbox.width() * self.before_bbox.height();
        if before <= 0.0 {
            return 0.0;
        }
        let after = self.after_bbox.width() * self.after_bbox.height();
        (100.0 * (1.0 - after / before)).clamp(0.0, 100.0)
    }
}

fn path_segments(path: &PathData) -> impl Iterator<Item = (P, P)> + '_ {
    let end = (path.closed || path.pts.len() == 1)
        .then(|| path.pts.last().copied().zip(path.pts.first().copied()))
        .flatten();
    path.pts.windows(2).map(|p| (p[0], p[1])).chain(end)
}

fn paths_connected(a: &PathData, b: &PathData) -> bool {
    let (Some(&p), Some(&q)) = (a.pts.first(), b.pts.first()) else { return false };
    (a.closed && point_in_polygon(q, &a.pts))
        || (b.closed && point_in_polygon(p, &b.pts))
        || path_segments(a).any(|(p, q)| path_segments(b).any(|(r, s)| segments_touch(p, q, r, s)))
}

fn component_root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

fn group_auto_nest_items(items: Vec<AutoNestItem>) -> Vec<AutoNestItem> {
    let mut parents: Vec<_> = (0..items.len()).collect();
    let mut by_x: Vec<_> = (0..items.len()).filter(|&i| !items[i].bbox.is_empty()).collect();
    by_x.sort_by(|&a, &b| items[a].bbox.min.x.total_cmp(&items[b].bbox.min.x));
    for (pos, &i) in by_x.iter().enumerate() {
        let a = &items[i];
        for &j in &by_x[pos + 1..] {
            let b = &items[j];
            if b.bbox.min.x > a.bbox.max.x {
                break;
            }
            if b.bbox.min.y > a.bbox.max.y || b.bbox.max.y < a.bbox.min.y {
                continue;
            }
            let (ri, rj) = (component_root(&mut parents, i), component_root(&mut parents, j));
            if ri != rj && a.shapes.iter().flat_map(|s| &s.paths).any(|p| {
                b.shapes.iter().flat_map(|s| &s.paths).any(|q| paths_connected(p, q))
            }) {
                parents[rj] = ri;
            }
        }
    }
    let mut group_by_root: HashMap<usize, usize> = HashMap::new();
    let mut groups: Vec<AutoNestItem> = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let root = component_root(&mut parents, i);
        let group = *group_by_root.entry(root).or_insert(groups.len());
        if let Some(existing) = groups.get_mut(group) {
            existing.ids.extend(item.ids);
            existing.shapes.extend(item.shapes);
            existing.bbox.union(&item.bbox);
            existing.kerf_expand = existing.kerf_expand.max(item.kerf_expand);
        } else {
            groups.push(item);
        }
    }
    groups
}

/// With no explicit selection, pack all objects on output layers.
pub fn prepare_auto_nest(project: &Project, selected_ids: &[u64], bed: &BBox, opts: AutoNestOptions) -> AutoNestInput {
    let selected: HashSet<_> = selected_ids.iter().copied().collect();
    let mut input = AutoNestInput { area: rect_area(bed), obstacles: Vec::new(), obstacle_kerfs: Vec::new(), items: Vec::new(), opts };
    for o in &project.objects {
        let Some(layer) = project.layer(o.layer) else { continue };
        if !layer.output && !selected.contains(&o.id) {
            continue;
        }
        let movable = selected.is_empty() || selected.contains(&o.id);
        let shape = object_shape(o, layer.mode, movable);
        let kerf_expand = if layer.mode == LayerMode::Line && shape.paths.iter().any(|p| p.closed) {
            let kerf = if input.opts.use_layer_kerf { layer.kerf_offset.max(0.0) } else { 0.0 };
            // A quarter-circle lead starts one radius away along each seam axis.
            let reach = if layer.lead_in_kind == LeadKind::Arc { std::f64::consts::SQRT_2 } else { 1.0 };
            kerf + layer.lead_in.max(0.0) * reach
        } else {
            0.0
        };
        if movable {
            let bbox = shape.bbox();
            input.items.push(AutoNestItem { ids: vec![o.id], shapes: vec![shape], bbox, kerf_expand });
        } else {
            input.obstacles.push(shape);
            input.obstacle_kerfs.push(kerf_expand);
        }
    }
    input.items = group_auto_nest_items(input.items);
    input
}

fn best_auto_position(grid: &Grid, pre: &[u32], variants: &[Variant]) -> Option<(i64, i64, usize)> {
    let mut best = None;
    for (k, v) in variants.iter().enumerate() {
        let mut top_limit = grid.h as i64 - 1;
        if let Some((top, _, _)) = best {
            top_limit = top;
        }
        // Each variant's first fit is its lowest top edge, then leftmost right edge.
        'rows: for top in (v.v_hi - v.v_lo) as i64..=top_limit {
            let j = top - v.v_hi as i64;
            for right in (v.u_hi - v.u_lo) as i64..grid.w as i64 {
                let key = (top, right, k);
                if best.is_some_and(|b| key >= b) {
                    break;
                }
                if grid.fits(pre, v, right - v.u_hi as i64, j) {
                    best = Some(key);
                    break 'rows;
                }
            }
        }
    }
    let (top, right, k) = best?;
    let v = &variants[k];
    Some((right - v.u_hi as i64, top - v.v_hi as i64, k))
}

pub fn auto_nest(input: &AutoNestInput) -> AutoNestResult {
    let mut result = AutoNestResult {
        placements: Vec::new(), unplaced: input.items.len(), before_bbox: BBox::empty(), after_bbox: BBox::empty(), resolution: 0.0,
    };
    let ab = BBox::of_points(input.area.iter().flatten());
    if input.items.is_empty() || !ab.width().is_finite() || !ab.height().is_finite() || ab.width() <= 0.0 || ab.height() <= 0.0 {
        return result;
    }
    let o = &input.opts;
    let margin = o.margin.max(0.0);
    let clearance = o.gap.max(0.0) + o.kerf.max(0.0);
    let res = o.resolution.unwrap_or_else(|| (ab.width() * ab.height() / TARGET_CELLS).sqrt()).clamp(0.05, 5.0);
    result.resolution = res;
    let ox = (ab.min.x / res).floor() * res;
    let oy = (ab.min.y / res).floor() * res;
    let w = ((ab.max.x - ox) / res).ceil() as usize + 1;
    let h = ((ab.max.y - oy) / res).ceil() as usize + 1;
    let mut base = Grid::blocked_area(&input.area, margin, w, h, ox, oy, res);
    for (index, shape) in input.obstacles.iter().enumerate() {
        base.mark_auto_shape(shape, clearance + input.obstacle_kerfs.get(index).copied().unwrap_or(0.0));
    }
    let mut order: Vec<usize> = (0..input.items.len()).collect();
    let metric = |i: usize| {
        let b = &input.items[i].bbox;
        (b.width() * b.height(), b.width().max(b.height()))
    };
    order.sort_by(|&a, &b| {
        let (area_a, dim_a) = metric(a);
        let (area_b, dim_b) = metric(b);
        area_b.total_cmp(&area_a).then_with(|| dim_b.total_cmp(&dim_a)).then_with(|| a.cmp(&b))
    });
    let mut angles: Vec<f64> = Vec::new();
    for angle in o.rotations.iter().filter(|a| a.is_finite()) {
        let a = angle.rem_euclid(360.0);
        if !angles.iter().any(|seen| (seen - a).abs() < 1e-9) {
            angles.push(a);
        }
    }
    let limit = Some((ab.width() - 2.0 * margin, ab.height() - 2.0 * margin));
    let mut fixed = vec![false; input.items.len()];
    loop {
        let mut grid = Grid { cells: base.cells.clone(), ..base };
        let mut pre = grid.prefix();
        let mut packed = Vec::new();
        let mut missed = Vec::new();
        for &index in order.iter().filter(|&&i| !fixed[i]) {
            let item = &input.items[index];
            let variants: Vec<_> = angles.iter().filter_map(|&a| {
                make_variant(&item.shapes, &item.bbox, a, res, item.kerf_expand, clearance + item.kerf_expand, limit)
            }).collect();
            if let Some((i, j, k)) = best_auto_position(&grid, &pre, &variants) {
                let v = &variants[k];
                let transform = grid.stamp(&mut pre, v, i, j);
                packed.push((index, AutoNestPlacement { ids: item.ids.clone(), transform, angle: v.angle }));
            } else {
                missed.push(index);
            }
        }
        if missed.is_empty() {
            for (index, placement) in packed {
                let item = &input.items[index];
                result.before_bbox.union(&item.bbox);
                for shape in &item.shapes {
                    result.after_bbox.union(&shape.transformed(&placement.transform).bbox());
                }
                result.placements.push(placement);
            }
            result.unplaced -= result.placements.len();
            return result;
        }
        if packed.is_empty() {
            return result;
        }
        // Unplaced items keep their original positions; repack around them before committing.
        for index in missed {
            fixed[index] = true;
            let item = &input.items[index];
            for shape in &item.shapes {
                base.mark_auto_shape(shape, clearance + item.kerf_expand);
            }
        }
    }
}

pub fn commit_auto_nest(project: &mut Project, placements: &[AutoNestPlacement]) -> Vec<u64> {
    let by_id: HashMap<_, _> = placements.iter().flat_map(|p| p.ids.iter().map(|&id| (id, &p.transform))).collect();
    let mut ids = Vec::new();
    for o in &mut project.objects {
        if let Some(t) = by_id.get(&o.id) {
            o.transform = t.then_after(&o.transform);
            ids.push(o.id);
        }
    }
    ids
}

/// A fill ready to solve: the filler imported (as it would be into the project) and
/// the solver input. Built on the UI thread; [`nest`] can then run anywhere.
#[derive(Clone, Debug)]
pub struct FillPlan {
    /// Filler objects in world coordinates as imported.
    pub filler: Vec<Object>,
    /// (colour, mode) of each filler object's layer, so commit can find or create it.
    pub layer_keys: Vec<([u8; 3], LayerMode)>,
    pub input: NestInput,
    pub import_notice: Option<String>,
}

/// Import `filler_svg` and set up a fill of `area` around the project's output art
/// (objects in `skip` are ignored, e.g. the material outline itself).
pub fn prepare_fill(
    project: &Project,
    filler_svg: &std::path::Path,
    tolerance: f64,
    area: Vec<Vec<P>>,
    skip: &[u64],
    use_holes: bool,
    opts: NestOptions,
) -> anyhow::Result<FillPlan> {
    let mut scratch = project.clone();
    let (ids, report) = crate::import::import_svg(&mut scratch, filler_svg, tolerance)?;
    let notice = report.notice();
    let mut plan = plan_from_scratch(project, &scratch, &ids, area, skip, use_holes, opts).map_err(|err| match &notice {
        Some(note) => err.context(note.clone()),
        None => err,
    })?;
    plan.import_notice = notice;
    Ok(plan)
}

fn plan_from_scratch(
    project: &Project,
    scratch: &Project,
    ids: &[u64],
    area: Vec<Vec<P>>,
    skip: &[u64],
    use_holes: bool,
    opts: NestOptions,
) -> anyhow::Result<FillPlan> {
    let filler: Vec<Object> = scratch.objects.iter().filter(|o| ids.contains(&o.id)).cloned().collect();
    if filler.is_empty() {
        anyhow::bail!("the SVG has no visible shapes or images");
    }
    let mut layer_keys = Vec::new();
    let mut shapes = Vec::new();
    for o in &filler {
        let l = scratch.layer(o.layer).ok_or_else(|| anyhow::anyhow!("filler layer missing"))?;
        layer_keys.push((l.color, l.mode));
        let mut s = object_shape(o, l.mode, false);
        s.rule = FillRule::Solid;
        shapes.push(s);
    }
    let obstacles = project_obstacles(project, skip, use_holes);
    Ok(FillPlan { filler, layer_keys, input: NestInput { area, obstacles, filler: shapes, opts }, import_notice: None })
}

/// Add the placed copies to the project, on the layers the filler would get on import.
pub fn commit_fill(project: &mut Project, plan: &FillPlan, placements: &[Affine]) -> Vec<u64> {
    let mut filler = plan.filler.clone();
    for (o, (color, mode)) in filler.iter_mut().zip(&plan.layer_keys) {
        o.layer = project.layer_for_color(*color, *mode);
    }
    apply_fill(project, &filler, placements)
}

/// Add the copies to `project`: each filler object once per placement, on its own
/// layer. Returns the new object ids.
pub fn apply_fill(project: &mut Project, filler: &[Object], placements: &[Affine]) -> Vec<u64> {
    let mut ids = Vec::new();
    for t in placements {
        for o in filler {
            let mut c = o.clone();
            c.id = project.alloc_id();
            c.transform = t.then_after(&o.transform);
            c.link_base = None;
            ids.push(c.id);
            project.objects.push(c);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{dist_point_segment, point_in_polygon, segments_touch};
    use crate::model::Layer;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<P> {
        vec![P::new(x, y), P::new(x + w, y), P::new(x + w, y + h), P::new(x, y + h)]
    }
    fn solid(pts: Vec<P>) -> Shape {
        Shape { paths: vec![PathData { pts, closed: true }], rule: FillRule::Solid }
    }
    fn input(area: BBox, obstacles: Vec<Shape>, filler: Vec<Shape>, opts: NestOptions) -> NestInput {
        NestInput { area: rect_area(&area), obstacles, filler, opts }
    }
    fn bed(w: f64, h: f64) -> BBox {
        BBox { min: P::new(0.0, 0.0), max: P::new(w, h) }
    }
    fn opts(gap: f64, margin: f64, rot: f64) -> NestOptions {
        NestOptions { gap, margin, rotations: rotation_steps(rot), max_copies: 0, resolution: Some(0.25) }
    }

    fn add_rect(p: &mut Project, layer: u32, x: f64, y: f64, w: f64, h: f64) -> u64 {
        let id = p.alloc_id();
        p.objects.push(Object {
            id, layer, transform: Affine::translate(x, y), kind: ObjKind::Vector(solid(rect(0.0, 0.0, w, h)).paths),
            nonzero_fill: false, link_base: Some(Affine::IDENTITY),
        });
        id
    }

    fn auto_opts() -> AutoNestOptions {
        AutoNestOptions { gap: 0.0, kerf: 0.0, rotations: vec![0.0], resolution: Some(0.25), ..Default::default() }
    }

    #[test]
    fn auto_nest_compacts_scattered_parts_deterministically() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        add_rect(&mut p, 0, 25.0, 20.0, 10.0, 10.0);
        add_rect(&mut p, 0, 55.0, 50.0, 10.0, 10.0);
        add_rect(&mut p, 0, 80.0, 35.0, 10.0, 10.0);
        let input = prepare_auto_nest(&p, &[], &bed(100.0, 75.0), AutoNestOptions::default());
        let result = auto_nest(&input);
        assert_eq!(result.placements, auto_nest(&input).placements);
        assert_eq!(result.placements.len(), 3);
        assert_eq!(result.unplaced, 0);
        assert!(result.area_saved_pct() > 80.0);
        assert!(result.resolution > 0.0);
        assert_eq!(commit_auto_nest(&mut p, &result.placements).len(), 3);
        for pair in p.objects.windows(2) {
            assert!(pair[1].bbox().min.x - pair[0].bbox().max.x >= 2.2 - 1e-9);
        }
        assert!(p.objects.iter().all(|o| o.link_base == Some(Affine::IDENTITY)));
    }

    #[test]
    fn auto_nest_keeps_separate_holes_and_overlapping_shapes_with_their_part() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        let outer = add_rect(&mut p, 0, 15.0, 10.0, 10.0, 10.0);
        let hole = add_rect(&mut p, 0, 17.0, 12.0, 3.0, 3.0);
        let overlap = add_rect(&mut p, 0, 24.0, 14.0, 4.0, 4.0);
        let chain = add_rect(&mut p, 0, 27.0, 16.0, 4.0, 4.0);
        let separate = add_rect(&mut p, 0, 27.0, 10.0, 3.0, 3.0);
        let before: Vec<_> = p.objects.iter().map(|o| o.transform).collect();
        let input = prepare_auto_nest(&p, &[], &bed(40.0, 30.0), auto_opts());
        assert_eq!(input.items.len(), 2);
        assert_eq!(input.items[0].ids, [outer, hole, overlap, chain]);
        assert_eq!(input.items[1].ids, [separate]);
        let result = auto_nest(&input);
        assert_eq!(result.unplaced, 0);
        assert_eq!(result.placements[0].ids, [outer, hole, overlap, chain]);
        let transform = result.placements[0].transform;
        assert_ne!(transform, Affine::IDENTITY);
        commit_auto_nest(&mut p, &result.placements);
        for (o, old) in p.objects[..4].iter().zip(before) {
            assert_eq!(o.transform, transform.then_after(&old));
        }
    }

    #[test]
    fn auto_nest_adds_beam_kerf_and_both_layer_offsets_to_clearance() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.layers[0].kerf_offset = 1.0;
        add_rect(&mut p, 0, 5.0, 5.0, 10.0, 10.0);
        add_rect(&mut p, 0, 25.0, 5.0, 10.0, 10.0);
        let options = auto_opts();
        let measure = |kerf, use_layer_kerf| {
            let mut project = p.clone();
            let opts = AutoNestOptions { gap: 1.0, kerf, use_layer_kerf, ..options.clone() };
            let input = prepare_auto_nest(&project, &[], &bed(50.0, 25.0), opts);
            let result = auto_nest(&input);
            assert_eq!(result.unplaced, 0);
            commit_auto_nest(&mut project, &result.placements);
            let a = project.objects[0].bbox();
            let b = project.objects[1].bbox();
            (a.min.x.min(a.min.y), b.min.x - a.max.x)
        };
        assert_eq!(measure(0.0, false), (2.0, 1.0));
        assert_eq!(measure(0.5, false), (2.0, 1.5));
        assert_eq!(measure(0.5, true), (3.0, 3.5));
    }

    #[test]
    fn auto_nest_rotates_elongated_parts() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        let id = add_rect(&mut p, 0, 8.0, 12.0, 18.0, 5.0);
        let b = bed(10.0, 24.0);
        let mut input = prepare_auto_nest(&p, &[id], &b, auto_opts());
        assert_eq!(auto_nest(&input).unplaced, 1);
        input.opts.rotations = rotation_steps(90.0);
        let result = auto_nest(&input);
        assert_eq!(result.unplaced, 0);
        assert_eq!(result.placements[0].angle, 90.0);
        assert!(b.contains_box(&result.after_bbox));
        assert!((result.after_bbox.height() - 18.0).abs() < 1e-9);
    }

    #[test]
    fn auto_nest_reserves_bed_clearance_for_closed_cut_lead_ins() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        let id = add_rect(&mut p, 0, 15.0, 10.0, 8.0, 5.0);
        let b = bed(40.0, 30.0);
        let opts = AutoNestOptions { use_layer_kerf: false, ..auto_opts() };
        let without_lead = auto_nest(&prepare_auto_nest(&p, &[id], &b, opts.clone()));
        p.layers[0].lead_in = 2.0;
        let with_lead = auto_nest(&prepare_auto_nest(&p, &[id], &b, opts.clone()));
        assert_eq!(with_lead.unplaced, 0);
        assert_eq!(with_lead.after_bbox.min.x - without_lead.after_bbox.min.x, 2.0);
        assert_eq!(with_lead.after_bbox.min.y - without_lead.after_bbox.min.y, 2.0);
        p.layers[0].lead_in_kind = LeadKind::Arc;
        let with_arc = auto_nest(&prepare_auto_nest(&p, &[id], &b, opts));
        assert_eq!(with_arc.unplaced, 0);
        assert!(with_arc.after_bbox.min.x - without_lead.after_bbox.min.x >= 2.0 * std::f64::consts::SQRT_2);
        assert!(with_arc.after_bbox.min.y - without_lead.after_bbox.min.y >= 2.0 * std::f64::consts::SQRT_2);
    }

    #[test]
    fn auto_nest_keeps_unselected_and_unfitting_parts_fixed() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.layers[0].kerf_offset = 0.5;
        add_rect(&mut p, 0, 0.0, 0.0, 42.0, 8.0);
        let large = add_rect(&mut p, 0, 0.0, 8.0, 42.0, 9.0);
        let small = add_rect(&mut p, 0, 30.0, 23.0, 6.0, 5.0);
        let opts = AutoNestOptions { gap: 1.0, kerf: 0.5, ..auto_opts() };
        let input = prepare_auto_nest(&p, &[large, small], &bed(40.0, 30.0), opts);
        let before: Vec<_> = p.objects.iter().map(|o| o.transform).collect();
        let result = auto_nest(&input);
        assert_eq!(result.unplaced, 1);
        assert_eq!(commit_auto_nest(&mut p, &result.placements), [small]);
        assert_eq!(p.objects[0].transform, before[0]);
        assert_eq!(p.objects[1].transform, before[1]);
        assert!(p.objects[2].bbox().min.y - p.objects[1].bbox().max.y >= 2.5);
    }

    #[test]
    fn auto_nest_does_not_pack_in_holes_of_unselected_cut_parts() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        add_rect(&mut p, 0, 0.0, 0.0, 40.0, 30.0);
        let ObjKind::Vector(paths) = &mut p.objects[0].kind else { unreachable!() };
        paths.push(PathData { pts: rect(5.0, 5.0, 30.0, 20.0), closed: true });
        let small = add_rect(&mut p, 0, 50.0, 0.0, 6.0, 5.0);
        let input = prepare_auto_nest(&p, &[small], &bed(40.0, 30.0), auto_opts());
        assert_eq!(input.obstacles[0].rule, FillRule::Solid);
        let result = auto_nest(&input);
        assert_eq!(result.unplaced, 1);
        assert!(result.placements.is_empty());
    }

    #[test]
    fn auto_nest_handles_empty_input_and_explicitly_selected_non_output_parts() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.layers[0].output = false;
        let id = add_rect(&mut p, 0, 10.0, 10.0, 4.0, 4.0);
        let b = bed(30.0, 30.0);
        let empty = auto_nest(&prepare_auto_nest(&p, &[], &b, auto_opts()));
        assert!(empty.placements.is_empty());
        assert_eq!(empty.unplaced, 0);
        assert_eq!(empty.area_saved_pct(), 0.0);
        let explicit = auto_nest(&prepare_auto_nest(&p, &[id], &b, auto_opts()));
        assert_eq!(explicit.placements[0].ids, [id]);
        let invalid_bed = auto_nest(&prepare_auto_nest(&p, &[id], &bed(0.0, 30.0), auto_opts()));
        assert_eq!(invalid_bed.unplaced, 1);
        assert!(invalid_bed.placements.is_empty());
    }

    #[test]
    fn auto_nest_can_place_open_paths_at_zero_clearance() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        for y in [5.0, 10.0] {
            let id = p.alloc_id();
            p.objects.push(Object {
                id, layer: 0, transform: Affine::IDENTITY,
                kind: ObjKind::Vector(vec![PathData { pts: vec![P::new(0.0, y), P::new(6.0, y)], closed: false }]),
                nonzero_fill: false, link_base: None,
            });
        }
        let result = auto_nest(&prepare_auto_nest(&p, &[], &bed(12.0, 12.0), auto_opts()));
        assert_eq!(result.unplaced, 0);
        commit_auto_nest(&mut p, &result.placements);
        assert!(p.objects[1].bbox().min.y > p.objects[0].bbox().min.y);
    }

    #[test]
    fn auto_nest_does_not_apply_layer_compensation_to_open_cuts() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.layers[0].kerf_offset = 1.0;
        p.layers[0].lead_in = 2.0;
        let id = p.alloc_id();
        p.objects.push(Object {
            id, layer: 0, transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![PathData { pts: vec![P::new(0.0, 5.0), P::new(10.0, 5.0)], closed: false }]),
            nonzero_fill: false, link_base: None,
        });
        let b = bed(15.0, 8.0);
        let input = prepare_auto_nest(&p, &[id], &b, auto_opts());
        assert_eq!(input.items[0].kerf_expand, 0.0);
        let result = auto_nest(&input);
        assert_eq!(result.unplaced, 0);
        assert_eq!(result.placements[0].ids, [id]);
        let as_obstacle = prepare_auto_nest(&p, &[id + 1], &b, auto_opts());
        assert_eq!(as_obstacle.obstacle_kerfs, [0.0]);
    }

    fn placed(filler: &[Shape], t: &Affine) -> Vec<Vec<P>> {
        filler.iter().flat_map(|s| s.transformed(t).paths.into_iter().map(|p| p.pts)).collect()
    }
    fn edges(l: &[P], closed: bool) -> Vec<(P, P)> {
        let n = if closed { l.len() } else { l.len() - 1 };
        (0..n).map(|k| (l[k], l[(k + 1) % l.len()])).collect()
    }
    /// Smallest distance between the edges of two polylines (0 if they cross).
    fn edge_dist(a: &[(P, P)], b: &[(P, P)]) -> f64 {
        let mut d = f64::INFINITY;
        for &(p, q) in a {
            for &(r, s) in b {
                if segments_touch(p, q, r, s) {
                    return 0.0;
                }
                d = d.min(dist_point_segment(p, r, s)).min(dist_point_segment(q, r, s));
                d = d.min(dist_point_segment(r, p, q)).min(dist_point_segment(s, p, q));
            }
        }
        d
    }
    fn loop_dist(a: &[P], b: &[P]) -> f64 {
        if point_in_polygon(a[0], b) || point_in_polygon(b[0], a) {
            return 0.0;
        }
        edge_dist(&edges(a, true), &edges(b, true))
    }
    fn assert_valid(inp: &NestInput, r: &NestResult) {
        let gap = inp.opts.gap;
        let copies: Vec<Vec<Vec<P>>> = r.placements.iter().map(|t| placed(&inp.filler, t)).collect();
        let ab = BBox::of_points(inp.area[0].iter());
        let m = inp.opts.margin;
        for (n, c) in copies.iter().enumerate() {
            for l in c {
                for p in l {
                    assert!(p.x >= ab.min.x + m - 1e-9 && p.x <= ab.max.x - m + 1e-9, "copy {n} x out: {p:?}");
                    assert!(p.y >= ab.min.y + m - 1e-9 && p.y <= ab.max.y - m + 1e-9, "copy {n} y out: {p:?}");
                }
                for o in &inp.obstacles {
                    for ol in &o.paths {
                        let d = edge_dist(&edges(l, true), &edges(&ol.pts, ol.closed));
                        assert!(d >= gap - 1e-6, "copy {n} too close to existing art (d={d})");
                        assert!(!point_in_polygon(ol.pts[0], l), "existing art inside copy {n}");
                        if ol.closed && o.rule == FillRule::Solid {
                            assert!(!point_in_polygon(l[0], &ol.pts), "copy {n} inside solid art");
                        }
                    }
                }
            }
            for c2 in copies.iter().skip(n + 1) {
                for a in c {
                    for b in c2 {
                        assert!(loop_dist(a, b) >= gap - 1e-6, "copies overlap / too close");
                    }
                }
            }
        }
    }

    #[test]
    fn rotation_steps_presets() {
        assert_eq!(rotation_steps(0.0), vec![0.0]);
        assert_eq!(rotation_steps(90.0), vec![0.0, 90.0, 180.0, 270.0]);
        assert_eq!(rotation_steps(180.0), vec![0.0, 180.0]);
        assert_eq!(rotation_steps(45.0).len(), 8);
        assert_eq!(rotation_steps(15.0).len(), 24);
        assert_eq!(rotation_steps(100.0), vec![0.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn capsule_row_matches_point_distance() {
        let (a, b, d) = (P::new(1.0, 2.0), P::new(7.0, 5.0), 1.3);
        for k in 0..60 {
            let y = -1.0 + k as f64 * 0.15;
            let r = capsule_row(a, b, d, y);
            for m in 0..200 {
                let x = -2.0 + m as f64 * 0.06;
                let inside = dist_point_segment(P::new(x, y), a, b) <= d;
                let got = r.is_some_and(|(lo, hi)| x >= lo - 1e-9 && x <= hi + 1e-9);
                assert_eq!(inside, got, "x={x} y={y}");
            }
        }
    }

    #[test]
    fn square_capsule_row_covers_exactly_the_near_squares() {
        let (a, b) = (P::new(1.0, 1.0), P::new(6.0, 3.5));
        for &(d, s) in &[(0.0, 0.25), (0.7, 0.25), (1.5, 0.5)] {
            for k in 0..50 {
                let y = -1.0 + k as f64 * 0.137;
                let r = square_capsule_row(a, b, d, s, y);
                for m in 0..100 {
                    let x = -2.0 + m as f64 * 0.111;
                    // brute force: minimum distance from the square to the segment
                    let mut best = f64::INFINITY;
                    for p in 0..=20 {
                        for q in 0..=20 {
                            let pt = P::new(x - s + 2.0 * s * p as f64 / 20.0, y - s + 2.0 * s * q as f64 / 20.0);
                            best = best.min(dist_point_segment(pt, a, b));
                        }
                    }
                    let got = r.is_some_and(|(lo, hi)| x >= lo - 1e-9 && x <= hi + 1e-9);
                    if best <= d - 1e-3 {
                        assert!(got, "missed x={x} y={y} d={d} s={s} best={best}");
                    }
                    if best > d + 0.05 {
                        assert!(!got, "extra x={x} y={y} d={d} s={s} best={best}");
                    }
                }
            }
        }
    }

    #[test]
    fn star_with_fine_rotations_stays_clear() {
        let star: Vec<P> = (0..10)
            .map(|k| {
                let a = k as f64 * 36f64.to_radians();
                let r = if k % 2 == 0 { 8.0 } else { 3.5 };
                P::new(r * a.cos(), r * a.sin())
            })
            .collect();
        let obstacles = vec![solid(vec![P::new(10.0, 10.0), P::new(50.0, 18.0), P::new(30.0, 45.0)]), solid(rect(55.0, 0.0, 5.0, 60.0))];
        let mut o = opts(1.0, 2.0, 15.0);
        o.resolution = Some(0.3);
        let inp = input(bed(80.0, 60.0), obstacles, vec![solid(star)], o);
        let r = nest(&inp);
        assert!(r.placements.len() >= 8, "{}", r.placements.len());
        assert!(r.angles.iter().any(|a| a % 90.0 != 0.0), "fine angles used: {:?}", r.angles);
        assert_valid(&inp, &r);
    }

    #[test]
    fn prepare_and_commit_map_filler_colours_to_layers() {
        let mut p = plate_project(true); // layer 0 is black Line
        let dir = std::env::temp_dir().join(format!("fluidfire-nest-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("filler.svg");
        std::fs::write(
            &svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm" viewBox="0 0 10 10">
                <rect x="1" y="1" width="8" height="8" fill="none" stroke="#000000"/>
                <circle cx="5" cy="5" r="2" fill="#0000ff"/></svg>"##,
        )
        .unwrap();
        let o = NestOptions { gap: 1.0, margin: 0.0, rotations: vec![0.0], max_copies: 3, resolution: Some(0.25) };
        let plan = prepare_fill(&p, &svg, 0.05, rect_area(&bed(100.0, 100.0)), &[], true, o).unwrap();
        assert!(plan.import_notice.is_none());
        assert_eq!(plan.filler.len(), 2);
        let r = nest(&plan.input);
        assert_eq!(r.placements.len(), 3);
        let layers_before = p.layers.len();
        let objs_before = p.objects.len();
        let ids = commit_fill(&mut p, &plan, &r.placements);
        assert_eq!(ids.len(), 6);
        assert_eq!(p.objects.len(), objs_before + 6);
        assert_eq!(p.layers.len(), layers_before + 1, "blue fill gets a new layer, black reuses layer 0");
        let new: Vec<&Object> = p.objects.iter().filter(|o| ids.contains(&o.id)).collect();
        assert_eq!(new.iter().filter(|o| o.layer == 0).count(), 3);
        // all copies are in the hole of the plate (the only free space)
        for o in new {
            let b = o.bbox();
            assert!(b.min.x >= 30.0 && b.max.x <= 70.0 && b.min.y >= 30.0 && b.max.y <= 70.0, "{b:?}");
        }
        assert!(prepare_fill(&p, &dir.join("missing.svg"), 0.05, rect_area(&bed(100.0, 100.0)), &[], true, NestOptions::default()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nesting_avoids_engraved_interior_of_an_open_svg_fill() {
        let area = BBox { min: P::new(10.0, 10.0), max: P::new(15.0, 15.0) };
        let mut placements = Vec::new();
        for paint in ["", r#"stroke="red" stroke-opacity="0""#] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="30mm" viewBox="0 0 30 30">
                <path d="M 3 3 H 27 V 27 H 3" fill="black" {paint}/>
                </svg>"#
            );
            let mut project = Project::default();
            crate::import::import_svg_str(&mut project, &svg, 0.05).unwrap();
            let settings = crate::model::Settings::default();
            let gcode = crate::gcode::generate(&project, &settings, &Default::default());
            assert!(crate::gcode::interpret(&gcode, &settings, 18000.0, 2000.0).1.cut_mm > 0.0);

            let inp = input(area, project_obstacles(&project, &[], true), vec![solid(rect(0.0, 0.0, 2.0, 2.0))], opts(0.0, 0.0, 0.0));
            placements.push(nest(&inp).placements.len());
        }
        assert_eq!(placements, [0, 0], "no copies fit inside either engraved region");
    }

    #[test]
    fn svg_filler_reports_and_omits_masked_artwork() {
        let p = Project::default();
        let dir = std::env::temp_dir().join(format!("rigelcut-nest-svg-mask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("filler.svg");
        let masked = r#"<defs><mask id="hide"><rect width="10" height="10" fill="black"/></mask></defs>
            <rect width="8" height="8" mask="url(#hide)"/>"#;
        let prepare = |shapes: &str| {
            std::fs::write(&svg, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">{shapes}</svg>"#)).unwrap();
            prepare_fill(&p, &svg, 0.05, rect_area(&bed(100.0, 100.0)), &[], true, NestOptions::default())
        };
        let mixed = format!(r#"{masked}<circle cx="5" cy="5" r="2" fill="blue"/>"#);
        let plan = prepare(&mixed).unwrap();
        assert_eq!(plan.filler.len(), 1);
        assert_eq!(plan.layer_keys, vec![([0, 0, 255], LayerMode::Fill)]);
        let warning = plan.import_notice.unwrap();
        let err = prepare(masked).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(warning.contains("SVG masks are unsupported; masked artwork was skipped"));
        assert!(format!("{err:#}").contains(&warning));
    }

    #[test]
    fn prepare_fill_preserves_linked_image_warnings() {
        let dir = std::env::temp_dir().join(format!("rigelcut-nest-image-notice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("filler.svg");
        let prepare = |art| {
            std::fs::write(
                &svg,
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
                        {art}<image href="missing-filler.png" width="10" height="10"/>
                    </svg>"#
                ),
            )
            .unwrap();
            prepare_fill(&Project::default(), &svg, 0.05, rect_area(&bed(100.0, 100.0)), &[], true, NestOptions::default())
        };
        let result = prepare(r#"<rect width="30" height="30"/>"#);
        let empty = prepare("");
        std::fs::remove_dir_all(&dir).unwrap();

        let plan = result.unwrap();
        assert_eq!(plan.filler.len(), 1);
        assert!(plan.import_notice.unwrap().contains("\"missing-filler.png\""));
        let err = format!("{:#}", empty.unwrap_err());
        assert!(err.contains("no visible shapes or images") && err.contains("\"missing-filler.png\""), "{err}");
    }

    #[test]
    fn empty_bed_grid_of_squares() {
        let filler = vec![solid(rect(100.0, 100.0, 10.0, 10.0))];
        let inp = input(bed(50.0, 50.0), vec![], filler, opts(0.0, 0.0, 0.0));
        let r = nest(&inp);
        assert_eq!(r.placements.len(), 25, "5 x 5 squares of 10 mm fit exactly with no gap");
        assert_valid(&inp, &r);
        // bottom-left first
        let first = placed(&inp.filler, &r.placements[0]);
        let b = BBox::of_points(first[0].iter());
        assert!(b.min.x.abs() < 1e-9 && b.min.y.abs() < 1e-9, "{b:?}");
    }

    #[test]
    fn gap_and_margin_respected_around_existing_art() {
        let obstacles = vec![
            solid(rect(20.0, 20.0, 30.0, 15.0)),
            Shape { paths: vec![PathData { pts: vec![P::new(0.0, 60.0), P::new(80.0, 75.0)], closed: false }], rule: FillRule::Solid },
            solid(vec![P::new(60.0, 10.0), P::new(90.0, 20.0), P::new(70.0, 45.0)]),
        ];
        // an L-shaped filler
        let ell = vec![P::new(0.0, 0.0), P::new(12.0, 0.0), P::new(12.0, 4.0), P::new(4.0, 4.0), P::new(4.0, 9.0), P::new(0.0, 9.0)];
        let filler = vec![solid(ell)];
        let inp = input(bed(100.0, 90.0), obstacles, filler, opts(1.5, 3.0, 90.0));
        let r = nest(&inp);
        assert!(r.placements.len() > 20, "only {} placed", r.placements.len());
        assert_valid(&inp, &r);
        // deterministic
        let r2 = nest(&inp);
        assert_eq!(r.placements, r2.placements);
    }

    #[test]
    fn rotation_used_when_it_helps() {
        let filler = vec![solid(rect(0.0, 0.0, 8.0, 25.0))];
        let none = nest(&input(bed(40.0, 12.0), vec![], filler.clone(), opts(1.0, 0.0, 0.0)));
        assert_eq!(none.placements.len(), 0, "upright it is taller than the bed");
        let inp = input(bed(40.0, 12.0), vec![], filler, opts(1.0, 0.0, 90.0));
        let r = nest(&inp);
        assert_eq!(r.placements.len(), 1);
        assert!(r.angles.iter().all(|a| *a == 90.0 || *a == 270.0));
        assert_valid(&inp, &r);
    }

    #[test]
    fn interlocking_rotation_packs_more() {
        // right triangles: 0° + 180° pairs tile a rectangle
        let tri = vec![solid(vec![P::new(0.0, 0.0), P::new(20.0, 0.0), P::new(0.0, 20.0)])];
        let only0 = nest(&input(bed(62.0, 42.0), vec![], tri.clone(), opts(1.0, 0.0, 0.0))).placements.len();
        let inp = input(bed(62.0, 42.0), vec![], tri, opts(1.0, 0.0, 90.0));
        let r = nest(&inp);
        assert!(r.placements.len() > only0, "{} vs {only0}", r.placements.len());
        assert!(r.angles.iter().any(|a| *a != 0.0));
        assert_valid(&inp, &r);
    }

    fn plate_project(use_line: bool) -> Project {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], if use_line { LayerMode::Line } else { LayerMode::Fill }));
        // outer plate and its hole as two separate objects (as they come from an SVG)
        for pts in [rect(0.0, 0.0, 100.0, 100.0), rect(30.0, 30.0, 40.0, 40.0)] {
            let id = p.alloc_id();
            p.objects.push(Object { id, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts, closed: true }]), nonzero_fill: false, link_base: None });
        }
        p
    }

    #[test]
    fn holes_in_cut_outs_are_used() {
        let p = plate_project(true);
        let filler = vec![solid(rect(0.0, 0.0, 15.0, 15.0))];
        let inp = NestInput { area: rect_area(&bed(100.0, 100.0)), obstacles: project_obstacles(&p, &[], true), filler: filler.clone(), opts: opts(2.0, 0.0, 90.0) };
        let r = nest(&inp);
        assert_eq!(r.placements.len(), 4, "2 x 2 fit in the 40 mm hole");
        let hole = rect(32.0, 32.0, 36.0, 36.0);
        for t in &r.placements {
            for l in placed(&filler, t) {
                assert!(l.iter().all(|q| q.x >= hole[0].x - 1e-9 && q.x <= hole[2].x + 1e-9 && q.y >= hole[0].y - 1e-9 && q.y <= hole[2].y + 1e-9));
            }
        }
        // holes off, or the plate is an engraving: nothing fits
        let off = NestInput { obstacles: project_obstacles(&p, &[], false), ..inp.clone() };
        assert_eq!(nest(&off).placements.len(), 0);
        let fill = NestInput { obstacles: project_obstacles(&plate_project(false), &[], true), ..inp };
        assert_eq!(nest(&fill).placements.len(), 0);
    }

    #[test]
    fn material_outline_limits_area() {
        // circular material of radius 30: squares only inside it
        let circle: Vec<P> = (0..90).map(|k| { let a = k as f64 * 4.0f64.to_radians(); P::new(50.0 + 30.0 * a.cos(), 50.0 + 30.0 * a.sin()) }).collect();
        let filler = vec![solid(rect(0.0, 0.0, 10.0, 10.0))];
        let inp = NestInput { area: vec![circle.clone()], obstacles: vec![], filler: filler.clone(), opts: opts(1.0, 1.0, 0.0) };
        let r = nest(&inp);
        assert!(r.placements.len() >= 12, "{}", r.placements.len());
        for t in &r.placements {
            for l in placed(&filler, t) {
                for q in &l {
                    assert!(q.dist(P::new(50.0, 50.0)) <= 30.0 - 1.0 + 1e-6, "{q:?} outside the material");
                }
            }
        }
    }

    #[test]
    fn nothing_fits_and_max_copies() {
        let filler = vec![solid(rect(0.0, 0.0, 10.0, 10.0))];
        assert!(nest(&input(bed(9.0, 50.0), vec![], filler.clone(), opts(0.0, 0.0, 90.0))).placements.is_empty());
        // a bed already full of art
        let full = vec![solid(rect(0.0, 0.0, 50.0, 50.0))];
        assert!(nest(&input(bed(50.0, 50.0), full, filler.clone(), opts(0.0, 0.0, 90.0))).placements.is_empty());
        assert!(nest(&input(bed(50.0, 50.0), vec![], vec![], opts(0.0, 0.0, 90.0))).placements.is_empty());
        let mut o = opts(0.0, 0.0, 0.0);
        o.max_copies = 3;
        assert_eq!(nest(&input(bed(50.0, 50.0), vec![], filler, o)).placements.len(), 3);
    }

    #[test]
    fn apply_fill_adds_copies_and_keeps_existing_art() {
        let mut p = plate_project(true);
        let before = p.objects.clone();
        let src = Object { id: 99, layer: 0, transform: Affine::translate(5.0, 5.0), kind: ObjKind::Vector(vec![PathData { pts: rect(0.0, 0.0, 2.0, 2.0), closed: true }]), nonzero_fill: false, link_base: Some(Affine::IDENTITY) };
        let ts = [Affine::translate(10.0, 0.0), Affine::rotate_deg(90.0)];
        let ids = apply_fill(&mut p, std::slice::from_ref(&src), &ts);
        assert_eq!(ids.len(), 2);
        assert_eq!(p.objects.len(), before.len() + 2);
        assert_eq!(p.objects[0].transform, before[0].transform);
        let c = &p.objects[before.len()];
        assert!(c.link_base.is_none());
        assert!(c.transform.apply(P::new(0.0, 0.0)).dist(P::new(15.0, 5.0)) < 1e-9);
    }
}
