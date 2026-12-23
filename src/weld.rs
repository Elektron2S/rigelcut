//! Weld: boolean union of closed contours, so overlapping shapes (script
//! lettering, overlapping circles, ...) become one outline and every edge is
//! cut once.
//!
//! The polygon clipping itself is done by the `i_overlay` crate (integer
//! snapping, robust against collinear / touching / coincident edges). This
//! module decides *what* gets unioned:
//!
//! * **Holes.** For nonzero fills, use the object's original winding. Otherwise,
//!   a closed contour is a hole when it lies
//!   entirely inside an odd number of the object's other closed contours (the
//!   even-odd nesting rule also used for kerf offset). Contours
//!   that *cross* each other are never holes of each other — both are solid —
//!   so overlapping glyphs of a text span are merged instead of cancelling out
//!   (which a plain even-odd fill would do). Every object region is then
//!   oriented (solid CCW, hole CW) and all regions are combined with the
//!   non-zero rule, i.e. a point is inside the weld when it is inside at
//!   least one object region.
//! * **Open paths** are never changed.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::float::simplify::SimplifyShape;

use crate::geom::{BBox, P, dist_point_segment, point_in_polygon, signed_area};
use crate::model::PathData;

/// Outlines closer than this (mm) count as touching.
pub const TOUCH_EPS: f64 = 1e-4;

/// A closed contour without its repeated closing point and without
/// consecutive duplicates, or `None` when it encloses no area.
fn clean_loop(pts: &[P]) -> Option<Vec<P>> {
    let mut out: Vec<P> = Vec::with_capacity(pts.len());
    for &p in pts {
        if out.last().is_none_or(|q| q.dist(p) > 1e-9) {
            out.push(p);
        }
    }
    while out.len() > 1 && out[0].dist(*out.last().unwrap()) <= 1e-9 {
        out.pop();
    }
    (out.len() >= 3 && signed_area(&out).abs() > 1e-12).then_some(out)
}

/// `inner` lies entirely inside `outer`: every vertex is inside it or on its
/// outline (within `TOUCH_EPS`), and at least one is strictly inside.
fn fully_inside(inner: &[P], ib: &BBox, outer: &[P], ob: &BBox) -> bool {
    let grown = BBox { min: P::new(ob.min.x - TOUCH_EPS, ob.min.y - TOUCH_EPS), max: P::new(ob.max.x + TOUCH_EPS, ob.max.y + TOUCH_EPS) };
    if !grown.contains_box(ib) {
        return false;
    }
    let n = outer.len();
    let on_outline = |p: P| (0..n).any(|i| dist_point_segment(p, outer[i], outer[(i + 1) % n]) <= TOUCH_EPS);
    let mut strictly = false;
    for &p in inner {
        if point_in_polygon(p, outer) && !on_outline(p) {
            strictly = true;
        } else if !on_outline(p) {
            return false;
        }
    }
    strictly
}

/// The filled region of one object as oriented loops (solid CCW, holes CW).
/// Input loops must come from `clean_loop`.
fn orient_object(loops: &[Vec<P>]) -> Vec<Vec<P>> {
    let boxes: Vec<BBox> = loops.iter().map(|l| BBox::of_points(l.iter())).collect();
    loops
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let depth = (0..loops.len()).filter(|&j| j != i && fully_inside(l, &boxes[i], &loops[j], &boxes[j])).count();
            let want_ccw = depth % 2 == 0;
            let mut l = l.clone();
            if (signed_area(&l) > 0.0) != want_ccw {
                l.reverse();
            }
            l
        })
        .collect()
}

/// Union of oriented regions (non-zero rule). Result loops have no repeated
/// closing point; outer boundaries are CCW, holes CW.
fn union_oriented(loops: Vec<Vec<P>>) -> Vec<Vec<P>> {
    if loops.is_empty() {
        return Vec::new();
    }
    let input: Vec<Vec<[f64; 2]>> = loops.into_iter().map(|l| l.into_iter().map(|p| [p.x, p.y]).collect()).collect();
    let shapes = input.simplify_shape_as::<i64>(FillRule::NonZero);
    shapes
        .into_iter()
        .flatten()
        .map(|c| c.into_iter().map(|[x, y]| P::new(x, y)).collect::<Vec<P>>())
        .filter(|l| l.len() >= 3)
        .collect()
}

/// Weld whole objects (each given as its world-space paths): the union of
/// their closed contours as closed paths (closing point repeated, as the rest
/// of the app expects), followed by every open path unchanged. Closed
/// contours that enclose no area are dropped.
pub fn weld_objects(objects: &[Vec<PathData>]) -> Vec<PathData> {
    weld_with_fill_rules(objects.iter().map(|paths| (paths.as_slice(), false)))
}

/// Weld world-space paths, with a per-object flag for SVG nonzero fills.
pub fn weld_with_fill_rules<'a>(objects: impl IntoIterator<Item = (&'a [PathData], bool)>) -> Vec<PathData> {
    let mut oriented = Vec::new();
    let mut open = Vec::new();
    for (paths, nonzero_fill) in objects {
        let loops: Vec<Vec<P>> = paths.iter().filter(|p| p.closed).filter_map(|p| clean_loop(&p.pts)).collect();
        if nonzero_fill {
            // Normalize this region before mixing it with others, so their
            // original winding directions cannot cancel one another.
            oriented.extend(union_oriented(loops));
        } else {
            oriented.extend(orient_object(&loops));
        }
        open.extend(paths.iter().filter(|p| !p.closed).cloned());
    }
    let mut out: Vec<PathData> = union_oriented(oriented)
        .into_iter()
        .map(|mut pts| {
            pts.push(pts[0]);
            PathData { pts, closed: true }
        })
        .collect();
    out.extend(open);
    out
}

/// Number of closed contours with area in `paths` (to tell the user what a weld did).
pub fn closed_count(paths: &[PathData]) -> usize {
    paths.iter().filter(|p| p.closed && clean_loop(&p.pts).is_some()).count()
}

// ------------------------------------------------------------ layer weld

/// Distance between segments ab and cd (0 when they cross).
fn seg_dist(a: P, b: P, c: P, d: P) -> f64 {
    let orient = |p: P, q: P, r: P| (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x);
    let (o1, o2, o3, o4) = (orient(a, b, c), orient(a, b, d), orient(c, d, a), orient(c, d, b));
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0)) && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0)) {
        return 0.0;
    }
    dist_point_segment(a, c, d).min(dist_point_segment(b, c, d)).min(dist_point_segment(c, a, b)).min(dist_point_segment(d, a, b))
}

/// Do the outlines of closed loops `a` and `b` cross or touch (within `eps`)?
/// Sweep over x so long contours stay cheap.
fn outlines_touch(a: &[P], b: &[P], eps: f64) -> bool {
    struct Seg {
        p: P,
        q: P,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
        from_a: bool,
    }
    let segs = |l: &[P], from_a: bool| -> Vec<Seg> {
        (0..l.len())
            .map(|i| {
                let (p, q) = (l[i], l[(i + 1) % l.len()]);
                Seg { p, q, x0: p.x.min(q.x), x1: p.x.max(q.x), y0: p.y.min(q.y), y1: p.y.max(q.y), from_a }
            })
            .collect()
    };
    let mut all = segs(a, true);
    all.extend(segs(b, false));
    all.sort_by(|s, t| s.x0.total_cmp(&t.x0));
    let mut active: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
    for (i, s) in all.iter().enumerate() {
        for list in &mut active {
            list.retain(|&k| all[k].x1 >= s.x0 - eps);
        }
        let other = &active[s.from_a as usize];
        for &k in other {
            let t = &all[k];
            if t.y1 < s.y0 - eps || t.y0 > s.y1 + eps {
                continue;
            }
            if seg_dist(s.p, s.q, t.p, t.q) <= eps {
                return true;
            }
        }
        active[(!s.from_a) as usize].push(i);
    }
    false
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// "Weld before cutting" for a Line layer. `objects` = world paths per
/// object. Objects whose closed outlines cross or touch (directly or through
/// a chain of others) form a group, and each group whose outlines cross
/// anywhere — including an object crossing itself, e.g. overlapping letters
/// in one text span — is replaced by its union (`weld_objects`). Everything
/// else, in particular a shape lying inside another without touching it (a
/// cut-out), passes through untouched and in its original order, so a layer
/// with nothing overlapping produces exactly the same paths as without weld.
pub fn weld_layer(objects: Vec<Vec<PathData>>) -> Vec<PathData> {
    // closed loops with their owner
    let mut loops: Vec<(usize, Vec<P>, BBox)> = Vec::new();
    for (o, paths) in objects.iter().enumerate() {
        for p in paths.iter().filter(|p| p.closed) {
            if let Some(l) = clean_loop(&p.pts) {
                let b = BBox::of_points(&l);
                loops.push((o, l, b));
            }
        }
    }
    let n = objects.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut crossing = vec![false; n];
    // candidate pairs by bbox overlap (sweep on x)
    let mut order: Vec<usize> = (0..loops.len()).collect();
    order.sort_by(|&i, &j| loops[i].2.min.x.total_cmp(&loops[j].2.min.x));
    for (k, &i) in order.iter().enumerate() {
        let bi = loops[i].2;
        for &j in &order[k + 1..] {
            let bj = loops[j].2;
            if bj.min.x > bi.max.x + TOUCH_EPS {
                break;
            }
            if bj.min.y > bi.max.y + TOUCH_EPS || bj.max.y < bi.min.y - TOUCH_EPS {
                continue;
            }
            let (oi, oj) = (loops[i].0, loops[j].0);
            if !outlines_touch(&loops[i].1, &loops[j].1, TOUCH_EPS) {
                continue;
            }
            let (ri, rj) = (find(&mut parent, oi), find(&mut parent, oj));
            parent[ri] = rj;
            crossing[oi] = true;
            crossing[oj] = true;
        }
    }
    // group objects, remember whether any member crosses something
    let roots: Vec<usize> = (0..n).map(|o| find(&mut parent, o)).collect();
    let mut dirty = vec![false; n];
    for o in 0..n {
        if crossing[o] {
            dirty[roots[o]] = true;
        }
    }
    let mut out = Vec::new();
    let mut done = vec![false; n];
    let mut objects: Vec<Option<Vec<PathData>>> = objects.into_iter().map(Some).collect();
    for o in 0..n {
        let r = roots[o];
        if !dirty[r] {
            out.extend(objects[o].take().unwrap());
        } else if !done[r] {
            done[r] = true;
            let group: Vec<Vec<PathData>> = (o..n).filter(|&m| roots[m] == r).map(|m| objects[m].take().unwrap()).collect();
            out.extend(weld_objects(&group));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> PathData {
        let pts = vec![P::new(x0, y0), P::new(x1, y0), P::new(x1, y1), P::new(x0, y1), P::new(x0, y0)];
        PathData { pts, closed: true }
    }

    fn circle(cx: f64, cy: f64, r: f64, n: usize) -> PathData {
        let mut pts: Vec<P> = (0..n)
            .map(|i| {
                let a = i as f64 / n as f64 * std::f64::consts::TAU;
                P::new(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        pts.push(pts[0]);
        PathData { pts, closed: true }
    }

    /// Area of a weld result (holes count negative).
    fn area(paths: &[PathData]) -> f64 {
        paths.iter().filter(|p| p.closed).map(|p| signed_area(&p.pts)).sum()
    }

    fn closed(paths: &[PathData]) -> Vec<&PathData> {
        paths.iter().filter(|p| p.closed).collect()
    }

    #[test]
    fn two_overlapping_squares_become_one() {
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(5.0, 5.0, 15.0, 15.0)]]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((area(&out) - 175.0).abs() < 1e-6, "{}", area(&out));
        // 8 corners, closed, CCW
        assert_eq!(out[0].pts.len(), 9);
        assert_eq!(out[0].pts[0], *out[0].pts.last().unwrap());
        assert!(signed_area(&out[0].pts) > 0.0);
        // the perimeter (burn length) dropped from 80 to 60
        let len: f64 = out[0].pts.windows(2).map(|w| w[0].dist(w[1])).sum();
        assert!((len - 60.0).abs() < 1e-6, "{len}");
    }

    #[test]
    fn clockwise_input_is_handled() {
        let mut a = rect(0.0, 0.0, 10.0, 10.0);
        a.pts.reverse();
        let out = weld_objects(&[vec![a], vec![rect(5.0, 5.0, 15.0, 15.0)]]);
        assert_eq!(out.len(), 1);
        assert!((area(&out) - 175.0).abs() < 1e-6);
    }

    #[test]
    fn touching_edges_merge() {
        // shared full edge
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(10.0, 0.0, 20.0, 10.0)]]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((area(&out) - 200.0).abs() < 1e-6);
        assert_eq!(out[0].pts.len(), 5, "collinear points removed: {:?}", out[0].pts);
        // partly shared edge
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(10.0, 5.0, 20.0, 15.0)]]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((area(&out) - 200.0).abs() < 1e-6);
        // corners touching only: two outlines (a single point is no area)
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(10.0, 10.0, 20.0, 20.0)]]);
        assert!((area(&out) - 200.0).abs() < 1e-6);
    }

    #[test]
    fn contained_shape_disappears() {
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(2.0, 2.0, 8.0, 8.0)]]);
        assert_eq!(out.len(), 1);
        assert!((area(&out) - 100.0).abs() < 1e-6);
    }

    #[test]
    fn disjoint_shapes_stay_separate() {
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0)], vec![rect(20.0, 0.0, 30.0, 10.0)]]);
        assert_eq!(out.len(), 2);
        assert!((area(&out) - 200.0).abs() < 1e-6);
    }

    #[test]
    fn hole_crossed_by_another_shape() {
        // frame 0..30 with a 10..20 hole (one object, both loops CCW as in a
        // drawn SVG), and a bar crossing the hole from left to right.
        let frame = vec![rect(0.0, 0.0, 30.0, 30.0), rect(10.0, 10.0, 20.0, 20.0)];
        let bar = vec![rect(5.0, 13.0, 25.0, 17.0)];
        let out = weld_objects(&[frame, bar]);
        // the bar splits the hole into two holes: outer + 2 holes
        let c = closed(&out);
        assert_eq!(c.len(), 3, "{out:?}");
        let outer: Vec<_> = c.iter().filter(|p| signed_area(&p.pts) > 0.0).collect();
        assert_eq!(outer.len(), 1);
        assert!((signed_area(&outer[0].pts) - 900.0).abs() < 1e-6);
        // 900 - 100 + 10*4 (bar inside the hole)
        assert!((area(&out) - 840.0).abs() < 1e-6, "{}", area(&out));
        // the hole alone (frame only) is kept as a hole
        let out = weld_objects(&[vec![rect(0.0, 0.0, 30.0, 30.0), rect(10.0, 10.0, 20.0, 20.0)]]);
        assert!((area(&out) - 800.0).abs() < 1e-6);
        // a shape fully inside the hole stays an island
        let out = weld_objects(&[vec![rect(0.0, 0.0, 30.0, 30.0), rect(10.0, 10.0, 20.0, 20.0)], vec![rect(12.0, 12.0, 18.0, 18.0)]]);
        assert_eq!(closed(&out).len(), 3);
        assert!((area(&out) - 836.0).abs() < 1e-6, "{}", area(&out));
    }

    #[test]
    fn crossing_contours_of_one_object_are_both_solid() {
        // two overlapping glyph contours in the same object (one text span)
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0), rect(5.0, 5.0, 15.0, 15.0)]]);
        assert_eq!(out.len(), 1);
        assert!((area(&out) - 175.0).abs() < 1e-6);
    }

    #[test]
    fn open_paths_left_alone() {
        let line = PathData { pts: vec![P::new(0.0, 0.0), P::new(50.0, 50.0)], closed: false };
        let out = weld_objects(&[vec![rect(0.0, 0.0, 10.0, 10.0), line.clone()], vec![rect(5.0, 5.0, 15.0, 15.0)]]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].pts, line.pts);
        assert!(!out[1].closed);
    }

    #[test]
    fn fill_rules_leave_overlapping_and_collinear_open_paths_alone() {
        let nonzero = [
            PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0)], closed: false },
            PathData { pts: vec![P::new(0.0, 1.0), P::new(5.0, 1.0), P::new(10.0, 1.0)], closed: false },
        ];
        let evenodd = [
            PathData { pts: vec![P::new(5.0, 0.0), P::new(15.0, 0.0), P::new(15.0, 10.0)], closed: false },
        ];
        let out = weld_with_fill_rules([(&nonzero[..], true), (&evenodd[..], false)]);
        assert_eq!(out.len(), 3, "{out:?}");
        for (actual, original) in out.iter().zip(nonzero.iter().chain(&evenodd)) {
            assert!(!actual.closed);
            assert_eq!(actual.pts, original.pts);
        }
    }

    #[test]
    fn overlapping_circles() {
        let out = weld_objects(&[vec![circle(0.0, 0.0, 10.0, 256)], vec![circle(10.0, 0.0, 10.0, 256)]]);
        assert_eq!(out.len(), 1);
        // lens overlap of two r=10 circles at distance 10: 2r²acos(d/2r) - d/2·sqrt(4r²-d²)
        let lens = 2.0 * 100.0 * (0.5f64).acos() - 5.0 * (300.0f64).sqrt();
        let want = 2.0 * std::f64::consts::PI * 100.0 - lens;
        assert!((area(&out) - want).abs() < 0.2, "{} vs {want}", area(&out));
    }

    #[test]
    fn layer_weld_only_touches_crossing_groups() {
        let nested = vec![vec![rect(0.0, 0.0, 40.0, 40.0)], vec![rect(10.0, 10.0, 30.0, 30.0)]];
        // nothing crosses: identical output, same order
        let flat: Vec<PathData> = nested.iter().flatten().cloned().collect();
        let out = weld_layer(nested.clone());
        assert_eq!(out.len(), flat.len());
        for (a, b) in out.iter().zip(&flat) {
            assert_eq!(a.pts, b.pts);
        }
        // add two overlapping squares elsewhere: they merge, the nested pair stays
        let mut objs = nested;
        objs.push(vec![rect(50.0, 0.0, 60.0, 10.0)]);
        objs.push(vec![rect(55.0, 5.0, 65.0, 15.0)]);
        let out = weld_layer(objs);
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(out[0].pts, flat[0].pts);
        assert_eq!(out[1].pts, flat[1].pts);
        assert!((signed_area(&out[2].pts) - 175.0).abs() < 1e-6);
        // a single object crossing itself is welded too
        let out = weld_layer(vec![vec![rect(0.0, 0.0, 10.0, 10.0), rect(5.0, 5.0, 15.0, 15.0)]]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn outline_touch_detection() {
        let a = rect(0.0, 0.0, 10.0, 10.0).pts;
        let (a, b) = (&a[..4], rect(10.0, 2.0, 20.0, 8.0).pts);
        assert!(outlines_touch(a, &b[..4], TOUCH_EPS));
        assert!(!outlines_touch(a, &rect(10.1, 2.0, 20.0, 8.0).pts[..4], TOUCH_EPS));
        assert!(!outlines_touch(a, &rect(2.0, 2.0, 8.0, 8.0).pts[..4], TOUCH_EPS));
        assert!(outlines_touch(a, &rect(5.0, 5.0, 15.0, 15.0).pts[..4], TOUCH_EPS));
    }
}
