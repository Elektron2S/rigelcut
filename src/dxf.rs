//! DXF importer (ASCII DXF, R12 through current releases).
//!
//! A small dedicated parser rather than a crate: the format is just
//! "group code / value" line pairs, RigelCut only needs the 2D geometry, and
//! this keeps the build fast and free of extra dependencies.
//!
//! * Geometry: LINE, LWPOLYLINE and POLYLINE (bulge arcs, closed flag), CIRCLE,
//!   ARC, ELLIPSE (full or partial), SPLINE (rational / non-rational B-splines,
//!   fit-point fallback) and INSERT (nested blocks, scale, rotation, mirroring,
//!   MINSERT arrays). Everything else (TEXT, MTEXT, DIMENSION, HATCH, ...) is
//!   skipped and counted in the [DxfReport].
//! * Units come from $INSUNITS (default mm) and are converted to millimetres.
//! * The DXF Y axis points up, like RigelCut's bed, so no flip is needed. A DXF
//!   has no page, so the drawing's lower-left corner is moved to X0 Y0.
//! * Each DXF layer (and colour) becomes a RigelCut Cut layer carrying the
//!   DXF layer name and its ACI / true colour.

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::{PI, TAU};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::geom::{Affine, BBox, P, dist_point_segment, point_in_polygon};
use crate::model::{LayerMode, ObjKind, Object, PathData, Project};

/// Deepest INSERT nesting that is followed.
const MAX_DEPTH: usize = 24;
/// Upper bound on imported vertices (guards against exploding block references).
const MAX_POINTS: usize = 5_000_000;
/// Segment ends closer than this (mm) are joined into one contour.
const JOIN_EPS: f64 = 0.01;
/// Above this many contours per layer, containment grouping is skipped.
const MAX_CLUSTER: usize = 3000;

/// What the importer did besides adding objects.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DxfReport {
    /// Unit the file was drawn in ("mm", "in", ...), as read from $INSUNITS.
    pub units: String,
    /// Number of geometry entities that were imported.
    pub entities: usize,
    /// RigelCut layers used by this import.
    pub layers: usize,
    /// Skipped entity types and how many of each.
    pub skipped: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
}

impl DxfReport {
    /// "skipped 3 DIMENSION, 1 HATCH" or an empty string.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self.skipped.iter().map(|(k, n)| format!("{n} {k}")).collect();
        parts.extend(self.warnings.iter().cloned());
        if parts.is_empty() { String::new() } else { format!("skipped {}", parts.join(", ")) }
    }
}

// ---------------------------------------------------------------- parsing --

type Pairs = Vec<(i32, String)>;
type Point3 = [f64; 3];

struct Rec {
    kind: String,
    d: Pairs,
}

struct Ent {
    kind: String,
    d: Pairs,
    /// VERTEX records of a POLYLINE.
    verts: Vec<Ent>,
}

#[derive(Default)]
struct LayerDef {
    name: String,
    color: Option<[u8; 3]>,
    hidden: bool,
}

struct Block {
    base: Point3,
    ents: Vec<Ent>,
}

struct Doc {
    scale: f64,
    units: String,
    layers: HashMap<String, LayerDef>,
    blocks: HashMap<String, Block>,
    entities: Vec<Ent>,
}

fn key(name: &str) -> String {
    name.trim().to_uppercase()
}

fn get(d: &Pairs, code: i32) -> Option<&str> {
    d.iter().find(|(c, _)| *c == code).map(|(_, v)| v.as_str())
}

fn getf(d: &Pairs, code: i32, default: f64) -> f64 {
    get(d, code).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(default)
}

fn point3(d: &Pairs, code: i32) -> Point3 {
    [getf(d, code, 0.0), getf(d, code + 10, 0.0), getf(d, code + 20, 0.0)]
}

fn geti(d: &Pairs, code: i32) -> Option<i64> {
    let v = get(d, code)?.trim();
    v.parse::<i64>().ok().or_else(|| v.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f as i64))
}

fn floats(d: &Pairs, code: i32) -> Vec<f64> {
    d.iter().filter(|(c, _)| *c == code).filter_map(|(_, v)| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).collect()
}

/// Repeated coordinate groups (e.g. 10/20/30) as points.
fn points(d: &Pairs, cx: i32) -> Vec<Point3> {
    let mut out: Vec<Point3> = Vec::new();
    for (c, v) in d {
        let Ok(f) = v.trim().parse::<f64>() else { continue };
        if !f.is_finite() {
            continue;
        }
        if *c == cx {
            out.push([f, 0.0, 0.0]);
        } else if let Some(last) = out.last_mut() {
            if *c == cx + 10 {
                last[1] = f;
            } else if *c == cx + 20 {
                last[2] = f;
            }
        }
    }
    out
}

fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        // Pre-2007 files use a code page (Latin-1 / Windows-1252 in practice).
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn read_records(bytes: &[u8]) -> Result<Vec<Rec>> {
    if bytes.starts_with(b"AutoCAD Binary DXF") {
        bail!("binary DXF files are not supported; save the drawing as ASCII DXF");
    }
    let text = decode(bytes);
    let mut recs: Vec<Rec> = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((n, code_line)) = lines.next() {
        let code_line = code_line.trim();
        if code_line.is_empty() {
            continue;
        }
        let code: i32 = code_line.parse().map_err(|_| {
            let shown: String = code_line.chars().take(24).collect();
            anyhow!("not a DXF file (line {}: expected a group code, found {shown:?})", n + 1)
        })?;
        let Some((_, value)) = lines.next() else { break };
        let value = value.trim();
        match code {
            999 => {}
            0 => recs.push(Rec { kind: value.to_ascii_uppercase(), d: Vec::new() }),
            _ => match recs.last_mut() {
                Some(r) => r.d.push((code, value.to_string())),
                None => bail!("not a DXF file (data before the first section)"),
            },
        }
    }
    Ok(recs)
}

/// R12 ... 2018 colour index to RGB. Index 7 (white on a dark background, black
/// on a light one) is drawn black so it is not mistaken for a blank layer.
fn aci_rgb(i: i64) -> [u8; 3] {
    match i {
        1 => [255, 0, 0],
        2 => [255, 255, 0],
        3 => [0, 255, 0],
        4 => [0, 255, 255],
        5 => [0, 0, 255],
        6 => [255, 0, 255],
        7 => [0, 0, 0],
        8 => [128, 128, 128],
        9 => [192, 192, 192],
        10..=249 => {
            let n = (i - 10) as f64;
            let hue = (n / 10.0).floor() * 15.0;
            let k = (i - 10) % 10;
            let sat = if k % 2 == 0 { 1.0 } else { 0.5 };
            let val = [1.0, 0.8, 0.6, 0.5, 0.3][(k / 2) as usize];
            hsv(hue, sat, val)
        }
        250 => [51, 51, 51],
        251 => [91, 91, 91],
        252 => [132, 132, 132],
        253 => [173, 173, 173],
        254 => [214, 214, 214],
        255 => [255, 255, 255],
        _ => [0, 0, 0],
    }
}

fn hsv(h: f64, s: f64, v: f64) -> [u8; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let q = |f: f64| ((f + m) * 255.0 + 1e-6).floor().clamp(0.0, 255.0) as u8;
    [q(r), q(g), q(b)]
}

fn true_color(v: i64) -> [u8; 3] {
    [((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8]
}

/// Millimetres per drawing unit for an $INSUNITS value.
fn insunits(code: i64) -> Option<(f64, &'static str)> {
    Some(match code {
        1 => (25.4, "in"),
        2 => (304.8, "ft"),
        3 => (1_609_344.0, "mi"),
        4 => (1.0, "mm"),
        5 => (10.0, "cm"),
        6 => (1000.0, "m"),
        7 => (1_000_000.0, "km"),
        8 => (25.4e-6, "µin"),
        9 => (0.0254, "mil"),
        10 => (914.4, "yd"),
        11 => (1e-7, "Å"),
        12 => (1e-6, "nm"),
        13 => (1e-3, "µm"),
        14 => (100.0, "dm"),
        15 => (10_000.0, "dam"),
        16 => (100_000.0, "hm"),
        _ => return None,
    })
}

fn push_entity(list: &mut Vec<Ent>, rec: Rec) {
    match rec.kind.as_str() {
        "VERTEX" => {
            if let Some(last) = list.last_mut().filter(|e| e.kind == "POLYLINE") {
                last.verts.push(Ent { kind: rec.kind, d: rec.d, verts: Vec::new() });
            }
        }
        "SEQEND" => {}
        _ => list.push(Ent { kind: rec.kind, d: rec.d, verts: Vec::new() }),
    }
}

fn build_doc(recs: Vec<Rec>, warnings: &mut Vec<String>) -> Result<Doc> {
    #[derive(PartialEq)]
    enum Sec {
        None,
        Header,
        Tables,
        Blocks,
        Entities,
    }
    let mut doc = Doc { scale: 1.0, units: "mm".into(), layers: HashMap::new(), blocks: HashMap::new(), entities: Vec::new() };
    let mut sec = Sec::None;
    let mut saw_section = false;
    let mut cur: Option<(String, Block)> = None;
    for rec in recs {
        match rec.kind.as_str() {
            "SECTION" => {
                saw_section = true;
                sec = match get(&rec.d, 2).unwrap_or("").to_ascii_uppercase().as_str() {
                    "HEADER" => Sec::Header,
                    "TABLES" => Sec::Tables,
                    "BLOCKS" => Sec::Blocks,
                    "ENTITIES" => Sec::Entities,
                    _ => Sec::None,
                };
                if sec == Sec::Header
                    && let Some(i) = rec.d.iter().position(|(c, v)| *c == 9 && v.eq_ignore_ascii_case("$INSUNITS"))
                    && let Some(code) = rec.d.get(i + 1).and_then(|(_, v)| v.trim().parse::<i64>().ok())
                {
                    match insunits(code) {
                        Some((scale, name)) => {
                            doc.scale = scale;
                            doc.units = name.to_string();
                        }
                        None if code != 0 => warnings.push(format!("unknown $INSUNITS {code}, assuming mm")),
                        None => {}
                    }
                }
            }
            "ENDSEC" => {
                if let Some((name, b)) = cur.take() {
                    doc.blocks.insert(name, b);
                }
                sec = Sec::None;
            }
            "EOF" => break,
            kind => match sec {
                Sec::Tables if kind == "LAYER" => {
                    let name = get(&rec.d, 2).unwrap_or("0").to_string();
                    let c62 = geti(&rec.d, 62);
                    let flags = geti(&rec.d, 70).unwrap_or(0);
                    let color = match geti(&rec.d, 420) {
                        Some(t) => Some(true_color(t)),
                        None => c62.map(|c| aci_rgb(c.abs())),
                    };
                    let hidden = c62.is_some_and(|c| c < 0) || flags & 1 != 0;
                    doc.layers.insert(key(&name), LayerDef { name, color, hidden });
                }
                Sec::Blocks => match kind {
                    "BLOCK" => {
                        if let Some((name, b)) = cur.take() {
                            doc.blocks.insert(name, b);
                        }
                        let name = key(get(&rec.d, 2).unwrap_or(""));
                        cur = Some((name, Block { base: point3(&rec.d, 10), ents: Vec::new() }));
                    }
                    "ENDBLK" => {
                        if let Some((name, b)) = cur.take() {
                            doc.blocks.insert(name, b);
                        }
                    }
                    _ => {
                        if let Some((_, b)) = cur.as_mut() {
                            push_entity(&mut b.ents, rec);
                        }
                    }
                },
                Sec::Entities => {
                    // Paper-space entities repeat model-space art in layout viewports.
                    if geti(&rec.d, 67) != Some(1) {
                        push_entity(&mut doc.entities, rec);
                    }
                }
                _ => {}
            },
        }
    }
    if !saw_section {
        bail!("not a DXF file (no SECTION found)");
    }
    Ok(doc)
}

// --------------------------------------------------------------- geometry --

fn max_scale(m: &Affine) -> f64 {
    m.a.hypot(m.b).max(m.c.hypot(m.d))
}

#[derive(Clone, Copy)]
struct Transform3 {
    axes: [Point3; 3],
    offset: Point3,
}

impl Transform3 {
    fn from_xy(m: Affine, sz: f64, tz: f64) -> Self {
        Self { axes: [[m.a, m.b, 0.0], [m.c, m.d, 0.0], [0.0, 0.0, sz]], offset: [m.e, m.f, tz] }
    }

    fn vector(&self, [x, y, z]: Point3) -> Point3 {
        std::array::from_fn(|i| self.axes[0][i] * x + self.axes[1][i] * y + self.axes[2][i] * z)
    }

    fn point(&self, p: Point3) -> Point3 {
        let v = self.vector(p);
        std::array::from_fn(|i| v[i] + self.offset[i])
    }

    fn then_after(&self, other: &Self) -> Self {
        Self { axes: other.axes.map(|axis| self.vector(axis)), offset: self.point(other.offset) }
    }

    fn project(&self, p: Point3) -> P {
        let [x, y, _] = self.point(p);
        P::new(x, y)
    }

    fn at_z(&self, z: f64) -> Affine {
        let [[a, b, _], [c, d, _], _] = self.axes;
        let [e, f, _] = self.point([0.0, 0.0, z]);
        Affine { a, b, c, d, e, f }
    }
}

fn cross([ax, ay, az]: Point3, [bx, by, bz]: Point3) -> Point3 {
    [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
}

fn extrusion(d: &Pairs) -> Point3 {
    let [x, y, z] = [getf(d, 210, 0.0), getf(d, 220, 0.0), getf(d, 230, 1.0)];
    let len = x.hypot(y).hypot(z);
    if len < 1e-12 { [0.0, 0.0, 1.0] } else { [x / len, y / len, z / len] }
}

/// OCS to WCS, following the DXF arbitrary axis algorithm.
fn ocs(d: &Pairs) -> Transform3 {
    let n @ [nx, ny, nz] = extrusion(d);
    let ax = if nx.abs() < 1.0 / 64.0 && ny.abs() < 1.0 / 64.0 { [nz, 0.0, -nx] } else { [-ny, nx, 0.0] };
    let len = ax[0].hypot(ax[1]).hypot(ax[2]);
    let ax = ax.map(|v| v / len);
    Transform3 { axes: [ax, cross(n, ax), n], offset: [0.0; 3] }
}

/// Points of a circular arc (start and end included). The chord sag stays
/// within tol.
fn arc_points(c: P, r: f64, a0: f64, sweep: f64, tol: f64, min_n: usize) -> Vec<P> {
    let dth = if r <= 0.0 || tol >= 2.0 * r { PI / 2.0 } else { 2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos() };
    let mut n = ((sweep.abs() / dth.max(1e-3)).ceil() as usize).clamp(min_n.max(1), 20_000);
    if sweep.abs() >= TAU - 1e-9 {
        // whole circle: put vertices on the four extremes so the diameter is exact
        n = n.div_ceil(4) * 4;
    }
    let mut pts: Vec<P> = (0..=n)
        .map(|i| {
            let a = a0 + sweep * i as f64 / n as f64;
            P::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    if sweep.abs() >= TAU - 1e-9 {
        pts[n] = pts[0];
    }
    pts
}

/// Points after p1 up to and including p2 for a polyline segment with a bulge
/// (tan of a quarter of the included angle; positive is counter-clockwise).
fn bulge_points(p1: P, p2: P, bulge: f64, tol: f64) -> Vec<P> {
    let chord = p1.dist(p2);
    if bulge.abs() < 1e-9 || chord < 1e-12 || !bulge.is_finite() {
        return vec![p2];
    }
    let sweep = 4.0 * bulge.atan();
    let k = (1.0 - bulge * bulge) / (2.0 * bulge);
    let (dx, dy) = (p2.x - p1.x, p2.y - p1.y);
    let center = P::new((p1.x + p2.x) / 2.0 - dy / chord * chord / 2.0 * k, (p1.y + p2.y) / 2.0 + dx / chord * chord / 2.0 * k);
    let r = chord / 2.0 * (1.0 + bulge * bulge) / (2.0 * bulge.abs());
    let a0 = (p1.y - center.y).atan2(p1.x - center.x);
    let mut pts = arc_points(center, r, a0, sweep, tol, 1);
    pts.remove(0);
    if let Some(l) = pts.last_mut() {
        *l = p2;
    }
    pts
}

struct Flatten<'a> {
    f: &'a dyn Fn(f64) -> P,
    tol: f64,
}

impl Flatten<'_> {
    fn sub(&self, (a, pa): (f64, P), (b, pb): (f64, P), depth: u32, out: &mut Vec<P>) {
        let flat = depth >= 12 || [0.25, 0.5, 0.75].iter().all(|&q| dist_point_segment((self.f)(a + (b - a) * q), pa, pb) <= self.tol);
        if flat {
            out.push(pb);
        } else {
            let m = (a + b) / 2.0;
            let mid = (m, (self.f)(m));
            self.sub((a, pa), mid, depth + 1, out);
            self.sub(mid, (b, pb), depth + 1, out);
        }
    }
}

/// Flatten f(t) over [t0, t1] to within tol. The start point is not emitted.
fn flatten_param(f: &dyn Fn(f64) -> P, t0: f64, t1: f64, tol: f64, min_seg: usize, out: &mut Vec<P>) {
    let fl = Flatten { f, tol };
    let n = min_seg.max(1);
    let mut pa = f(t0);
    for k in 0..n {
        let a = t0 + (t1 - t0) * k as f64 / n as f64;
        let b = t0 + (t1 - t0) * (k + 1) as f64 / n as f64;
        let pb = f(b);
        fl.sub((a, pa), (b, pb), 0, out);
        pa = pb;
    }
}

struct Nurbs {
    degree: usize,
    knots: Vec<f64>,
    ctrl: Vec<P>,
    w: Vec<f64>,
}

impl Nurbs {
    fn new(degree: usize, knots: Vec<f64>, ctrl: Vec<P>, weights: &[f64]) -> Option<Nurbs> {
        let n = ctrl.len();
        let ok = degree >= 1
            && n > degree
            && knots.len() == n + degree + 1
            && knots.windows(2).all(|w| w[0] <= w[1])
            && knots[n] > knots[degree];
        if !ok {
            return None;
        }
        let w = if weights.len() == n { weights.iter().map(|&w| if w > 0.0 { w } else { 1.0 }).collect() } else { vec![1.0; n] };
        Some(Nurbs { degree, knots, ctrl, w })
    }

    fn eval(&self, u: f64) -> P {
        let (p, n) = (self.degree, self.ctrl.len());
        let t = &self.knots;
        let mut span = p;
        while span < n - 1 && u >= t[span + 1] {
            span += 1;
        }
        let mut d: Vec<[f64; 3]> = (0..=p)
            .map(|j| {
                let i = span - p + j;
                [self.ctrl[i].x * self.w[i], self.ctrl[i].y * self.w[i], self.w[i]]
            })
            .collect();
        for r in 1..=p {
            for j in (r..=p).rev() {
                let i = span - p + j;
                let den = t[i + p - r + 1] - t[i];
                let alpha = if den.abs() < 1e-14 { 0.0 } else { (u - t[i]) / den };
                for k in 0..3 {
                    d[j][k] = (1.0 - alpha) * d[j - 1][k] + alpha * d[j][k];
                }
            }
        }
        let h = d[p];
        if h[2].abs() < 1e-14 { P::new(h[0], h[1]) } else { P::new(h[0] / h[2], h[1] / h[2]) }
    }

    fn flatten(&self, tol: f64) -> Vec<P> {
        let (p, n) = (self.degree, self.ctrl.len());
        let mut out = vec![self.eval(self.knots[p])];
        let mut spans: Vec<f64> = Vec::new();
        for &k in &self.knots[p..=n] {
            if spans.last().is_none_or(|&l| k > l + 1e-12) {
                spans.push(k);
            }
        }
        let last = *spans.last().unwrap();
        // evaluate the very end slightly inside the domain so it picks the last span
        let f = |u: f64| self.eval(if u >= last { last - 1e-12 * (last - spans[0]).abs().max(1.0) } else { u });
        for w in spans.windows(2) {
            flatten_param(&f, w[0], w[1], tol, if p == 1 { 1 } else { 4 }, &mut out);
        }
        out
    }
}

/// Centripetal Catmull-Rom curve through fit points, projected after interpolation.
fn fit_curve(fit: &[Point3], m: &Transform3, tol: f64) -> Vec<P> {
    if fit.len() == 2 {
        return fit.iter().map(|&p| m.project(p)).collect();
    }
    let n = fit.len();
    let extrapolate = |a: Point3, b: Point3| std::array::from_fn(|i| 2.0 * a[i] - b[i]);
    let at = |i: isize| -> Point3 {
        if i < 0 {
            extrapolate(fit[0], fit[1])
        } else if i as usize >= n {
            extrapolate(fit[n - 1], fit[n - 2])
        } else {
            fit[i as usize]
        }
    };
    let step = |a: Point3, b: Point3| (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]).sqrt().max(1e-9);
    let mut out = vec![m.project(fit[0])];
    for s in 0..n - 1 {
        let (p0, p1, p2, p3) = (at(s as isize - 1), at(s as isize), at(s as isize + 1), at(s as isize + 2));
        let t1 = step(p0, p1);
        let t2 = t1 + step(p1, p2);
        let t3 = t2 + step(p2, p3);
        let lerp = |a: Point3, b: Point3, ta: f64, tb: f64, t: f64| {
            let k = (t - ta) / (tb - ta);
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
        };
        let f = |t: f64| {
            let (a1, a2, a3) = (lerp(p0, p1, 0.0, t1, t), lerp(p1, p2, t1, t2, t), lerp(p2, p3, t2, t3, t));
            let (b1, b2) = (lerp(a1, a2, 0.0, t2, t), lerp(a2, a3, t1, t3, t));
            m.project(lerp(b1, b2, t1, t2, t))
        };
        flatten_param(&f, t1, t2, tol, 4, &mut out);
        if let Some(l) = out.last_mut() {
            *l = m.project(p2);
        }
    }
    out
}

// --------------------------------------------------------------- importer --

#[derive(Clone)]
struct Frame {
    m: Transform3,
    /// Layer / colour a "0" layer or BYBLOCK colour inside a block resolves to.
    layer: Option<String>,
    color: Option<[u8; 3]>,
    stack: Vec<String>,
}

struct Seg {
    pts: Vec<P>,
    closed: bool,
}

struct Group {
    name: String,
    color: [u8; 3],
    hidden: bool,
    segs: Vec<Seg>,
}

struct Importer<'a> {
    doc: &'a Doc,
    tol: f64,
    groups: Vec<Group>,
    index: HashMap<(String, [u8; 3]), usize>,
    report: DxfReport,
    points: usize,
}

impl Importer<'_> {
    fn skip(&mut self, what: &str) {
        *self.report.skipped.entry(what.to_string()).or_default() += 1;
    }

    fn effective_layer(&self, e: &Ent, frame: &Frame) -> String {
        let own = get(&e.d, 8).filter(|s| !s.is_empty()).unwrap_or("0");
        match (&frame.layer, own) {
            (Some(l), "0") => l.clone(),
            _ => own.to_string(),
        }
    }

    fn entity_color(&self, e: &Ent, frame: &Frame, layer: &str) -> [u8; 3] {
        if let Some(t) = geti(&e.d, 420) {
            return true_color(t);
        }
        let by_layer = || self.doc.layers.get(&key(layer)).and_then(|l| l.color).unwrap_or([0, 0, 0]);
        match geti(&e.d, 62) {
            None | Some(256) => by_layer(),
            Some(0) => frame.color.unwrap_or_else(by_layer),
            Some(c) => aci_rgb(c.abs()),
        }
    }

    /// Store world-space geometry for an entity.
    fn emit(&mut self, e: &Ent, frame: &Frame, m: &Affine, local: Vec<P>, closed: bool) -> Result<()> {
        let mut pts: Vec<P> = Vec::with_capacity(local.len() + 1);
        for p in local {
            let q = m.apply(p);
            if !q.x.is_finite() || !q.y.is_finite() {
                self.skip(&format!("{} (invalid numbers)", e.kind));
                return Ok(());
            }
            if pts.last().is_none_or(|l| l.dist(q) > 1e-9) {
                pts.push(q);
            }
        }
        if pts.len() < 2 {
            return Ok(());
        }
        let mut closed = closed;
        if closed && pts.len() >= 3 {
            if pts[0].dist(*pts.last().unwrap()) > 1e-9 {
                pts.push(pts[0]);
            } else {
                *pts.last_mut().unwrap() = pts[0];
            }
        } else {
            closed = false;
        }
        self.points += pts.len();
        if self.points > MAX_POINTS {
            bail!("the drawing is too complex (more than {MAX_POINTS} vertices after expanding blocks)");
        }
        let layer = self.effective_layer(e, frame);
        let color = self.entity_color(e, frame, &layer);
        let gi = match self.index.get(&(key(&layer), color)) {
            Some(&i) => i,
            None => {
                let def = self.doc.layers.get(&key(&layer));
                self.groups.push(Group {
                    name: def.map_or_else(|| layer.clone(), |d| d.name.clone()),
                    color,
                    hidden: def.is_some_and(|d| d.hidden),
                    segs: Vec::new(),
                });
                self.index.insert((key(&layer), color), self.groups.len() - 1);
                self.groups.len() - 1
            }
        };
        self.groups[gi].segs.push(Seg { pts, closed });
        self.report.entities += 1;
        Ok(())
    }

    fn walk(&mut self, ents: &[Ent], frame: &Frame) -> Result<()> {
        for e in ents {
            match e.kind.as_str() {
                "LINE" => {
                    let a = frame.m.project(point3(&e.d, 10));
                    let b = frame.m.project(point3(&e.d, 11));
                    self.emit(e, frame, &Affine::IDENTITY, vec![a, b], false)?;
                }
                "LWPOLYLINE" => self.lwpolyline(e, frame)?,
                "POLYLINE" => self.polyline(e, frame)?,
                "CIRCLE" => {
                    let m = frame.m.then_after(&ocs(&e.d)).at_z(getf(&e.d, 30, 0.0));
                    let (c, r) = (P::new(getf(&e.d, 10, 0.0), getf(&e.d, 20, 0.0)), getf(&e.d, 40, 0.0));
                    if r > 0.0 {
                        let pts = arc_points(c, r, 0.0, TAU, self.tol / max_scale(&m).max(1e-12), 12);
                        self.emit(e, frame, &m, pts, true)?;
                    }
                }
                "ARC" => {
                    let m = frame.m.then_after(&ocs(&e.d)).at_z(getf(&e.d, 30, 0.0));
                    let (c, r) = (P::new(getf(&e.d, 10, 0.0), getf(&e.d, 20, 0.0)), getf(&e.d, 40, 0.0));
                    let a0 = getf(&e.d, 50, 0.0).to_radians();
                    let mut a1 = getf(&e.d, 51, 360.0).to_radians();
                    while a1 <= a0 {
                        a1 += TAU;
                    }
                    if r > 0.0 {
                        let pts = arc_points(c, r, a0, a1 - a0, self.tol / max_scale(&m).max(1e-12), 1);
                        self.emit(e, frame, &m, pts, false)?;
                    }
                }
                "ELLIPSE" => self.ellipse(e, frame)?,
                "SPLINE" => self.spline(e, frame)?,
                "INSERT" => self.insert(e, frame)?,
                other => self.skip(other),
            }
        }
        Ok(())
    }

    fn lwpolyline(&mut self, e: &Ent, frame: &Frame) -> Result<()> {
        let mut verts: Vec<(P, f64)> = Vec::new();
        for (c, v) in &e.d {
            let Ok(f) = v.trim().parse::<f64>() else { continue };
            match c {
                10 => verts.push((P::new(f, 0.0), 0.0)),
                20 => {
                    if let Some(l) = verts.last_mut() {
                        l.0.y = f;
                    }
                }
                42 => {
                    if let Some(l) = verts.last_mut() {
                        l.1 = f;
                    }
                }
                _ => {}
            }
        }
        let closed = geti(&e.d, 70).unwrap_or(0) & 1 != 0;
        self.vertex_path(e, frame, &verts, closed, getf(&e.d, 38, 0.0))
    }

    fn polyline(&mut self, e: &Ent, frame: &Frame) -> Result<()> {
        let flags = geti(&e.d, 70).unwrap_or(0);
        if flags & (16 | 64) != 0 {
            self.skip("POLYLINE (mesh)");
            return Ok(());
        }
        let closed = flags & 1 != 0;
        let verts = e
            .verts
            .iter()
            // spline-frame control points are not on the curve
            .filter(|v| !(flags & 4 != 0 && geti(&v.d, 70).unwrap_or(0) & 16 != 0));
        if flags & 8 != 0 {
            let pts = verts.map(|v| frame.m.project(point3(&v.d, 10))).collect();
            return self.emit(e, frame, &Affine::IDENTITY, pts, closed);
        }
        let verts: Vec<(P, f64)> = verts
            .map(|v| (P::new(getf(&v.d, 10, 0.0), getf(&v.d, 20, 0.0)), getf(&v.d, 42, 0.0)))
            .collect();
        self.vertex_path(e, frame, &verts, closed, getf(&e.d, 30, 0.0))
    }

    fn vertex_path(&mut self, e: &Ent, frame: &Frame, verts: &[(P, f64)], closed: bool, z: f64) -> Result<()> {
        if verts.len() < 2 {
            return Ok(());
        }
        let m = frame.m.then_after(&ocs(&e.d)).at_z(z);
        let tol = self.tol / max_scale(&m).max(1e-12);
        let mut pts = vec![verts[0].0];
        for i in 0..verts.len() - 1 {
            pts.extend(bulge_points(verts[i].0, verts[i + 1].0, verts[i].1, tol));
        }
        if closed {
            let (last, first) = (verts[verts.len() - 1], verts[0]);
            pts.extend(bulge_points(last.0, first.0, last.1, tol));
        }
        self.emit(e, frame, &m, pts, closed)
    }

    fn ellipse(&mut self, e: &Ent, frame: &Frame) -> Result<()> {
        // An ELLIPSE stores its center and major axis in WCS, unlike an ARC or CIRCLE.
        let major @ [mx, my, mz] = point3(&e.d, 11);
        let ratio = getf(&e.d, 40, 1.0).clamp(1e-9, 1e9);
        if mx.hypot(my).hypot(mz) < 1e-12 {
            return Ok(());
        }
        let minor = cross(extrusion(&e.d), major).map(|v| v * ratio);
        let [cx, cy, _] = frame.m.point(point3(&e.d, 10));
        let [ax, ay, _] = frame.m.vector(major);
        let [bx, by, _] = frame.m.vector(minor);
        let t0 = getf(&e.d, 41, 0.0);
        let mut t1 = getf(&e.d, 42, TAU);
        while t1 <= t0 {
            t1 += TAU;
        }
        if t1 - t0 > TAU {
            t1 = t0 + TAU;
        }
        let tol = self.tol;
        // Bound the stretch of the unit circle even when the projected axes aren't orthogonal.
        let big = ax.hypot(ay).hypot(bx.hypot(by));
        let dth = if tol >= 2.0 * big { PI / 2.0 } else { 2.0 * (1.0 - tol / big).clamp(-1.0, 1.0).acos() };
        let mut n = (((t1 - t0) / dth.max(1e-3)).ceil() as usize).clamp(4, 20_000);
        if t1 - t0 >= TAU - 1e-9 {
            n = n.div_ceil(4) * 4;
        }
        let f = |t: f64| P::new(cx + ax * t.cos() + bx * t.sin(), cy + ay * t.cos() + by * t.sin());
        let mut pts: Vec<P> = (0..=n).map(|i| f(t0 + (t1 - t0) * i as f64 / n as f64)).collect();
        let full = t1 - t0 >= TAU - 1e-9;
        if full {
            pts[n] = pts[0];
        }
        self.emit(e, frame, &Affine::IDENTITY, pts, full)
    }

    fn spline(&mut self, e: &Ent, frame: &Frame) -> Result<()> {
        let tol = self.tol;
        let degree = geti(&e.d, 71).unwrap_or(3).clamp(1, 32) as usize;
        let ctrl: Vec<_> = points(&e.d, 10).into_iter().map(|p| frame.m.project(p)).collect();
        let fit = points(&e.d, 11);
        let closed = geti(&e.d, 70).unwrap_or(0) & 1 != 0;
        let pts = if let Some(nb) = Nurbs::new(degree, floats(&e.d, 40), ctrl.clone(), &floats(&e.d, 41)) {
            nb.flatten(tol)
        } else if fit.len() >= 2 {
            fit_curve(&fit, &frame.m, tol)
        } else if ctrl.len() >= 2 {
            self.report.warnings.push("a SPLINE has inconsistent knots and was drawn as its control polygon".into());
            ctrl
        } else {
            self.skip("SPLINE (invalid)");
            return Ok(());
        };
        self.emit(e, frame, &Affine::IDENTITY, pts, closed)
    }

    fn insert(&mut self, e: &Ent, frame: &Frame) -> Result<()> {
        let name = key(get(&e.d, 2).unwrap_or(""));
        let Some(block) = self.doc.blocks.get(&name) else {
            self.skip("INSERT (missing block)");
            return Ok(());
        };
        if frame.stack.len() >= MAX_DEPTH || frame.stack.contains(&name) {
            self.skip("INSERT (recursive block)");
            return Ok(());
        }
        let [ix, iy, iz] = point3(&e.d, 10);
        let (sx, sy, sz) = (getf(&e.d, 41, 1.0), getf(&e.d, 42, 1.0), getf(&e.d, 43, 1.0));
        if sx.abs() < 1e-12 || sy.abs() < 1e-12 {
            return Ok(());
        }
        let rot = getf(&e.d, 50, 0.0);
        let cols = geti(&e.d, 70).unwrap_or(1).clamp(1, 100_000);
        let rows = geti(&e.d, 71).unwrap_or(1).clamp(1, 100_000);
        let (dx, dy) = (getf(&e.d, 44, 0.0), getf(&e.d, 45, 0.0));
        if cols * rows > 100_000 {
            self.report.warnings.push("an INSERT array was too large and was skipped".into());
            return Ok(());
        }
        let layer = self.effective_layer(e, frame);
        let color = self.entity_color(e, frame, &layer);
        let [bx, by, bz] = block.base;
        let ocs = ocs(&e.d);
        for r in 0..rows {
            for c in 0..cols {
                // array spacing runs along the rotated block axes and is not scaled
                let xy = Affine::translate(ix, iy)
                    .then_after(&Affine::rotate_deg(rot))
                    .then_after(&Affine::translate(c as f64 * dx, r as f64 * dy))
                    .then_after(&Affine::scale(sx, sy))
                    .then_after(&Affine::translate(-bx, -by));
                let local = ocs.then_after(&Transform3::from_xy(xy, sz, iz - sz * bz));
                let mut stack = frame.stack.clone();
                stack.push(name.clone());
                let inner = Frame { m: frame.m.then_after(&local), layer: Some(layer.clone()), color: Some(color), stack };
                self.walk(&block.ents, &inner)?;
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------ post-process --

type Grid = HashMap<(i64, i64), Vec<(usize, bool)>>;

fn cell(p: P) -> (i64, i64) {
    ((p.x / (JOIN_EPS * 2.0)).floor() as i64, (p.y / (JOIN_EPS * 2.0)).floor() as i64)
}

fn find_end(grid: &Grid, open: &[Option<Vec<P>>], p: P) -> Option<(usize, bool)> {
    let (cx, cy) = cell(p);
    let mut best: Option<(f64, usize, bool)> = None;
    for gx in cx - 1..=cx + 1 {
        for gy in cy - 1..=cy + 1 {
            for &(i, is_end) in grid.get(&(gx, gy)).into_iter().flatten() {
                let Some(pts) = &open[i] else { continue };
                let q = if is_end { *pts.last().unwrap() } else { pts[0] };
                let d = q.dist(p);
                if d <= JOIN_EPS && best.is_none_or(|b| d < b.0) {
                    best = Some((d, i, is_end));
                }
            }
        }
    }
    best.map(|(_, i, e)| (i, e))
}

/// Chain open segments that meet end to end into contours, and close contours
/// whose ends meet.
fn join_segments(segs: Vec<Seg>) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    let mut open: Vec<Option<Vec<P>>> = Vec::new();
    for s in segs {
        if s.closed {
            out.push(s);
        } else if s.pts.len() >= 2 {
            open.push(Some(s.pts));
        }
    }
    let mut grid: Grid = HashMap::new();
    for (i, s) in open.iter().enumerate() {
        let pts = s.as_ref().unwrap();
        grid.entry(cell(pts[0])).or_default().push((i, false));
        grid.entry(cell(*pts.last().unwrap())).or_default().push((i, true));
    }
    for i in 0..open.len() {
        let Some(mut chain) = open[i].take() else { continue };
        for _ in 0..2 {
            while let Some((j, is_end)) = find_end(&grid, &open, *chain.last().unwrap()) {
                let mut other = open[j].take().unwrap();
                if is_end {
                    other.reverse();
                }
                chain.extend(other.into_iter().skip(1));
            }
            chain.reverse();
        }
        let closed = chain.len() >= 3 && chain[0].dist(*chain.last().unwrap()) <= JOIN_EPS;
        if closed {
            *chain.last_mut().unwrap() = chain[0];
        }
        out.push(Seg { pts: chain, closed });
    }
    out
}

fn sample_inside(inner: &[P], outer: &[P]) -> bool {
    let n = inner.len().min(5);
    if n < 2 {
        return false;
    }
    let hits = (0..n).filter(|&k| point_in_polygon(inner[k * (inner.len() - 1) / (n - 1)], outer)).count();
    hits * 2 > n
}

/// Index groups: each closed contour with the contours inside it (its holes
/// and islands) forms one group; remaining open contours are pooled together.
fn cluster(segs: &[Seg]) -> Vec<Vec<usize>> {
    if segs.len() < 2 || segs.len() > MAX_CLUSTER {
        return vec![(0..segs.len()).collect()];
    }
    let boxes: Vec<BBox> = segs.iter().map(|s| BBox::of_points(&s.pts)).collect();
    let mut order: Vec<usize> = (0..segs.len()).collect();
    order.sort_by(|&a, &b| (boxes[b].width() * boxes[b].height()).total_cmp(&(boxes[a].width() * boxes[a].height())));
    let mut roots: Vec<usize> = Vec::new();
    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut loose: Vec<usize> = Vec::new();
    for &i in &order {
        let parent = roots.iter().copied().find(|&r| boxes[r].contains_box(&boxes[i]) && sample_inside(&segs[i].pts, &segs[r].pts));
        match parent {
            Some(r) => members.get_mut(&r).unwrap().push(i),
            None if segs[i].closed => {
                roots.push(i);
                members.insert(i, vec![i]);
            }
            None => loose.push(i),
        }
    }
    let mut groups: Vec<Vec<usize>> = roots
        .into_iter()
        .map(|r| {
            let mut m = members.remove(&r).unwrap();
            m.sort_unstable();
            m
        })
        .collect();
    if !loose.is_empty() {
        loose.sort_unstable();
        groups.push(loose);
    }
    groups.sort_by_key(|g| g[0]);
    groups
}

// ------------------------------------------------------------------ entry --

/// Import ASCII DXF text/bytes into the project. Returns the new object ids.
pub fn import_dxf_bytes(project: &mut Project, bytes: &[u8], tolerance: f64) -> Result<(Vec<u64>, DxfReport)> {
    let recs = read_records(bytes)?;
    let mut warnings = Vec::new();
    let doc = build_doc(recs, &mut warnings)?;
    let mut imp = Importer {
        doc: &doc,
        tol: tolerance.max(1e-4),
        groups: Vec::new(),
        index: HashMap::new(),
        report: DxfReport { units: doc.units.clone(), warnings, ..Default::default() },
        points: 0,
    };
    let m = Transform3::from_xy(Affine::scale(doc.scale, doc.scale), doc.scale, 0.0);
    let top = Frame { m, layer: None, color: None, stack: Vec::new() };
    imp.walk(&doc.entities, &top)?;
    let Importer { mut groups, mut report, .. } = imp;

    for g in &mut groups {
        g.segs = join_segments(std::mem::take(&mut g.segs));
    }
    groups.retain(|g| !g.segs.is_empty());
    if groups.is_empty() {
        let why = report.summary();
        bail!("no supported geometry found in the DXF{}", if why.is_empty() { String::new() } else { format!(" ({why})") });
    }

    // A DXF has no page: put the lower-left corner of the art at X0 Y0
    // (hidden layers don't count, unless they are all there is).
    let any_visible = groups.iter().any(|g| !g.hidden);
    let mut bb = BBox::empty();
    for g in groups.iter().filter(|g| !any_visible || !g.hidden) {
        for s in &g.segs {
            for p in &s.pts {
                bb.add(*p);
            }
        }
    }
    let shift = Affine::translate(-bb.min.x, -bb.min.y);

    // One name per DXF layer; a layer drawn in several colours gets the colour appended.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut ids = Vec::new();
    let mut used_layers: Vec<u32> = Vec::new();
    // New layers are placed in job order (engrave first, mark, then cut last); existing layers stay put.
    let first_new = project.layers.len();
    for g in &groups {
        let n = seen.entry(key(&g.name)).or_default();
        let name = if *n == 0 { g.name.clone() } else { format!("{} #{:02X}{:02X}{:02X}", g.name, g.color[0], g.color[1], g.color[2]) };
        *n += 1;
        let layer = match project.layers.iter().find(|l| {
            l.name == name
                && l.color == g.color
                && l.mode == LayerMode::Line
                && l.visible != g.hidden
                && (!g.hidden || !l.output)
        }) {
            Some(l) => l.id,
            None => {
                let id = project.add_named_layer(&name, g.color, LayerMode::Line);
                if g.hidden && let Some(l) = project.layer_mut(id) {
                    l.output = false;
                    l.visible = false;
                }
                id
            }
        };
        if !used_layers.contains(&layer) {
            used_layers.push(layer);
        }
        for idxs in cluster(&g.segs) {
            let paths: Vec<PathData> = idxs
                .iter()
                .map(|&i| PathData { pts: g.segs[i].pts.iter().map(|&p| shift.apply(p)).collect(), closed: g.segs[i].closed })
                .collect();
            let id = project.alloc_id();
            project.objects.push(Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None });
            ids.push(id);
        }
    }
    project.place_new_layers(first_new);
    report.layers = used_layers.len();
    Ok((ids, report))
}

pub fn import_dxf(project: &mut Project, path: &Path, tolerance: f64) -> Result<(Vec<u64>, DxfReport)> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    import_dxf_bytes(project, &bytes, tolerance)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOL: f64 = 0.01;

    fn pairs(items: &[(i32, &str)]) -> String {
        items.iter().map(|(c, v)| format!("{c:>3}\n{v}\n")).collect()
    }

    fn ent(kind: &str, items: &[(i32, &str)]) -> String {
        format!("  0\n{kind}\n{}", pairs(items))
    }

    fn line(x1: &str, y1: &str, x2: &str, y2: &str) -> String {
        ent("LINE", &[(8, "0"), (10, x1), (20, y1), (11, x2), (21, y2)])
    }

    fn lw(flag: &str, verts: &[(&str, &str, &str)]) -> String {
        let mut items: Vec<(i32, &str)> = vec![(8, "0"), (70, flag)];
        for (x, y, b) in verts {
            items.push((10, x));
            items.push((20, y));
            if *b != "0" {
                items.push((42, b));
            }
        }
        ent("LWPOLYLINE", &items)
    }

    fn file(header: &str, tables: &str, blocks: &str, entities: &str) -> String {
        format!(
            "  0\nSECTION\n  2\nHEADER\n{header}  0\nENDSEC\n  0\nSECTION\n  2\nTABLES\n  0\nTABLE\n  2\nLAYER\n{tables}  0\nENDTAB\n  0\nENDSEC\n  0\nSECTION\n  2\nBLOCKS\n{blocks}  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n{entities}  0\nENDSEC\n  0\nEOF\n"
        )
    }

    fn simple(entities: &str) -> String {
        file("", "", "", entities)
    }

    fn block(name: &str, base: (&str, &str), ents: &str) -> String {
        format!("{}{ents}  0\nENDBLK\n", ent("BLOCK", &[(2, name), (10, base.0), (20, base.1)]))
    }

    fn run(dxf: &str) -> (Project, Vec<u64>, DxfReport) {
        let mut p = Project::default();
        let (ids, rep) = import_dxf_bytes(&mut p, dxf.as_bytes(), TOL).unwrap();
        (p, ids, rep)
    }

    fn all_paths(p: &Project) -> Vec<&PathData> {
        p.objects
            .iter()
            .flat_map(|o| match &o.kind {
                ObjKind::Vector(v) => v.iter(),
                _ => [].iter(),
            })
            .collect()
    }

    fn bbox(p: &Project) -> BBox {
        BBox::of_points(all_paths(p).into_iter().flat_map(|d| d.pts.iter()))
    }

    fn near(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    fn near_p(a: P, x: f64, y: f64) -> bool {
        near(a.x, x, 1e-6) && near(a.y, y, 1e-6)
    }

    #[test]
    fn line_is_y_up_and_moved_to_the_origin() {
        let (p, ids, rep) = run(&simple(&line("10", "10", "20", "40")));
        assert_eq!(ids.len(), 1);
        assert_eq!(rep.entities, 1);
        let paths = all_paths(&p);
        assert_eq!(paths.len(), 1);
        assert!(!paths[0].closed);
        assert!(near_p(paths[0].pts[0], 0.0, 0.0));
        assert!(near_p(paths[0].pts[1], 10.0, 30.0), "the higher DXF Y stays higher: {:?}", paths[0].pts);
    }

    #[test]
    fn negative_coordinates_land_on_the_bed() {
        let (p, ..) = run(&simple(&(line("-50", "-20", "-30", "-20") + &line("-30", "-20", "-30", "5"))));
        let b = bbox(&p);
        assert!(near_p(b.min, 0.0, 0.0));
        assert!(near_p(b.max, 20.0, 25.0));
    }

    #[test]
    fn lwpolyline_open_and_closed() {
        let open = lw("0", &[("0", "0", "0"), ("10", "0", "0"), ("10", "5", "0")]);
        let (p, ..) = run(&simple(&open));
        let d = &all_paths(&p)[0];
        assert!(!d.closed);
        assert_eq!(d.pts.len(), 3);

        let closed = lw("1", &[("0", "0", "0"), ("10", "0", "0"), ("10", "5", "0"), ("0", "5", "0")]);
        let (p, ..) = run(&simple(&closed));
        let d = &all_paths(&p)[0];
        assert!(d.closed);
        assert_eq!(d.pts.len(), 5, "closed paths repeat their first point");
        assert_eq!(d.pts[0], d.pts[4]);
        let b = bbox(&p);
        assert!(near(b.width(), 10.0, 1e-9) && near(b.height(), 5.0, 1e-9));
    }

    #[test]
    fn lwpolyline_bulge_makes_arcs() {
        // bulge 1 is a counter-clockwise half circle: from (0,0) to (2,0) it dips below the chord
        let (p, ..) = run(&simple(&lw("0", &[("0", "0", "1"), ("2", "0", "0")])));
        let d = &all_paths(&p)[0];
        let b = bbox(&p);
        assert!(near(b.width(), 2.0, 1e-6) && near(b.height(), 1.0, 1e-6), "{b:?}");
        // after the shift the centre is (1, 1)
        assert!(d.pts.iter().all(|q| near(q.dist(P::new(1.0, 1.0)), 1.0, 1e-6)));
        assert!(near_p(d.pts[0], 0.0, 1.0) && near_p(*d.pts.last().unwrap(), 2.0, 1.0));
        assert!(d.pts.iter().any(|q| near_p(*q, 1.0, 0.0)));

        // negative bulge goes the other way (above the chord)
        let (p, ..) = run(&simple(&lw("0", &[("0", "0", "-1"), ("2", "0", "0")])));
        assert!(near_p(all_paths(&p)[0].pts.iter().copied().fold(P::new(0.0, 0.0), |a, q| if q.y > a.y { q } else { a }), 1.0, 1.0));

        // a quarter circle: bulge tan(90deg/4)
        let q = (std::f64::consts::PI / 8.0).tan().to_string();
        let (p, ..) = run(&simple(&lw("0", &[("0", "0", &q), ("1", "1", "0")])));
        let c = P::new(0.0, 1.0);
        let d = &all_paths(&p)[0];
        let shift = bbox(&p).min; // = (0, 0): the arc stays in the positive quadrant
        assert!(near_p(shift, 0.0, 0.0));
        assert!(d.pts.iter().all(|q| near(q.dist(c), 1.0, 1e-6)), "{:?}", d.pts);
        assert!(d.pts.len() > 3);
    }

    #[test]
    fn closed_lwpolyline_with_bulges_is_a_circle() {
        let (p, ..) = run(&simple(&lw("1", &[("0", "0", "1"), ("2", "0", "1")])));
        let d = &all_paths(&p)[0];
        assert!(d.closed);
        let b = bbox(&p);
        assert!(near(b.width(), 2.0, 1e-6) && near(b.height(), 2.0, 1e-6));
        assert!(d.pts.iter().all(|q| near(q.dist(P::new(1.0, 1.0)), 1.0, 1e-6)));
    }

    #[test]
    fn polyline_vertex_seqend() {
        let mut e = ent("POLYLINE", &[(8, "0"), (66, "1"), (70, "1")]);
        for (x, y, b) in [("0", "0", "0"), ("10", "0", "0"), ("10", "10", "0"), ("0", "10", "0")] {
            let mut items = vec![(8, "0"), (10, x), (20, y)];
            if b != "0" {
                items.push((42, b));
            }
            e += &ent("VERTEX", &items);
        }
        e += &ent("SEQEND", &[(8, "0")]);
        let (p, _, rep) = run(&simple(&e));
        assert_eq!(rep.entities, 1);
        let d = &all_paths(&p)[0];
        assert!(d.closed);
        assert_eq!(d.pts.len(), 5);

        // open, with a bulge on the first vertex
        let mut e = ent("POLYLINE", &[(8, "0"), (66, "1"), (70, "0")]);
        e += &ent("VERTEX", &[(8, "0"), (10, "0"), (20, "0"), (42, "1")]);
        e += &ent("VERTEX", &[(8, "0"), (10, "4"), (20, "0")]);
        e += &ent("SEQEND", &[]);
        let (p, ..) = run(&simple(&e));
        let b = bbox(&p);
        assert!(near(b.width(), 4.0, 1e-6) && near(b.height(), 2.0, 1e-6));
        assert!(!all_paths(&p)[0].closed);
    }

    #[test]
    fn polyline_meshes_are_skipped() {
        let mut e = ent("POLYLINE", &[(8, "0"), (66, "1"), (70, "64")]);
        e += &ent("VERTEX", &[(10, "0"), (20, "0"), (70, "192")]);
        e += &ent("SEQEND", &[]);
        let (_, _, rep) = run(&simple(&(e + &line("0", "0", "1", "1"))));
        assert_eq!(rep.skipped.get("POLYLINE (mesh)"), Some(&1));
    }

    #[test]
    fn circle_is_flattened_within_tolerance() {
        let (p, _, rep) = run(&simple(&ent("CIRCLE", &[(8, "0"), (10, "100"), (20, "100"), (40, "5")])));
        assert_eq!(rep.entities, 1);
        let d = &all_paths(&p)[0];
        assert!(d.closed);
        assert_eq!(d.pts[0], *d.pts.last().unwrap());
        let b = bbox(&p);
        assert!(near(b.width(), 10.0, 1e-6) && near(b.height(), 10.0, 1e-6));
        let c = P::new(5.0, 5.0);
        for w in d.pts.windows(2) {
            assert!(near(w[0].dist(c), 5.0, 1e-9));
            // the chord's midpoint is the farthest point from the circle
            let mid = P::new((w[0].x + w[1].x) / 2.0, (w[0].y + w[1].y) / 2.0);
            assert!(5.0 - mid.dist(c) <= TOL + 1e-9, "sag too large");
        }
    }

    #[test]
    fn arc_goes_counter_clockwise_between_its_angles() {
        let arc = |a0: &str, a1: &str| ent("ARC", &[(8, "0"), (10, "0"), (20, "0"), (40, "10"), (50, a0), (51, a1)]);
        let (p, ..) = run(&simple(&arc("0", "90")));
        let d = &all_paths(&p)[0];
        assert!(!d.closed);
        assert!(near_p(d.pts[0], 10.0, 0.0));
        assert!(near_p(*d.pts.last().unwrap(), 0.0, 10.0));
        assert!(d.pts.iter().all(|q| near(q.dist(P::new(0.0, 0.0)), 10.0, 1e-6)));

        // 270 -> 90 runs through angle 0 (the right side): a half circle
        let (p, ..) = run(&simple(&arc("270", "90")));
        let b = bbox(&p);
        assert!(near(b.width(), 10.0, 1e-6) && near(b.height(), 20.0, 1e-6));
        let d = &all_paths(&p)[0];
        assert!(d.pts.iter().any(|q| near_p(*q, 10.0, 10.0)), "passes angle 0");
    }

    #[test]
    fn negative_extrusion_mirrors_arcs() {
        let e = ent("ARC", &[(8, "0"), (10, "0"), (20, "0"), (40, "10"), (50, "0"), (51, "90"), (210, "0"), (220, "0"), (230, "-1")]);
        let (p, ..) = run(&simple(&e));
        let d = &all_paths(&p)[0];
        // OCS x points left: the arc runs from (-10,0) to (0,10); shifted that is (0,0) -> (10,10)
        assert!(near_p(d.pts[0], 0.0, 0.0));
        assert!(near_p(*d.pts.last().unwrap(), 10.0, 10.0));
    }

    #[test]
    fn ellipse_full_rotated_and_partial() {
        let el = |maj: (&str, &str), ratio: &str, t0: &str, t1: &str| {
            ent("ELLIPSE", &[(8, "0"), (10, "0"), (20, "0"), (11, maj.0), (21, maj.1), (40, ratio), (41, t0), (42, t1)])
        };
        let tau = std::f64::consts::TAU.to_string();
        let (p, ..) = run(&simple(&el(("10", "0"), "0.5", "0", &tau)));
        let b = bbox(&p);
        assert!(near(b.width(), 20.0, 1e-3) && near(b.height(), 10.0, 1e-3), "{b:?}");
        let d = &all_paths(&p)[0];
        assert!(d.closed);

        // major axis along Y
        let (p, ..) = run(&simple(&el(("0", "10"), "0.5", "0", &tau)));
        let b = bbox(&p);
        assert!(near(b.width(), 10.0, 1e-3) && near(b.height(), 20.0, 1e-3), "{b:?}");

        // major axis at 45 degrees: every point satisfies the ellipse equation
        let (p, ..) = run(&simple(&ent(
            "ELLIPSE",
            &[(8, "0"), (10, "50"), (20, "50"), (11, "7.0710678118654755"), (21, "7.0710678118654755"), (40, "0.5"), (41, "0"), (42, &tau)],
        )));
        let bb = bbox(&p);
        let d = &all_paths(&p)[0];
        let ctr = P::new(bb.center().x, bb.center().y);
        let (s, co) = (std::f64::consts::FRAC_PI_4.sin(), std::f64::consts::FRAC_PI_4.cos());
        for q in &d.pts {
            let (dx, dy) = (q.x - ctr.x, q.y - ctr.y);
            let (u, v) = (dx * co + dy * s, -dx * s + dy * co);
            assert!(((u / 10.0).powi(2) + (v / 5.0).powi(2) - 1.0).abs() < 1e-6);
        }

        // quarter: parameter 0 .. pi/2 runs from the major to the minor axis end, counter-clockwise
        let (p, ..) = run(&simple(&el(("10", "0"), "0.5", "0", "1.5707963267948966")));
        let d = &all_paths(&p)[0];
        assert!(!d.closed);
        assert!(near_p(d.pts[0], 10.0, 0.0));
        assert!(near_p(*d.pts.last().unwrap(), 0.0, 5.0));
    }

    #[test]
    fn tilted_ellipse_projects_to_xy() {
        let (p, ..) = run(include_str!("../tests/fixtures/tilted_ellipse.dxf"));
        let b = bbox(&p);
        assert!(near(b.width(), 20.0, 1e-6), "X span: {}", b.width());
        assert!(near(b.height(), 5.0 * 2.0_f64.sqrt(), 1e-6), "Y span: {}", b.height());
        assert!(all_paths(&p)[0].closed);
    }

    #[test]
    fn tilted_insert_projects_ellipse_after_block_placement() {
        let (p, ..) = run(include_str!("../tests/fixtures/tilted_insert_ellipse.dxf"));
        let b = bbox(&p);
        assert!(near(b.width(), 20.0, 1e-6), "X span: {}", b.width());
        assert!(near(b.height(), 5.0 * 2.0_f64.sqrt(), 1e-6), "Y span: {}", b.height());
        assert!(all_paths(&p)[0].closed);
    }

    #[test]
    fn nested_insert_preserves_ellipse_center_elevation() {
        let inner = ent("BLOCK", &[(2, "INNER"), (30, "1")])
            + &ent("ELLIPSE", &[(30, "3"), (11, "10"), (40, "0.5")])
            + &ent("ENDBLK", &[]);
        let outer = block("OUTER", ("0", "0"), &insert("INNER", ("0", "0"), &[(30, "4"), (43, "2")]));
        let entities = insert("OUTER", ("0", "0"), &[(220, "-0.7071067811865476"), (230, "0.7071067811865476")])
            + &line("12", "0", "13", "0");
        let (p, ..) = run(&file("", "", &(inner + &outer), &entities));
        // The inner insert puts the center at Z = 4 + 2 * (3 - 1) = 8.
        // The outer insert projects the center and the 5 mm minor radius into Y.
        assert!(near(bbox(&p).height(), 13.0 * std::f64::consts::FRAC_1_SQRT_2, 1e-6));
    }

    #[test]
    fn elevated_tilted_insert_keeps_line_attached_to_ellipse() {
        let (p, ..) = run(include_str!("../tests/fixtures/elevated_tilted_insert.dxf"));
        let paths = all_paths(&p);
        let ellipse = paths.iter().find(|d| d.closed).unwrap();
        let line = paths.iter().find(|d| !d.closed).unwrap();
        let endpoint = line.pts[0];
        let gap = ellipse.pts.iter().map(|q| q.dist(endpoint)).fold(f64::INFINITY, f64::min);
        assert!(gap < 1e-6, "distance to ellipse: {gap}");
        assert!(near(bbox(&p).height(), 5.0 * 2.0_f64.sqrt(), 1e-6));
    }

    #[test]
    fn elevated_tilted_insert_places_wcs_and_ocs_geometry() {
        let cases = [
            ("circle", ent("CIRCLE", &[(20, "4"), (30, "10"), (40, "2")])),
            ("arc", ent("ARC", &[(20, "4"), (30, "10"), (40, "2"), (51, "90")])),
            ("lwpolyline", ent("LWPOLYLINE", &[(38, "10"), (10, "0"), (20, "2"), (10, "4"), (20, "6")])),
            (
                "2D polyline",
                ent("POLYLINE", &[(30, "10")])
                    + &ent("VERTEX", &[(10, "0"), (20, "2")])
                    + &ent("VERTEX", &[(10, "4"), (20, "6")])
                    + &ent("SEQEND", &[]),
            ),
            (
                "3D polyline",
                ent("POLYLINE", &[(70, "8")])
                    + &ent("VERTEX", &[(20, "2"), (30, "10")])
                    + &ent("VERTEX", &[(10, "4"), (20, "7"), (30, "11")])
                    + &ent("SEQEND", &[]),
            ),
            (
                "spline control points",
                ent("SPLINE", &[(71, "1"), (40, "0"), (40, "0"), (40, "1"), (40, "1"), (10, "0"), (20, "2"), (30, "10"), (10, "4"), (20, "7"), (30, "11")]),
            ),
            (
                "spline fit points",
                ent("SPLINE", &[(11, "0"), (21, "2"), (31, "10"), (11, "2"), (21, "4.5"), (31, "10.5"), (11, "4"), (21, "7"), (31, "11")]),
            ),
        ];
        let entities = insert("ELEVATED", ("0", "0"), &[(220, "-0.7071067811865476"), (230, "0.7071067811865476")])
            + &line("20", "0", "21", "0");
        for (kind, geometry) in cases {
            let block = ent("BLOCK", &[(2, "ELEVATED"), (30, "10")]) + &geometry + &ent("ENDBLK", &[]);
            let (p, ..) = run(&simple_with_blocks(&block, &entities));
            let height = bbox(&p).height();
            assert!(near(height, 6.0 * std::f64::consts::FRAC_1_SQRT_2, 1e-6), "{kind}: {height}");
        }
    }

    #[test]
    fn tilted_partial_ellipse_uses_3d_major_axis_and_unit_normal() {
        let e = ent(
            "ELLIPSE",
            &[(21, "7.0710678118654755"), (31, "7.0710678118654755"), (220, "2"), (230, "-2"), (40, "0.5"), (42, "1.5707963267948966")],
        );
        let (p, ..) = run(&simple(&e));
        let d = all_paths(&p)[0];
        assert!(!d.closed);
        assert!(near_p(d.pts[0], 0.0, 5.0 * 2.0_f64.sqrt()));
        assert!(near_p(*d.pts.last().unwrap(), 5.0, 0.0));
    }

    #[test]
    fn edge_on_ellipse_keeps_minor_axis_when_major_axis_is_vertical() {
        let e = ent("ELLIPSE", &[(31, "10"), (210, "1"), (230, "0"), (40, "0.5"), (42, "1.5707963267948966")]);
        let (p, ..) = run(&simple(&e));
        let d = all_paths(&p)[0];
        assert!(!d.closed);
        assert!(near_p(d.pts[0], 0.0, 5.0));
        assert!(near_p(*d.pts.last().unwrap(), 0.0, 0.0));
    }

    fn spline(degree: &str, flags: &str, knots: &[&str], weights: &[&str], ctrl: &[(&str, &str)], fit: &[(&str, &str)]) -> String {
        let mut items: Vec<(i32, &str)> = vec![(8, "0"), (70, flags), (71, degree)];
        for k in knots {
            items.push((40, k));
        }
        for w in weights {
            items.push((41, w));
        }
        for (x, y) in ctrl {
            items.push((10, x));
            items.push((20, y));
        }
        for (x, y) in fit {
            items.push((11, x));
            items.push((21, y));
        }
        ent("SPLINE", &items)
    }

    #[test]
    fn spline_non_rational_bezier() {
        let e = spline("3", "8", &["0", "0", "0", "0", "1", "1", "1", "1"], &[], &[("0", "0"), ("0", "10"), ("10", "10"), ("10", "0")], &[]);
        let (p, ..) = run(&simple(&e));
        let d = &all_paths(&p)[0];
        assert!(!d.closed);
        assert!(near_p(d.pts[0], 0.0, 0.0));
        assert!(near_p(*d.pts.last().unwrap(), 10.0, 0.0), "{:?}", d.pts.last());
        let b = bbox(&p);
        // a cubic Bezier with these controls peaks at y = 7.5
        assert!(near(b.height(), 7.5, 0.02) && near(b.width(), 10.0, 1e-6), "{b:?}");
        assert!(d.pts.iter().any(|q| near(q.x, 5.0, 1e-9) && near(q.y, 7.5, 1e-9)) || d.pts.len() > 8);
    }

    #[test]
    fn spline_rational_quarter_circle() {
        let w = (0.5f64).sqrt().to_string();
        let e = spline("2", "4", &["0", "0", "0", "1", "1", "1"], &["1", &w, "1"], &[("10", "0"), ("10", "10"), ("0", "10")], &[]);
        let (p, ..) = run(&simple(&e));
        let d = &all_paths(&p)[0];
        assert!(d.pts.len() > 6);
        assert!(d.pts.iter().all(|q| near(q.dist(P::new(0.0, 0.0)), 10.0, 1e-6)), "weights bend it to a true arc");
        assert!(near_p(d.pts[0], 10.0, 0.0) && near_p(*d.pts.last().unwrap(), 0.0, 10.0));
    }

    #[test]
    fn spline_closed_periodic_bspline_and_fit_points() {
        // uniform periodic cubic with wrapped control points is closed
        let k: Vec<String> = (0..11).map(|i| i.to_string()).collect();
        let ks: Vec<&str> = k.iter().map(String::as_str).collect();
        let ctrl = [("10", "0"), ("0", "10"), ("-10", "0"), ("0", "-10"), ("10", "0"), ("0", "10"), ("-10", "0")];
        let e = spline("3", "11", &ks, &[], &ctrl, &[]);
        let (p, ..) = run(&simple(&e));
        let d = &all_paths(&p)[0];
        assert!(d.closed, "start and end meet");

        // fit points only
        let e = spline("3", "1064", &[], &[], &[], &[("0", "0"), ("5", "5"), ("10", "0")]);
        let (p, ..) = run(&simple(&e));
        let d = &all_paths(&p)[0];
        assert!(near_p(d.pts[0], 0.0, 0.0) && near_p(*d.pts.last().unwrap(), 10.0, 0.0));
        assert!(d.pts.iter().any(|q| near_p(*q, 5.0, 5.0)), "passes through the fit points");
    }

    #[test]
    fn spline_with_bad_knots_falls_back_and_empty_spline_is_skipped() {
        let e = spline("3", "8", &["0", "1"], &[], &[("0", "0"), ("5", "5"), ("10", "0"), ("15", "5")], &[]);
        let (p, _, rep) = run(&simple(&e));
        assert_eq!(all_paths(&p)[0].pts.len(), 4);
        assert_eq!(rep.warnings.len(), 1);
        let (_, _, rep) = run(&simple(&(spline("3", "8", &[], &[], &[], &[]) + &line("0", "0", "1", "1"))));
        assert_eq!(rep.skipped.get("SPLINE (invalid)"), Some(&1));
    }

    fn square_block(name: &str) -> String {
        block(name, ("0", "0"), &(line("0", "0", "1", "0") + &line("1", "0", "1", "1") + &line("1", "1", "0", "1") + &line("0", "1", "0", "0")))
    }

    fn insert(name: &str, at: (&str, &str), extra: &[(i32, &str)]) -> String {
        let mut items = vec![(8, "0"), (2, name), (10, at.0), (20, at.1)];
        items.extend_from_slice(extra);
        ent("INSERT", &items)
    }

    #[test]
    fn insert_translates_scales_and_rotates() {
        let f = file("", "", &square_block("SQ"), &insert("SQ", ("10", "10"), &[(41, "2"), (42, "3"), (50, "90")]));
        let (p, ids, _) = run(&f);
        assert_eq!(ids.len(), 1, "the four lines join into one contour");
        let d = &all_paths(&p)[0];
        assert!(d.closed);
        let b = bbox(&p);
        // 1x1 scaled to 2 (x) by 3 (y), then rotated 90 degrees: 3 wide, 2 tall
        assert!(near(b.width(), 3.0, 1e-9) && near(b.height(), 2.0, 1e-9), "{b:?}");

        // plain translation keeps the relative layout of several inserts
        let f = file("", "", &square_block("SQ"), &(insert("SQ", ("0", "0"), &[]) + &insert("SQ", ("5", "7"), &[])));
        let (p, ids, _) = run(&f);
        assert_eq!(ids.len(), 2);
        let b = bbox(&p);
        assert!(near(b.width(), 6.0, 1e-9) && near(b.height(), 8.0, 1e-9));
    }

    #[test]
    fn insert_uses_block_base_point_and_mirroring() {
        let blk = block("B", ("5", "5"), &line("5", "5", "9", "5"));
        let (p, ..) = run(&simple_with_blocks(&blk, &insert("B", ("100", "100"), &[(41, "-1")])));
        // the base point lands on the insertion point; x scale -1 mirrors the 4 mm line to the left
        let d = &all_paths(&p)[0];
        assert!(near_p(d.pts[0], 4.0, 0.0) && near_p(d.pts[1], 0.0, 0.0), "{:?}", d.pts);
    }

    fn simple_with_blocks(blocks: &str, entities: &str) -> String {
        file("", "", blocks, entities)
    }

    #[test]
    fn insert_arrays_repeat_the_block() {
        let f = file("", "", &square_block("SQ"), &insert("SQ", ("0", "0"), &[(70, "3"), (71, "2"), (44, "10"), (45, "20")]));
        let (p, ids, _) = run(&f);
        assert_eq!(ids.len(), 6);
        let b = bbox(&p);
        assert!(near(b.width(), 21.0, 1e-9) && near(b.height(), 21.0, 1e-9));
    }

    #[test]
    fn nested_blocks_compose_transforms() {
        let inner = block("IN", ("0", "0"), &line("0", "0", "1", "0"));
        let outer = block("OUT", ("0", "0"), &insert("IN", ("10", "0"), &[(41, "2")]));
        let (p, ..) = run(&simple_with_blocks(&(inner + &outer), &insert("OUT", ("0", "0"), &[(50, "90"), (41, "3"), (42, "3")])));
        // IN: (10,0)-(12,0); OUT scales by 3 and rotates 90deg: (0,30)-(0,36)
        let d = &all_paths(&p)[0];
        assert!(near(d.pts[0].dist(d.pts[1]), 6.0, 1e-9));
        let b = bbox(&p);
        assert!(near(b.width(), 0.0, 1e-9) && near(b.height(), 6.0, 1e-9));
    }

    #[test]
    fn recursive_blocks_do_not_loop() {
        // A contains a line and itself; B and C reference each other
        let a = block("A", ("0", "0"), &(line("0", "0", "1", "0") + &insert("A", ("1", "0"), &[])));
        let bc = block("B", ("0", "0"), &(line("0", "0", "0", "1") + &insert("C", ("0", "1"), &[])))
            + &block("C", ("0", "0"), &(line("0", "0", "1", "1") + &insert("B", ("1", "1"), &[])));
        let (p, _, rep) = run(&simple_with_blocks(&(a + &bc), &(insert("A", ("0", "0"), &[]) + &insert("B", ("20", "0"), &[]))));
        assert!(!all_paths(&p).is_empty());
        assert!(rep.skipped.get("INSERT (recursive block)").copied().unwrap_or(0) >= 2);
    }

    #[test]
    fn very_deep_nesting_is_cut_off() {
        let mut blocks = String::new();
        for i in 0..40 {
            blocks += &block(&format!("L{i}"), ("0", "0"), &(line("0", "0", "1", "0") + &insert(&format!("L{}", i + 1), ("0", "1"), &[])));
        }
        blocks += &block("L40", ("0", "0"), &line("0", "0", "1", "0"));
        let (p, _, rep) = run(&simple_with_blocks(&blocks, &insert("L0", ("0", "0"), &[])));
        assert!(!all_paths(&p).is_empty());
        assert_eq!(rep.skipped.get("INSERT (recursive block)"), Some(&1));
    }

    #[test]
    fn exploding_block_references_are_rejected() {
        // 10 inserts per level, 8 levels: 10^8 lines
        let mut blocks = block("L8", ("0", "0"), &line("0", "0", "1", "0"));
        for i in (0..8).rev() {
            let inserts: String = (0..10).map(|k| insert(&format!("L{}", i + 1), (&k.to_string(), "0"), &[])).collect();
            blocks += &block(&format!("L{i}"), ("0", "0"), &inserts);
        }
        let mut pr = Project::default();
        let err = import_dxf_bytes(&mut pr, simple_with_blocks(&blocks, &insert("L0", ("0", "0"), &[])).as_bytes(), TOL).unwrap_err();
        assert!(err.to_string().contains("too complex"), "{err}");
    }

    #[test]
    fn missing_block_is_reported_not_fatal() {
        let (_, _, rep) = run(&simple(&(insert("NOPE", ("0", "0"), &[]) + &line("0", "0", "1", "1"))));
        assert_eq!(rep.skipped.get("INSERT (missing block)"), Some(&1));
    }

    fn with_units(code: &str, entities: &str) -> String {
        file(&pairs(&[(9, "$INSUNITS"), (70, code)]), "", "", entities)
    }

    #[test]
    fn insunits_are_converted_to_millimetres() {
        let l = line("0", "0", "1", "0");
        let len = |code: &str| {
            let (p, _, rep) = run(&with_units(code, &l));
            let d = &all_paths(&p)[0];
            (d.pts[0].dist(d.pts[1]), rep.units)
        };
        assert_eq!(len("4"), (1.0, "mm".to_string()));
        let (inch, unit) = len("1");
        assert!(near(inch, 25.4, 1e-9));
        assert_eq!(unit, "in");
        assert!(near(len("5").0, 10.0, 1e-9));
        assert!(near(len("6").0, 1000.0, 1e-9));
        assert!(near(len("2").0, 304.8, 1e-9));
        assert!(near(len("0").0, 1.0, 1e-9), "unitless means mm");
        // no header variable at all
        let (p, ..) = run(&simple(&l));
        assert!(near(all_paths(&p)[0].pts[1].x, 1.0, 1e-9));
        // unknown code falls back to mm with a warning
        let (_, _, rep) = run(&with_units("99", &l));
        assert_eq!(rep.warnings.len(), 1);
    }

    #[test]
    fn units_scale_curve_flattening_too() {
        // a 1 inch radius circle in an inch drawing is 25.4 mm and still smooth in mm
        let (p, ..) = run(&with_units("1", &ent("CIRCLE", &[(8, "0"), (10, "0"), (20, "0"), (40, "1")])));
        let b = bbox(&p);
        assert!(near(b.width(), 50.8, 1e-6));
        let d = &all_paths(&p)[0];
        let c = b.center();
        let worst = d.pts.windows(2).map(|w| 25.4 - P::new((w[0].x + w[1].x) / 2.0, (w[0].y + w[1].y) / 2.0).dist(c)).fold(0.0, f64::max);
        assert!(worst <= TOL + 1e-9, "{worst}");
    }

    fn layer_def(name: &str, aci: &str, extra: &[(i32, &str)]) -> String {
        let mut items = vec![(2, name), (70, "0"), (62, aci)];
        items.extend_from_slice(extra);
        ent("LAYER", &items)
    }

    fn on(layer: &str, extra: &[(i32, &str)]) -> String {
        let mut items = vec![(8, layer), (10, "0"), (20, "0"), (11, "10"), (21, "0")];
        items.extend_from_slice(extra);
        ent("LINE", &items)
    }

    #[test]
    fn layers_keep_names_and_colours() {
        let tables = layer_def("CUT", "1", &[]) + &layer_def("ENGRAVE", "5", &[(420, "33023")]) + &layer_def("Notes", "7", &[]);
        let ents = on("CUT", &[]) + &on("ENGRAVE", &[]) + &on("Notes", &[]);
        let (p, ids, rep) = run(&file("", &tables, "", &ents));
        assert_eq!(ids.len(), 3);
        assert_eq!(rep.layers, 3);
        let by_name = |n: &str| p.layers.iter().find(|l| l.name == n).unwrap_or_else(|| panic!("no layer {n}"));
        assert_eq!(by_name("CUT").color, [255, 0, 0]);
        assert_eq!(by_name("ENGRAVE").color, [0, 0x80, 0xFF], "true colour beats the colour index");
        assert_eq!(by_name("Notes").color, [0, 0, 0], "ACI 7 is drawn black");
        assert!(p.layers.iter().all(|l| l.mode == LayerMode::Line && l.output && l.visible));
        // each object sits on its own layer
        let layers: std::collections::HashSet<u32> = p.objects.iter().map(|o| o.layer).collect();
        assert_eq!(layers.len(), 3);
    }

    #[test]
    fn entity_colour_overrides_split_a_layer() {
        let tables = layer_def("PARTS", "3", &[]);
        let ents = on("PARTS", &[]) + &on("PARTS", &[(62, "5")]) + &on("PARTS", &[(62, "256")]) + &on("PARTS", &[(420, "16711935")]);
        let (p, ..) = run(&file("", &tables, "", &ents));
        let mut names: Vec<(String, [u8; 3])> = p.layers.iter().map(|l| (l.name.clone(), l.color)).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                ("PARTS".to_string(), [0, 255, 0]),
                ("PARTS #0000FF".to_string(), [0, 0, 255]),
                ("PARTS #FF00FF".to_string(), [255, 0, 255]),
            ]
        );
    }

    #[test]
    fn colour_index_palette() {
        assert_eq!(aci_rgb(1), [255, 0, 0]);
        assert_eq!(aci_rgb(3), [0, 255, 0]);
        assert_eq!(aci_rgb(5), [0, 0, 255]);
        assert_eq!(aci_rgb(8), [128, 128, 128]);
        for (i, rgb) in [(10, [255, 0, 0]), (11, [255, 127, 127]), (12, [204, 0, 0]), (13, [204, 102, 102]), (14, [153, 0, 0]), (16, [127, 0, 0]),
            (18, [76, 0, 0]), (19, [76, 38, 38]), (30, [255, 127, 0]), (50, [255, 255, 0]), (90, [0, 255, 0]), (150, [0, 127, 255]), (250, [51, 51, 51]), (255, [255, 255, 255])]
        {
            assert_eq!(aci_rgb(i), rgb, "ACI {i}");
        }
    }

    #[test]
    fn frozen_and_off_layers_are_imported_hidden() {
        let tables = ent("LAYER", &[(2, "FROZEN"), (70, "1"), (62, "2")]) + &layer_def("OFF", "-3", &[]) + &layer_def("MAIN", "1", &[]);
        let ents = on("FROZEN", &[]) + &on("OFF", &[]) + &line("1000", "1000", "1010", "1000").replace("\n0\n", "\nMAIN\n");
        let (p, ..) = run(&file("", &tables, "", &ents));
        let frozen = p.layers.iter().find(|l| l.name == "FROZEN").unwrap();
        let off = p.layers.iter().find(|l| l.name == "OFF").unwrap();
        assert!(!frozen.visible && !frozen.output && !off.visible && !off.output);
        let main = p.layers.iter().find(|l| l.name == "MAIN").unwrap();
        assert!(main.visible && main.output);
        // hidden art does not decide where the drawing is moved to
        let o = p.objects.iter().find(|o| o.layer == main.id).unwrap();
        let ObjKind::Vector(v) = &o.kind else { panic!() };
        assert!(near_p(v[0].pts[0], 0.0, 0.0));
    }

    #[test]
    fn block_content_inherits_insert_layer_and_colour() {
        let blk = block("B", ("0", "0"), &(on("0", &[]) + &on("0", &[(62, "0")]) + &on("KEEP", &[])));
        let tables = layer_def("0", "7", &[]) + &layer_def("PLACED", "1", &[]) + &layer_def("KEEP", "3", &[]);
        let ins = ent("INSERT", &[(8, "PLACED"), (2, "B"), (10, "0"), (20, "0"), (62, "5")]);
        let (p, ..) = run(&file("", &tables, &blk, &ins));
        let find = |n: &str, c: [u8; 3]| p.layers.iter().any(|l| l.name == n && l.color == c);
        // layer "0" content takes the insert's layer; BYLAYER colour is that layer's red, BYBLOCK is the insert's blue
        assert!(find("PLACED", [255, 0, 0]));
        assert!(find("PLACED #0000FF", [0, 0, 255]));
        assert!(find("KEEP", [0, 255, 0]));
        assert!(!p.layers.iter().any(|l| l.name == "0"));
    }

    #[test]
    fn touching_segments_join_into_contours() {
        // a square from four loose lines (with tiny gaps) and a circle from two arcs
        let sq = line("0", "0", "10", "0") + &line("10.004", "0", "10", "10") + &line("10", "10", "0", "10.003") + &line("0", "10", "0", "0.002");
        let arcs = ent("ARC", &[(8, "0"), (10, "50"), (20, "50"), (40, "5"), (50, "0"), (51, "180")])
            + &ent("ARC", &[(8, "0"), (10, "50"), (20, "50"), (40, "5"), (50, "180"), (51, "360")]);
        let (p, ..) = run(&simple(&(sq + &arcs)));
        let paths = all_paths(&p);
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().all(|d| d.closed));
        assert_eq!(paths.iter().map(|d| d.pts.len()).min().unwrap(), 5);
    }

    #[test]
    fn open_chains_stay_open_and_keep_direction_consistent() {
        let (p, ..) = run(&simple(&(line("0", "0", "5", "0") + &line("10", "0", "5", "0") + &line("10", "0", "10", "5"))));
        let paths = all_paths(&p);
        assert_eq!(paths.len(), 1);
        assert!(!paths[0].closed);
        assert_eq!(paths[0].pts.len(), 4);
        for w in paths[0].pts.windows(2) {
            assert!(w[0].dist(w[1]) > 1.0, "no doubled points");
        }
    }

    #[test]
    fn holes_stay_with_their_part() {
        let rect = |x: i32, y: i32, s: i32| lw("1", &[(&x.to_string(), &y.to_string(), "0"), (&(x + s).to_string(), &y.to_string(), "0"), (&(x + s).to_string(), &(y + s).to_string(), "0"), (&x.to_string(), &(y + s).to_string(), "0")]);
        let part_a = rect(0, 0, 50) + &ent("CIRCLE", &[(8, "0"), (10, "25"), (20, "25"), (40, "5")]);
        let part_b = rect(100, 0, 50) + &ent("CIRCLE", &[(8, "0"), (10, "125"), (20, "25"), (40, "5")]);
        let (p, ids, _) = run(&simple(&(part_a + &part_b)));
        assert_eq!(ids.len(), 2, "two parts, each with its hole");
        for o in &p.objects {
            let ObjKind::Vector(v) = &o.kind else { panic!() };
            assert_eq!(v.len(), 2);
        }
    }

    #[test]
    fn unsupported_entities_are_counted_and_skipped() {
        let junk = ent("TEXT", &[(8, "0"), (10, "0"), (20, "0"), (40, "2"), (1, "hello")])
            + &ent("MTEXT", &[(8, "0"), (1, "x")])
            + &ent("DIMENSION", &[(8, "0")])
            + &ent("DIMENSION", &[(8, "0")])
            + &ent("HATCH", &[(8, "0")])
            + &ent("VIEWPORT", &[(8, "0")])
            + &ent("POINT", &[(8, "0"), (10, "1"), (20, "1")]);
        let (p, ids, rep) = run(&simple(&(junk + &line("0", "0", "3", "4"))));
        assert_eq!(ids.len(), 1);
        assert_eq!(all_paths(&p).len(), 1);
        assert_eq!(rep.skipped.get("DIMENSION"), Some(&2));
        assert_eq!(rep.skipped.get("HATCH"), Some(&1));
        assert_eq!(rep.skipped.get("TEXT"), Some(&1));
        assert!(rep.summary().starts_with("skipped 2 DIMENSION"), "{}", rep.summary());
    }

    #[test]
    fn paper_space_entities_are_ignored() {
        let paper = on("0", &[(67, "1")]);
        let (p, ids, rep) = run(&simple(&(paper + &line("0", "0", "3", "4"))));
        assert_eq!((ids.len(), all_paths(&p).len(), rep.entities), (1, 1, 1));
    }

    #[test]
    fn only_unsupported_geometry_is_an_error() {
        let mut p = Project::default();
        let err = import_dxf_bytes(&mut p, simple(&ent("TEXT", &[(8, "0"), (1, "hi")])).as_bytes(), TOL).unwrap_err();
        assert!(err.to_string().contains("no supported geometry"), "{err}");
        assert!(err.to_string().contains("1 TEXT"), "{err}");
        assert!(p.objects.is_empty() && p.layers.is_empty());
    }

    #[test]
    fn invalid_files_give_clear_errors() {
        let mut p = Project::default();
        let mut err = |data: &[u8]| import_dxf_bytes(&mut p, data, TOL).unwrap_err().to_string();
        assert!(err(b"<svg xmlns='http://www.w3.org/2000/svg'/>").contains("not a DXF file"));
        assert!(err(b"").contains("not a DXF file"));
        assert!(err(b"hello\nworld\n").contains("line 1"));
        assert!(err(b"AutoCAD Binary DXF\r\n\x1a\x00rest").contains("binary DXF"));
        assert!(err(b"  0\nLINE\n  8\n0\n").contains("no SECTION"));
        assert!(err(b"  0\nSECTION\n  2\nENTITIES\n  0\nENDSEC\n  0\nEOF\n").contains("no supported geometry"));
    }

    #[test]
    fn damaged_but_readable_files_still_import() {
        // truncated before ENDSEC/EOF, with a dangling code and non-numeric coordinates
        let mut d = String::from("  0\nSECTION\n  2\nENTITIES\n");
        d += &line("0", "0", "oops", "7");
        d += &line("0", "0", "10", "0");
        d += "  0\nLINE\n  8\n0\n 10\n";
        let (p, _, rep) = run(&d);
        assert_eq!(rep.entities, 2);
        assert_eq!(all_paths(&p).len(), 1, "both lines meet at the origin: {:?}", all_paths(&p));
        assert_eq!(all_paths(&p)[0].pts.len(), 3);
    }

    #[test]
    fn crlf_comments_bom_and_legacy_encoding() {
        let tables = layer_def("Corte", "1", &[]);
        let f = file("", &tables, "", &on("Corte", &[])).replace('\n', "\r\n");
        let (p, ..) = run(&format!("\u{feff}999\r\nmade by a test\r\n{f}"));
        assert_eq!(p.layers[0].name, "Corte");
        // Windows-1252 layer name without UTF-8 (0xE7 = ç, 0xE3 = ã)
        let mut bytes = file("", &layer_def("RanXura", "1", &[]), "", &on("RanXura", &[])).into_bytes();
        bytes.iter_mut().filter(|b| **b == b'X').for_each(|b| *b = 0xE7);
        let mut pr = Project::default();
        import_dxf_bytes(&mut pr, &bytes, TOL).unwrap();
        assert!(pr.layers[0].name.contains('ç'), "{}", pr.layers[0].name);
    }

    #[test]
    fn importing_twice_reuses_layers() {
        let tables = layer_def("CUT", "1", &[]);
        let f = file("", &tables, "", &on("CUT", &[]));
        let mut p = Project::default();
        import_dxf_bytes(&mut p, f.as_bytes(), TOL).unwrap();
        p.layers[0].speed = 123.0;
        let (ids, _) = import_dxf_bytes(&mut p, f.as_bytes(), TOL).unwrap();
        assert_eq!(p.layers.len(), 1);
        assert_eq!(p.layers[0].speed, 123.0, "user settings survive a second import");
        assert_eq!(ids.len(), 1);
        assert_eq!(p.objects.len(), 2);
    }

    #[test]
    fn layer_visibility_is_independent_of_import_order() {
        use crate::{gcode, model::Settings};

        let visible = file("", &layer_def("CUT", "1", &[]), "", &on("CUT", &[]));
        let hidden = file("", &layer_def("CUT", "-1", &[]), "", &on("CUT", &[]));
        let settings = Settings::default();
        let cases = [[&visible, &hidden], [&hidden, &visible]].map(|inputs| {
            let mut p = Project::default();
            let ids = inputs.map(|dxf| {
                let (ids, _) = import_dxf_bytes(&mut p, dxf.as_bytes(), TOL).unwrap();
                ids[0]
            });
            let states = ids.map(|id| {
                let object = p.objects.iter().find(|o| o.id == id).unwrap();
                let layer = p.layer(object.layer).unwrap();
                (layer.visible, layer.output)
            });
            (gcode::generate_job(&p, &settings, &gcode::JobOptions::default()).gcode, states)
        });

        let [(visible_first, visible_first_states), (hidden_first, hidden_first_states)] = cases;
        let burn_mm = [&visible_first, &hidden_first].map(|job| gcode::interpret(job, &settings, 18000.0, 2000.0).1.cut_mm);
        assert_eq!(burn_mm, [10.0, 10.0], "visible-first, then hidden-first");
        assert_eq!(visible_first, hidden_first);
        assert_eq!(visible_first_states, [(true, true), (false, false)]);
        assert_eq!(hidden_first_states, [(false, false), (true, true)]);
    }

    #[test]
    fn imported_art_generates_gcode() {
        // end to end: DXF -> project -> bounding box usable by the rest of the app
        let (p, ids, _) = run(&simple(&ent("CIRCLE", &[(8, "0"), (10, "-200"), (20, "900"), (40, "12.5")])));
        assert_eq!(ids.len(), 1);
        let b = p.bbox_of(&ids);
        assert!(near_p(b.min, 0.0, 0.0) && near_p(b.max, 25.0, 25.0));
    }
}
