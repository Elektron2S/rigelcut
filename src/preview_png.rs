//! Headless toolpath preview: renders interpreted G-code segments to a PNG.
//!
//! Used by `rigelcut --preview-png` so pull requests can show before/after
//! toolpaths. Everything is drawn by a tiny built-in anti-aliased rasteriser
//! (no extra dependencies). Text is converted to outlines by usvg using the
//! bundled Hack font, so output does not depend on the
//! fonts installed on the machine.

use anyhow::{Context, Result, ensure};
use image::RgbaImage;

use crate::gcode::{self, Seg, Stats};
use crate::geom::{BBox, P};
use crate::model::{Project, Settings};

const MAX_DIMENSION: u32 = 8192;
const MAX_PIXEL_BYTES: usize = 256 * 1024 * 1024;
const RGBA_BYTES_PER_PIXEL: usize = 4;

pub fn validate_width(width: u32) -> Result<()> {
    ensure!((1..=MAX_DIMENSION).contains(&width), "preview --width must be between 1 and {MAX_DIMENSION} pixels (got {width})");
    Ok(())
}

fn checked_pixel_count(w: usize, h: usize) -> Result<usize> {
    let pixels = w.checked_mul(h).context("preview pixel count overflow")?;
    let bytes_per_pixel = size_of::<[f32; 3]>() + RGBA_BYTES_PER_PIXEL;
    let bytes = pixels.checked_mul(bytes_per_pixel).context("preview pixel buffer size overflow")?;
    ensure!(
        bytes <= MAX_PIXEL_BYTES,
        "preview image {w}x{h} exceeds the {} MiB pixel buffer limit; use a smaller --width",
        MAX_PIXEL_BYTES / (1024 * 1024)
    );
    Ok(pixels)
}

/// Which part of the world to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    /// Fit to the burn bounding box plus a margin.
    Job,
    /// Show the whole bed.
    Bed,
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    /// Output image width in pixels (height follows the view's aspect ratio).
    pub width: u32,
    pub view: View,
    /// Bed size in mm (origin front-left).
    pub bed: (f64, f64),
    /// S value for 100% power (opacity of burn moves scales with S / s_max).
    pub s_max: u32,
    /// Shown at the start of the footer (e.g. the input file names).
    pub title: String,
    /// Size of the G-code in bytes (shown in the footer).
    pub gcode_bytes: usize,
}

/// Segments `first_seg..` (until the next span) belong to this layer.
#[derive(Clone, Debug)]
pub struct LayerSpan {
    pub first_seg: usize,
    pub name: String,
    pub color: [u8; 3],
}

/// Map interpreted segments back to the layers that produced them.
///
/// `generate` writes a `; Layer ...` comment before each output layer, in
/// project order. Uses [`gcode::interpret_with_layers`] to record each
/// layer's starting segment in a single streaming pass.
pub fn layer_spans(gcode_text: &str, project: &Project, settings: &Settings) -> Vec<LayerSpan> {
    let (_, _, offsets) = gcode::interpret_with_layers(gcode_text, settings, 18000.0, 2000.0);
    layer_spans_from_offsets(project, &offsets)
}

/// Build [`LayerSpan`]s from precomputed layer segment offsets (from
/// [`gcode::interpret_with_layers`]).
pub fn layer_spans_from_offsets(project: &Project, offsets: &[usize]) -> Vec<LayerSpan> {
    project
        .layers
        .iter()
        .filter(|l| l.output && project.objects.iter().any(|o| o.layer == l.id))
        .zip(offsets.iter().copied())
        .map(|(l, first_seg)| LayerSpan { first_seg, name: l.name.clone(), color: l.color })
        .collect()
}

// ---------------------------------------------------------------- canvas

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[f32; 3]>,
    /// Drawing is clipped to this pixel rectangle (x0, y0, x1, y1).
    clip: (f64, f64, f64, f64),
}

impl Canvas {
    fn new(w: usize, h: usize, bg: [u8; 3]) -> Result<Self> {
        let pixels = checked_pixel_count(w, h)?;
        let mut px = Vec::new();
        px.try_reserve_exact(pixels).context("could not allocate preview canvas; use a smaller --width")?;
        let c = [bg[0] as f32, bg[1] as f32, bg[2] as f32];
        px.resize(pixels, c);
        Ok(Canvas { w, h, px, clip: (0.0, 0.0, w as f64, h as f64) })
    }

    fn blend(&mut self, x: usize, y: usize, color: [u8; 3], a: f32) {
        if a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[y * self.w + x];
        for i in 0..3 {
            p[i] = p[i] * (1.0 - a) + color[i] as f32 * a;
        }
    }

    fn fill_rect(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, color: [u8; 3], a: f32) {
        self.fill_polys(&[vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]], color, a);
    }

    /// Anti-aliased line of width `w` px. `dash` = (on, off) lengths in px.
    fn line(&mut self, a: (f64, f64), b: (f64, f64), w: f64, color: [u8; 3], alpha: f32, dash: Option<(f64, f64)>) {
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        if !len.is_finite() {
            return;
        }
        let r = w * 0.5 + 0.5;
        // reject if fully outside the clip rect
        let (cx0, cy0, cx1, cy1) = self.clip;
        if a.0.max(b.0) < cx0 - r || a.0.min(b.0) > cx1 + r || a.1.max(b.1) < cy0 - r || a.1.min(b.1) > cy1 + r {
            return;
        }
        let at = |t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        match dash {
            Some((on, off)) if len > on => {
                let period = on + off;
                let mut d = 0.0;
                while d < len {
                    let e = (d + on).min(len);
                    self.line_piece(at(d / len), at(e / len), w, color, alpha);
                    d += period;
                }
            }
            _ => self.line_piece(a, b, w, color, alpha),
        }
    }

    fn line_piece(&mut self, a: (f64, f64), b: (f64, f64), w: f64, color: [u8; 3], alpha: f32) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let r = w * 0.5 + 0.5;
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = (a.0.min(b.0) - r).max(cx0).floor().max(0.0) as usize;
        let y0 = (a.1.min(b.1) - r).max(cy0).floor().max(0.0) as usize;
        let x1 = ((a.0.max(b.0) + r).min(cx1).ceil() as usize).min(self.w);
        let y1 = ((a.1.max(b.1) + r).min(cy1).ceil() as usize).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Thin, steep or flat lines: walk per row (or column) over a narrow band only.
        let steep = dy.abs() > dx.abs();
        let (major0, major1) = if steep { (y0, y1) } else { (x0, x1) };
        for m in major0..major1 {
            let mc = m as f64 + 0.5;
            // range of the minor axis near the line at this major coordinate
            let (lo, hi) = if steep {
                let t0 = if dy.abs() > 1e-12 { ((mc - r) - a.1) / dy } else { 0.0 };
                let t1 = if dy.abs() > 1e-12 { ((mc + r) - a.1) / dy } else { 1.0 };
                let (ta, tb) = (t0.min(t1).clamp(0.0, 1.0), t0.max(t1).clamp(0.0, 1.0));
                let (xa, xb) = (a.0 + dx * ta, a.0 + dx * tb);
                ((xa.min(xb) - r).floor().max(x0 as f64) as usize, ((xa.max(xb) + r).ceil() as usize).min(x1))
            } else {
                let t0 = if dx.abs() > 1e-12 { ((mc - r) - a.0) / dx } else { 0.0 };
                let t1 = if dx.abs() > 1e-12 { ((mc + r) - a.0) / dx } else { 1.0 };
                let (ta, tb) = (t0.min(t1).clamp(0.0, 1.0), t0.max(t1).clamp(0.0, 1.0));
                let (ya, yb) = (a.1 + dy * ta, a.1 + dy * tb);
                ((ya.min(yb) - r).floor().max(y0 as f64) as usize, ((ya.max(yb) + r).ceil() as usize).min(y1))
            };
            for n in lo..hi {
                let (x, y) = if steep { (n, m) } else { (m, n) };
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let t = if len2 > 1e-12 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (qx, qy) = (a.0 + dx * t, a.1 + dy * t);
                let d = ((px - qx).powi(2) + (py - qy).powi(2)).sqrt();
                let cov = (w * 0.5 + 0.5 - d).clamp(0.0, 1.0).min(w.max(0.0)) as f32;
                self.blend(x, y, color, cov * alpha);
            }
        }
    }

    /// Fill polygons (non-zero winding) with 4x4 supersampling.
    fn fill_polys(&mut self, polys: &[Vec<(f64, f64)>], color: [u8; 3], alpha: f32) {
        const SS: usize = 4;
        let mut bb = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in polys {
            for &(x, y) in p {
                bb = (bb.0.min(x), bb.1.min(y), bb.2.max(x), bb.3.max(y));
            }
        }
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = bb.0.max(cx0).floor().max(0.0) as usize;
        let x1 = (bb.2.min(cx1).ceil().max(0.0) as usize).min(self.w);
        let y0 = bb.1.max(cy0).floor().max(0.0) as usize;
        let y1 = (bb.3.min(cy1).ceil().max(0.0) as usize).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let mut acc = vec![0u8; x1 - x0];
        let mut xs: Vec<(f64, i32)> = Vec::new();
        for py in y0..y1 {
            acc.iter_mut().for_each(|v| *v = 0);
            for sub in 0..SS {
                let sy = py as f64 + (sub as f64 + 0.5) / SS as f64;
                xs.clear();
                for p in polys {
                    for i in 0..p.len() {
                        let a = p[i];
                        let b = p[(i + 1) % p.len()];
                        if (a.1 > sy) != (b.1 > sy) {
                            let x = a.0 + (sy - a.1) * (b.0 - a.0) / (b.1 - a.1);
                            xs.push((x, if b.1 > a.1 { 1 } else { -1 }));
                        }
                    }
                }
                xs.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0;
                for k in 0..xs.len() {
                    let was = wind;
                    wind += xs[k].1;
                    if was == 0 && wind != 0 {
                        // span starts at xs[k]; find where winding returns to zero
                        let xa = xs[k].0;
                        let mut wn = wind;
                        let mut j = k + 1;
                        while j < xs.len() {
                            wn += xs[j].1;
                            if wn == 0 {
                                break;
                            }
                            j += 1;
                        }
                        let xb = xs.get(j).map_or(f64::INFINITY, |v| v.0);
                        let s0 = ((xa * SS as f64 - 0.5).ceil()).max((x0 * SS) as f64) as usize;
                        let s1 = ((xb * SS as f64 - 0.5).ceil()).min((x1 * SS) as f64).max(0.0) as usize;
                        for s in s0..s1.max(s0) {
                            acc[s / SS - x0] += 1;
                        }
                    }
                }
            }
            for (i, &c) in acc.iter().enumerate() {
                if c > 0 {
                    self.blend(x0 + i, py, color, alpha * c as f32 / (SS * SS) as f32);
                }
            }
        }
    }

    fn into_image(self) -> Result<RgbaImage> {
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(self.px.len() * RGBA_BYTES_PER_PIXEL)
            .context("could not allocate preview image; use a smaller --width")?;
        for p in &self.px {
            let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[c(p[0]), c(p[1]), c(p[2]), 255]);
        }
        RgbaImage::from_raw(self.w as u32, self.h as u32, rgba).context("invalid preview image buffer")
    }
}

// ---------------------------------------------------------------- text

#[derive(Clone, Copy)]
enum Anchor {
    Start,
    Middle,
    End,
}

struct Label {
    x: f64,
    y: f64,
    size: f64,
    text: String,
    anchor: Anchor,
    color: [u8; 3],
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Convert labels to outlines via usvg and fill them.
fn draw_labels(cv: &mut Canvas, labels: &[Label]) {
    if labels.is_empty() {
        return;
    }
    let mut svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}">"#, cv.w, cv.h);
    for l in labels {
        let anchor = match l.anchor {
            Anchor::Start => "start",
            Anchor::Middle => "middle",
            Anchor::End => "end",
        };
        svg.push_str(&format!(
            r##"<text x="{:.2}" y="{:.2}" font-family="Hack" font-size="{:.2}" text-anchor="{}" fill="#{:02x}{:02x}{:02x}">{}</text>"##,
            l.x,
            l.y,
            l.size,
            anchor,
            l.color[0],
            l.color[1],
            l.color[2],
            xml_escape(&l.text)
        ));
    }
    svg.push_str("</svg>");
    let fonts = crate::fonts::preview_resolver();
    let resolvers = usvg::Resolvers { font: &fonts, ..Default::default() };
    let opt = usvg::Options { font_family: "Hack".into(), ..Default::default() };
    let Ok(tree) = usvg::Tree::from_str(&svg, &opt, &resolvers) else { return };
    let clip = cv.clip;
    cv.clip = (0.0, 0.0, cv.w as f64, cv.h as f64);
    fill_group(cv, tree.root());
    cv.clip = clip;
}

fn fill_group(cv: &mut Canvas, g: &usvg::Group) {
    for node in g.children() {
        match node {
            usvg::Node::Group(g) => fill_group(cv, g),
            usvg::Node::Text(t) => fill_group(cv, t.flattened()),
            usvg::Node::Path(p) => {
                let Some(fill) = p.fill() else { continue };
                let color = match fill.paint() {
                    usvg::Paint::Color(c) => [c.red, c.green, c.blue],
                    _ => [0, 0, 0],
                };
                let t = p.abs_transform();
                let polys: Vec<Vec<(f64, f64)>> = crate::import::flatten(p.data(), 0.05)
                    .into_iter()
                    .map(|pd| {
                        pd.pts
                            .iter()
                            .map(|q| {
                                let (x, y) = (q.x, q.y);
                                (t.sx as f64 * x + t.kx as f64 * y + t.tx as f64, t.ky as f64 * x + t.sy as f64 * y + t.ty as f64)
                            })
                            .collect()
                    })
                    .collect();
                cv.fill_polys(&polys, color, 1.0);
            }
            usvg::Node::Image(_) => {}
        }
    }
}

// ---------------------------------------------------------------- render

const BG: [u8; 3] = [255, 255, 255];
const PLOT_BG: [u8; 3] = [250, 250, 248];
const GRID: [u8; 3] = [222, 222, 222];
const BED: [u8; 3] = [90, 90, 90];
const TRAVEL: [u8; 3] = [120, 120, 120];
const RAPID: [u8; 3] = [40, 90, 220];
const TEXT: [u8; 3] = [40, 40, 40];

/// Pick a "nice" grid step (mm) so lines are at least `min_px` apart.
fn grid_step(scale: f64, min_px: f64) -> f64 {
    for s in [0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0] {
        if s * scale >= min_px {
            return s;
        }
    }
    2000.0
}

fn fmt_mm(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 { format!("{}", v.round() as i64) } else { format!("{v:.1}") }
}

/// Render a toolpath preview. Pure: same inputs give the same pixels.
pub fn render(segs: &[Seg], stats: &Stats, layers: &[LayerSpan], opts: &RenderOptions) -> Result<RgbaImage> {
    validate_width(opts.width)?;
    let w = opts.width.max(200) as usize;
    let font = (w as f64 / 80.0).clamp(11.0, 22.0);
    let (left, right, top) = (font * 4.5, font * 1.5, font * 1.2);
    let axis_h = font * 2.0;
    let footer_h = font * 3.6;

    // world rectangle to show
    let mut view = match (opts.view, stats.bbox) {
        (View::Job, Some(b)) => {
            let m = (b.width().max(b.height()) * 0.08).max(0.5);
            BBox { min: P::new(b.min.x - m, b.min.y - m), max: P::new(b.max.x + m, b.max.y + m) }
        }
        _ => {
            let m = opts.bed.0.max(opts.bed.1) * 0.02;
            BBox { min: P::new(-m, -m), max: P::new(opts.bed.0 + m, opts.bed.1 + m) }
        }
    };
    let plot_w = w as f64 - left - right;
    let max_plot_h = plot_w * 1.25;
    let scale = (plot_w / view.width().max(1e-6)).min(max_plot_h / view.height().max(1e-6));
    // widen the view horizontally so the plot fills the full width
    let extra = (plot_w / scale - view.width()) * 0.5;
    view.min.x -= extra;
    view.max.x += extra;
    let plot_h = (view.height() * scale).round();
    let height = (top + plot_h + axis_h + footer_h).ceil();
    ensure!(
        (1.0..=f64::from(MAX_DIMENSION)).contains(&height),
        "preview height {height} is outside 1..={MAX_DIMENSION} pixels; use a smaller --width or check the view dimensions"
    );
    let h = height as usize;
    let (px0, py0) = (left, top);
    let (px1, py1) = (left + plot_w, top + plot_h);
    let to_px = |p: P| (px0 + (p.x - view.min.x) * scale, py0 + (view.max.y - p.y) * scale);

    let mut cv = Canvas::new(w, h, BG)?;
    let mut labels = Vec::new();
    cv.fill_rect(px0, py0, px1, py1, PLOT_BG, 1.0);
    cv.clip = (px0, py0, px1, py1);

    // grid + axis labels (mm)
    let step = grid_step(scale, font * 4.0);
    let mut gx = (view.min.x / step).ceil() * step;
    while gx <= view.max.x {
        let (x, _) = to_px(P::new(gx, 0.0));
        let major = (gx / step).round() as i64 % 5 == 0;
        cv.line((x, py0), (x, py1), 1.0, GRID, if major { 1.0 } else { 0.6 }, None);
        labels.push(Label { x, y: py1 + font * 1.2, size: font * 0.8, text: fmt_mm(gx), anchor: Anchor::Middle, color: TEXT });
        gx += step;
    }
    let mut gy = (view.min.y / step).ceil() * step;
    while gy <= view.max.y {
        let (_, y) = to_px(P::new(0.0, gy));
        let major = (gy / step).round() as i64 % 5 == 0;
        cv.line((px0, y), (px1, y), 1.0, GRID, if major { 1.0 } else { 0.6 }, None);
        labels.push(Label { x: px0 - font * 0.4, y: y + font * 0.3, size: font * 0.8, text: fmt_mm(gy), anchor: Anchor::End, color: TEXT });
        gy += step;
    }
    labels.push(Label { x: px0 - font * 0.4, y: py1 + font * 1.2, size: font * 0.75, text: "mm".into(), anchor: Anchor::End, color: TEXT });

    // bed outline (origin front-left = bottom-left of the image)
    let (bw, bh) = opts.bed;
    let corners = [P::new(0.0, 0.0), P::new(bw, 0.0), P::new(bw, bh), P::new(0.0, bh), P::new(0.0, 0.0)];
    for c in corners.windows(2) {
        cv.line(to_px(c[0]), to_px(c[1]), 1.5, BED, 1.0, None);
    }
    let o = to_px(P::new(0.0, 0.0));
    cv.line((o.0 - 6.0, o.1), (o.0 + 6.0, o.1), 1.5, [200, 40, 40], 1.0, None);
    cv.line((o.0, o.1 - 6.0), (o.0, o.1 + 6.0), 1.5, [200, 40, 40], 1.0, None);

    // burn moves, coloured by layer, opacity by power
    let s_max = opts.s_max.max(1) as f32;
    let mut li = 0usize;
    for (i, sg) in segs.iter().enumerate() {
        while li + 1 < layers.len() && layers[li + 1].first_seg <= i {
            li += 1;
        }
        let Some(s) = sg.s else { continue };
        let color = layers.get(li).filter(|l| l.first_seg <= i).map_or([0, 0, 0], |l| l.color);
        let alpha = 0.25 + 0.75 * (s as f32 / s_max).clamp(0.0, 1.0);
        cv.line(to_px(sg.a), to_px(sg.b), 1.4, color, alpha, None);
    }
    // laser off on top: S0 G1 moves thin dashed grey, G0 rapids dotted blue
    for sg in segs.iter().filter(|s| s.s.is_none()) {
        if sg.rapid {
            cv.line(to_px(sg.a), to_px(sg.b), 1.0, RAPID, 0.8, Some((1.5, 3.0)));
        } else {
            cv.line(to_px(sg.a), to_px(sg.b), 0.8, TRAVEL, 0.7, Some((4.0, 3.0)));
        }
    }
    cv.clip = (0.0, 0.0, w as f64, h as f64);
    // plot frame
    for (a, b) in [((px0, py0), (px1, py0)), ((px1, py0), (px1, py1)), ((px1, py1), (px0, py1)), ((px0, py1), (px0, py0))] {
        cv.line(a, b, 1.0, [170, 170, 170], 1.0, None);
    }

    // footer: stats + layer legend
    let fy = py1 + axis_h + font * 1.1;
    let stats_line = format!(
        "est. {}   burn {:.1} mm   travel {:.1} mm   {} lines   {} bytes",
        gcode::fmt_duration(stats.seconds),
        stats.cut_mm,
        stats.rapid_mm,
        stats.lines,
        opts.gcode_bytes
    );
    if !opts.title.is_empty() {
        labels.push(Label { x: px0, y: fy, size: font, text: opts.title.clone(), anchor: Anchor::Start, color: [0, 0, 0] });
        labels.push(Label { x: px1, y: fy, size: font * 0.9, text: stats_line, anchor: Anchor::End, color: TEXT });
    } else {
        labels.push(Label { x: px0, y: fy, size: font * 0.9, text: stats_line, anchor: Anchor::Start, color: TEXT });
    }
    let ly = fy + font * 1.5;
    let mut lx = px0;
    for l in layers {
        cv.fill_rect(lx, ly - font * 0.75, lx + font * 0.8, ly + font * 0.05, l.color, 1.0);
        let text = l.name.clone();
        let tw = font * 0.85 * 0.6 * text.chars().count() as f64; // Hack is monospaced: 0.6 em advance
        labels.push(Label { x: lx + font * 1.1, y: ly, size: font * 0.85, text, anchor: Anchor::Start, color: TEXT });
        lx += font * 2.2 + tw;
    }
    labels.push(Label {
        x: px1,
        y: ly,
        size: font * 0.75,
        text: "dashed grey = laser off at feed, dotted blue = G0 rapid".into(),
        anchor: Anchor::End,
        color: [110, 110, 110],
    });
    draw_labels(&mut cv, &labels);
    cv.into_image()
}

/// Stats as JSON (stable field names, rounded numbers) for before/after tables.
pub fn stats_json(stats: &Stats, gcode_bytes: usize, project: &Project, files: &[String]) -> serde_json::Value {
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
    let layers: Vec<serde_json::Value> = project
        .layers
        .iter()
        .map(|l| {
            serde_json::json!({
                "name": l.name,
                "mode": l.mode.label(),
                "speed": l.speed,
                "power": l.power,
                "passes": l.passes,
                "output": l.output,
            })
        })
        .collect();
    serde_json::json!({
        "files": files,
        "estimated_seconds": r3(stats.seconds),
        "estimated_time": gcode::fmt_duration(stats.seconds),
        "burn_mm": r3(stats.cut_mm),
        "travel_mm": r3(stats.rapid_mm),
        "lines": stats.lines,
        "gcode_bytes": gcode_bytes,
        "bbox": stats.bbox.map(|b| serde_json::json!({
            "min_x": r3(b.min.x), "min_y": r3(b.min.y), "max_x": r3(b.max.x), "max_y": r3(b.max.y),
        })),
        "layers": layers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_width_and_pixel_buffer_boundaries() {
        assert!(validate_width(0).is_err());
        assert!(validate_width(1).is_ok());
        assert!(validate_width(MAX_DIMENSION).is_ok());
        assert!(validate_width(MAX_DIMENSION + 1).is_err());
        assert!(validate_width(u32::MAX).is_err());

        assert_eq!(checked_pixel_count(4096, 4096).unwrap(), 4096 * 4096);
        assert!(checked_pixel_count(4096, 4097).is_err());
        assert!(checked_pixel_count(usize::MAX, 2).is_err());
        assert!(checked_pixel_count(usize::MAX, 1).is_err());
    }

    #[test]
    fn bounds_preview_for_tall_bed_and_keeps_minimum_render_width() {
        let opts = RenderOptions { width: 4096, view: View::Bed, bed: (10.0, 1000.0), s_max: 1000, title: String::new(), gcode_bytes: 0 };
        let stats = Stats::default();
        let err = render(&[], &stats, &[], &opts).unwrap_err();
        assert!(err.to_string().contains("pixel buffer limit"), "{err}");

        let err = render(&[], &stats, &[], &RenderOptions { width: MAX_DIMENSION, ..opts.clone() }).unwrap_err();
        assert!(err.to_string().contains("preview height"), "{err}");

        let img = render(&[], &stats, &[], &RenderOptions { width: 1, ..opts }).unwrap();
        assert_eq!(img.width(), 200);
    }

    #[test]
    fn renders_line_and_text() {
        let segs = vec![
            Seg { a: P::new(0.0, 0.0), b: P::new(10.0, 10.0), s: None, rapid: true, command: 1, t_end: 1.0 },
            Seg { a: P::new(10.0, 10.0), b: P::new(30.0, 10.0), s: Some(1000), rapid: false, command: 2, t_end: 2.0 },
        ];
        let stats = Stats { lines: 2, cut_mm: 20.0, rapid_mm: 14.1, seconds: 2.0, bbox: Some(BBox { min: P::new(10.0, 10.0), max: P::new(30.0, 10.0) }), ..Stats::default() };
        let layers = vec![LayerSpan { first_seg: 0, name: "C00".into(), color: [255, 0, 0] }];
        let opts = RenderOptions { width: 400, view: View::Job, bed: (400.0, 400.0), s_max: 1000, title: "t".into(), gcode_bytes: 10 };
        let img = render(&segs, &stats, &layers, &opts).unwrap();
        assert_eq!(img.width(), 400);
        // some strongly red pixels (the burn) and some dark text pixels
        assert!(img.pixels().any(|p| p[0] > 200 && p[1] < 60 && p[2] < 60));
        assert!(img.pixels().any(|p| p[0] < 80 && p[1] < 80 && p[2] < 80));
    }
}
