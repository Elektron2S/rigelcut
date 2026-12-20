//! Small 2D geometry helpers. World units are millimetres, Y axis points up
//! (machine coordinates: X0 Y0 is the front-left corner of the bed).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct P {
    pub x: f64,
    pub y: f64,
}

impl P {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    pub fn dist(self, o: P) -> f64 {
        ((self.x - o.x).powi(2) + (self.y - o.y).powi(2)).sqrt()
    }
    pub fn dist2(self, o: P) -> f64 {
        (self.x - o.x).powi(2) + (self.y - o.y).powi(2)
    }
}

/// Affine transform: x' = a*x + c*y + e ; y' = b*x + d*y + f
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Affine {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine {
    pub const IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub fn translate(x: f64, y: f64) -> Self {
        Affine { e: x, f: y, ..Self::IDENTITY }
    }
    pub fn scale(sx: f64, sy: f64) -> Self {
        Affine { a: sx, d: sy, ..Self::IDENTITY }
    }
    pub fn rotate_deg(deg: f64) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        Affine { a: c, b: s, c: -s, d: c, e: 0.0, f: 0.0 }
    }
    /// Scale about a fixed point.
    pub fn scale_about(sx: f64, sy: f64, p: P) -> Self {
        Self::translate(p.x, p.y).then_after(&Self::scale(sx, sy)).then_after(&Self::translate(-p.x, -p.y))
    }
    pub fn rotate_about(deg: f64, p: P) -> Self {
        Self::translate(p.x, p.y)
            .then_after(&Self::rotate_deg(deg))
            .then_after(&Self::translate(-p.x, -p.y))
    }

    /// Returns `self ∘ other` (apply `other` first, then `self`).
    pub fn then_after(&self, o: &Affine) -> Affine {
        Affine {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    pub fn apply(&self, p: P) -> P {
        P { x: self.a * p.x + self.c * p.y + self.e, y: self.b * p.x + self.d * p.y + self.f }
    }

    pub fn inverse(&self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let id = 1.0 / det;
        Some(Affine {
            a: self.d * id,
            b: -self.b * id,
            c: -self.c * id,
            d: self.a * id,
            e: (self.c * self.f - self.d * self.e) * id,
            f: (self.b * self.e - self.a * self.f) * id,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub min: P,
    pub max: P,
}

impl BBox {
    pub fn empty() -> Self {
        BBox { min: P::new(f64::INFINITY, f64::INFINITY), max: P::new(f64::NEG_INFINITY, f64::NEG_INFINITY) }
    }
    pub fn is_empty(&self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y
    }
    pub fn add(&mut self, p: P) {
        self.min.x = self.min.x.min(p.x);
        self.min.y = self.min.y.min(p.y);
        self.max.x = self.max.x.max(p.x);
        self.max.y = self.max.y.max(p.y);
    }
    pub fn union(&mut self, o: &BBox) {
        if !o.is_empty() {
            self.add(o.min);
            self.add(o.max);
        }
    }
    pub fn width(&self) -> f64 {
        (self.max.x - self.min.x).max(0.0)
    }
    pub fn height(&self) -> f64 {
        (self.max.y - self.min.y).max(0.0)
    }
    pub fn center(&self) -> P {
        P::new((self.min.x + self.max.x) * 0.5, (self.min.y + self.max.y) * 0.5)
    }
    /// Point at fractions (fx, fy) of the box: (0, 0) = min, (1, 1) = max.
    /// Exact at 0 and 1 so corner anchors reproduce `min`/`max` bit for bit.
    pub fn at(&self, fx: f64, fy: f64) -> P {
        let lerp = |a: f64, b: f64, f: f64| {
            if f <= 0.0 {
                a
            } else if f >= 1.0 {
                b
            } else {
                a + (b - a) * f
            }
        };
        P::new(lerp(self.min.x, self.max.x, fx), lerp(self.min.y, self.max.y, fy))
    }
    pub fn translated(&self, d: P) -> BBox {
        BBox { min: P::new(self.min.x + d.x, self.min.y + d.y), max: P::new(self.max.x + d.x, self.max.y + d.y) }
    }
    pub fn contains(&self, p: P) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }
    pub fn contains_box(&self, o: &BBox) -> bool {
        self.contains(o.min) && self.contains(o.max)
    }
    pub fn of_points<'a>(pts: impl IntoIterator<Item = &'a P>) -> BBox {
        let mut b = BBox::empty();
        for p in pts {
            b.add(*p);
        }
        b
    }
}

/// Even-odd point-in-polygon test.
pub fn point_in_polygon(p: P, poly: &[P]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (pi, pj) = (poly[i], poly[j]);
        if (pi.y > p.y) != (pj.y > p.y) {
            let x = (pj.x - pi.x) * (p.y - pi.y) / (pj.y - pi.y) + pi.x;
            if p.x < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Convex hull (Andrew's monotone chain), counter-clockwise, starting at the
/// lowest-x (then lowest-y) point, without repeating the first point.
/// Collinear points are dropped. Fewer than 3 distinct points are returned as-is
/// (deduplicated, sorted).
pub fn convex_hull(points: &[P]) -> Vec<P> {
    let mut pts: Vec<P> = points.iter().copied().filter(|p| p.x.is_finite() && p.y.is_finite()).collect();
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let cross = |o: P, a: P, b: P| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<P> = Vec::with_capacity(pts.len() * 2);
    for &p in &pts {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    let lower = hull.len() + 1;
    for &p in pts.iter().rev().skip(1) {
        while hull.len() >= lower && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop();
    hull
}

pub fn dist_point_segment(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let l2 = dx * dx + dy * dy;
    if l2 <= 1e-18 {
        return p.dist(a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / l2).clamp(0.0, 1.0);
    p.dist(P::new(a.x + t * dx, a.y + t * dy))
}

/// Do segments ab and cd intersect or touch (endpoints included)?
pub fn segments_touch(a: P, b: P, c: P, d: P) -> bool {
    let orient = |p: P, q: P, r: P| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    let eps = 1e-12;
    let sign = |v: f64| if v > eps { 1 } else if v < -eps { -1 } else { 0 };
    let on = |p: P, q: P, r: P| r.x >= p.x.min(q.x) - 1e-9 && r.x <= p.x.max(q.x) + 1e-9 && r.y >= p.y.min(q.y) - 1e-9 && r.y <= p.y.max(q.y) + 1e-9;
    let (o1, o2, o3, o4) = (sign(orient(a, b, c)), sign(orient(a, b, d)), sign(orient(c, d, a)), sign(orient(c, d, b)));
    if o1 * o2 < 0 && o3 * o4 < 0 {
        return true;
    }
    (o1 == 0 && on(a, b, c)) || (o2 == 0 && on(a, b, d)) || (o3 == 0 && on(c, d, a)) || (o4 == 0 && on(c, d, b))
}

// ---------------------------------------------------------------- polygon offset

/// Signed area (positive = counter-clockwise, Y up). Works with or without a
/// repeated closing point.
pub fn signed_area(poly: &[P]) -> f64 {
    let n = poly.len();
    let mut a = 0.0;
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        a += p.x * q.y - q.x * p.y;
    }
    a * 0.5
}

/// Contribution of edge a→b to the non-zero winding number around `p`.
fn edge_winding(a: P, b: P, p: P) -> i32 {
    let side = (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y);
    if a.y <= p.y {
        (b.y > p.y && side > 0.0) as i32
    } else {
        -((b.y <= p.y && side < 0.0) as i32)
    }
}

/// Offset a closed polygon by `d` mm: positive grows it (moves every edge away
/// from the inside), negative shrinks it. Outside corners get round joins
/// (a single miter point when that is within `tol` of the arc), which is what
/// a round laser spot does anyway.
///
/// `poly` may or may not repeat its first point at the end. The result is a
/// list of loops *without* a repeated closing point, in the same orientation
/// (CW / CCW) as the input. A shrink can split a shape into several loops or
/// make it vanish completely (empty result). Degenerate input (fewer than 3
/// distinct points, zero area) and `d == 0` come back unchanged.
pub fn offset_polygon(poly: &[P], d: f64, tol: f64) -> Vec<Vec<P>> {
    let mut pts: Vec<P> = Vec::with_capacity(poly.len());
    for &p in poly {
        if pts.last().is_none_or(|q| q.dist(p) > 1e-9) {
            pts.push(p);
        }
    }
    while pts.len() > 1 && pts[0].dist(*pts.last().unwrap()) <= 1e-9 {
        pts.pop();
    }
    let area = signed_area(&pts);
    if pts.len() < 3 || area.abs() < 1e-12 || d == 0.0 || !d.is_finite() {
        return vec![pts];
    }
    let cw = area < 0.0;
    if cw {
        pts.reverse();
    }
    let tol = tol.max(1e-4);
    let raw = raw_offset(&pts, d, tol);
    // A piece of the raw offset that comes closer to the input than |d| belongs
    // to a part that collapsed (offset larger than the feature) and turned inside out.
    let clear = d.abs() - 2.0 * tol;
    let near = SegGrid::new(&pts, clear);
    let valid = |p: P| !near.any_within(p, clear);
    let mut loops = positive_boundary(&raw, valid);
    if cw {
        loops.iter_mut().for_each(|l| l.reverse());
    }
    loops
}

/// Shift every edge of a CCW polygon by `d` along its outward normal and join
/// neighbours. Where the offset edges overlap (inside of a turn) they are
/// joined through the original vertex; the resulting little loops, and any
/// inverted regions from collapsing features, are removed by `positive_boundary`.
fn raw_offset(pts: &[P], d: f64, tol: f64) -> Vec<P> {
    let n = pts.len();
    let ad = d.abs();
    // largest arc step whose chord stays within `tol` of the true arc
    let step = 2.0 * (1.0 - (tol / ad).min(1.0)).acos();
    let unit = |a: P, b: P| {
        let l = a.dist(b);
        P::new((b.x - a.x) / l, (b.y - a.y) / l)
    };
    let at = |v: P, n: P| P::new(v.x + d * n.x, v.y + d * n.y);
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let (prev, v, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (a, b) = (unit(prev, v), unit(v, next));
        // right-hand normals = outward for a CCW polygon
        let (n1, n2) = (P::new(a.y, -a.x), P::new(b.y, -b.x));
        let theta = (a.x * b.y - a.y * b.x).atan2(a.x * b.x + a.y * b.y); // signed turn, + = left
        if theta.abs() < 1e-9 {
            out.push(at(v, n1));
            continue;
        }
        let half = theta.abs() * 0.5;
        let miter = || {
            let k = 1.0 / (1.0 + theta.cos());
            at(v, P::new((n1.x + n2.x) * k, (n1.y + n2.y) * k))
        };
        if theta * d > 0.0 {
            // the offset is on the outside of this turn: fill the gap
            if half < std::f64::consts::FRAC_PI_4 && ad * (1.0 / half.cos() - 1.0) <= tol {
                out.push(miter());
            } else {
                let steps = (theta.abs() / step).ceil().max(1.0) as usize;
                for k in 0..=steps {
                    let (s, c) = (theta * k as f64 / steps as f64).sin_cos();
                    out.push(at(v, P::new(n1.x * c - n1.y * s, n1.x * s + n1.y * c)));
                }
            }
        } else {
            // inside of the turn: the offset edges overlap
            let back = ad * half.tan();
            if half < std::f64::consts::FRAC_PI_4 && back < prev.dist(v).min(v.dist(next)) {
                out.push(miter());
            } else {
                out.push(at(v, n1));
                out.push(v);
                out.push(at(v, n2));
            }
        }
    }
    out
}

/// Proper crossing of segments ab and ce, as parameters (t on ab, u on ce),
/// both in the half-open range [0, 1) so a crossing at a shared vertex is
/// reported once.
fn seg_cross(a: P, b: P, c: P, e: P) -> Option<(f64, f64)> {
    let (rx, ry, sx, sy) = (b.x - a.x, b.y - a.y, e.x - c.x, e.y - c.y);
    let den = rx * sy - ry * sx;
    if den.abs() <= 1e-14 * (rx.hypot(ry) * sx.hypot(sy)).max(1e-300) {
        return None; // parallel / collinear
    }
    let (qx, qy) = (c.x - a.x, c.y - a.y);
    let t = (qx * sy - qy * sx) / den;
    let u = (qx * ry - qy * rx) / den;
    ((0.0..1.0).contains(&t) && (0.0..1.0).contains(&u)).then_some((t, u))
}

/// Boundary of the region where the winding number of `raw` is positive (the
/// "positive" fill rule): split `raw` at its self-crossings into runs, keep the
/// runs with the inside on their left and nothing on their right, and chain
/// them back into loops (CCW). Runs with a point that fails `valid` are dropped too.
fn positive_boundary(raw: &[P], valid: impl Fn(P) -> bool) -> Vec<Vec<P>> {
    let n = raw.len();
    if n < 3 {
        return Vec::new();
    }
    let slabs = Slabs::new(raw);
    let end = |i: usize| raw[(i + 1) % n];
    // 1. self-crossings (sort-and-sweep on x)
    let xmin = |i: usize| raw[i].x.min(end(i).x);
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| xmin(a).total_cmp(&xmin(b)));
    let mut cuts: Vec<Vec<(f64, usize)>> = vec![Vec::new(); n];
    let mut nodes: Vec<P> = Vec::new();
    for (k, &i) in order.iter().enumerate() {
        let (a, b) = (raw[i], end(i));
        let (xmax, ymin, ymax) = (a.x.max(b.x), a.y.min(b.y), a.y.max(b.y));
        for &j in &order[k + 1..] {
            if xmin(j) > xmax {
                break;
            }
            if j == (i + 1) % n || i == (j + 1) % n {
                continue;
            }
            let (c, e) = (raw[j], end(j));
            if c.y.max(e.y) < ymin || c.y.min(e.y) > ymax {
                continue;
            }
            if let Some((t, u)) = seg_cross(a, b, c, e) {
                let id = nodes.len();
                nodes.push(P::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
                cuts[i].push((t, id));
                cuts[j].push((u, id));
            }
        }
    }
    let keep_simple = |l: Vec<P>| if signed_area(&l) > 1e-9 { vec![l] } else { Vec::new() };
    // Nodes at (numerically) the same spot are one node.
    let mut canon: Vec<usize> = (0..nodes.len()).collect();
    let mut by_x = canon.clone();
    by_x.sort_by(|&a, &b| nodes[a].x.total_cmp(&nodes[b].x));
    for (k, &i) in by_x.iter().enumerate() {
        for &j in by_x[..k].iter().rev().take_while(|&&j| nodes[i].x - nodes[j].x < 1e-9) {
            if nodes[j].dist(nodes[i]) < 1e-9 {
                canon[i] = canon[j];
            }
        }
    }
    // 2. walk the polygon once, starting at a node, cutting it into runs node -> node
    let mut seq: Vec<(P, Option<usize>)> = Vec::with_capacity(n + nodes.len() * 2);
    for (i, c) in cuts.iter_mut().enumerate() {
        seq.push((raw[i], None));
        c.sort_by(|x, y| x.0.total_cmp(&y.0));
        seq.extend(c.iter().map(|&(_, id)| (nodes[id], Some(canon[id]))));
    }
    let mut runs: Vec<(usize, usize, Vec<P>)> = Vec::new();
    if nodes.is_empty() {
        // no self-crossings: the whole polygon is one run from a dummy node to itself
        let mut l = raw.to_vec();
        l.push(raw[0]);
        runs.push((0, 0, l));
    } else {
        let first = seq.iter().position(|s| s.1.is_some()).unwrap();
        seq.rotate_left(first);
        let (mut from, mut cur) = (seq[0].1.unwrap(), vec![seq[0].0]);
        for k in 1..=seq.len() {
            let (p, id) = seq[k % seq.len()];
            cur.push(p);
            if let Some(id) = id {
                runs.push((from, id, std::mem::replace(&mut cur, vec![p])));
                from = id;
            }
        }
    }
    // 3. classify each run by probing just left and right of one of its segments
    let mut kept: Vec<(usize, usize, Vec<P>)> = Vec::new();
    for (a, b, pts) in runs {
        let Some(w) = pts.windows(2).max_by(|x, y| x[0].dist2(x[1]).total_cmp(&y[0].dist2(y[1]))) else { continue };
        let len = w[0].dist(w[1]);
        if len < 1e-12 {
            continue;
        }
        let m = P::new((w[0].x + w[1].x) * 0.5, (w[0].y + w[1].y) * 0.5);
        if !valid(m) || !pts[1..pts.len() - 1].iter().all(|&p| valid(p)) {
            continue;
        }
        let h = (len * 0.25).min(1e-5);
        let (lx, ly) = (-(w[1].y - w[0].y) / len * h, (w[1].x - w[0].x) / len * h);
        let wl = slabs.winding(P::new(m.x + lx, m.y + ly));
        let wr = slabs.winding(P::new(m.x - lx, m.y - ly));
        if wl > 0 && wr <= 0 {
            kept.push((a, b, pts));
        } else if wr > 0 && wl <= 0 {
            let mut pts = pts;
            pts.reverse();
            kept.push((b, a, pts));
        }
    }
    // 4. chain kept runs into loops
    let mut used = vec![false; kept.len()];
    let mut starting_at: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for (r, k) in kept.iter().enumerate().rev() {
        starting_at.entry(k.0).or_default().push(r);
    }
    let mut loops = Vec::new();
    for s in 0..kept.len() {
        if used[s] {
            continue;
        }
        used[s] = true;
        let start = kept[s].0;
        let mut pts = kept[s].2.clone();
        let mut at = kept[s].1;
        let mut closed = at == start;
        while !closed {
            let next = starting_at.get_mut(&at).and_then(|v| {
                while v.last().is_some_and(|&r| used[r]) {
                    v.pop();
                }
                v.pop()
            });
            let Some(r) = next else { break };
            used[r] = true;
            pts.extend_from_slice(&kept[r].2[1..]);
            at = kept[r].1;
            closed = at == start;
        }
        if closed {
            pts.pop(); // repeated start node
            loops.extend(keep_simple(pts));
        }
    }
    loops
}

/// Polygon edges bucketed into horizontal slabs, for fast winding numbers.
struct Slabs {
    y0: f64,
    h: f64,
    rows: Vec<Vec<(P, P)>>,
}

impl Slabs {
    fn new(poly: &[P]) -> Self {
        let n = poly.len();
        let b = BBox::of_points(poly);
        let count = ((n as f64).sqrt() * 2.0).ceil().max(1.0) as usize;
        let h = (b.height() / count as f64).max(1e-9);
        let mut rows = vec![Vec::new(); count];
        let row = |y: f64| (((y - b.min.y) / h).floor().max(0.0) as usize).min(count - 1);
        for i in 0..n {
            let (a, c) = (poly[i], poly[(i + 1) % n]);
            for r in &mut rows[row(a.y.min(c.y))..=row(a.y.max(c.y))] {
                r.push((a, c));
            }
        }
        Slabs { y0: b.min.y, h, rows }
    }

    /// Non-zero winding number of the polygon around `p`.
    fn winding(&self, p: P) -> i32 {
        let r = ((p.y - self.y0) / self.h).floor();
        if r < 0.0 || r as usize >= self.rows.len() {
            return 0;
        }
        self.rows[r as usize].iter().map(|&(a, b)| edge_winding(a, b, p)).sum()
    }
}

/// Polygon edges in a uniform grid, for "is any edge closer than r" queries.
struct SegGrid {
    min: P,
    cell: f64,
    cols: usize,
    rows: usize,
    cells: Vec<Vec<(P, P)>>,
}

impl SegGrid {
    fn new(poly: &[P], r: f64) -> Self {
        let n = poly.len();
        let b = BBox::of_points(poly);
        // about 4 cells per edge, but never smaller than the query radius
        let cell = (b.width() * b.height() / (4.0 * n as f64)).sqrt().max(r).max(1e-6);
        let cols = (b.width() / cell).floor() as usize + 1;
        let rows = (b.height() / cell).floor() as usize + 1;
        let mut g = SegGrid { min: b.min, cell, cols, rows, cells: vec![Vec::new(); cols * rows] };
        for i in 0..n {
            let (a, c) = (poly[i], poly[(i + 1) % n]);
            let (x0, y0) = g.idx(P::new(a.x.min(c.x), a.y.min(c.y)));
            let (x1, y1) = g.idx(P::new(a.x.max(c.x), a.y.max(c.y)));
            for y in y0..=y1 {
                for x in x0..=x1 {
                    g.cells[y * cols + x].push((a, c));
                }
            }
        }
        g
    }

    fn idx(&self, p: P) -> (usize, usize) {
        let x = ((p.x - self.min.x) / self.cell).floor().clamp(0.0, (self.cols - 1) as f64);
        let y = ((p.y - self.min.y) / self.cell).floor().clamp(0.0, (self.rows - 1) as f64);
        (x as usize, y as usize)
    }

    fn any_within(&self, p: P, r: f64) -> bool {
        let (x0, y0) = self.idx(P::new(p.x - r, p.y - r));
        let (x1, y1) = self.idx(P::new(p.x + r, p.y + r));
        (y0..=y1).any(|y| (x0..=x1).any(|x| self.cells[y * self.cols + x].iter().any(|&(a, b)| dist_point_segment(p, a, b) < r)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_roundtrip() {
        let t = Affine::translate(10.0, -3.0).then_after(&Affine::rotate_deg(30.0)).then_after(&Affine::scale(2.0, -1.5));
        let inv = t.inverse().unwrap();
        let p = P::new(3.3, 7.1);
        let q = inv.apply(t.apply(p));
        assert!(p.dist(q) < 1e-9);
    }

    #[test]
    fn hull_square_with_inner_and_collinear_points() {
        let pts = [
            P::new(0.0, 0.0),
            P::new(5.0, 0.0), // collinear on bottom edge
            P::new(10.0, 0.0),
            P::new(10.0, 10.0),
            P::new(0.0, 10.0),
            P::new(3.0, 4.0), // inside
            P::new(10.0, 10.0), // duplicate
        ];
        let h = convex_hull(&pts);
        assert_eq!(h, vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0), P::new(0.0, 10.0)]);
    }

    #[test]
    fn hull_triangle_is_ccw_and_degenerate_inputs() {
        let h = convex_hull(&[P::new(0.0, 0.0), P::new(0.0, 10.0), P::new(10.0, 0.0), P::new(2.0, 2.0)]);
        assert_eq!(h, vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(0.0, 10.0)]);
        assert!(convex_hull(&[]).is_empty());
        assert_eq!(convex_hull(&[P::new(1.0, 1.0), P::new(1.0, 1.0)]), vec![P::new(1.0, 1.0)]);
        // all collinear: only the two ends survive
        let line = convex_hull(&[P::new(0.0, 0.0), P::new(1.0, 1.0), P::new(2.0, 2.0)]);
        assert_eq!(line, vec![P::new(0.0, 0.0), P::new(2.0, 2.0)]);
    }

    #[test]
    fn hull_contains_every_input_point() {
        let pts: Vec<P> = (0..200).map(|i| { let t = i as f64 * 0.731; P::new((t * 3.1).sin() * 40.0 + t, (t * 1.7).cos() * 25.0) }).collect();
        let h = convex_hull(&pts);
        let cross = |o: P, a: P, b: P| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
        for p in &pts {
            for i in 0..h.len() {
                assert!(cross(h[i], h[(i + 1) % h.len()], *p) >= -1e-9, "{p:?} outside hull");
            }
        }
    }

    #[test]
    fn pip() {
        let sq = [P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0), P::new(0.0, 10.0)];
        assert!(point_in_polygon(P::new(5.0, 5.0), &sq));
        assert!(!point_in_polygon(P::new(15.0, 5.0), &sq));
    }

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<P> {
        vec![P::new(x0, y0), P::new(x1, y0), P::new(x1, y1), P::new(x0, y1)]
    }

    fn bbox(l: &[P]) -> BBox {
        BBox::of_points(l)
    }

    /// Every vertex of every loop lies at least |d| - tol from the input outline
    /// (and the straight parts at exactly |d|).
    fn assert_clearance(input: &[P], loops: &[Vec<P>], d: f64, tol: f64) {
        let n = input.len();
        for l in loops {
            for p in l {
                let dist = (0..n).map(|i| dist_point_segment(*p, input[i], input[(i + 1) % n])).fold(f64::INFINITY, f64::min);
                assert!(dist >= d.abs() - tol - 1e-9, "{p:?} only {dist} from input (d={d})");
                assert!(dist <= d.abs() * 1.5 + tol, "{p:?} too far: {dist} (d={d})");
            }
        }
    }

    #[test]
    fn offset_zero_is_identity() {
        let sq = rect(0.0, 0.0, 10.0, 10.0);
        assert_eq!(offset_polygon(&sq, 0.0, 0.01), vec![sq]);
    }

    #[test]
    fn offset_square_grows_with_round_corners() {
        let sq = rect(0.0, 0.0, 10.0, 10.0);
        let out = offset_polygon(&sq, 1.0, 0.01);
        assert_eq!(out.len(), 1);
        let b = bbox(&out[0]);
        assert!((b.min.x + 1.0).abs() < 1e-9 && (b.max.x - 11.0).abs() < 1e-9, "{b:?}");
        assert!((b.min.y + 1.0).abs() < 1e-9 && (b.max.y - 11.0).abs() < 1e-9, "{b:?}");
        // rounded corners: more than 4 vertices, area ≈ 12² - (4 - π)·1²
        assert!(out[0].len() > 8);
        let want = 144.0 - (4.0 - std::f64::consts::PI);
        assert!((signed_area(&out[0]) - want).abs() < 0.1, "{}", signed_area(&out[0]));
        assert_clearance(&sq, &out, 1.0, 0.01);
    }

    #[test]
    fn offset_square_shrinks_with_sharp_corners() {
        let sq = rect(0.0, 0.0, 10.0, 10.0);
        let out = offset_polygon(&sq, -1.0, 0.01);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 4);
        let b = bbox(&out[0]);
        assert!((b.min.x - 1.0).abs() < 1e-9 && (b.max.x - 9.0).abs() < 1e-9, "{b:?}");
        assert!((signed_area(&out[0]) - 64.0).abs() < 1e-9);
    }

    #[test]
    fn offset_keeps_orientation_and_ignores_closing_point() {
        let mut sq = rect(0.0, 0.0, 10.0, 10.0);
        sq.reverse(); // clockwise
        sq.push(sq[0]);
        let out = offset_polygon(&sq, -2.0, 0.01);
        assert_eq!(out.len(), 1);
        assert!(signed_area(&out[0]) < 0.0, "orientation flipped");
        assert!((signed_area(&out[0]) + 36.0).abs() < 1e-9);
        assert!(out[0][0].dist(*out[0].last().unwrap()) > 1e-6, "no closing point in output");
    }

    #[test]
    fn offset_tiny_shape_collapses() {
        // a 1 mm hole shrunk by 0.6 mm (kerf on each side) disappears
        let sq = rect(0.0, 0.0, 1.0, 1.0);
        assert!(offset_polygon(&sq, -0.6, 0.01).is_empty());
        // just under half the width survives as a tiny square
        let out = offset_polygon(&sq, -0.45, 0.01);
        assert_eq!(out.len(), 1);
        assert!((signed_area(&out[0]) - 0.01).abs() < 1e-9);
        // a small circle too
        let circle: Vec<P> = (0..64)
            .map(|i| {
                let a = i as f64 / 64.0 * std::f64::consts::TAU;
                P::new(a.cos() * 0.5, a.sin() * 0.5)
            })
            .collect();
        assert!(offset_polygon(&circle, -0.6, 0.01).is_empty());
        assert_eq!(offset_polygon(&circle, -0.3, 0.01).len(), 1);
    }

    /// L shape (concave corner at 5,5).
    fn ell() -> Vec<P> {
        vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 5.0), P::new(5.0, 5.0), P::new(5.0, 10.0), P::new(0.0, 10.0)]
    }

    #[test]
    fn offset_concave_grow() {
        let l = ell();
        let out = offset_polygon(&l, 1.0, 0.01);
        assert_eq!(out.len(), 1);
        let b = bbox(&out[0]);
        assert!((b.min.x + 1.0).abs() < 1e-9 && (b.max.x - 11.0).abs() < 1e-9, "{b:?}");
        // the reflex corner stays sharp at (6, 6)
        assert!(out[0].iter().any(|p| p.dist(P::new(6.0, 6.0)) < 1e-9), "{:?}", out[0]);
        // and the polygon is simple (no leftovers of the pivot loop)
        assert!(!out[0].iter().any(|p| p.dist(P::new(5.0, 5.0)) < 1e-6));
        assert_clearance(&l, &out, 1.0, 0.01);
    }

    #[test]
    fn offset_concave_shrink_rounds_reflex_corner() {
        let l = ell();
        let out = offset_polygon(&l, -1.0, 0.01);
        assert_eq!(out.len(), 1);
        let b = bbox(&out[0]);
        assert!((b.min.x - 1.0).abs() < 1e-9 && (b.max.x - 9.0).abs() < 1e-9, "{b:?}");
        // the reflex corner becomes an arc of radius 1 around (5, 5)
        let near: Vec<&P> = out[0].iter().filter(|p| (4.0..=5.0).contains(&p.x) && (4.0..=5.0).contains(&p.y)).collect();
        assert!(near.len() >= 4, "{:?}", out[0]);
        for p in near {
            assert!((p.dist(P::new(5.0, 5.0)) - 1.0).abs() < 1e-9);
        }
        assert_clearance(&l, &out, 1.0, 0.01);
    }

    #[test]
    fn offset_shrink_splits_at_a_neck() {
        // dumbbell: two 10x10 squares joined by a 2 mm wide bar
        let db = vec![
            P::new(0.0, 0.0),
            P::new(10.0, 0.0),
            P::new(10.0, 4.0),
            P::new(20.0, 4.0),
            P::new(20.0, 0.0),
            P::new(30.0, 0.0),
            P::new(30.0, 10.0),
            P::new(20.0, 10.0),
            P::new(20.0, 6.0),
            P::new(10.0, 6.0),
            P::new(10.0, 10.0),
            P::new(0.0, 10.0),
        ];
        let out = offset_polygon(&db, -1.5, 0.01);
        assert_eq!(out.len(), 2, "{out:?}");
        for l in &out {
            // 7x7 plus a small rounded bump where the bar was attached
            let a = signed_area(l);
            assert!(a > 49.0 && a < 49.5, "{a}");
        }
        assert_clearance(&db, &out, 1.5, 0.01);
        // a thinner cut keeps it in one piece
        assert_eq!(offset_polygon(&db, -0.5, 0.01).len(), 1);
    }

    #[test]
    fn offset_circle_stays_a_circle() {
        let n = 200;
        let circle: Vec<P> = (0..n)
            .map(|i| {
                let a = i as f64 / n as f64 * std::f64::consts::TAU;
                P::new(10.0 + a.cos() * 5.0, 10.0 + a.sin() * 5.0)
            })
            .collect();
        for d in [0.1, -0.1, 1.0, -1.0, -4.5] {
            let out = offset_polygon(&circle, d, 0.01);
            assert_eq!(out.len(), 1, "d={d}");
            // shallow turns use single miter points: no extra vertices
            assert_eq!(out[0].len(), n, "d={d}");
            for p in &out[0] {
                assert!((p.dist(P::new(10.0, 10.0)) - (5.0 + d)).abs() < 0.01, "d={d} {p:?}");
            }
        }
    }

    #[test]
    fn offset_spiky_star_shrink() {
        // concave star with sharp spikes: shrinking removes the thin spikes' tips
        let star: Vec<P> = (0..16)
            .map(|i| {
                let a = i as f64 / 16.0 * std::f64::consts::TAU;
                let r = if i % 2 == 0 { 10.0 } else { 3.0 };
                P::new(a.cos() * r, a.sin() * r)
            })
            .collect();
        for d in [-0.5, -1.0, 0.5, 2.0] {
            let out = offset_polygon(&star, d, 0.01);
            assert_eq!(out.len(), 1, "d={d}");
            assert_clearance(&star, &out, d, 0.01);
        }
        // inner vertices sit at r = 3, so the largest inscribed circle has radius 3
        let gone = offset_polygon(&star, -3.2, 0.01);
        assert!(gone.is_empty(), "{gone:?}");
    }

    #[test]
    fn winding() {
        let sq = rect(0.0, 0.0, 10.0, 10.0);
        let w = |p: P, poly: &[P]| Slabs::new(poly).winding(p);
        assert_eq!(w(P::new(5.0, 5.0), &sq), 1);
        let mut cw = sq.clone();
        cw.reverse();
        assert_eq!(w(P::new(5.0, 5.0), &cw), -1);
        assert_eq!(w(P::new(15.0, 5.0), &sq), 0);
        assert_eq!(w(P::new(5.0, 15.0), &sq), 0);
        // doubly wound loop
        let twice: Vec<P> = sq.iter().chain(sq.iter()).copied().collect();
        assert_eq!(w(P::new(5.0, 5.0), &twice), 2);
    }

    fn close(a: P, b: P) -> bool {
        a.dist(b) < 1e-9
    }

    #[test]
    fn transforms_compose_in_order() {
        // then_after applies the argument first
        let t = Affine::translate(10.0, 0.0).then_after(&Affine::scale(2.0, 2.0));
        assert!(close(t.apply(P::new(1.0, 1.0)), P::new(12.0, 2.0)));
        let t = Affine::scale(2.0, 2.0).then_after(&Affine::translate(10.0, 0.0));
        assert!(close(t.apply(P::new(1.0, 1.0)), P::new(22.0, 2.0)));
        assert_eq!(Affine::default(), Affine::IDENTITY);
    }

    #[test]
    fn rotation_is_counter_clockwise_with_y_up() {
        assert!(close(Affine::rotate_deg(90.0).apply(P::new(1.0, 0.0)), P::new(0.0, 1.0)));
        let r = Affine::rotate_about(90.0, P::new(1.0, 0.0));
        assert!(close(r.apply(P::new(1.0, 0.0)), P::new(1.0, 0.0)), "pivot must stay fixed");
        assert!(close(r.apply(P::new(2.0, 0.0)), P::new(1.0, 1.0)));
    }

    #[test]
    fn scale_about_keeps_pivot_fixed() {
        let s = Affine::scale_about(2.0, 3.0, P::new(1.0, 1.0));
        assert!(close(s.apply(P::new(1.0, 1.0)), P::new(1.0, 1.0)));
        assert!(close(s.apply(P::new(2.0, 2.0)), P::new(3.0, 4.0)));
    }

    #[test]
    fn singular_transform_has_no_inverse() {
        assert!(Affine::scale(0.0, 1.0).inverse().is_none());
        assert!(Affine::scale(2.0, 4.0).inverse().is_some());
    }

    #[test]
    fn bbox_basics() {
        let mut b = BBox::empty();
        assert!(b.is_empty());
        assert_eq!((b.width(), b.height()), (0.0, 0.0));
        b.union(&BBox::empty());
        assert!(b.is_empty(), "union with empty box is a no-op");
        b.add(P::new(2.0, -1.0));
        b.add(P::new(-2.0, 3.0));
        assert!(!b.is_empty());
        assert_eq!((b.width(), b.height()), (4.0, 4.0));
        assert_eq!(b.center(), P::new(0.0, 1.0));
        assert!(b.contains(P::new(2.0, 3.0)), "edges are inclusive");
        assert!(!b.contains(P::new(2.1, 0.0)));
        let inner = BBox::of_points(&[P::new(0.0, 0.0), P::new(1.0, 1.0)]);
        assert!(b.contains_box(&inner));
        assert!(!inner.contains_box(&b));
        let mut u = inner;
        u.union(&BBox::of_points(&[P::new(5.0, 5.0)]));
        assert_eq!(u.max, P::new(5.0, 5.0));
        assert_eq!(u.min, P::new(0.0, 0.0));
    }

    #[test]
    fn point_segment_distance() {
        let (a, b) = (P::new(0.0, 0.0), P::new(10.0, 0.0));
        assert!((dist_point_segment(P::new(5.0, 3.0), a, b) - 3.0).abs() < 1e-12);
        // beyond the end clamps to the endpoint
        assert!((dist_point_segment(P::new(13.0, 4.0), a, b) - 5.0).abs() < 1e-12);
        assert!((dist_point_segment(P::new(-3.0, 4.0), a, b) - 5.0).abs() < 1e-12);
        // degenerate segment
        assert!((dist_point_segment(P::new(3.0, 4.0), a, a) - 5.0).abs() < 1e-12);
    }

    #[test]
    fn pip_concave_and_degenerate() {
        assert!(!point_in_polygon(P::new(0.0, 0.0), &[P::new(-1.0, -1.0), P::new(1.0, 1.0)]));
        // L shape: notch at top right
        let l = [P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 5.0), P::new(5.0, 5.0), P::new(5.0, 10.0), P::new(0.0, 10.0)];
        assert!(point_in_polygon(P::new(2.0, 8.0), &l));
        assert!(point_in_polygon(P::new(8.0, 2.0), &l));
        assert!(!point_in_polygon(P::new(8.0, 8.0), &l));
    }
}
