//! Project data model: layers ("cuts"), objects and machine settings.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::geom::{Affine, BBox, P};

/// Palette shown at the bottom of the window. Clicking a swatch moves the
/// selection to the layer with that colour (creating it if needed).
pub const PALETTE: [[u8; 3]; 20] = [
    [0, 0, 0],
    [0, 0, 255],
    [255, 0, 0],
    [0, 160, 0],
    [208, 160, 0],
    [255, 0, 255],
    [0, 192, 192],
    [255, 128, 0],
    [128, 0, 192],
    [96, 96, 96],
    [0, 96, 160],
    [160, 64, 64],
    [96, 128, 0],
    [192, 128, 192],
    [0, 128, 96],
    [128, 96, 0],
    [64, 64, 160],
    [255, 96, 128],
    [128, 192, 255],
    [160, 160, 160],
];

/// Line mode: where a closed contour starts (and ends).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Seam {
    /// The point on the outline nearest to where the head is.
    #[default]
    Nearest,
    /// The vertex nearest the contour's lower-left bounding-box corner, moved
    /// off a sharp corner onto the adjacent edge: same seam spot on every part.
    LowerLeft,
}

impl Seam {
    pub const ALL: [Seam; 2] = [Seam::Nearest, Seam::LowerLeft];
    pub fn label(self) -> &'static str {
        match self {
            Seam::Nearest => "Nearest",
            Seam::LowerLeft => "Lower-left",
        }
    }
}

/// Line mode: shape of the lead-in move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeadKind {
    /// Straight line, perpendicular to the contour at the seam.
    #[default]
    Straight,
    /// Quarter circle that joins the contour tangentially.
    Arc,
}

impl LeadKind {
    pub const ALL: [LeadKind; 2] = [LeadKind::Straight, LeadKind::Arc];
    pub fn label(self) -> &'static str {
        match self {
            LeadKind::Straight => "Straight",
            LeadKind::Arc => "Arc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerMode {
    /// Cut along the vector outlines with constant power (M3). Shown as "Cut";
    /// keeps the serialised name `Line` so existing projects still load.
    Line,
    /// Mark / score along the vector outlines with dynamic power (M4).
    Mark,
    /// Scan-line fill the inside of closed shapes (vector engrave).
    Fill,
    /// Raster engrave bitmap images.
    Image,
}

impl LayerMode {
    pub const ALL: [LayerMode; 4] = [LayerMode::Line, LayerMode::Mark, LayerMode::Fill, LayerMode::Image];
    pub fn label(self) -> &'static str {
        match self {
            LayerMode::Line => "Cut",
            LayerMode::Mark => "Mark",
            LayerMode::Fill => "Fill",
            LayerMode::Image => "Image",
        }
    }
    /// Position in the job, earliest first: Image / Fill (engraving) run first,
    /// then Mark (scoring), then Cut last so the part is still held in place
    /// while everything else is burnt.
    pub fn run_order(self) -> u8 {
        match self {
            LayerMode::Image | LayerMode::Fill => 0,
            LayerMode::Mark => 1,
            LayerMode::Line => 2,
        }
    }
    /// Cut or Mark: follows the vector outlines instead of scanning.
    pub fn is_path(self) -> bool {
        matches!(self, LayerMode::Line | LayerMode::Mark)
    }
    /// Cut runs with constant power (M3); Mark, Fill and Image with dynamic power (M4).
    pub fn constant_power(self) -> bool {
        self == LayerMode::Line
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dither {
    Threshold,
    FloydSteinberg,
    Grayscale,
}

impl Dither {
    pub const ALL: [Dither; 3] = [Dither::Threshold, Dither::FloydSteinberg, Dither::Grayscale];
    pub fn label(self) -> &'static str {
        match self {
            Dither::Threshold => "Threshold",
            Dither::FloydSteinberg => "Floyd-Steinberg",
            Dither::Grayscale => "Grayscale",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer {
    pub id: u32,
    pub name: String,
    pub color: [u8; 3],
    pub mode: LayerMode,
    /// SVG paint mode, independent of the editable output mode. Missing in legacy projects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) svg_mode: Option<LayerMode>,
    /// mm/min
    pub speed: f64,
    /// Max power, percent.
    pub power: f64,
    /// Min power, percent (used by grayscale images).
    pub min_power: f64,
    pub passes: u32,
    pub output: bool,
    pub visible: bool,
    pub air_assist: bool,
    /// Fill / image line interval in mm.
    pub interval: f64,
    pub bidirectional: bool,
    pub overscan: f64,
    pub dither: Dither,
    /// Threshold (0..255) for Threshold dither.
    pub threshold: u8,
    /// Invert image (engrave light areas).
    pub invert: bool,
    /// Fill layers: direction of the scan lines in degrees, counter-clockwise from +X
    /// (0 = horizontal rows, 90 = vertical columns).
    #[serde(default)]
    pub scan_angle: f64,
    /// Fill layers: add a second full pass at `scan_angle + 90`.
    #[serde(default)]
    pub crosshatch: bool,
    #[serde(default)]
    pub fill_individually: bool,
    /// Line mode: kerf compensation in mm. Positive moves outer contours outward
    /// and holes inward (parts come out to size); negative does the reverse.
    /// Outer vs hole follows nesting depth (even = outer). Open paths are not changed.
    pub kerf_offset: f64,
    /// Line mode: union overlapping closed contours before cutting, so shared
    /// edges and overlaps are cut once (see `weld::weld_layer`).
    pub weld: bool,
    /// Line mode: number of holding tabs (laser-off gaps) per closed outer contour.
    /// 0 = no tabs. Holes and open paths never get tabs.
    pub tab_count: u32,
    /// Line mode: length of each tab along the contour, mm.
    pub tab_width: f64,
    /// Line mode: leave tabs only on the last pass (earlier passes cut through them,
    /// making thinner tabs). Default false = tabs on every pass.
    pub tabs_on_last_passes_only: bool,
    /// Line mode: seam (start point) of closed contours.
    #[serde(default)]
    pub seam: Seam,
    /// Line mode: lead-in length in mm (0 = off). Closed contours start burning
    /// this far out in the scrap (outside outer contours, inside holes), so the
    /// pierce mark is not on the part. Shortened or dropped where it would not fit.
    #[serde(default)]
    pub lead_in: f64,
    #[serde(default)]
    pub lead_in_kind: LeadKind,
    /// Line mode: overcut in mm (0 = off): keep cutting this far past the seam
    /// after closing a contour, so the start and end of the cut overlap.
    #[serde(default)]
    pub overcut: f64,
    /// Number of the material test this layer belongs to (1, 2, ...), set by the
    /// material test generator. Lets several tests live in one project, each
    /// with its own layers. Missing in older projects and in ordinary layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_group: Option<u32>,
}

impl Default for Layer {
    fn default() -> Self {
        Layer {
            id: 0,
            name: String::new(),
            color: [0, 0, 0],
            mode: LayerMode::Line,
            svg_mode: None,
            speed: 600.0,
            power: 60.0,
            min_power: 0.0,
            passes: 1,
            output: true,
            visible: true,
            air_assist: true,
            interval: 0.1,
            bidirectional: true,
            overscan: 2.5,
            dither: Dither::FloydSteinberg,
            threshold: 128,
            invert: false,
            scan_angle: 0.0,
            crosshatch: false,
            fill_individually: false,
            kerf_offset: 0.0,
            weld: false,
            tab_count: 0,
            tab_width: 2.0,
            tabs_on_last_passes_only: false,
            seam: Seam::Nearest,
            lead_in: 0.0,
            lead_in_kind: LeadKind::Straight,
            overcut: 0.0,
            test_group: None,
        }
    }
}

impl Layer {
    pub fn with_mode(id: u32, color: [u8; 3], mode: LayerMode) -> Self {
        let mut l = Layer { id, color, mode, svg_mode: Some(mode), name: format!("C{:02}", id), ..Default::default() };
        match mode {
            LayerMode::Line => {
                l.speed = 600.0;
                l.power = 60.0;
            }
            LayerMode::Mark => {
                l.speed = 3000.0;
                l.power = 20.0;
            }
            LayerMode::Fill => {
                l.speed = 6000.0;
                l.power = 25.0;
            }
            LayerMode::Image => {
                l.speed = 6000.0;
                l.power = 30.0;
                l.min_power = 5.0;
            }
        }
        l
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathData {
    pub pts: Vec<P>,
    pub closed: bool,
}

/// Grayscale + alpha bitmap. Local object space is the
/// unit square [0,1]x[0,1] with (0,0) at the bottom-left of the picture.
#[derive(Clone, Debug)]
pub struct RasterImage {
    pub width: u32,
    pub height: u32,
    pub luma: Vec<u8>,
    pub alpha: Vec<u8>,
    /// SVG clip contours in the image's unit-square coordinates.
    pub clip: Option<Vec<Vec<P>>>,
}

fn composite_luma_on_white(luma: u8, alpha: u8) -> u8 {
    if alpha == 255 {
        return luma;
    }
    let a = alpha as f64 / 255.0;
    (luma as f64 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8
}

impl RasterImage {
    pub fn new(width: u32, height: u32, luma: Vec<u8>) -> Self {
        let alpha = vec![255; luma.len()];
        Self { width, height, luma, alpha, clip: None }
    }

    pub fn with_alpha(width: u32, height: u32, luma: Vec<u8>, alpha: Vec<u8>) -> Self {
        debug_assert_eq!(luma.len(), alpha.len());
        Self { width, height, luma, alpha, clip: None }
    }

    pub fn has_transparency(&self) -> bool {
        self.alpha.iter().any(|&a| a < 255)
    }

    /// Nearest-neighbour `(luma, alpha)` sample at unit-square coords (u right, v up). None outside.
    pub fn sample_luma_alpha(&self, u: f64, v: f64) -> Option<(u8, u8)> {
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) || self.width == 0 || self.height == 0 {
            return None;
        }
        let x = ((u * self.width as f64) as u32).min(self.width - 1);
        let y = (((1.0 - v) * self.height as f64) as u32).min(self.height - 1);
        let idx = (y * self.width + x) as usize;
        Some((self.luma[idx], self.alpha[idx]))
    }

    /// Nearest-neighbour luma sample (composited onto white) at unit-square coords (u right, v up). None outside.
    pub fn sample(&self, u: f64, v: f64) -> Option<u8> {
        self.sample_luma_alpha(u, v).map(|(l, a)| composite_luma_on_white(l, a))
    }

    /// Encode as PNG (grayscale when fully opaque, grayscale+alpha otherwise).
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let mut png = Vec::new();
        if self.has_transparency() {
            let mut la = Vec::with_capacity(self.luma.len() * 2);
            for (&l, &a) in self.luma.iter().zip(&self.alpha) {
                la.push(l);
                la.push(a);
            }
            let img = image::GrayAlphaImage::from_raw(self.width, self.height, la)
                .ok_or_else(|| "bad image buffer".to_string())?;
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
        } else {
            let img = image::GrayImage::from_raw(self.width, self.height, self.luma.clone())
                .ok_or_else(|| "bad image buffer".to_string())?;
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
        }
        Ok(png)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredRaster {
    Png(String),
    Clipped { png: String, clip: Vec<Vec<P>> },
}

impl Serialize for RasterImage {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine;
        let png = self.to_png_bytes().map_err(serde::ser::Error::custom)?;
        let png = base64::engine::general_purpose::STANDARD.encode(png);
        match &self.clip {
            Some(clip) => StoredRaster::Clipped { png, clip: clip.clone() },
            None => StoredRaster::Png(png),
        }.serialize(s)
    }
}

impl<'de> Deserialize<'de> for RasterImage {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine;
        let (png, clip) = match StoredRaster::deserialize(d)? {
            StoredRaster::Png(png) => (png, None),
            StoredRaster::Clipped { png, clip } => (png, Some(clip)),
        };
        let bytes = base64::engine::general_purpose::STANDARD.decode(png).map_err(serde::de::Error::custom)?;
        let img = image::load_from_memory(&bytes).map_err(serde::de::Error::custom)?.to_luma_alpha8();
        let (width, height) = img.dimensions();
        let n = (width as usize).saturating_mul(height as usize);
        let mut luma = Vec::with_capacity(n);
        let mut alpha = Vec::with_capacity(n);
        for p in img.pixels() {
            luma.push(p.0[0]);
            alpha.push(p.0[1]);
        }
        Ok(RasterImage { width, height, luma, alpha, clip })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ObjKind {
    Vector(Vec<PathData>),
    Image(Arc<RasterImage>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Object {
    pub id: u64,
    pub layer: u32,
    pub transform: Affine,
    pub kind: ObjKind,
    /// Whether Fill uses nonzero winding within this object's contours.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nonzero_fill: bool,
    /// Set for objects that came from the linked SVG file: their transform as imported,
    /// so a reload can re-apply whatever move/scale the user did in RigelCut.
    #[serde(default)]
    pub link_base: Option<Affine>,
}

impl Object {
    /// Paths in world (mm) coordinates.
    pub fn world_paths(&self) -> Vec<PathData> {
        match &self.kind {
            ObjKind::Vector(paths) => paths
                .iter()
                .map(|p| PathData { pts: p.pts.iter().map(|q| self.transform.apply(*q)).collect(), closed: p.closed })
                .collect(),
            ObjKind::Image(_) => Vec::new(),
        }
    }

    /// Corners of an image object in world space (bl, br, tr, tl).
    pub fn image_corners(&self) -> [P; 4] {
        let t = &self.transform;
        [t.apply(P::new(0.0, 0.0)), t.apply(P::new(1.0, 0.0)), t.apply(P::new(1.0, 1.0)), t.apply(P::new(0.0, 1.0))]
    }

    pub fn bbox(&self) -> BBox {
        let mut b = BBox::empty();
        match &self.kind {
            ObjKind::Vector(paths) => {
                for p in paths {
                    for q in &p.pts {
                        b.add(self.transform.apply(*q));
                    }
                }
            }
            ObjKind::Image(_) => {
                for c in self.image_corners() {
                    b.add(c);
                }
            }
        }
        b
    }

    fn output_image_clip_points(&self) -> Option<impl Iterator<Item = P> + '_> {
        let ObjKind::Image(img) = &self.kind else { return None };
        Some(img.clip.as_ref()?.iter().flatten().map(|p| self.transform.apply(*p)))
    }

    pub(crate) fn output_bbox(&self) -> BBox {
        let Some(clip) = self.output_image_clip_points() else { return self.bbox() };
        let mut b = BBox::empty();
        for p in clip {
            b.add(p);
        }
        b
    }

    fn extend_output_points(&self, points: &mut Vec<P>) {
        match &self.kind {
            ObjKind::Vector(paths) => points.extend(paths.iter().flat_map(|path| {
                path.pts.iter().map(|&p| self.transform.apply(p))
            })),
            ObjKind::Image(_) => match self.output_image_clip_points() {
                Some(clip) => points.extend(clip),
                None => points.extend(self.image_corners()),
            },
        }
    }
}

pub type LinkedFileStamp = (i128, u64);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Project {
    pub layers: Vec<Layer>,
    pub objects: Vec<Object>,
    pub next_id: u64,
    /// SVG file that is live-linked (edited in Inkscape, reloaded on save).
    #[serde(default)]
    pub linked_file: Option<std::path::PathBuf>,
    /// Modification time (Unix nanoseconds) and size at the last successful linked import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_file_stamp: Option<LinkedFileStamp>,
    /// Objects from the last linked import in source order, with SVG IDs when available.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_source_ids: Vec<(u64, Option<String>)>,
}

impl Project {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn layer(&self, id: u32) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }

    pub fn layer_mut(&mut self, id: u32) -> Option<&mut Layer> {
        self.layers.iter_mut().find(|l| l.id == id)
    }

    /// Find a layer by exact colour and output mode, or create one.
    pub fn layer_for_color(&mut self, color: [u8; 3], mode: LayerMode) -> u32 {
        self.layers.iter().find(|l| l.color == color && l.mode == mode).map(|l| l.id).unwrap_or_else(|| self.add_color_layer(color, mode))
    }

    pub fn layer_for_svg_color(&mut self, color: [u8; 3], mode: LayerMode, source_layer: Option<u32>) -> u32 {
        if let Some(l) = self
            .layers
            .iter_mut()
            .filter(|l| {
                l.color == color
                    && match l.svg_mode {
                        Some(LayerMode::Mark) => mode == LayerMode::Line && source_layer == Some(l.id),
                        Some(source) => source == mode,
                        None => l.mode != LayerMode::Image,
                    }
            })
            .min_by_key(|l| {
                let source = l.svg_mode;
                let same_mark_layer = source_layer == Some(l.id)
                    && (l.mode == LayerMode::Mark || source == Some(LayerMode::Mark));
                (!same_mark_layer, source.is_none(), l.mode != mode)
            })
        {
            l.svg_mode.get_or_insert(mode);
            return l.id;
        }
        self.add_color_layer(color, mode)
    }

    /// Add a new layer with a given name (e.g. imported from a DXF layer).
    pub fn add_named_layer(&mut self, name: &str, color: [u8; 3], mode: LayerMode) -> u32 {
        let id = self.add_color_layer(color, mode);
        if let Some(l) = self.layer_mut(id) {
            l.name = name.to_string();
        }
        id
    }

    fn add_color_layer(&mut self, color: [u8; 3], mode: LayerMode) -> u32 {
        let id = self.layers.iter().map(|l| l.id + 1).max().unwrap_or(0);
        let mut layer = Layer::with_mode(id, color, mode);
        // White usually means "background / knock-out" in artwork: don't burn it by default.
        let luma = 0.299 * color[0] as f64 + 0.587 * color[1] as f64 + 0.114 * color[2] as f64;
        if mode != LayerMode::Image && luma >= 240.0 {
            layer.output = false;
        }
        self.layers.push(layer);
        id
    }

    pub fn bbox_of<'a>(&'a self, ids: impl IntoIterator<Item = &'a u64>) -> BBox {
        // One pass over the objects instead of a linear search per id (O(n + k), not O(n * k)).
        let ids: std::collections::HashSet<u64> = ids.into_iter().copied().collect();
        let mut b = BBox::empty();
        if ids.is_empty() {
            return b;
        }
        for o in self.objects.iter().filter(|o| ids.contains(&o.id)) {
            b.union(&o.bbox());
        }
        b
    }

    /// Bounds of the selected geometry after clipping, regardless of layer output settings.
    pub fn selection_output_bbox(&self, ids: &BTreeSet<u64>) -> BBox {
        let mut b = BBox::empty();
        for o in self.objects.iter().filter(|o| ids.contains(&o.id)) {
            b.union(&o.output_bbox());
        }
        b
    }

    /// Points of the selected geometry after clipping, regardless of layer output settings.
    pub fn selection_output_points(&self, ids: &BTreeSet<u64>) -> Vec<P> {
        let mut points = Vec::new();
        for o in self.objects.iter().filter(|o| ids.contains(&o.id)) {
            o.extend_output_points(&mut points);
        }
        points
    }

    /// Every point of the output geometry in world coordinates: vector
    /// vertices plus each image's visible outline (used for hull framing).
    pub fn output_points(&self) -> Vec<P> {
        let mut pts = Vec::new();
        for o in &self.objects {
            if !self.layer(o.layer).is_some_and(|l| l.output) {
                continue;
            }
            o.extend_output_points(&mut pts);
        }
        pts
    }

    /// Bounding box of everything that will be output.
    pub fn output_bbox(&self) -> BBox {
        let mut b = BBox::empty();
        for o in &self.objects {
            if self.layer(o.layer).is_some_and(|l| l.output) {
                b.union(&o.output_bbox());
            }
        }
        b
    }

    /// After an import appended layers at `layers[first_new..]`, move each of
    /// them to its place in the job order (Image/Fill, then Mark, then Cut; see
    /// [`LayerMode::run_order`]). A new layer goes right after the last layer
    /// that runs no later than it (the top of the list if none does), so layers
    /// that were already there never move and new layers of one kind keep their
    /// import order. Layer ids are untouched, so objects keep their layer.
    pub fn place_new_layers(&mut self, first_new: usize) {
        if first_new >= self.layers.len() {
            return;
        }
        for layer in self.layers.split_off(first_new) {
            let rank = layer.mode.run_order();
            let at = self.layers.iter().rposition(|l| l.mode.run_order() <= rank).map_or(0, |i| i + 1);
            self.layers.insert(at, layer);
        }
    }

    /// Remove layers with no objects.
    pub fn prune_layers(&mut self) {
        let used: std::collections::HashSet<u32> = self.objects.iter().map(|o| o.layer).collect();
        self.layers.retain(|l| used.contains(&l.id));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartFrom {
    /// Coordinates in the job are machine work coordinates (G54).
    Absolute,
    /// The job's [`StartAnchor`] point is placed at the current laser position.
    CurrentPosition,
}

/// Which corner of the bed the machine's (0, 0) is at. RigelCut's canvas, objects and
/// "bed coordinates" always have (0, 0) at the bottom-left (front-left) with +X to the
/// right and +Y up (towards the back); this only changes how bed coordinates map to the
/// controller's coordinates (machine/work coords with positive X/Y pointing *into* the
/// bed from the origin corner). `BottomLeft` is the identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MachineOrigin {
    /// Front-left: the classic layout; X to the right, Y towards the back.
    #[default]
    BottomLeft,
    /// Back-left: Y grows towards the front.
    TopLeft,
    /// Front-right: X grows towards the left.
    BottomRight,
    /// Back-right: X grows towards the left, Y towards the front.
    TopRight,
}

impl MachineOrigin {
    /// (machine X is mirrored, machine Y is mirrored) relative to bed coordinates.
    pub fn flips(self) -> (bool, bool) {
        match self {
            MachineOrigin::BottomLeft => (false, false),
            MachineOrigin::TopLeft => (false, true),
            MachineOrigin::BottomRight => (true, false),
            MachineOrigin::TopRight => (true, true),
        }
    }

    /// Exactly one axis is mirrored: arc directions (G2/G3) swap.
    pub fn mirrors(self) -> bool {
        let (fx, fy) = self.flips();
        fx != fy
    }

    pub fn label(self) -> &'static str {
        match self {
            MachineOrigin::BottomLeft => "Front-left",
            MachineOrigin::TopLeft => "Back-left",
            MachineOrigin::BottomRight => "Front-right",
            MachineOrigin::TopRight => "Back-right",
        }
    }

    /// Bed point (bottom-left based, +Y up) -> machine coordinates. The map is its own inverse
    /// with the same bed size, see [`MachineOrigin::to_bed`].
    pub fn to_machine(self, p: P, bed: (f64, f64)) -> P {
        let (fx, fy) = self.flips();
        P::new(if fx { bed.0 - p.x } else { p.x }, if fy { bed.1 - p.y } else { p.y })
    }

    /// Machine coordinates -> bed point.
    pub fn to_bed(self, p: P, bed: (f64, f64)) -> P {
        self.to_machine(p, bed)
    }

    /// Axis-aligned box in machine coordinates covering `b` (a bed box).
    pub fn bbox_to_machine(self, b: &BBox, bed: (f64, f64)) -> BBox {
        if self == MachineOrigin::BottomLeft || b.is_empty() {
            return *b;
        }
        BBox::of_points(&[self.to_machine(b.min, bed), self.to_machine(b.max, bed)])
    }

    /// Machine-space jog delta for a move of `right` / `up` mm on screen (bed space,
    /// +up = towards the back of the machine).
    pub fn jog_vector(self, right: f64, up: f64) -> (f64, f64) {
        let (fx, fy) = self.flips();
        (if fx { -right } else { right }, if fy { -up } else { up })
    }
}

/// Which point of the job's bounding box sits at the laser head when starting
/// from the current position. Y points up, so `Bottom*` is the front (min Y).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartAnchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    /// Behaviour before anchors existed: the bbox minimum corner.
    #[default]
    BottomLeft,
    Bottom,
    BottomRight,
}

impl StartAnchor {
    /// Row-major 3×3 grid as seen on screen (top row first).
    pub const GRID: [StartAnchor; 9] = [
        StartAnchor::TopLeft,
        StartAnchor::Top,
        StartAnchor::TopRight,
        StartAnchor::Left,
        StartAnchor::Center,
        StartAnchor::Right,
        StartAnchor::BottomLeft,
        StartAnchor::Bottom,
        StartAnchor::BottomRight,
    ];

    /// Fractions (fx, fy) of the bbox width/height, 0 = min, 1 = max.
    pub fn fractions(self) -> (f64, f64) {
        let i = Self::GRID.iter().position(|a| *a == self).unwrap_or(6);
        let fx = (i % 3) as f64 * 0.5;
        let fy = 1.0 - (i / 3) as f64 * 0.5;
        (fx, fy)
    }

    pub fn label(self) -> &'static str {
        match self {
            StartAnchor::TopLeft => "top left",
            StartAnchor::Top => "top centre",
            StartAnchor::TopRight => "top right",
            StartAnchor::Left => "middle left",
            StartAnchor::Center => "centre",
            StartAnchor::Right => "middle right",
            StartAnchor::BottomLeft => "bottom left",
            StartAnchor::Bottom => "bottom centre",
            StartAnchor::BottomRight => "bottom right",
        }
    }
}

/// Outline traced by "Frame".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FrameShape {
    /// Bounding box of the output (behaviour before this option existed).
    #[default]
    Box,
    /// Convex hull of all output geometry.
    Hull,
}

/// One line of the pre-start checklist as shown in the Start dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecklistEntry {
    pub label: String,
    /// Extra note, e.g. "required by layer X".
    pub hint: Option<String>,
}

/// Configurable "tick before you burn" list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checklist {
    pub enabled: bool,
    pub air_assist: bool,
    pub extraction: bool,
    pub focus: bool,
    pub lid: bool,
    pub custom: Vec<String>,
}

impl Default for Checklist {
    fn default() -> Self {
        Checklist { enabled: true, air_assist: true, extraction: true, focus: true, lid: true, custom: Vec::new() }
    }
}

impl Checklist {
    /// Items to show for a job. `air_layer` = first output layer that uses air assist.
    pub fn entries(&self, air_layer: Option<&str>) -> Vec<ChecklistEntry> {
        if !self.enabled {
            return Vec::new();
        }
        let mut v = Vec::new();
        let mut add = |on: bool, label: &str, hint: Option<String>| {
            if on {
                v.push(ChecklistEntry { label: label.into(), hint });
            }
        };
        add(self.air_assist, "Air assist on", air_layer.map(|l| format!("required by layer {l}")));
        add(self.extraction, "Extraction running", None);
        add(self.focus, "Focus set", None);
        add(self.lid, "Lid closed", None);
        for c in self.custom.iter().filter(|c| !c.trim().is_empty()) {
            add(true, c.trim(), None);
        }
        v
    }

    /// Start is allowed once every item is ticked (vacuously true for an empty list).
    pub fn can_start(entries: &[ChecklistEntry], ticks: &[bool]) -> bool {
        ticks.len() == entries.len() && ticks.iter().all(|t| *t)
    }
}

impl Project {
    /// Name of the first output layer (with objects) that has air assist enabled.
    pub fn air_assist_layer(&self) -> Option<String> {
        self.layers
            .iter()
            .find(|l| l.output && l.air_assist && self.objects.iter().any(|o| o.layer == l.id))
            .map(|l| if l.name.is_empty() { format!("#{}", l.id) } else { l.name.clone() })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub bed_width: f64,
    pub bed_height: f64,
    pub s_max: u32,
    pub baud: u32,
    pub port: String,
    pub travel_speed: f64,
    pub frame_speed: f64,
    /// Laser power while framing (0 = laser off).
    pub frame_power: f64,
    pub return_to_origin: bool,
    /// Bed corner the controller's (0, 0) is at.
    pub machine_origin: MachineOrigin,
    pub start_from: StartFrom,
    /// Job point placed at the head for [`StartFrom::CurrentPosition`].
    pub start_anchor: StartAnchor,
    /// Outline traced by "Frame".
    pub frame_shape: FrameShape,
    pub jog_step: f64,
    pub jog_feed: f64,
    /// Alignment test-fire pulse: laser power in percent of `s_max` (see `pulse.rs`).
    pub pulse_power: f64,
    /// Alignment test-fire pulse: duration in milliseconds.
    pub pulse_ms: u32,
    pub curve_tolerance: f64,
    /// Line layers: replace runs of polyline points that lie on a circle with
    /// G2/G3 arcs (within `curve_tolerance`). Off = plain G1 output.
    pub emit_arcs: bool,
    /// FluidNC WebUI port (SD upload).
    pub http_port: u16,
    /// Over WiFi: upload the job to the SD card and run it there instead of streaming.
    pub sd_upload: bool,
    /// Remembered WiFi controllers (`telnet://host[:port]`) with display labels.
    pub wifi_hosts: Vec<(String, String)>,
    /// Command used for "Edit in Inkscape".
    pub inkscape_cmd: String,
    /// Ports (serial paths / `telnet://` URLs) whose first-connection setup is done.
    pub known_machines: Vec<String>,
    #[serde(default)]
    pub setup_completed: bool,
    /// Offer to read the machine parameters from a controller the first time it is connected.
    /// Off after ticking "Don't ask for new machines" in the probe dialog.
    pub probe_new_machines: bool,
    /// Recently opened/saved/imported files, most recent first (canonical paths).
    pub recent_files: Vec<std::path::PathBuf>,
    /// Last folder used for open/import dialogs.
    pub last_open_dir: Option<std::path::PathBuf>,
    /// Last folder used for save/export dialogs.
    pub last_save_dir: Option<std::path::PathBuf>,
    /// Pre-start checklist shown in the Start confirmation.
    pub checklist: Checklist,
    /// Fill / image rows: a laser-off gap is crossed with G0 (ending the run with overscan
    /// and re-entering with overscan) instead of at engrave speed with S0 when the time
    /// estimate says that is faster. This is an extra minimum gap width in mm for that
    /// (0 = automatic, decided by the time estimate alone).
    pub rapid_gap_min: f64,
    /// Snap move / scale drags on the canvas to a grid.
    pub snap_grid: bool,
    /// Snap grid size in mm.
    pub snap_size: f64,
    /// Snap move / scale drags to the edges and centres of other objects and the bed.
    pub smart_guides: bool,
    /// UI language code (e.g. `"en"`, `"pt"`, `"fr"`, `"it"`, `"ar"`, `"ja"`, `"zh"`).
    pub language: String,
    /// Canvas-first minimal chrome (focus) mode: hides toolbar, sidebars, and palette so artwork owns the screen.
    pub minimal_chrome: bool,
    /// Whether the right sidebar (Cuts / Layers + Machine) is expanded in normal mode.
    pub show_sidebar: bool,
    /// Whether the Machine controls section inside the right sidebar is expanded.
    pub show_machine_panel: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            bed_width: 400.0,
            bed_height: 400.0,
            s_max: 1000,
            baud: 115200,
            port: if cfg!(target_os = "linux") {
                "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0".into()
            } else {
                String::new()
            },
            travel_speed: 6000.0,
            frame_speed: 3000.0,
            frame_power: 0.0,
            return_to_origin: false,
            machine_origin: MachineOrigin::BottomLeft,
            start_from: StartFrom::Absolute,
            start_anchor: StartAnchor::BottomLeft,
            frame_shape: FrameShape::Box,
            jog_step: 10.0,
            jog_feed: 3000.0,
            pulse_power: crate::pulse::DEFAULT_POWER,
            pulse_ms: crate::pulse::DEFAULT_MS,
            curve_tolerance: 0.02,
            emit_arcs: false,
            http_port: 80,
            sd_upload: true,
            wifi_hosts: Vec::new(),
            inkscape_cmd: "inkscape".into(),
            known_machines: Vec::new(),
            setup_completed: false,
            probe_new_machines: true,
            recent_files: Vec::new(),
            last_open_dir: None,
            last_save_dir: None,
            checklist: Checklist::default(),
            rapid_gap_min: 0.0,
            snap_grid: false,
            snap_size: 1.0,
            smart_guides: true,
            language: crate::i18n::Language::En.code().into(),
            minimal_chrome: false,
            show_sidebar: true,
            show_machine_panel: true,
        }
    }
}

static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);

fn resolve_atomic_target(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&current)?;
                current = if link.is_absolute() {
                    link
                } else {
                    match current.parent().filter(|p| !p.as_os_str().is_empty()) {
                        Some(dir) => dir.join(link),
                        None => link,
                    }
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("too many symlink levels: {}", path.display()),
    ))
}

/// Write `bytes` to `path` atomically by creating a unique temporary file in
/// the same directory, syncing it to disk, and renaming it over `path`.
/// Follows symlinks, preserves existing file permissions, and refuses to
/// overwrite read-only files. On failure any temporary file is removed and any
/// existing file at `path` is left untouched.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let target = resolve_atomic_target(path)?;
    let existing_perms = match std::fs::metadata(&target) {
        Ok(meta) if meta.is_dir() => None,
        Ok(meta) => {
            let perms = meta.permissions();
            if perms.readonly() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("cannot overwrite read-only file: {}", target.display()),
                ));
            }
            Some(perms)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };

    let parent = target.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir)?;
    }
    let dir = parent.unwrap_or_else(|| Path::new("."));
    let file_name = target.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("path has no file name: {}", target.display()))
    })?;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if existing_perms.is_some() {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let pid = std::process::id();
    let (tmp_path, mut file) = loop {
        let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(file_name);
        tmp_name.push(format!(".tmp.{pid}.{seq}"));
        let candidate = dir.join(tmp_name);
        match opts.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        if let Some(perms) = existing_perms {
            file.set_permissions(perms)?;
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, &target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

impl Project {
    pub const EXTENSION: &str = "rcut";

    pub fn has_extension(path: &Path) -> bool {
        path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(Self::EXTENSION))
    }

    /// Load a project from a `.rcut` JSON file.
    pub fn load(path: &Path) -> anyhow::Result<Project> {
        anyhow::ensure!(Self::has_extension(path), "expected a .{} project: {}", Self::EXTENSION, path.display());
        let text = std::fs::read_to_string(path).with_context(|| format!("reading project {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing project {}", path.display()))
    }

    /// Save a project atomically to `path` (same-directory temp file + rename).
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(Self::has_extension(path), "expected a .{} project: {}", Self::EXTENSION, path.display());
        let json = serde_json::to_string(self).with_context(|| format!("serializing project for {}", path.display()))?;
        write_atomic(path, json.as_bytes()).with_context(|| format!("saving project {}", path.display()))
    }
}

pub(crate) fn config_path(file: &str) -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rigelcut").join(file))
}

impl Settings {
    pub fn bed(&self) -> (f64, f64) {
        (self.bed_width, self.bed_height)
    }

    /// Bed point -> controller coordinates (before any start-from offset).
    pub fn to_machine(&self, p: P) -> P {
        self.machine_origin.to_machine(p, self.bed())
    }

    /// Controller coordinates -> bed point.
    pub fn to_bed(&self, p: P) -> P {
        self.machine_origin.to_bed(p, self.bed())
    }

    fn path() -> Option<PathBuf> {
        config_path("settings.json")
    }

    /// Load settings from `path`.
    /// Returns `Ok(None)` when the file does not exist; returns `Err` when the
    /// file exists but cannot be read or parsed (leaving the file untouched).
    pub fn load_from(path: &Path) -> anyhow::Result<Option<Settings>> {
        let text = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::new(e).context(format!("reading settings {}", path.display()))),
        };
        let settings = serde_json::from_str(&text).with_context(|| format!("parsing settings {}", path.display()))?;
        Ok(Some(settings))
    }

    pub fn load_default_path() -> anyhow::Result<Option<Settings>> {
        Self::path().map_or(Ok(None), |p| Self::load_from(&p))
    }

    /// Load settings from the default config path, or defaults if no file exists.
    pub fn load() -> anyhow::Result<Settings> {
        Ok(Self::load_default_path()?.unwrap_or_default())
    }

    /// Save settings atomically to `path` (same-directory temp file + rename).
    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(self).with_context(|| format!("serializing settings for {}", path.display()))?;
        write_atomic(path, json.as_bytes()).with_context(|| format!("saving settings {}", path.display()))
    }

    /// Save settings atomically to the default config path.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path().ok_or_else(|| anyhow::anyhow!("could not determine config directory for settings.json"))?;
        self.save_to(&path)
    }

    /// Load settings from an application-provided directory; missing or invalid settings use defaults.
    pub fn load_in(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join("settings.json")).ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Save settings atomically to an application-provided directory, creating it if needed.
    pub fn save_in(&self, dir: &Path) -> std::io::Result<()> {
        let data = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(&dir.join("settings.json"), data.as_bytes())
    }
}

#[cfg(test)]
mod checklist_tests {
    use super::*;

    #[test]
    fn old_settings_get_default_checklist() {
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300.0}"#).unwrap();
        assert_eq!(s.checklist, Checklist::default());
        assert!(s.checklist.enabled);
        let labels: Vec<_> = s.checklist.entries(None).into_iter().map(|e| e.label).collect();
        assert_eq!(labels, ["Air assist on", "Extraction running", "Focus set", "Lid closed"]);
    }

    #[test]
    fn partial_checklist_fills_defaults_and_roundtrips() {
        let s: Settings = serde_json::from_str(r#"{"checklist": {"focus": false, "custom": ["Goggles on"]}}"#).unwrap();
        assert!(s.checklist.enabled && s.checklist.lid && !s.checklist.focus);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.checklist, s.checklist);
        assert_eq!(s.checklist.entries(None).last().unwrap().label, "Goggles on");
    }

    #[test]
    fn disabled_checklist_and_blank_custom_items() {
        let mut c = Checklist { enabled: false, ..Default::default() };
        assert!(c.entries(None).is_empty());
        assert!(Checklist::can_start(&[], &[]));
        c.enabled = true;
        c.custom = vec!["  ".into(), "X".into()];
        assert_eq!(c.entries(None).len(), 5);
    }

    #[test]
    fn can_start_requires_all_ticked() {
        let e = Checklist::default().entries(None);
        assert!(!Checklist::can_start(&e, &[false; 4]));
        assert!(!Checklist::can_start(&e, &[true, true, true, false]));
        assert!(!Checklist::can_start(&e, &[true; 3]));
        assert!(Checklist::can_start(&e, &[true; 4]));
    }

    #[test]
    fn air_assist_hint() {
        let e = Checklist::default().entries(Some("Cut"));
        assert_eq!(e[0].hint.as_deref(), Some("required by layer Cut"));
        assert!(e[1].hint.is_none());
    }

    #[test]
    fn project_finds_air_assist_layer() {
        let mut p = Project::default();
        assert!(p.air_assist_layer().is_none());
        let id = p.layer_for_color([255, 0, 0], LayerMode::Line);
        let oid = p.alloc_id();
        p.objects.push(Object { id: oid, layer: id, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![]), nonzero_fill: false, link_base: None });
        assert!(p.air_assist_layer().is_some());
        p.layers.iter_mut().for_each(|l| l.air_assist = false);
        assert!(p.air_assist_layer().is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sq(x: f64, y: f64, s: f64) -> PathData {
        PathData { pts: vec![P::new(x, y), P::new(x + s, y), P::new(x + s, y + s), P::new(x, y + s), P::new(x, y)], closed: true }
    }

    fn vec_obj(id: u64, layer: u32, transform: Affine, paths: Vec<PathData>) -> Object {
        Object { id, layer, transform, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None }
    }

    const BED: (f64, f64) = (300.0, 200.0);
    const ORIGINS: [MachineOrigin; 4] = [MachineOrigin::BottomLeft, MachineOrigin::TopLeft, MachineOrigin::BottomRight, MachineOrigin::TopRight];

    #[test]
    fn machine_origin_transforms_round_trip_and_bottom_left_is_identity() {
        let pts = [P::new(0.0, 0.0), P::new(12.5, 87.25), P::new(300.0, 200.0), P::new(299.9, 0.1)];
        for o in ORIGINS {
            for p in pts {
                let m = o.to_machine(p, BED);
                assert!(m.x >= 0.0 && m.x <= BED.0 && m.y >= 0.0 && m.y <= BED.1, "{o:?} {p:?} -> {m:?}");
                let (b, mb) = (o.to_bed(m, BED), o.to_machine(o.to_bed(p, BED), BED));
                assert!(b.dist(p) < 1e-9 && mb.dist(p) < 1e-9, "{o:?}");
            }
        }
        for p in pts {
            assert_eq!(MachineOrigin::BottomLeft.to_machine(p, BED), p);
        }
        // the origin corner is (0, 0) in machine coordinates
        let corner = |o: MachineOrigin| o.to_bed(P::new(0.0, 0.0), BED);
        assert_eq!(corner(MachineOrigin::BottomLeft), P::new(0.0, 0.0));
        assert_eq!(corner(MachineOrigin::TopLeft), P::new(0.0, 200.0));
        assert_eq!(corner(MachineOrigin::BottomRight), P::new(300.0, 0.0));
        assert_eq!(corner(MachineOrigin::TopRight), P::new(300.0, 200.0));
    }

    #[test]
    fn machine_origin_boxes_and_mirroring() {
        let b = BBox { min: P::new(10.0, 20.0), max: P::new(40.0, 50.0) };
        assert_eq!(MachineOrigin::BottomLeft.bbox_to_machine(&b, BED), b);
        let t = MachineOrigin::TopRight.bbox_to_machine(&b, BED);
        assert_eq!((t.min, t.max), (P::new(260.0, 150.0), P::new(290.0, 180.0)));
        assert!(t.min.x <= t.max.x && t.min.y <= t.max.y);
        assert!(MachineOrigin::BottomLeft.bbox_to_machine(&BBox::empty(), BED).is_empty());
        assert!(MachineOrigin::BottomLeft.flips() == (false, false) && !MachineOrigin::BottomLeft.mirrors());
        assert!(MachineOrigin::TopLeft.mirrors() && MachineOrigin::BottomRight.mirrors() && !MachineOrigin::TopRight.mirrors());
    }

    #[test]
    fn jog_vectors_follow_the_screen_direction_for_every_origin() {
        // (right, up) per origin: what the arrows → and ↑ send as machine X / Y
        let want = [
            (MachineOrigin::BottomLeft, (1.0, 1.0)),
            (MachineOrigin::TopLeft, (1.0, -1.0)),
            (MachineOrigin::BottomRight, (-1.0, 1.0)),
            (MachineOrigin::TopRight, (-1.0, -1.0)),
        ];
        for (o, (sx, sy)) in want {
            let s = 10.0;
            assert_eq!(o.jog_vector(s, 0.0), (sx * s, 0.0), "{o:?} right");
            assert_eq!(o.jog_vector(-s, 0.0), (-sx * s, 0.0), "{o:?} left");
            assert_eq!(o.jog_vector(0.0, s), (0.0, sy * s), "{o:?} up");
            assert_eq!(o.jog_vector(0.0, -s), (0.0, -sy * s), "{o:?} down");
            // a jog of d on screen moves the head d in bed space whatever the origin: map the machine move back
            let (mx, my) = o.jog_vector(s, s);
            let (a, b) = (o.to_bed(P::new(100.0, 100.0), BED), o.to_bed(P::new(100.0 + mx, 100.0 + my), BED));
            assert_eq!((b.x - a.x, b.y - a.y), (s, s), "{o:?}");
        }
        assert_eq!(MachineOrigin::BottomLeft.jog_vector(-5.0, 7.0), (-5.0, 7.0));
    }

    #[test]
    fn settings_machine_origin_defaults_and_persists() {
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300.0}"#).unwrap();
        assert_eq!(s.machine_origin, MachineOrigin::BottomLeft);
        let s: Settings = serde_json::from_str(r#"{"machine_origin": "TopRight"}"#).unwrap();
        assert_eq!(s.machine_origin, MachineOrigin::TopRight);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.machine_origin, MachineOrigin::TopRight);
        let s = Settings { machine_origin: MachineOrigin::TopLeft, bed_width: 300.0, bed_height: 200.0, ..Settings::default() };
        assert_eq!(s.to_machine(P::new(10.0, 20.0)), P::new(10.0, 180.0));
        assert_eq!(s.to_bed(P::new(10.0, 180.0)), P::new(10.0, 20.0));
    }

    #[test]
    fn run_order_is_engrave_then_mark_then_cut() {
        assert_eq!(LayerMode::Image.run_order(), LayerMode::Fill.run_order());
        assert!(LayerMode::Fill.run_order() < LayerMode::Mark.run_order());
        assert!(LayerMode::Mark.run_order() < LayerMode::Line.run_order());
    }

    fn mode_ids(p: &Project) -> Vec<(u32, LayerMode)> {
        p.layers.iter().map(|l| (l.id, l.mode)).collect()
    }

    #[test]
    fn place_new_layers_sorts_new_layers_stably() {
        use LayerMode::*;
        let mut p = Project::default();
        for (id, mode) in [(0, Line), (1, Fill), (2, Mark), (3, Line), (4, Image), (5, Mark), (6, Fill)] {
            p.layers.push(Layer::with_mode(id, [id as u8, 0, 0], mode));
        }
        p.place_new_layers(0);
        assert_eq!(
            mode_ids(&p),
            vec![(1, Fill), (4, Image), (6, Fill), (2, Mark), (5, Mark), (0, Line), (3, Line)]
        );
    }

    #[test]
    fn place_new_layers_never_moves_existing_layers() {
        use LayerMode::*;
        let mut p = Project::default();
        // the user put a Cut layer above an engraving layer on purpose
        p.layers.push(Layer::with_mode(0, [1, 0, 0], Line));
        p.layers.push(Layer::with_mode(1, [2, 0, 0], Fill));
        p.layers.push(Layer::with_mode(2, [3, 0, 0], Line)); // new
        p.layers.push(Layer::with_mode(3, [4, 0, 0], Fill)); // new
        p.layers.push(Layer::with_mode(4, [5, 0, 0], Mark)); // new
        p.place_new_layers(2);
        let ids: Vec<u32> = p.layers.iter().map(|l| l.id).collect();
        assert_eq!(&ids[..2], &[0, 1], "existing layers keep their order and place");
        assert_eq!(&ids[2..], &[3, 4, 2], "new: Fill, Mark, Cut");
    }

    #[test]
    fn place_new_layers_slots_into_a_sorted_project() {
        use LayerMode::*;
        let mut p = Project::default();
        for (id, mode) in [(0, Fill), (1, Mark), (2, Line), (3, Fill), (4, Mark)] {
            p.layers.push(Layer::with_mode(id, [id as u8, 9, 9], mode));
        }
        p.place_new_layers(3); // ids 3 (Fill) and 4 (Mark) are new
        let ids: Vec<u32> = p.layers.iter().map(|l| l.id).collect();
        assert_eq!(ids, vec![0, 3, 1, 4, 2]);
        p.place_new_layers(5); // nothing new: no-op
        p.place_new_layers(99);
        assert_eq!(p.layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![0, 3, 1, 4, 2]);
    }

    #[test]
    fn saved_project_keeps_the_users_layer_order() {
        use LayerMode::*;
        let mut p = Project::default();
        // deliberately "wrong" order: cut first, engrave last
        for (id, mode) in [(0, Line), (1, Mark), (2, Fill), (3, Image)] {
            p.layers.push(Layer::with_mode(id, [id as u8, 1, 1], mode));
        }
        let back: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(mode_ids(&back), vec![(0, Line), (1, Mark), (2, Fill), (3, Image)]);
    }

    #[test]
    fn layer_defaults_per_mode() {
        let l = Layer::with_mode(3, [1, 2, 3], LayerMode::Line);
        assert_eq!(l.name, "C03");
        assert_eq!((l.speed, l.power, l.passes), (600.0, 60.0, 1));
        assert!(l.output && l.visible);
        let f = Layer::with_mode(12, [0, 0, 0], LayerMode::Fill);
        assert_eq!(f.name, "C12");
        assert_eq!((f.speed, f.power), (6000.0, 25.0));
        let i = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        assert_eq!((i.speed, i.power, i.min_power), (6000.0, 30.0, 5.0));
        for m in LayerMode::ALL {
            assert!(!m.label().is_empty());
        }
        assert_eq!(Dither::FloydSteinberg.label(), "Floyd-Steinberg");
    }

    #[test]
    fn layer_for_color_reuses_only_matching_modes() {
        let mut p = Project::default();
        let a = p.layer_for_color([255, 0, 0], LayerMode::Line);
        assert_eq!(a, 0);
        let fill = p.layer_for_color([255, 0, 0], LayerMode::Fill);
        assert_ne!(fill, a);
        assert_eq!(p.layer_for_color([255, 0, 0], LayerMode::Fill), fill);
        assert_eq!(p.layer(a).unwrap().mode, LayerMode::Line, "existing layer keeps its mode");
        // images never share with vector layers
        let img = p.layer_for_color([255, 0, 0], LayerMode::Image);
        assert_ne!(img, a);
        assert_ne!(img, fill);
        assert_eq!(p.layer_for_color([255, 0, 0], LayerMode::Image), img);
        let b = p.layer_for_color([0, 0, 255], LayerMode::Fill);
        assert_eq!(b, 3);
        assert_eq!(p.layers.len(), 4);
    }

    #[test]
    fn white_vector_layers_are_not_output_by_default() {
        let mut p = Project::default();
        let w = p.layer_for_color([255, 255, 255], LayerMode::Fill);
        assert!(!p.layer(w).unwrap().output);
        let nearly = p.layer_for_color([250, 245, 240], LayerMode::Line);
        assert!(!p.layer(nearly).unwrap().output);
        let grey = p.layer_for_color([200, 200, 200], LayerMode::Line);
        assert!(p.layer(grey).unwrap().output);
        let wi = p.layer_for_color([255, 255, 255], LayerMode::Image);
        assert!(p.layer(wi).unwrap().output, "white image layers still burn");
    }

    #[test]
    fn layer_ids_continue_after_highest() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(7, [1, 1, 1], LayerMode::Line));
        assert_eq!(p.layer_for_color([2, 2, 2], LayerMode::Line), 8);
        p.layer_mut(8).unwrap().name = "renamed".into();
        assert_eq!(p.layer(8).unwrap().name, "renamed");
        assert!(p.layer(99).is_none());
    }

    #[test]
    fn alloc_id_is_monotonic() {
        let mut p = Project::default();
        assert_eq!(p.alloc_id(), 1);
        assert_eq!(p.alloc_id(), 2);
    }

    #[test]
    fn raster_sample_orientation_and_bounds() {
        // row 0 is the top of the picture
        let img = RasterImage::new(2, 2, vec![10, 20, 30, 40]);
        assert_eq!(img.sample(0.1, 0.9), Some(10)); // top-left
        assert_eq!(img.sample(0.9, 0.9), Some(20)); // top-right
        assert_eq!(img.sample(0.1, 0.1), Some(30)); // bottom-left
        assert_eq!(img.sample(0.9, 0.1), Some(40)); // bottom-right
        assert_eq!(img.sample(0.0, 0.0), Some(30));
        assert_eq!(img.sample(1.0, 0.5), None);
        assert_eq!(img.sample(0.5, 1.0), None);
        assert_eq!(img.sample(-0.01, 0.5), None);
    }

    #[test]
    fn raster_serde_roundtrip() {
        let img = RasterImage::new(3, 2, vec![0, 1, 2, 253, 254, 255]);
        let json = serde_json::to_string(&img).unwrap();
        assert!(json.starts_with('"'), "serialised as a base64 PNG string");
        let back: RasterImage = serde_json::from_str(&json).unwrap();
        assert_eq!((back.width, back.height), (3, 2));
        assert_eq!(back.luma, img.luma);
        assert_eq!(back.alpha, vec![255; 6]);
        assert!(serde_json::from_str::<RasterImage>("\"not base64!\"").is_err());
        assert!(serde_json::from_str::<RasterImage>("\"aGVsbG8=\"").is_err(), "valid base64 but not an image");
    }

    #[test]
    fn raster_serde_preserves_alpha() {
        let img = RasterImage::with_alpha(3, 1, vec![76, 0, 255], vec![255, 0, 128]);
        let json = serde_json::to_string(&img).unwrap();
        let back: RasterImage = serde_json::from_str(&json).unwrap();
        assert_eq!((back.width, back.height), (3, 1));
        assert_eq!(back.luma, vec![76, 0, 255]);
        assert_eq!(back.alpha, vec![255, 0, 128]);
        assert_eq!(back.sample_luma_alpha(0.5, 0.5), Some((0, 0)));
        assert_eq!(back.sample(0.5, 0.5), Some(255));
    }

    #[test]
    fn project_json_roundtrip() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [255, 0, 0], LayerMode::Line));
        p.layers.push(Layer::with_mode(1, [0, 0, 0], LayerMode::Image));
        let id = p.alloc_id();
        p.objects.push(vec_obj(id, 0, Affine::translate(5.0, 6.0), vec![sq(0.0, 0.0, 10.0)]));
        let id = p.alloc_id();
        let img = RasterImage::new(1, 1, vec![77]);
        p.objects.push(Object { id, layer: 1, transform: Affine::scale(4.0, 2.0), kind: ObjKind::Image(Arc::new(img)), nonzero_fill: false, link_base: Some(Affine::IDENTITY) });
        p.linked_file = Some("/tmp/x.svg".into());

        let back: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.next_id, 2);
        assert_eq!(back.layers.len(), 2);
        assert_eq!(back.linked_file, p.linked_file);
        assert_eq!(back.objects[0].bbox(), p.objects[0].bbox());
        assert_eq!(back.objects[1].link_base, Some(Affine::IDENTITY));
        let ObjKind::Image(i) = &back.objects[1].kind else { panic!("image lost") };
        assert_eq!(i.luma, vec![77]);
    }

    #[test]
    fn old_project_files_still_load() {
        // no linked_file / link_base, and a layer with only some fields
        let json = r#"{"layers":[{"id":4,"name":"old","color":[1,2,3]}],
            "objects":[{"id":1,"layer":4,"transform":{"a":1,"b":0,"c":0,"d":1,"e":0,"f":0},
            "kind":{"Vector":[{"pts":[{"x":0,"y":0},{"x":1,"y":1}],"closed":false}]}}],"next_id":1}"#;
        let p: Project = serde_json::from_str(json).unwrap();
        assert!(p.linked_file.is_none());
        assert!(p.objects[0].link_base.is_none());
        let l = p.layer(4).unwrap();
        assert_eq!(l.speed, Layer::default().speed);
        assert_eq!(l.mode, LayerMode::Line);
        assert!(l.output);
        assert!(l.mode.constant_power(), "old Line layers load as Cut (M3)");
    }

    #[test]
    fn settings_fill_missing_fields_with_defaults() {
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300, "sd_upload": false}"#).unwrap();
        assert_eq!(s.bed_width, 300.0);
        assert!(!s.sd_upload);
        let d = Settings::default();
        assert_eq!(s.bed_height, d.bed_height);
        assert_eq!(s.s_max, d.s_max);
        assert_eq!(s.start_from, StartFrom::Absolute);
        assert!(s.known_machines.is_empty());
        assert!(s.probe_new_machines, "files from before the machine probe still offer it");
    }

    #[test]
    fn wizard_completion_round_trips_and_defaults_for_old_settings() {
        let old: Settings = serde_json::from_str(r#"{"bed_width":300}"#).unwrap();
        assert!(!old.setup_completed);
        assert!(!Settings::default().setup_completed);
        let settings = Settings { setup_completed: true, ..old };
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(serde_json::from_str::<Settings>(&saved).unwrap().setup_completed);
    }

    #[test]
    fn probe_preference_round_trips() {
        let mut s = Settings::default();
        assert!(s.probe_new_machines);
        s.probe_new_machines = false;
        s.known_machines.push("telnet://laser.local".into());
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(!back.probe_new_machines);
        assert_eq!(back.known_machines, ["telnet://laser.local"]);
        let old: Settings = serde_json::from_str(r#"{"known_machines": ["/dev/ttyUSB0"], "bed_width": 300}"#).unwrap();
        assert!(old.probe_new_machines);
        assert_eq!(old.known_machines, ["/dev/ttyUSB0"]);
        assert_eq!(old.bed_width, 300.0);
    }

    #[test]
    fn platform_settings_defaults() {
        let settings = Settings::default();
        #[cfg(target_os = "linux")]
        assert_eq!(settings.port, "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0");
        #[cfg(not(target_os = "linux"))]
        assert!(settings.port.is_empty());

        #[cfg(target_os = "linux")]
        let base = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute()).unwrap_or_else(|| dirs::home_dir().unwrap().join(".config"));
        #[cfg(windows)]
        let base = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap());
        #[cfg(target_os = "macos")]
        let base = dirs::home_dir().unwrap().join("Library/Application Support");
        assert_eq!(Settings::path().unwrap(), base.join("rigelcut/settings.json"));
        assert_eq!(crate::materials::MaterialStore::default_path().unwrap(), base.join("rigelcut/materials.json"));
        assert_eq!(crate::joblog::default_path().unwrap(), base.join("rigelcut/jobs.jsonl"));
    }

    #[test]
    fn world_paths_and_bboxes_follow_transform() {
        let o = vec_obj(1, 0, Affine::translate(100.0, 50.0).then_after(&Affine::scale(2.0, 2.0)), vec![sq(0.0, 0.0, 5.0)]);
        let wp = o.world_paths();
        assert_eq!(wp.len(), 1);
        assert!(wp[0].closed);
        assert_eq!(wp[0].pts[2], P::new(110.0, 60.0));
        let b = o.bbox();
        assert_eq!((b.min, b.max), (P::new(100.0, 50.0), P::new(110.0, 60.0)));

        let img = Object {
            id: 2,
            layer: 0,
            transform: Affine::rotate_deg(90.0).then_after(&Affine::scale(10.0, 4.0)),
            kind: ObjKind::Image(Arc::new(RasterImage::new(1, 1, vec![0]))),
            nonzero_fill: false,
            link_base: None,
        };
        assert!(img.world_paths().is_empty());
        let c = img.image_corners();
        assert!(c[1].dist(P::new(0.0, 10.0)) < 1e-9, "{c:?}");
        let b = img.bbox();
        assert!((b.width() - 4.0).abs() < 1e-9 && (b.height() - 10.0).abs() < 1e-9, "{b:?}");
    }

    #[test]
    fn bbox_of_unions_selected_objects_only() {
        let mut p = Project::default();
        for (id, x) in [(1u64, 0.0), (2, 50.0), (3, 200.0)] {
            p.objects.push(Object {
                id,
                layer: 0,
                transform: Affine::translate(x, 0.0),
                kind: ObjKind::Vector(vec![PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 5.0)], closed: false }]),
                nonzero_fill: false,
                link_base: None,
            });
        }
        let b = p.bbox_of([1u64, 3].iter());
        assert_eq!((b.min.x, b.max.x, b.max.y), (0.0, 210.0, 5.0));
        assert_eq!(p.bbox_of([2u64].iter()).min.x, 50.0);
        assert!(p.bbox_of(std::iter::empty::<&u64>()).is_empty());
        assert!(p.bbox_of([99u64].iter()).is_empty(), "unknown ids are ignored");
        // duplicates and ordering don't matter
        assert_eq!(p.bbox_of([3u64, 1, 3].iter()), b);
    }

    #[test]
    fn output_bbox_and_pruning() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.layers.push(Layer { output: false, ..Layer::with_mode(1, [255, 0, 0], LayerMode::Line) });
        p.layers.push(Layer::with_mode(2, [0, 0, 255], LayerMode::Line));
        p.objects.push(vec_obj(1, 0, Affine::IDENTITY, vec![sq(0.0, 0.0, 10.0)]));
        p.objects.push(vec_obj(2, 1, Affine::IDENTITY, vec![sq(100.0, 100.0, 10.0)]));
        let ob = p.output_bbox();
        assert_eq!(ob.max, P::new(10.0, 10.0), "non-output layer excluded");
        let all = p.bbox_of([1u64, 2, 999].iter());
        assert_eq!(all.max, P::new(110.0, 110.0), "unknown ids are ignored");
        assert!(p.bbox_of(std::iter::empty::<&u64>()).is_empty());
        p.prune_layers();
        assert_eq!(p.layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![0, 1]);
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("fluidfire-persist-{tag}-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
                if let Ok(entries) = std::fs::read_dir(&self.0) {
                    for entry in entries.flatten() {
                        let _ = std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o755));
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn is_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(str::to_owned))
            .is_some_and(|l| l.split_whitespace().nth(2) == Some("0"))
    }

    #[test]
    fn project_save_and_load_atomic_round_trip() {
        let dir = TempDir::new("proj-rt");
        let path = dir.path().join("nested").join("job.rcut");

        let mut p1 = Project::default();
        let lid = p1.layer_for_color([255, 0, 0], LayerMode::Line);
        p1.layer_mut(lid).unwrap().speed = 420.0;
        let oid = p1.alloc_id();
        p1.objects.push(Object {
            id: oid,
            layer: lid,
            transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![PathData {
                pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0)],
                closed: true,
            }]),
            nonzero_fill: false,
            link_base: None,
        });

        p1.save(&path).unwrap();
        let loaded = Project::load(&path).unwrap();
        assert_eq!(loaded.layers.len(), 1);
        assert_eq!(loaded.layers[0].speed, 420.0);
        assert_eq!(loaded.objects.len(), 1);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp files left behind");

        // Second save atomically replaces the first
        p1.layer_mut(lid).unwrap().speed = 999.0;
        p1.save(&path).unwrap();
        let reloaded = Project::load(&path).unwrap();
        assert_eq!(reloaded.layers[0].speed, 999.0);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp files left behind");
    }

    #[test]
    fn project_save_failure_preserves_existing_and_cleans_up_temp() {
        let dir = TempDir::new("proj-fail");

        // Saving over an existing directory must fail and leave no temp file behind
        let target_dir = dir.path().join("occupied.rcut");
        std::fs::create_dir(&target_dir).unwrap();
        let err = Project::default().save(&target_dir).unwrap_err();
        assert!(format!("{err:#}").contains("saving project"), "{err:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp file left after failed rename");

        // On Unix (non-root), saving into a read-only directory must fail and preserve the existing file
        #[cfg(unix)]
        if !is_root() {
            use std::os::unix::fs::PermissionsExt;
            let ro = dir.path().join("ro");
            std::fs::create_dir(&ro).unwrap();
            let path = ro.join("good.rcut");
            let mut orig = Project::default();
            let lid = orig.layer_for_color([0, 0, 255], LayerMode::Line);
            orig.layer_mut(lid).unwrap().speed = 333.0;
            orig.save(&path).unwrap();
            let orig_bytes = std::fs::read(&path).unwrap();

            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
            let mut updated = orig.clone();
            updated.layer_mut(lid).unwrap().speed = 777.0;
            let err = updated.save(&path).unwrap_err();
            assert!(format!("{err:#}").contains("saving project"), "{err:#}");
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();

            assert_eq!(std::fs::read(&path).unwrap(), orig_bytes, "existing project file must be untouched");
            assert_eq!(std::fs::read_dir(&ro).unwrap().count(), 1, "no temp files left behind");
        }
    }

    #[test]
    fn project_load_reports_missing_and_corrupt_files() {
        let dir = TempDir::new("proj-load-err");
        let missing = dir.path().join("does-not-exist.rcut");
        let err = Project::load(&missing).unwrap_err();
        assert!(format!("{err:#}").contains("reading project"), "{err:#}");

        let corrupt = dir.path().join("corrupt.rcut");
        let junk = "{ not valid project json";
        std::fs::write(&corrupt, junk).unwrap();
        let err = Project::load(&corrupt).unwrap_err();
        assert!(format!("{err:#}").contains("parsing project"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&corrupt).unwrap(), junk);
    }

    #[test]
    fn settings_save_and_load_atomic_round_trip() {
        let dir = TempDir::new("settings-rt");
        let path = dir.path().join("rigelcut").join("settings.json");
        assert!(Settings::load_from(&path).unwrap().is_none());

        let mut s = Settings {
            bed_width: 600.0,
            bed_height: 450.0,
            s_max: 255,
            port: "/dev/ttyUSB0".into(),
            ..Default::default()
        };

        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path).unwrap().expect("settings should exist");
        assert_eq!(loaded.bed_width, 600.0);
        assert_eq!(loaded.bed_height, 450.0);
        assert_eq!(loaded.s_max, 255);
        assert_eq!(loaded.port, "/dev/ttyUSB0");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp files left behind");

        // Second save atomically replaces the first
        s.bed_width = 800.0;
        s.save_to(&path).unwrap();
        let reloaded = Settings::load_from(&path).unwrap().expect("settings should exist");
        assert_eq!(reloaded.bed_width, 800.0);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp files left behind");
    }

    #[test]
    fn settings_corrupt_or_unreadable_errors_without_resetting_or_modifying_file() {
        let dir = TempDir::new("settings-corrupt");
        let primary = dir.path().join("rigelcut").join("settings.json");
        std::fs::create_dir_all(primary.parent().unwrap()).unwrap();

        for junk in ["{ not json", "", r#"{"bed_width": "not-a-number"}"#] {
            std::fs::write(&primary, junk).unwrap();
            let err = Settings::load_from(&primary).unwrap_err();
            assert!(format!("{err:#}").contains("parsing settings"), "{junk:?}: {err:#}");
            assert_eq!(std::fs::read_to_string(&primary).unwrap(), junk, "corrupt file must not be modified");
        }

        // Unreadable primary (directory at path) must return an error
        let dir_as_file = dir.path().join("dir-settings.json");
        std::fs::create_dir(&dir_as_file).unwrap();
        let err = Settings::load_from(&dir_as_file).unwrap_err();
        assert!(format!("{err:#}").contains("reading settings"), "{err:#}");
    }

    #[test]
    fn settings_save_failure_preserves_existing_and_cleans_up_temp() {
        let dir = TempDir::new("settings-fail");

        // Destination is a directory
        let occupied = dir.path().join("settings.json");
        std::fs::create_dir(&occupied).unwrap();
        let err = Settings::default().save_to(&occupied).unwrap_err();
        assert!(format!("{err:#}").contains("saving settings"), "{err:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp file left behind");

        // Path without a file name
        let err = write_atomic(Path::new(""), b"{}").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

        // On Unix (non-root), read-only directory preserves existing good settings
        #[cfg(unix)]
        if !is_root() {
            use std::os::unix::fs::PermissionsExt;
            let ro = dir.path().join("ro");
            std::fs::create_dir(&ro).unwrap();
            let path = ro.join("settings.json");
            let orig = Settings { bed_width: 350.0, ..Default::default() };
            orig.save_to(&path).unwrap();
            let orig_bytes = std::fs::read(&path).unwrap();

            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
            let mut updated = orig.clone();
            updated.bed_width = 999.0;
            let err = updated.save_to(&path).unwrap_err();
            assert!(format!("{err:#}").contains("saving settings"), "{err:#}");
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();

            assert_eq!(std::fs::read(&path).unwrap(), orig_bytes, "existing settings file must be untouched");
            assert_eq!(std::fs::read_dir(&ro).unwrap().count(), 1, "no temp files left behind");
        }
    }

    #[test]
    fn write_atomic_refuses_to_overwrite_readonly_file() {
        let dir = TempDir::new("readonly-file");
        let path = dir.path().join("protected.rcut");
        let mut orig = Project::default();
        let lid = orig.layer_for_color([0, 160, 0], LayerMode::Line);
        orig.layer_mut(lid).unwrap().speed = 250.0;
        orig.save(&path).unwrap();
        let orig_bytes = std::fs::read(&path).unwrap();

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let mut updated = orig.clone();
        updated.layer_mut(lid).unwrap().speed = 999.0;
        let err = updated.save(&path).unwrap_err();
        assert!(format!("{err:#}").contains("read-only"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), orig_bytes, "read-only file must not be overwritten");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp files left behind");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_private_permissions_and_follows_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = TempDir::new("perms-symlink");
        let target_dir = dir.path().join("real");
        let link_dir = dir.path().join("links");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();

        // Private 0600 file keeps 0600 after atomic save
        let private_path = target_dir.join("private.rcut");
        Project::default().save(&private_path).unwrap();
        std::fs::set_permissions(&private_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let mut updated = Project::default();
        let lid = updated.layer_for_color([255, 0, 0], LayerMode::Line);
        updated.layer_mut(lid).unwrap().speed = 610.0;
        updated.save(&private_path).unwrap();
        let mode = std::fs::metadata(&private_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "private file permissions must be preserved");

        // Saving through a symlink updates the target and keeps the symlink intact
        let link_path = link_dir.join("link.rcut");
        symlink(&private_path, &link_path).unwrap();
        updated.layer_mut(lid).unwrap().speed = 720.0;
        updated.save(&link_path).unwrap();

        assert!(std::fs::symlink_metadata(&link_path).unwrap().file_type().is_symlink(), "symlink must remain a symlink");
        let reloaded = Project::load(&private_path).unwrap();
        assert_eq!(reloaded.layers[0].speed, 720.0, "symlink target must receive the saved contents");
        let mode_after = std::fs::metadata(&private_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_after, 0o600, "target permissions must be preserved through symlink save");
        assert_eq!(std::fs::read_dir(&target_dir).unwrap().count(), 1, "no temp files left in target dir");
        assert_eq!(std::fs::read_dir(&link_dir).unwrap().count(), 1, "no temp files left in link dir");
    }
}
