//! Job planning and G-code generation for laser mode (M3 constant power for
//! cut layers by default, M4 dynamic power for engraving),
//! plus a tiny G-code interpreter used for previews and time estimates.

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};

use crate::geom::{convex_hull, offset_polygon, point_in_polygon, segments_touch, signed_area, BBox, P};
use crate::model::{Dither, FrameShape, Layer, LayerMode, LeadKind, MachineOrigin, ObjKind, Object, PathData, Project, Seam, Settings, StartAnchor};

#[path = "path_opt.rs"]
mod path_opt;

/// Max rate (mm/min) and acceleration (mm/s²) the time estimate assumes; also used to
/// decide when a rapid jump over a blank gap pays off.
pub const EST_MAX_RATE: f64 = 18000.0;
pub const EST_ACCEL: f64 = 2000.0;

/// A G0 jump over a gap must beat crossing it at engrave speed by at least this (s).
const RAPID_MIN_SAVING: f64 = 0.005;

/// Time `interpret` charges for one straight move of `d` mm at `rate` mm/min.
fn move_time(d: f64, rate: f64, max_rate: f64, accel: f64) -> f64 {
    if d < 1e-9 {
        return 0.0;
    }
    (d / (rate.min(max_rate) / 60.0)).max(2.0 * (d / accel).sqrt())
}

#[derive(Default)]
pub struct JobOptions {
    /// Added to every coordinate (used for "start from current position").
    pub offset: P,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlannerNotice {
    CutFeaturesSkipped {
        layer_name: String,
        path_count: usize,
        path_limit: usize,
        lead_in: bool,
        overcut: bool,
    },
}

impl fmt::Display for PlannerNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CutFeaturesSkipped { layer_name, path_count, path_limit, lead_in, overcut } => {
                let features = match (lead_in, overcut) {
                    (true, true) => "lead-in and overcut",
                    (true, false) => "lead-in",
                    (false, true) => "overcut",
                    (false, false) => "cut features",
                };
                write!(f, "Layer {layer_name:?}: skipped {features} ({path_count} prepared paths; limit {path_limit}).")
            }
        }
    }
}

pub struct GeneratedJob {
    pub gcode: String,
    pub notices: Vec<PlannerNotice>,
}

/// Progress/cancel hook for [`generate_with`]: called with the fraction done
/// (0..=1); return `false` to abort.
pub type ProgressFn<'a> = &'a dyn Fn(f32) -> bool;

fn no_progress(_: f32) -> bool {
    true
}

struct Emitter<'a> {
    out: String,
    s_max: f64,
    offset: P,
    /// Bed corner the controller's (0, 0) is at, and the bed size it is measured against.
    origin: MachineOrigin,
    bed: (f64, f64),
    pos: Option<P>,
    feed: f64,
    s: i64,
    hook: ProgressFn<'a>,
    /// Work units (layer passes) finished / total, for the progress fraction.
    step: usize,
    steps: usize,
    cancelled: bool,
    rapid_gap_min: f64,
    /// Active laser mode line ("M3" / "M4").
    mode: &'static str,
}

fn fmt(v: f64) -> String {
    let mut s = format!("{:.3}", v);
    while s.contains('.') && (s.ends_with('0') || s.ends_with('.')) {
        s.pop();
    }
    if s == "-0" {
        s = "0".into();
    }
    s
}

/// A coordinate at the precision used in emitted G-code.
pub fn round_output_coordinate(v: f64) -> f64 {
    fmt(v).parse::<f64>().unwrap_or(v)
}

impl Emitter<'_> {
    fn new(settings: &Settings, opts: &JobOptions) -> Self {
        Emitter {
            out: String::new(),
            s_max: settings.s_max as f64,
            offset: opts.offset,
            origin: settings.machine_origin,
            bed: settings.bed(),
            pos: None,
            feed: -1.0,
            s: -1,
            hook: &no_progress,
            step: 0,
            steps: 1,
            cancelled: false,
            rapid_gap_min: settings.rapid_gap_min,
            mode: "",
        }
    }
    /// Report progress within the current work unit; false once cancelled.
    fn tick(&mut self, inner: f32) -> bool {
        if !self.cancelled {
            let f = (self.step as f32 + inner.clamp(0.0, 1.0)) / self.steps.max(1) as f32;
            self.cancelled = !(self.hook)(f);
        }
        !self.cancelled
    }
    /// Should a laser-off gap of `gap` mm inside a fill/image row be crossed with G0?
    /// Compares, with the same model `interpret` uses for the estimate, one S0 G1 move
    /// across the gap against overscan-out + G0 + overscan-in.
    fn rapid_pays(&self, layer: &Layer, gap: f64) -> bool {
        let os = layer.overscan.max(0.0);
        let jump = gap - 2.0 * os;
        if jump <= 1e-6 || gap < self.rapid_gap_min {
            return false;
        }
        let (max, acc) = (EST_MAX_RATE, EST_ACCEL);
        let crawl = move_time(gap, layer.speed, max, acc);
        let rapid = 2.0 * move_time(os, layer.speed, max, acc) + move_time(jump, max, max, acc);
        rapid + RAPID_MIN_SAVING < crawl
    }
    fn line(&mut self, l: &str) {
        self.out.push_str(l);
        self.out.push('\n');
    }
    /// Switch between M3 (constant) and M4 (dynamic) power, only on change.
    fn set_mode(&mut self, mode: &'static str) {
        if self.mode != mode {
            self.line(&format!("{mode} S0"));
            self.mode = mode;
            self.s = 0;
        }
    }
    fn power_s(&self, pct: f64) -> i64 {
        ((pct.clamp(0.0, 100.0) / 100.0) * self.s_max).round() as i64
    }
    /// Bed point -> controller coordinates (machine origin corner, then the start-from offset).
    /// `pos` and everything else in the emitters stays in bed space.
    fn machine(&self, p: P) -> P {
        let m = self.origin.to_machine(p, self.bed);
        P::new(m.x + self.offset.x, m.y + self.offset.y)
    }
    fn rapid(&mut self, p: P) {
        if self.pos.is_some_and(|q| q.dist(p) < 1e-4) {
            return;
        }
        let q = self.machine(p);
        // G0 runs at the controller's max rate; the laser is off in laser mode.
        self.line(&format!("G0 X{} Y{}", fmt(q.x), fmt(q.y)));
        self.pos = Some(p);
    }
    fn cut(&mut self, p: P, s: i64, feed: f64) {
        if self.pos.is_some_and(|q| q.dist(p) < 1e-4) {
            return;
        }
        let q = self.machine(p);
        let mut l = format!("G1 X{} Y{}", fmt(q.x), fmt(q.y));
        if s != self.s {
            let _ = write!(l, " S{}", s);
            self.s = s;
        }
        if (feed - self.feed).abs() > 1e-6 {
            let _ = write!(l, " F{}", fmt(feed));
            self.feed = feed;
        }
        self.line(&l);
        self.pos = Some(p);
    }
    /// Circular arc from the current position to `p` around `center`
    /// (`G3` = counter-clockwise, `G2` = clockwise, XY plane, incremental IJ).
    /// IJ is measured from the start point as it was written (rounded), so the
    /// start and end radii the controller sees agree to the output precision.
    fn arc(&mut self, p: P, center: P, ccw: bool, s: i64, feed: f64) {
        let Some(from) = self.pos else { return self.cut(p, s, feed) };
        if from.dist(p) < 1e-4 {
            return;
        }
        let f = self.machine(from);
        let (sx, sy) = (round_output_coordinate(f.x), round_output_coordinate(f.y));
        let q = self.machine(p);
        let c = self.machine(center);
        // mirroring exactly one axis turns a counter-clockwise arc clockwise
        let ccw = ccw != self.origin.mirrors();
        let mut l = format!("{} X{} Y{} I{} J{}", if ccw { "G3" } else { "G2" }, fmt(q.x), fmt(q.y), fmt(c.x - sx), fmt(c.y - sy));
        if s != self.s {
            let _ = write!(l, " S{}", s);
            self.s = s;
        }
        if (feed - self.feed).abs() > 1e-6 {
            let _ = write!(l, " F{}", fmt(feed));
            self.feed = feed;
        }
        self.line(&l);
        self.pos = Some(p);
    }
}

/// Generate the full job. Layers run in list order.
pub fn generate(project: &Project, settings: &Settings, opts: &JobOptions) -> String {
    generate_job(project, settings, opts).gcode
}

/// [`generate`] with a progress/cancel hook (called during cut planning, per
/// raster/fill row and per path). Returns `None` – never partial G-code – if the
/// hook returned `false`.
pub fn generate_with(project: &Project, settings: &Settings, opts: &JobOptions, progress: ProgressFn<'_>) -> Option<String> {
    generate_job_with(project, settings, opts, progress).map(|job| job.gcode)
}

/// Generate G-code and notices about the planner's decisions.
pub fn generate_job(project: &Project, settings: &Settings, opts: &JobOptions) -> GeneratedJob {
    generate_job_with(project, settings, opts, &no_progress).expect("generation without a cancel hook cannot be cancelled")
}

/// Like [`generate_job`] with a progress/cancel hook. Cancelled jobs return neither G-code nor notices.
pub fn generate_job_with(project: &Project, settings: &Settings, opts: &JobOptions, progress: ProgressFn<'_>) -> Option<GeneratedJob> {
    let mut e = Emitter::new(settings, opts);
    let mut notices = Vec::new();
    e.hook = progress;
    e.steps = project
        .layers
        .iter()
        .filter(|l| l.output && project.objects.iter().any(|o| o.layer == l.id))
        .map(|l| l.passes.max(1) as usize)
        .sum();
    e.line("; RigelCut job");
    e.line("G21");
    e.line("G90");
    e.set_mode("M4");
    for layer in &project.layers {
        if !layer.output {
            continue;
        }
        let objs: Vec<&Object> = project.objects.iter().filter(|o| o.layer == layer.id).collect();
        if objs.is_empty() {
            continue;
        }
        e.line(&format!("; Layer {} ({}) {}mm/min {}% x{}", layer.name, layer.mode.label(), fmt(layer.speed), fmt(layer.power), layer.passes));
        e.set_mode(if layer.mode.constant_power() { "M3" } else { "M4" });
        if layer.air_assist {
            e.line("M8");
        }
        let passes = layer.passes.max(1);
        let repeat_tabbed_route = passes > 1
            && layer.mode == LayerMode::Line
            && layer.seam == Seam::Nearest
            && !layer.tabs_on_last_passes_only
            && layer.tab_count > 0
            && layer.tab_width.is_finite()
            && layer.tab_width > 0.0;
        let mut repeat_route_start = None;
        let mut tab_count = layer.tab_count;
        for pass in 0..passes {
            if !e.tick(0.0) {
                return None;
            }
            match layer.mode {
                LayerMode::Line => {
                    let tabs = if !layer.tabs_on_last_passes_only || pass + 1 == passes { tab_count } else { 0 };
                    let arcs = settings.emit_arcs.then(|| arc_tolerance(settings.curve_tolerance));
                    let start = e.pos.unwrap_or_default();
                    let report = (pass == 0).then_some(&mut notices);
                    let placed_tabs = emit_lines(
                        &mut e,
                        layer,
                        &objs,
                        settings.curve_tolerance,
                        tabs,
                        arcs,
                        repeat_route_start,
                        report,
                    );
                    if pass == 0 && repeat_tabbed_route {
                        if placed_tabs {
                            repeat_route_start = Some(start);
                        } else {
                            // A later seam cannot leave a tab on a contour already cut without gaps.
                            tab_count = 0;
                        }
                    }
                }
                LayerMode::Mark => {
                    // Marking only scores the surface: cut-through features don't apply.
                    let mark = Layer { kerf_offset: 0.0, tab_count: 0, lead_in: 0.0, overcut: 0.0, ..layer.clone() };
                    let arcs = settings.emit_arcs.then(|| arc_tolerance(settings.curve_tolerance));
                    emit_lines(&mut e, &mark, &objs, settings.curve_tolerance, 0, arcs, None, None);
                }
                LayerMode::Fill => emit_fill(&mut e, layer, &objs),
                LayerMode::Image => emit_images(&mut e, layer, &objs),
            }
            e.step += 1;
        }
        if layer.air_assist {
            e.line("M9");
        }
    }
    e.line("M5");
    e.line("M9");
    if settings.return_to_origin {
        e.line(&format!("G0 X{} Y{}", fmt(opts.offset.x), fmt(opts.offset.y)));
    }
    if !e.tick(0.0) {
        return None;
    }
    Some(GeneratedJob { gcode: e.out, notices })
}

/// Offset that puts `anchor` of the job's bounding box at the head position
/// `head` (start from current position). `BottomLeft` gives `head - bbox.min`,
/// i.e. the behaviour from before anchors existed. Plain bed coordinates: see
/// [`placement_offset`] for a machine whose origin is not the front-left corner.
pub fn anchor_offset(bbox: &BBox, anchor: StartAnchor, head: P) -> P {
    let (fx, fy) = anchor.fractions();
    let a = bbox.at(fx, fy);
    P::new(head.x - a.x, head.y - a.y)
}

/// Like [`anchor_offset`] for the configured machine origin: `head` is the controller's
/// position and the offset is added to the job *after* it is mapped to controller
/// coordinates, so the anchor lands on the head and the job keeps its orientation on the bed.
pub fn placement_offset(bbox: &BBox, anchor: StartAnchor, head: P, settings: &Settings) -> P {
    if settings.machine_origin == MachineOrigin::BottomLeft {
        return anchor_offset(bbox, anchor, head);
    }
    let (fx, fy) = anchor.fractions();
    let a = settings.to_machine(bbox.at(fx, fy));
    P::new(head.x - a.x, head.y - a.y)
}

/// Closed outline traced by "Frame" (job coordinates, first point repeated
/// at the end). Box: bbox corners from `min` counter-clockwise. Hull: convex
/// hull of all output geometry; falls back to the box when the hull is
/// degenerate (fewer than 3 points, e.g. a single straight line).
pub fn frame_outline(project: &Project, shape: FrameShape) -> Vec<P> {
    outline(project.output_bbox(), shape, || project.output_points())
}

pub fn frame_outline_for_selection(project: &Project, ids: &BTreeSet<u64>, bb: BBox, shape: FrameShape) -> Vec<P> {
    outline(bb, shape, || project.selection_output_points(ids))
}

fn outline(bb: BBox, shape: FrameShape, points: impl FnOnce() -> Vec<P>) -> Vec<P> {
    if bb.is_empty() {
        return Vec::new();
    }
    let mut pts = match shape {
        FrameShape::Hull => convex_hull(&points()),
        FrameShape::Box => Vec::new(),
    };
    if pts.len() < 3 {
        pts = vec![bb.min, P::new(bb.max.x, bb.min.y), bb.max, P::new(bb.min.x, bb.max.y)];
    }
    pts.push(pts[0]);
    pts
}

/// Frame the job's bounding box. `settings.frame_power` 0 = laser off.
pub fn frame(bbox: &BBox, settings: &Settings, opts: &JobOptions) -> String {
    let corners = [bbox.min, P::new(bbox.max.x, bbox.min.y), bbox.max, P::new(bbox.min.x, bbox.max.y), bbox.min];
    frame_path(&corners, settings, opts)
}

/// Trace `pts` (job coordinates) at frame speed and frame power.
pub fn frame_path(pts: &[P], settings: &Settings, opts: &JobOptions) -> String {
    let mut e = Emitter::new(settings, opts);
    let s = e.power_s(settings.frame_power);
    e.line("G21");
    e.line("G90");
    e.line(if s > 0 { "M3 S0" } else { "M5" });
    if let Some((first, rest)) = pts.split_first() {
        e.rapid(*first);
        for c in rest {
            e.cut(*c, s, settings.frame_speed);
        }
    }
    e.line("M5");
    e.out
}

// ---------------------------------------------------------------- Line mode

/// Lead-in clearance still scans every other contour.
const CUT_FEATURE_PATH_LIMIT: usize = 4_000;

/// Returns whether this pass left any tab gaps.
///
/// Closed contours go through: kerf offset → seam (start point) → tabs →
/// lead-in / overcut. Open paths only get ordered. With `arc_tol` the finished
/// toolpath is then fitted with G2/G3 arcs (see `fit_arcs`), per run of moves
/// with the same laser state, so tabs and leads keep their exact ends.
#[allow(clippy::too_many_arguments)]
fn emit_lines(
    e: &mut Emitter,
    layer: &Layer,
    objs: &[&Object],
    tol: f64,
    tab_count: u32,
    arc_tol: Option<f64>,
    repeat_route_start: Option<P>,
    notices: Option<&mut Vec<PlannerNotice>>,
) -> bool {
    let mut paths: Vec<PathData> = if layer.weld {
        crate::weld::weld_layer(objs.iter().map(|o| o.world_paths()).collect())
    } else {
        objs.iter().flat_map(|o| o.world_paths()).collect()
    };
    paths.retain(|p| p.pts.len() >= 2);
    let start = repeat_route_start.unwrap_or_else(|| e.pos.unwrap_or_default());
    let mut poll = || e.tick(0.0);
    if layer.kerf_offset != 0.0 {
        let Some(offset) = apply_kerf_with(paths, layer.kerf_offset, tol, &mut poll) else {
            return false;
        };
        paths = offset;
    }
    let fixed_seam = layer.seam == Seam::LowerLeft;
    if fixed_seam {
        for p in paths.iter_mut().filter(|p| p.closed) {
            p.pts = seam_lower_left(&p.pts);
        }
    }
    let lead_in = if layer.lead_in.is_finite() { layer.lead_in.max(0.0) } else { 0.0 };
    let overcut = if layer.overcut.is_finite() { layer.overcut.max(0.0) } else { 0.0 };
    let requested = lead_in > 0.0 || overcut > 0.0;
    let leads = requested && paths.len() <= CUT_FEATURE_PATH_LIMIT;
    if let Some(notices) = notices
        && requested
        && !leads
        && paths.iter().any(|p| p.closed)
    {
        notices.push(PlannerNotice::CutFeaturesSkipped {
            layer_name: layer.name.clone(),
            path_count: paths.len(),
            path_limit: CUT_FEATURE_PATH_LIMIT,
            lead_in: lead_in > 0.0,
            overcut: overcut > 0.0,
        });
    }
    let Some(contains) = containers_with(&paths, &mut poll) else {
        return false;
    };
    let outer = if tab_count > 0 || leads { classify_outer_contours(&paths, &contains) } else { Vec::new() };
    // with a lead-in or overcut, keep tabs off the seam and the overcut stretch
    let keep_clear = if leads { overcut + layer.tab_width.max(0.0) } else { 0.0 };
    let obstacles: Vec<(BBox, Vec<P>)> = if lead_in > 0.0 && leads { paths.iter().map(|p| (BBox::of_points(&p.pts), p.pts.clone())).collect() } else { Vec::new() };
    let n = paths.len().max(1) as f32;
    let Some(ordered) = order_contained_paths(paths, contains, start, fixed_seam, layer.speed, poll) else {
        return false;
    };
    let s = e.power_s(layer.power);
    let mut placed_tabs = false;
    for (k, (i, p)) in ordered.into_iter().enumerate() {
        if !e.tick(k as f32 / n) {
            return false;
        }
        let closed = p.closed;
        let mut cut = if tab_count > 0 && outer[i] {
            let cut = add_tabs(&p.pts, tab_count, layer.tab_width, keep_clear);
            placed_tabs = placed_tabs || cut.burn.contains(&false);
            cut
        } else {
            CutPath::solid(p.pts)
        };
        if leads && closed {
            let others: Vec<&(BBox, Vec<P>)> = obstacles.iter().enumerate().filter(|&(j, _)| j != i).map(|(_, o)| o).collect();
            cut = add_lead(cut, !outer[i], lead_in, layer.lead_in_kind, overcut, tol, &others);
        }
        e.rapid(cut.pts[0]);
        let Some(arc_tol) = arc_tol else {
            for (q, burn) in cut.pts[1..].iter().zip(&cut.burn) {
                e.cut(*q, if *burn { s } else { 0 }, layer.speed);
            }
            continue;
        };
        let mut a = 0;
        while a < cut.burn.len() {
            let on = cut.burn[a];
            let b = a + cut.burn[a..].iter().take_while(|&&x| x == on).count();
            let power = if on { s } else { 0 };
            for m in fit_arcs(&cut.pts[a..=b], arc_tol) {
                match m {
                    Move::Line(q) => e.cut(q, power, layer.speed),
                    Move::Arc { end, center, ccw } => e.arc(end, center, ccw, power, layer.speed),
                }
            }
            a = b;
        }
    }
    placed_tabs
}

// ---------------------------------------------------------------- Arcs

/// Arc fitting tolerance for a curve tolerance: the same value (the flattened
/// polyline is already within it of the true curve), with a floor so rounding
/// to the 3-decimal output never dominates.
pub fn arc_tolerance(curve_tolerance: f64) -> f64 {
    if curve_tolerance.is_finite() { curve_tolerance.max(0.002) } else { 0.02 }
}

/// Arcs with a radius outside this range stay G1 moves (huge = practically
/// straight, controller precision issues; tiny = no gain, rounding dominates).
const ARC_R_MIN: f64 = 0.2;
const ARC_R_MAX: f64 = 2000.0;
/// At most a half circle per arc, so a full circle always becomes ≥ 2 arcs and
/// the centre is never ambiguous.
const ARC_MAX_SWEEP: f64 = std::f64::consts::PI;
/// An arc must replace at least this many polyline segments.
const ARC_MIN_SEGS: usize = 3;
/// How many points a run may grow while it is still too flat for an arc.
const ARC_FLAT_LOOKAHEAD: usize = 24;

/// One output move of a fitted toolpath.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    Line(P),
    /// Arc from the previous point to `end` around `center`.
    Arc { end: P, center: P, ccw: bool },
}

/// Circle through three points, None when (nearly) collinear.
fn circumcenter(a: P, b: P, c: P) -> Option<P> {
    let (bx, by, cx, cy) = (b.x - a.x, b.y - a.y, c.x - a.x, c.y - a.y);
    let d = 2.0 * (bx * cy - by * cx);
    let scale = (bx * bx + by * by).max(cx * cx + cy * cy);
    if d.abs() <= 1e-12 * scale.max(1e-12) {
        return None;
    }
    let (b2, c2) = (bx * bx + by * by, cx * cx + cy * cy);
    Some(P::new(a.x + (cy * b2 - by * c2) / d, a.y + (bx * c2 - cx * b2) / d))
}

/// Try one arc through `pts` (first to last point): the circle through the first,
/// middle and last point, accepted when every polyline segment stays within `tol`
/// of it (radial distance of both ends and of the segment's closest point to the
/// centre), all segments turn the same way around the centre, the sweep is at
/// most `ARC_MAX_SWEEP`, the radius is in range and the arc actually bulges
/// (sagitta > `tol`; flatter runs are left as lines).
///
/// `Err(true)` = too flat so far (straight, huge radius, tiny sagitta): a longer
/// run may still fit. `Err(false)` = not an arc and longer runs won't be either.
fn try_arc(pts: &[P], tol: f64) -> Result<(P, bool), bool> {
    let (a, m, b) = (pts[0], pts[pts.len() / 2], *pts.last().unwrap());
    let c = circumcenter(a, m, b).ok_or(true)?;
    let r = a.dist(c);
    if r > ARC_R_MAX {
        return Err(true);
    }
    if r < ARC_R_MIN {
        return Err(false);
    }
    let ccw = (m.x - a.x) * (b.y - m.y) - (m.y - a.y) * (b.x - m.x) > 0.0;
    let mut sweep = 0.0;
    let mut ang = (a.y - c.y).atan2(a.x - c.x);
    for w in pts.windows(2) {
        let (p, q) = (w[0], w[1]);
        if (q.dist(c) - r).abs() > tol || r - crate::geom::dist_point_segment(c, p, q) > tol {
            return Err(false);
        }
        let next = (q.y - c.y).atan2(q.x - c.x);
        let mut d = next - ang;
        if d > std::f64::consts::PI {
            d -= std::f64::consts::TAU;
        } else if d <= -std::f64::consts::PI {
            d += std::f64::consts::TAU;
        }
        if d == 0.0 || (d > 0.0) != ccw {
            return Err(false);
        }
        sweep += d.abs();
        ang = next;
    }
    if sweep > ARC_MAX_SWEEP * (1.0 + 1e-9) {
        return Err(false);
    }
    if r * (1.0 - (sweep / 2.0).cos()) <= tol {
        return Err(true);
    }
    Ok((c, ccw))
}

/// Replace runs of `pts` that lie on a circle (within `tol`) with arcs. Returns
/// the moves after `pts[0]`; every input point that ends a move is kept exactly,
/// so the path starts and ends where it did. Greedy: from each point, the longest
/// run (≥ `ARC_MIN_SEGS` segments) that `try_arc` accepts becomes one arc,
/// otherwise one straight move. A run that is only too flat keeps growing for
/// up to `ARC_FLAT_LOOKAHEAD` points. Consecutive duplicate points are dropped.
pub fn fit_arcs(pts: &[P], tol: f64) -> Vec<Move> {
    let mut v: Vec<P> = Vec::with_capacity(pts.len());
    for &q in pts {
        if v.last().is_none_or(|l: &P| l.dist(q) > 1e-9) {
            v.push(q);
        }
    }
    let mut out = Vec::with_capacity(v.len());
    let mut i = 0;
    while i + 1 < v.len() {
        let mut best = None;
        let mut j = i + ARC_MIN_SEGS;
        while j < v.len() {
            match try_arc(&v[i..=j], tol) {
                Ok(fit) => best = Some((j, fit)),
                Err(true) if best.is_none() && j - i < ARC_FLAT_LOOKAHEAD => {}
                Err(_) => break,
            }
            j += 1;
        }
        match best {
            Some((j, (center, ccw))) => {
                out.push(Move::Arc { end: v[j], center, ccw });
                i = j;
            }
            None => {
                out.push(Move::Line(v[i + 1]));
                i += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------- Seam & lead-in

/// Turning (radians) above which a vertex is a sharp corner for seam placement.
const SEAM_CORNER_TURN: f64 = 30.0 * std::f64::consts::PI / 180.0;
/// How far (mm) a lower-left seam moves off a sharp corner along the adjacent edge
/// (at most half that edge).
const SEAM_CORNER_SHIFT: f64 = 2.0;

/// Rotate a closed contour to start at its vertex nearest the lower-left corner
/// of its bounding box (first such vertex on ties). When that vertex is a sharp
/// corner the start moves `SEAM_CORNER_SHIFT` mm onto the longer adjacent edge
/// (the outgoing one on a tie), so the cut starts on a straight stretch.
/// Direction is kept; the result repeats its first point at the end.
pub fn seam_lower_left(pts: &[P]) -> Vec<P> {
    let mut v = pts.to_vec();
    while v.len() > 1 && v[0].dist(*v.last().unwrap()) < 1e-9 {
        v.pop();
    }
    let n = v.len();
    if n < 3 {
        return pts.to_vec();
    }
    let corner = BBox::of_points(&v).min;
    let mut k = 0;
    for (j, q) in v.iter().enumerate() {
        if q.dist2(corner) < v[k].dist2(corner) {
            k = j;
        }
    }
    let (prev, at, next) = (v[(k + n - 1) % n], v[k], v[(k + 1) % n]);
    let (li, lo) = (prev.dist(at), at.dist(next));
    let turn = {
        let (ux, uy, wx, wy) = (at.x - prev.x, at.y - prev.y, next.x - at.x, next.y - at.y);
        (ux * wy - uy * wx).atan2(ux * wx + uy * wy).abs()
    };
    let lerp = |a: P, b: P, d: f64, l: f64| P::new(a.x + (b.x - a.x) * d / l, a.y + (b.y - a.y) * d / l);
    let mut out = Vec::with_capacity(n + 2);
    if li > 1e-9 && lo > 1e-9 && turn > SEAM_CORNER_TURN && li.max(lo) >= 0.2 {
        if lo >= li {
            // start just after the corner, on the outgoing edge
            out.push(lerp(at, next, SEAM_CORNER_SHIFT.min(lo / 2.0), lo));
            out.extend((1..=n).map(|j| v[(k + j) % n]));
        } else {
            // start just before the corner, on the incoming edge
            out.push(lerp(at, prev, SEAM_CORNER_SHIFT.min(li / 2.0), li));
            out.extend((0..n).map(|j| v[(k + j) % n]));
        }
    } else {
        out.extend((0..n).map(|j| v[(k + j) % n]));
    }
    out.push(out[0]);
    out
}

/// Lead-in points for a closed contour `pts` (starting at `pts[0]`), from the
/// lead-in start up to but not including `pts[0]`. The lead-in lies on the scrap
/// side: outside an outer contour, inside a hole (`hole`). Straight = a line of
/// length `len` along the scrap-side normal (at a corner: the bisector of the
/// normals of the segments before and after `pts[0]`); Arc = a quarter
/// circle of radius `len` that joins the contour tangentially. Empty when the
/// contour is degenerate.
pub fn lead_in_points(pts: &[P], hole: bool, len: f64, kind: LeadKind, tol: f64) -> Vec<P> {
    let p0 = pts[0];
    let Some(&p1) = pts.iter().find(|q| q.dist(p0) > 1e-9) else { return Vec::new() };
    let area = signed_area(pts);
    if area.abs() < 1e-12 || len.is_nan() || len <= 0.0 {
        return Vec::new();
    }
    let l = p0.dist(p1);
    let t = P::new((p1.x - p0.x) / l, (p1.y - p0.y) / l);
    // left normal; the inside of a CCW contour is on the left
    let side = if (area > 0.0) == hole { 1.0 } else { -1.0 };
    let n = P::new(-t.y * side, t.x * side);
    match kind {
        LeadKind::Straight => {
            // at a corner, come in along the bisector of the two scrap-side normals
            let mut d = n;
            if let Some(&pp) = pts.iter().rev().find(|q| q.dist(p0) > 1e-9) {
                let li = pp.dist(p0);
                let ti = P::new((p0.x - pp.x) / li, (p0.y - pp.y) / li);
                let b = P::new(n.x - ti.y * side, n.y + ti.x * side);
                let bl = b.x.hypot(b.y);
                if bl > 1e-6 {
                    d = P::new(b.x / bl, b.y / bl);
                }
            }
            vec![P::new(p0.x + d.x * len, p0.y + d.y * len)]
        }
        LeadKind::Arc => {
            let c = P::new(p0.x + n.x * len, p0.y + n.y * len);
            let tol = tol.max(1e-3);
            let step = 2.0 * (1.0 - (tol / len).min(1.0)).acos();
            let steps = ((std::f64::consts::FRAC_PI_2 / step).ceil() as usize).clamp(2, 64);
            (0..steps)
                .map(|k| {
                    // angle in the (t, n) frame: 180° (lead-in start) to 270° (p0)
                    let a = std::f64::consts::PI * (1.0 + 0.5 * k as f64 / steps as f64);
                    let (sn, cs) = a.sin_cos();
                    P::new(c.x + len * (cs * t.x + sn * n.x), c.y + len * (cs * t.y + sn * n.y))
                })
                .collect()
        }
    }
}

/// Does the lead-in `lead` (ending at `pts[0]`) stay in the scrap: every lead
/// point on the scrap side of the contour, and no lead segment touching the
/// contour (apart from the two segments at the seam) or any other path?
fn lead_fits(lead: &[P], pts: &[P], hole: bool, others: &[&(BBox, Vec<P>)]) -> bool {
    if lead.iter().any(|&q| point_in_polygon(q, pts) != hole) {
        return false;
    }
    let mut segs: Vec<(P, P)> = lead.windows(2).map(|w| (w[0], w[1])).collect();
    segs.push((*lead.last().unwrap(), pts[0]));
    let m = pts.len();
    let own = pts.windows(2).enumerate().filter(|&(j, _)| j != 0 && j + 2 != m).map(|(_, w)| (w[0], w[1]));
    let own_ok = own.clone().all(|(c, d)| segs.iter().all(|&(a, b)| !segments_touch(a, b, c, d)));
    if !own_ok {
        return false;
    }
    let mut lb = BBox::of_points(lead);
    lb.add(pts[0]);
    others.iter().filter(|(b, _)| b.max.x >= lb.min.x && b.min.x <= lb.max.x && b.max.y >= lb.min.y && b.min.y <= lb.max.y).all(|(_, o)| {
        o.windows(2).all(|w| segs.iter().all(|&(a, b)| !segments_touch(a, b, w[0], w[1])))
    })
}

/// The lead-in / overcut step for one closed contour (after tabs): prepend a
/// burning lead-in from the scrap side (tried at `lead_in`, then ½ and ¼ of it
/// where it does not fit; dropped if none fits) and append an overcut that
/// re-runs the first `overcut` mm of the contour with the same burn flags (so it
/// never cuts through a tab). `others` = the layer's other paths with their boxes,
/// which the lead-in must not touch.
pub fn add_lead(mut cut: CutPath, hole: bool, lead_in: f64, kind: LeadKind, overcut: f64, tol: f64, others: &[&(BBox, Vec<P>)]) -> CutPath {
    if cut.pts.len() < 3 {
        return cut;
    }
    if cut.pts[0].dist(*cut.pts.last().unwrap()) > 1e-9 {
        cut.pts.push(cut.pts[0]);
        cut.burn.push(true);
    }
    if overcut > 0.0 {
        let total: f64 = cut.pts.windows(2).map(|w| w[0].dist(w[1])).sum();
        let mut left = overcut.min(total);
        let mut add_pts = Vec::new();
        let mut add_burn = Vec::new();
        for (w, &b) in cut.pts.windows(2).zip(&cut.burn) {
            let d = w[0].dist(w[1]);
            if d < 1e-12 {
                continue;
            }
            if d >= left {
                add_pts.push(P::new(w[0].x + (w[1].x - w[0].x) * left / d, w[0].y + (w[1].y - w[0].y) * left / d));
                add_burn.push(b);
                break;
            }
            add_pts.push(w[1]);
            add_burn.push(b);
            left -= d;
        }
        cut.pts.extend(add_pts);
        cut.burn.extend(add_burn);
    }
    if lead_in > 0.0 {
        // the closed loop itself (without the overcut) for the scrap-side tests
        let m = cut.pts.len() - cut.pts.iter().rev().position(|q| q.dist(cut.pts[0]) < 1e-9).unwrap_or(0);
        let lead = [1.0, 0.5, 0.25].iter().map(|f| lead_in_points(&cut.pts[..m], hole, lead_in * f, kind, tol)).find(|l| !l.is_empty() && lead_fits(l, &cut.pts[..m], hole, others));
        if let Some(lead) = lead {
            let k = lead.len();
            cut.pts.splice(0..0, lead);
            cut.burn.splice(0..0, std::iter::repeat_n(true, k));
        }
    }
    cut
}

// ---------------------------------------------------------------- Tabs

/// A Line-mode toolpath ready to emit: `burn[i]` says whether the move from
/// `pts[i]` to `pts[i + 1]` fires the laser (false = a tab, run at S0 with G1
/// so the motion stays continuous).
#[derive(Clone, Debug, PartialEq)]
pub struct CutPath {
    pub pts: Vec<P>,
    pub burn: Vec<bool>,
}

impl CutPath {
    /// Every move burns (no tabs).
    pub fn solid(pts: Vec<P>) -> Self {
        let burn = vec![true; pts.len().saturating_sub(1)];
        CutPath { pts, burn }
    }
}

/// `result[i]` = path `i` is a closed outer contour (even nesting depth: a part's
/// outline or an island inside a hole), i.e. one that may get tabs.
fn classify_outer_contours(paths: &[PathData], contains: &[Vec<usize>]) -> Vec<bool> {
    contains.iter().zip(paths).map(|(c, p)| p.closed && c.len() % 2 == 0).collect()
}

/// Turning (radians) at a vertex above which the vertex counts as a corner when
/// summed over a tab's window.
const TAB_CORNER_TURN: f64 = 30.0 * std::f64::consts::PI / 180.0;

/// Tab positions on a closed contour, as sorted, non-overlapping arc-length
/// intervals `(start, end)` measured from `pts[0]` (closing point optional).
///
/// `count` tabs of length `width` are spaced evenly by arc length, centred
/// between evenly spaced slots so none straddles the start point. The count is
/// reduced so tabs cover at most a third of the contour (none at all below
/// 3 × `width`). Each tab may slide up to `(spacing - 2·width) / 2` to the spot
/// with the least turning in and right around it, so tabs move off corners onto
/// straight stretches; on uniformly curved contours (circles) they stay put.
///
/// `keep_clear` > 0 keeps every tab at least that far (along the contour) from
/// the start point on both sides; a tab with no allowed spot is left out.
pub fn tab_intervals(pts: &[P], count: u32, width: f64, keep_clear: f64) -> Vec<(f64, f64)> {
    if count == 0 || width.is_nan() || width <= 0.0 || width.is_infinite() {
        return Vec::new();
    }
    // distinct vertices with their arc-length position, without the closing point
    let mut v: Vec<(P, f64)> = Vec::with_capacity(pts.len());
    let mut pos = 0.0;
    for &q in pts {
        if let Some(&(last, lp)) = v.last() {
            let d = last.dist(q);
            if d < 1e-9 {
                continue;
            }
            pos = lp + d;
        }
        v.push((q, pos));
    }
    let len = match v.last() {
        Some(&(last, lp)) => {
            let total = lp + last.dist(v[0].0);
            if last.dist(v[0].0) < 1e-9 {
                v.pop();
            }
            total
        }
        None => 0.0,
    };
    if v.len() < 3 {
        return Vec::new();
    }
    let n = (count as f64).min((len / (3.0 * width)).floor()) as usize;
    if n == 0 {
        return Vec::new();
    }
    // corner turning at each vertex, as sorted positions over three laps
    // (so windows reaching past either end of the loop need no special case)
    let k = v.len();
    let mut corners: Vec<(f64, f64)> = Vec::with_capacity(3 * k);
    for lap in [-1.0, 0.0, 1.0] {
        for j in 0..k {
            let (a, b, c) = (v[(j + k - 1) % k].0, v[j].0, v[(j + 1) % k].0);
            let (ux, uy, wx, wy) = (b.x - a.x, b.y - a.y, c.x - b.x, c.y - b.y);
            let turn = (ux * wy - uy * wx).atan2(ux * wx + uy * wy).abs();
            corners.push((v[j].1 + lap * len, turn));
        }
    }
    let mut prefix = Vec::with_capacity(corners.len() + 1);
    prefix.push(0.0);
    for c in &corners {
        prefix.push(prefix.last().unwrap() + c.1);
    }
    let turning = |a: f64, b: f64| {
        let i = corners.partition_point(|c| c.0 < a);
        let j = corners.partition_point(|c| c.0 <= b);
        if j > i { prefix[j] - prefix[i] } else { 0.0 }
    };
    let spacing = len / n as f64;
    let max_shift = ((spacing - 2.0 * width) / 2.0).max(0.0);
    let step = (width / 4.0).max(max_shift / 200.0).max(1e-3);
    let steps = (max_shift / step).floor() as i64;
    let half = width / 2.0;
    let margin = width / 2.0;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let ideal = spacing * (i as f64 + 0.5);
        let mut best = (f64::INFINITY, 0.0f64);
        for m in 0..=2 * steps {
            // 0, +1, -1, +2, -2, ... so ties keep the smallest shift
            let k = if m % 2 == 1 { (m + 1) / 2 } else { -(m / 2) };
            let c = ideal + k as f64 * step;
            if keep_clear > 0.0 && (c - half < keep_clear || c + half > len - keep_clear) {
                continue;
            }
            let t = turning(c - half - margin, c + half + margin);
            let score = if t < TAB_CORNER_TURN { 0.0 } else { t };
            if score < best.0 - 1e-9 {
                best = (score, c);
            }
        }
        if best.0.is_finite() {
            out.push((best.1 - half, best.1 + half));
        }
    }
    out
}

/// The tab step for one closed outer contour: split `pts` at the tab boundaries
/// from `tab_intervals` and mark the moves inside tabs as laser-off. The path
/// keeps its start point and direction, so it composes with any step that runs
/// before it (kerf offset, ordering) or after it (lead-ins).
pub fn add_tabs(pts: &[P], count: u32, width: f64, keep_clear: f64) -> CutPath {
    let tabs = tab_intervals(pts, count, width, keep_clear);
    if tabs.is_empty() {
        return CutPath::solid(pts.to_vec());
    }
    let mut pts = pts.to_vec();
    if pts[0].dist(*pts.last().unwrap()) > 1e-9 {
        pts.push(pts[0]);
    }
    // (position, laser on after it)
    let bounds: Vec<(f64, bool)> = tabs.iter().flat_map(|&(a, b)| [(a, false), (b, true)]).collect();
    let mut out = CutPath { pts: vec![pts[0]], burn: Vec::with_capacity(pts.len() + bounds.len()) };
    let push = |out: &mut CutPath, q: P, on: bool| {
        if out.pts.last().unwrap().dist(q) > 1e-9 {
            out.pts.push(q);
            out.burn.push(on);
        }
    };
    let (mut on, mut bi, mut pos) = (true, 0, 0.0);
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let d = a.dist(b);
        let end = pos + d;
        while bi < bounds.len() && bounds[bi].0 < end {
            let t = ((bounds[bi].0 - pos) / d).clamp(0.0, 1.0);
            push(&mut out, P::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t), on);
            on = bounds[bi].1;
            bi += 1;
        }
        push(&mut out, b, on);
        pos = end;
    }
    out
}

/// Kerf compensation for a Line layer: offset every closed path by `kerf` mm,
/// outward for outer contours and inward for holes, so parts come out to size.
/// A path is a hole when an odd number of closed paths contain it (same
/// containment test as cut ordering). Open paths are returned unchanged.
/// Contours that a shrink collapses are dropped; a pinched one may split in two.
fn apply_kerf_with(paths: Vec<PathData>, kerf: f64, tol: f64, mut poll: impl FnMut() -> bool) -> Option<Vec<PathData>> {
    let containers = containers_with(&paths, &mut poll)?;
    let mut out = Vec::with_capacity(paths.len());
    for (p, around) in paths.into_iter().zip(containers) {
        if !poll() {
            return None;
        }
        if !p.closed {
            out.push(p);
            continue;
        }
        let d = if around.len() % 2 == 0 { kerf } else { -kerf };
        for mut pts in offset_polygon(&p.pts, d, tol) {
            pts.push(pts[0]);
            out.push(PathData { pts, closed: true });
        }
    }
    Some(out)
}

/// Bounding-volume hierarchy over closed contours. Each node bounds its slice
/// of contour indices, split in half by alternating x/y coordinates.
struct ContainmentNode {
    bounds: BBox,
    children: Option<Box<[Self; 2]>>,
}

impl ContainmentNode {
    fn build(ids: &mut [usize], boxes: &[BBox], split_x: bool, checkpoint: &mut impl FnMut() -> Option<()>) -> Option<Self> {
        checkpoint()?;
        let mut bounds = BBox::empty();
        if ids.len() <= 8 {
            for &id in ids.iter() {
                bounds.union(&boxes[id]);
            }
            return Some(Self { bounds, children: None });
        }
        let mid = ids.len() / 2;
        let coord = |id: usize| if split_x { boxes[id].min.x } else { boxes[id].min.y };
        ids.select_nth_unstable_by(mid, |&a, &b| coord(a).total_cmp(&coord(b)));
        let (left, right) = ids.split_at_mut(mid);
        let children = Box::new([Self::build(left, boxes, !split_x, checkpoint)?, Self::build(right, boxes, !split_x, checkpoint)?]);
        bounds.union(&children[0].bounds);
        bounds.union(&children[1].bounds);
        Some(Self { bounds, children: Some(children) })
    }

    fn visit(
        &self,
        ids: &[usize],
        inner: &BBox,
        boxes: &[BBox],
        tolerance: f64,
        checkpoint: &mut impl FnMut() -> Option<()>,
        candidate: &mut impl FnMut(usize),
    ) -> Option<()> {
        checkpoint()?;
        let contains = |outer: &BBox| {
            inner.min.x >= outer.min.x - tolerance
                && inner.min.y >= outer.min.y - tolerance
                && inner.max.x <= outer.max.x + tolerance
                && inner.max.y <= outer.max.y + tolerance
        };
        if contains(&self.bounds) {
            if let Some(children) = &self.children {
                let (left, right) = ids.split_at(ids.len() / 2);
                children[0].visit(left, inner, boxes, tolerance, checkpoint, candidate)?;
                children[1].visit(right, inner, boxes, tolerance, checkpoint, candidate)?;
            } else {
                for &j in ids {
                    if contains(&boxes[j]) {
                        candidate(j);
                    }
                }
            }
        }
        Some(())
    }
}

const CONTAINMENT_EDGE_EPS: f64 = 1e-9;

fn open_enters_contour(pts: &[P], contour: &[P]) -> bool {
    let first = pts[0];
    let Some(&next) = pts[1..].iter().find(|p| p.dist2(first) > 1e-18) else {
        return false;
    };
    let probe = P::new((first.x + next.x) * 0.5, (first.y + next.y) * 0.5);
    point_in_polygon(probe, contour)
        && contour
            .iter()
            .zip(contour.iter().cycle().skip(1))
            .any(|(&a, &b)| crate::geom::dist_point_segment(first, a, b) <= CONTAINMENT_EDGE_EPS)
}

/// `result[i]` = indices of the closed paths that contain path `i` (bbox test,
/// then its first point inside or an open stroke entering from the boundary;
/// for identical boxes the higher index is outside).
fn containers_with(paths: &[PathData], mut poll: impl FnMut() -> bool) -> Option<Vec<Vec<usize>>> {
    let mut work = 0usize;
    let mut checkpoint = || {
        let keep_going = !work.is_multiple_of(256) || poll();
        work += 1;
        keep_going.then_some(())
    };
    let mut boxes = Vec::with_capacity(paths.len());
    let mut closed = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        checkpoint()?;
        let bbox = BBox::of_points(&p.pts);
        if p.closed && !bbox.is_empty() {
            closed.push(i);
        }
        boxes.push(bbox);
    }
    let mut contains = vec![Vec::new(); paths.len()];
    if closed.is_empty() {
        return Some(contains);
    }
    let root = ContainmentNode::build(&mut closed, &boxes, true, &mut checkpoint)?;
    for (i, p) in paths.iter().enumerate() {
        let Some(&first) = p.pts.first() else {
            continue;
        };
        let tolerance = if p.closed { 0.0 } else { CONTAINMENT_EDGE_EPS };
        root.visit(&closed, &boxes[i], &boxes, tolerance, &mut checkpoint, &mut |j| {
            let contour = &paths[j].pts;
            let inside = if boxes[i] == boxes[j] {
                i < j
            } else {
                point_in_polygon(first, contour)
                    || (!p.closed && open_enters_contour(&p.pts, contour))
            };
            if inside {
                contains[i].push(j);
            }
        })?;
    }
    Some(contains)
}

const STROKE_EPS: f64 = 0.005; // mm, for straightness and the common baseline
const PARALLEL_EPS: f64 = 1e-5; // radians

fn stroke_angle(path: &PathData) -> Option<f64> {
    if path.closed {
        return None;
    }
    let a = path.pts[0];
    let b = *path.pts.last()?;
    let length = a.dist(b);
    if !length.is_finite() || length <= 2.0 * STROKE_EPS {
        return None;
    }
    let (dx, dy) = ((b.x - a.x) / length, (b.y - a.y) / length);
    let mut previous = 0.0;
    for p in &path.pts[1..] {
        let (x, y) = (p.x - a.x, p.y - a.y);
        let along = x * dx + y * dy;
        if (x * dy - y * dx).abs() > STROKE_EPS
            || !along.is_finite()
            || along < previous - STROKE_EPS
            || along > length + STROKE_EPS
        {
            return None;
        }
        previous = along;
    }
    Some(dy.atan2(dx).rem_euclid(std::f64::consts::PI))
}

/// Find rows of at least three parallel strokes with endpoints on the same
/// baseline, extending to the same side, at regular intervals. The row order is
/// geometric, not file order. Only strokes with identical containers can form
/// one routing unit. Prefer longer rows if a stroke has two possible baselines.
fn regular_stroke_groups(
    paths: &[PathData],
    contains: &[Vec<usize>],
    poll: &mut impl FnMut() -> bool,
) -> Option<Vec<Vec<usize>>> {
    use std::f64::consts::PI;

    let mut strokes = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        if i.is_multiple_of(256) && !poll() {
            return None;
        }
        if let Some(angle) = stroke_angle(path) {
            strokes.push((i, angle));
        }
    }
    strokes.sort_by(|a, b| a.1.total_cmp(&b.1));
    // Angles are undirected: cut the circle at the largest gap so parallel
    // strokes on either side of 0 radians can land in the same cohort.
    if let Some(cut) = (0..strokes.len()).max_by(|&i, &j| {
        let gap = |k: usize| {
            if k == 0 {
                PI + strokes[0].1 - strokes.last().unwrap().1
            } else {
                strokes[k].1 - strokes[k - 1].1
            }
        };
        gap(i).total_cmp(&gap(j))
    }) {
        strokes.rotate_left(cut);
    }
    let mut candidates = Vec::new();
    let mut remaining = &strokes[..];
    while remaining.len() >= 3 {
        if !poll() {
            return None;
        }
        let angle = remaining[0].1;
        let end = remaining.partition_point(|&(_, a)| (a - angle).rem_euclid(PI) <= PARALLEL_EPS);
        let mut parallel = remaining[..end].to_vec();
        remaining = &remaining[end..];
        if parallel.len() < 3 {
            continue;
        }
        parallel.sort_by(|a, b| contains[a.0].cmp(&contains[b.0]));
        let (sin, cos) = angle.sin_cos();
        let baseline = |p: P| p.x * cos + p.y * sin;
        let across = |p: P| p.y * cos - p.x * sin;
        for cohort in parallel.chunk_by(|a, b| contains[a.0] == contains[b.0]) {
            if cohort.len() < 3 {
                continue;
            }
            for high_end in [false, true] {
                let mut ends: Vec<_> = cohort
                    .iter()
                    .map(|&(i, _)| {
                        let pts = &paths[i].pts;
                        let (a, b) = (pts[0], *pts.last().unwrap());
                        let p = if (baseline(a) > baseline(b)) == high_end {
                            a
                        } else {
                            b
                        };
                        (i, baseline(p), across(p))
                    })
                    .collect();
                ends.sort_by(|a, b| a.1.total_cmp(&b.1));
                let mut ends = &mut ends[..];
                while let Some(&(_, reference, _)) = ends.first() {
                    let n = ends.partition_point(|&(_, b, _)| b - reference <= STROKE_EPS);
                    let (row, rest) = ends.split_at_mut(n);
                    ends = rest;
                    if row.len() < 3 {
                        continue;
                    }
                    row.sort_by(|a, b| a.2.total_cmp(&b.2));
                    let mut first = 0;
                    while first + 2 < row.len() {
                        let pitch = row[first + 1].2 - row[first].2;
                        let tolerance = (pitch * 0.02).max(STROKE_EPS);
                        if pitch > 2.0 * STROKE_EPS {
                            let mut last = first + 2;
                            while last < row.len()
                                && (row[last].2 - row[last - 1].2 - pitch).abs() <= tolerance
                            {
                                last += 1;
                            }
                            if last > first + 2 {
                                candidates
                                    .push(row[first..last].iter().map(|e| e.0).collect::<Vec<_>>());
                                first = last;
                                continue;
                            }
                        }
                        first += 1;
                    }
                }
            }
        }
    }
    candidates.sort_by_key(|row| std::cmp::Reverse(row.len()));
    let mut assigned = vec![false; paths.len()];
    let mut groups = Vec::new();
    for row in candidates {
        let mut first = 0;
        while first < row.len() {
            let end = row[first..]
                .iter()
                .position(|&i| assigned[i])
                .map_or(row.len(), |n| first + n);
            if end - first >= 3 {
                for &i in &row[first..end] {
                    assigned[i] = true;
                }
                groups.push(row[first..end].to_vec());
            }
            first = end + 1;
        }
    }
    Some(groups)
}

fn open_ends(path: &PathData) -> [P; 2] {
    [path.pts[0], *path.pts.last().unwrap()]
}

/// For a fixed row order, keep the cheapest way to enter each stroke from
/// either endpoint; trace back the winning directions from the final stroke.
fn stroke_directions(row: &[usize], paths: &[PathData], start: P) -> Vec<usize> {
    let ends = |i: usize| open_ends(&paths[i]);
    let mut previous = ends(row[0]);
    let mut cost = previous.map(|p| p.dist(start));
    let mut parents = Vec::with_capacity(row.len() - 1);
    for &i in &row[1..] {
        let next = ends(i);
        let mut parent = [0; 2];
        cost = [0, 1].map(|k| {
            let from_first = cost[0] + previous[1].dist(next[k]);
            let from_last = cost[1] + previous[0].dist(next[k]);
            parent[k] = usize::from(from_last < from_first);
            from_first.min(from_last)
        });
        parents.push(parent);
        previous = next;
    }
    let mut directions = vec![usize::from(cost[1] < cost[0]); row.len()];
    for i in (0..parents.len()).rev() {
        directions[i] = parents[i][directions[i + 1]];
    }
    directions
}

#[derive(Clone, Copy)]
enum ContourSeam {
    Vertex(usize),
    Split { next: usize, point: P },
}

fn contour_len(pts: &[P]) -> usize {
    pts.len() - usize::from(pts[0].dist2(*pts.last().unwrap()) < 1e-18)
}

fn project_contour_seam(pts: &[P], i: usize, next: usize, from: P) -> (ContourSeam, P) {
    // Avoid sliver moves at the output's 0.001 mm precision.
    const SNAP2: f64 = 1e-6;
    let (a, b) = (pts[i], pts[next]);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((from.x - a.x) * dx + (from.y - a.y) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if t <= 0.5 && t * t * len2 <= SNAP2 {
        (ContourSeam::Vertex(i), a)
    } else if (1.0 - t).powi(2) * len2 <= SNAP2 {
        (ContourSeam::Vertex(next), b)
    } else {
        let point = P::new(a.x + t * dx, a.y + t * dy);
        (ContourSeam::Split { next, point }, point)
    }
}

fn nearest_contour_seam(
    pts: &[P],
    from: P,
    mut best: f64,
    poll: &mut impl FnMut() -> bool,
) -> Option<Option<(ContourSeam, f64)>> {
    let n = contour_len(pts);
    let mut winner = None;
    for i in 0..n {
        if i != 0 && i.is_multiple_of(256) && !poll() {
            return None;
        }
        let (seam, point) = project_contour_seam(pts, i, (i + 1) % n, from);
        let d = point.dist2(from);
        if d < best {
            best = d;
            winner = Some((seam, d));
        }
    }
    Some(winner)
}

fn place_contour_seam(pts: &mut Vec<P>, seam: ContourSeam) {
    let n = contour_len(pts);
    if matches!(seam, ContourSeam::Vertex(0)) && n < pts.len() {
        return;
    }
    pts.truncate(n);
    match seam {
        ContourSeam::Vertex(i) => pts.rotate_left(i),
        ContourSeam::Split { next, point } => {
            pts.rotate_left(next);
            pts.insert(0, point);
        }
    }
    pts.push(pts[0]);
}

enum GreedyEntry {
    Open(bool),
    Closed(ContourSeam),
    Group(bool),
}

/// Route inner paths before their containers, refining an initial nearest-neighbour tour.
fn order_contained_paths(
    paths: Vec<PathData>,
    mut contains: Vec<Vec<usize>>,
    start: P,
    fixed_seam: bool,
    feed: f64,
    mut poll: impl FnMut() -> bool,
) -> Option<Vec<(usize, PathData)>> {
    contains.iter_mut().for_each(|c| c.sort_unstable());
    let mut units = greedy_tour(&paths, &contains, start, fixed_seam, &mut poll)?;
    path_opt::refine(&paths, &contains, &mut units, start, fixed_seam, feed, &mut poll)?;
    Some(finish_tour(paths, units))
}

fn greedy_tour(
    paths: &[PathData],
    contains: &[Vec<usize>],
    start: P,
    fixed_seam: bool,
    poll: &mut impl FnMut() -> bool,
) -> Option<Vec<Vec<path_opt::Entry>>> {
    use path_opt::{Choice, Entry};

    let n = paths.len();
    let groups = regular_stroke_groups(paths, contains, poll)?;
    let mut member = vec![false; n];
    let mut group_at = vec![None; n];
    for (group, row) in groups.iter().enumerate() {
        group_at[*row.iter().min().unwrap()] = Some(group);
        for &i in row {
            member[i] = true;
        }
    }
    let bounds: Vec<_> = paths
        .iter()
        .map(|p| (p.closed && !fixed_seam).then(|| BBox::of_points(&p.pts)))
        .collect();
    // contains[i] = closed paths around i (i must go before them);
    // blockers[j] = number of unfinished paths contained inside closed path j
    let mut blockers = vec![0usize; n];
    for (i, c) in contains.iter().enumerate() {
        if i.is_multiple_of(256) && !poll() {
            return None;
        }
        for &j in c {
            blockers[j] += 1;
        }
    }
    let mut done = vec![false; n];
    let mut out = Vec::with_capacity(n);
    let mut finished = 0;
    let mut pos = start;
    while finished < n {
        if !poll() {
            return None;
        }
        let mut best: Option<(usize, GreedyEntry, f64)> = None;
        for i in 0..n {
            if i != 0 && i.is_multiple_of(256) && !poll() {
                return None;
            }
            if done[i] || blockers[i] > 0 || (member[i] && group_at[i].is_none()) {
                continue;
            }
            let p = &paths[i];
            if let Some(group) = group_at[i] {
                let row = &groups[group];
                for (reverse, j) in [(false, row[0]), (true, *row.last().unwrap())] {
                    let [a, b] = open_ends(&paths[j]);
                    let d = a.dist2(pos).min(b.dist2(pos));
                    if best.as_ref().is_none_or(|b| d < b.2) {
                        best = Some((i, GreedyEntry::Group(reverse), d));
                    }
                }
            } else if let Some(bbox) = bounds[i] {
                let limit = best.as_ref().map_or(f64::INFINITY, |b| b.2);
                let dx = (bbox.min.x - pos.x).max(pos.x - bbox.max.x).max(0.0);
                let dy = (bbox.min.y - pos.y).max(pos.y - bbox.max.y).max(0.0);
                if dx * dx + dy * dy < limit
                    && let Some((seam, d)) = nearest_contour_seam(&p.pts, pos, limit, poll)?
                {
                    best = Some((i, GreedyEntry::Closed(seam), d));
                }
            } else if p.closed {
                let d = p.pts[0].dist2(pos);
                if best.as_ref().is_none_or(|b| d < b.2) {
                    best = Some((i, GreedyEntry::Closed(ContourSeam::Vertex(0)), d));
                }
            } else {
                let [a, b] = open_ends(p);
                let (d0, d1) = (a.dist2(pos), b.dist2(pos));
                let d = d0.min(d1);
                if best.as_ref().is_none_or(|b| d < b.2) {
                    best = Some((i, GreedyEntry::Open(d1 < d0), d));
                }
            }
        }
        let Some((i, entry, _)) = best else {
            // A containment cycle cannot be routed without breaking precedence.
            return None;
        };
        let start = pos;
        let mut append = |i, choice| {
            done[i] = true;
            finished += 1;
            for &j in &contains[i] {
                blockers[j] -= 1;
            }
            let entry = Entry::new(i, &paths[i], choice);
            pos = entry.exit();
            entry
        };
        out.push(match entry {
            GreedyEntry::Group(reverse) => {
                let mut row = groups[group_at[i].unwrap()].clone();
                if reverse {
                    row.reverse();
                }
                let directions = stroke_directions(&row, paths, start);
                row.into_iter()
                    .zip(directions)
                    .map(|(j, end)| append(j, Choice::Open(end == 1)))
                    .collect()
            }
            GreedyEntry::Open(reverse) => vec![append(i, Choice::Open(reverse))],
            GreedyEntry::Closed(seam) => vec![append(i, Choice::Closed(seam))],
        });
    }
    Some(out)
}

fn finish_tour(paths: Vec<PathData>, units: Vec<Vec<path_opt::Entry>>) -> Vec<(usize, PathData)> {
    let mut paths: Vec<_> = paths.into_iter().map(Some).collect();
    units
        .into_iter()
        .flatten()
        .map(|entry| {
            let i = entry.index;
            let mut path = paths[i].take().unwrap();
            match entry.choice {
                path_opt::Choice::Open(true) => path.pts.reverse(),
                path_opt::Choice::Open(false) => {}
                path_opt::Choice::Closed(seam) => place_contour_seam(&mut path.pts, seam),
            }
            (i, path)
        })
        .collect()
}

// ---------------------------------------------------------------- Fill mode

/// Split a row's burn intervals (each `(start, end)` in travel order, all heading the
/// same way) into spans wherever `jump(gap)` says the laser-off gap between two of them
/// should be crossed with G0. Each span is engraved as its own run with overscan; the
/// head jumps with G0 between spans.
fn split_spans<T: Copy>(
    items: &[T],
    jump: impl Fn(f64) -> bool,
    start: impl Fn(&T) -> f64,
    end: impl Fn(&T) -> f64,
) -> Vec<&[T]> {
    let mut out = Vec::new();
    let mut from = 0;
    for i in 1..items.len() {
        if jump((start(&items[i]) - end(&items[i - 1])).abs()) {
            out.push(&items[from..i]);
            from = i;
        }
    }
    if from < items.len() {
        out.push(&items[from..]);
    }
    out
}

/// Even-odd scanline intersections of a set of polygons at height y.
fn scan_x(polys: &[Vec<P>], y: f64, xs: &mut Vec<f64>) {
    xs.clear();
    for poly in polys {
        xs.extend(scan_edges(poly, y).map(|(a, b)| edge_x(a, b, y)));
    }
    xs.sort_by(f64::total_cmp);
}

fn polygon_edges(poly: &[P]) -> impl Iterator<Item = (P, P)> + '_ {
    poly.iter().copied().zip(poly.iter().copied().cycle().skip(1))
}

// Half-open in y: horizontal edges do not cross, and a shared vertex is
// counted only by its incident edges extending above the row.
fn scan_edges(poly: &[P], y: f64) -> impl Iterator<Item = (P, P)> + '_ {
    polygon_edges(poly).filter(move |(a, b)| (a.y > y) != (b.y > y))
}

fn edge_x(a: P, b: P, y: f64) -> f64 {
    a.x + (y - a.y) * (b.x - a.x) / (b.y - a.y)
}

struct FillContour {
    pts: Vec<P>,
    object: usize,
    nonzero_fill: bool,
}

impl FillContour {
    fn contains(&self, p: P) -> bool {
        if !self.nonzero_fill {
            return point_in_polygon(p, &self.pts);
        }
        scan_edges(&self.pts, p.y)
            .map(|(a, b)| winding_crossing(a, b, p.y))
            .filter(|&(x, _)| x > p.x)
            .map(|(_, delta)| delta)
            .sum::<i32>() != 0
    }
}

fn winding_crossing(a: P, b: P, y: f64) -> (f64, i32) {
    // Interpolate shared edges in the same direction so opposing
    // crossings land on exactly the same x.
    if a.y < b.y { (edge_x(a, b, y), 1) } else { (edge_x(b, a, y), -1) }
}

/// Filled scanline spans at height `y`: apply each object's fill rule
/// (nonzero or even-odd), then union the resulting spans across objects.
fn scan_fill_spans(
    polys: &[FillContour],
    y: f64,
    xs: &mut Vec<f64>,
    crossings: &mut Vec<(f64, i32)>,
    segs: &mut Vec<(f64, f64)>,
) {
    debug_assert!(polys.is_sorted_by_key(|c| c.object));
    segs.clear();
    for obj in polys.chunk_by(|a, b| a.object == b.object) {
        xs.clear();
        if obj[0].nonzero_fill {
            crossings.clear();
            for poly in obj {
                crossings.extend(scan_edges(&poly.pts, y).map(|(a, b)| winding_crossing(a, b, y)));
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            for at_x in crossings.chunk_by(|a, b| a.0 == b.0) {
                let next = winding + at_x.iter().map(|c| c.1).sum::<i32>();
                if (winding == 0) != (next == 0) {
                    xs.push(at_x[0].0);
                }
                winding = next;
            }
        } else {
            for poly in obj {
                xs.extend(scan_edges(&poly.pts, y).map(|(a, b)| edge_x(a, b, y)));
            }
            if xs.len() < 2 {
                continue;
            }
            xs.sort_by(f64::total_cmp);
        }
        for c in xs.as_chunks::<2>().0 {
            if c[1] - c[0] > 1e-6 {
                segs.push((c[0], c[1]));
            }
        }
    }
    if segs.len() > 1 {
        segs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut write = 0;
        for i in 1..segs.len() {
            let (a, b) = segs[i];
            if a <= segs[write].1 + 1e-6 {
                segs[write].1 = segs[write].1.max(b);
            } else {
                write += 1;
                segs[write] = (a, b);
            }
        }
        segs.truncate(write + 1);
    }
}

/// Rotation used by an angled fill pass: points are turned by `-angle` around `c` into
/// scan space (where scan lines are horizontal) and turned back when emitted.
#[derive(Clone, Copy)]
struct ScanFrame {
    c: P,
    cos: f64,
    sin: f64,
}

impl ScanFrame {
    /// `None` for angles that are a multiple of 360°: those use world coordinates
    /// untouched, so the default output stays byte-identical.
    fn new(angle_deg: f64, c: P) -> Option<Self> {
        let a = angle_deg.rem_euclid(360.0);
        if a.abs() < 1e-9 || (360.0 - a).abs() < 1e-9 {
            return None;
        }
        let r = a.to_radians();
        Some(ScanFrame { c, cos: r.cos(), sin: r.sin() })
    }
    /// World -> scan space (rotate by -angle).
    fn to_scan(self, p: P) -> P {
        let (dx, dy) = (p.x - self.c.x, p.y - self.c.y);
        P::new(self.c.x + dx * self.cos + dy * self.sin, self.c.y - dx * self.sin + dy * self.cos)
    }
    /// Scan space -> world (rotate by +angle).
    fn to_world(self, p: P) -> P {
        let (dx, dy) = (p.x - self.c.x, p.y - self.c.y);
        P::new(self.c.x + dx * self.cos - dy * self.sin, self.c.y + dx * self.sin + dy * self.cos)
    }
}

/// Scan angles (degrees) a fill layer runs: its `scan_angle`, plus `+90` with crosshatch.
pub fn fill_angles(layer: &Layer) -> Vec<f64> {
    let a = if layer.scan_angle.is_finite() { layer.scan_angle } else { 0.0 };
    if layer.crosshatch { vec![a, a + 90.0] } else { vec![a] }
}

/// A 2D bounding-volume hierarchy over contour boxes or point-sized group centers.
struct FillIndex {
    nodes: Vec<FillNode>,
    leaves: Vec<usize>,
}

struct FillNode {
    bounds: BBox,
    parent: Option<usize>,
    kind: FillNodeKind,
}

#[derive(Clone, Copy)]
enum FillNodeKind {
    Leaf(usize),
    Branch([usize; 2]),
}

impl FillIndex {
    fn new(boxes: &[BBox]) -> Self {
        let mut index = Self { nodes: Vec::with_capacity(boxes.len().saturating_mul(2)), leaves: vec![0; boxes.len()] };
        if !boxes.is_empty() {
            index.build(&mut (0..boxes.len()).collect::<Vec<_>>(), boxes);
        }
        index
    }

    fn build(&mut self, ids: &mut [usize], boxes: &[BBox]) -> usize {
        let mut bounds = BBox::empty();
        let kind = if let [id] = *ids {
            bounds = boxes[id];
            self.leaves[id] = self.nodes.len();
            FillNodeKind::Leaf(id)
        } else {
            for &id in ids.iter() {
                bounds.union(&boxes[id]);
            }
            let split_x = bounds.width() >= bounds.height();
            let coord = |id: usize| {
                let b = boxes[id];
                if split_x { b.min.x + b.max.x } else { b.min.y + b.max.y }
            };
            let mid = ids.len() / 2;
            ids.select_nth_unstable_by(mid, |&a, &b| coord(a).total_cmp(&coord(b)));
            let (left, right) = ids.split_at_mut(mid);
            let children = [self.build(left, boxes), self.build(right, boxes)];
            for child in children {
                self.nodes[child].parent = Some(self.nodes.len());
            }
            FillNodeKind::Branch(children)
        };
        let node = self.nodes.len();
        self.nodes.push(FillNode { bounds, parent: None, kind });
        node
    }

    fn overlapping(&self, query: BBox, mut visit: impl FnMut(usize)) {
        if let Some(root) = self.nodes.len().checked_sub(1) {
            self.visit_overlapping(root, query, &mut visit);
        }
    }

    fn visit_overlapping(&self, node: usize, query: BBox, visit: &mut impl FnMut(usize)) {
        let FillNode { bounds, kind, .. } = self.nodes[node];
        if bounds.max.x < query.min.x || query.max.x < bounds.min.x || bounds.max.y < query.min.y || query.max.y < bounds.min.y {
            return;
        }
        match kind {
            FillNodeKind::Leaf(i) => visit(i),
            FillNodeKind::Branch([a, b]) => {
                self.visit_overlapping(a, query, visit);
                self.visit_overlapping(b, query, visit);
            }
        }
    }

    fn distance2(&self, node: usize, pos: P) -> f64 {
        let b = self.nodes[node].bounds;
        let dx = (b.min.x - pos.x).max(pos.x - b.max.x).max(0.0);
        let dy = (b.min.y - pos.y).max(pos.y - b.max.y).max(0.0);
        dx.powi(2) + dy.powi(2)
    }

    fn nearest(&self, node: usize, pos: P, lower: f64, best: &mut Option<(f64, usize)>) {
        let FillNode { bounds, kind, .. } = self.nodes[node];
        if bounds.is_empty() || best.is_some_and(|(dist, _)| lower > dist) {
            return;
        }
        match kind {
            FillNodeKind::Leaf(slot) => {
                let dist = bounds.min.dist2(pos);
                if best.is_none_or(|(d, i)| dist.total_cmp(&d).then(slot.cmp(&i)).is_lt()) {
                    *best = Some((dist, slot));
                }
            }
            FillNodeKind::Branch([a, b]) => {
                let (da, db) = (self.distance2(a, pos), self.distance2(b, pos));
                if da <= db {
                    self.nearest(a, pos, da, best);
                    self.nearest(b, pos, db, best);
                } else {
                    self.nearest(b, pos, db, best);
                    self.nearest(a, pos, da, best);
                }
            }
        }
    }

    fn pop_nearest(&mut self, pos: P) -> Option<usize> {
        let root = self.nodes.len().checked_sub(1)?;
        let mut best = None;
        self.nearest(root, pos, self.distance2(root, pos), &mut best);
        let (_, slot) = best?;
        let leaf = self.leaves.swap_remove(slot);
        // Keep distance ties in the same order as the swapped group vector.
        if let Some(&moved) = self.leaves.get(slot) {
            self.nodes[moved].kind = FillNodeKind::Leaf(slot);
        }
        self.nodes[leaf].bounds = BBox::empty();
        let mut parent = self.nodes[leaf].parent;
        while let Some(node) = parent {
            let FillNodeKind::Branch([a, b]) = self.nodes[node].kind else { unreachable!() };
            let mut bounds = self.nodes[a].bounds;
            bounds.union(&self.nodes[b].bounds);
            self.nodes[node].bounds = bounds;
            parent = self.nodes[node].parent;
        }
        Some(slot)
    }
}

fn fill_components(polys: Vec<FillContour>) -> Vec<(BBox, Vec<FillContour>)> {
    fn root(parents: &mut [usize], mut i: usize) -> usize {
        while parents[i] != i {
            parents[i] = parents[parents[i]];
            i = parents[i];
        }
        i
    }

    let boxes: Vec<_> = polys.iter().map(|poly| BBox::of_points(&poly.pts)).collect();
    let index = FillIndex::new(&boxes);
    let mut parents: Vec<_> = (0..polys.len()).collect();
    for (i, a) in polys.iter().enumerate() {
        let ab = boxes[i];
        index.overlapping(ab, |j| {
            if j >= i {
                return;
            }
            let (b, bb) = (&polys[j], boxes[j]);
            let (ri, rj) = (root(&mut parents, i), root(&mut parents, j));
            if ri != rj
                && (a.pts.iter().any(|&p| bb.contains(p) && b.contains(p))
                    || b.pts.iter().any(|&p| ab.contains(p) && a.contains(p))
                    || polygon_edges(&a.pts).any(|(p, q)| polygon_edges(&b.pts).any(|(r, s)| segments_touch(p, q, r, s))))
            {
                parents[ri.max(rj)] = ri.min(rj);
            }
        });
    }
    let mut groups: Vec<_> = (0..polys.len()).map(|_| (BBox::empty(), Vec::new())).collect();
    for (i, (poly, bb)) in polys.into_iter().zip(boxes).enumerate() {
        let (group_bb, group_polys) = &mut groups[root(&mut parents, i)];
        group_bb.union(&bb);
        group_polys.push(poly);
    }
    groups.retain(|(_, group)| !group.is_empty());
    groups
}

fn emit_fill(e: &mut Emitter, layer: &Layer, objs: &[&Object]) {
    let polys: Vec<_> = objs
        .iter()
        .enumerate()
        .flat_map(|(object, o)| {
            o.world_paths().into_iter().filter(|p| p.pts.len() >= 3).map(move |p| FillContour {
                pts: p.pts,
                object,
                nonzero_fill: o.nonzero_fill,
            })
        })
        .collect();
    if polys.is_empty() {
        return;
    }
    let angles = fill_angles(layer);
    if !layer.fill_individually {
        let bb = BBox::of_points(polys.iter().flat_map(|p| &p.pts));
        for angle in angles {
            emit_fill_angle(e, layer, &polys, &bb, angle, |row| row);
        }
        return;
    }

    let mut groups = fill_components(polys);
    let centers: Vec<_> = groups
        .iter()
        .map(|(bb, _)| {
            let center = bb.center();
            BBox { min: center, max: center }
        })
        .collect();
    let mut index = FillIndex::new(&centers);
    let total = (groups.len() * angles.len()) as f32;
    let mut done = 0.0;
    while let Some(i) = index.pop_nearest(e.pos.unwrap_or_default()) {
        let (bb, polys) = groups.swap_remove(i);
        for &angle in &angles {
            emit_fill_angle(e, layer, &polys, &bb, angle, |row| (done + row) / total);
            if e.cancelled {
                return;
            }
            done += 1.0;
        }
    }
}

fn emit_fill_angle(e: &mut Emitter, layer: &Layer, polys: &[FillContour], bb: &BBox, angle: f64, progress: impl Fn(f32) -> f32) {
    match ScanFrame::new(angle, bb.center()) {
        None => fill_pass(e, layer, polys, bb, None, progress),
        Some(f) => {
            let rp: Vec<_> = polys
                .iter()
                .map(|p| FillContour {
                    pts: p.pts.iter().map(|q| f.to_scan(*q)).collect(),
                    object: p.object,
                    nonzero_fill: p.nonzero_fill,
                })
                .collect();
            let rbb = BBox::of_points(rp.iter().flat_map(|p| &p.pts));
            fill_pass(e, layer, &rp, &rbb, Some(f), progress);
        }
    }
}

/// One fill pass with horizontal scan lines over `polys` (already in scan space).
/// Overscan runs along the scan line and `interval` is the distance between lines, so
/// both keep their meaning at any angle; G0 gap decisions only depend on lengths.
fn fill_pass(e: &mut Emitter, layer: &Layer, polys: &[FillContour], bb: &BBox, frame: Option<ScanFrame>, progress: impl Fn(f32) -> f32) {
    let w = |x: f64, y: f64| {
        let p = P::new(x, y);
        frame.map_or(p, |f| f.to_world(p))
    };
    let step = layer.interval.max(0.01);
    let s = e.power_s(layer.power);
    let mut xs = Vec::new();
    let mut crossings = Vec::new();
    let mut segs = Vec::new();
    let mut row = 0usize;
    let mut y = bb.min.y + step * 0.5;
    while y < bb.max.y {
        if !e.tick(progress(((y - bb.min.y) / bb.height().max(1e-9)) as f32)) {
            return;
        }
        scan_fill_spans(polys, y, &mut xs, &mut crossings, &mut segs);
        if !segs.is_empty() {
            let rev = layer.bidirectional && row % 2 == 1;
            if rev {
                segs.reverse();
                for seg in &mut segs {
                    *seg = (seg.1, seg.0);
                }
            }
            let dir = if rev { -1.0 } else { 1.0 };
            for span in split_spans(&segs, |g| e.rapid_pays(layer, g), |s| s.0, |s| s.1) {
                let first = span[0].0;
                let last = span.last().unwrap().1;
                e.rapid(w(first - dir * layer.overscan, y));
                if layer.overscan > 0.0 {
                    e.cut(w(first, y), 0, layer.speed);
                }
                for (a, b) in span {
                    e.cut(w(*a, y), 0, layer.speed);
                    e.cut(w(*b, y), s, layer.speed);
                }
                if layer.overscan > 0.0 {
                    e.cut(w(last + dir * layer.overscan, y), 0, layer.speed);
                }
            }
            row += 1;
        }
        y += step;
    }
}

// ---------------------------------------------------------------- Image mode

fn emit_images(e: &mut Emitter, layer: &Layer, objs: &[&Object]) {
    for o in objs {
        if let ObjKind::Image(img) = &o.kind {
            let Some(inv) = o.transform.inverse() else { continue };
            let bb = o.bbox();
            let step = layer.interval.max(0.02);
            let clip = img.clip.as_ref().map(|contours| {
                contours.iter().map(|contour| contour.iter().map(|&p| o.transform.apply(p)).collect()).collect::<Vec<Vec<P>>>()
            });
            let cols = (bb.width() / step).ceil() as usize;
            let rows = (bb.height() / step).ceil() as usize;
            if cols == 0 || rows == 0 {
                continue;
            }
            let smin = e.power_s(layer.min_power);
            let smax = e.power_s(layer.power);
            // darkness 0..1 per cell, row-by-row with Floyd-Steinberg error rows
            let mut cur = vec![0f32; cols];
            let mut next = vec![0f32; cols];
            let mut cur_mask = vec![false; cols];
            let mut next_mask = vec![false; cols];
            let sample_row = |r: usize, buf: &mut [f32], mask: &mut [bool]| {
                let y = bb.min.y + (r as f64 + 0.5) * step;
                for (c, (v, m)) in buf.iter_mut().zip(mask.iter_mut()).enumerate() {
                    let x = bb.min.x + (c as f64 + 0.5) * step;
                    let uv = inv.apply(P::new(x, y));
                    match img.sample_luma_alpha(uv.x, uv.y) {
                        Some((l, a)) if a > 0 => {
                            let d = if layer.invert { l } else { 255 - l } as f32 / 255.0;
                            *v = d * (a as f32 / 255.0);
                            *m = true;
                        }
                        _ => {
                            *v = 0.0;
                            *m = false;
                        }
                    }
                }
            };
            sample_row(0, &mut cur, &mut cur_mask);
            let mut svals = vec![0i64; cols];
            let mut clip_xs = Vec::new();
            let mut out_row = 0usize;
            for r in 0..rows {
                if !e.tick(r as f32 / rows as f32) {
                    return;
                }
                if r + 1 < rows {
                    sample_row(r + 1, &mut next, &mut next_mask);
                }
                // quantise row r
                let rev_scan = layer.bidirectional && out_row % 2 == 1;
                match layer.dither {
                    Dither::Threshold => {
                        let t = (255 - layer.threshold) as f32 / 255.0;
                        for c in 0..cols {
                            svals[c] = if cur_mask[c] && cur[c] > t && cur[c] > 0.0 { smax } else { 0 };
                        }
                    }
                    Dither::Grayscale => {
                        for c in 0..cols {
                            let d = cur[c].clamp(0.0, 1.0) as f64;
                            svals[c] = if !cur_mask[c] || d < 0.02 { 0 } else { (smin as f64 + (smax - smin) as f64 * d).round() as i64 };
                        }
                    }
                    Dither::FloydSteinberg => {
                        // serpentine error diffusion
                        let order: Vec<usize> = if rev_scan { (0..cols).rev().collect() } else { (0..cols).collect() };
                        for &c in &order {
                            let old = cur[c];
                            let new = if cur_mask[c] && old >= 0.5 { 1.0 } else { 0.0 };
                            svals[c] = if new > 0.0 { smax } else { 0 };
                            let err = old - new;
                            let (fwd, back): (isize, isize) = if rev_scan { (-1, 1) } else { (1, -1) };
                            let ci = c as isize;
                            let add = |buf: &mut [f32], i: isize, v: f32| {
                                if i >= 0 && (i as usize) < buf.len() {
                                    buf[i as usize] += v;
                                }
                            };
                            add(&mut cur, ci + fwd, err * 7.0 / 16.0);
                            add(&mut next, ci + back, err * 3.0 / 16.0);
                            add(&mut next, ci, err * 5.0 / 16.0);
                            add(&mut next, ci + fwd, err * 1.0 / 16.0);
                        }
                    }
                }
                let y = bb.min.y + (r as f64 + 0.5) * step;
                if let (Some(first), Some(last)) = (svals.iter().position(|&v| v > 0), svals.iter().rposition(|&v| v > 0)) {
                    let x_of = |c: usize| bb.min.x + c as f64 * step;
                    let rev = layer.bidirectional && out_row % 2 == 1;
                    // runs of equal power between first..=last
                    let mut runs: Vec<(usize, usize, i64)> = Vec::new();
                    let mut c = first;
                    while c <= last {
                        let v = svals[c];
                        let mut k = c;
                        while k < last && svals[k + 1] == v {
                            k += 1;
                        }
                        runs.push((c, k + 1, v));
                        c = k + 1;
                    }
                    let dir = if rev { -1.0 } else { 1.0 };
                    // burning runs as (entry x, exit x, S) in travel order; S0 runs between
                    // them are either crossed at engrave speed or, if long, with G0
                    let mut burns: Vec<(f64, f64, i64)> =
                        runs.iter().filter(|r| r.2 > 0).map(|&(a, b, v)| (x_of(a), x_of(b), v)).collect();
                    if let Some(clip) = &clip {
                        scan_x(clip, y, &mut clip_xs);
                        burns = clip_raster_runs(&burns, clip_xs.as_chunks::<2>().0);
                    }
                    if rev {
                        burns.reverse();
                        for b in &mut burns {
                            *b = (b.1, b.0, b.2);
                        }
                    }
                    for span in split_spans(&burns, |g| e.rapid_pays(layer, g), |b| b.0, |b| b.1) {
                        let start = span[0].0;
                        let end = span.last().unwrap().1;
                        e.rapid(P::new(start - dir * layer.overscan, y));
                        if layer.overscan > 0.0 {
                            e.cut(P::new(start, y), 0, layer.speed);
                        }
                        for &(a, b, v) in span {
                            e.cut(P::new(a, y), 0, layer.speed);
                            e.cut(P::new(b, y), v, layer.speed);
                        }
                        if layer.overscan > 0.0 {
                            e.cut(P::new(end + dir * layer.overscan, y), 0, layer.speed);
                        }
                    }
                    // one output row regardless of spans: keeps bidirectional / FS-dither parity
                    out_row += usize::from(!burns.is_empty());
                }
                std::mem::swap(&mut cur, &mut next);
                std::mem::swap(&mut cur_mask, &mut next_mask);
                next.iter_mut().for_each(|v| *v = 0.0);
            }
        }
    }
}

fn clip_raster_runs(burns: &[(f64, f64, i64)], intervals: &[[f64; 2]]) -> Vec<(f64, f64, i64)> {
    let mut clipped = Vec::new();
    let mut intervals = intervals.iter().peekable();
    for &(a, b, power) in burns {
        while let Some(&&[left, right]) = intervals.peek() {
            if left >= b {
                break;
            }
            let lo = a.max(left);
            let hi = b.min(right);
            if hi > lo {
                clipped.push((lo, hi, power));
            }
            if right > b {
                break;
            }
            intervals.next();
        }
    }
    clipped
}

// ---------------------------------------------------------------- Preview / stats

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub a: P,
    pub b: P,
    /// None = rapid/laser off, Some(s) = burning at S value.
    pub s: Option<u32>,
    /// G0 move (otherwise G1 with the laser on or off).
    pub rapid: bool,
    /// One-based command number, excluding comments and blank lines like the streamer.
    pub command: usize,
    /// Cumulative time at the end of this segment (seconds).
    pub t_end: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub lines: usize,
    pub cut_mm: f64,
    pub rapid_mm: f64,
    pub seconds: f64,
    /// Bounds of burning moves, used for preview and reports.
    pub bbox: Option<BBox>,
    /// Bounds of commanded XY positions, including laser-off moves. Unlike the burn bbox, this is in
    /// controller (machine) coordinates, as sent; a bed-containment test gives the same answer in both.
    pub motion_bbox: Option<BBox>,
}

/// Largest distance (mm) between an arc and the chords `interpret` splits it into.
const ARC_PREVIEW_TOL: f64 = 0.005;

/// Arc from `a` to `b` around `c` (`ccw` = G3): the signed sweep in radians and
/// the points along it after `a`, ending exactly at `b`, with chords within
/// `ARC_PREVIEW_TOL`. The radius blends from |a−c| to |b−c|; `a == b` is a full
/// circle (as on the controller).
pub fn arc_points(a: P, b: P, c: P, ccw: bool) -> (f64, Vec<P>) {
    use std::f64::consts::TAU;
    let (r0, r1) = (a.dist(c), b.dist(c));
    let a0 = (a.y - c.y).atan2(a.x - c.x);
    let a1 = (b.y - c.y).atan2(b.x - c.x);
    let sweep = if a.dist(b) < 1e-9 {
        if ccw { TAU } else { -TAU }
    } else if ccw {
        (a1 - a0).rem_euclid(TAU)
    } else {
        -(a0 - a1).rem_euclid(TAU)
    };
    let r = r0.max(r1);
    let step = if r > ARC_PREVIEW_TOL { 2.0 * (1.0 - ARC_PREVIEW_TOL / r).acos() } else { TAU };
    let n = ((sweep.abs() / step).ceil() as usize).clamp(1, 4096);
    let mut pts: Vec<P> = (1..n)
        .map(|k| {
            let f = k as f64 / n as f64;
            let (ang, rr) = (a0 + sweep * f, r0 + (r1 - r0) * f);
            P::new(c.x + rr * ang.cos(), c.y + rr * ang.sin())
        })
        .collect();
    pts.push(b);
    (sweep, pts)
}

pub use crate::gcode_parse::command_line;
#[cfg(test)]
use crate::gcode_parse::ParsedProgram;
use crate::gcode_parse::{layer_label, ModalState, Motion, ParsedLine};

/// Interpret G-code into segments for preview, with a simple accel-aware time estimate.
///
/// Streams line-by-line through [`ParsedLine::parse`] and [`ModalState`] without
/// buffering a full [`ParsedProgram`], so dense raster engravings do not multiply
/// peak memory during job preparation or preview.
///
/// G2/G3 arcs (XY plane, incremental IJ) become several segments that follow the
/// arc; their length and time are those of the true arc.
///
/// The G-code is in controller coordinates; the segments and `Stats::bbox` come back in
/// bed coordinates (the canvas' space), i.e. mapped through `settings.machine_origin`.
pub fn interpret(gcode: &str, settings: &Settings, max_rate: f64, accel: f64) -> (Vec<Seg>, Stats) {
    interpret_with(gcode, settings, max_rate, accel, true, &no_progress)
        .expect("interpretation without a cancel hook cannot be cancelled")
}

const INTERPRET_BATCH: usize = 1024;

/// [`interpret`] with optional preview segments and a progress/cancel hook.
/// Returns `None` instead of partial results if the hook returns `false`.
pub fn interpret_with(
    gcode: &str,
    settings: &Settings,
    max_rate: f64,
    accel: f64,
    keep_segs: bool,
    progress: ProgressFn<'_>,
) -> Option<(Vec<Seg>, Stats)> {
    let (segs, stats, _) = interpret_with_layers_progress(gcode, settings, max_rate, accel, keep_segs, progress)?;
    Some((segs, stats))
}

/// Stream-interpret G-code and record the first segment index for each `; Layer …` marker.
pub fn interpret_with_layers(
    gcode: &str,
    settings: &Settings,
    max_rate: f64,
    accel: f64,
) -> (Vec<Seg>, Stats, Vec<usize>) {
    interpret_with_layers_progress(gcode, settings, max_rate, accel, true, &no_progress)
        .expect("interpretation without a cancel hook cannot be cancelled")
}

fn interpret_with_layers_progress(
    gcode: &str,
    settings: &Settings,
    max_rate: f64,
    accel: f64,
    keep_segs: bool,
    progress: ProgressFn<'_>,
) -> Option<(Vec<Seg>, Stats, Vec<usize>)> {
    if !progress(0.0) {
        return None;
    }
    let remap = settings.machine_origin != MachineOrigin::BottomLeft;
    let map_segs = remap && keep_segs;
    let parse_share = if map_segs { 0.95 } else { 1.0 };
    let total_bytes = gcode.len().max(1) as f32;
    let base_addr = gcode.as_ptr().addr();
    let lines = gcode.lines().enumerate().map(|(idx, raw)| {
        let frac = (raw.as_ptr().addr() - base_addr) as f32 / total_bytes;
        (ParsedLine::parse(idx, raw), layer_label(raw).is_some(), frac)
    });
    let (mut segs, mut stats, layer_offsets) =
        interpret_machine_lines(lines, max_rate, accel, keep_segs, &|f| progress(f * parse_share))?;
    if remap {
        if map_segs {
            let count = segs.len();
            for (i, batch) in segs.chunks_mut(INTERPRET_BATCH).enumerate() {
                let f = (i * INTERPRET_BATCH) as f32 / count as f32;
                if !progress(parse_share + (1.0 - parse_share) * f) {
                    return None;
                }
                for s in batch {
                    s.a = settings.to_bed(s.a);
                    s.b = settings.to_bed(s.b);
                }
            }
        }
        stats.bbox = stats.bbox.map(|b| settings.machine_origin.bbox_to_machine(&b, settings.bed()));
    }
    progress(1.0).then_some((segs, stats, layer_offsets))
}

/// Interpret a [`ParsedProgram`] and also return the first segment index for each `; Layer …`
/// marker in `program.layers()`.
#[cfg(test)]
pub fn interpret_parsed_with_layers(
    program: &ParsedProgram,
    settings: &Settings,
    max_rate: f64,
    accel: f64,
) -> (Vec<Seg>, Stats, Vec<usize>) {
    let mut next_layer = 0usize;
    let total = program.len().max(1) as f32;
    let lines = program.lines().iter().enumerate().map(|(i, line)| {
        let mut is_layer = false;
        while program.layers().get(next_layer).is_some_and(|m| m.line == line.line_idx) {
            is_layer = true;
            next_layer += 1;
        }
        (*line, is_layer, i as f32 / total)
    });
    let (mut segs, mut stats, layer_offsets) =
        interpret_machine_lines(lines, max_rate, accel, true, &no_progress)
            .expect("interpretation without a cancel hook cannot be cancelled");
    if settings.machine_origin != MachineOrigin::BottomLeft {
        for s in &mut segs {
            s.a = settings.to_bed(s.a);
            s.b = settings.to_bed(s.b);
        }
        stats.bbox = stats.bbox.map(|b| settings.machine_origin.bbox_to_machine(&b, settings.bed()));
    }
    (segs, stats, layer_offsets)
}

/// [`interpret`] in controller coordinates, unmapped.
#[cfg(test)]
fn interpret_machine(
    gcode: &str,
    max_rate: f64,
    accel: f64,
    keep_segs: bool,
    progress: ProgressFn<'_>,
) -> Option<(Vec<Seg>, Stats)> {
    let total_bytes = gcode.len().max(1) as f32;
    let base_addr = gcode.as_ptr().addr();
    let lines = gcode.lines().enumerate().map(|(idx, raw)| {
        let frac = (raw.as_ptr().addr() - base_addr) as f32 / total_bytes;
        (ParsedLine::parse(idx, raw), layer_label(raw).is_some(), frac)
    });
    let (segs, stats, _) = interpret_machine_lines(lines, max_rate, accel, keep_segs, progress)?;
    Some((segs, stats))
}

/// Stream-interpret typed [`ParsedLine`] values in controller coordinates, unmapped.
fn interpret_machine_lines(
    lines: impl Iterator<Item = (ParsedLine, bool, f32)>,
    max_rate: f64,
    accel: f64,
    keep_segs: bool,
    progress: ProgressFn<'_>,
) -> Option<(Vec<Seg>, Stats, Vec<usize>)> {
    let mut segs = Vec::new();
    let mut stats = Stats::default();
    let mut modal = ModalState::default();
    let mut t = 0.0;
    let mut bb = BBox::empty();
    let mut motion_bb = BBox::empty();
    let mut layer_offsets = Vec::new();
    for (i, (line, is_layer, frac)) in lines.enumerate() {
        if i != 0 && i % INTERPRET_BATCH == 0 && !progress(frac) {
            return None;
        }
        if is_layer {
            layer_offsets.push(segs.len());
        }
        if !line.is_command {
            continue;
        }
        stats.lines += 1;
        let start = modal.pos.unwrap_or_default();
        let eff_motion = line.effective_motion(modal.motion);
        modal.apply(&line);
        let Some(motion) = eff_motion else {
            continue;
        };
        let np = modal.pos.unwrap_or(start);
        let arc = motion.is_arc() && line.ij().is_some();
        let arc_pts;
        let (d, pts): (f64, &[P]) = if arc {
            let ij = line.ij().unwrap();
            let c = P::new(start.x + ij.x, start.y + ij.y);
            let (sweep, pts) = arc_points(start, np, c, motion == Motion::ArcCcw);
            arc_pts = pts;
            ((sweep * (start.dist(c) + np.dist(c)) / 2.0).abs(), &arc_pts)
        } else {
            (start.dist(np), std::slice::from_ref(&np))
        };
        if d < 1e-9 {
            motion_bb.add(np);
            continue;
        }
        let feed = modal.f.unwrap_or(1000.0);
        let s = modal.s.map_or(0, |v| v.max(0.0) as u32);
        let t0 = t;
        t += move_time(d, if motion == Motion::Rapid { max_rate } else { feed }, max_rate, accel);
        let burning = motion.is_cutting() && modal.spindle.is_on() && s > 0;
        if burning {
            stats.cut_mm += d;
            bb.add(start);
        } else {
            stats.rapid_mm += d;
        }
        // time along the move in proportion to the chord lengths
        let chords: f64 = if keep_segs {
            pts.iter().scan(start, |p, &q| Some(std::mem::replace(p, q).dist(q))).sum()
        } else {
            0.0
        };
        let mut pos = start;
        let mut done = 0.0;
        for &q in pts {
            motion_bb.add(q);
            if burning {
                bb.add(q);
            }
            if keep_segs {
                done += pos.dist(q);
                let t_end = if chords > 0.0 { t0 + (t - t0) * (done / chords).min(1.0) } else { t };
                segs.push(Seg { a: pos, b: q, s: burning.then_some(s), rapid: motion == Motion::Rapid, command: stats.lines, t_end });
            }
            pos = q;
        }
        if let Some(last) = segs.last_mut() {
            last.t_end = t;
        }
    }
    stats.seconds = t;
    stats.bbox = (!bb.is_empty()).then_some(bb);
    stats.motion_bbox = (!motion_bb.is_empty()).then_some(motion_bb);
    Some((segs, stats, layer_offsets))
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}h {:02}m {:02}s", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Affine;
    use crate::model::{Layer, RasterImage};
    use std::sync::Arc;

    #[test]
    fn streaming_interpret_matches_parsed_program_interpret() {
        let gcode = "; Layer L1\nG21\nG90\nM4 S0\nG0 X0 Y0\nG1 X10 Y0 F1200 S500\n; Layer L2\nG1 X10 Y10 S800\nM5\n";
        let settings = Settings::default();
        let (s1, st1, off1) = interpret_with_layers(gcode, &settings, 18000.0, 2000.0);
        let parsed = ParsedProgram::parse(gcode);
        let (s2, st2, off2) = interpret_parsed_with_layers(&parsed, &settings, 18000.0, 2000.0);
        assert_eq!(s1.len(), s2.len());
        assert_eq!(st1.lines, st2.lines);
        assert!((st1.cut_mm - st2.cut_mm).abs() < 1e-9);
        assert!((st1.rapid_mm - st2.rapid_mm).abs() < 1e-9);
        assert_eq!(off1, off2);
    }

    fn containers(paths: &[PathData]) -> Vec<Vec<usize>> {
        containers_with(paths, || true).unwrap()
    }

    fn outer_contours(paths: &[PathData]) -> Vec<bool> {
        classify_outer_contours(paths, &containers(paths))
    }

    fn apply_kerf(paths: Vec<PathData>, kerf: f64, tol: f64) -> Vec<PathData> {
        apply_kerf_with(paths, kerf, tol, || true).unwrap()
    }

    fn order_paths(paths: Vec<PathData>, start: P, fixed_seam: bool) -> Vec<(usize, PathData)> {
        let contains = containers(&paths);
        order_contained_paths(paths, contains, start, fixed_seam, Layer::default().speed, || true).unwrap()
    }
    fn square(x: f64, y: f64, s: f64) -> PathData {
        PathData {
            pts: vec![P::new(x, y), P::new(x + s, y), P::new(x + s, y + s), P::new(x, y + s), P::new(x, y)],
            closed: true,
        }
    }

    fn project_with(mode: LayerMode, paths: Vec<PathData>) -> Project {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], mode));
        p.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None });
        p
    }

    #[test]
    fn line_job_inner_first() {
        let p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 5.0)]);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(g.contains("M4 S0"));
        assert!(g.trim_end().ends_with("M9"));
        // inner square (x 10..15) must be cut before the outer one reaches x=50
        let inner = g.find("X15").unwrap();
        let outer = g.find("X50").unwrap();
        assert!(inner < outer, "{g}");
        let (_, stats) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        assert!((stats.cut_mm - (200.0 + 20.0)).abs() < 1e-6, "{}", stats.cut_mm);
    }

    fn kerf_project(kerf: f64, paths: Vec<PathData>) -> Project {
        let mut p = project_with(LayerMode::Line, paths);
        p.layers[0].kerf_offset = kerf;
        p
    }

    #[test]
    fn kerf_outer_grows_hole_shrinks_island_grows() {
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0), square(20.0, 20.0, 10.0)];
        let out = apply_kerf(paths, 0.5, 0.01);
        assert_eq!(out.len(), 3);
        let bb: Vec<BBox> = out.iter().map(|p| BBox::of_points(&p.pts)).collect();
        assert!((bb[0].width() - 51.0).abs() < 1e-9, "outer {:?}", bb[0]);
        assert!((bb[1].width() - 29.0).abs() < 1e-9, "hole {:?}", bb[1]);
        assert!((bb[2].width() - 11.0).abs() < 1e-9, "island {:?}", bb[2]);
        for p in &out {
            assert!(p.closed && p.pts[0] == *p.pts.last().unwrap());
        }
        // negative kerf: the reverse
        let out = apply_kerf(vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0)], -0.5, 0.01);
        assert!((BBox::of_points(&out[0].pts).width() - 49.0).abs() < 1e-9);
        assert!((BBox::of_points(&out[1].pts).width() - 31.0).abs() < 1e-9);
    }

    #[test]
    fn kerf_tiny_hole_collapses_and_open_paths_stay() {
        let open = PathData { pts: vec![P::new(60.0, 0.0), P::new(70.0, 5.0)], closed: false };
        let paths = vec![square(0.0, 0.0, 20.0), square(5.0, 5.0, 0.6), open.clone()];
        let out = apply_kerf(paths, 0.4, 0.01);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!((BBox::of_points(&out[0].pts).width() - 20.8).abs() < 1e-9);
        assert_eq!(out[1].pts, open.pts);
        assert!(!out[1].closed);
    }

    #[test]
    fn kerf_zero_and_job_output() {
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 5.0)];
        let plain = generate(&project_with(LayerMode::Line, paths.clone()), &Settings::default(), &JobOptions::default());
        assert_eq!(plain, generate(&kerf_project(0.0, paths.clone()), &Settings::default(), &JobOptions::default()));
        let g = generate(&kerf_project(1.0, paths), &Settings::default(), &JobOptions::default());
        let (_, stats) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        let bb = stats.bbox.unwrap();
        assert!((bb.min.x + 1.0).abs() < 1e-9 && (bb.max.x - 51.0).abs() < 1e-9, "{bb:?}");
        // hole 5 -> 3 mm square (12 mm), outer 50 -> 52 with round corners (200 + 2π)
        let want = 12.0 + 200.0 + std::f64::consts::TAU;
        assert!((stats.cut_mm - want).abs() < 0.05, "{} vs {want}", stats.cut_mm);
        // still inner first
        assert!(g.find("X14").unwrap() < g.find("X51").unwrap(), "{g}");
    }

    fn tabs_project(count: u32, width: f64, paths: Vec<PathData>) -> Project {
        let mut p = project_with(LayerMode::Line, paths);
        p.layers[0].tab_count = count;
        p.layers[0].tab_width = width;
        p
    }

    fn circle(c: P, r: f64, n: usize) -> PathData {
        let mut pts: Vec<P> = (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / n as f64;
                P::new(c.x + r * a.cos(), c.y + r * a.sin())
            })
            .collect();
        pts.push(pts[0]);
        PathData { pts, closed: true }
    }

    /// Laser-off length of a CutPath.
    fn gap_len(c: &CutPath) -> f64 {
        c.pts.windows(2).zip(&c.burn).filter(|(_, b)| !**b).map(|(w, _)| w[0].dist(w[1])).sum()
    }

    #[test]
    fn tabs_count_width_and_even_spacing_on_circle() {
        let c = circle(P::new(0.0, 0.0), 20.0, 360);
        let tabs = tab_intervals(&c.pts, 4, 2.0, 0.0);
        assert_eq!(tabs.len(), 4);
        let len: f64 = c.pts.windows(2).map(|w| w[0].dist(w[1])).sum();
        for (i, (a, b)) in tabs.iter().enumerate() {
            assert!((b - a - 2.0).abs() < 1e-9);
            // uniform curvature: no reason to move, tabs sit exactly on their slot
            let want = len / 4.0 * (i as f64 + 0.5);
            assert!(((a + b) / 2.0 - want).abs() < 1e-9, "tab {i}: {a}..{b} want centre {want}");
        }
        let cut = add_tabs(&c.pts, 4, 2.0, 0.0);
        assert!((gap_len(&cut) - 8.0).abs() < 1e-9);
        // same geometry, same start point and end point; total length unchanged
        assert_eq!(cut.pts[0], c.pts[0]);
        assert_eq!(cut.pts.last(), c.pts.last());
        assert_eq!(cut.pts.len(), cut.burn.len() + 1);
        let total: f64 = cut.pts.windows(2).map(|w| w[0].dist(w[1])).sum();
        assert!((total - len).abs() < 1e-9);
        // starts and ends burning: no tab across the start point
        assert!(cut.burn[0] && *cut.burn.last().unwrap());
    }

    #[test]
    fn tabs_short_contours_get_fewer_or_none() {
        // 20 mm perimeter, 2 mm tabs: at most floor(20 / 6) = 3 tabs
        assert_eq!(tab_intervals(&square(0.0, 0.0, 5.0).pts, 10, 2.0, 0.0).len(), 3);
        // shorter than 3 x width: none, and the path comes back untouched
        let sq = square(0.0, 0.0, 1.4);
        assert!(tab_intervals(&sq.pts, 4, 2.0, 0.0).is_empty());
        assert_eq!(add_tabs(&sq.pts, 4, 2.0, 0.0), CutPath::solid(sq.pts.clone()));
        // degenerate inputs
        assert!(tab_intervals(&sq.pts, 0, 2.0, 0.0).is_empty());
        assert!(tab_intervals(&sq.pts, 4, 0.0, 0.0).is_empty());
        assert!(tab_intervals(&[P::new(0.0, 0.0), P::new(1.0, 0.0)], 4, 0.1, 0.0).is_empty());
    }

    #[test]
    fn tabs_move_off_corners() {
        // 1 tab on a 40 x 10 rectangle starting at a corner: the ideal slot is the
        // middle of the perimeter = the opposite corner (40, 10); it must slide
        // onto a straight edge with clearance to the corner.
        let r = PathData {
            pts: vec![P::new(0.0, 0.0), P::new(40.0, 0.0), P::new(40.0, 10.0), P::new(0.0, 10.0), P::new(0.0, 0.0)],
            closed: true,
        };
        let tabs = tab_intervals(&r.pts, 1, 2.0, 0.0);
        assert_eq!(tabs.len(), 1);
        let (a, b) = tabs[0];
        let corners = [0.0, 40.0, 50.0, 90.0, 100.0];
        for c in corners {
            assert!(a - c >= 1.0 - 1e-9 || c - b >= 1.0 - 1e-9, "tab {a}..{b} too close to corner at {c}");
        }
        // and it moved only as far as needed (nearest clean spot)
        assert!(((a + b) / 2.0 - 50.0).abs() <= 2.5 + 1e-9, "{a}..{b}");
        // 4 tabs on a square, slots land on the edge middles: nothing moves
        let sq = square(0.0, 0.0, 20.0);
        let t4 = tab_intervals(&sq.pts, 4, 2.0, 0.0);
        let mids: Vec<f64> = t4.iter().map(|(a, b)| (a + b) / 2.0).collect();
        assert_eq!(mids, vec![10.0, 30.0, 50.0, 70.0]);
    }

    #[test]
    fn tabs_only_on_outer_closed_contours() {
        let open = PathData { pts: vec![P::new(60.0, 0.0), P::new(100.0, 0.0)], closed: false };
        // outer 50, hole 30, island 10 inside the hole, open line
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0), square(20.0, 20.0, 10.0), open];
        assert_eq!(outer_contours(&paths), vec![true, false, true, false]);
        let g = generate(&tabs_project(4, 2.0, paths), &Settings::default(), &JobOptions::default());
        let (segs, stats) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        // 4 tabs on the outer square and 4 on the island, 2 mm each
        assert!((stats.cut_mm - (200.0 + 120.0 + 40.0 + 40.0 - 16.0)).abs() < 1e-6, "{}", stats.cut_mm);
        for s in segs.iter().filter(|s| s.s.is_none()) {
            // no laser-off move along the hole (x or y on 10 / 40 within 10..40)
            let on_hole = |p: P| ((p.x - 10.0).abs() < 1e-9 || (p.x - 40.0).abs() < 1e-9 || (p.y - 10.0).abs() < 1e-9 || (p.y - 40.0).abs() < 1e-9)
                && (10.0..=40.0).contains(&p.x)
                && (10.0..=40.0).contains(&p.y);
            assert!(!(on_hole(s.a) && on_hole(s.b)), "tab on the hole: {s:?}");
        }
        // tabs are G1 at S0, never G0 mid-contour; the burn resumes with an S word
        assert!(g.contains(" S0\n"), "{g}");
        let g0 = g.lines().filter(|l| l.starts_with("G0")).count();
        let plain = generate(&tabs_project(0, 2.0, vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0), square(20.0, 20.0, 10.0), PathData { pts: vec![P::new(60.0, 0.0), P::new(100.0, 0.0)], closed: false }]), &Settings::default(), &JobOptions::default());
        assert_eq!(g0, plain.lines().filter(|l| l.starts_with("G0")).count());
    }

    #[test]
    fn tabs_off_is_byte_identical_and_width_ignored() {
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 5.0)];
        let plain = generate(&project_with(LayerMode::Line, paths.clone()), &Settings::default(), &JobOptions::default());
        assert_eq!(plain, generate(&tabs_project(0, 7.0, paths), &Settings::default(), &JobOptions::default()));
    }

    #[test]
    fn tabs_multiple_passes() {
        let paths = vec![square(0.0, 0.0, 20.0)];
        let mut p = tabs_project(2, 2.0, paths);
        p.layers[0].passes = 3;
        let burn = |p: &Project| interpret(&generate(p, &Settings::default(), &JobOptions::default()), &Settings::default(), 18000.0, 2000.0).1.cut_mm;
        // tabs on every pass
        assert!((burn(&p) - 3.0 * (80.0 - 4.0)).abs() < 1e-6, "{}", burn(&p));
        // tabs on the last pass only: two full passes, then one with gaps
        p.layers[0].tabs_on_last_passes_only = true;
        assert!((burn(&p) - (2.0 * 80.0 + 76.0)).abs() < 1e-6, "{}", burn(&p));
        // a single pass is the last pass
        p.layers[0].passes = 1;
        assert!((burn(&p) - 76.0).abs() < 1e-6, "{}", burn(&p));
    }

    #[test]
    fn tabs_go_on_the_kerf_offset_path() {
        let mut p = tabs_project(4, 2.0, vec![square(0.0, 0.0, 20.0)]);
        p.layers[0].kerf_offset = 1.0;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let (segs, stats) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        let want = 80.0 + std::f64::consts::TAU - 8.0;
        assert!((stats.cut_mm - want).abs() < 0.05, "{} vs {want}", stats.cut_mm);
        // gaps lie on the offset outline (1 mm outside the square), off the rounded corners
        let gaps: Vec<&Seg> = segs.iter().filter(|s| s.s.is_none() && s.a.dist(s.b) > 1.0).collect();
        assert_eq!(gaps.len(), 4, "{g}");
        for s in gaps {
            let on_edge = |q: P| (q.x + 1.0).abs() < 1e-6 || (q.x - 21.0).abs() < 1e-6 || (q.y + 1.0).abs() < 1e-6 || (q.y - 21.0).abs() < 1e-6;
            assert!(on_edge(s.a) && on_edge(s.b) && (s.a.dist(s.b) - 2.0).abs() < 1e-3, "{s:?}");
        }
    }

    #[test]
    fn offset_applies() {
        let p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        let g = generate(&p, &Settings::default(), &JobOptions { offset: P::new(100.0, 200.0) });
        assert!(g.contains("X110 Y200") || g.contains("X100 Y200"), "{g}");
        assert!(!g.contains("X0 Y0"));
    }

    #[test]
    fn anchor_offset_all_nine() {
        // job bbox x 10..50, y 20..80; head at (200, 100)
        let bb = BBox { min: P::new(10.0, 20.0), max: P::new(50.0, 80.0) };
        let head = P::new(200.0, 100.0);
        let want = [
            (StartAnchor::TopLeft, P::new(10.0, 80.0)),
            (StartAnchor::Top, P::new(30.0, 80.0)),
            (StartAnchor::TopRight, P::new(50.0, 80.0)),
            (StartAnchor::Left, P::new(10.0, 50.0)),
            (StartAnchor::Center, P::new(30.0, 50.0)),
            (StartAnchor::Right, P::new(50.0, 50.0)),
            (StartAnchor::BottomLeft, P::new(10.0, 20.0)),
            (StartAnchor::Bottom, P::new(30.0, 20.0)),
            (StartAnchor::BottomRight, P::new(50.0, 20.0)),
        ];
        assert_eq!(want.len(), StartAnchor::GRID.len());
        for (a, job_pt) in want {
            let off = anchor_offset(&bb, a, head);
            // the anchor point lands exactly on the head …
            assert_eq!(P::new(job_pt.x + off.x, job_pt.y + off.y), head, "{a:?}");
            // … and the moved box keeps its size
            let moved = bb.translated(off);
            assert!((moved.width() - 40.0).abs() < 1e-12 && (moved.height() - 60.0).abs() < 1e-12);
            assert!(moved.contains(head), "{a:?}");
        }
    }

    #[test]
    fn default_anchor_matches_old_behaviour() {
        assert_eq!(StartAnchor::default(), StartAnchor::BottomLeft);
        assert_eq!(Settings::default().start_anchor, StartAnchor::BottomLeft);
        assert_eq!(Settings::default().frame_shape, FrameShape::Box);
        // old settings files (no new keys) load with the old behaviour
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300.0}"#).unwrap();
        assert_eq!((s.start_anchor, s.frame_shape), (StartAnchor::BottomLeft, FrameShape::Box));
        // old formula: head - bbox.min, bit for bit
        let bb = BBox { min: P::new(1.1, 2.2), max: P::new(3.3, 4.4) };
        let head = P::new(123.456, 78.9);
        let old = P::new(head.x - bb.min.x, head.y - bb.min.y);
        assert_eq!(anchor_offset(&bb, StartAnchor::BottomLeft, head), old);
        let p = project_with(LayerMode::Line, vec![square(1.1, 2.2, 2.2)]);
        let g_old = generate(&p, &Settings::default(), &JobOptions { offset: old });
        let g_new = generate(&p, &Settings::default(), &JobOptions { offset: anchor_offset(&p.output_bbox(), StartAnchor::default(), head) });
        assert_eq!(g_old, g_new);
    }

    #[test]
    fn box_frame_unchanged_and_hull_frame_traces_hull() {
        let s = Settings { frame_power: 5.0, ..Settings::default() };
        // two squares on a diagonal: the hull cuts the two empty corners
        let p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0), square(30.0, 30.0, 10.0)]);
        let bb = p.output_bbox();
        let opts = JobOptions { offset: P::new(5.0, 5.0) };
        assert_eq!(frame_path(&frame_outline(&p, FrameShape::Box), &s, &opts), frame(&bb, &s, &opts));
        let hull = frame_outline(&p, FrameShape::Hull);
        assert_eq!(hull.first(), hull.last());
        assert_eq!(hull.len(), 7, "{hull:?}"); // 6 hull vertices + closing point
        assert!(!hull.contains(&P::new(40.0, 0.0)) && !hull.contains(&P::new(0.0, 40.0)));
        let g = frame_path(&hull, &s, &opts);
        assert!(g.contains("M3 S0") && g.contains(" S50 F3000"), "{g}");
        assert!(g.starts_with("G21\nG90\nM3 S0\nG0 X5 Y5\n"), "{g}");
        let (_, st) = interpret(&g, &s, 18000.0, 2000.0);
        let perim = 4.0 * 10.0 + 2.0 * (30.0f64.powi(2) * 2.0).sqrt();
        assert!((st.cut_mm - perim).abs() < 1e-9, "{} vs {perim}", st.cut_mm);
        // a single straight line has no area: hull falls back to the box
        let line = project_with(LayerMode::Line, vec![PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0)], closed: false }]);
        assert_eq!(frame_outline(&line, FrameShape::Hull), frame_outline(&line, FrameShape::Box));
        assert!(frame_outline(&Project::default(), FrameShape::Hull).is_empty());
    }

    #[test]
    fn selection_frame_ignores_unselected_geometry() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        for (id, x, y) in [(2, 30.0, 30.0), (3, 80.0, 0.0)] {
            p.objects.push(Object { id, transform: Affine::translate(x, y), ..p.objects[0].clone() });
        }
        p.layers[0].output = false;
        let ids = BTreeSet::from([1, 2]);
        let bb = p.selection_output_bbox(&ids);
        let box_outline = frame_outline_for_selection(&p, &ids, bb, FrameShape::Box);
        assert_eq!(box_outline, [P::new(0.0, 0.0), P::new(40.0, 0.0), P::new(40.0, 40.0), P::new(0.0, 40.0), P::new(0.0, 0.0)]);
        let hull = frame_outline_for_selection(&p, &ids, bb, FrameShape::Hull);
        assert_eq!(hull, [P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(40.0, 30.0), P::new(40.0, 40.0), P::new(30.0, 40.0), P::new(0.0, 10.0), P::new(0.0, 0.0)]);

        let ids = BTreeSet::new();
        assert!(frame_outline_for_selection(&p, &ids, p.selection_output_bbox(&ids), FrameShape::Hull).is_empty());
    }

    #[test]
    fn fill_hole_is_skipped() {
        let p = project_with(LayerMode::Fill, vec![square(0.0, 0.0, 30.0), square(10.0, 10.0, 10.0)]);
        let s = Settings { s_max: 1000, ..Settings::default() };
        let g = generate(&p, &s, &JobOptions::default());
        let (segs, stats) = interpret(&g, &s, 18000.0, 2000.0);
        // no burning segment may cross the hole's centre
        for seg in segs.iter().filter(|s| s.s.is_some()) {
            let y = seg.a.y;
            if (10.0..20.0).contains(&y) {
                let (lo, hi) = (seg.a.x.min(seg.b.x), seg.a.x.max(seg.b.x));
                assert!(!(lo < 15.0 && hi > 15.0), "burn crosses hole: {seg:?}");
            }
        }
        // area 900-100 = 800 mm² at 0.1mm interval ≈ 8000 mm of burn
        assert!((stats.cut_mm - 8000.0).abs() < 50.0, "{}", stats.cut_mm);
    }

    #[test]
    fn image_threshold() {
        // 2x1 image: left black, right white; 10mm x 5mm
        let img = RasterImage::new(2, 1, vec![0, 255]);
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        l.dither = Dither::Threshold;
        l.interval = 1.0;
        l.overscan = 0.0;
        p.layers.push(l);
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::scale(10.0, 5.0),
            kind: ObjKind::Image(Arc::new(img)),
            nonzero_fill: false,
            link_base: None,
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let (segs, stats) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        for s in segs.iter().filter(|s| s.s.is_some()) {
            assert!(s.a.x <= 5.0 + 1e-9 && s.b.x <= 5.0 + 1e-9, "{s:?}");
        }
        assert!((stats.cut_mm - 25.0).abs() < 1e-6, "{}\n{g}", stats.cut_mm);
    }

    // ------------------------------------------------------------ fill scan angle

    fn rect(x: f64, y: f64, w: f64, h: f64) -> PathData {
        PathData {
            pts: vec![P::new(x, y), P::new(x + w, y), P::new(x + w, y + h), P::new(x, y + h), P::new(x, y)],
            closed: true,
        }
    }

    fn fill_project(paths: Vec<PathData>, angle: f64, crosshatch: bool) -> Project {
        let mut p = project_with(LayerMode::Fill, paths);
        p.layers[0].interval = 1.0;
        p.layers[0].scan_angle = angle;
        p.layers[0].crosshatch = crosshatch;
        p
    }

    fn burn_segs(segs: &[Seg]) -> Vec<&Seg> {
        segs.iter().filter(|s| s.s.is_some_and(|v| v > 0)).collect()
    }

    #[test]
    fn fill_individually_finishes_one_shape_before_the_next() {
        let mut p = fill_project(vec![rect(100.0, 0.0, 20.0, 20.0), rect(0.0, 0.0, 20.0, 20.0)], 0.0, false);
        let s = Settings::default();
        let (_, _, combined) = run(&p, &s);
        p.layers[0].fill_individually = true;
        let (_, segs, individual) = run(&p, &s);
        assert!(individual.rapid_mm < combined.rapid_mm / 3.0, "{individual:?} vs {combined:?}");
        assert_eq!(individual.cut_mm, combined.cut_mm);

        let burn = burn_segs(&segs);
        assert_eq!(burn.len(), 40);
        for (i, seg) in burn.iter().enumerate() {
            let (lo, hi) = if i < 20 { (0.0, 20.0) } else { (100.0, 120.0) };
            assert!((lo..=hi).contains(&seg.a.x) && (lo..=hi).contains(&seg.b.x), "{i}: {seg:?}");
        }
    }

    #[test]
    fn fill_individually_preserves_holes() {
        let paths = vec![rect(0.0, 0.0, 40.0, 40.0), rect(12.0, 12.0, 16.0, 16.0), rect(100.0, 0.0, 40.0, 40.0)];
        let mut p = fill_project(paths, 0.0, false);
        let s = Settings::default();
        let (_, _, combined) = run(&p, &s);
        p.layers[0].fill_individually = true;
        let (_, segs, individual) = run(&p, &s);
        assert_eq!(individual.cut_mm, 2.0 * 1600.0 - 256.0);
        assert!(individual.rapid_mm < combined.rapid_mm);
        for seg in burn_segs(&segs).into_iter().filter(|seg| seg.a.y > 12.0 && seg.a.y < 28.0) {
            assert!(seg.a.x.max(seg.b.x) <= 12.0 || seg.a.x.min(seg.b.x) >= 28.0, "{seg:?}");
        }
    }

    #[test]
    fn fill_individually_groups_transitively_crossing_contours() {
        let paths = [
            rect(0.0, 4.0, 12.0, 2.0),
            rect(15.0, 8.0, 2.0, 2.0),
            rect(3.0, 0.0, 2.0, 12.0),
            rect(0.0, 8.0, 12.0, 2.0),
        ];
        let contours = paths.into_iter().map(|p| FillContour { pts: p.pts, object: 0, nonzero_fill: false }).collect();
        let groups = fill_components(contours);
        assert_eq!(groups.iter().map(|(_, polys)| polys.len()).collect::<Vec<_>>(), [3, 1]);
    }

    #[test]
    fn fill_individually_groups_touching_and_nested_contours_in_input_order() {
        let polys = vec![
            rect(0.0, 20.0, 2.0, 2.0).pts,
            rect(0.0, 0.0, 2.0, 2.0).pts,
            rect(2.0, 20.0, 2.0, 2.0).pts,
            rect(0.0, 40.0, 2.0, 2.0).pts,
            rect(4.0, 22.0, 2.0, 2.0).pts,
            rect(0.5, 0.5, 1.0, 1.0).pts,
            vec![P::new(10.0, 0.0), P::new(14.0, 0.0), P::new(10.0, 4.0)],
            vec![P::new(14.0, 4.0), P::new(11.0, 4.0), P::new(14.0, 1.0)],
        ];
        let expected: [(BBox, Vec<Vec<P>>); 5] = [&[0, 2, 4][..], &[1, 5], &[3], &[6], &[7]]
            .map(|ids| (BBox::of_points(ids.iter().flat_map(|&i| &polys[i])), ids.iter().map(|&i| polys[i].clone()).collect()));
        let contours = polys.into_iter().map(|pts| FillContour { pts, object: 0, nonzero_fill: false }).collect();
        let groups: Vec<_> = fill_components(contours)
            .into_iter()
            .map(|(bb, group)| (bb, group.into_iter().map(|p| p.pts).collect::<Vec<_>>()))
            .collect();
        assert_eq!(groups, expected);
        assert!(fill_components(vec![]).is_empty());
    }

    #[test]
    fn fill_individually_emits_a_vertical_column_in_nearest_order() {
        let mut p = fill_project((0..24).rev().map(|i| rect(0.0, (i * 4) as f64, 4.0, 1.0)).collect(), 0.0, false);
        p.layers[0].fill_individually = true;
        let (_, segs, _) = run(&p, &Settings::default());
        let rows: Vec<_> = burn_segs(&segs).iter().map(|s| (s.a.y, s.b.y)).collect();
        let expected: Vec<_> = (0..24)
            .map(|i| {
                let y = (i * 4) as f64 + 0.5;
                (y, y)
            })
            .collect();
        assert_eq!(rows, expected);
    }

    #[test]
    fn fill_individually_breaks_distance_ties_in_swap_remove_order() {
        let mut p = fill_project(
            vec![rect(0.0, 0.0, 0.0, 0.0), rect(-20.0, 0.0, 4.0, 1.0), rect(16.0, 0.0, 4.0, 1.0)],
            0.0,
            false,
        );
        p.layers[0].fill_individually = true;
        let (gcode, segs, _) = run(&p, &Settings::default());
        let starts: Vec<_> = burn_segs(&segs).iter().map(|s| s.a.x).collect();
        assert_eq!(starts, [16.0, -20.0]);
        assert_eq!(run(&p, &Settings::default()).0, gcode);
    }

    #[test]
    fn fill_individually_keeps_crosshatch_passes_with_each_shape() {
        let paths = vec![rect(0.0, 0.0, 20.0, 20.0), rect(100.0, 0.0, 20.0, 20.0)];
        let mut p = fill_project(paths, 45.0, true);
        p.layers[0].fill_individually = true;
        let (_, segs, stats) = run(&p, &Settings::default());
        assert!((stats.cut_mm - 1600.0).abs() < 5.0, "{stats:?}");

        let mut directions = vec![];
        for seg in burn_segs(&segs) {
            let (dx, dy) = (seg.b.x - seg.a.x, seg.b.y - seg.a.y);
            assert!((dx.abs() - dy.abs()).abs() < 0.002, "{seg:?}");
            let shape = seg.a.x > 60.0;
            assert_eq!(shape, seg.b.x > 60.0, "{seg:?}");
            directions.push((shape, dx * dy > 0.0));
        }
        directions.dedup();
        assert_eq!(directions, [(false, true), (false, false), (true, true), (true, false)]);
    }

    #[test]
    fn fill_individually_without_contours_matches_combined() {
        let mut p = fill_project(vec![], 45.0, true);
        let s = Settings::default();
        let (combined, _, _) = run(&p, &s);
        p.layers[0].fill_individually = true;
        assert_eq!(run(&p, &s).0, combined);
    }

    #[test]
    fn fill_individually_can_cancel_after_first_shape() {
        let mut p = fill_project(vec![rect(0.0, 0.0, 20.0, 20.0), rect(100.0, 0.0, 20.0, 20.0)], 0.0, false);
        p.layers[0].fill_individually = true;
        let progress = std::cell::Cell::new(0.0);
        let out = generate_with(&p, &Settings::default(), &JobOptions::default(), &|fraction| {
            assert!(fraction >= progress.replace(fraction));
            fraction < 0.6
        });
        assert!(out.is_none());
        assert!((0.6..1.0).contains(&progress.get()));
    }

    /// cargo test --release --locked --no-default-features --lib fill_individually_measure -- --ignored --nocapture
    #[test]
    #[ignore]
    fn fill_individually_measure() {
        use std::hint::black_box;
        use std::time::Instant;

        for (scenario, count) in [("grid", 2_000), ("grid", 4_000), ("grid", 8_000), ("column", 4_000), ("nested pairs", 2_000)] {
            let paths = (0..count)
                .map(|i| match scenario {
                    "column" => rect(0.0, (i * 10) as f64, 6.0, 6.0),
                    "nested pairs" => {
                        let (x, y) = (((i / 2) % 100 * 10) as f64, ((i / 2) / 100 * 10) as f64);
                        if i % 2 == 0 { rect(x, y, 6.0, 6.0) } else { rect(x + 2.0, y + 2.0, 2.0, 2.0) }
                    }
                    _ => rect((i % 100 * 10) as f64, (i / 100 * 10) as f64, 6.0, 6.0),
                })
                .collect::<Vec<_>>();
            let polys = paths.iter().map(|p| p.pts.clone()).collect::<Vec<_>>();
            let mut project = fill_project(paths, 0.0, false);
            let layer = &mut project.layers[0];
            layer.fill_individually = true;
            let objects: Vec<_> = project.objects.iter().collect();
            let settings = Settings::default();
            let mut grouping = Vec::new();
            let mut emission = Vec::new();
            for _ in 0..7 {
                let input = polys.iter().map(|pts| FillContour { pts: pts.clone(), object: 0, nonzero_fill: false }).collect();
                let t = Instant::now();
                let groups = black_box(fill_components(black_box(input)));
                grouping.push(t.elapsed());
                drop(groups);

                let mut emitter = Emitter::new(&settings, &JobOptions::default());
                let t = Instant::now();
                emit_fill(&mut emitter, black_box(layer), black_box(&objects));
                emission.push(t.elapsed());
                black_box(emitter.out);
            }
            grouping.sort_unstable();
            emission.sort_unstable();
            // Nearest-rank p95 is the largest of seven samples.
            println!(
                "{scenario:>12} {count:>5} shapes: fill_components median {:?}, p95 {:?}; emit_fill median {:?}, p95 {:?}",
                grouping[3], grouping[6], emission[3], emission[6]
            );
        }
    }

    #[test]
    fn fill_unions_overlapping_same_color_svg_shapes() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="20mm" viewBox="0 0 30 20">
            <rect x="5" y="5" width="10" height="10" fill="#000000"/>
            <rect x="10" y="5" width="10" height="10" fill="#000000"/>
        </svg>"##;
        let mut p = Project::default();
        crate::import::import_svg_str(&mut p, svg, Settings::default().curve_tolerance).unwrap();
        let (_, segs, stats) = run(&p, &Settings::default());
        assert!((stats.cut_mm - 1500.0).abs() < 1e-6, "expected 1500 mm union burn, got {}", stats.cut_mm);
        let burn = burn_segs(&segs);
        assert_eq!(burn.len(), 100);
        for seg in burn {
            let (lo, hi) = (seg.a.x.min(seg.b.x), seg.a.x.max(seg.b.x));
            assert!((lo - 5.0).abs() < 1e-3 && (hi - 20.0).abs() < 1e-3, "{seg:?}");
        }
    }

    #[test]
    fn fill_unions_nested_and_partial_overlaps_while_preserving_object_holes() {
        // Nested + triple-overlapping separate objects stay solid.
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Fill);
        l.interval = 1.0;
        p.layers.push(l);
        for (id, r) in [(1, rect(0.0, 0.0, 30.0, 30.0)), (2, rect(5.0, 5.0, 20.0, 20.0)), (3, rect(10.0, 10.0, 10.0, 10.0))] {
            p.objects.push(Object { id, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![r]), nonzero_fill: false, link_base: None });
        }
        let (_, _, stats) = run(&p, &Settings::default());
        assert!((stats.cut_mm - 900.0).abs() < 1e-6, "nested/triple overlap: {}", stats.cut_mm);

        // Object 1 has a hole; object 2 overlaps part of object 1 and part of its hole.
        p.objects.clear();
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![rect(0.0, 0.0, 40.0, 40.0), rect(10.0, 10.0, 20.0, 20.0)]),
            nonzero_fill: false,
            link_base: None,
        });
        p.objects.push(Object {
            id: 2,
            layer: 0,
            transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![rect(20.0, 0.0, 30.0, 40.0)]),
            nonzero_fill: false,
            link_base: None,
        });
        let (_, segs, stats) = run(&p, &Settings::default());
        assert!((stats.cut_mm - 1800.0).abs() < 1e-6, "hole + overlapping object: {}", stats.cut_mm);
        for seg in burn_segs(&segs).into_iter().filter(|seg| seg.a.y > 10.0 && seg.a.y < 30.0) {
            let (lo, hi) = (seg.a.x.min(seg.b.x), seg.a.x.max(seg.b.x));
            assert!(hi <= 10.0 + 1e-6 || lo >= 20.0 - 1e-6, "burned uncovered hole: {seg:?}");
        }
    }

    #[test]
    fn fill_unions_overlapping_objects_with_fill_individually_and_touching_angled_edges() {
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Fill);
        l.interval = 1.0;
        l.fill_individually = true;
        p.layers.push(l);
        for (id, r) in [(1, rect(100.0, 0.0, 20.0, 20.0)), (2, rect(0.0, 0.0, 20.0, 20.0)), (3, rect(10.0, 0.0, 20.0, 20.0))] {
            p.objects.push(Object { id, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![r]), nonzero_fill: false, link_base: None });
        }
        let (_, segs, stats) = run(&p, &Settings::default());
        assert!((stats.cut_mm - 1000.0).abs() < 1e-6, "fill_individually overlap: {}", stats.cut_mm);
        let burn = burn_segs(&segs);
        assert_eq!(burn.len(), 40);
        for (i, seg) in burn.iter().enumerate() {
            let (lo, hi) = if i < 20 { (0.0, 30.0) } else { (100.0, 120.0) };
            assert!((seg.a.x.min(seg.b.x) - lo).abs() < 1e-3 && (seg.a.x.max(seg.b.x) - hi).abs() < 1e-3, "{i}: {seg:?}");
        }

        // Adjacent touching objects rotated by 45 degrees merge cleanly without a seam gap.
        let mut q = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Fill);
        l.interval = 1.0;
        l.scan_angle = 45.0;
        q.layers.push(l);
        q.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![rect(0.0, 0.0, 10.0, 10.0)]), nonzero_fill: false, link_base: None });
        q.objects.push(Object { id: 2, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![rect(10.0, 0.0, 10.0, 10.0)]), nonzero_fill: false, link_base: None });
        let (_, segs, stats) = run(&q, &Settings::default());
        assert!((stats.cut_mm - 200.0).abs() < 5.0, "touching 45 deg: {}", stats.cut_mm);
        // Each scanline crossing the convex 20x10 rectangle should produce at most one burn segment.
        let burn = burn_segs(&segs);
        assert!(burn.len() <= 22, "expected merged spans across shared edge, got {} segments", burn.len());
    }

    #[test]
    fn fill_angle_zero_and_full_turn_are_identical() {
        let s = Settings::default();
        let base = generate(&fill_project(vec![rect(0.0, 0.0, 30.0, 10.0)], 0.0, false), &s, &JobOptions::default());
        let turn = generate(&fill_project(vec![rect(0.0, 0.0, 30.0, 10.0)], 360.0, false), &s, &JobOptions::default());
        assert_eq!(base, turn);
    }

    #[test]
    fn fill_angle_90_is_transposed_0() {
        let s = no_rapids();
        // 30 x 10 rectangle at 90° must scan like a 10 x 30 rectangle at 0°: 30 lines of 10 mm
        let (g90, segs90, st90) = run(&fill_project(vec![rect(0.0, 0.0, 30.0, 10.0)], 90.0, false), &s);
        let (_, segs0, st0) = run(&fill_project(vec![rect(0.0, 0.0, 10.0, 30.0)], 0.0, false), &s);
        let (b90, b0) = (burn_segs(&segs90), burn_segs(&segs0));
        assert_eq!(b90.len(), 30, "{g90}");
        assert_eq!(b90.len(), b0.len());
        for b in &b90 {
            assert!((b.a.x - b.b.x).abs() < 1e-3, "not vertical: {b:?}");
            assert!(((b.a.y - b.b.y).abs() - 10.0).abs() < 1e-3, "{b:?}");
            assert!(b.a.x > 0.0 && b.a.x < 30.0, "{b:?}");
        }
        assert!((st90.cut_mm - st0.cut_mm).abs() < 0.05, "{} vs {}", st90.cut_mm, st0.cut_mm);
    }

    #[test]
    fn fill_angle_45_keeps_holes_unburned() {
        let s = Settings::default();
        // 40 mm square with a 16 mm square hole in the middle (even-odd)
        let p = fill_project(vec![rect(0.0, 0.0, 40.0, 40.0), rect(12.0, 12.0, 16.0, 16.0)], 45.0, false);
        let (g, segs, stats) = run(&p, &s);
        let b = burn_segs(&segs);
        assert!(!b.is_empty(), "{g}");
        let hole = [P::new(12.05, 12.05), P::new(27.95, 12.05), P::new(27.95, 27.95), P::new(12.05, 27.95)];
        let outer = [P::new(-0.01, -0.01), P::new(40.01, -0.01), P::new(40.01, 40.01), P::new(-0.01, 40.01)];
        for seg in &b {
            let (dx, dy) = (seg.b.x - seg.a.x, seg.b.y - seg.a.y);
            assert!((dx.abs() - dy.abs()).abs() < 1e-2, "not 45°: {seg:?}");
            for k in 0..=20 {
                let t = k as f64 / 20.0;
                let q = P::new(seg.a.x + dx * t, seg.a.y + dy * t);
                assert!(!point_in_polygon(q, &hole), "burn inside hole at {q:?}: {seg:?}");
                assert!(point_in_polygon(q, &outer), "burn outside shape at {q:?}: {seg:?}");
            }
        }
        // burned length ≈ area / interval = (1600 - 256) / 1
        assert!((stats.cut_mm - 1344.0).abs() < 30.0, "{}", stats.cut_mm);
    }

    #[test]
    fn crosshatch_doubles_burn() {
        let s = Settings::default();
        for angle in [0.0, 30.0] {
            let one = run(&fill_project(vec![rect(0.0, 0.0, 30.0, 20.0)], angle, false), &s).2;
            let two = run(&fill_project(vec![rect(0.0, 0.0, 30.0, 20.0)], angle, true), &s).2;
            let r = two.cut_mm / one.cut_mm;
            assert!((r - 2.0).abs() < 0.05, "angle {angle}: ratio {r} ({} / {})", two.cut_mm, one.cut_mm);
            assert!(two.seconds > one.seconds * 1.5, "angle {angle}: {} vs {}", two.seconds, one.seconds);
        }
    }

    // ------------------------------------------------------------ seam & lead-in

    fn lead_project(paths: Vec<PathData>, set: impl Fn(&mut Layer)) -> Project {
        let mut p = project_with(LayerMode::Line, paths);
        set(&mut p.layers[0]);
        p
    }

    /// The burning moves of a job, in order.
    fn lit_burns(g: &str) -> Vec<Seg> {
        interpret(g, &Settings::default(), 18000.0, 2000.0).0.into_iter().filter(|s| s.s.is_some_and(|v| v > 0)).collect()
    }

    fn sq_poly(x: f64, y: f64, s: f64) -> Vec<P> {
        square(x, y, s).pts
    }

    #[test]
    fn lead_in_side_outer_vs_hole_both_orientations() {
        for reverse in [false, true] {
            let mut outer = sq_poly(0.0, 0.0, 50.0);
            let mut hole = sq_poly(10.0, 10.0, 30.0);
            if reverse {
                outer.reverse();
                hole.reverse();
            }
            // start mid-edge so the expected normal is unambiguous
            for pts in [&mut outer, &mut hole] {
                pts.pop();
                pts.insert(1, P::new((pts[0].x + pts[1].x) / 2.0, (pts[0].y + pts[1].y) / 2.0));
                pts.rotate_left(1);
                pts.push(pts[0]);
            }
            for kind in [LeadKind::Straight, LeadKind::Arc] {
                let lo = lead_in_points(&outer, false, 3.0, kind, 0.01);
                let lh = lead_in_points(&hole, true, 3.0, kind, 0.01);
                assert!(!lo.is_empty() && !lh.is_empty());
                for q in &lo {
                    assert!(!point_in_polygon(*q, &outer), "outer lead-in inside the part: {q:?} rev={reverse} {kind:?}");
                }
                for q in &lh {
                    assert!(point_in_polygon(*q, &hole), "hole lead-in outside the hole: {q:?} rev={reverse} {kind:?}");
                }
                // the lead-in starts `len` away from the contour
                let d = |q: P, pts: &[P]| pts.windows(2).map(|w| crate::geom::dist_point_segment(q, w[0], w[1])).fold(f64::INFINITY, f64::min);
                assert!((d(lo[0], &outer) - 3.0).abs() < 1e-6, "{:?}", lo[0]);
                assert!((d(lh[0], &hole) - 3.0).abs() < 1e-6, "{:?}", lh[0]);
            }
        }
        // an arc joins tangentially: its last chord is nearly parallel to the first segment
        let c = circle(P::new(0.0, 0.0), 10.0, 200);
        let arc = lead_in_points(&c.pts, false, 2.0, LeadKind::Arc, 0.01);
        let (a, b) = (*arc.last().unwrap(), c.pts[0]);
        let t0 = P::new(c.pts[1].x - b.x, c.pts[1].y - b.y);
        let cosang = ((b.x - a.x) * t0.x + (b.y - a.y) * t0.y) / (a.dist(b) * t0.x.hypot(t0.y));
        assert!(cosang > 0.9, "{cosang}");
    }

    #[test]
    fn lead_in_in_job_burns_from_scrap_and_never_crosses_the_part() {
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0)];
        let p = lead_project(paths, |l| l.lead_in = 3.0);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let segs = lit_burns(&g);
        // 2 contours × (120 or 200) + 2 × 3 mm lead-in
        let total: f64 = segs.iter().map(|s| s.a.dist(s.b)).sum();
        assert!((total - (200.0 + 120.0 + 6.0)).abs() < 0.01, "{total}\n{g}");
        // every burn point is on a contour or in the scrap (outside 0..50 or inside 10..40)
        let in_part = |q: P| (q.x > 1e-9 && q.x < 50.0 - 1e-9 && q.y > 1e-9 && q.y < 50.0 - 1e-9) && !(q.x > 10.0 - 1e-9 && q.x < 40.0 + 1e-9 && q.y > 10.0 - 1e-9 && q.y < 40.0 + 1e-9);
        for s in &segs {
            let m = P::new((s.a.x + s.b.x) / 2.0, (s.a.y + s.b.y) / 2.0);
            assert!(!in_part(m) && !in_part(s.a) && !in_part(s.b), "burn inside the part: {s:?}\n{g}");
        }
        // the first G0 of each contour lands off the contour (lead-in start)
        let g0: Vec<&str> = g.lines().filter(|l| l.starts_with("G0")).collect();
        assert_eq!(g0.len(), 2, "{g}");
        // The inner seam is at a corner; the outer seam projects onto its bottom edge.
        assert_eq!(g0, ["G0 X12.121 Y12.121", "G0 X10 Y-3"], "{g}");
    }

    #[test]
    fn lead_in_shrinks_or_drops_in_a_tiny_hole() {
        // a 2 mm hole can't take a 3 mm lead-in: it shrinks to fit inside the hole
        let paths = vec![square(0.0, 0.0, 30.0), square(10.0, 10.0, 2.0)];
        let p = lead_project(paths.clone(), |l| {
            l.lead_in = 3.0;
            l.lead_in_kind = LeadKind::Straight;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let first = lit_burns(&g)[0];
        assert!(first.a.x > 10.0 && first.a.x < 12.0 && first.a.y > 10.0 && first.a.y < 12.0, "{first:?}\n{g}");
        assert!((first.a.dist(first.b) - 1.5).abs() < 1e-3, "lead-in should be 3/2 = 1.5 mm: {first:?}");
        // a 0.2 mm hole: nothing fits, no lead-in at all
        let p = lead_project(vec![square(0.0, 0.0, 30.0), square(10.0, 10.0, 0.2)], |l| l.lead_in = 3.0);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert_eq!(g.lines().find(|l| l.starts_with("G0")), Some("G0 X10 Y10"), "{g}");
        // a neighbouring part blocks the outer lead-in of a square right next to it
        let pts = [square(0.0, 0.0, 10.0), square(-4.5, -4.5, 0.5)];
        let obstacles: Vec<(BBox, Vec<P>)> = pts[1..].iter().map(|p| (BBox::of_points(&p.pts), p.pts.clone())).collect();
        let others: Vec<&(BBox, Vec<P>)> = obstacles.iter().collect();
        let cut = add_lead(CutPath::solid(pts[0].pts.clone()), false, 6.0, LeadKind::Straight, 0.0, 0.01, &others);
        // 6 mm along the diagonal from (0,0) runs into the little square; 3 mm fits
        let h = 3.0 * 0.5f64.sqrt();
        assert!(cut.pts[0].dist(P::new(-h, -h)) < 1e-9, "{:?}", cut.pts);
        assert_eq!(cut.burn.len(), cut.pts.len() - 1);
    }

    /// Contours of a job: the moves after each G0, as (from, to, burning).
    fn contours(g: &str) -> Vec<Vec<(P, P, bool)>> {
        let mut out: Vec<Vec<(P, P, bool)>> = Vec::new();
        let (mut pos, mut s) = (P::default(), 0i64);
        for l in g.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            if w.is_empty() || (w[0] != "G0" && w[0] != "G1") {
                continue;
            }
            let mut q = pos;
            for x in &w[1..] {
                let v: f64 = x[1..].parse().unwrap();
                match &x[..1] {
                    "X" => q.x = v,
                    "Y" => q.y = v,
                    "S" => s = v as i64,
                    _ => {}
                }
            }
            if w[0] == "G0" {
                out.push(Vec::new());
            } else if let Some(c) = out.last_mut() {
                c.push((pos, q, s > 0));
            }
            pos = q;
        }
        out.retain(|c| !c.is_empty());
        out
    }

    #[test]
    fn cuts_without_tab_gaps_route_from_the_current_head_on_later_passes() {
        for (size, overcut) in [(1.0, 0.0), (10.0, 20.0)] {
            let mut p = lead_project(vec![square(5.0, 5.0, size), square(45.0, 5.0, size)], |l| {
                l.passes = 2;
                l.seam = Seam::Nearest;
                l.tab_count = 2;
                l.tab_width = 2.0;
                l.overcut = overcut;
            });
            let with_tabs = generate(&p, &Settings::default(), &JobOptions::default());
            p.layers[0].tab_count = 0;
            let no_tabs = generate(&p, &Settings::default(), &JobOptions::default());
            let rapids = |g: &str| {
                g.lines()
                    .filter(|line| line.starts_with("G0 "))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(rapids(&with_tabs), rapids(&no_tabs), "size: {size}, overcut: {overcut}");
            assert_eq!(with_tabs, no_tabs);
        }
    }

    #[test]
    fn short_overcut_preserves_tab_gaps_across_passes() {
        check_overcut_tab_gaps(8.0);
    }

    #[test]
    fn long_overcut_preserves_tab_gaps_across_passes() {
        check_overcut_tab_gaps(24.0);
    }

    fn check_overcut_tab_gaps(overcut: f64) {
        let mut p = lead_project(vec![square(5.0, 5.0, 40.0)], |l| {
            l.seam = Seam::Nearest;
            l.tab_count = 3;
            l.tab_width = 2.0;
            l.overcut = overcut;
        });
        let gaps = |p: &Project| {
            let g = generate(p, &Settings::default(), &JobOptions::default());
            contours(&g)
                .into_iter()
                .flatten()
                .filter_map(|(a, b, burn)| (!burn).then_some((a, b)))
                .collect::<Vec<_>>()
        };
        let first = gaps(&p);
        assert_eq!(first.len(), 3);
        p.layers[0].passes = 3;
        assert_eq!(gaps(&p), first.repeat(3), "overcut: {overcut}");
    }

    #[test]
    fn lead_in_composes_with_kerf_and_tabs() {
        let paths = vec![square(0.0, 0.0, 40.0), square(10.0, 10.0, 20.0)];
        let p = lead_project(paths, |l| {
            l.kerf_offset = 0.5;
            l.tab_count = 4;
            l.tab_width = 2.0;
            l.seam = Seam::LowerLeft;
            l.lead_in = 3.0;
            l.lead_in_kind = LeadKind::Arc;
            l.overcut = 1.0;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert_eq!(g, generate(&p, &Settings::default(), &JobOptions::default()));
        let c = contours(&g);
        assert_eq!(c.len(), 2, "{g}");
        // first the hole, shrunk by the kerf to 10.5..29.5: no tabs, lead-in inside it
        let in_hole = |q: P| q.x >= 10.5 - 1e-6 && q.x <= 29.5 + 1e-6 && q.y >= 10.5 - 1e-6 && q.y <= 29.5 + 1e-6;
        for &(a, b, burn) in &c[0] {
            assert!(burn, "tab on the hole");
            assert!(in_hole(a) && in_hole(b), "hole burn outside the hole: {a:?} {b:?}");
        }
        // lower-left seam moved 2 mm off the sharp corner of the hole; the 3 mm arc
        // doesn't fit in front of it and shrinks to 1.5 mm
        let seam = c[0].iter().find(|m| (m.1.y - 10.5).abs() < 1e-6 && m.1.x > 10.5).unwrap().1;
        assert!(seam.dist(P::new(12.5, 10.5)) < 1e-6, "{seam:?}");
        assert!(c[0][0].0.dist(P::new(11.0, 12.0)) < 1e-3, "{:?}", c[0][0]);
        // then the outer contour, grown to -0.5..40.5 with round corners
        let outer = &c[1];
        let off_outline = |q: P| {
            let dx = (-q.x).max(q.x - 40.0).max(0.0);
            let dy = (-q.y).max(q.y - 40.0).max(0.0);
            dx.hypot(dy)
        };
        for &(a, b, _) in outer {
            assert!(off_outline(a) >= 0.5 - 1e-3 && off_outline(b) >= 0.5 - 1e-3, "outer move inside the part: {a:?} {b:?}");
        }
        assert!(off_outline(outer[0].0) > 1.0, "lead-in must start out in the scrap: {:?}", outer[0].0);
        // the seam: first point on the offset outline, at the rounded lower-left corner
        let seam = outer.iter().map(|m| m.1).find(|&q| (off_outline(q) - 0.5).abs() < 1e-3).unwrap();
        assert!((seam.dist(P::new(0.0, 0.0)) - 0.5).abs() < 1e-3 && seam.x < -0.2 && seam.y < -0.2, "{seam:?}");
        // the lead-in burns
        assert!(outer.iter().take_while(|m| m.1 != seam).all(|m| m.2));
        // 4 tabs of 2 mm, none within overcut + width = 3 mm of the seam
        let gaps: Vec<&(P, P, bool)> = outer.iter().filter(|m| !m.2).collect();
        assert_eq!(gaps.len(), 4, "{g}");
        for &&(a, b, _) in &gaps {
            assert!((a.dist(b) - 2.0).abs() < 1e-3);
            assert!(a.dist(seam) > 3.0 && b.dist(seam) > 3.0, "tab on the seam: {a:?} {b:?}");
        }
        // overcut: the contour runs 1 mm past the seam, burning
        let last = outer.last().unwrap();
        assert!(last.2);
        let from = outer.iter().rposition(|m| m.0 == seam).unwrap();
        let after: f64 = outer[from..].iter().map(|m| m.0.dist(m.1)).sum();
        assert!((after - 1.0).abs() < 1e-3, "{after}");
    }

    #[test]
    fn tabs_keep_clear_of_the_start() {
        let c = circle(P::new(0.0, 0.0), 10.0, 200);
        let len = std::f64::consts::TAU * 10.0;
        for t in tab_intervals(&c.pts, 6, 2.0, 5.0) {
            assert!(t.0 >= 5.0 - 1e-9 && t.1 <= len - 5.0 + 1e-6, "{t:?}");
        }
        // 0 = unchanged
        assert_eq!(tab_intervals(&c.pts, 6, 2.0, 0.0), tab_intervals(&c.pts, 6, 2.0, 0.0));
    }

    #[test]
    fn seam_lower_left_is_deterministic() {
        // the same square, given with every possible start vertex and both directions,
        // always starts at the same spot: 2 mm along an edge from the (sharp) lower-left corner
        let base = vec![P::new(5.0, 5.0), P::new(25.0, 5.0), P::new(25.0, 15.0), P::new(5.0, 15.0)];
        for rev in [false, true] {
            for k in 0..4 {
                let mut v = base.clone();
                if rev {
                    v.reverse();
                }
                v.rotate_left(k);
                v.push(v[0]);
                let out = seam_lower_left(&v);
                // the corner's edges are 20 (bottom) and 10 (left) long: the start goes
                // onto the bottom one in both directions (outgoing when CCW, incoming when CW)
                assert_eq!(out[0], P::new(7.0, 5.0), "rev={rev} k={k} {out:?}");
                assert_eq!(out[0], *out.last().unwrap());
                assert_eq!(out.len(), 6);
                assert!((signed_area(&out).abs() - 200.0).abs() < 1e-9);
            }
        }
        // a smooth circle: the vertex nearest the lower-left bbox corner (225°), not moved
        let fine = circle(P::new(0.0, 0.0), 10.0, 72);
        assert_eq!(seam_lower_left(&fine.pts)[0], fine.pts[45]);
        // in a job, every square starts at its own lower-left seam whatever the head position
        let p = lead_project(vec![square(0.0, 0.0, 10.0), square(30.0, 30.0, 10.0)], |l| l.seam = Seam::LowerLeft);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let g0: Vec<&str> = g.lines().filter(|l| l.starts_with("G0")).collect();
        assert_eq!(g0, ["G0 X2 Y0", "G0 X32 Y30"], "{g}");
    }

    #[test]
    fn lead_settings_off_are_byte_identical() {
        let paths = vec![square(0.0, 0.0, 50.0), square(10.0, 10.0, 30.0), PathData { pts: vec![P::new(60.0, 0.0), P::new(100.0, 0.0)], closed: false }];
        let plain = generate(&project_with(LayerMode::Line, paths.clone()), &Settings::default(), &JobOptions::default());
        let p = lead_project(paths.clone(), |l| l.lead_in_kind = LeadKind::Arc);
        assert_eq!(plain, generate(&p, &Settings::default(), &JobOptions::default()));
        // open paths never get a lead-in or overcut
        let p = lead_project(vec![paths[2].clone()], |l| {
            l.lead_in = 3.0;
            l.overcut = 2.0;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let total: f64 = lit_burns(&g).iter().map(|s| s.a.dist(s.b)).sum();
        assert!((total - 40.0).abs() < 1e-9, "{g}");
    }

    #[test]
    fn overcut_reruns_the_start_but_not_through_a_tab() {
        let sq = sq_poly(0.0, 0.0, 10.0);
        let cut = add_lead(CutPath::solid(sq.clone()), false, 0.0, LeadKind::Straight, 3.0, 0.01, &[]);
        assert_eq!(cut.pts.len(), sq.len() + 1);
        assert_eq!(*cut.pts.last().unwrap(), P::new(3.0, 0.0));
        // overcut longer than the contour stops after one extra lap
        let cut = add_lead(CutPath::solid(sq.clone()), false, 0.0, LeadKind::Straight, 99.0, 0.01, &[]);
        let total: f64 = cut.pts.windows(2).map(|w| w[0].dist(w[1])).sum();
        assert!((total - 80.0).abs() < 1e-9);
        // a tab right at the start (no keep_clear) stays laser-off in the overcut
        let mut tabbed = CutPath::solid(sq);
        tabbed.pts.insert(1, P::new(1.0, 0.0));
        tabbed.burn = vec![false, true, true, true, true];
        let cut = add_lead(tabbed, false, 0.0, LeadKind::Straight, 3.0, 0.01, &[]);
        assert_eq!(&cut.burn[cut.burn.len() - 2..], &[false, true]);
    }

    // ------------------------------------------------------------ arcs

    /// The path `moves` traces from `start`, as dense points (arcs split finely).
    fn trace(start: P, moves: &[Move]) -> Vec<P> {
        let mut out = vec![start];
        let mut pos = start;
        for m in moves {
            match *m {
                Move::Line(q) => {
                    out.push(q);
                    pos = q;
                }
                Move::Arc { end, center, ccw } => {
                    out.extend(arc_points(pos, end, center, ccw).1);
                    pos = end;
                }
            }
        }
        out
    }

    /// Largest distance from any point of polyline `a` (densely sampled) to polyline `b`.
    fn max_dev(a: &[P], b: &[P]) -> f64 {
        let mut worst = 0.0f64;
        for w in a.windows(2) {
            for k in 0..=8 {
                let f = k as f64 / 8.0;
                let q = P::new(w[0].x + (w[1].x - w[0].x) * f, w[0].y + (w[1].y - w[0].y) * f);
                let d = b.windows(2).map(|v| crate::geom::dist_point_segment(q, v[0], v[1])).fold(f64::INFINITY, f64::min);
                worst = worst.max(d);
            }
        }
        worst
    }

    /// A circle flattened the way a curve tolerance would: chords within `tol`.
    fn flat_circle(c: P, r: f64, tol: f64, ccw: bool) -> Vec<P> {
        let n = (std::f64::consts::TAU / (2.0 * (1.0 - tol / r).acos())).ceil() as usize;
        let mut pts = circle(c, r, n).pts;
        if !ccw {
            pts.reverse();
        }
        pts
    }

    #[test]
    fn arcs_fit_within_tolerance_both_ways() {
        let tol = 0.02;
        for r in [1.5, 5.0, 25.0, 150.0] {
            let src = flat_circle(P::new(3.0, -2.0), r, tol, true);
            let moves = fit_arcs(&src, tol);
            let arcs = moves.iter().filter(|m| matches!(m, Move::Arc { .. })).count();
            // full circle: at least 2 arcs, and nothing much left as lines
            assert!(arcs >= 2, "r={r}: {moves:?}");
            assert!(moves.len() <= 4, "r={r}: {} moves for {} points", moves.len(), src.len());
            let got = trace(src[0], &moves);
            assert_eq!(*got.last().unwrap(), *src.last().unwrap());
            let (d1, d2) = (max_dev(&got, &src), max_dev(&src, &got));
            assert!(d1 <= tol + 1e-9 && d2 <= tol + 1e-9, "r={r}: deviation {d1} / {d2} > {tol}");
        }
    }

    fn burns(g: &str) -> Vec<Seg> {
        interpret(g, &Settings::default(), 18000.0, 2000.0).0.into_iter().filter(|s| s.s.is_some()).collect()
    }

    fn image_project(img: RasterImage, size: (f64, f64), setup: impl FnOnce(&mut Layer)) -> Project {
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        l.interval = 1.0;
        l.overscan = 0.0;
        setup(&mut l);
        p.layers.push(l);
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::scale(size.0, size.1),
            kind: ObjKind::Image(Arc::new(img)),
            nonzero_fill: false,
            link_base: None,
        });
        p
    }

    #[test]
    fn number_formatting() {
        assert_eq!(fmt(1.0), "1");
        assert_eq!(fmt(10.0), "10");
        assert_eq!(fmt(100.0), "100");
        assert_eq!(fmt(1.5), "1.5");
        assert_eq!(fmt(0.12345), "0.123");
        assert_eq!(fmt(-1.25), "-1.25");
        assert_eq!(fmt(-0.0001), "0");
        assert_eq!(fmt(0.0), "0");
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(fmt_duration(0.0), "0m 00s");
        assert_eq!(fmt_duration(59.4), "0m 59s");
        assert_eq!(fmt_duration(61.0), "1m 01s");
        assert_eq!(fmt_duration(3725.0), "1h 02m 05s");
    }

    #[test]
    fn preview_segments_track_streamed_commands_including_arc_chords() {
        let gcode = "; header\nG21\n\nG90\nG0 X10 Y0\nG3 X0 Y10 I-10 J0\n; footer\nM5\n";
        let (segs, stats) = interpret(gcode, &Settings::default(), EST_MAX_RATE, EST_ACCEL);
        assert_eq!(stats.lines, 5);
        assert_eq!(segs[0].command, 3);
        assert!(segs.len() > 2);
        assert!(segs[1..].iter().all(|seg| seg.command == 4));
    }

    #[test]
    fn empty_project_has_header_and_footer_only() {
        let g = generate(&Project::default(), &Settings::default(), &JobOptions::default());
        assert!(g.starts_with("; RigelCut job\nG21\nG90\nM4 S0\n"), "{g}");
        assert!(!g.contains("G0 ") && !g.contains("G1 "), "{g}");
        assert!(g.ends_with("M5\nM9\n"));
    }

    #[test]
    fn line_layers_cut_with_constant_power() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        p.layers.push(Layer::with_mode(1, [255, 0, 0], LayerMode::Fill));
        p.objects.push(Object { id: 2, layer: 1, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![square(20.0, 0.0, 10.0)]), nonzero_fill: false, link_base: None });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let modes: Vec<&str> = g.lines().filter(|l| l.starts_with("M3") || l.starts_with("M4")).collect();
        assert_eq!(modes, ["M4 S0", "M3 S0", "M4 S0"], "{g}");
        // Power is restated after a mode switch (M3/M4 S0 reset S).
        let after_m3 = g.split("M3 S0\n").nth(1).unwrap();
        let first_cut = after_m3.lines().find(|l| l.starts_with("G1") && !l.contains(" S0")).unwrap();
        assert!(first_cut.contains(" S600"), "{g}");
    }

    #[test]
    fn mark_layers_trace_outlines_with_dynamic_power() {
        let cut = generate(&project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]), &Settings::default(), &JobOptions::default());
        let mut p = project_with(LayerMode::Mark, vec![square(0.0, 0.0, 10.0)]);
        (p.layers[0].speed, p.layers[0].power) = (600.0, 60.0); // Cut defaults
        let mark = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(!mark.contains("M3"), "{mark}");
        // Same moves as Cut: only the mode line and the layer label differ.
        let moves = |g: &str| g.lines().filter(|l| l.starts_with('G')).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(moves(&mark), moves(&cut));
    }

    #[test]
    fn mark_ignores_cut_through_features() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 20.0)]);
        let l = &mut p.layers[0];
        (l.kerf_offset, l.tab_count, l.tab_width, l.lead_in, l.overcut) = (0.2, 2, 1.0, 2.0, 1.0);
        let cut = generate(&p, &Settings::default(), &JobOptions::default());
        p.layers[0].mode = LayerMode::Mark;
        let mark = generate(&p, &Settings::default(), &JobOptions::default());
        let plain = generate(&project_with(LayerMode::Mark, vec![square(0.0, 0.0, 20.0)]), &Settings::default(), &JobOptions::default());
        let moves = |g: &str| g.lines().filter(|l| l.starts_with('G')).map(|l| l.split(" S").next().unwrap().split(" F").next().unwrap().to_owned()).collect::<Vec<_>>();
        assert_ne!(moves(&cut), moves(&mark), "kerf/tabs/lead-in change the Cut path");
        assert_eq!(moves(&mark), moves(&plain), "Mark traces the plain outline");
    }

    #[test]
    fn disabled_layers_are_skipped() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        p.layers[0].output = false;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(!g.contains("G1 "), "{g}");
        assert!(!g.contains("; Layer"));
    }

    #[test]
    fn passes_repeat_the_layer() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        p.layers[0].passes = 3;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let (_, st) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        assert!((st.cut_mm - 120.0).abs() < 1e-6, "{}", st.cut_mm);
        // passes = 0 still runs once
        p.layers[0].passes = 0;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let (_, st) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        assert!((st.cut_mm - 40.0).abs() < 1e-6);
    }

    #[test]
    fn air_assist_and_layer_header() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(g.contains("; Layer C00 (Cut) 600mm/min 60% x1"), "{g}");
        let m8 = g.find("M8").unwrap();
        assert!(m8 < g.find("G1 ").unwrap());
        p.layers[0].air_assist = false;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(!g.contains("M8"));
    }

    #[test]
    fn power_and_feed_are_modal_and_clamped() {
        let mut p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        p.layers[0].power = 150.0;
        let s = Settings { s_max: 255, ..Settings::default() };
        let g = generate(&p, &s, &JobOptions::default());
        assert_eq!(g.matches(" S255").count(), 1, "S only emitted when it changes:\n{g}");
        assert_eq!(g.matches(" F600").count(), 1, "F only emitted when it changes:\n{g}");
        p.layers[0].power = -5.0;
        let g = generate(&p, &s, &JobOptions::default());
        assert!(g.contains("G1 X10 Y0 F600") && !g.contains(" S-"), "S0 already set by the mode switch:\n{g}");
    }

    #[test]
    fn return_to_origin_uses_offset() {
        let p = project_with(LayerMode::Line, vec![square(0.0, 0.0, 10.0)]);
        let s = Settings { return_to_origin: true, ..Settings::default() };
        let g = generate(&p, &s, &JobOptions { offset: P::new(100.0, 200.5) });
        assert!(g.trim_end().ends_with("G0 X100 Y200.5"), "{g}");
    }

    #[test]
    fn frame_traces_bbox_with_optional_power() {
        let bb = BBox::of_points(&[P::new(0.0, 0.0), P::new(10.0, 5.0)]);
        let mut s = Settings::default();
        let g = frame(&bb, &s, &JobOptions::default());
        assert!(!g.contains("M3"), "laser off by default: {g}");
        assert_eq!(g.lines().filter(|l| l.starts_with("G1")).count(), 4);
        let (segs, st) = interpret(&g, &s, 18000.0, 2000.0);
        assert_eq!(st.cut_mm, 0.0);
        assert!((st.rapid_mm - 30.0).abs() < 1e-9);
        assert!(segs.iter().all(|s| s.s.is_none()));
        assert!(g.contains("F3000"));

        s.frame_power = 1.0;
        let g = frame(&bb, &s, &JobOptions { offset: P::new(5.0, 5.0) });
        assert!(g.contains("M3 S0") && g.contains(" S10"), "{g}");
        let (_, st) = interpret(&g, &s, 18000.0, 2000.0);
        assert!((st.cut_mm - 30.0).abs() < 1e-9);
        let b = st.bbox.unwrap();
        assert_eq!((b.min, b.max), (P::new(5.0, 5.0), P::new(15.0, 10.0)));
    }

    #[test]
    fn order_paths_reverses_open_and_rotates_closed() {
        let open = PathData { pts: vec![P::new(10.0, 0.0), P::new(0.0, 0.0)], closed: false };
        let out = paths_only(order_paths(vec![open], P::new(0.0, 0.0), false));
        assert_eq!(out[0].pts, vec![P::new(0.0, 0.0), P::new(10.0, 0.0)]);

        let out = paths_only(order_paths(vec![square(0.0, 0.0, 10.0)], P::new(11.0, 11.0), false));
        let pts = &out[0].pts;
        assert_eq!(pts.len(), 5);
        assert_eq!(pts[0], P::new(10.0, 10.0));
        assert_eq!(pts[0], *pts.last().unwrap(), "rotated loop stays closed");
    }

    #[test]
    fn order_paths_nearest_neighbour() {
        let seg = |x: f64| PathData { pts: vec![P::new(x, 0.0), P::new(x, 1.0)], closed: false };
        let out = paths_only(order_paths(vec![seg(50.0), seg(0.0), seg(20.0)], P::new(0.0, 0.0), false));
        let xs: Vec<f64> = out.iter().map(|p| p.pts[0].x).collect();
        assert_eq!(xs, vec![0.0, 20.0, 50.0]);
        // the second segment is entered from its top, where the first one ended
        assert_eq!(out[1].pts[0], P::new(20.0, 1.0));
        assert!(order_paths(Vec::new(), P::default(), false).is_empty());
    }

    #[test]
    fn vector_routing_engraves_regular_strokes_in_sequence() {
        let paths: Vec<_> = (1..=7)
            .map(|x| {
                let h = if matches!(x, 1 | 6) { 10.0 } else { 1.0 };
                PathData {
                    pts: vec![P::new(x as f64, 0.0), P::new(x as f64, h)],
                    closed: false,
                }
            })
            .collect();
        for mode in [LayerMode::Line, LayerMode::Mark] {
            let p = project_with(mode, paths.clone());
            let g = generate(&p, &Settings::default(), &JobOptions::default());
            let cut_x: Vec<_> = g
                .lines()
                .filter_map(|l| l.strip_prefix("G1 X"))
                .map(|l| l.split_whitespace().next().unwrap().parse::<u32>().unwrap())
                .collect();
            assert_eq!(cut_x, [1, 2, 3, 4, 5, 6, 7], "{g}");
            assert!(g.contains("G0 X6 Y10\nG1 X6 Y0\n"), "{g}");
        }
    }

    #[test]
    fn regular_stroke_rows_are_atomic_and_can_be_entered_from_either_end() {
        let tick = |x, h| PathData {
            pts: vec![P::new(x, 0.0), P::new(x, h)],
            closed: false,
        };
        let mut ticks = vec![tick(3.0, 1.0), tick(1.0, 1.0), tick(2.0, 8.0)];
        ticks[0].pts.reverse();
        ticks[1].pts.insert(1, P::new(1.0, 0.5));
        let outer = square(-1.0, -1.0, 12.0);
        let rotated = Affine::rotate_deg(35.0);
        let turn = |path: PathData| PathData {
            pts: path.pts.into_iter().map(|p| rotated.apply(p)).collect(),
            closed: path.closed,
        };
        let isolated = PathData {
            pts: vec![P::new(2.1, 9.0), P::new(2.3, 9.0)],
            closed: false,
        };
        let paths: Vec<_> = ticks
            .into_iter()
            .chain([outer, isolated])
            .map(turn)
            .collect();
        for (start, expected) in [
            (P::new(0.0, 0.0), [1, 2, 0, 4, 3]),
            (P::new(3.5, 0.0), [0, 2, 1, 4, 3]),
        ] {
            let out = order_paths(paths.clone(), rotated.apply(start), false);
            assert_eq!(
                out.into_iter().map(|(i, _)| i).collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn regular_ticks_stay_in_sequence_when_they_touch_a_border() {
        check_border_tick_order(20.0);
    }

    #[test]
    fn rounded_border_ticks_stay_in_sequence() {
        check_border_tick_order(20.0 + 5e-10);
    }

    fn check_border_tick_order(middle_y: f64) {
        let mut paths: Vec<_> = (1..=7)
            .map(|x| {
                let x = f64::from(x);
                let pts = if x == 3.0 {
                    vec![P::new(x, middle_y), P::new(x, 10.0)]
                } else {
                    vec![P::new(x, 19.0), P::new(x, 20.0)]
                };
                PathData { pts, closed: false }
            })
            .collect();
        paths.push(PathData {
            pts: vec![
                P::new(0.0, 0.0),
                P::new(9.0, 0.0),
                P::new(9.0, 20.0),
                P::new(0.0, 20.0),
                P::new(0.0, 0.0),
            ],
            closed: true,
        });
        let ordered = order_paths(paths, P::default(), false);
        assert_eq!(
            ordered.into_iter().map(|(i, _)| i).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6, 7],
            "the ticks must be routed as a row before the border"
        );
    }

    #[test]
    fn irregular_strokes_and_strokes_in_different_containers_do_not_group() {
        let strokes = |xs: [f64; 3], middle_y: f64| {
            xs.into_iter()
                .enumerate()
                .map(|(i, x)| {
                    let y = if i == 1 { middle_y } else { 0.0 };
                    PathData {
                        pts: vec![P::new(x, y), P::new(x, y + i as f64 + 1.0)],
                        closed: false,
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut crossing = strokes([1.0, 2.0, 3.0], 0.0);
        crossing.push(square(1.5, -0.5, 1.0));
        // Only the first stroke is fully contained.
        crossing[0].pts[0].x = 1.7;
        crossing[0].pts[1] = P::new(1.7, 0.4);
        crossing[2].pts[0].x = 2.3;
        crossing[2].pts[1].x = 2.3;
        for paths in [
            strokes([1.0, 2.0, 4.0], 0.0),
            strokes([1.0, 2.0, 3.0], 0.1),
            crossing,
        ] {
            let mut contains = containers(&paths);
            contains.iter_mut().for_each(|c| c.sort_unstable());
            assert!(
                regular_stroke_groups(&paths, &contains, &mut || true)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn vector_routing_projects_the_seam_onto_the_closing_edge() {
        let approach = PathData {
            pts: vec![P::new(1.0, 1.0), P::new(19.0, 50.0)],
            closed: false,
        };
        let contour = PathData {
            pts: vec![
                P::new(20.0, 0.0),
                P::new(30.0, 0.0),
                P::new(30.0, 100.0),
                P::new(20.0, 100.0),
                P::new(20.0, 0.0),
            ],
            closed: true,
        };
        let p = project_with(LayerMode::Mark, vec![approach, contour]);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(
            g.contains("G0 X20 Y50\nG1 X20 Y0\nG1 X30 Y0\nG1 X30 Y100\nG1 X20 Y100\nG1 X20 Y50\n"),
            "{g}"
        );
    }

    #[test]
    fn contour_projection_snaps_near_a_vertex_and_respects_a_fixed_seam() {
        let shape = square(0.0, 0.0, 10.0);
        let start = P::new(10.5, 9.9995);
        let nearest = order_paths(vec![shape.clone()], start, false);
        assert_eq!(nearest[0].1.pts.len(), shape.pts.len());
        assert_eq!(nearest[0].1.pts[0], P::new(10.0, 10.0));
        let fixed = order_paths(vec![shape.clone()], start, true);
        assert_eq!(fixed[0].1.pts, shape.pts);
    }

    #[test]
    fn order_paths_nested_three_deep() {
        let out = paths_only(order_paths(vec![square(0.0, 0.0, 100.0), square(10.0, 10.0, 50.0), square(20.0, 20.0, 5.0)], P::new(0.0, 0.0), false));
        let sizes: Vec<f64> = out.iter().map(|p| BBox::of_points(&p.pts).width()).collect();
        assert_eq!(sizes, vec![5.0, 50.0, 100.0]);
    }

    fn square_pairs(count: usize) -> Vec<PathData> {
        (0..count / 2)
            .flat_map(|i| {
                let x = (i % 100) as f64 * 10.0;
                let y = (i / 100) as f64 * 10.0;
                [square(x, y, 8.0), square(x + 2.0, y + 2.0, 4.0)]
            })
            .collect()
    }

    #[test]
    fn large_cut_layer_reports_only_requested_features_once_across_passes() {
        let mut paths = square_pairs(4_000);
        paths.push(square(0.0, 210.0, 1.0));
        paths.push(PathData { pts: vec![P::new(0.0, 0.0)], closed: false });
        let mut project = project_with(LayerMode::Line, paths);
        project.layers[0].passes = 2;
        for (lead_in, overcut) in [(true, false), (false, true), (true, true)] {
            let layer = &mut project.layers[0];
            layer.lead_in = if lead_in { 0.5 } else { 0.0 };
            layer.overcut = if overcut { 0.5 } else { 0.0 };
            let layer_name = layer.name.clone();
            let job = generate_job(&project, &Settings::default(), &JobOptions::default());
            assert_eq!(
                job.notices,
                [PlannerNotice::CutFeaturesSkipped { layer_name, path_count: 4_001, path_limit: 4_000, lead_in, overcut }]
            );
        }
    }

    #[test]
    fn cut_feature_skip_notice_requires_a_large_cut_with_applicable_features() {
        let mut paths = square_pairs(4_000);
        paths.push(PathData { pts: vec![P::new(0.0, 0.0)], closed: false });
        let mut project = project_with(LayerMode::Line, paths);
        project.layers[0].overcut = 0.5;
        let settings = Settings::default();
        let opts = JobOptions::default();
        let at_limit = generate_job(&project, &settings, &opts);
        assert!(at_limit.notices.is_empty());

        let ObjKind::Vector(paths) = &mut project.objects[0].kind else { unreachable!() };
        paths.push(square(0.0, 210.0, 1.0));
        let without_overcut = generate_job(&project, &settings, &opts);
        assert!(!without_overcut.notices.is_empty());
        let (_, at_limit_stats) = interpret(&at_limit.gcode, &settings, EST_MAX_RATE, EST_ACCEL);
        let (_, without_overcut_stats) = interpret(&without_overcut.gcode, &settings, EST_MAX_RATE, EST_ACCEL);
        assert!(at_limit_stats.cut_mm > without_overcut_stats.cut_mm);

        project.layers[0].output = false;
        assert!(generate_job(&project, &settings, &opts).notices.is_empty());
        project.layers[0].output = true;
        project.layers[0].mode = LayerMode::Mark;
        assert!(generate_job(&project, &settings, &opts).notices.is_empty());
        project.layers[0].mode = LayerMode::Line;
        project.layers[0].overcut = 0.0;
        assert!(generate_job(&project, &settings, &opts).notices.is_empty());

        project.layers[0].lead_in = 0.5;
        let ObjKind::Vector(paths) = &mut project.objects[0].kind else { unreachable!() };
        for path in paths {
            path.closed = false;
        }
        assert!(generate_job(&project, &settings, &opts).notices.is_empty());
    }

    #[test]
    fn order_paths_keeps_inner_first_above_four_thousand() {
        let paths = square_pairs(4_002);
        let mut positions = vec![usize::MAX; paths.len()];
        for (pos, (i, _)) in order_paths(paths, P::default(), false).into_iter().enumerate() {
            positions[i] = pos;
        }
        let (pairs, _) = positions.as_chunks::<2>();
        for (i, [outer, inner]) in pairs.iter().enumerate() {
            assert!(inner < outer, "pair {i}: inner was not cut first");
        }
    }

    #[test]
    fn containment_checks_polygon_after_bbox_and_preserves_equal_box_ties() {
        let triangle = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(0.0, 10.0)], closed: true };
        let open = PathData { pts: vec![P::new(1.0, 1.0), P::new(2.0, 2.0)], closed: false };
        let mut paths = vec![triangle.clone(), triangle, square(8.0, 8.0, 1.0), open];
        paths.extend(square_pairs(20).into_iter().map(|mut p| {
            for pt in &mut p.pts {
                pt.y += 20.0;
            }
            p
        }));
        let mut relations = containers(&paths);
        relations[3].sort_unstable();
        assert_eq!(relations[..4], [vec![1], vec![], vec![], vec![0, 1]]);
    }

    #[test]
    fn line_generation_can_cancel_during_large_containment_search() {
        let p = project_with(LayerMode::Line, square_pairs(4_002));
        let calls = std::cell::Cell::new(0);
        let hook = |progress| {
            assert_eq!(progress, 0.0, "emission began before cancellation");
            calls.set(calls.get() + 1);
            calls.get() < 24
        };
        assert!(generate_with(&p, &Settings::default(), &JobOptions::default(), &hook).is_none());
        assert_eq!(calls.get(), 24);
    }

    /// cargo test --release --locked contour_order_measure -- --ignored --nocapture
    #[test]
    #[ignore]
    fn contour_order_measure() {
        use std::hint::black_box;
        use std::time::Instant;

        for count in [1_000, 4_000, 10_000, 20_000] {
            let paths = square_pairs(count);
            let mut containment = Vec::new();
            let mut ordering = Vec::new();
            for _ in 0..5 {
                let t = Instant::now();
                let relations = black_box(containers(black_box(&paths)));
                containment.push(t.elapsed());
                drop(relations);

                let input = paths.clone();
                let t = Instant::now();
                let ordered = black_box(order_paths(black_box(input), P::default(), false));
                ordering.push(t.elapsed());
                drop(ordered);
            }
            containment.sort_unstable();
            ordering.sort_unstable();
            println!("{count:>5} contours: containment {:?}, ordering {:?}", containment[2], ordering[2]);
        }
    }

    #[test]
    fn interpreter_parses_comments_case_and_modes() {
        let g = "; header\n\nm4 s0\ng1 x10 s500 f600 ; burn\nG1 Y10\nM5\nG1 X0\nG0 Y0\nG1 X5 S0\n";
        let (segs, st) = interpret(g, &Settings::default(), 18000.0, 2000.0);
        assert_eq!(st.lines, 7);
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0].s, Some(500));
        assert_eq!(segs[1].b, P::new(10.0, 10.0), "missing X keeps the current X");
        assert_eq!(segs[1].s, Some(500), "S is modal");
        assert!(segs[2].s.is_none(), "M5 turns the laser off");
        assert!(segs[3].s.is_none(), "G0 never burns");
        assert!((st.cut_mm - 20.0).abs() < 1e-9);
        assert!((st.rapid_mm - 25.0).abs() < 1e-9);
        let b = st.bbox.unwrap();
        assert_eq!((b.min, b.max), (P::new(0.0, 0.0), P::new(10.0, 10.0)));
        assert!(segs.windows(2).all(|w| w[1].t_end > w[0].t_end));
    }

    #[test]
    fn interpreter_time_estimate() {
        // 100 mm at F6000 = 1 s; then 100 mm rapid at max rate 6000 = 1 s
        let (_, st) = interpret("G1 X100 F6000\nG0 X200\n", &Settings::default(), 6000.0, 1e9);
        assert!((st.seconds - 2.0).abs() < 1e-3, "{}", st.seconds);
        // feed above the machine max is capped
        let (_, st) = interpret("G1 X100 F60000\n", &Settings::default(), 6000.0, 1e9);
        assert!((st.seconds - 1.0).abs() < 1e-3);
        // tiny accel makes short moves accel-bound
        let (_, st) = interpret("G1 X1 F60000\n", &Settings::default(), 60000.0, 1.0);
        assert!((st.seconds - 2.0).abs() < 1e-9);
        let (segs, st) = interpret("G0 X0 Y0\nG1 X0\n", &Settings::default(), 6000.0, 1000.0);
        assert!(segs.is_empty() && st.bbox.is_none());
    }

    #[test]
    fn fill_alternates_direction_when_bidirectional() {
        let rect = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 1.0), P::new(0.0, 1.0)], closed: true };
        let mut p = project_with(LayerMode::Fill, vec![rect]);
        p.layers[0].interval = 0.5;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let b = burns(&g);
        assert_eq!(b.len(), 2, "{g}");
        assert!(b[0].a.x < b[0].b.x && b[1].a.x > b[1].b.x, "{b:?}");
        assert_eq!((b[0].a.y, b[1].a.y), (0.25, 0.75));
        // overscan: travel starts 2.5 mm before the shape
        assert!(g.contains("G0 X-2.5 Y0.25"), "{g}");

        p.layers[0].bidirectional = false;
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(burns(&g).iter().all(|s| s.a.x < s.b.x));
    }

    #[test]
    fn fill_ignores_open_two_point_paths() {
        let line = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 10.0)], closed: false };
        let p = project_with(LayerMode::Fill, vec![line]);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        assert!(burns(&g).is_empty(), "{g}");
    }

    #[test]
    fn image_invert_burns_light_side() {
        let p = image_project(RasterImage::new(2, 1, vec![0, 255]), (10.0, 5.0), |l| {
            l.dither = Dither::Threshold;
            l.invert = true;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let b = burns(&g);
        assert!(!b.is_empty());
        for s in &b {
            assert!(s.a.x.min(s.b.x) >= 5.0 - 1e-9, "{s:?}");
        }
    }

    #[test]
    fn image_invert_skips_transparent_pixels_in_all_dither_modes() {
        // 4 columns across x=[0, 20]:
        //   [0, 5):  transparent black (0, 0)
        //   [5, 10): transparent white (255, 0)
        //   [10, 15): opaque black (0, 255) -> inverted: no burn
        //   [15, 20): opaque white (255, 255) -> inverted: full burn
        let img = RasterImage::with_alpha(4, 1, vec![0, 255, 0, 255], vec![0, 0, 255, 255]);
        for dither in [Dither::Threshold, Dither::Grayscale, Dither::FloydSteinberg] {
            let p = image_project(img.clone(), (20.0, 5.0), |l| {
                l.dither = dither;
                l.invert = true;
                l.interval = 0.5;
            });
            let g = generate(&p, &Settings::default(), &JobOptions::default());
            let b = burns(&g);
            assert!(!b.is_empty(), "{dither:?}: opaque white should burn when inverted");
            for s in &b {
                assert!(
                    s.a.x.min(s.b.x) >= 15.0 - 1e-9,
                    "{dither:?}: transparent or opaque-black pixel burned: {s:?}"
                );
            }
        }
    }

    #[test]
    fn image_invert_scales_semi_transparent_pixels_by_alpha() {
        // Left half: semi-transparent white (luma=255, alpha=128)
        // Right half: semi-transparent black (luma=0, alpha=128)
        let img = RasterImage::with_alpha(2, 1, vec![255, 0], vec![128, 128]);

        // Inverted: semi-transparent white burns at ~half power; semi-transparent black does not burn.
        let p_inv = image_project(img.clone(), (10.0, 5.0), |l| {
            l.dither = Dither::Grayscale;
            l.invert = true;
            l.bidirectional = false;
        });
        let b_inv = burns(&generate(&p_inv, &Settings::default(), &JobOptions::default()));
        assert!(!b_inv.is_empty());
        for s in &b_inv {
            assert!(s.a.x.max(s.b.x) <= 5.0 + 1e-9, "semi-transparent black should not burn when inverted: {s:?}");
            assert_eq!(s.s, Some(175), "semi-transparent white should burn at ~half power: {s:?}");
        }

        // Non-inverted: semi-transparent black burns at ~half power; semi-transparent white does not burn.
        let p_norm = image_project(img, (10.0, 5.0), |l| {
            l.dither = Dither::Grayscale;
            l.invert = false;
            l.bidirectional = false;
        });
        let b_norm = burns(&generate(&p_norm, &Settings::default(), &JobOptions::default()));
        assert!(!b_norm.is_empty());
        for s in &b_norm {
            assert!(s.a.x.min(s.b.x) >= 5.0 - 1e-9, "semi-transparent white should not burn: {s:?}");
            assert_eq!(s.s, Some(175), "semi-transparent black should burn at ~half power: {s:?}");
        }
    }

    #[test]
    fn image_threshold_exact_cutoff_with_alpha_does_not_burn() {
        // At threshold 128, darkness cutoff is 127/255: black at alpha 127 (non-inverted)
        // and white at alpha 127 (inverted) both sit exactly on the cutoff and must not burn.
        let black = RasterImage::with_alpha(1, 1, vec![0], vec![127]);
        let p = image_project(black, (5.0, 5.0), |l| {
            l.dither = Dither::Threshold;
            l.threshold = 128;
            l.invert = false;
        });
        assert!(burns(&generate(&p, &Settings::default(), &JobOptions::default())).is_empty());

        let white = RasterImage::with_alpha(1, 1, vec![255], vec![127]);
        let p_inv = image_project(white, (5.0, 5.0), |l| {
            l.dither = Dither::Threshold;
            l.threshold = 128;
            l.invert = true;
        });
        assert!(burns(&generate(&p_inv, &Settings::default(), &JobOptions::default())).is_empty());
    }

    #[test]
    fn fill_angle_old_project_json_defaults() {
        let l: Layer = serde_json::from_str(r#"{"id":1,"mode":"Fill"}"#).unwrap();
        assert_eq!(l.scan_angle, 0.0);
        assert!(!l.crosshatch);
        assert!(!l.fill_individually);
    }

    #[test]
    fn image_grayscale_scales_power() {
        let p = image_project(RasterImage::new(2, 1, vec![0, 128]), (10.0, 5.0), |l| {
            l.dither = Dither::Grayscale;
            l.bidirectional = false;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let powers: std::collections::BTreeSet<u32> = burns(&g).iter().filter_map(|s| s.s).collect();
        // black = max (30% of 1000), mid-grey ≈ min + half the range
        assert_eq!(powers.into_iter().collect::<Vec<_>>(), vec![175, 300], "{g}");
    }

    #[test]
    fn image_white_rows_are_skipped() {
        let p = image_project(RasterImage::new(1, 2, vec![255, 0]), (5.0, 10.0), |l| l.dither = Dither::Threshold);
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let b = burns(&g);
        assert!(b.iter().all(|s| s.a.y < 5.0), "only the bottom (black) half burns: {b:?}");
        assert_eq!(b.len(), 5);
    }

    #[test]
    fn image_floyd_steinberg_mid_grey_is_about_half() {
        let img = RasterImage::new(10, 10, vec![128; 100]);
        let p = image_project(img, (10.0, 10.0), |l| {
            l.dither = Dither::FloydSteinberg;
            l.interval = 0.1;
        });
        let g = generate(&p, &Settings::default(), &JobOptions::default());
        let (_, st) = interpret(&g, &Settings::default(), 18000.0, 2000.0);
        // 100 rows x 10 mm = 1000 mm if fully black
        assert!((st.cut_mm - 500.0).abs() < 50.0, "{}", st.cut_mm);
    }

    /// Two filled 10 mm squares on the same rows, `gap` mm apart.
    fn two_squares_fill(gap: f64, bidirectional: bool) -> Project {
        let mut p = project_with(LayerMode::Fill, vec![square(0.0, 0.0, 10.0), square(10.0 + gap, 0.0, 10.0)]);
        p.layers[0].interval = 1.0;
        p.layers[0].bidirectional = bidirectional;
        p
    }

    /// (x0, x1) of every G0 that stays on one row (same Y at both ends).
    fn in_row_rapids(segs: &[Seg]) -> Vec<(f64, f64)> {
        segs.iter().filter(|s| s.rapid && (s.a.y - s.b.y).abs() < 1e-9).map(|s| (s.a.x, s.b.x)).collect()
    }

    fn run(p: &Project, s: &Settings) -> (String, Vec<Seg>, Stats) {
        let g = generate(p, s, &JobOptions::default());
        let (segs, stats) = interpret(&g, s, EST_MAX_RATE, EST_ACCEL);
        (g, segs, stats)
    }

    fn no_rapids() -> Settings {
        Settings { rapid_gap_min: 1e9, ..Settings::default() }
    }

    #[test]
    fn fill_rapids_over_long_gap() {
        let s = Settings::default();
        let p = two_squares_fill(80.0, true);
        let (g, segs, stats) = run(&p, &s);
        let rapids = in_row_rapids(&segs);
        // one G0 per row (10 rows) across the gap, from lead-out to lead-in (overscan 2.5)
        assert_eq!(rapids.len(), 10, "{g}");
        for (i, (a, b)) in rapids.iter().enumerate() {
            // rows alternate direction
            let (want_a, want_b) = if i % 2 == 0 { (12.5, 87.5) } else { (87.5, 12.5) };
            assert!((a - want_a).abs() < 1e-9 && (b - want_b).abs() < 1e-9, "row {i}: {a} -> {b}\n{g}");
        }
        // burn is unchanged: 2 squares x 10 rows x 10 mm
        assert!((stats.cut_mm - 200.0).abs() < 1e-6, "{}", stats.cut_mm);
        // and the job is faster than crossing at engrave speed
        let (_, slow_segs, slow) = run(&p, &no_rapids());
        assert!(in_row_rapids(&slow_segs).is_empty());
        assert!((slow.cut_mm - 200.0).abs() < 1e-6);
        assert!(stats.seconds < slow.seconds, "{} vs {}", stats.seconds, slow.seconds);
    }

    #[test]
    fn fill_short_gap_stays_g1_long_gap_jumps() {
        // at 6000 mm/min with 2.5 mm overscan the jump pays off from roughly 42 mm
        let s = Settings::default();
        for (gap, want) in [(6.0, 0), (20.0, 0), (40.0, 0), (45.0, 10), (100.0, 10)] {
            let (g, segs, _) = run(&two_squares_fill(gap, false), &s);
            assert_eq!(in_row_rapids(&segs).len(), want, "gap {gap}\n{g}");
        }
    }

    #[test]
    fn arcs_direction_sign() {
        let tol = 0.02;
        for ccw in [true, false] {
            let src = flat_circle(P::new(0.0, 0.0), 10.0, tol, ccw);
            for m in fit_arcs(&src, tol) {
                if let Move::Arc { ccw: got, .. } = m {
                    assert_eq!(got, ccw);
                }
            }
            let mut p = project_with(LayerMode::Line, vec![PathData { pts: src, closed: true }]);
            p.layers[0].seam = Seam::LowerLeft;
            let st = Settings { emit_arcs: true, ..Settings::default() };
            let g = generate(&p, &st, &JobOptions::default());
            let (want, other) = if ccw { ("G3 ", "G2 ") } else { ("G2 ", "G3 ") };
            assert!(g.contains(want) && !g.contains(other), "{g}");
        }
    }

    #[test]
    fn rapid_never_makes_estimate_slower() {
        for overscan in [0.0, 1.0, 2.5, 5.0] {
            for speed in [1000.0, 6000.0, 15000.0] {
                for gap in [1.0, 3.0, 6.0, 10.0, 20.0, 30.0, 41.0, 42.0, 43.0, 50.0, 80.0, 200.0] {
                    let mut p = two_squares_fill(gap, true);
                    p.layers[0].overscan = overscan;
                    p.layers[0].speed = speed;
                    let (_, _, fast) = run(&p, &Settings::default());
                    let (_, _, slow) = run(&p, &no_rapids());
                    assert!(fast.seconds <= slow.seconds + 1e-9, "os {overscan} F{speed} gap {gap}: {} > {}", fast.seconds, slow.seconds);
                    assert!((fast.cut_mm - slow.cut_mm).abs() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn arcs_left_out_for_degenerate_runs() {
        let tol = 0.02;
        // straight lines and sharp corners: no arcs
        assert!(fit_arcs(&square(0.0, 0.0, 50.0).pts, tol).iter().all(|m| matches!(m, Move::Line(_))));
        let line: Vec<P> = (0..50).map(|i| P::new(i as f64, 0.0)).collect();
        assert!(fit_arcs(&line, tol).iter().all(|m| matches!(m, Move::Line(_))));
        // huge radius (a gentle bow of a 5 m circle) stays G1
        let big: Vec<P> = (0..40).map(|i| {
            let a = -0.02 + 0.001 * i as f64;
            P::new(5000.0 * a.sin(), 5000.0 * a.cos())
        }).collect();
        assert!(fit_arcs(&big, 0.5).iter().all(|m| matches!(m, Move::Line(_))));
        // tiny circle (r 0.1 mm) stays G1
        let tiny = circle(P::new(0.0, 0.0), 0.1, 16).pts;
        assert!(fit_arcs(&tiny, 0.001).iter().all(|m| matches!(m, Move::Line(_))));
        // duplicate points don't break a fit
        let mut dup = flat_circle(P::new(0.0, 0.0), 10.0, tol, true);
        dup.insert(5, dup[5]);
        assert!(fit_arcs(&dup, tol).iter().any(|m| matches!(m, Move::Arc { .. })));
        // too few points
        assert!(fit_arcs(&[P::new(0.0, 0.0)], tol).is_empty());
    }

    #[test]
    fn interpret_arc_length_and_direction() {
        let st = Settings::default();
        let r = 10.0;
        let quarter = std::f64::consts::FRAC_PI_2 * r;
        let run = |m: &str| interpret(&format!("G0 X10 Y0\nM4 S0\n{m} X0 Y10 I-10 J0 S500 F600\n"), &st, 18000.0, 2000.0);
        // G3 from (10,0) to (0,10) around the origin: a quarter circle
        let (segs, stats) = run("G3");
        assert!((stats.cut_mm - quarter).abs() < 1e-9, "{}", stats.cut_mm);
        assert!(segs.len() > 10);
        assert!(segs.iter().skip(1).all(|s| (s.b.dist(P::default()) - r).abs() < 1e-9 && s.b.x >= -1e-9 && s.b.y >= -1e-9));
        // timing: the 10 mm rapid is accel-limited, then 600 mm/min along the arc
        let want = 2.0 * (10.0f64 / 2000.0).sqrt() + quarter / 10.0;
        assert!((stats.seconds - want).abs() < 1e-9, "{} vs {want}", stats.seconds);
        assert!(segs.windows(2).all(|w| w[0].t_end <= w[1].t_end));
        // G2 the other way round: three quarters
        let (segs, stats) = run("G2");
        assert!((stats.cut_mm - 3.0 * quarter).abs() < 1e-9, "{}", stats.cut_mm);
        assert!(segs.iter().any(|s| s.b.x < -9.0) && segs.iter().any(|s| s.b.y < -9.0));
        let bb = stats.bbox.unwrap();
        assert!((bb.min.x + 10.0).abs() < 0.01 && (bb.min.y + 10.0).abs() < 0.01, "{bb:?}");
        // end point = start point: full circle
        let (_, stats) = interpret("G0 X10 Y0\nM4 S0\nG2 X10 Y0 I-10 J0 S500 F600\n", &st, 18000.0, 2000.0);
        assert!((stats.cut_mm - 4.0 * quarter).abs() < 1e-9, "{}", stats.cut_mm);
        // modal G2 + I/J alone also counts
        let (_, stats) = interpret("G0 X10 Y0\nM4 S500\nG1 F600\nG3 I-10\n", &st, 18000.0, 2000.0);
        assert!((stats.cut_mm - 4.0 * quarter).abs() < 1e-9, "{}", stats.cut_mm);
    }

    #[test]
    fn stats_only_matches_preview_with_arcs_and_mirrored_origin() {
        let st = origin_settings(MachineOrigin::TopRight);
        let g = "G0 X20 Y20\nM4 S500\nG2 X10 Y10 I-10 J0 F600\nG1 X30 Y50\nM5\nG0 X90 Y80";
        let (preview, expected) = interpret_with(g, &st, 18000.0, 2000.0, true, &no_progress).unwrap();
        let (segs, stats) = interpret_with(g, &st, 18000.0, 2000.0, false, &no_progress).unwrap();
        assert!(preview.len() > 4, "arc must produce intermediate points");
        assert!(segs.is_empty());
        assert_eq!(segs.capacity(), 0);
        assert_eq!(stats, expected);
        assert_eq!(stats.bbox.unwrap().min, P::new(270.0, 150.0));
        assert_eq!(stats.motion_bbox.unwrap().max, P::new(90.0, 80.0));
    }

    #[test]
    fn interpret_with_completes_empty_input() {
        let progress = std::cell::RefCell::new(Vec::new());
        let (segs, stats) = interpret_with("", &Settings::default(), 18000.0, 2000.0, false, &|f| {
            progress.borrow_mut().push(f);
            true
        }).unwrap();
        assert!(segs.is_empty());
        assert_eq!(stats, Stats::default());
        assert_eq!(*progress.borrow(), [0.0, 1.0]);
    }

    #[test]
    fn interpret_with_cancels_during_parsing() {
        let row = "; skipped comment\r\n";
        let mut g = row.repeat(2 * INTERPRET_BATCH);
        g.push_str("G0 X20 Y20");
        for keep_segs in [false, true] {
            let progress = std::cell::RefCell::new(Vec::new());
            let out = interpret_with(&g, &Settings::default(), 18000.0, 2000.0, keep_segs, &|f| {
                progress.borrow_mut().push(f);
                f == 0.0
            });
            assert!(out.is_none());
            assert_eq!(*progress.borrow(), [0.0, (row.len() * INTERPRET_BATCH) as f32 / g.len() as f32]);
        }
    }

    #[test]
    fn arcs_round_trip_through_gcode() {
        let tol = Settings::default().curve_tolerance;
        let src = [flat_circle(P::new(40.0, 40.0), 25.0, tol, true), flat_circle(P::new(40.0, 40.0), 3.0, tol, false)];
        let paths: Vec<PathData> = src.iter().map(|p| PathData { pts: p.clone(), closed: true }).collect();
        let p = project_with(LayerMode::Line, paths);
        let off = generate(&p, &Settings::default(), &JobOptions::default());
        let st = Settings { emit_arcs: true, ..Settings::default() };
        let on = generate(&p, &st, &JobOptions::default());
        assert!(on.contains("G3") && on.contains("G2"), "{on}");
        assert!(on.len() * 4 < off.len(), "{} vs {} bytes", on.len(), off.len());
        let (segs, s_on) = interpret(&on, &st, 18000.0, 2000.0);
        let (_, s_off) = interpret(&off, &st, 18000.0, 2000.0);
        // the arcs are the true circles, slightly longer than the chords (≤ 0.1 %)
        assert!(s_on.cut_mm >= s_off.cut_mm && s_on.cut_mm - s_off.cut_mm < 1e-3 * s_off.cut_mm, "{} vs {}", s_on.cut_mm, s_off.cut_mm);
        // every interpreted point lies within tolerance of a source contour
        // (+ the preview chords and the 3-decimal rounding)
        let all: Vec<P> = segs.iter().filter(|s| s.s.is_some()).flat_map(|s| [s.a, s.b]).collect();
        let worst = all
            .iter()
            .map(|&q| src.iter().map(|c| c.windows(2).map(|w| crate::geom::dist_point_segment(q, w[0], w[1])).fold(f64::INFINITY, f64::min)).fold(f64::INFINITY, f64::min))
            .fold(0.0, f64::max);
        assert!(worst <= tol + ARC_PREVIEW_TOL + 1e-3, "max deviation {worst}");
    }

    #[test]
    fn arcs_keep_tabs_and_power_changes() {
        let mut p = tabs_project(4, 2.0, vec![circle(P::new(0.0, 0.0), 20.0, 120)]);
        p.layers[0].lead_in = 3.0;
        p.layers[0].lead_in_kind = LeadKind::Arc;
        let st = Settings { emit_arcs: true, ..Settings::default() };
        let on = generate(&p, &st, &JobOptions::default());
        let off = generate(&p, &Settings::default(), &JobOptions::default());
        let (_, a) = interpret(&on, &st, 18000.0, 2000.0);
        let (_, b) = interpret(&off, &st, 18000.0, 2000.0);
        assert!((a.cut_mm - b.cut_mm).abs() < 1e-3 * b.cut_mm, "{} vs {}", a.cut_mm, b.cut_mm);
        // the four tabs still run at S0
        assert_eq!(on.matches(" S0").count(), off.matches(" S0").count(), "{on}");
        assert!(on.lines().count() < off.lines().count() / 4);
    }

    #[test]
    fn rapid_gap_min_keeps_g1() {
        let s = Settings { rapid_gap_min: 100.0, ..Settings::default() };
        let (g, segs, _) = run(&two_squares_fill(80.0, false), &s);
        assert!(in_row_rapids(&segs).is_empty(), "{g}");
        let (g, segs, _) = run(&two_squares_fill(120.0, false), &s);
        assert_eq!(in_row_rapids(&segs).len(), 10, "{g}");
    }

    #[test]
    fn fill_zero_overscan_rapid_lands_on_edge() {
        let mut p = two_squares_fill(60.0, false);
        p.layers[0].overscan = 0.0;
        let (g, segs, stats) = run(&p, &Settings::default());
        let rapids = in_row_rapids(&segs);
        assert_eq!(rapids.len(), 10, "{g}");
        assert!(rapids.iter().all(|&(a, b)| (a - 10.0).abs() < 1e-9 && (b - 70.0).abs() < 1e-9), "{rapids:?}");
        assert!((stats.cut_mm - 200.0).abs() < 1e-6);
    }

    #[test]
    fn image_rapids_over_blank_columns() {
        // 5x2 image: black, white, white, white, black on both rows; 200 mm wide -> 40 mm cells
        let img = RasterImage::new(5, 2, vec![0, 255, 255, 255, 0, 0, 255, 255, 255, 0]);
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        l.dither = Dither::FloydSteinberg;
        l.interval = 1.0;
        p.layers.push(l);
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::scale(200.0, 4.0),
            kind: ObjKind::Image(Arc::new(img)),
            nonzero_fill: false,
            link_base: None,
        });
        let (g, segs, stats) = run(&p, &Settings::default());
        let rapids = in_row_rapids(&segs);
        // 4 rows, alternating direction, each jumps the 120 mm blank between the black ends
        assert_eq!(rapids.len(), 4, "{g}");
        for (i, (a, b)) in rapids.iter().enumerate() {
            let (want_a, want_b) = if i % 2 == 0 { (42.5, 157.5) } else { (157.5, 42.5) };
            assert!((a - want_a).abs() < 1e-9 && (b - want_b).abs() < 1e-9, "row {i}: {a} -> {b}\n{g}");
        }
        // burn: 4 rows x 2 cells x 40 mm; nothing burns inside the blank
        assert!((stats.cut_mm - 320.0).abs() < 1e-6, "{}", stats.cut_mm);
        for seg in segs.iter().filter(|s| s.s.is_some()) {
            let (lo, hi) = (seg.a.x.min(seg.b.x), seg.a.x.max(seg.b.x));
            assert!(hi <= 40.0 + 1e-9 || lo >= 160.0 - 1e-9, "{seg:?}");
        }
    }

    #[test]
    fn settings_without_rapid_gap_min_get_default() {
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300.0}"#).unwrap();
        assert_eq!(s.rapid_gap_min, 0.0);
        assert_eq!(s.bed_width, 300.0);
    }

    fn paths_only(v: Vec<(usize, PathData)>) -> Vec<PathData> {
        v.into_iter().map(|(_, p)| p).collect()
    }

    // ------------------------------------------------------------ machine origin

    const ORIGINS: [MachineOrigin; 4] = [MachineOrigin::BottomLeft, MachineOrigin::TopLeft, MachineOrigin::BottomRight, MachineOrigin::TopRight];

    /// Non-square bed so a width/height mix-up shows.
    fn origin_settings(o: MachineOrigin) -> Settings {
        Settings { machine_origin: o, bed_width: 300.0, bed_height: 200.0, emit_arcs: true, ..Settings::default() }
    }

    /// Line (circle + square, arcs on), Fill and Image layers, all off-centre and asymmetric.
    fn origin_project() -> Project {
        let mut p = Project::default();
        let line = Layer::with_mode(0, [0, 0, 0], LayerMode::Line);
        let mut fill = Layer::with_mode(1, [255, 0, 0], LayerMode::Fill);
        (fill.interval, fill.overscan) = (1.0, 2.0);
        let mut img = Layer::with_mode(2, [0, 0, 255], LayerMode::Image);
        (img.interval, img.overscan, img.dither) = (1.0, 0.0, Dither::Threshold);
        p.layers.extend([line, fill, img]);
        let circ = circle(P::new(60.0, 50.0), 20.0, 120);
        p.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![circ, square(100.0, 30.0, 40.0)]), nonzero_fill: false, link_base: None });
        p.objects.push(Object { id: 2, layer: 1, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![square(150.0, 120.0, 30.0)]), nonzero_fill: false, link_base: None });
        let raster = RasterImage::new(3, 2, vec![0, 255, 0, 255, 0, 255]);
        p.objects.push(Object {
            id: 3,
            layer: 2,
            transform: Affine::translate(200.0, 20.0).then_after(&Affine::scale(45.0, 20.0)),
            kind: ObjKind::Image(Arc::new(raster)),
            nonzero_fill: false,
            link_base: None,
        });
        p
    }

    #[test]
    fn bottom_left_is_the_default_and_the_identity() {
        let d = Settings::default();
        assert_eq!(d.machine_origin, MachineOrigin::BottomLeft);
        let p = origin_project();
        let a = generate(&p, &Settings { machine_origin: MachineOrigin::BottomLeft, ..origin_settings(MachineOrigin::BottomLeft) }, &JobOptions::default());
        // same job with an explicit identity transform: every X/Y word is the bed coordinate
        let (segs, _) = interpret_machine(&a, 18000.0, 2000.0, true, &no_progress).unwrap();
        let (mapped, _) = interpret(&a, &origin_settings(MachineOrigin::BottomLeft), 18000.0, 2000.0);
        assert_eq!(segs.len(), mapped.len());
        for (x, y) in segs.iter().zip(&mapped) {
            assert_eq!((x.a, x.b), (y.a, y.b));
        }
        // plain square: bed coordinates verbatim
        let g = generate(&project_with(LayerMode::Line, vec![square(10.0, 20.0, 5.0)]), &Settings::default(), &JobOptions::default());
        assert!(g.contains("G0 X10 Y20\n") && g.contains("X15 Y25"), "{g}");
    }

    #[test]
    fn every_origin_keeps_the_job_on_the_bed_and_oriented() {
        let p = origin_project();
        let base = generate(&p, &origin_settings(MachineOrigin::BottomLeft), &JobOptions::default());
        let (base_segs, base_stats) = interpret(&base, &origin_settings(MachineOrigin::BottomLeft), 18000.0, 2000.0);
        assert!(base.contains("G3 ") && !base.contains("G2 "), "circle is fitted with CCW arcs on the front-left origin");
        for o in ORIGINS {
            let st = origin_settings(o);
            let g = generate(&p, &st, &JobOptions::default());
            // raw controller coordinates stay inside [0..W] x [0..H]
            let (raw, _) = interpret_machine(&g, 18000.0, 2000.0, true, &no_progress).unwrap();
            for s in &raw {
                for q in [s.a, s.b] {
                    assert!(q.x >= -1e-6 && q.x <= 300.0 + 1e-6 && q.y >= -1e-6 && q.y <= 200.0 + 1e-6, "{o:?}: {q:?}");
                }
            }
            // preview maps back onto exactly the bed-space toolpath of the front-left job
            let (segs, stats) = interpret(&g, &st, 18000.0, 2000.0);
            assert_eq!(segs.len(), base_segs.len(), "{o:?}");
            for (i, (a, b)) in segs.iter().zip(&base_segs).enumerate() {
                // the head starts at the machine origin: only the first move's start differs
                assert!(i == 0 || a.a.dist(b.a) < 5e-3, "{o:?}: {a:?} vs {b:?}");
                assert!(a.b.dist(b.b) < 5e-3, "{o:?}: {a:?} vs {b:?}");
                assert_eq!((a.s, a.rapid), (b.s, b.rapid), "{o:?}");
            }
            assert!((stats.cut_mm - base_stats.cut_mm).abs() < 0.05, "{o:?}");
            let (bb, base_bb) = (stats.bbox.unwrap(), base_stats.bbox.unwrap()); // burn extent
            assert!(bb.min.dist(base_bb.min) < 5e-3 && bb.max.dist(base_bb.max) < 5e-3, "{o:?}: {bb:?} vs {base_bb:?}");
            // arcs: one mirrored axis flips G3 <-> G2
            let (ccw, cw) = (g.contains("G3 "), g.contains("G2 "));
            assert_eq!((ccw, cw), if o.mirrors() { (false, true) } else { (true, false) }, "{o:?}");
        }
    }

    #[test]
    fn origin_coordinates_count_from_the_chosen_corner() {
        let p = project_with(LayerMode::Line, vec![square(10.0, 20.0, 30.0)]);
        let first = |o: MachineOrigin| generate(&p, &origin_settings(o), &JobOptions::default()).lines().find(|l| l.starts_with("G0")).unwrap().to_owned();
        assert_eq!(first(MachineOrigin::BottomLeft), "G0 X10 Y20");
        assert_eq!(first(MachineOrigin::TopLeft), "G0 X10 Y180"); // 200 - 20
        assert_eq!(first(MachineOrigin::BottomRight), "G0 X290 Y20"); // 300 - 10
        assert_eq!(first(MachineOrigin::TopRight), "G0 X290 Y180");
    }

    #[test]
    fn raster_images_and_fills_burn_the_same_spots_at_every_origin() {
        let p = origin_project();
        for layer in [1u32, 2] {
            let mut only = p.clone();
            only.layers.retain(|l| l.id == layer);
            only.objects.retain(|o| o.layer == layer);
            let base = burns(&generate(&only, &origin_settings(MachineOrigin::BottomLeft), &JobOptions::default()));
            assert!(!base.is_empty());
            for o in ORIGINS {
                let st = origin_settings(o);
                let (segs, _) = interpret(&generate(&only, &st, &JobOptions::default()), &st, 18000.0, 2000.0);
                let got: Vec<_> = segs.iter().filter(|s| s.s.is_some()).collect();
                assert_eq!(got.len(), base.len(), "layer {layer} {o:?}");
                for (a, b) in got.iter().zip(&base) {
                    assert!(a.a.dist(b.a) < 2e-3 && a.b.dist(b.b) < 2e-3, "layer {layer} {o:?}: {a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn start_from_current_position_places_the_anchor_at_the_head_for_every_origin() {
        let p = project_with(LayerMode::Line, vec![square(10.0, 20.0, 30.0)]);
        let bb = p.output_bbox();
        let head = P::new(50.0, 60.0);
        for o in ORIGINS {
            let st = origin_settings(o);
            for anchor in StartAnchor::GRID {
                let off = placement_offset(&bb, anchor, head, &st);
                let (fx, fy) = anchor.fractions();
                let m = st.to_machine(bb.at(fx, fy));
                assert!((m.x + off.x - head.x).abs() < 1e-9 && (m.y + off.y - head.y).abs() < 1e-9, "{o:?} {anchor:?}");
                // the job keeps its shape and orientation: its machine bbox is the mapped bed bbox, shifted
                let g = generate(&p, &st, &JobOptions { offset: off });
                let (raw, _) = interpret_machine(&g, 18000.0, 2000.0, true, &no_progress).unwrap();
                let got = BBox::of_points(raw.iter().filter(|s| s.s.is_some()).flat_map(|s| [&s.a, &s.b]));
                let want = o.bbox_to_machine(&bb, st.bed()).translated(off);
                assert!(got.min.dist(want.min) < 1e-6 && got.max.dist(want.max) < 1e-6, "{o:?} {anchor:?}: {got:?} vs {want:?}");
            }
            // front-left keeps the old anchor maths
            if o == MachineOrigin::BottomLeft {
                for anchor in StartAnchor::GRID {
                    assert_eq!(placement_offset(&bb, anchor, head, &st), anchor_offset(&bb, anchor, head));
                }
            }
        }
    }

    #[test]
    fn frame_and_return_to_origin_follow_the_machine_origin() {
        let bb = BBox { min: P::new(10.0, 20.0), max: P::new(40.0, 30.0) };
        let st = origin_settings(MachineOrigin::TopRight);
        let f = frame(&bb, &st, &JobOptions::default());
        assert!(f.contains("G0 X290 Y180\n") && f.contains("X260 Y170"), "{f}");
        // "return to origin" goes to the machine origin (offset 0 = the origin corner), not to a bed corner
        let g = generate(&project_with(LayerMode::Line, vec![square(10.0, 20.0, 30.0)]), &Settings { return_to_origin: true, ..st }, &JobOptions::default());
        assert!(g.trim_end().ends_with("G0 X0 Y0"), "{g}");
    }
}
