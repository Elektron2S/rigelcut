//! Bounded local search on the greedy cut tour. Route units are individual
//! paths or complete rows of regular strokes.

use super::{
    ContourSeam, EST_ACCEL, EST_MAX_RATE, P, PathData, contour_len, move_time, project_contour_seam,
};

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Open(bool),
    Closed(ContourSeam),
}

#[derive(Clone, Copy)]
struct Tip {
    point: P,
    tangent: P,
    segment_mm: f64,
}

impl Tip {
    fn new(point: P, from: P, to: P) -> Self {
        let segment_mm = from.dist(to);
        let tangent = if segment_mm > 1e-9 {
            P::new((to.x - from.x) / segment_mm, (to.y - from.y) / segment_mm)
        } else {
            P::default()
        };
        Self {
            point,
            tangent,
            segment_mm,
        }
    }

    fn reversed(self) -> Self {
        Self {
            tangent: P::new(-self.tangent.x, -self.tangent.y),
            ..self
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Entry {
    pub(super) index: usize,
    pub(super) choice: Choice,
    enter: Tip,
    leave: Tip,
}

impl Entry {
    pub(super) fn new(index: usize, path: &PathData, choice: Choice) -> Self {
        let pts = &path.pts;
        let (enter, leave) = match choice {
            Choice::Open(_) => {
                let a = pts[0];
                let b = *pts.last().unwrap();
                let second = pts
                    .iter()
                    .copied()
                    .find(|&p| a.dist2(p) > 1e-18)
                    .unwrap_or(a);
                let penultimate = pts
                    .iter()
                    .rev()
                    .copied()
                    .find(|&p| b.dist2(p) > 1e-18)
                    .unwrap_or(b);
                (Tip::new(a, a, second), Tip::new(b, penultimate, b))
            }
            Choice::Closed(ContourSeam::Vertex(i)) => {
                let n = contour_len(pts);
                let p = pts[i];
                (
                    Tip::new(p, p, pts[(i + 1) % n]),
                    Tip::new(p, pts[(i + n - 1) % n], p),
                )
            }
            Choice::Closed(ContourSeam::Split { next, point }) => {
                let n = contour_len(pts);
                (
                    Tip::new(point, point, pts[next]),
                    Tip::new(point, pts[(next + n - 1) % n], point),
                )
            }
        };
        let mut entry = Self {
            index,
            choice,
            enter,
            leave,
        };
        if matches!(choice, Choice::Open(true)) {
            (entry.enter, entry.leave) = (leave.reversed(), enter.reversed());
        }
        entry
    }

    pub(super) fn exit(self) -> P {
        self.leave.point
    }

    fn flipped(self) -> Self {
        match self.choice {
            Choice::Open(reverse) => Self {
                choice: Choice::Open(!reverse),
                enter: self.leave.reversed(),
                leave: self.enter.reversed(),
                ..self
            },
            Choice::Closed(_) => self,
        }
    }
}

#[derive(Clone, Copy)]
struct Cost {
    cut_feed: f64,
}

impl Cost {
    fn junction(self, cut: Tip, tangent: P, speed: f64) -> f64 {
        let alignment = (cut.tangent.x * tangent.x + cut.tangent.y * tangent.y).clamp(-1.0, 1.0);
        let cut_speed = (cut.segment_mm * EST_ACCEL)
            .sqrt()
            .min(self.cut_feed / 60.0);
        // Approximate directional slowdown as the lost forward component of
        // the shared speed. This is not firmware-specific lookahead.
        (1.0 - alignment) * speed.min(cut_speed) / EST_ACCEL
    }

    fn between(self, from: Tip, to: Tip) -> f64 {
        let rapid = Tip::new(to.point, from.point, to.point);
        let d = rapid.segment_mm;
        if d < 1e-9 {
            if from.segment_mm == 0.0 || to.segment_mm == 0.0 {
                return 0.0;
            }
            return self.junction(to, from.tangent, (from.segment_mm * EST_ACCEL).sqrt());
        }
        // For rest-to-rest motion the peak is limited by either the speed
        // setting (trapezoid) or the available distance (triangle).
        let speed = (EST_ACCEL * d).sqrt().min(EST_MAX_RATE / 60.0);
        d / speed
            + speed / EST_ACCEL
            + self.junction(from, rapid.tangent, speed)
            + self.junction(to, rapid.tangent, speed)
    }

    fn split_extra(self, entry: Entry, path: &PathData) -> f64 {
        let Choice::Closed(ContourSeam::Split { next, .. }) = entry.choice else {
            return 0.0;
        };
        let n = contour_len(&path.pts);
        let time = |d| move_time(d, self.cut_feed, EST_MAX_RATE, EST_ACCEL);
        time(entry.enter.segment_mm) + time(entry.leave.segment_mm)
            - time(path.pts[next].dist(path.pts[(next + n - 1) % n]))
    }
}

const IMPROVEMENT: f64 = 1e-9; // seconds, to keep ties deterministic

pub(super) fn refine(
    paths: &[PathData],
    contains: &[Vec<usize>],
    units: &mut [Vec<Entry>],
    start: P,
    fixed_seam: bool,
    feed: f64,
    poll: &mut impl FnMut() -> bool,
) -> Option<()> {
    let start = Tip::new(start, start, start);
    let cost = Cost {
        cut_feed: if feed.is_finite() && feed > 0.0 {
            feed.min(EST_MAX_RATE)
        } else {
            EST_MAX_RATE
        },
    };
    let estimate =
        |tour: &[Vec<Entry>], poll: &mut _| estimated_route_time(tour, paths, start, cost, poll);
    let seed_time = estimate(units, poll)?;
    let seed = units.to_vec();
    let (passes, window) = if units.len() <= 256 { (3, 16) } else { (1, 4) };
    for _ in 0..passes {
        reorder(units, contains, start, cost, window, poll)?;
        let mut entries: Vec<_> = units.iter_mut().flatten().collect();
        orient(&mut entries, start, cost, poll)?;
        if !fixed_seam {
            tune_seams(&mut entries, paths, start, cost, poll)?;
            orient(&mut entries, start, cost, poll)?;
        }
    }
    // The interpreter doesn't model junctions. Don't trade a worse cycle
    // estimate for a directional improvement alone.
    if estimate(units, poll)? > seed_time + IMPROVEMENT {
        units.clone_from_slice(&seed);
    }
    Some(())
}

fn estimated_route_time(
    units: &[Vec<Entry>],
    paths: &[PathData],
    start: Tip,
    cost: Cost,
    poll: &mut impl FnMut() -> bool,
) -> Option<f64> {
    let mut position = start.point;
    let mut seconds = 0.0;
    for (i, entry) in units.iter().flatten().enumerate() {
        if i.is_multiple_of(256) && !poll() {
            return None;
        }
        seconds += move_time(
            position.dist(entry.enter.point),
            EST_MAX_RATE,
            EST_MAX_RATE,
            EST_ACCEL,
        ) + cost.split_extra(*entry, &paths[entry.index]);
        position = entry.exit();
    }
    Some(seconds)
}

fn reorder(
    units: &mut [Vec<Entry>],
    contains: &[Vec<usize>],
    start: Tip,
    cost: Cost,
    window: usize,
    poll: &mut impl FnMut() -> bool,
) -> Option<()> {
    for i in 0..units.len() {
        if i.is_multiple_of(32) && !poll() {
            return None;
        }
        let enter = |k: usize| units[k][0].enter;
        let leave = |k: usize| units[k].last().unwrap().leave;
        let before = |k: usize| if k == 0 { start } else { leave(k - 1) };
        let bridge = |from, k| units.get(k).map_or(0.0, |_| cost.between(from, enter(k)));
        let remove =
            bridge(before(i), i + 1) - cost.between(before(i), enter(i)) - bridge(leave(i), i + 1);
        let id = units[i][0].index;
        let mut best = (i, -IMPROVEMENT);
        for j in (i.saturating_sub(window)..i).rev() {
            // All members of a stroke row have the same dependencies, and
            // open paths cannot contain another unit.
            if contains[units[j][0].index].binary_search(&id).is_ok() {
                break;
            }
            let delta = remove + cost.between(before(j), enter(i)) + bridge(leave(i), j)
                - bridge(before(j), j);
            if delta < best.1 {
                best = (j, delta);
            }
        }
        for (j, crossed) in units.iter().enumerate().skip(i + 1).take(window) {
            if contains[id].binary_search(&crossed[0].index).is_ok() {
                break;
            }
            let delta = remove + cost.between(leave(j), enter(i)) + bridge(leave(i), j + 1)
                - bridge(leave(j), j + 1);
            if delta < best.1 {
                best = (j, delta);
            }
        }
        match best.0.cmp(&i) {
            std::cmp::Ordering::Less => units[best.0..=i].rotate_right(1),
            std::cmp::Ordering::Greater => units[i..=best.0].rotate_left(1),
            std::cmp::Ordering::Equal => {}
        }
        let k = best.0;
        if units[k].len() > 1 {
            let first = units[k][0];
            let last = *units[k].last().unwrap();
            let from = if k == 0 {
                start
            } else {
                units[k - 1].last().unwrap().leave
            };
            let after = |tip| {
                units
                    .get(k + 1)
                    .map_or(0.0, |row| cost.between(tip, row[0].enter))
            };
            let forward = cost.between(from, first.enter) + after(last.leave);
            // Reversing a row and flipping all strokes leaves its internal
            // cost unchanged; only the two external joins need comparing.
            let backward = cost.between(from, last.flipped().enter) + after(first.flipped().leave);
            if backward + IMPROVEMENT < forward {
                units[k].reverse();
                for entry in &mut units[k] {
                    *entry = entry.flipped();
                }
            }
        }
    }
    Some(())
}

/// Exact two-state DP for stroke directions with fixed row orders and seams.
fn orient(
    entries: &mut [&mut Entry],
    start: Tip,
    cost: Cost,
    poll: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut last = [start; 2];
    let mut scores = [0.0, f64::INFINITY];
    let mut parents = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        if i.is_multiple_of(256) && !poll() {
            return None;
        }
        let choices = [**entry, entry.flipped()];
        let mut parent = [0; 2];
        scores = [0, 1].map(|j| {
            let [a, b] = [0, 1].map(|k| scores[k] + cost.between(last[k], choices[j].enter));
            parent[j] = usize::from(b < a);
            if parent[j] == 0 { a } else { b }
        });
        last = choices.map(|candidate| candidate.leave);
        parents.push(parent);
    }
    let mut direction = usize::from(scores[1] < scores[0]);
    for (entry, parent) in entries.iter_mut().zip(parents).rev() {
        if direction == 1 {
            **entry = entry.flipped();
        }
        direction = parent[direction];
    }
    Some(())
}

fn tune_seams(
    entries: &mut [&mut Entry],
    paths: &[PathData],
    start: Tip,
    cost: Cost,
    poll: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut previous = start;
    for i in 0..entries.len() {
        if i.is_multiple_of(256) && !poll() {
            return None;
        }
        let current = *entries[i];
        if matches!(current.choice, Choice::Closed(_)) {
            let path = &paths[current.index];
            let next = entries.get(i + 1).map(|e| e.enter);
            let score = |entry: Entry| {
                cost.between(previous, entry.enter)
                    + next.map_or(0.0, |tip| cost.between(entry.leave, tip))
                    + cost.split_extra(entry, path)
            };
            let mut best = (score(current), current);
            let mut consider = |seam| {
                let candidate = Entry::new(current.index, path, Choice::Closed(seam));
                let seconds = score(candidate);
                if seconds + IMPROVEMENT < best.0 {
                    best = (seconds, candidate);
                }
            };
            let pts = &path.pts;
            let n = contour_len(pts);
            for j in 0..n {
                if j != 0 && j.is_multiple_of(256) && !poll() {
                    return None;
                }
                let k = (j + 1) % n;
                consider(ContourSeam::Vertex(j));
                consider(project_contour_seam(pts, j, k, previous.point).0);
                if let Some(tip) = next {
                    consider(project_contour_seam(pts, j, k, tip.point).0);
                    let midpoint = P::new(
                        (previous.point.x + tip.point.x) * 0.5,
                        (previous.point.y + tip.point.y) * 0.5,
                    );
                    consider(project_contour_seam(pts, j, k, midpoint).0);
                }
            }
            *entries[i] = best.1;
        }
        previous = entries[i].leave;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcode::{
        Emitter, JobOptions, Stats, containers_with, finish_tour, greedy_tour, interpret,
        order_contained_paths,
    };
    use crate::model::Settings;

    const FEED: f64 = 1_200.0;

    fn stroke(a: (f64, f64), b: (f64, f64)) -> PathData {
        PathData {
            pts: vec![P::new(a.0, a.1), P::new(b.0, b.1)],
            closed: false,
        }
    }

    fn square(x: f64, y: f64, side: f64) -> PathData {
        let a = P::new(x, y);
        PathData {
            pts: vec![
                a,
                P::new(x + side, y),
                P::new(x + side, y + side),
                P::new(x, y + side),
                a,
            ],
            closed: true,
        }
    }

    fn route(paths: Vec<PathData>, start: P, fixed: bool) -> Vec<(usize, PathData)> {
        let contains = containers_with(&paths, || true).unwrap();
        order_contained_paths(paths, contains, start, fixed, FEED, || true).unwrap()
    }

    #[test]
    fn relocation_cannot_cross_a_containment_dependency() {
        let start = P::default();
        let paths = vec![square(0.0, 0.0, 100.0), square(80.0, 80.0, 1.0)];
        let contains = containers_with(&paths, || true).unwrap();
        let seeded = greedy_tour(&paths, &contains, start, true, &mut || true).unwrap();
        let mut unconstrained = seeded.clone();
        refine(
            &paths,
            &[vec![], vec![]],
            &mut unconstrained,
            start,
            true,
            FEED,
            &mut || true,
        )
        .unwrap();
        assert_eq!(
            unconstrained[0][0].index, 0,
            "the cheaper illegal move is considered"
        );
        let routed = route(paths.clone(), start, true);
        assert_eq!(routed.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [1, 0]);
        for (i, path) in routed {
            assert_eq!(path.pts, paths[i].pts);
        }
    }

    #[test]
    fn seam_considers_outgoing_as_well_as_incoming_travel() {
        let paths = vec![square(20.0, 0.0, 10.0), stroke((19.0, 10.0), (0.0, 10.0))];
        let start = P::new(19.0, 4.0);
        let before = greedy_tour(&paths, &[vec![], vec![]], start, false, &mut || true).unwrap();
        assert_eq!(before[0][0].exit(), P::new(20.0, 4.0));
        let after = route(paths, start, false);
        assert_eq!(after[0].1.pts[0], P::new(20.0, 10.0));
        assert_eq!(after[0].1.pts.last(), after[0].1.pts.first());
    }

    #[test]
    fn routing_handles_empty_and_degenerate_geometry() {
        let start = P::default();
        assert!(route(Vec::new(), start, false).is_empty());
        let degenerate = PathData {
            pts: vec![start; 2],
            closed: true,
        };
        assert_eq!(route(vec![degenerate], start, false)[0].1.pts, [start; 2]);
        let collinear = PathData {
            pts: vec![start, P::new(1.0, 0.0), P::new(2.0, 0.0)],
            closed: false,
        };
        assert_eq!(
            route(vec![collinear], P::new(3.0, 0.0), false)[0].1.pts[0],
            P::new(2.0, 0.0)
        );
    }

    #[test]
    fn routing_honors_cancellation_and_does_not_emit_a_cyclic_tour() {
        let paths = vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 5.0)];
        let start = P::default();
        let contains = vec![vec![], vec![0]];
        let mut units = greedy_tour(&paths, &contains, start, false, &mut || true).unwrap();
        assert!(
            refine(
                &paths,
                &contains,
                &mut units,
                start,
                false,
                FEED,
                &mut || false
            )
            .is_none()
        );
        assert!(
            order_contained_paths(paths.clone(), contains, start, false, FEED, || false).is_none()
        );
        assert!(
            order_contained_paths(paths, vec![vec![1], vec![0]], start, false, FEED, || true)
                .is_none()
        );
    }

    fn workloads() -> Vec<(&'static str, Vec<PathData>)> {
        let grid = (0..5)
            .flat_map(|y| {
                (0..8).map(move |x| square(f64::from(x * 13 + (y % 2) * 4), f64::from(y * 16), 8.0))
            })
            .collect();
        let nested = (0..4)
            .flat_map(|y| {
                (0..5).flat_map(move |x| {
                    let (x, y) = (f64::from(x * 31), f64::from(y * 27));
                    [
                        square(x, y, 21.0),
                        square(x + 3.0, y + 4.0, 5.0),
                        square(x + 12.0, y + 12.0, 6.0),
                    ]
                })
            })
            .collect();
        let scattered: Vec<_> = (0..32)
            .map(|i| {
                let x = f64::from((i * 47) % 157);
                let y = f64::from((i * 31) % 73);
                stroke(
                    (x, y),
                    (x + f64::from(i % 9 + 1), y + f64::from(i % 11) - 5.0),
                )
            })
            .collect();
        let mixed = scattered
            .iter()
            .cloned()
            .chain(
                (0..12).map(|i| square(f64::from((i * 41) % 157), f64::from((i * 53) % 73), 10.0)),
            )
            .collect();
        let stroke_rows = (0..3)
            .flat_map(|row| {
                (0..15).map(move |i| {
                    let x = f64::from(i * 4 + 24 * row);
                    let y = f64::from(row * 39);
                    stroke((x, y), (x, y + f64::from((i * 7) % 19 + 3)))
                })
            })
            .collect();
        vec![
            ("Staggered parts grid", grid),
            ("Panels with two holes", nested),
            ("Scattered open strokes", scattered),
            ("Mixed cuts and strokes", mixed),
            ("Regular stroke rows", stroke_rows),
        ]
    }

    fn measure(route: Vec<(usize, PathData)>) -> Stats {
        let settings = Settings::default();
        let opts = JobOptions::default();
        let mut emitter = Emitter::new(&settings, &opts);
        emitter.line("G21");
        emitter.line("G90");
        emitter.set_mode("M3");
        for (_, path) in route {
            emitter.rapid(path.pts[0]);
            for &p in &path.pts[1..] {
                emitter.cut(p, 500, FEED);
            }
        }
        emitter.line("M5");
        interpret(&emitter.out, &settings, EST_MAX_RATE, EST_ACCEL).1
    }

    fn compare(paths: Vec<PathData>) -> (Stats, Stats) {
        let start = P::default();
        let mut contains = containers_with(&paths, || true).unwrap();
        contains.iter_mut().for_each(|c| c.sort_unstable());
        let before = greedy_tour(&paths, &contains, start, false, &mut || true).unwrap();
        let before = measure(finish_tour(paths.clone(), before));
        let after = measure(route(paths, start, false));
        (before, after)
    }

    #[test]
    fn optimized_routes_reduce_air_travel_and_estimated_time() {
        for (name, paths) in workloads() {
            let (before, after) = compare(paths);
            assert!(
                (before.cut_mm - after.cut_mm).abs() < 0.01,
                "{name}: cut length changed"
            );
            if name == "Regular stroke rows" {
                assert!(after.seconds <= before.seconds && after.rapid_mm <= before.rapid_mm);
                continue;
            }
            assert!(
                after.rapid_mm < before.rapid_mm,
                "{name}: {} -> {} mm",
                before.rapid_mm,
                after.rapid_mm
            );
            assert!(
                after.seconds < before.seconds,
                "{name}: {} -> {} s",
                before.seconds,
                after.seconds
            );
        }
    }

    #[test]
    #[ignore = "run explicitly to print the before/after benchmark table"]
    fn benchmark_path_optimization() {
        println!(
            "| Workload | Paths | Before air (mm) | After air (mm) | Air reduction | Before time (s) | After time (s) | Time reduction |"
        );
        println!("|---|---:|---:|---:|---:|---:|---:|---:|");
        for (name, paths) in workloads() {
            let count = paths.len();
            let (before, after) = compare(paths);
            let reduction = |a: f64, b: f64| (1.0 - b / a) * 100.0;
            println!(
                "| {name} | {count} | {:.2} | {:.2} | {:.2}% | {:.2} | {:.2} | {:.2}% |",
                before.rapid_mm,
                after.rapid_mm,
                reduction(before.rapid_mm, after.rapid_mm),
                before.seconds,
                after.seconds,
                reduction(before.seconds, after.seconds),
            );
        }
    }
}
