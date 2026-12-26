//! Workshop parts generated as ordinary editable project geometry.

use anyhow::{Context, Result, ensure};

use crate::geom::{Affine, P};
use crate::model::{Layer, LayerMode, ObjKind, Object, PathData, Project};
use crate::{i18n, import, testgen};

mod codes;

const ORIGIN: P = P::new(10.0, 10.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartKind {
    FingerBox,
    KerfGauge,
    QrBarcode,
    SerialBatch,
}

impl PartKind {
    pub const ALL: [Self; 4] = [Self::FingerBox, Self::KerfGauge, Self::QrBarcode, Self::SerialBatch];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::FingerBox => "finger-box",
            Self::KerfGauge => "kerf-gauge",
            Self::QrBarcode => "qr-barcode",
            Self::SerialBatch => "serial-batch",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FingerBoxParams {
    pub width: f64,
    pub depth: f64,
    pub height: f64,
    pub thickness: f64,
    pub finger_width: f64,
    pub kerf: f64,
    pub open_top: bool,
    pub panel_gap: f64,
    pub include_labels: bool,
    pub origin: P,
}

impl Default for FingerBoxParams {
    fn default() -> Self {
        Self {
            width: 80.0,
            depth: 60.0,
            height: 40.0,
            thickness: 3.0,
            finger_width: 10.0,
            kerf: 0.15,
            open_top: false,
            panel_gap: 4.0,
            include_labels: true,
            origin: ORIGIN,
        }
    }
}

#[derive(Clone, Debug)]
pub struct KerfGaugeParams {
    pub thickness: f64,
    pub kerf_min: f64,
    pub kerf_max: f64,
    pub steps: usize,
    pub slot_depth: f64,
    pub tab_width: f64,
    pub include_labels: bool,
    pub origin: P,
}

impl Default for KerfGaugeParams {
    fn default() -> Self {
        Self {
            thickness: 3.0,
            kerf_min: 0.05,
            kerf_max: 0.30,
            steps: 6,
            slot_depth: 12.0,
            tab_width: 8.0,
            include_labels: true,
            origin: ORIGIN,
        }
    }
}

impl KerfGaugeParams {
    fn kerf_at(&self, i: usize) -> f64 {
        self.kerf_min + (self.kerf_max - self.kerf_min) * (i as f64 / self.steps.saturating_sub(1).max(1) as f64)
    }

    fn footprint(&self) -> (f64, f64) {
        let n = self.steps as f64;
        let slots = n * ((self.thickness - self.kerf_min) / 2.0 + (self.thickness - self.kerf_max) / 2.0);
        let spine = if self.include_labels { 14.0 } else { self.tab_width };
        ((n + 1.0) * self.tab_width + slots, self.slot_depth + spine)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeKind {
    Qr,
    Code128,
}

#[derive(Clone, Debug)]
pub struct CodeGenParams {
    pub kind: CodeKind,
    pub text: String,
    pub size_mm: f64,
    pub bar_height_mm: f64,
    pub include_text: bool,
    pub cut_border: bool,
    pub origin: P,
}

impl Default for CodeGenParams {
    fn default() -> Self {
        Self::defaults(CodeKind::Qr)
    }
}

impl CodeGenParams {
    pub fn defaults(kind: CodeKind) -> Self {
        let (text, size_mm) = match kind {
            CodeKind::Qr => ("https://rigelcut.io", 40.0),
            CodeKind::Code128 => ("RC-001", 60.0),
        };
        Self { kind, text: text.into(), size_mm, bar_height_mm: 18.0, include_text: true, cut_border: true, origin: ORIGIN }
    }

    fn caption_height(&self) -> f64 {
        if self.include_text { 6.0 } else { 0.0 }
    }

    fn footprint(&self) -> (f64, f64) {
        let height = match self.kind {
            CodeKind::Qr => self.size_mm,
            CodeKind::Code128 => self.bar_height_mm + 2.0,
        };
        (self.size_mm, height + self.caption_height())
    }
}

#[derive(Clone, Debug)]
pub struct SerialBatchParams {
    pub prefix: String,
    pub suffix: String,
    pub start: u32,
    pub count: usize,
    pub pad_width: usize,
    pub cols: usize,
    pub tag_width: f64,
    pub tag_height: f64,
    pub gap: f64,
    pub corner_radius: f64,
    pub hole_diameter: f64,
    pub cut_tags: bool,
    pub origin: P,
}

impl Default for SerialBatchParams {
    fn default() -> Self {
        Self {
            prefix: "SN-".into(),
            suffix: String::new(),
            start: 1,
            count: 12,
            pad_width: 4,
            cols: 4,
            tag_width: 40.0,
            tag_height: 16.0,
            gap: 3.0,
            corner_radius: 2.0,
            hole_diameter: 3.0,
            cut_tags: true,
            origin: ORIGIN,
        }
    }
}

impl SerialBatchParams {
    fn footprint(&self) -> (f64, f64) {
        let cols = self.cols.min(self.count);
        let rows = self.count.div_ceil(self.cols.max(1));
        let axis = |n: usize, size: f64| n as f64 * size + n.saturating_sub(1) as f64 * self.gap;
        (axis(cols, self.tag_width), axis(rows, self.tag_height))
    }

    fn serial(&self, i: usize) -> String {
        format!("{}{:0pad$}{}", self.prefix, self.start + i as u32, self.suffix, pad = self.pad_width)
    }
}

#[derive(Clone, Debug)]
pub struct PartParams {
    pub kind: PartKind,
    pub finger_box: FingerBoxParams,
    pub kerf_gauge: KerfGaugeParams,
    pub code: CodeGenParams,
    pub serial_batch: SerialBatchParams,
}

impl Default for PartParams {
    fn default() -> Self {
        Self::defaults(PartKind::FingerBox)
    }
}

impl PartParams {
    pub fn defaults(kind: PartKind) -> Self {
        Self {
            kind,
            finger_box: FingerBoxParams::default(),
            kerf_gauge: KerfGaugeParams::default(),
            code: CodeGenParams::default(),
            serial_batch: SerialBatchParams::default(),
        }
    }

    pub fn footprint(&self) -> (f64, f64) {
        match self.kind {
            PartKind::FingerBox => self.finger_box.layout().1,
            PartKind::KerfGauge => self.kerf_gauge.footprint(),
            PartKind::QrBarcode => self.code.footprint(),
            PartKind::SerialBatch => self.serial_batch.footprint(),
        }
    }

    pub fn origin(&self) -> P {
        match self.kind {
            PartKind::FingerBox => self.finger_box.origin,
            PartKind::KerfGauge => self.kerf_gauge.origin,
            PartKind::QrBarcode => self.code.origin,
            PartKind::SerialBatch => self.serial_batch.origin,
        }
    }

    pub fn set_origin(&mut self, p: P) {
        match self.kind {
            PartKind::FingerBox => self.finger_box.origin = p,
            PartKind::KerfGauge => self.kerf_gauge.origin = p,
            PartKind::QrBarcode => self.code.origin = p,
            PartKind::SerialBatch => self.serial_batch.origin = p,
        }
    }

    fn validate(&self, bed: (f64, f64), tol: f64) -> Result<()> {
        ensure!(positive(bed.0) && positive(bed.1), "bed dimensions must be finite and positive");
        ensure!(positive(tol), "path tolerance must be finite and positive");
        ensure!(self.origin().x.is_finite() && self.origin().y.is_finite(), "part origin must be finite");
        match self.kind {
            PartKind::FingerBox => self.finger_box.validate()?,
            PartKind::KerfGauge => self.kerf_gauge.validate()?,
            PartKind::QrBarcode => self.code.validate()?,
            PartKind::SerialBatch => self.serial_batch.validate()?,
        }
        let (w, h) = self.footprint();
        ensure!(positive(w) && positive(h), "part footprint must be finite and positive");
        Ok(())
    }
}

#[derive(Debug)]
pub struct AddedPart {
    pub ids: Vec<u64>,
    pub origin: P,
    pub moved: bool,
}

pub fn generate(project: &mut Project, params: &PartParams, bed: (f64, f64), tol: f64) -> Result<Vec<u64>> {
    Ok(add_part(project, params, bed, tol, false)?.ids)
}

pub fn add_part(
    project: &mut Project,
    params: &PartParams,
    bed: (f64, f64),
    tol: f64,
    auto_place: bool,
) -> Result<AddedPart> {
    params.validate(bed, tol)?;
    let requested = params.origin();
    let (w, h) = params.footprint();
    let geometry = match params.kind {
        PartKind::FingerBox => params.finger_box.geometry(tol)?,
        PartKind::KerfGauge => params.kerf_gauge.geometry(tol)?,
        PartKind::QrBarcode => params.code.geometry(tol)?,
        PartKind::SerialBatch => params.serial_batch.geometry(tol)?,
    };
    let origin = if auto_place {
        let overscan = if geometry.fill.is_empty() { 0.0 } else { Layer::with_mode(0, [0, 0, 0], LayerMode::Fill).overscan };
        testgen::find_free_rect_origin(project, requested, (w, h), bed, overscan).with_context(|| {
            format!("no free space for a {w:.1} × {h:.1} mm part on the {:.1} × {:.1} mm bed", bed.0, bed.1)
        })?
    } else {
        ensure!(
            requested.x >= 0.0 && requested.y >= 0.0 && requested.x + w <= bed.0 + 1e-9 && requested.y + h <= bed.1 + 1e-9,
            "part ({w:.1} × {h:.1} mm at {:.1},{:.1}) does not fit on the {:.1} × {:.1} mm bed",
            requested.x,
            requested.y,
            bed.0,
            bed.1,
        );
        requested
    };

    let ids = geometry.append_to(project, origin);
    Ok(AddedPart { ids, origin, moved: origin != requested })
}

#[derive(Default)]
struct Geometry {
    fill: Vec<Outline>,
    cut: Vec<Outline>,
    max_fill_interval: Option<f64>,
}

struct Outline {
    paths: Vec<PathData>,
    nonzero_fill: bool,
}

impl Geometry {
    fn cut(&mut self, paths: Vec<PathData>) {
        self.cut.push(Outline { paths, nonzero_fill: false });
    }

    fn append_to(self, project: &mut Project, origin: P) -> Vec<u64> {
        let mut ids = Vec::with_capacity(self.fill.len() + self.cut.len());
        let first_new = project.layers.len();
        for (outlines, layer_name, color, mode) in [
            (self.fill, "partgen.layer_engrave", [0, 0, 0], LayerMode::Fill),
            (self.cut, "partgen.layer_cut", [255, 0, 0], LayerMode::Line),
        ] {
            if outlines.is_empty() {
                continue;
            }
            let name = translated(layer_name, if mode == LayerMode::Fill { "Part engraving" } else { "Part cut" });
            let layer = project.add_named_layer(&name, color, mode);
            if mode == LayerMode::Fill
                && let Some(interval) = self.max_fill_interval
                && let Some(layer) = project.layer_mut(layer)
            {
                layer.interval = layer.interval.min(interval);
            }
            for outline in outlines {
                let id = project.alloc_id();
                project.objects.push(Object {
                    id,
                    layer,
                    transform: Affine::translate(origin.x, origin.y),
                    kind: ObjKind::Vector(outline.paths),
                    nonzero_fill: outline.nonzero_fill,
                    link_base: None,
                });
                ids.push(id);
            }
        }
        project.place_new_layers(first_new);
        ids
    }

    fn label(&mut self, text: &str, center: P, w: f64, h: f64, tol: f64) -> Result<()> {
        let mut escaped = String::new();
        for c in text.chars() {
            match c {
                '&' => escaped.push_str("&amp;"),
                '<' => escaped.push_str("&lt;"),
                '>' => escaped.push_str("&gt;"),
                c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => escaped.push('\u{fffd}'),
                c => escaped.push(c),
            }
        }
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="20mm" viewBox="0 0 100 20"><text x="0" y="16" font-family="sans-serif" font-size="16" xml:space="preserve">{escaped}</text></svg>"#,
        );
        let mut scratch = Project::default();
        let ids = import::import_svg_str(&mut scratch, &svg, tol.min(0.05))?;
        let bounds = scratch.bbox_of(&ids);
        if bounds.is_empty() || bounds.width() == 0.0 || bounds.height() == 0.0 {
            return Ok(());
        }
        let scale = (w / bounds.width()).min(h / bounds.height());
        let middle = bounds.center();
        let mut paths = Vec::new();
        for o in &scratch.objects {
            for mut path in o.world_paths() {
                for p in &mut path.pts {
                    *p = P::new(center.x + (p.x - middle.x) * scale, center.y + (p.y - middle.y) * scale);
                }
                paths.push(path);
            }
        }
        self.fill.push(Outline { paths, nonzero_fill: true });
        Ok(())
    }
}

fn translated(key: &str, fallback: &str) -> String {
    let label = i18n::t(key);
    if label == key { fallback.to_owned() } else { label }
}

fn positive(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

fn nonnegative(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

fn closed(pts: Vec<P>) -> PathData {
    PathData { pts, closed: true }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> PathData {
    closed(vec![P::new(x, y), P::new(x + w, y), P::new(x + w, y + h), P::new(x, y + h)])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Joint {
    Flat,
    Tab,
    Slot,
}

struct Panel {
    width: f64,
    height: f64,
    edges: [Joint; 4],
    label: &'static str,
    key: &'static str,
    origin: P,
}

impl Panel {
    fn new(width: f64, height: f64, edges: [Joint; 4], label: &'static str, key: &'static str) -> Self {
        Self { width, height, edges, label, key, origin: P::new(0.0, 0.0) }
    }

    fn outline(&self, p: &FingerBoxParams) -> PathData {
        let P { x, y } = self.origin;
        let (w, h) = (self.width, self.height);
        let half_kerf = p.kerf / 2.0;
        // The tab edge starts at the inner face of the sheet it mates with.
        // The slot edge starts at the outer face, filling the seam between tabs.
        let [bottom, right, top, left] = self.edges.map(|joint| if joint == Joint::Tab { p.thickness } else { 0.0 });
        let mut pts = Vec::new();
        for (start, direction, len, joint, inset) in [
            (P::new(x, y + bottom), P::new(1.0, 0.0), w, self.edges[0], left),
            (P::new(x + w - right, y), P::new(0.0, 1.0), h, self.edges[1], bottom),
            (P::new(x + w, y + h - top), P::new(-1.0, 0.0), w, self.edges[2], right),
            (P::new(x + left, y + h), P::new(0.0, -1.0), h, self.edges[3], top),
        ] {
            let point = |d: f64, off: f64| {
                let outward = off + half_kerf;
                P::new(start.x + direction.x * d + direction.y * outward, start.y + direction.y * d - direction.x * outward)
            };
            pts.push(point(inset - half_kerf, 0.0));
            let (depth, extra) = match joint {
                Joint::Flat => continue,
                Joint::Tab => (p.thickness, half_kerf),
                Joint::Slot => (-p.thickness, -half_kerf),
            };
            let n = p.fingers(len);
            let pitch = len / n as f64;
            // Leave both corners flat. Active spans are symmetric under edge reversal.
            for i in (1..n - 1).step_by(2) {
                let a = i as f64 * pitch - extra;
                let b = (i + 1) as f64 * pitch + extra;
                pts.extend([point(a, 0.0), point(a, depth), point(b, depth), point(b, 0.0)]);
            }
        }
        closed(pts)
    }
}

impl FingerBoxParams {
    fn fingers(&self, edge: f64) -> usize {
        let pairs = (edge / self.finger_width / 2.0).floor().max(1.0);
        (pairs as usize).saturating_mul(2).saturating_add(1)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            [self.width, self.depth, self.height, self.thickness, self.finger_width].into_iter().all(positive),
            "box dimensions, thickness and finger width must be finite and positive"
        );
        ensure!(
            nonnegative(self.kerf) && self.kerf < self.thickness,
            "box kerf must be nonnegative and less than thickness"
        );
        ensure!(positive(self.panel_gap), "panel gap must be finite and positive");
        for edge in [self.width, self.depth, self.height] {
            let n = self.fingers(edge);
            ensure!(n <= 1001, "finger width produces too many fingers");
            ensure!(
                edge / n as f64 > self.thickness + self.kerf / 2.0,
                "box edges need room for at least three fingers and the material thickness; increase the edge or finger width, or reduce the thickness"
            );
        }
        Ok(())
    }

    fn layout(&self) -> (Vec<Panel>, (f64, f64)) {
        use Joint::{Flat, Slot, Tab};
        let (w, d, h) = (self.width, self.depth, self.height);
        let top = if self.open_top { Flat } else { Tab };
        let mut panels = vec![
            Panel::new(w, d, [Slot; 4], "Bottom", "partgen.panel_bottom"),
            Panel::new(w, h, [Tab, Slot, top, Slot], "Front", "partgen.panel_front"),
            Panel::new(w, h, [Tab, Slot, top, Slot], "Back", "partgen.panel_back"),
            Panel::new(d, h, [Tab, Tab, top, Tab], "Left", "partgen.panel_left"),
            Panel::new(d, h, [Tab, Tab, top, Tab], "Right", "partgen.panel_right"),
        ];
        if !self.open_top {
            panels.push(Panel::new(w, d, [Slot; 4], "Top", "partgen.panel_top"));
        }
        let (mut width, mut y) = (0.0_f64, 0.0);
        for row in panels.chunks_mut(3) {
            let (mut x, mut height) = (0.0, 0.0_f64);
            for p in row {
                p.origin = P::new(x + self.kerf / 2.0, y + self.kerf / 2.0);
                x += p.width + self.kerf;
                width = width.max(x);
                x += self.panel_gap;
                height = height.max(p.height + self.kerf);
            }
            y += height + self.panel_gap;
        }
        (panels, (width, y - self.panel_gap))
    }

    fn geometry(&self, tol: f64) -> Result<Geometry> {
        let mut g = Geometry::default();
        for p in self.layout().0 {
            g.cut(vec![p.outline(self)]);
            if self.include_labels {
                let center = P::new(p.origin.x + p.width / 2.0, p.origin.y + p.height / 2.0);
                let width = (p.width / 2.0).min(p.width - 2.0 * self.thickness);
                let height = (p.height / 4.0).min(p.height - 2.0 * self.thickness).min(3.5);
                g.label(&translated(p.key, p.label), center, width, height, tol)?;
            }
        }
        Ok(g)
    }
}

impl KerfGaugeParams {
    fn validate(&self) -> Result<()> {
        ensure!(
            [self.thickness, self.slot_depth, self.tab_width].into_iter().all(positive),
            "gauge thickness, slot depth and tab width must be finite and positive"
        );
        ensure!(
            nonnegative(self.kerf_min) && self.kerf_min <= self.kerf_max && self.kerf_max < self.thickness,
            "gauge kerf range must be nonnegative, in ascending order and less than thickness"
        );
        ensure!((2..=15).contains(&self.steps), "gauge needs 2 to 15 steps");
        Ok(())
    }

    fn geometry(&self, tol: f64) -> Result<Geometry> {
        let mut g = Geometry::default();
        let (w, h) = self.footprint();
        let mut pts = vec![P::new(0.0, 0.0)];
        let mut x = self.tab_width;
        let delta = (self.kerf_max - self.kerf_min) / (self.steps - 1) as f64;
        let digits = if delta == 0.0 { 2 } else { (-delta.log10()).ceil().clamp(2.0, 12.0) as usize };
        let digits = (digits..=12)
            .find(|&d| {
                let scale = 10_f64.powi(d as i32);
                [self.kerf_min, self.kerf_max].into_iter().all(|value| {
                    let scaled = value * scale;
                    (scaled - scaled.round()).abs() < 1e-7
                })
            })
            .unwrap_or(12);
        for i in 0..self.steps {
            let kerf = self.kerf_at(i);
            let slot = self.thickness - kerf;
            pts.extend([
                P::new(x, 0.0),
                P::new(x, self.slot_depth),
                P::new(x + slot, self.slot_depth),
                P::new(x + slot, 0.0),
            ]);
            if self.include_labels {
                g.label(
                    &format!("{kerf:.digits$}"),
                    P::new(x + slot / 2.0, self.slot_depth + 2.5),
                    slot + self.tab_width * 0.7,
                    2.0,
                    tol,
                )?;
            }
            x += slot + self.tab_width;
        }
        pts.extend([P::new(w, 0.0), P::new(w, h), P::new(0.0, h)]);
        g.cut(vec![closed(pts)]);
        if self.include_labels {
            g.label(
                &translated("partgen.gauge_header", "KERF (mm)"),
                P::new(w / 2.0, self.slot_depth + 9.5),
                w * 0.8,
                3.0,
                tol,
            )?;
        }
        Ok(g)
    }
}

impl SerialBatchParams {
    fn validate(&self) -> Result<()> {
        ensure!((1..=200).contains(&self.count), "serial batch needs 1 to 200 tags");
        ensure!((1..=200).contains(&self.cols), "serial batch needs 1 to 200 columns");
        ensure!(self.pad_width <= 64, "serial padding must be at most 64 digits");
        ensure!(self.start.checked_add((self.count - 1) as u32).is_some(), "serial numbers exceed the supported range");
        ensure!(
            positive(self.tag_width) && positive(self.tag_height) && nonnegative(self.gap),
            "tag dimensions must be finite and positive, and gap nonnegative"
        );
        if self.cut_tags {
            ensure!(
                nonnegative(self.corner_radius) && self.corner_radius <= self.tag_width.min(self.tag_height) / 2.0,
                "corner radius must be between zero and half the smaller tag dimension"
            );
            ensure!(
                nonnegative(self.hole_diameter)
                    && self.hole_diameter <= self.tag_height * 0.6
                    && self.hole_diameter <= self.tag_width * 0.4,
                "mounting hole must fit inside the left side of the tag"
            );
        }
        Ok(())
    }

    fn geometry(&self, tol: f64) -> Result<Geometry> {
        let mut g = Geometry::default();
        let rows = self.count.div_ceil(self.cols);
        let (w, h) = (self.tag_width, self.tag_height);
        let margin = w * 0.08;
        let radius = if self.cut_tags { self.hole_diameter / 2.0 } else { 0.0 };
        for i in 0..self.count {
            let x = (i % self.cols) as f64 * (w + self.gap);
            let y = (rows - 1 - i / self.cols) as f64 * (h + self.gap);
            let text_left = margin + 2.0 * radius + if radius > 0.0 { margin } else { 0.0 };
            g.label(
                &self.serial(i),
                P::new(x + (text_left + w - margin) / 2.0, y + h / 2.0),
                w - margin - text_left,
                (h * 0.42).min(5.0),
                tol,
            )?;
            if self.cut_tags {
                let mut paths = vec![rounded_rect(x, y, w, h, self.corner_radius, tol)];
                if radius > 0.0 {
                    let center = P::new(x + margin + radius, y + h / 2.0);
                    let n = 4 * quarter_steps(radius, tol);
                    paths.push(closed(
                        (0..n).map(|j| circle_point(center, radius, std::f64::consts::TAU * j as f64 / n as f64)).collect(),
                    ));
                }
                g.cut(paths);
            }
        }
        Ok(g)
    }
}

fn quarter_steps(radius: f64, tol: f64) -> usize {
    let sagitta = (tol / radius).min(0.25);
    let angle = 4.0 * (sagitta / 2.0).sqrt().asin();
    (std::f64::consts::FRAC_PI_2 / angle).ceil().clamp(2.0, 256.0) as usize
}

fn circle_point(center: P, radius: f64, angle: f64) -> P {
    P::new(center.x + radius * angle.cos(), center.y + radius * angle.sin())
}

fn rounded_rect(x: f64, y: f64, w: f64, h: f64, r: f64, tol: f64) -> PathData {
    if r == 0.0 {
        return rect(x, y, w, h);
    }
    let n = quarter_steps(r, tol);
    let mut pts = Vec::with_capacity(4 * (n + 1));
    for (i, center) in
        [P::new(x + w - r, y + r), P::new(x + w - r, y + h - r), P::new(x + r, y + h - r), P::new(x + r, y + r)]
            .into_iter()
            .enumerate()
    {
        for j in 0..=n {
            let angle = (i as f64 - 1.0 + j as f64 / n as f64) * std::f64::consts::FRAC_PI_2;
            let p = circle_point(center, r, angle);
            if pts.last().is_none_or(|last: &P| *last != p) {
                pts.push(p);
            }
        }
    }
    if pts.first() == pts.last() {
        pts.pop();
    }
    closed(pts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BED: (f64, f64) = (500.0, 300.0);
    const TOL: f64 = 0.05;

    fn paths_on(project: &Project, mode: LayerMode) -> Vec<PathData> {
        project
            .objects
            .iter()
            .filter(|o| project.layer(o.layer).unwrap().mode == mode)
            .flat_map(Object::world_paths)
            .collect()
    }

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-8, "{a} != {b}");
    }

    #[test]
    fn finger_box_panel_counts_and_footprint() {
        let mut p = PartParams::default();
        for open in [false, true] {
            p.finger_box.open_top = open;
            let mut project = Project::default();
            let ids = generate(&mut project, &p, BED, TOL).unwrap();
            let cuts = paths_on(&project, LayerMode::Line);
            let count = if open { 5 } else { 6 };
            assert_eq!(cuts.len(), count);
            assert!(cuts.iter().all(|path| path.closed && path.pts.len() > 4));
            assert_eq!(project.layers.iter().map(|l| l.mode).collect::<Vec<_>>(), [LayerMode::Fill, LayerMode::Line]);
            assert_eq!(ids.len(), count * 2);
            let b = project.bbox_of(&ids);
            assert_eq!(b.min, p.origin());
            near(b.width(), p.footprint().0);
            near(b.height(), p.footprint().1);
            let panels = p.finger_box.layout().0;
            for a in 0..panels.len() {
                for b in a + 1..panels.len() {
                    let a = project.objects[count + a].bbox();
                    let b = project.objects[count + b].bbox();
                    assert!(
                        a.max.x + p.finger_box.panel_gap <= b.min.x + 1e-8
                            || a.max.y + p.finger_box.panel_gap <= b.min.y + 1e-8
                    );
                }
            }
        }
    }

    #[test]
    fn finger_joints_are_centered_and_kerf_compensated() {
        use Joint::{Flat, Slot, Tab};
        let p = FingerBoxParams::default();
        let n = p.fingers(p.width);
        assert!(n >= 3 && n % 2 == 1);
        let pitch = p.width / n as f64;
        let edge = |j| Panel::new(p.width, p.height, [j, Flat, Flat, Flat], "", "").outline(&p).pts;
        let (tabs, slots) = (edge(Tab), edge(Slot));
        for (i, (tab, slot)) in tabs[1..].as_chunks::<4>().0.iter().zip(slots[1..].as_chunks::<4>().0).enumerate() {
            let center = (2.0 * i as f64 + 1.5) * pitch;
            near((tab[2].x + tab[1].x) / 2.0, center);
            near((slot[2].x + slot[1].x) / 2.0, center);
            near(tab[2].x - tab[1].x, pitch + p.kerf);
            near(slot[2].x - slot[1].x, pitch - p.kerf);
            near(tab[2].y - tab[0].y, -p.thickness);
            near(slot[2].y - slot[0].y, p.thickness);
        }
        let panels = p.layout().0;
        for (a, b) in [
            ((0, 0), (1, 0)),
            ((0, 2), (2, 0)),
            ((0, 3), (3, 0)),
            ((0, 1), (4, 0)),
            ((1, 3), (3, 1)),
            ((1, 1), (4, 3)),
            ((2, 1), (3, 3)),
            ((2, 3), (4, 1)),
            ((5, 0), (1, 2)),
            ((5, 2), (2, 2)),
            ((5, 3), (3, 2)),
            ((5, 1), (4, 2)),
        ] {
            let (pa, pb) = (&panels[a.0], &panels[b.0]);
            assert!(matches!((pa.edges[a.1], pb.edges[b.1]), (Tab, Slot) | (Slot, Tab)));
            let len = |p: &Panel, edge: usize| if edge.is_multiple_of(2) { p.width } else { p.height };
            near(len(pa, a.1), len(pb, b.1));
        }
    }

    #[test]
    fn box_kerf_expands_panel_bounds_and_offsets_slot_bottoms() {
        use Joint::{Flat, Slot};
        let mut p = FingerBoxParams { kerf: 0.0, ..FingerBoxParams::default() };
        let panel = Panel::new(p.width, p.height, [Slot, Flat, Flat, Flat], "", "");
        let nominal = panel.outline(&p);
        p.kerf = 0.4;
        let compensated = panel.outline(&p);
        let nominal_bounds = crate::geom::BBox::of_points(&nominal.pts);
        let compensated_bounds = crate::geom::BBox::of_points(&compensated.pts);
        near(compensated_bounds.width() - nominal_bounds.width(), p.kerf);
        near(compensated_bounds.height() - nominal_bounds.height(), p.kerf);
        near(compensated.pts[2].y - nominal.pts[2].y, -p.kerf / 2.0);
    }

    #[test]
    fn invalid_box_dimensions_and_kerf_are_rejected() {
        let mut p = PartParams::default();
        let mut project = Project::default();
        p.finger_box.width = f64::NAN;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("dimensions"));
        p.finger_box.width = 80.0;
        p.finger_box.kerf = p.finger_box.thickness;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("kerf"));
        assert!(project.objects.is_empty());
        assert!(project.layers.is_empty());
        assert_eq!(project.next_id, 0);
    }

    #[test]
    fn gauge_has_one_closed_outline_with_measured_slots_and_optional_labels() {
        let mut p = PartParams::defaults(PartKind::KerfGauge);
        for include_labels in [true, false] {
            p.kerf_gauge.include_labels = include_labels;
            let mut project = Project::default();
            let ids = generate(&mut project, &p, BED, TOL).unwrap();
            let cuts = paths_on(&project, LayerMode::Line);
            let gauge = &p.kerf_gauge;
            assert_eq!(cuts.len(), 1);
            assert!(cuts[0].closed);
            assert_eq!(cuts[0].pts.len(), 4 + 4 * gauge.steps);
            for (i, slot) in cuts[0].pts[1..].as_chunks::<4>().0.iter().enumerate() {
                let kerf = gauge.kerf_min + (gauge.kerf_max - gauge.kerf_min) * i as f64 / (gauge.steps - 1) as f64;
                near(slot[2].x - slot[1].x, gauge.thickness - kerf);
                near(slot[1].y - slot[0].y, gauge.slot_depth);
            }
            assert_eq!(ids.len(), 1 + if include_labels { gauge.steps + 1 } else { 0 });
            assert_eq!(paths_on(&project, LayerMode::Fill).is_empty(), !include_labels);
        }
    }

    #[test]
    fn invalid_gauge_parameters_are_rejected() {
        let mut p = PartParams::defaults(PartKind::KerfGauge);
        let mut project = Project::default();
        p.kerf_gauge.kerf_max = p.kerf_gauge.thickness;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("kerf"));
        p.kerf_gauge.kerf_max = 0.3;
        p.kerf_gauge.steps = 0;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("steps"));
    }

    #[test]
    fn qr_and_barcode_engrave_closed_shapes_with_optional_border() {
        let mut p = PartParams::defaults(PartKind::QrBarcode);
        for (kind, cut_border) in [(CodeKind::Qr, true), (CodeKind::Code128, true), (CodeKind::Code128, false)] {
            p.code = CodeGenParams::defaults(kind);
            p.code.cut_border = cut_border;
            let mut project = Project::default();
            let ids = generate(&mut project, &p, BED, TOL).unwrap();
            assert_eq!(ids.len(), 2 + usize::from(cut_border));
            let ObjKind::Vector(ref code) = project.objects[0].kind else { panic!("code is not vector geometry") };
            assert!(!code.is_empty());
            assert!(code.iter().all(|path| path.closed && path.pts.len() == 4));
            let cuts = paths_on(&project, LayerMode::Line);
            assert_eq!(cuts.len(), usize::from(cut_border));
            if cut_border {
                let b = project.bbox_of(&ids);
                assert_eq!(b.min, p.origin());
                near(b.width(), p.footprint().0);
                near(b.height(), p.footprint().1);
            }
        }
    }

    #[test]
    fn small_qr_fill_interval_resolves_each_module_row() {
        let mut p = PartParams::defaults(PartKind::QrBarcode);
        p.code.size_mm = 1.0;
        p.code.include_text = false;
        let mut project = Project::default();
        generate(&mut project, &p, BED, TOL).unwrap();
        let engraving = &project.objects[0];
        let module_height = engraving.world_paths()[0].pts[2].y - engraving.world_paths()[0].pts[0].y;
        let layer = project.layers.iter().find(|layer| layer.id == engraving.layer).unwrap();
        assert_eq!(layer.mode, LayerMode::Fill);
        assert!(layer.interval >= 0.01 && layer.interval < module_height);
    }

    #[test]
    fn invalid_codes_do_not_modify_project() {
        let mut p = PartParams::defaults(PartKind::QrBarcode);
        let mut project = Project::default();
        for (kind, text, error) in
            [(CodeKind::Qr, "", "empty"), (CodeKind::Code128, "雪", "printable ASCII"), (CodeKind::Code128, "", "empty")]
        {
            p.code = CodeGenParams::defaults(kind);
            p.code.text = text.into();
            assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains(error));
        }
        assert!(project.objects.is_empty() && project.layers.is_empty());
    }

    #[test]
    fn batch_serials_engrave_and_cut_the_expected_number_of_tags() {
        let mut p = PartParams::defaults(PartKind::SerialBatch);
        p.serial_batch.prefix = "<A&".into();
        p.serial_batch.suffix = ">".into();
        p.serial_batch.start = 98;
        p.serial_batch.count = 5;
        for (cut_tags, hole_diameter) in [(true, 3.0), (true, 0.0), (false, 3.0)] {
            p.serial_batch.cut_tags = cut_tags;
            p.serial_batch.hole_diameter = hole_diameter;
            let mut project = Project::default();
            let ids = generate(&mut project, &p, BED, TOL).unwrap();
            let n = p.serial_batch.count;
            assert_eq!(p.serial_batch.serial(0), "<A&0098>");
            assert_eq!(p.serial_batch.serial(2), "<A&0100>");
            assert_eq!(ids.len(), n * if cut_tags { 2 } else { 1 });
            assert_eq!(project.layers.len(), if cut_tags { 2 } else { 1 });
            for o in &project.objects[n..] {
                let paths = o.world_paths();
                assert_eq!(paths.len(), 1 + usize::from(hole_diameter > 0.0));
                assert!(paths.iter().all(|path| path.closed));
                assert!(paths[0].pts.len() > 4);
                if hole_diameter > 0.0 {
                    near(paths[1].pts[0].x - paths[1].pts[paths[1].pts.len() / 2].x, hole_diameter);
                }
            }
        }
    }

    #[test]
    fn invalid_batch_count_and_overflow_are_rejected() {
        let mut p = PartParams::defaults(PartKind::SerialBatch);
        let mut project = Project::default();
        p.serial_batch.count = 0;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("tags"));
        p.serial_batch.count = 2;
        p.serial_batch.start = u32::MAX;
        assert!(generate(&mut project, &p, BED, TOL).unwrap_err().to_string().contains("supported range"));
    }

    #[test]
    fn automatic_placement_reserves_overscan_only_for_engraving() {
        let mut p = PartParams::defaults(PartKind::KerfGauge);
        let (w, h) = p.footprint();
        let bed = (w + 18.0, h);
        for x in [0.0, bed.0 - w] {
            p.set_origin(P::new(x, 0.0));
            for include_labels in [true, false] {
                p.kerf_gauge.include_labels = include_labels;
                let mut project = Project::default();
                let added = add_part(&mut project, &p, bed, TOL, true).unwrap();
                assert_eq!(added.moved, include_labels);
                if let Some(layer) = project.layers.iter().find(|layer| layer.mode == LayerMode::Fill) {
                    assert!(added.origin.x >= layer.overscan);
                    assert!(added.origin.x + w + layer.overscan <= bed.0 + 1e-9);
                } else {
                    assert_eq!(added.origin, p.origin());
                }
            }
        }
        p.kerf_gauge.include_labels = true;
        let mut project = Project::default();
        assert!(add_part(&mut project, &p, (w, h), TOL, true).unwrap_err().to_string().contains("no free space"));
        assert!(project.objects.is_empty() && project.layers.is_empty());
    }

    #[test]
    fn automatic_placement_moves_an_overlapping_part_and_reports_no_space() {
        let mut p = PartParams::defaults(PartKind::SerialBatch);
        p.serial_batch.count = 1;
        p.set_origin(P::new(3.0, 5.0));
        let mut project = Project::default();
        let first = add_part(&mut project, &p, BED, TOL, true).unwrap();
        assert!(!first.moved);
        assert_eq!(first.origin, p.origin());
        let second = add_part(&mut project, &p, BED, TOL, true).unwrap();
        assert!(second.moved);
        let a = project.bbox_of(&first.ids);
        let b = project.bbox_of(&second.ids);
        assert!(b.min.x > a.max.x || b.min.y > a.max.y || b.max.x < a.min.x || b.max.y < a.min.y);
        let before = project.next_id;
        assert!(add_part(&mut project, &p, p.footprint(), TOL, true).unwrap_err().to_string().contains("no free space"));
        assert_eq!(project.next_id, before);
    }
}
