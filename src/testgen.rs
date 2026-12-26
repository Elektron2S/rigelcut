//! Material test generator: a grid of cells where columns vary power and rows
//! vary speed (or passes / line interval). Each cell is its own layer, so the
//! normal job pipeline, preview and G-code export just work. Labels are
//! engraved text and an optional border cuts the test piece free.
//!
//! The Image test puts a grayscale picture (the Leaning Tower of Pisa) in each
//! cell, the Fill (letters & logo) test puts "AaBbCc" at three sizes and the
//! RigelCut logo in each cell, so detail and tones can be judged per setting.

use anyhow::{bail, Result};
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use crate::geom::{Affine, P};
use crate::import;
use crate::model::{Dither, Layer, LayerMode, ObjKind, Object, PathData, Project, RasterImage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestKind {
    /// Filled squares (vector engraving).
    Engrave,
    /// Square outlines at low power (scoring / marking).
    Score,
    /// Square outlines meant to cut through.
    Cut,
    /// Grayscale picture (tower) in each cell, raster engraved.
    Image,
    /// Letters at three sizes and the RigelCut logo in each cell (vector fill).
    FillText,
}

impl TestKind {
    pub const ALL: [TestKind; 5] = [TestKind::Engrave, TestKind::FillText, TestKind::Image, TestKind::Score, TestKind::Cut];
    pub fn label(self) -> &'static str {
        match self {
            TestKind::Engrave => "Engrave (fill)",
            TestKind::Score => "Score (line)",
            TestKind::Cut => "Cut (line)",
            TestKind::Image => "Image (towers)",
            TestKind::FillText => "Fill (letters & logo)",
        }
    }

    /// Short name used in labels and file names.
    pub fn slug(self) -> &'static str {
        match self {
            TestKind::Engrave => "engrave",
            TestKind::Score => "score",
            TestKind::Cut => "cut",
            TestKind::Image => "image",
            TestKind::FillText => "fill",
        }
    }

    /// Tests whose layers use a line interval (fill and image engraving).
    pub fn uses_interval(self) -> bool {
        matches!(self, TestKind::Engrave | TestKind::FillText | TestKind::Image)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CellShape {
    /// Square outline (the original cell shape).
    #[default]
    Square,
    /// Small Archimedean spiral centred in the cell (Score tests only).
    Spiral,
}

impl CellShape {
    pub fn label(self) -> &'static str {
        match self {
            CellShape::Square => "Square outline",
            CellShape::Spiral => "Little spiral",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowVar {
    Speed,
    Passes,
    Interval,
}

impl RowVar {
    pub fn label(self) -> &'static str {
        match self {
            RowVar::Speed => "Speed (mm/min)",
            RowVar::Passes => "Passes",
            RowVar::Interval => "Line interval (mm)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TestParams {
    pub kind: TestKind,
    pub row_var: RowVar,
    pub cols: usize,
    pub power_min: f64,
    pub power_max: f64,
    pub rows: usize,
    pub row_min: f64,
    pub row_max: f64,
    /// Used for whichever of speed / passes / interval is not varied by rows.
    pub speed: f64,
    pub passes: u32,
    pub interval: f64,
    pub cell: f64,
    pub gap: f64,
    pub origin: P,
    pub air_assist: bool,
    pub labels: bool,
    pub label_speed: f64,
    pub label_power: f64,
    pub border: bool,
    pub border_speed: f64,
    pub border_power: f64,
    pub border_passes: u32,
    /// Shape of Score cells. Ignored for Engrave and Cut tests.
    pub cell_shape: CellShape,
    /// Dither of the Image test cells. Ignored by the other tests.
    pub dither: Dither,
}

impl TestParams {
    pub fn defaults(kind: TestKind) -> Self {
        let base = TestParams {
            kind,
            row_var: RowVar::Speed,
            cols: 5,
            power_min: 10.0,
            power_max: 50.0,
            rows: 5,
            row_min: 3000.0,
            row_max: 15000.0,
            speed: 6000.0,
            passes: 1,
            interval: 0.1,
            cell: 8.0,
            gap: 3.0,
            origin: P::new(10.0, 10.0),
            air_assist: true,
            labels: true,
            label_speed: 6000.0,
            label_power: 20.0,
            border: false,
            border_speed: 600.0,
            border_power: 60.0,
            border_passes: 1,
            cell_shape: CellShape::Square,
            dither: Dither::Grayscale,
        };
        match kind {
            TestKind::Engrave => base,
            // cell = tower height; the width follows the picture's aspect ratio
            TestKind::Image => TestParams { cols: 4, rows: 3, power_min: 20.0, power_max: 50.0, cell: 20.0, ..base },
            // cell = width of the letters & logo block
            TestKind::FillText => TestParams { cols: 5, rows: 3, cell: 16.0, interval: 0.08, ..base },
            TestKind::Score => TestParams { power_min: 8.0, power_max: 30.0, row_min: 1000.0, row_max: 6000.0, ..base },
            TestKind::Cut => TestParams { power_min: 40.0, power_max: 80.0, row_min: 300.0, row_max: 1500.0, gap: 4.0, ..base },
        }
    }

    fn lerp(min: f64, max: f64, i: usize, n: usize) -> f64 {
        if n <= 1 { min } else { min + (max - min) * i as f64 / (n - 1) as f64 }
    }

    pub fn power_at(&self, c: usize) -> f64 {
        (Self::lerp(self.power_min, self.power_max, c, self.cols) * 10.0).round() / 10.0
    }

    /// (speed, passes, interval) for row r (0 = top row).
    pub fn row_settings(&self, r: usize) -> (f64, u32, f64) {
        let v = Self::lerp(self.row_min, self.row_max, r, self.rows);
        match self.row_var {
            RowVar::Speed => (v.round(), self.passes, self.interval),
            RowVar::Passes => (self.speed, v.round().max(1.0) as u32, self.interval),
            RowVar::Interval => (self.speed, self.passes, (v * 1000.0).round() / 1000.0),
        }
    }

    fn row_label(&self, r: usize) -> String {
        let (s, p, i) = self.row_settings(r);
        match self.row_var {
            RowVar::Speed => format!("{s:.0}"),
            RowVar::Passes => format!("x{p}"),
            RowVar::Interval => format!("{i:.2}"),
        }
    }

    /// Caption engraved above the grid: kind, the fixed settings and what the axes mean.
    fn title(&self) -> String {
        let kind = self.kind.slug().to_uppercase();
        let fixed = match self.row_var {
            RowVar::Speed => format!("x{}", self.passes),
            RowVar::Passes => format!("{:.0}mm/min", self.speed),
            RowVar::Interval => format!("{:.0}mm/min x{}", self.speed, self.passes),
        };
        let fixed = if self.kind.uses_interval() && self.row_var != RowVar::Interval { format!("{fixed} {:.2}mm", self.interval) } else { fixed };
        let fixed = if self.kind == TestKind::Image { format!("{fixed} {}", self.dither.label()) } else { fixed };
        let row_name = match self.row_var {
            RowVar::Speed => "mm/min",
            RowVar::Passes => "passes",
            RowVar::Interval => "interval",
        };
        format!("{kind} {fixed} | rows {row_name} | cols power %")
    }

    /// Generous estimate of the width of the caption (mm) at its 2.6 mm font size.
    fn title_width(&self) -> f64 {
        self.title().chars().count() as f64 * 1.9
    }

    /// Space the piece takes on the bed (mm): size(), widened when the caption
    /// is longer than the grid. Used to find a free spot for it.
    pub fn footprint(&self) -> (f64, f64) {
        let (w, h) = self.size();
        if self.labels { (w.max(self.margin() + self.title_width() + self.margin().max(1.0)), h) } else { (w, h) }
    }

    fn label_w(&self) -> f64 {
        if self.labels { 14.0 } else { 0.0 }
    }
    fn header_h(&self) -> f64 {
        if self.labels { 11.0 } else { 0.0 }
    }
    fn margin(&self) -> f64 {
        if self.border { 3.0 } else { 0.0 }
    }

    /// Width and height of one cell (mm). Square, except for the Image test
    /// (`cell` is the picture height) and the Fill (letters & logo) test
    /// (`cell` is the block width).
    pub fn cell_size(&self) -> (f64, f64) {
        match self.kind {
            TestKind::Image => {
                let img = tower_image();
                (self.cell * img.width as f64 / img.height as f64, self.cell)
            }
            TestKind::FillText => (self.cell, self.cell * FILL_TEXT_ASPECT),
            _ => (self.cell, self.cell),
        }
    }

    /// Overall size of the test piece (mm).
    pub fn size(&self) -> (f64, f64) {
        let (cw, ch) = self.cell_size();
        let gw = self.cols as f64 * cw + (self.cols.saturating_sub(1)) as f64 * self.gap;
        let gh = self.rows as f64 * ch + (self.rows.saturating_sub(1)) as f64 * self.gap;
        (gw + self.label_w() + 2.0 * self.margin(), gh + self.header_h() + 2.0 * self.margin())
    }

    fn mode(&self) -> LayerMode {
        match self.kind {
            TestKind::Engrave | TestKind::FillText => LayerMode::Fill,
            TestKind::Image => LayerMode::Image,
            TestKind::Score => LayerMode::Mark,
            TestKind::Cut => LayerMode::Line,
        }
    }

    /// Settings of the cell at row `r` (0 = top row) and column `c` (0 = left),
    /// as a layer with the same mode / speed / power / passes / interval / air
    /// assist that `generate` gives that cell. Used to save a cell as a preset.
    pub fn cell_layer(&self, r: usize, c: usize) -> Layer {
        let (speed, passes, interval) = self.row_settings(r);
        let mode = self.mode();
        let mut l = Layer { speed, power: self.power_at(c), passes, interval, air_assist: self.air_assist, ..Layer::with_mode(0, [0, 0, 0], mode) };
        if mode == LayerMode::Image {
            l.dither = self.dither;
            l.min_power = 0.0;
        }
        l
    }
}

/// The Image test picture: the Leaning Tower of Pisa in four gray tones on white
/// (from the Italia ruler), 254 dpi at its natural ~26 × 49 mm.
pub fn tower_image() -> Arc<RasterImage> {
    static IMG: OnceLock<Arc<RasterImage>> = OnceLock::new();
    IMG.get_or_init(|| Arc::new(import::decode_bitmap(include_bytes!("../assets/test-tower.png")).expect("embedded tower PNG decodes")))
        .clone()
}

/// Height / width of a Fill (letters & logo) cell.
pub const FILL_TEXT_ASPECT: f64 = 1.25;

/// Content of a Fill (letters & logo) cell, 30 × 37.5 units, y down: "AaBbCc"
/// at three sizes and a one-colour RigelCut mark (split star and focal dot).
const FILL_TEXT_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="37.5mm" viewBox="0 0 30 37.5">
<g font-family="Hack" fill="black" text-anchor="middle">
<text x="15" y="7" font-size="7">AaBbCc</text>
<text x="15" y="13.5" font-size="4.6">AaBbCc</text>
<text x="15" y="18" font-size="2.9">AaBbCc</text>
</g>
<g transform="translate(3.8 17.8) scale(0.175)" fill="black">
<path d="M64 22C62 40 56 59 22 64C35 65 45 69 52 75L71 46C67 39 65 31 64 22Z M106 64C93 63 83 59 76 53L57 82C61 89 63 97 64 106C66 88 72 69 106 64Z"/>
<circle cx="64" cy="64" r="3.5"/>
</g>
</svg>"##;

/// Outlines of the Fill (letters & logo) cell content, scaled to fit and centred
/// in a `w` × `h` mm box whose bottom-left corner is (0, 0), y up.
fn fill_text_paths(w: f64, h: f64, tol: f64) -> Result<Vec<PathData>> {
    let mut scratch = Project::default();
    let ids = import::import_svg_str(&mut scratch, FILL_TEXT_SVG, tol)?;
    let b = scratch.bbox_of(ids.iter());
    if b.is_empty() {
        bail!("letters & logo produced no outlines");
    }
    let (bw, bh) = (b.max.x - b.min.x, b.max.y - b.min.y);
    let s = (w / bw).min(h / bh);
    let (dx, dy) = ((w - bw * s) / 2.0, (h - bh * s) / 2.0);
    let mut out = Vec::new();
    for o in &scratch.objects {
        if let ObjKind::Vector(paths) = &o.kind {
            for pd in paths {
                let pts = pd
                    .pts
                    .iter()
                    .map(|&q| {
                        let q = o.transform.apply(q);
                        P::new((q.x - b.min.x) * s + dx, (q.y - b.min.y) * s + dy)
                    })
                    .collect();
                out.push(PathData { pts, closed: pd.closed });
            }
        }
    }
    Ok(out)
}

fn hsv(h: f64, s: f64, v: f64) -> [u8; 3] {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - f * s), v * (1.0 - (1.0 - f) * s));
    let (r, g, b) = match (i as i64).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8]
}

/// Colour of cell i of n in test number group. Each test spans the rainbow in
/// its own saturation / brightness, so cells of different tests look different
/// in the layers panel (new_layer still guarantees the colours are unique).
fn cell_color(group: u32, i: usize, n: usize) -> [u8; 3] {
    const SV: [(f64, f64); 4] = [(0.85, 0.8), (0.5, 0.95), (0.95, 0.55), (0.65, 0.7)];
    let (s, v) = SV[(group.saturating_sub(1) % 4) as usize];
    let shift = (group.saturating_sub(1) / 4) as f64 * 0.013;
    hsv((0.85 * i as f64 / n as f64 + shift).fract(), s, v)
}

fn new_layer(project: &mut Project, color: [u8; 3], mode: LayerMode, name: String, group: u32) -> u32 {
    let mut color = color;
    while project.layers.iter().any(|l| l.color == color) {
        color[2] = color[2].wrapping_add(7);
    }
    let id = project.layers.iter().map(|l| l.id + 1).max().unwrap_or(0);
    project.layers.push(Layer { id, name, color, mode, svg_mode: Some(mode), test_group: Some(group), ..Layer::default() });
    id
}

fn add_path(project: &mut Project, layer: u32, pts: Vec<P>) -> u64 {
    add_path_open_or_closed(project, layer, pts, true)
}

fn add_path_open_or_closed(project: &mut Project, layer: u32, pts: Vec<P>, closed: bool) -> u64 {
    let id = project.alloc_id();
    project.objects.push(Object {
        id,
        layer,
        transform: Affine::IDENTITY,
        kind: ObjKind::Vector(vec![PathData { pts, closed }]),
        nonzero_fill: false,
        link_base: None,
    });
    id
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<P> {
    vec![P::new(x, y), P::new(x + w, y), P::new(x + w, y + h), P::new(x, y + h), P::new(x, y)]
}

/// Gap kept between a spiral and the edge of its cell (mm).
pub const SPIRAL_MARGIN: f64 = 0.5;
/// Distance between neighbouring turns of a spiral (mm).
pub const SPIRAL_SPACING: f64 = 1.0;

/// Outer radius of a spiral in a `cell` mm cell: half the cell minus the margin.
pub fn spiral_radius(cell: f64) -> f64 {
    (cell / 2.0 - SPIRAL_MARGIN).max(0.1)
}

/// Number of turns of a spiral in a `cell` mm cell (≈ cell/2 turns, so an
/// 8 mm cell gets 3.5 turns).
pub fn spiral_turns(cell: f64) -> f64 {
    spiral_radius(cell) / SPIRAL_SPACING
}

/// Archimedean spiral `r = b·θ` centred at `c`, from the centre out to
/// [`spiral_radius`], with turns [`SPIRAL_SPACING`] apart. It is an open
/// polyline sampled so that no chord deviates from the curve by more than
/// about `tol` mm (at least 24 segments per turn).
pub fn spiral(c: P, cell: f64, tol: f64) -> Vec<P> {
    let b = SPIRAL_SPACING / std::f64::consts::TAU;
    let theta_max = spiral_turns(cell) * std::f64::consts::TAU;
    let tol = if tol.is_finite() && tol > 0.0 { tol } else { 0.02 };
    let mut pts = vec![c];
    let mut theta = 0.0;
    while theta < theta_max {
        // A circle of radius r has chord sagitta r·(1 - cos(dθ/2)); aim at
        // 0.8·tol to leave margin for the spiral's changing radius. Near the
        // centre use a minimum radius so the step stays finite.
        let r = (b * theta).max(b);
        let d = if tol < r { 2.0 * (1.0 - 0.8 * tol / r).acos() } else { std::f64::consts::TAU / 24.0 };
        let d = d.clamp(1e-3, std::f64::consts::TAU / 24.0);
        theta = (theta + d).min(theta_max);
        let r = b * theta;
        pts.push(P::new(c.x + r * theta.cos(), c.y + r * theta.sin()));
    }
    pts
}

/// Number of the next material test in project: 1 for the first, then one more
/// than the highest test already there. Every test gets its own layers, tagged
/// with this number, so tests added later never touch earlier ones.
pub fn next_group(project: &Project) -> u32 {
    project.layers.iter().filter_map(|l| l.test_group).max().map_or(1, |g| g + 1)
}

/// Number of material tests in project.
pub fn test_count(project: &Project) -> usize {
    project.layers.iter().filter_map(|l| l.test_group).collect::<std::collections::HashSet<_>>().len()
}

/// The first test uses the short names ("T 3000 10%", "Test labels"); once there
/// is a second test, the first one's layers get number 1 so the two can be told
/// apart in the layers panel.
fn number_first_test(project: &mut Project) {
    for l in project.layers.iter_mut().filter(|l| l.test_group == Some(1)) {
        if let Some(rest) = l.name.strip_prefix("T ") {
            l.name = format!("T1 {rest}");
        } else if l.name == "Test labels" {
            l.name = "Test labels 1".into();
        } else if l.name == "Test border (cut out)" {
            l.name = "Test border 1 (cut out)".into();
        }
    }
}

/// Add the test to project, with its lower-left corner at t.origin. Returns
/// the new object ids.
///
/// The test gets layers of its own (named and coloured apart from the layers of
/// tests already in the project) and the rest of the project is left alone, so
/// any number of tests can be added to one job. Several tests at the same origin
/// overlap: use find_free_origin to pick a free spot. On error project is
/// left unchanged.
pub fn generate(project: &mut Project, t: &TestParams, bed: (f64, f64), tol: f64) -> Result<Vec<u64>> {
    let saved = (project.layers.clone(), project.objects.len(), project.next_id);
    let r = generate_group(project, t, bed, tol);
    if r.is_err() {
        project.layers = saved.0;
        project.objects.truncate(saved.1);
        project.next_id = saved.2;
    }
    r
}

fn generate_group(project: &mut Project, t: &TestParams, bed: (f64, f64), tol: f64) -> Result<Vec<u64>> {
    if t.cols == 0 || t.rows == 0 {
        bail!("need at least one row and one column");
    }
    if t.cols * t.rows > 100 {
        bail!("at most 100 cells");
    }
    let (mut w, h) = t.size();
    if t.origin.x < 0.0 || t.origin.y < 0.0 || t.origin.x + w > bed.0 || t.origin.y + h > bed.1 {
        bail!("test piece ({w:.0} × {h:.0} mm at {:.0},{:.0}) does not fit on the {:.0} × {:.0} mm bed", t.origin.x, t.origin.y, bed.0, bed.1);
    }
    let group = next_group(project);
    if group > 1 {
        number_first_test(project);
    }
    let tag = if group == 1 { "T".to_string() } else { format!("T{group}") };
    let mut ids = Vec::new();
    let m = t.margin();
    let gx = t.origin.x + m + t.label_w();
    let gy = t.origin.y + m;
    let (cw, ch) = t.cell_size();
    let (step_x, step_y) = (cw + t.gap, ch + t.gap);
    let grid_top = gy + t.rows as f64 * ch + (t.rows - 1) as f64 * t.gap;

    // Labels first (engraved), so the piece is still fixed while they burn.
    if t.labels {
        let name = if group == 1 { "Test labels".to_string() } else { format!("Test labels {group}") };
        let lid = new_layer(project, [0, 0, 0], LayerMode::Fill, name, group);
        if let Some(l) = project.layer_mut(lid) {
            l.speed = t.label_speed;
            l.power = t.label_power;
            l.interval = 0.08;
            l.air_assist = t.air_assist;
        }
        // Text is laid out in an SVG page the size of the bed (y down) and imported as outlines.
        let sy = |y: f64| bed.1 - y;
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}mm" height="{}mm" viewBox="0 0 {} {}"><g font-family="Hack" fill="black">"#,
            bed.0, bed.1, bed.0, bed.1
        );
        let _ = write!(svg, r#"<text x="{}" y="{}" font-size="2.6">{title}</text>"#, t.origin.x + m, sy(grid_top + 8.0), title = t.title());
        for c in 0..t.cols {
            let cx = gx + c as f64 * step_x + cw / 2.0;
            let _ = write!(svg, r#"<text x="{cx}" y="{}" font-size="2.4" text-anchor="middle">{}</text>"#, sy(grid_top + 1.8), t.power_at(c));
        }
        for r in 0..t.rows {
            let cy = gy + (t.rows - 1 - r) as f64 * step_y + ch / 2.0;
            let _ = write!(svg, r#"<text x="{}" y="{}" font-size="2.4" text-anchor="end">{}</text>"#, gx - 1.5, sy(cy - 0.9), t.row_label(r));
        }
        svg.push_str("</g></svg>");
        let before: std::collections::HashSet<u32> = project.layers.iter().map(|l| l.id).collect();
        let text_ids = import::import_svg_str(project, &svg, tol)?;
        // the text import created its own black layer: move the glyphs onto ours
        for o in &mut project.objects {
            if text_ids.contains(&o.id) {
                o.layer = lid;
            }
        }
        project.layers.retain(|l| before.contains(&l.id));
        // A long title can be wider than the grid: grow the piece to fit it.
        let tb = project.bbox_of(text_ids.iter());
        if !tb.is_empty() {
            w = w.max(tb.max.x - t.origin.x + m.max(1.0));
            if t.origin.x + w > bed.0 {
                bail!("test labels do not fit on the bed; move the test left or reduce columns");
            }
        }
        ids.extend(text_ids);
    }

    let mode = t.mode();
    let n = t.rows * t.cols;
    let fill_text = if t.kind == TestKind::FillText { fill_text_paths(cw, ch, tol)? } else { Vec::new() };
    for r in 0..t.rows {
        let (speed, passes, interval) = t.row_settings(r);
        let y = gy + (t.rows - 1 - r) as f64 * step_y;
        for c in 0..t.cols {
            let power = t.power_at(c);
            let i = r * t.cols + c;
            let color = cell_color(group, i, n);
            let name = match t.row_var {
                RowVar::Speed => format!("{tag} {speed:.0} {power}%"),
                RowVar::Passes => format!("{tag} x{passes} {power}%"),
                RowVar::Interval => format!("{tag} {interval:.2} {power}%"),
            };
            let lid = new_layer(project, color, mode, name, group);
            if let Some(l) = project.layer_mut(lid) {
                l.speed = speed;
                l.power = power;
                l.passes = passes;
                l.interval = interval;
                l.air_assist = t.air_assist;
                if mode == LayerMode::Image {
                    l.dither = t.dither;
                    l.min_power = 0.0;
                }
            }
            let (x, spiral_cell) = (gx + c as f64 * step_x, t.kind == TestKind::Score && t.cell_shape == CellShape::Spiral);
            if t.kind == TestKind::Image {
                let id = project.alloc_id();
                let transform = Affine::translate(x, y).then_after(&Affine::scale(cw, ch));
                project.objects.push(Object { id, layer: lid, transform, kind: ObjKind::Image(tower_image()), nonzero_fill: false, link_base: None });
                ids.push(id);
            } else if t.kind == TestKind::FillText {
                let id = project.alloc_id();
                let paths = fill_text.iter().map(|p| PathData { pts: p.pts.iter().map(|q| P::new(q.x + x, q.y + y)).collect(), closed: p.closed }).collect();
                project.objects.push(Object { id, layer: lid, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None });
                ids.push(id);
            } else if spiral_cell {
                let centre = P::new(x + t.cell / 2.0, y + t.cell / 2.0);
                ids.push(add_path_open_or_closed(project, lid, spiral(centre, t.cell, tol), false));
            } else {
                ids.push(add_path(project, lid, rect(x, y, t.cell, t.cell)));
            }
        }
    }

    if t.border {
        let name = if group == 1 { "Test border (cut out)".to_string() } else { format!("Test border {group} (cut out)") };
        let lid = new_layer(project, [255, 0, 0], LayerMode::Line, name, group);
        if let Some(l) = project.layer_mut(lid) {
            l.speed = t.border_speed;
            l.power = t.border_power;
            l.passes = t.border_passes;
            l.air_assist = true;
        }
        ids.push(add_path(project, lid, rect(t.origin.x, t.origin.y, w, h)));
    }
    Ok(ids)
}

/// Clearance kept between a new test and anything already on the bed (mm).
pub const PLACE_CLEARANCE: f64 = 4.0;

/// Occupancy of the bed on a grid of res mm cells, with a summed-area table so
/// "is this rectangle free?" is O(1).
struct Occupancy {
    res: f64,
    nx: usize,
    ny: usize,
    /// (nx + 1) x (ny + 1) prefix sums of the occupied cells.
    sums: Vec<u32>,
}

impl Occupancy {
    fn build(project: &Project, bed: (f64, f64)) -> Occupancy {
        // keep the grid at most ~1000 cells per side
        let res = (bed.0.max(bed.1) / 1000.0).max(1.0);
        let (nx, ny) = ((bed.0 / res).ceil() as usize + 1, (bed.1 / res).ceil() as usize + 1);
        let mut cells = vec![false; nx * ny];
        let mut mark = |p: P| {
            let (cx, cy) = ((p.x / res).floor(), (p.y / res).floor());
            if cx >= 0.0 && cy >= 0.0 && (cx as usize) < nx && (cy as usize) < ny {
                cells[cy as usize * nx + cx as usize] = true;
            }
        };
        let mark_box = |b: &crate::geom::BBox, mark: &mut dyn FnMut(P)| {
            if b.is_empty() {
                return;
            }
            let (x0, x1) = ((b.min.x / res).floor().max(0.0) as usize, ((b.max.x / res).floor().max(0.0) as usize).min(nx - 1));
            let (y0, y1) = ((b.min.y / res).floor().max(0.0) as usize, ((b.max.y / res).floor().max(0.0) as usize).min(ny - 1));
            for cy in y0..=y1 {
                for cx in x0..=x1 {
                    mark(P::new((cx as f64 + 0.5) * res, (cy as f64 + 0.5) * res));
                }
            }
        };
        for o in &project.objects {
            let layer = project.layer(o.layer);
            if layer.is_some_and(|l| !l.visible && !l.output) {
                continue;
            }
            match &o.kind {
                ObjKind::Image(_) => mark_box(&o.bbox(), &mut mark),
                ObjKind::Vector(_) => {
                    let filled = layer.is_none_or(|l| l.mode == LayerMode::Fill);
                    for path in o.world_paths() {
                        if filled && path.closed {
                            // burnt area: block its whole bounding box
                            let mut b = crate::geom::BBox::empty();
                            for q in &path.pts {
                                b.add(*q);
                            }
                            mark_box(&b, &mut mark);
                            continue;
                        }
                        // a line or mark path only blocks where it runs: a drawn
                        // sheet outline leaves its inside free
                        let mut prev: Option<P> = None;
                        let pts = path.pts.iter().copied().chain(if path.closed { path.pts.first().copied() } else { None });
                        for q in pts {
                            match prev {
                                Some(a) => {
                                    let steps = (a.dist(q) / (res / 2.0)).ceil().max(1.0) as usize;
                                    for k in 0..=steps {
                                        let f = k as f64 / steps as f64;
                                        mark(P::new(a.x + (q.x - a.x) * f, a.y + (q.y - a.y) * f));
                                    }
                                }
                                None => mark(q),
                            }
                            prev = Some(q);
                        }
                    }
                }
            }
        }
        let mut sums = vec![0u32; (nx + 1) * (ny + 1)];
        for cy in 0..ny {
            let mut row = 0;
            for cx in 0..nx {
                row += cells[cy * nx + cx] as u32;
                sums[(cy + 1) * (nx + 1) + cx + 1] = sums[cy * (nx + 1) + cx + 1] + row;
            }
        }
        Occupancy { res, nx, ny, sums }
    }

    /// True when no occupied cell touches the rectangle x..x+w, y..y+h grown by pad.
    fn is_free(&self, x: f64, y: f64, w: f64, h: f64, pad: f64) -> bool {
        let cell = |v: f64, hi: usize| ((v / self.res).floor().max(0.0) as usize).min(hi);
        let (x0, x1) = (cell(x - pad, self.nx - 1), cell(x + w + pad, self.nx - 1) + 1);
        let (y0, y1) = (cell(y - pad, self.ny - 1), cell(y + h + pad, self.ny - 1) + 1);
        let at = |cx: usize, cy: usize| self.sums[cy * (self.nx + 1) + cx];
        at(x1, y1) + at(x0, y0) == at(x0, y1) + at(x1, y0)
    }
}

/// Where to put test t so it does not overlap anything already in project.
///
/// Returns t.origin when that spot is free; otherwise the free spot closest to
/// it (keeping PLACE_CLEARANCE mm from other things and the whole piece, caption
/// included, on the bed). Drawn outlines only block where their lines run, so a
/// rectangle drawn for the sheet does not make its inside count as taken.
/// None when the bed has no room left.
pub fn find_free_origin(project: &Project, t: &TestParams, bed: (f64, f64)) -> Option<P> {
    find_free_rect_origin(project, t.origin, t.footprint(), bed, 0.0)
}

pub(crate) fn find_free_rect_origin(project: &Project, origin: P, (w, h): (f64, f64), bed: (f64, f64), x_margin: f64) -> Option<P> {
    let (xmax, ymax) = (bed.0 - w - x_margin, bed.1 - h);
    if xmax + 1e-9 < x_margin || ymax < 0.0 {
        return None;
    }
    let xmax = xmax.max(x_margin);
    let occ = Occupancy::build(project, bed);
    let fits = |x: f64, y: f64| x >= x_margin && y >= 0.0 && x <= xmax + 1e-9 && y <= ymax + 1e-9 && occ.is_free(x, y, w, h, PLACE_CLEARANCE);
    if fits(origin.x, origin.y) {
        return Some(origin);
    }
    if x_margin > 0.0 {
        let clamped = P::new(origin.x.clamp(x_margin, xmax), origin.y.clamp(0.0, ymax));
        if fits(clamped.x, clamped.y) {
            return Some(clamped);
        }
    }
    let mut best: Option<(f64, P)> = None;
    let steps = |max: f64| (max / occ.res).floor() as usize;
    for iy in 0..=steps(ymax) {
        let y = iy as f64 * occ.res;
        let xs = (0..=steps(xmax - x_margin)).map(|ix| x_margin + ix as f64 * occ.res);
        for x in xs.chain((x_margin > 0.0).then_some(xmax)) {
            let d = (x - origin.x).hypot(y - origin.y);
            if best.is_some_and(|(bd, _)| d >= bd) {
                continue;
            }
            if fits(x, y) {
                best = Some((d, P::new(x, y)));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// A test added by add_test.
#[derive(Debug)]
pub struct Added {
    /// Ids of the new objects (select these to move or delete the whole test).
    pub ids: Vec<u64>,
    /// Where the test's lower-left corner ended up.
    pub origin: P,
    /// True when that is not t.origin because the spot was taken.
    pub moved: bool,
    /// Number of this test in the project (1, 2, ...).
    pub number: u32,
}

/// Add test t to project. With auto_place, a t.origin that is already
/// occupied is replaced by the closest free spot (see find_free_origin), so
/// tests added one after another end up side by side instead of on top of each
/// other. On error project is left unchanged.
pub fn add_test(project: &mut Project, t: &TestParams, bed: (f64, f64), tol: f64, auto_place: bool) -> Result<Added> {
    let mut placed = t.clone();
    if auto_place {
        let (w, h) = t.footprint();
        match find_free_origin(project, t, bed) {
            Some(o) => placed.origin = o,
            None => bail!("no free space for a {w:.0} × {h:.0} mm test on the {:.0} × {:.0} mm bed: remove something, make the test smaller or turn off automatic placement", bed.0, bed.1),
        }
    }
    let number = next_group(project);
    let ids = generate(project, &placed, bed, tol)?;
    Ok(Added { ids, origin: placed.origin, moved: placed.origin != t.origin, number })
}

/// Parse a command-line test name (engrave, fill, image, score, score-spiral, cut).
pub fn parse_kind(name: &str) -> Option<(TestKind, CellShape)> {
    Some(match name {
        "engrave" => (TestKind::Engrave, CellShape::Square),
        "score" => (TestKind::Score, CellShape::Square),
        "score-spiral" => (TestKind::Score, CellShape::Spiral),
        "cut" => (TestKind::Cut, CellShape::Square),
        "image" => (TestKind::Image, CellShape::Square),
        "fill" => (TestKind::FillText, CellShape::Square),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcode::{self, JobOptions};
    use crate::model::Settings;

    #[test]
    fn cell_layer_matches_generated_cells() {
        for kind in TestKind::ALL {
            for row_var in [RowVar::Speed, RowVar::Passes, RowVar::Interval] {
                let t = TestParams { row_var, rows: 3, cols: 4, labels: false, row_min: 1.0, row_max: 3.0, ..TestParams::defaults(kind) };
                let mut p = Project::default();
                generate(&mut p, &t, (400.0, 400.0), 0.05).unwrap();
                for r in 0..t.rows {
                    for c in 0..t.cols {
                        let g = &p.layers[r * t.cols + c];
                        let l = t.cell_layer(r, c);
                        assert_eq!(
                            (g.mode, g.speed, g.power, g.passes, g.interval, g.air_assist),
                            (l.mode, l.speed, l.power, l.passes, l.interval, l.air_assist),
                            "{kind:?} {row_var:?} r{r} c{c}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn engrave_grid_layers_and_power() {
        let mut p = Project::default();
        let t = TestParams { border: true, ..TestParams::defaults(TestKind::Engrave) };
        generate(&mut p, &t, (400.0, 400.0), 0.05).unwrap();
        let cells: Vec<_> = p.layers.iter().filter(|l| l.name.starts_with("T ")).collect();
        assert_eq!(cells.len(), 25);
        assert!(cells.iter().all(|l| l.mode == LayerMode::Fill));
        // top-left cell: slowest speed, lowest power; bottom-right: fastest, highest
        assert_eq!((cells[0].speed, cells[0].power), (3000.0, 10.0));
        assert_eq!((cells[24].speed, cells[24].power), (15000.0, 50.0));
        // colours unique so layers stay distinct
        let colors: std::collections::HashSet<_> = p.layers.iter().map(|l| l.color).collect();
        assert_eq!(colors.len(), p.layers.len());
        assert_eq!(p.layers.last().unwrap().name, "Test border (cut out)");
        let labels = p.layers.iter().find(|l| l.name == "Test labels").unwrap();
        let glyphs = p.objects.iter().filter(|o| o.layer == labels.id).count();
        assert!(glyphs > 0, "no label text");
        // the border encloses everything and starts at the origin
        let border = p.objects.last().unwrap().bbox();
        assert!(border.contains_box(&p.output_bbox()), "{border:?}");
        assert_eq!(border.min, t.origin);
        assert!((border.height() - t.size().1).abs() < 1e-6);
        let g = gcode::generate(&p, &Settings::default(), &JobOptions::default());
        assert!(g.contains(" S500") && g.contains(" S100"), "power 50% / 10% with s_max 1000");
        assert!(g.contains("F15000") && g.contains("F3000"));
    }

    #[test]
    fn cut_by_passes_and_fit_check() {
        let mut p = Project::default();
        let t = TestParams { row_var: RowVar::Passes, row_min: 1.0, row_max: 3.0, rows: 3, labels: false, ..TestParams::defaults(TestKind::Cut) };
        generate(&mut p, &t, (400.0, 400.0), 0.05).unwrap();
        assert_eq!(p.layers.len(), 15);
        assert_eq!(p.layers.iter().map(|l| l.passes).max(), Some(3));
        assert!(p.layers.iter().all(|l| l.mode == LayerMode::Line && l.speed == t.speed));
        let big = TestParams { origin: P::new(390.0, 10.0), ..t };
        assert!(generate(&mut Project::default(), &big, (400.0, 400.0), 0.05).is_err());
    }

    #[test]
    fn power_and_row_interpolation() {
        let t = TestParams { cols: 4, power_min: 10.0, power_max: 20.0, ..TestParams::defaults(TestKind::Engrave) };
        assert_eq!((0..4).map(|c| t.power_at(c)).collect::<Vec<_>>(), vec![10.0, 13.3, 16.7, 20.0]);
        let one = TestParams { cols: 1, rows: 1, ..t.clone() };
        assert_eq!(one.power_at(0), 10.0, "a single column uses the minimum");
        assert_eq!(one.row_settings(0).0, one.row_min);

        let iv = TestParams { row_var: RowVar::Interval, rows: 4, row_min: 0.05, row_max: 0.2, ..t.clone() };
        let ivs: Vec<f64> = (0..4).map(|r| iv.row_settings(r).2).collect();
        assert_eq!(ivs, vec![0.05, 0.1, 0.15, 0.2]);
        assert!((0..4).all(|r| iv.row_settings(r).0 == t.speed && iv.row_settings(r).1 == t.passes));

        let ps = TestParams { row_var: RowVar::Passes, rows: 3, row_min: 0.0, row_max: 2.0, ..t };
        let passes: Vec<u32> = (0..3).map(|r| ps.row_settings(r).1).collect();
        assert_eq!(passes, vec![1, 1, 2], "passes never drop below 1");
    }

    #[test]
    fn piece_size() {
        let t = TestParams::defaults(TestKind::Engrave);
        // 5 cells of 8 mm + 4 gaps of 3 mm = 52, plus label column / header
        assert_eq!(t.size(), (66.0, 63.0));
        assert_eq!(TestParams { border: true, ..t.clone() }.size(), (72.0, 69.0));
        assert_eq!(TestParams { labels: false, ..t }.size(), (52.0, 52.0));
    }

    #[test]
    fn rejects_bad_grids() {
        let bed = (400.0, 400.0);
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::Score) };
        assert!(generate(&mut Project::default(), &TestParams { cols: 0, ..t.clone() }, bed, 0.05).is_err());
        assert!(generate(&mut Project::default(), &TestParams { rows: 0, ..t.clone() }, bed, 0.05).is_err());
        assert!(generate(&mut Project::default(), &TestParams { cols: 11, rows: 10, ..t.clone() }, bed, 0.05).is_err());
        assert!(generate(&mut Project::default(), &TestParams { cols: 10, rows: 10, cell: 2.0, gap: 1.0, ..t.clone() }, bed, 0.05).is_ok());
        assert!(generate(&mut Project::default(), &TestParams { origin: P::new(-1.0, 0.0), ..t.clone() }, bed, 0.05).is_err());
        let mut p = Project::default();
        assert!(generate(&mut p, &TestParams { origin: P::new(0.0, 350.0), ..t }, bed, 0.05).is_err());
        assert!(p.objects.is_empty(), "nothing is added when the piece does not fit");
    }

    #[test]
    fn score_without_labels_keeps_existing_layers_distinct() {
        let mut p = Project::default();
        // a layer already using the first cell colour must not be merged into
        p.layers.push(Layer { color: hsv(0.0, 0.85, 0.8), ..Layer::with_mode(0, [0, 0, 0], LayerMode::Mark) });
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::Score) };
        let ids = generate(&mut p, &t, (400.0, 400.0), 0.05).unwrap();
        assert_eq!(ids.len(), 25);
        assert_eq!(p.layers.len(), 26);
        let colors: std::collections::HashSet<_> = p.layers.iter().map(|l| l.color).collect();
        assert_eq!(colors.len(), 26);
        assert!(p.layers[1..].iter().all(|l| l.mode == LayerMode::Mark && l.name.starts_with("T ")), "score tests mark (M4)");
        assert_eq!(p.layers[1].name, "T 1000 8%");
        let cells = p.output_bbox();
        assert!((cells.min.x - t.origin.x).abs() < 1e-9 && (cells.min.y - t.origin.y).abs() < 1e-9);
    }

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv(0.0, 1.0, 1.0), [255, 0, 0]);
        assert_eq!(hsv(1.0 / 3.0, 1.0, 1.0), [0, 255, 0]);
        assert_eq!(hsv(2.0 / 3.0, 1.0, 1.0), [0, 0, 255]);
        assert_eq!(hsv(0.5, 0.0, 0.5), [127, 127, 127]);
    }
}

#[cfg(test)]
mod spiral_tests {
    use super::*;
    use crate::gcode::{self, JobOptions};
    use crate::model::Settings;

    fn cell_paths(p: &Project) -> Vec<&PathData> {
        let ids: Vec<u32> = p.layers.iter().filter(|l| l.name.starts_with("T ")).map(|l| l.id).collect();
        p.objects
            .iter()
            .filter(|o| ids.contains(&o.layer))
            .flat_map(|o| match &o.kind {
                ObjKind::Vector(v) => v.iter().collect::<Vec<_>>(),
                _ => vec![],
            })
            .collect()
    }

    #[test]
    fn image_test_puts_a_tower_in_each_cell() {
        let mut p = Project::default();
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::Image) };
        let ids = generate(&mut p, &t, (400.0, 400.0), 0.02).unwrap();
        assert_eq!(ids.len(), t.rows * t.cols);
        let (cw, ch) = t.cell_size();
        assert!((ch - t.cell).abs() < 1e-9 && cw > 0.4 * ch && cw < 0.7 * ch, "tower cell {cw} x {ch}");
        for o in &p.objects {
            assert!(matches!(o.kind, ObjKind::Image(_)));
            let c = o.image_corners();
            assert!((c[1].x - c[0].x - cw).abs() < 1e-9 && (c[3].y - c[0].y - ch).abs() < 1e-9);
            let l = p.layers.iter().find(|l| l.id == o.layer).unwrap();
            assert_eq!(l.mode, LayerMode::Image);
            assert_eq!(l.dither, Dither::Grayscale);
            assert_eq!(l.min_power, 0.0);
        }
        // the picture has white background and dark detail
        let img = tower_image();
        assert!(img.luma.contains(&255) && img.luma.iter().any(|&v| v < 80));
        let l = t.cell_layer(1, 2);
        assert_eq!((l.mode, l.power, l.dither), (LayerMode::Image, t.power_at(2), Dither::Grayscale));
    }

    #[test]
    fn fill_text_test_has_letters_and_logo_inside_each_cell() {
        let mut p = Project::default();
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::FillText) };
        let ids = generate(&mut p, &t, (400.0, 400.0), 0.02).unwrap();
        assert_eq!(ids.len(), t.rows * t.cols);
        let (cw, ch) = t.cell_size();
        let step = (cw + t.gap, ch + t.gap);
        for (i, o) in p.objects.iter().enumerate() {
            let ObjKind::Vector(paths) = &o.kind else { panic!("expected vector cell") };
            // 18 letters (a, b, B have holes) + split star and focal dot: many contours
            assert!(paths.len() > 25, "only {} contours", paths.len());
            let (r, c) = (i / t.cols, i % t.cols);
            let x0 = t.origin.x + c as f64 * step.0;
            let y0 = t.origin.y + (t.rows - 1 - r) as f64 * step.1;
            let b = o.bbox();
            assert!(b.min.x >= x0 - 1e-6 && b.max.x <= x0 + cw + 1e-6 && b.min.y >= y0 - 1e-6 && b.max.y <= y0 + ch + 1e-6);
            // fills the block in at least one direction
            assert!((b.max.x - b.min.x) > cw * 0.98 || (b.max.y - b.min.y) > ch * 0.98);
            assert_eq!(p.layers.iter().find(|l| l.id == o.layer).unwrap().mode, LayerMode::Fill);
        }
    }

    #[test]
    fn new_tests_allow_interval_rows_and_label() {
        for k in [TestKind::Image, TestKind::FillText] {
            let mut p = Project::default();
            let t = TestParams { row_var: RowVar::Interval, row_min: 0.05, row_max: 0.2, border: true, ..TestParams::defaults(k) };
            generate(&mut p, &t, (400.0, 400.0), 0.02).unwrap();
            let ivs: Vec<f64> = p.layers.iter().filter(|l| l.name.starts_with("T ")).map(|l| l.interval).collect();
            assert_eq!(ivs.first(), Some(&0.05));
            assert_eq!(ivs.last(), Some(&0.2));
            assert!(p.layers.iter().any(|l| l.name == "Test labels"));
        }
    }

    #[test]
    fn default_cell_shape_is_square() {
        for kind in TestKind::ALL {
            assert_eq!(TestParams::defaults(kind).cell_shape, CellShape::Square);
        }
        // Score squares are closed 5-point rectangles, exactly as before.
        let t = TestParams::defaults(TestKind::Score);
        let mut p = Project::default();
        generate(&mut p, &t, (400.0, 400.0), 0.02).unwrap();
        let cells = cell_paths(&p);
        assert_eq!(cells.len(), 25);
        for c in cells {
            assert!(c.closed);
            assert_eq!(c.pts.len(), 5);
            assert!(c.pts[0].dist(c.pts[4]) < 1e-12);
        }
    }

    #[test]
    fn spiral_cells_are_open_paths_inside_their_cells() {
        for cell in [2.0, 5.0, 8.0, 20.0, 50.0] {
            let t = TestParams { cell_shape: CellShape::Spiral, cell, gap: 3.0, ..TestParams::defaults(TestKind::Score) };
            let mut p = Project::default();
            generate(&mut p, &t, (3000.0, 3000.0), 0.02).unwrap();
            let cells = cell_paths(&p);
            assert_eq!(cells.len(), 25);
            let step = t.cell + t.gap;
            let gx = t.origin.x + t.label_w();
            let grid_top = t.origin.y + t.rows as f64 * t.cell + (t.rows - 1) as f64 * t.gap;
            for r in 0..t.rows {
                for c in 0..t.cols {
                    let path = cells[r * t.cols + c];
                    assert!(!path.closed, "spiral must be an open path");
                    assert!(path.pts.len() > 10);
                    let x0 = gx + c as f64 * step;
                    let y1 = grid_top - r as f64 * step;
                    let (cx, cy) = (x0 + cell / 2.0, y1 - cell / 2.0);
                    assert!(path.pts[0].dist(P::new(cx, cy)) < 1e-9, "starts at the cell centre");
                    assert!(path.pts[0].dist(*path.pts.last().unwrap()) >= spiral_radius(cell) - 1e-9, "open: ends are apart");
                    for q in &path.pts {
                        assert!(q.x >= x0 + SPIRAL_MARGIN - 1e-9 && q.x <= x0 + cell - SPIRAL_MARGIN + 1e-9, "cell {cell} x {}", q.x);
                        assert!(q.y <= y1 - SPIRAL_MARGIN + 1e-9 && q.y >= y1 - cell + SPIRAL_MARGIN - 1e-9, "cell {cell} y {}", q.y);
                        assert!(P::new(cx, cy).dist(*q) <= spiral_radius(cell) + 1e-9);
                    }
                }
            }
            // labels stay outside the grid, so spirals never touch them
            let labels = p.layers.iter().find(|l| l.name == "Test labels").unwrap();
            let ids: Vec<u64> = p.objects.iter().filter(|o| o.layer == labels.id).map(|o| o.id).collect();
            let lb = p.bbox_of(ids.iter());
            if !lb.is_empty() {
                for o in p.objects.iter().filter(|o| o.layer != labels.id) {
                    if let ObjKind::Vector(v) = &o.kind {
                        for q in v.iter().flat_map(|d| &d.pts) {
                            assert!(q.x >= gx - 1e-9 || q.x < lb.min.x, "cell point left of grid");
                        }
                    }
                }
            }
        }
    }

    /// Angles of the spiral points around the centre, unwrapped from 0.
    fn unwrapped(pts: &[P], c: P) -> Vec<f64> {
        let mut out = vec![0.0];
        for q in &pts[1..] {
            let mut a = (q.y - c.y).atan2(q.x - c.x);
            let prev = *out.last().unwrap();
            while a < prev - 1e-9 {
                a += std::f64::consts::TAU;
            }
            out.push(a);
        }
        out
    }

    #[test]
    fn spiral_turns_and_spacing() {
        assert!((spiral_turns(8.0) - 3.5).abs() < 1e-12);
        for cell in [3.0, 8.0, 15.0] {
            let c = P::new(0.0, 0.0);
            let pts = spiral(c, cell, 0.02);
            let turns = spiral_turns(cell);
            let ang = unwrapped(&pts, c);
            let swept = *ang.last().unwrap() / std::f64::consts::TAU;
            assert!((swept - turns).abs() < 1e-9, "cell {cell}: {swept} turns, expected {turns}");
            // every point lies on r = spacing · θ / 2π, so the radius grows by
            // SPIRAL_SPACING per turn
            let b = SPIRAL_SPACING / std::f64::consts::TAU;
            for (q, a) in pts.iter().zip(&ang) {
                assert!((c.dist(*q) - b * a).abs() < 1e-9);
            }
            // points one full turn apart (same direction) are SPIRAL_SPACING apart in radius
            for (k, a) in ang.iter().enumerate() {
                let target = a + std::f64::consts::TAU;
                if let Some(j) = (k + 1..ang.len()).find(|&j| ang[j] >= target - 1e-9 && (ang[j] - target).abs() < 1e-9) {
                    assert!((c.dist(pts[j]) - c.dist(pts[k]) - SPIRAL_SPACING).abs() < 1e-9);
                }
            }
            // the outermost point is reached after `turns` revolutions
            assert!((ang.last().unwrap() / std::f64::consts::TAU - spiral_radius(cell) / SPIRAL_SPACING).abs() < 1e-9);
            assert!((c.dist(*pts.last().unwrap()) - spiral_radius(cell)).abs() < 1e-9);
        }
    }

    #[test]
    fn spiral_respects_curve_tolerance() {
        let c = P::new(0.0, 0.0);
        let b = SPIRAL_SPACING / std::f64::consts::TAU;
        for tol in [0.005, 0.02, 0.1] {
            let pts = spiral(c, 8.0, tol);
            let ang = unwrapped(&pts, c);
            // sample the true curve densely between consecutive points and check
            // its distance to the chord
            for i in 0..pts.len() - 1 {
                for k in 1..10 {
                    let th = ang[i] + (ang[i + 1] - ang[i]) * k as f64 / 10.0;
                    let q = P::new(c.x + b * th * th.cos(), c.y + b * th * th.sin());
                    let d = crate::geom::dist_point_segment(q, pts[i], pts[i + 1]);
                    assert!(d <= tol + 1e-9, "tol {tol}: chord deviates {d}");
                }
            }
        }
        assert!(spiral(c, 8.0, 0.005).len() > spiral(c, 8.0, 0.1).len());
    }

    #[test]
    fn spiral_only_applies_to_score_tests() {
        for kind in [TestKind::Engrave, TestKind::Cut] {
            let t = TestParams { cell_shape: CellShape::Spiral, ..TestParams::defaults(kind) };
            let mut a = Project::default();
            let mut b = Project::default();
            generate(&mut a, &t, (400.0, 400.0), 0.02).unwrap();
            generate(&mut b, &TestParams::defaults(kind), (400.0, 400.0), 0.02).unwrap();
            let fa = |p: &Project| cell_paths(p).iter().map(|d| (d.closed, d.pts.clone())).collect::<Vec<_>>();
            assert_eq!(fa(&a), fa(&b), "{kind:?}");
        }
    }

    #[test]
    fn spiral_gcode_has_no_closing_move() {
        let t = TestParams { cell_shape: CellShape::Spiral, labels: false, cols: 1, rows: 1, ..TestParams::defaults(TestKind::Score) };
        let mut p = Project::default();
        generate(&mut p, &t, (400.0, 400.0), 0.02).unwrap();
        let g = gcode::generate(&p, &Settings::default(), &JobOptions::default());
        let moves = g.lines().filter(|l| l.starts_with("G1") || l.starts_with("G2") || l.starts_with("G3")).count();
        assert!(moves > 50, "{moves}");
    }
}

#[cfg(test)]
mod multi_tests {
    use super::*;
    use crate::gcode::{self, JobOptions};
    use crate::model::Settings;
    use std::collections::HashSet;

    const BED: (f64, f64) = (400.0, 400.0);

    fn add(p: &mut Project, t: &TestParams) -> Added {
        add_test(p, t, BED, 0.05, true).unwrap()
    }

    fn group_layers(p: &Project, g: u32) -> Vec<&Layer> {
        p.layers.iter().filter(|l| l.test_group == Some(g)).collect()
    }

    fn group_bbox(p: &Project, g: u32) -> crate::geom::BBox {
        let ids: HashSet<u32> = group_layers(p, g).iter().map(|l| l.id).collect();
        let mut b = crate::geom::BBox::empty();
        for o in p.objects.iter().filter(|o| ids.contains(&o.layer)) {
            b.union(&o.bbox());
        }
        b
    }

    fn disjoint(a: &crate::geom::BBox, b: &crate::geom::BBox) -> bool {
        a.max.x < b.min.x || b.max.x < a.min.x || a.max.y < b.min.y || b.max.y < a.min.y
    }

    /// Words of the G-code (split on whitespace), to match "F300" without matching "F3000".
    fn words(g: &str) -> HashSet<&str> {
        g.split_whitespace().collect()
    }

    fn assert_all_distinct(p: &Project) {
        let names: HashSet<_> = p.layers.iter().map(|l| l.name.clone()).collect();
        let colors: HashSet<_> = p.layers.iter().map(|l| l.color).collect();
        let ids: HashSet<_> = p.layers.iter().map(|l| l.id).collect();
        let objs: HashSet<_> = p.objects.iter().map(|o| o.id).collect();
        assert_eq!(names.len(), p.layers.len(), "layer names collide");
        assert_eq!(colors.len(), p.layers.len(), "layer colours collide");
        assert_eq!(ids.len(), p.layers.len(), "layer ids collide");
        assert_eq!(objs.len(), p.objects.len(), "object ids collide");
        assert!(p.objects.iter().all(|o| p.layer(o.layer).is_some()), "object on a missing layer");
    }

    /// The cells of test g in order (top row first) must carry exactly the settings
    /// cell_layer says, i.e. no other test overwrote them.
    fn assert_cells_match(p: &Project, g: u32, t: &TestParams) {
        let cells: Vec<&Layer> = group_layers(p, g).into_iter().filter(|l| !l.name.contains("labels") && !l.name.contains("border")).collect();
        assert_eq!(cells.len(), t.rows * t.cols, "test {g}");
        for r in 0..t.rows {
            for c in 0..t.cols {
                let (got, want) = (cells[r * t.cols + c], t.cell_layer(r, c));
                assert_eq!(
                    (got.mode, got.speed, got.power, got.passes, got.interval, got.air_assist),
                    (want.mode, want.speed, want.power, want.passes, want.interval, want.air_assist),
                    "test {g} r{r} c{c}"
                );
            }
        }
    }

    #[test]
    fn two_tests_at_the_same_origin_used_to_pile_up() {
        // the old behaviour, kept for explicit placement: generate() puts the test exactly at origin
        let t = TestParams::defaults(TestKind::Cut);
        let mut p = Project::default();
        generate(&mut p, &t, BED, 0.05).unwrap();
        generate(&mut p, &t, BED, 0.05).unwrap();
        assert!(!disjoint(&group_bbox(&p, 1), &group_bbox(&p, 2)));
        // ...but they still do not share or overwrite settings
        assert_all_distinct(&p);
        assert_cells_match(&p, 1, &t);
        assert_cells_match(&p, 2, &t);
        // add_test moves the second one aside
        let mut q = Project::default();
        let a = add(&mut q, &t);
        let b = add(&mut q, &t);
        assert!(!a.moved && b.moved);
        assert!(disjoint(&group_bbox(&q, 1), &group_bbox(&q, 2)));
    }

    #[test]
    fn second_test_leaves_the_first_untouched() {
        let first = TestParams { border: true, ..TestParams::defaults(TestKind::Engrave) };
        let mut p = Project::default();
        let a = add(&mut p, &first);
        let layers_before = p.layers.clone();
        let objects_before = serde_json::to_string(&p.objects).unwrap();
        let second = TestParams { power_min: 60.0, power_max: 90.0, row_min: 500.0, row_max: 900.0, border: true, ..TestParams::defaults(TestKind::Cut) };
        let b = add(&mut p, &second);
        assert_eq!((a.number, b.number), (1, 2));
        // first test's objects are byte-for-byte the same, new ids do not reuse old ones
        let n = serde_json::from_str::<Vec<serde_json::Value>>(&objects_before).unwrap().len();
        assert_eq!(serde_json::to_string(&p.objects[..n]).unwrap(), objects_before);
        assert!(b.ids.iter().all(|id| !a.ids.contains(id)));
        // first test's layers only changed their names
        for (old, new) in layers_before.iter().zip(&p.layers) {
            let (mut o, mut n) = (serde_json::to_value(old).unwrap(), serde_json::to_value(new).unwrap());
            o["name"] = "".into();
            n["name"] = "".into();
            assert_eq!(o, n);
        }
        assert_eq!(p.layers.len(), layers_before.len() + group_layers(&p, 2).len());
        assert_all_distinct(&p);
        assert_cells_match(&p, 1, &first);
        assert_cells_match(&p, 2, &second);
    }

    #[test]
    fn tests_are_numbered_in_the_layers_panel() {
        let t = TestParams { border: true, ..TestParams::defaults(TestKind::Score) };
        let mut p = Project::default();
        add(&mut p, &t);
        // a lone test keeps the short names
        assert!(p.layers.iter().any(|l| l.name == "T 1000 8%"));
        assert!(p.layers.iter().any(|l| l.name == "Test labels") && p.layers.iter().any(|l| l.name == "Test border (cut out)"));
        add(&mut p, &t);
        add(&mut p, &t);
        assert_eq!(test_count(&p), 3);
        assert_all_distinct(&p);
        for g in 1..=3 {
            let ls = group_layers(&p, g);
            assert_eq!(ls.len(), 25 + 2);
            assert_eq!(ls.iter().filter(|l| l.name.starts_with(&format!("T{g} "))).count(), 25, "test {g}");
            assert!(ls.iter().any(|l| l.name == format!("Test labels {g}")));
            assert!(ls.iter().any(|l| l.name == format!("Test border {g} (cut out)")));
        }
        assert!(!p.layers.iter().any(|l| l.name.starts_with("T ")), "first test renamed once there are several");
    }

    #[test]
    fn engrave_score_and_cut_side_by_side() {
        let tests = [
            TestParams { border: true, ..TestParams::defaults(TestKind::Engrave) },
            TestParams { border: true, ..TestParams::defaults(TestKind::Score) },
            TestParams { border: true, ..TestParams::defaults(TestKind::Cut) },
        ];
        let mut p = Project::default();
        let added: Vec<Added> = tests.iter().map(|t| add(&mut p, t)).collect();
        assert_eq!(test_count(&p), 3);
        assert_all_distinct(&p);
        let boxes: Vec<_> = (1..=3).map(|g| group_bbox(&p, g)).collect();
        for (i, b) in boxes.iter().enumerate() {
            assert!(b.min.x >= 0.0 && b.min.y >= 0.0 && b.max.x <= BED.0 && b.max.y <= BED.1, "test {} off the bed: {b:?}", i + 1);
            for c in &boxes[i + 1..] {
                assert!(disjoint(b, c), "tests overlap: {b:?} {c:?}");
            }
            // clearance between pieces
            for c in &boxes[i + 1..] {
                let gap_x = (b.min.x - c.max.x).max(c.min.x - b.max.x);
                let gap_y = (b.min.y - c.max.y).max(c.min.y - b.max.y);
                assert!(gap_x.max(gap_y) >= PLACE_CLEARANCE - 1e-6, "gap {gap_x} {gap_y}");
            }
        }
        // each test reports where it went and that is where its border is
        for (g, (a, t)) in added.iter().zip(&tests).enumerate() {
            let border = group_layers(&p, g as u32 + 1).into_iter().find(|l| l.name.contains("border")).unwrap().id;
            let b = p.objects.iter().find(|o| o.layer == border).unwrap().bbox();
            assert_eq!(b.min, a.origin);
            assert!((b.height() - t.size().1).abs() < 1e-6);
            assert_cells_match(&p, g as u32 + 1, t);
        }
        // modes of the three tests
        let mode = |g: u32| group_layers(&p, g).into_iter().find(|l| l.name.starts_with(&format!("T{g} "))).unwrap().mode;
        assert_eq!((mode(1), mode(2), mode(3)), (LayerMode::Fill, LayerMode::Mark, LayerMode::Line));
        // one job with every test's own speeds and powers (S = power * 10 for s_max 1000)
        let g = gcode::generate(&p, &Settings::default(), &JobOptions::default());
        let w = words(&g);
        for needle in ["S100", "S500", "F15000", "S80", "S300", "F1000", "S400", "S800", "F300", "F1500"] {
            assert!(w.contains(needle), "{needle} missing from the combined job");
        }
        // engrave (fill) runs first, as it is first in the layer list
        let pos = |s: &str| g.lines().position(|l| l.split_whitespace().any(|x| x == s)).unwrap();
        assert!(pos("F15000") < pos("F1500"));
    }

    #[test]
    fn same_kind_twice_with_different_ranges() {
        let a = TestParams { power_min: 10.0, power_max: 30.0, row_min: 3000.0, row_max: 9000.0, ..TestParams::defaults(TestKind::Engrave) };
        let b = TestParams { power_min: 55.0, power_max: 95.0, row_min: 12000.0, row_max: 20000.0, rows: 3, cols: 4, ..TestParams::defaults(TestKind::Engrave) };
        let mut p = Project::default();
        add(&mut p, &a);
        add(&mut p, &b);
        assert_all_distinct(&p);
        assert_cells_match(&p, 1, &a);
        assert_cells_match(&p, 2, &b);
        assert!(disjoint(&group_bbox(&p, 1), &group_bbox(&p, 2)));
        let g = gcode::generate(&p, &Settings::default(), &JobOptions::default());
        let w = words(&g);
        for needle in ["S100", "S300", "F3000", "F9000", "S550", "S950", "F12000", "F20000"] {
            assert!(w.contains(needle), "{needle} missing");
        }
    }

    #[test]
    fn labels_stay_with_their_own_test() {
        let t = TestParams::defaults(TestKind::Cut);
        let mut p = Project::default();
        let a = add(&mut p, &t);
        let b = add(&mut p, &t);
        let (w, h) = t.footprint();
        for (g, o) in [(1, a.origin), (2, b.origin)] {
            let labels = group_layers(&p, g).into_iter().find(|l| l.name.contains("labels")).unwrap().id;
            let mut lb = crate::geom::BBox::empty();
            for ob in p.objects.iter().filter(|ob| ob.layer == labels) {
                lb.union(&ob.bbox());
            }
            assert!(!lb.is_empty(), "no label text");
            assert!(lb.min.x >= o.x - 1e-6 && lb.min.y >= o.y - 1e-6 && lb.max.x <= o.x + w + 1e-6 && lb.max.y <= o.y + h + 1e-6, "labels of test {g} outside its footprint: {lb:?}");
        }
        // the caption estimate used for placement is not smaller than the real text
        assert!(w >= t.size().0);
    }

    #[test]
    fn placement_goes_around_existing_art_and_keeps_a_drawn_sheet_free() {
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::Cut) };
        let (w, h) = t.footprint();
        let mut p = Project::default();
        let layer = p.layers.len() as u32;
        p.layers.push(Layer::with_mode(layer, [0, 0, 255], LayerMode::Line));
        let fill = layer + 1;
        p.layers.push(Layer::with_mode(fill, [0, 0, 0], LayerMode::Fill));
        // a drawn 300 x 400 sheet outline around everything: the inside stays free
        let id = p.alloc_id();
        p.objects.push(Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts: rect(0.0, 0.0, 300.0, 399.0), closed: true }]), nonzero_fill: false, link_base: None });
        assert_eq!(find_free_origin(&p, &t, BED), Some(t.origin));
        // a filled shape on the default spot pushes the test beside it
        let id = p.alloc_id();
        p.objects.push(Object { id, layer: fill, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts: rect(5.0, 5.0, 60.0, 60.0), closed: true }]), nonzero_fill: false, link_base: None });
        let o = find_free_origin(&p, &t, BED).unwrap();
        assert_ne!(o, t.origin);
        let (a, b) = (crate::geom::BBox { min: o, max: P::new(o.x + w, o.y + h) }, crate::geom::BBox { min: P::new(5.0, 5.0), max: P::new(65.0, 65.0) });
        assert!(disjoint(&a, &b));
        assert!(o.x >= 0.0 && o.y >= 0.0 && o.x + w <= BED.0 && o.y + h <= BED.1);
        // ... and it is the closest such spot: just right of the shape, or just above it
        assert!((o.x - 65.0).abs() < 6.0 || (o.y - 65.0).abs() < 6.0, "{o:?}");
        // hidden layers do not count
        p.layer_mut(fill).unwrap().visible = false;
        p.layer_mut(fill).unwrap().output = false;
        assert_eq!(find_free_origin(&p, &t, BED), Some(t.origin));
    }

    #[test]
    fn placement_fills_the_bed_then_says_so() {
        let t = TestParams { rows: 2, cols: 2, labels: false, ..TestParams::defaults(TestKind::Score) };
        let mut p = Project::default();
        let mut n = 0;
        while add_test(&mut p, &t, (100.0, 100.0), 0.05, true).is_ok() {
            n += 1;
            assert!(n < 50, "never ran out of room");
        }
        // 19 x 19 mm pieces with 4 mm clearance fit at least a 3 x 3 grid on a 100 mm bed
        assert!(n >= 9, "only {n} fit");
        assert_eq!(test_count(&p), n);
        assert_all_distinct(&p);
        let before = serde_json::to_string(&p).unwrap();
        let e = add_test(&mut p, &t, (100.0, 100.0), 0.05, true).unwrap_err().to_string();
        assert!(e.contains("no free space"), "{e}");
        assert_eq!(serde_json::to_string(&p).unwrap(), before, "a failed add must not change the project");
        // too big for the bed at all
        let big = TestParams { cols: 10, rows: 10, cell: 50.0, ..t };
        assert_eq!(find_free_origin(&Project::default(), &big, (400.0, 400.0)), None);
    }

    #[test]
    fn failed_add_leaves_the_project_unchanged() {
        let t = TestParams::defaults(TestKind::Cut);
        let mut p = Project::default();
        add(&mut p, &t);
        let before = serde_json::to_string(&p).unwrap();
        for bad in [
            TestParams { origin: P::new(395.0, 10.0), ..t.clone() },
            TestParams { cols: 0, ..t.clone() },
            TestParams { cols: 11, rows: 10, ..t.clone() },
            // fits by size(), but the caption is wider than what is left of the bed
            TestParams { cols: 1, rows: 1, origin: P::new(370.0, 10.0), ..t.clone() },
        ] {
            let r = add_test(&mut p, &bad, BED, 0.05, false);
            if r.is_err() {
                assert_eq!(serde_json::to_string(&p).unwrap(), before);
            }
        }
        let r = generate(&mut p, &TestParams { origin: P::new(370.0, 10.0), cols: 1, rows: 1, ..t }, BED, 0.05);
        if r.is_err() {
            assert_eq!(serde_json::to_string(&p).unwrap(), before, "partly generated test was left behind");
        }
    }

    #[test]
    fn save_and_load_keep_every_test() {
        let mut p = Project::default();
        add(&mut p, &TestParams { border: true, ..TestParams::defaults(TestKind::Engrave) });
        add(&mut p, &TestParams { border: true, ..TestParams::defaults(TestKind::Cut) });
        let json = serde_json::to_string(&p).unwrap();
        let q: Project = serde_json::from_str(&json).unwrap();
        // (JSON floats may differ in the last digit, so compare layers exactly and objects by shape)
        assert_eq!(serde_json::to_string(&q.layers).unwrap(), serde_json::to_string(&p.layers).unwrap());
        assert_eq!(q.objects.iter().map(|o| (o.id, o.layer)).collect::<Vec<_>>(), p.objects.iter().map(|o| (o.id, o.layer)).collect::<Vec<_>>());
        assert_eq!(q.next_id, p.next_id);
        assert_eq!(test_count(&q), 2);
        assert_eq!(next_group(&q), 3);
        assert_eq!(q.layers.iter().map(|l| l.test_group).collect::<Vec<_>>(), p.layers.iter().map(|l| l.test_group).collect::<Vec<_>>());
        let g = |p: &Project| gcode::generate(p, &Settings::default(), &JobOptions::default());
        assert_eq!(g(&q), g(&p));
        // a test added after loading is test 3
        let mut q = q;
        assert_eq!(add(&mut q, &TestParams::defaults(TestKind::Score)).number, 3);
        assert_all_distinct(&q);
    }

    #[test]
    fn old_projects_without_test_numbers_still_load_and_take_new_tests() {
        // a project saved before layers carried a test number
        let mut p = Project::default();
        let t = TestParams { border: true, ..TestParams::defaults(TestKind::Engrave) };
        generate(&mut p, &t, BED, 0.05).unwrap();
        let mut v = serde_json::to_value(&p).unwrap();
        for l in v["layers"].as_array_mut().unwrap() {
            assert!(l.as_object_mut().unwrap().remove("test_group").is_some());
        }
        let mut old: Project = serde_json::from_value(v).unwrap();
        assert!(old.layers.iter().all(|l| l.test_group.is_none()));
        assert_eq!(test_count(&old), 0);
        // adding a test to it works, does not clobber the old layers and lands beside them
        let n = old.layers.len();
        let a = add(&mut old, &TestParams::defaults(TestKind::Cut));
        assert_eq!(a.number, 1);
        assert!(a.moved);
        assert_eq!(old.layers.len(), n + group_layers(&old, 1).len());
        assert_all_distinct_ids_and_colors(&old);
        assert_eq!(old.layers[1].name, "T 3000 10%");
    }

    fn assert_all_distinct_ids_and_colors(p: &Project) {
        let colors: HashSet<_> = p.layers.iter().map(|l| l.color).collect();
        let ids: HashSet<_> = p.layers.iter().map(|l| l.id).collect();
        assert_eq!((colors.len(), ids.len()), (p.layers.len(), p.layers.len()));
    }

    #[test]
    fn single_test_is_unchanged() {
        // default single test: short names, origin as given, group 1
        let t = TestParams::defaults(TestKind::Engrave);
        let mut p = Project::default();
        let a = add(&mut p, &t);
        assert!(!a.moved && a.origin == t.origin && a.number == 1);
        assert_eq!(p.layers[0].name, "Test labels");
        assert_eq!(p.layers[1].name, "T 3000 10%");
        assert!(p.layers.iter().all(|l| l.test_group == Some(1)));
        // the saved file of a lone test is the same as before: no new keys appear for ordinary layers
        let plain = serde_json::to_value(Layer::with_mode(0, [0, 0, 0], LayerMode::Line)).unwrap();
        assert!(plain.get("test_group").is_none());
    }

    #[test]
    fn cell_colours_differ_between_tests() {
        let t = TestParams { labels: false, ..TestParams::defaults(TestKind::Engrave) };
        let mut p = Project::default();
        add(&mut p, &t);
        add(&mut p, &t);
        let dist = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(x, y)| (*x as i32 - y as i32).abs()).sum::<i32>();
        for (a, b) in group_layers(&p, 1).iter().zip(group_layers(&p, 2)) {
            assert!(dist(a.color, b.color) > 30, "{:?} vs {:?}", a.color, b.color);
        }
    }

    #[test]
    fn command_line_kind_names() {
        assert_eq!(parse_kind("cut"), Some((TestKind::Cut, CellShape::Square)));
        assert_eq!(parse_kind("score-spiral"), Some((TestKind::Score, CellShape::Spiral)));
        for k in ["engrave", "fill", "image", "score", "cut"] {
            assert!(parse_kind(k).is_some(), "{k}");
        }
        assert_eq!(parse_kind("nope"), None);
        // all kinds at once fit the default bed and do not overlap
        let mut p = Project::default();
        let mut boxes = Vec::new();
        for k in ["engrave", "fill", "image", "score-spiral", "cut"] {
            let (kind, cell_shape) = parse_kind(k).unwrap();
            let t = TestParams { border: true, cell_shape, ..TestParams::defaults(kind) };
            add_test(&mut p, &t, (400.0, 400.0), 0.05, true).unwrap_or_else(|e| panic!("{k}: {e:#}"));
            boxes.push(group_bbox(&p, boxes.len() as u32 + 1));
        }
        for (i, a) in boxes.iter().enumerate() {
            for b in &boxes[i + 1..] {
                assert!(disjoint(a, b));
            }
        }
        assert_all_distinct(&p);
    }
}
