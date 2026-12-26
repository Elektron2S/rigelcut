//! Importers: SVG (via usvg, text converted to outlines) and bitmap images.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::clip::FloatClip;
use i_overlay::float::simplify::SimplifyShape;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::string::clip::ClipRule;
use usvg::tiny_skia_path::StrokeDash;

use crate::geom::{Affine, P};
use crate::model::{LayerMode, ObjKind, Object, PathData, Project, RasterImage, Settings};

const PX_TO_MM: f64 = 25.4 / 96.0;

pub type SvgSourceIds = Vec<(u64, Option<String>)>;

#[derive(Default)]
pub struct SvgReport {
    unresolved_images: BTreeSet<String>,
    pub masked_artwork_skipped: bool,
}

impl SvgReport {
    pub fn notice(&self) -> Option<String> {
        let mut notes = Vec::new();
        if self.masked_artwork_skipped {
            notes.push("SVG masks are unsupported; masked artwork was skipped".to_owned());
        }
        if !self.unresolved_images.is_empty() {
            let hrefs: Vec<_> = self.unresolved_images.iter().map(|href| format!("{href:?}")).collect();
            notes.push(format!("could not load linked SVG image(s): {}", hrefs.join(", ")));
        }
        (!notes.is_empty()).then(|| format!("warning: {}", notes.join("; ")))
    }
}

/// Load project and artwork files in order. A project file replaces the design;
/// SVG, DXF and bitmap imports add to it. Import notices go to `report_notice`.
pub fn load_inputs(inputs: &[PathBuf], settings: &Settings, mut report_notice: impl FnMut(&Path, &str)) -> Result<Project> {
    let mut project = Project::default();
    for f in inputs {
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            Project::EXTENSION => project = Project::load(f)?,
            "svg" | "svgz" => {
                let (_, report) = import_svg(&mut project, f, settings.curve_tolerance)?;
                if let Some(note) = report.notice() {
                    report_notice(f, &note);
                }
            }
            "dxf" => {
                let (_, report) = crate::dxf::import_dxf(&mut project, f, settings.curve_tolerance)?;
                let note = report.summary();
                if !note.is_empty() {
                    report_notice(f, &note);
                }
            }
            _ => {
                import_bitmap(&mut project, f, settings.bed())?;
            }
        }
    }
    Ok(project)
}

pub fn decode_bitmap(bytes: &[u8]) -> Result<RasterImage> {
    let img = image::load_from_memory(bytes).context("decoding image")?.to_rgba8();
    let (w, h) = img.dimensions();
    let n = (w as usize).saturating_mul(h as usize);
    let mut luma = Vec::with_capacity(n);
    let mut alpha = Vec::with_capacity(n);
    for p in img.pixels() {
        let [r, g, b, a] = p.0;
        let l = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round().clamp(0.0, 255.0) as u8;
        luma.push(l);
        alpha.push(a);
    }
    Ok(RasterImage::with_alpha(w, h, luma, alpha))
}

/// Import a PNG/JPG/BMP/... file as an Image object centred on the bed.
/// Returns the new object ids.
pub fn import_bitmap(project: &mut Project, path: &Path, bed: (f64, f64)) -> Result<Vec<u64>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let img = decode_bitmap(&bytes)?;
    // Default 254 DPI (0.1 mm per pixel), shrunk to fit 80% of the bed.
    let mut w = img.width as f64 * 0.1;
    let mut h = img.height as f64 * 0.1;
    let fit = ((bed.0 * 0.8) / w).min((bed.1 * 0.8) / h).min(1.0);
    w *= fit;
    h *= fit;
    let first_new = project.layers.len();
    let layer = project.layer_for_color([0, 0, 0], LayerMode::Image);
    let id = project.alloc_id();
    let transform = Affine::translate((bed.0 - w) / 2.0, (bed.1 - h) / 2.0).then_after(&Affine::scale(w, h));
    project.objects.push(Object { id, layer, transform, kind: ObjKind::Image(Arc::new(img)), nonzero_fill: false, link_base: None });
    project.place_new_layers(first_new);
    Ok(vec![id])
}

pub fn import_svg(project: &mut Project, path: &Path, tolerance: f64) -> Result<(Vec<u64>, SvgReport)> {
    import_svg_with_resources(project, path, path.parent(), tolerance)
}

fn svg_image_resolver(report: &Mutex<SvgReport>) -> usvg::ImageHrefResolver<'_> {
    let resolve_path = usvg::ImageHrefResolver::default_string_resolver();
    let resolve_link = move |href: &str, opts: &usvg::Options, resolvers: &usvg::Resolvers| {
        #[cfg(any(unix, windows, target_os = "redox", target_os = "wasi", target_os = "hermit"))]
        if href.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://")) {
            let url = url::Url::parse(href).ok()?;
            if url.host_str().is_some() {
                return None;
            }
            let path = url.to_file_path().ok()?;
            return resolve_path(path.to_str()?, opts, resolvers);
        }
        if href.contains('%') && url::Url::parse(href).is_err()
            && let Ok(decoded) = percent_encoding::percent_decode_str(href).decode_utf8()
            && !matches!(Path::new(decoded.as_ref()).components().next(),
                Some(std::path::Component::Prefix(_) | std::path::Component::RootDir))
            && let Some(image) = resolve_path(&decoded, opts, resolvers)
        {
            return Some(image);
        }
        resolve_path(href, opts, resolvers)
    };
    usvg::ImageHrefResolver {
        resolve_string: Box::new(move |href, opts, resolvers| {
            let image = resolve_link(href, opts, resolvers).filter(|kind| match kind {
                usvg::ImageKind::PNG(bytes)
                | usvg::ImageKind::JPEG(bytes)
                | usvg::ImageKind::GIF(bytes)
                | usvg::ImageKind::WEBP(bytes) => decode_bitmap(bytes).is_ok(),
                usvg::ImageKind::SVG(_) => true,
            });
            if image.is_none() && !href.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:")) {
                report.lock().unwrap().unresolved_images.insert(href.to_owned());
            }
            image
        }),
        ..Default::default()
    }
}

pub fn import_svg_with_resources(
    project: &mut Project,
    path: &Path,
    resources_dir: Option<&Path>,
    tolerance: f64,
) -> Result<(Vec<u64>, SvgReport)> {
    let (ids, report) = import_svg_with_source_ids(project, path, resources_dir, tolerance)?;
    Ok((ids.into_iter().map(|(id, _)| id).collect(), report))
}

/// Import SVG objects and return their local and source IDs in append order, plus import notices.
pub fn import_svg_with_source_ids(
    project: &mut Project,
    path: &Path,
    resources_dir: Option<&Path>,
    tolerance: f64,
) -> Result<(SvgSourceIds, SvgReport)> {
    import_svg_file(project, path, resources_dir, tolerance, true)
}

#[cfg(feature = "desktop")]
pub fn import_downloaded_svg(
    project: &mut Project,
    path: &Path,
    tolerance: f64,
) -> Result<(Vec<u64>, SvgReport)> {
    let (ids, report) = import_svg_file(project, path, None, tolerance, false)?;
    Ok((ids.into_iter().map(|(id, _)| id).collect(), report))
}

#[cfg(all(test, feature = "desktop"))]
#[test]
fn downloaded_svg_does_not_read_external_images() {
    let dir = tempfile::tempdir().unwrap();
    let asset = dir.path().join("local.png");
    std::fs::write(&asset, include_bytes!("../tests/fixtures/gradient_image.png")).unwrap();
    let svg = dir.path().join("job.svg");
    std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="30">
        <rect width="5" height="5"/>
        <image href="local.png" width="10" height="10"/>
    </svg>"#).unwrap();
    let mut local = Project::default();
    import_svg(&mut local, &svg, 0.1).unwrap();
    assert_eq!(local.objects.len(), 2);
    let mut downloaded = Project::default();
    let (ids, report) = import_downloaded_svg(&mut downloaded, &svg, 0.1).unwrap();
    assert_eq!(ids.len(), 1);
    assert!(report.unresolved_images.contains("local.png"));
}

fn import_svg_file(
    project: &mut Project,
    path: &Path,
    resources_dir: Option<&Path>,
    tolerance: f64,
    allow_external_images: bool,
) -> Result<(SvgSourceIds, SvgReport)> {
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let opt = usvg::Options { resources_dir: resources_dir.map(Path::to_path_buf), ..Default::default() };
    let fonts = crate::fonts::svg_resolver();
    let report = Mutex::new(SvgReport::default());
    let tree = {
        let mut image_href = svg_image_resolver(&report);
        if !allow_external_images {
            image_href.resolve_string = Box::new(|href, _, _| {
                report.lock().unwrap().unresolved_images.insert(href.to_owned());
                None
            });
        }
        let resolvers = usvg::Resolvers { font: &fonts, image_href };
        usvg::Tree::from_data(&data, &opt, &resolvers).context("parsing SVG")?
    };
    Ok(import_svg_tree(project, &tree, tolerance, report.into_inner().unwrap()))
}

/// Import SVG source text, outlining text with system fonts or the bundled fallback.
pub fn import_svg_str(project: &mut Project, svg: &str, tolerance: f64) -> Result<Vec<u64>> {
    let fonts = crate::fonts::svg_resolver();
    let resolvers = usvg::Resolvers { font: &fonts, ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers)?;
    let (ids, _) = import_svg_tree(project, &tree, tolerance, SvgReport::default());
    Ok(ids.into_iter().map(|(id, _)| id).collect())
}

fn import_svg_tree(project: &mut Project, tree: &usvg::Tree, tolerance: f64, report: SvgReport) -> (SvgSourceIds, SvgReport) {
    let page_h = tree.size().height() as f64 * PX_TO_MM;
    // px (y down) -> world mm (y up, page bottom-left at origin)
    let to_world = Affine { a: PX_TO_MM, b: 0.0, c: 0.0, d: -PX_TO_MM, e: 0.0, f: page_h };
    let mut imported = (Vec::new(), report);
    // Layers are created in file order; put engraving first and cutting last
    // (existing layers stay where they are).
    let first_new = project.layers.len();
    walk_group(project, tree.root(), &to_world, tolerance, None, None, &mut imported);
    project.place_new_layers(first_new);
    imported
}

fn ts_to_affine(t: usvg::Transform) -> Affine {
    Affine { a: t.sx as f64, b: t.ky as f64, c: t.kx as f64, d: t.sy as f64, e: t.tx as f64, f: t.ty as f64 }
}

fn paint_color(p: &usvg::Paint) -> [u8; 3] {
    match p {
        usvg::Paint::Color(c) => [c.red, c.green, c.blue],
        _ => [0, 0, 0],
    }
}

type Region = Vec<Vec<[f64; 2]>>;

fn flatten_world(p: &usvg::Path, transform: &Affine, tol: f64, clipped: bool) -> Vec<PathData> {
    let m = transform.then_after(&ts_to_affine(p.abs_transform()));
    let dash = p.stroke().and_then(|stroke| {
        let array = stroke.dasharray()?;
        array
            .iter()
            .skip(1)
            .step_by(2)
            .any(|&gap| gap > 0.0)
            .then_some((array, stroke.dashoffset()))
    });
    let scale = (if clipped || dash.is_some() {
        m.a.hypot(m.b).max(m.c.hypot(m.d))
    } else {
        (m.a * m.d - m.b * m.c).abs().sqrt()
    })
    .max(1e-9);
    let local_tol = tol / scale;
    let dashed = dash.and_then(|(array, offset)| {
        // Dash lengths are measured in SVG user units, before applying the transform.
        StrokeDash::new(array.to_vec(), offset)
            .and_then(|dash| p.data().dash(&dash, (0.5 / local_tol) as f32))
    });
    flatten(dashed.as_ref().unwrap_or_else(|| p.data()), local_tol)
        .into_iter()
        .filter_map(|mut pd| {
            if dashed.is_some() {
                pd.pts.dedup();
                if pd.pts.len() < 2 {
                    return None;
                }
            }
            Some(PathData {
                pts: pd.pts.into_iter().map(|q| m.apply(q)).collect(),
                closed: pd.closed,
            })
        })
        .collect()
}

fn polygon_region(paths: Vec<PathData>, fill: &usvg::Fill) -> Region {
    let polygons: Region = paths.into_iter().filter(|p| p.pts.len() >= 3).map(|p| coordinates(p.pts)).collect();
    let rule = match fill.rule() {
        usvg::FillRule::NonZero => FillRule::NonZero,
        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
    };
    polygons.simplify_shape_as::<i64>(rule).into_iter().flatten().collect()
}

fn coordinates(points: Vec<P>) -> Vec<[f64; 2]> {
    points.into_iter().map(|p| [p.x, p.y]).collect()
}

fn intersect(a: &Region, b: &Region) -> Region {
    a.overlay_as::<i64>(b, OverlayRule::Intersect, FillRule::NonZero).into_iter().flatten().collect()
}

fn group_region(group: &usvg::Group, transform: &Affine, tol: f64) -> Region {
    let mut contours = Vec::new();
    for node in group.children() {
        contours.extend(match node {
            usvg::Node::Group(g) => group_region(g, transform, tol),
            usvg::Node::Text(t) => group_region(t.flattened(), transform, tol),
            usvg::Node::Path(p) if p.is_visible() => p
                .fill()
                .map(|fill| polygon_region(flatten_world(p, transform, tol, true), fill))
                .unwrap_or_default(),
            _ => Vec::new(),
        });
    }
    let region = contours.simplify_shape_as::<i64>(FillRule::NonZero).into_iter().flatten().collect();
    match group.clip_path() {
        Some(clip) => intersect(&region, &clip_region(clip, &transform.then_after(&ts_to_affine(group.abs_transform())), tol)),
        None => region,
    }
}

fn clip_region(clip: &usvg::ClipPath, target: &Affine, tol: f64) -> Region {
    let region = group_region(clip.root(), &target.then_after(&ts_to_affine(clip.transform())), tol);
    match clip.clip_path() {
        Some(link) => intersect(&region, &clip_region(link, target, tol)),
        None => region,
    }
}

fn clip_vector(paths: Vec<PathData>, fill: Option<&usvg::Fill>, region: &Region) -> Vec<PathData> {
    if let Some(fill) = fill {
        return intersect(&polygon_region(paths, fill), region)
            .into_iter()
            .map(|contour| {
                let mut pts: Vec<_> = contour.into_iter().map(|[x, y]| P::new(x, y)).collect();
                pts.push(pts[0]);
                PathData { pts, closed: true }
            })
            .collect();
    }
    let rule = ClipRule { invert: false, boundary_included: true };
    paths
        .into_iter()
        .flat_map(|path| {
            let source = coordinates(path.pts);
            let mut lines = source.clip_by_as::<i64>(region, FillRule::NonZero, rule);
            if path.closed && lines.len() > 1 {
                let seam = lines.iter().enumerate().find_map(|(tail, line)| {
                    lines.iter().enumerate()
                        .find(|(head, other)| *head != tail && line.last() == other.first())
                        .map(|(head, _)| (head, tail))
                });
                if let Some((head, tail)) = seam {
                    let rest = lines.remove(head);
                    lines[tail - usize::from(head < tail)].extend(rest.into_iter().skip(1));
                }
            }
            lines.into_iter().filter(|line| line.len() >= 2).map(move |line| {
                let pts: Vec<_> = line.into_iter().map(|[x, y]| P::new(x, y)).collect();
                let closed = path.closed && pts.len() > 2 && pts[0] == *pts.last().unwrap();
                PathData { pts, closed }
            })
        })
        .collect()
}

fn walk_group(
    project: &mut Project,
    g: &usvg::Group,
    to_world: &Affine,
    tol: f64,
    inherited_clip: Option<&Region>,
    inherited_layer: Option<u32>,
    imported: &mut (SvgSourceIds, SvgReport),
) {
    if g.opacity().get() == 0.0 {
        return;
    }
    if g.mask().is_some() {
        imported.1.masked_artwork_skipped = true;
        return;
    }
    let local_clip = g.clip_path().map(|clip| {
        let region = clip_region(clip, &to_world.then_after(&ts_to_affine(g.abs_transform())), tol);
        match inherited_clip {
            Some(parent) => intersect(parent, &region),
            None => region,
        }
    });
    let clip = local_clip.as_ref().or(inherited_clip);
    if clip.is_some_and(Vec::is_empty) {
        return;
    }
    let source_layer = g
        .id()
        .strip_prefix("fb-layer-")
        .and_then(|id| id.parse().ok())
        .or(inherited_layer);
    let start = imported.0.len();
    for node in g.children() {
        match node {
            usvg::Node::Group(g) => walk_group(project, g, to_world, tol, clip, source_layer, imported),
            usvg::Node::Text(t) => walk_group(project, t.flattened(), to_world, tol, clip, source_layer, imported),
            usvg::Node::Path(p) => {
                if !p.is_visible() {
                    continue;
                }
                let (color, mode, fill) = if let Some(s) = p.stroke().filter(|s| s.opacity().get() != 0.0) {
                    (paint_color(s.paint()), LayerMode::Line, None)
                } else if let Some(f) = p.fill().filter(|f| f.opacity().get() != 0.0) {
                    (paint_color(f.paint()), LayerMode::Fill, Some(f))
                } else {
                    continue;
                };
                let nonzero_fill = clip.is_none() && fill.is_some_and(|f| f.rule() == usvg::FillRule::NonZero);
                let paths = flatten_world(p, to_world, tol, clip.is_some());
                let paths = match clip {
                    Some(region) => clip_vector(paths, fill, region),
                    None => paths,
                };
                if paths.is_empty() {
                    continue;
                }
                let layer = project.layer_for_svg_color(color, mode, source_layer);
                let id = project.alloc_id();
                project.objects.push(Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill, link_base: None });
                imported.0.push((id, (!p.id().is_empty()).then(|| p.id().to_owned())));
            }
            usvg::Node::Image(img) => {
                if !img.is_visible() {
                    continue;
                }
                let bytes = match img.kind() {
                    usvg::ImageKind::JPEG(d) | usvg::ImageKind::PNG(d) | usvg::ImageKind::GIF(d) | usvg::ImageKind::WEBP(d) => d,
                    usvg::ImageKind::SVG(_) => continue,
                };
                let Ok(mut raster) = decode_bitmap(bytes) else { continue };
                let size = img.size();
                let (w, h) = (size.width() as f64, size.height() as f64);
                let unit_to_px = Affine { a: w, b: 0.0, c: 0.0, d: -h, e: 0.0, f: h };
                let transform = to_world.then_after(&ts_to_affine(img.abs_transform())).then_after(&unit_to_px);
                if let Some(region) = clip {
                    let Some(inv) = transform.inverse() else { continue };
                    let footprint = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
                        .into_iter().map(|(x, y)| transform.apply(P::new(x, y))).collect();
                    let visible = intersect(&vec![coordinates(footprint)], region);
                    if visible.is_empty() {
                        continue;
                    }
                    raster.clip = Some(visible.into_iter().map(|contour| {
                        contour.into_iter().map(|[x, y]| inv.apply(P::new(x, y))).collect()
                    }).collect());
                }
                let layer = project.layer_for_color([0, 0, 0], LayerMode::Image);
                let id = project.alloc_id();
                project.objects.push(Object { id, layer, transform, kind: ObjKind::Image(Arc::new(raster)), nonzero_fill: false, link_base: None });
                imported.0.push((id, (!img.id().is_empty()).then(|| img.id().to_owned())));
            }
        }
    }
    if !g.id().is_empty() {
        for (_, source_id) in &mut imported.0[start..] {
            source_id.get_or_insert_with(|| g.id().to_owned());
        }
    }
}

/// Flatten a tiny-skia path into polylines (in the path's own units).
pub fn flatten(path: &usvg::tiny_skia_path::Path, tol: f64) -> Vec<PathData> {
    use usvg::tiny_skia_path::PathSegment as S;
    let mut out: Vec<PathData> = Vec::new();
    let mut cur: Vec<P> = Vec::new();
    let mut start = P::default();
    let mut last = P::default();
    let pt = |p: usvg::tiny_skia_path::Point| P::new(p.x as f64, p.y as f64);
    let steps = |len: f64| ((len / tol).sqrt() * 0.5).ceil().clamp(1.0, 256.0) as usize;
    let flush = |cur: &mut Vec<P>, out: &mut Vec<PathData>, closed: bool| {
        if cur.len() >= 2 {
            out.push(PathData { pts: std::mem::take(cur), closed });
        } else {
            cur.clear();
        }
    };
    for seg in path.segments() {
        match seg {
            S::MoveTo(p) => {
                flush(&mut cur, &mut out, false);
                start = pt(p);
                last = start;
                cur.push(start);
            }
            S::LineTo(p) => {
                last = pt(p);
                cur.push(last);
            }
            S::QuadTo(c, p) => {
                let (c, p) = (pt(c), pt(p));
                let n = steps(last.dist(c) + c.dist(p));
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let mt = 1.0 - t;
                    cur.push(P::new(
                        mt * mt * last.x + 2.0 * mt * t * c.x + t * t * p.x,
                        mt * mt * last.y + 2.0 * mt * t * c.y + t * t * p.y,
                    ));
                }
                last = p;
            }
            S::CubicTo(c1, c2, p) => {
                let (c1, c2, p) = (pt(c1), pt(c2), pt(p));
                let n = steps(last.dist(c1) + c1.dist(c2) + c2.dist(p));
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let mt = 1.0 - t;
                    let (a, b, c, d) = (mt * mt * mt, 3.0 * mt * mt * t, 3.0 * mt * t * t, t * t * t);
                    cur.push(P::new(
                        a * last.x + b * c1.x + c * c2.x + d * p.x,
                        a * last.y + b * c1.y + c * c2.y + d * p.y,
                    ));
                }
                last = p;
            }
            S::Close => {
                if cur.last().is_some_and(|l| l.dist(start) > 1e-9) {
                    cur.push(start);
                }
                flush(&mut cur, &mut out, true);
                last = start;
            }
        }
    }
    flush(&mut cur, &mut out, false);
    // Paths whose end meets their start are closed even without an explicit Z.
    for p in &mut out {
        if !p.closed && p.pts.len() > 2 && p.pts[0].dist(*p.pts.last().unwrap()) < 1e-6 {
            p.closed = true;
        }
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_rect_in_mm() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="50mm" viewBox="0 0 100 50">
            <rect x="10" y="10" width="20" height="5" fill="none" stroke="#ff0000"/>
            <circle cx="70" cy="25" r="10" fill="#0000ff"/>
        </svg>"##;
        let mut p = Project::default();
        let ids = import_svg_str(&mut p, svg, 0.02).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(p.layers.len(), 2);
        let rect = &p.objects[0];
        let b = rect.bbox();
        // page height 50mm, rect top y=10 -> world y = 40; bottom y=15 -> 35
        assert!((b.min.x - 10.0).abs() < 1e-3, "{b:?}");
        assert!((b.max.x - 30.0).abs() < 1e-3);
        assert!((b.min.y - 35.0).abs() < 1e-3);
        assert!((b.max.y - 40.0).abs() < 1e-3);
        assert_eq!(p.layer(rect.layer).unwrap().mode, LayerMode::Line);
        assert_eq!(p.layer(p.objects[1].layer).unwrap().mode, LayerMode::Fill);
        let cb = p.objects[1].bbox();
        assert!((cb.width() - 20.0).abs() < 0.05);
    }

    fn page(body: &str) -> String {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">{body}</svg>"#)
    }

    #[test]
    fn svg_dashed_stroke_limits_exported_burn() {
        let mut project = Project::default();
        let settings = crate::model::Settings::default();
        import_svg_str(
            &mut project,
            include_str!("../tests/fixtures/dashed_stroke.svg"),
            settings.curve_tolerance,
        )
        .unwrap();
        let gcode =
            crate::gcode::generate(&project, &settings, &crate::gcode::JobOptions::default());
        let (segments, stats) = crate::gcode::interpret(&gcode, &settings, 18000.0, 2000.0);
        assert!(
            (stats.cut_mm - 10.0).abs() < 1e-6,
            "expected 10 mm burn, got {}",
            stats.cut_mm
        );
        assert_eq!(segments.iter().filter(|s| s.s.is_some()).count(), 5);
    }

    #[test]
    fn svg_dashes_above_the_split_limit_keep_the_original_path() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r#"<path d="M10 10h20" fill="none" stroke="black"
                     stroke-dasharray="0.000001 0.000001"/>"#,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(project.objects.len(), 1);
        let stroke = paths(&project.objects[0]);
        assert_eq!(stroke.len(), 1);
        assert_eq!(stroke[0].pts.len(), 2);
        assert!((stroke[0].pts[0].dist(stroke[0].pts[1]) - 20.0).abs() < 1e-4);
    }

    #[test]
    fn svg_dashes_use_local_units_and_restart_on_each_subpath() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r#"<path d="M10 10h10 M10 20v10" transform="scale(2 3)" fill="none"
                     stroke="black" stroke-dasharray="3" stroke-dashoffset="-1"/>"#,
            ),
            0.02,
        )
        .unwrap();
        let dashes = paths(&project.objects[0]);
        let expected = [
            [P::new(22.0, 70.0), P::new(28.0, 70.0)],
            [P::new(34.0, 70.0), P::new(40.0, 70.0)],
            [P::new(20.0, 37.0), P::new(20.0, 28.0)],
            [P::new(20.0, 19.0), P::new(20.0, 10.0)],
        ];
        assert_eq!(dashes.len(), expected.len());
        for (dash, [start, end]) in dashes.iter().zip(expected) {
            assert!(!dash.closed);
            assert!(dash.pts[0].dist(start) < 1e-4, "{dash:?}");
            assert!(dash.pts.last().unwrap().dist(end) < 1e-4, "{dash:?}");
        }
    }

    #[test]
    fn svg_dashes_follow_and_join_across_the_closing_edge() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r#"<path d="M10 10h4v3h-4z" fill="none" stroke="black"
                     stroke-dasharray="4 2" stroke-dashoffset="1"/>
                   <path d="M20 10h4v3h-4z" fill="none" stroke="black" stroke-dasharray="5 0"/>
                   <path d="M30 10h4" fill="none" stroke="black" stroke-dasharray="0 2"/>"#,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(project.objects.len(), 2);
        let dashes = paths(&project.objects[0]);
        assert_eq!(dashes.len(), 2);
        assert!(dashes.iter().all(|dash| !dash.closed));
        let seam = [P::new(10.0, 87.0), P::new(10.0, 90.0), P::new(13.0, 90.0)];
        assert!(
            dashes.iter().any(|dash| {
                dash.pts.len() == seam.len()
                    && dash
                        .pts
                        .iter()
                        .zip(seam)
                        .all(|(point, expected)| point.dist(expected) < 1e-4)
            }),
            "{dashes:?}"
        );
        let unbroken = paths(&project.objects[1]);
        assert_eq!(unbroken.len(), 1);
        assert!(unbroken[0].closed);
    }

    #[test]
    fn svg_dashes_follow_curve_lengths() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r#"<path d="M20 10 A10 10 0 0 1 30 20" fill="none" stroke="black"
                     stroke-dasharray="4 4"/>"#,
            ),
            0.02,
        )
        .unwrap();
        let dashes = paths(&project.objects[0]);
        assert_eq!(dashes.len(), 2);
        for dash in dashes {
            assert!(dash.pts.len() > 2);
            let length = dash
                .pts
                .windows(2)
                .map(|edge| edge[0].dist(edge[1]))
                .sum::<f64>();
            assert!((length - 4.0).abs() < 0.05, "{length}");
        }
    }

    #[test]
    fn svg_dashes_keep_their_phase_when_clipped() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r#"<clipPath id="window"><rect x="11" y="5" width="8" height="10"/></clipPath>
                   <path d="M10 10h10" fill="none" stroke="black" stroke-dasharray="3 2"
                     clip-path="url(#window)"/>"#,
            ),
            0.02,
        )
        .unwrap();
        let mut spans: Vec<_> = paths(&project.objects[0])
            .iter()
            .map(|dash| {
                let bounds = crate::geom::BBox::of_points(&dash.pts);
                (bounds.min.x, bounds.max.x)
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(spans.len(), 2);
        for ((start, end), (expected_start, expected_end)) in
            spans.into_iter().zip([(11.0, 13.0), (15.0, 18.0)])
        {
            assert!((start - expected_start).abs() < 1e-4, "{start}");
            assert!((end - expected_end).abs() < 1e-4, "{end}");
        }
    }

    #[test]
    fn svg_unclipped_fill_rule_controls_burn() {
        use crate::gcode::{JobOptions, generate, interpret};
        use crate::model::Settings;

        let settings = Settings::default();
        let mut measured = Vec::new();
        for (rule, inner) in [
            (r#"fill-rule="nonzero""#, "M 10 10 H 20 V 20 H 10 Z"),
            (r#"fill-rule="evenodd""#, "M 10 10 H 20 V 20 H 10 Z"),
            (r#"fill-rule="nonzero""#, "M 10 10 V 20 H 20 V 10 Z"),
            ("", "M 10 10 H 20 V 20 H 10 Z"),
        ] {
            let mut project = Project::default();
            import_svg_str(
                &mut project,
                &page(&format!(r#"<path {rule} d="M 5 5 H 25 V 25 H 5 Z {inner}"/>"#)),
                settings.curve_tolerance,
            )
            .unwrap();
            project.layers[0].interval = 1.0;
            let gcode = generate(&project, &settings, &JobOptions::default());
            let (segments, stats) = interpret(&gcode, &settings, 18000.0, 2000.0);
            let burns: Vec<_> = segments.iter().filter(|s| s.s.is_some()).collect();
            let center_spans = burns
                .iter()
                .filter(|s| s.a.x.min(s.b.x) < 15.0 && s.a.x.max(s.b.x) > 15.0 && (80.0..90.0).contains(&s.a.y))
                .count();
            measured.push((stats.cut_mm, burns.len(), center_spans));
        }
        assert_eq!(measured, [(400.0, 20, 10), (300.0, 30, 0), (300.0, 30, 0), (400.0, 20, 10)]);
    }

    #[test]
    fn svg_transparent_stroke_preserves_the_visible_fills_winding_rule() {
        for (rule, nonzero) in [("nonzero", true), ("evenodd", false)] {
            let mut project = Project::default();
            let svg = page(&format!(
                r#"<path d="M 5 5 H 25 V 25 H 5 Z M 10 10 H 20 V 20 H 10 Z"
                         fill-rule="{rule}" stroke="red" stroke-opacity="0"/>"#
            ));
            import_svg_str(&mut project, &svg, 0.02).unwrap();
            assert_eq!(mode_of_object(&project, 0), (LayerMode::Fill, [0, 0, 0]));
            assert_eq!(project.objects[0].nonzero_fill, nonzero, "{rule}");
        }
    }

    #[test]
    fn svg_nonzero_fill_survives_rotation_and_round_trips() {
        use crate::gcode::{JobOptions, generate};
        use crate::model::Settings;

        let settings = Settings::default();
        let job = |paths: &str, round_trip: bool| {
            let mut p = Project::default();
            import_svg_str(&mut p, &page(paths), settings.curve_tolerance).unwrap();
            if round_trip {
                p = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
                let svg = crate::svg_export::to_svg(&p, (100.0, 100.0));
                assert!(svg.contains("fill-rule:nonzero"), "{svg}");
                p.objects.clear();
                import_svg_str(&mut p, &svg, settings.curve_tolerance).unwrap();
            }
            p.layers[0].interval = 1.0;
            p.layers[0].scan_angle = 37.0;
            p.layers[0].crosshatch = true;
            p.layers[0].fill_individually = true;
            generate(&p, &settings, &JobOptions::default())
        };
        let outer = r#"<path d="M 5 5 H 25 V 25 H 5 Z"/>"#;
        // The outer contour winds twice; the implicitly closed inner contour
        // removes one winding but must not make a hole or a separate component.
        let double_outer = r#"<path d="M 5 5 H 25 V 25 H 5 V 5 H 25 V 25 H 5 Z M 10 10 V 20 H 20 V 10"/>"#;
        assert_eq!(job(double_outer, false), job(outer, false));
        assert_eq!(job(double_outer, true), job(outer, false));
    }

    #[test]
    fn svg_nonzero_fill_cancels_opposing_edges_and_unions_separate_objects() {
        use crate::gcode::{JobOptions, generate, interpret};
        use crate::model::Settings;

        let settings = Settings::default();
        let burn = |paths: &str| {
            let mut p = Project::default();
            import_svg_str(&mut p, &page(paths), settings.curve_tolerance).unwrap();
            p.layers[0].interval = 1.0;
            let gcode = generate(&p, &settings, &JobOptions::default());
            interpret(&gcode, &settings, 18000.0, 2000.0).1.cut_mm
        };
        assert_eq!(burn(r#"<path d="M 5 5 H 25 V 25 H 5 Z M 5 5 V 25 H 25 V 5 Z"/>"#), 0.0);
        assert_eq!(
            burn(r#"<path d="M 5 5 H 25 V 25 H 5 Z M 10 10 H 20 V 20 H 10 Z"/>
                    <path fill-rule="evenodd" d="M 10 10 H 20 V 20 H 10 Z"/>"#),
            400.0
        );
    }

    #[test]
    fn svg_clip_path_limits_exported_burn() {
        let mut project = Project::default();
        let settings = crate::model::Settings::default();
        import_svg_str(
            &mut project,
            include_str!("../tests/fixtures/clipped_stroke.svg"),
            settings.curve_tolerance,
        )
        .unwrap();
        let gcode = crate::gcode::generate(&project, &settings, &crate::gcode::JobOptions::default());
        let (segments, stats) = crate::gcode::interpret(&gcode, &settings, 18000.0, 2000.0);
        assert!((stats.cut_mm - 20.0).abs() < 1e-6, "{gcode}");
        assert!(segments.iter().filter(|s| s.s.is_some()).all(|s| s.a.x.max(s.b.x) <= 25.0));
    }

    #[test]
    fn svg_clip_group_resolves_transforms_and_linked_clip() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r##"<defs>
                      <clipPath id="right" clipPathUnits="objectBoundingBox"><rect x=".5" width=".5" height="1"/></clipPath>
                      <clipPath id="middle" clip-path="url(#right)" transform="translate(2 0)"><rect x="4" width="10" height="10"/></clipPath>
                    </defs>
                    <g transform="translate(10 20)" clip-path="url(#middle)">
                      <rect width="20" height="10"/>
                      <rect x="3" width="4" height="10"/>
                    </g>"##,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(project.objects.len(), 1);
        let bounds = project.objects[0].bbox();
        assert!(bounds.min.dist(P::new(20.0, 70.0)) < 1e-3, "{bounds:?}");
        assert!(bounds.max.dist(P::new(26.0, 80.0)) < 1e-3, "{bounds:?}");
        assert!(paths(&project.objects[0]).iter().all(|path| path.closed));
    }

    #[test]
    fn svg_clip_hole_splits_strokes_without_adding_cut_edges() {
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(
                r##"<defs><clipPath id="frame"><path clip-rule="evenodd" d="M 10 10 H 90 V 90 H 10 Z M 30 30 H 70 V 70 H 30 Z"/></clipPath></defs>
                    <rect x="20" y="45" width="60" height="10" fill="none" stroke="black" clip-path="url(#frame)"/>"##,
            ),
            0.02,
        )
        .unwrap();
        let paths = paths(&project.objects[0]);
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths.iter().all(|path| !path.closed));
        let settings = crate::model::Settings::default();
        let gcode = crate::gcode::generate(&project, &settings, &crate::gcode::JobOptions::default());
        let (_, stats) = crate::gcode::interpret(&gcode, &settings, 18000.0, 2000.0);
        assert!((stats.cut_mm - 60.0).abs() < 1e-6, "{gcode}");
    }

    #[test]
    fn svg_clip_image_keeps_burn_inside_clip_after_round_trips() {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png(1, 1, vec![255; 4]));
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(&format!(
                r##"<defs><clipPath id="left"><rect width="3.25" height="10"/></clipPath></defs>
                    <g transform="translate(10 20)" clip-path="url(#left)">
                      <image width="10" height="10" href="data:image/png;base64,{data}"/>
                    </g>"##
            )),
            0.02,
        )
        .unwrap();
        let mut svg_roundtrip = Project::default();
        import_svg_str(&mut svg_roundtrip, &crate::svg_export::to_svg(&project, (100.0, 100.0)), 0.02).unwrap();
        let json_roundtrip = serde_json::from_str(&serde_json::to_string(&project).unwrap()).unwrap();
        let settings = crate::model::Settings::default();
        for mut p in [project, svg_roundtrip, json_roundtrip] {
            let layer = &mut p.layers[0];
            layer.invert = true;
            layer.interval = 1.0;
            let gcode = crate::gcode::generate(&p, &settings, &crate::gcode::JobOptions::default());
            let (segments, stats) = crate::gcode::interpret(&gcode, &settings, 18000.0, 2000.0);
            assert!((stats.cut_mm - 32.5).abs() < 1e-6, "{gcode}");
            assert!(segments.iter().filter(|s| s.s.is_some()).all(|s| s.a.x.max(s.b.x) <= 13.25));
        }
    }

    #[test]
    fn svg_clip_image_uses_visible_bounds_for_anchor_and_frame() {
        use crate::gcode::{anchor_offset, frame_outline};
        use crate::model::{FrameShape, StartAnchor};
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png(1, 1, vec![0, 0, 0, 255]));
        let mut project = Project::default();
        import_svg_str(
            &mut project,
            &page(&format!(
                r##"<defs><clipPath id="triangle"><path d="M 2 2 H 6 L 2 6 Z"/></clipPath></defs>
                   <g transform="translate(10 20)" clip-path="url(#triangle)">
                     <image width="10" height="10" href="data:image/png;base64,{data}"/>
                   </g>"##
            )),
            0.02,
        ).unwrap();
        let bbox = project.output_bbox();
        assert!(bbox.min.dist(P::new(12.0, 74.0)) < 1e-6, "{bbox:?}");
        assert!(bbox.max.dist(P::new(16.0, 78.0)) < 1e-6, "{bbox:?}");
        let offset = anchor_offset(&bbox, StartAnchor::TopRight, P::new(30.0, 40.0));
        assert!(offset.dist(P::new(14.0, -38.0)) < 1e-6, "{offset:?}");
        let boxed = frame_outline(&project, FrameShape::Box);
        let hull = frame_outline(&project, FrameShape::Hull);
        assert_eq!(boxed.len(), 5);
        assert_eq!(hull.len(), 4);
        assert!(boxed.iter().any(|q| q.dist(P::new(16.0, 74.0)) < 1e-6));
        assert!(hull.iter().all(|q| q.dist(P::new(16.0, 74.0)) > 1.0));
    }

    fn png(w: u32, h: u32, rgba: Vec<u8>) -> Vec<u8> {
        let img = image::RgbaImage::from_raw(w, h, rgba).unwrap();
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    fn paths(o: &Object) -> &Vec<PathData> {
        match &o.kind {
            ObjKind::Vector(p) => p,
            ObjKind::Image(_) => panic!("expected a vector object"),
        }
    }

    #[test]
    fn circle_is_flattened_within_tolerance() {
        let mut p = Project::default();
        import_svg_str(&mut p, &page(r#"<circle cx="50" cy="50" r="10" fill="black"/>"#), 0.01).unwrap();
        let ps = paths(&p.objects[0]);
        assert_eq!(ps.len(), 1);
        assert!(ps[0].closed);
        assert!(ps[0].pts.len() > 16, "a circle needs more than a few segments");
        for q in &ps[0].pts {
            let r = q.dist(P::new(50.0, 50.0));
            assert!((r - 10.0).abs() < 0.01, "point {q:?} at radius {r}");
        }
        // coarser tolerance gives fewer points
        let mut coarse = Project::default();
        import_svg_str(&mut coarse, &page(r#"<circle cx="50" cy="50" r="10" fill="black"/>"#), 0.5).unwrap();
        assert!(paths(&coarse.objects[0])[0].pts.len() < ps[0].pts.len());
    }

    #[test]
    fn open_closed_and_implicitly_closed_paths() {
        let mut p = Project::default();
        import_svg_str(
            &mut p,
            &page(
                r##"<path d="M10 10 L20 10 L20 20" stroke="#000" fill="none"/>
                    <path d="M30 10 L40 10 L40 20 Z" stroke="#000" fill="none"/>
                    <path d="M50 10 L60 10 L60 20 L50 10" stroke="#000" fill="none"/>"##,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(p.objects.len(), 3);
        let open = &paths(&p.objects[0])[0];
        assert!(!open.closed);
        assert_eq!(open.pts.len(), 3);
        let closed = &paths(&p.objects[1])[0];
        assert!(closed.closed);
        assert!(closed.pts[0].dist(*closed.pts.last().unwrap()) < 1e-6, "Z appends the start point");
        assert!(paths(&p.objects[2])[0].closed, "end meets start -> closed");
    }

    #[test]
    fn stroke_wins_over_fill_and_unpainted_or_hidden_are_skipped() {
        let mut p = Project::default();
        let ids = import_svg_str(
            &mut p,
            &page(
                r##"<rect x="0" y="0" width="5" height="5" fill="#00ff00" stroke="#ff0000"/>
                    <rect x="10" y="0" width="5" height="5" fill="none"/>
                    <rect x="20" y="0" width="5" height="5" fill="#000" visibility="hidden"/>
                    <rect x="30" y="0" width="5" height="5" fill="#000" style="display:none"/>"##,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(ids.len(), 1);
        let l = p.layer(p.objects[0].layer).unwrap();
        assert_eq!((l.color, l.mode), ([255, 0, 0], LayerMode::Line));
    }

    #[test]
    fn external_svg_stroke_does_not_reuse_a_same_colour_mark_layer() {
        let mut p = Project::default();
        let mark = p.layer_for_color([255, 0, 0], LayerMode::Mark);
        let stroke = r##"<rect x="10" y="10" width="10" height="5" fill="none" stroke="#ff0000"/>"##;

        import_svg_str(&mut p, &page(stroke), 0.02).unwrap();

        let layer = p.layer(p.objects[0].layer).unwrap();
        assert_eq!((layer.color, layer.mode), ([255, 0, 0], LayerMode::Line));
        assert_ne!(layer.id, mark);
    }

    #[test]
    fn same_colour_fill_and_stroke_import_on_separate_layers() {
        let fill = r##"<rect x="10" y="10" width="10" height="5" fill="#ff0000"/>"##;
        let stroke = r##"<rect x="30" y="10" width="10" height="5" fill="none" stroke="#ff0000"/>"##;
        for (first, second, first_mode, second_mode) in [
            (stroke, fill, LayerMode::Line, LayerMode::Fill),
            (fill, stroke, LayerMode::Fill, LayerMode::Line),
        ] {
            let mut p = Project::default();
            let svg = page(&format!("{first}{second}"));
            import_svg_str(&mut p, &svg, 0.02).unwrap();

            assert_eq!(p.layers.len(), 2);
            let first_layer = p.objects[0].layer;
            let second_layer = p.objects[1].layer;
            assert_ne!(first_layer, second_layer);
            assert_eq!(p.layer(first_layer).unwrap().mode, first_mode);
            assert_eq!(p.layer(second_layer).unwrap().mode, second_mode);
            assert_eq!(p.layer(first_layer).unwrap().color, [255, 0, 0]);
            assert_eq!(p.layer(second_layer).unwrap().color, [255, 0, 0]);

            p.layer_mut(first_layer).unwrap().power = 42.0;
            p.objects.clear();
            import_svg_str(&mut p, &svg, 0.02).unwrap();

            assert_eq!(p.layers.len(), 2);
            assert_eq!(p.objects[0].layer, first_layer);
            assert_eq!(p.objects[1].layer, second_layer);
            assert_eq!(p.layer(first_layer).unwrap().power, 42.0);
            assert_ne!(p.layer(second_layer).unwrap().power, 42.0);
        }
    }

    #[test]
    fn svg_layer_keeps_its_settings_when_the_operation_is_edited() {
        let mut p = Project::default();
        let filled = r##"<rect x="10" y="10" width="10" height="5" fill="#ff0000"/>"##;
        let stroked = r##"<rect x="30" y="10" width="10" height="5" fill="none" stroke="#ff0000"/>"##;
        import_svg_str(&mut p, &page(filled), 0.02).unwrap();
        let fill_layer = p.objects[0].layer;
        let layer = p.layer_mut(fill_layer).unwrap();
        layer.mode = LayerMode::Line;
        layer.power = 42.0;

        let mut p: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        p.objects.clear();
        import_svg_str(&mut p, &page(&format!("{stroked}{filled}")), 0.02).unwrap();

        assert_eq!(p.layers.len(), 2);
        assert_ne!(p.objects[0].layer, fill_layer);
        assert_eq!(p.objects[1].layer, fill_layer);
        let layer = p.layer(fill_layer).unwrap();
        assert_eq!((layer.mode, layer.power), (LayerMode::Line, 42.0));
    }

    #[test]
    fn legacy_svg_reload_keeps_the_edited_layer_settings() {
        let json = r#"{"layers":[{"id":4,"color":[255,0,0],"mode":"Line","power":42.0}],"objects":[],"next_id":0}"#;
        let mut p: Project = serde_json::from_str(json).unwrap();
        let filled = r##"<rect x="10" y="10" width="10" height="5" fill="#ff0000"/>"##;
        let stroked = r##"<rect x="30" y="10" width="10" height="5" fill="none" stroke="#ff0000"/>"##;
        import_svg_str(&mut p, &page(&format!("{filled}{stroked}")), 0.02).unwrap();

        assert_eq!(p.objects[0].layer, 4);
        assert_ne!(p.objects[1].layer, 4);
        let layer = p.layer(4).unwrap();
        assert_eq!((layer.mode, layer.power), (LayerMode::Line, 42.0));
    }

    #[test]
    fn group_transforms_and_shared_colours() {
        let mut p = Project::default();
        import_svg_str(
            &mut p,
            &page(
                r##"<g transform="translate(10,0)"><rect x="0" y="0" width="5" height="5" fill="none" stroke="#0000ff"/></g>
                    <g transform="scale(2)"><rect x="20" y="20" width="5" height="5" fill="none" stroke="#0000ff"/></g>"##,
            ),
            0.02,
        )
        .unwrap();
        assert_eq!(p.layers.len(), 1, "same stroke colour -> same layer");
        let b = p.objects[0].bbox();
        assert!(b.min.dist(P::new(10.0, 95.0)) < 1e-3 && b.max.dist(P::new(15.0, 100.0)) < 1e-3, "{b:?}");
        let b = p.objects[1].bbox();
        assert!(b.min.dist(P::new(40.0, 50.0)) < 1e-3 && b.max.dist(P::new(50.0, 60.0)) < 1e-3, "{b:?}");
    }

    #[test]
    fn white_fill_lands_on_disabled_layer() {
        let mut p = Project::default();
        import_svg_str(&mut p, &page(r##"<rect width="5" height="5" fill="#ffffff"/>"##), 0.02).unwrap();
        assert!(!p.layer(p.objects[0].layer).unwrap().output);
    }

    #[test]
    fn invalid_svg_is_an_error() {
        let mut p = Project::default();
        assert!(import_svg_str(&mut p, "<not svg", 0.02).is_err());
        assert!(p.objects.is_empty());
        assert!(import_svg(&mut p, Path::new("/nonexistent/fluidfire.svg"), 0.02).is_err());
    }

    #[test]
    fn bitmap_decode_preserves_luma_and_alpha() {
        let bytes = png(3, 1, vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 128]);
        let img = decode_bitmap(&bytes).unwrap();
        assert_eq!((img.width, img.height), (3, 1));
        assert_eq!(img.luma, vec![76, 0, 0]);
        assert_eq!(img.alpha, vec![255, 0, 128]);
        assert_eq!(img.sample(0.1, 0.5), Some(76), "opaque red luma");
        assert_eq!(img.sample(0.5, 0.5), Some(255), "fully transparent composites to white");
        assert_eq!(img.sample(0.9, 0.5), Some(127), "half transparent black composites to mid grey");
        assert!(decode_bitmap(b"definitely not an image").is_err());
    }

    #[test]
    fn embedded_svg_image_is_imported() {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png(2, 2, vec![0; 16]));
        let mut p = Project::default();
        let svg = page(&format!(r#"<image x="10" y="20" width="30" height="40" preserveAspectRatio="none" href="data:image/png;base64,{data}"/>"#));
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(p.objects.len(), 1);
        assert_eq!(p.layer(p.objects[0].layer).unwrap().mode, LayerMode::Image);
        let b = p.objects[0].bbox();
        assert!(b.min.dist(P::new(10.0, 40.0)) < 1e-3 && b.max.dist(P::new(40.0, 80.0)) < 1e-3, "{b:?}");
    }

    #[test]
    fn missing_svg_links_are_reported_once_without_dropping_other_artwork() {
        let dir = std::env::temp_dir().join(format!("rigelcut-svg-missing-image-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing_uri = url::Url::from_file_path(dir.join("missing bitmap.png")).unwrap();
        let svg = dir.join("drawing.svg");
        std::fs::write(
            &svg,
            page(&format!(
                r#"<rect width="20" height="20"/>
                <image href="missing-relative.png" width="30" height="40"/>
                <image href="missing-relative.png" width="30" height="40"/>
                <image href="missing%20relative.png" width="30" height="40"/>
                <image href="{missing_uri}" width="30" height="40"/>
                <image href="file://example.invalid/image.png" width="30" height="40"/>"#
            )),
        )
        .unwrap();

        let mut notices = Vec::new();
        let project = load_inputs(std::slice::from_ref(&svg), &Settings::default(), |path, note| {
            notices.push((path.to_owned(), note.to_owned()));
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(project.unwrap().objects.len(), 1);
        assert_eq!(notices.len(), 1);
        let (path, notice) = &notices[0];
        assert_eq!(path, &svg);
        assert!(notice.starts_with("warning: could not load linked SVG image(s):"));
        assert_eq!(notice.matches("missing-relative.png").count(), 1);
        assert!(notice.contains("missing%20relative.png"));
        assert!(notice.contains(missing_uri.as_str()));
        assert!(notice.contains("file://example.invalid/image.png"));
    }

    #[test]
    fn truncated_linked_png_is_reported() {
        let dir = std::env::temp_dir().join(format!("rigelcut-svg-truncated-image-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bitmap = png(2, 2, vec![0; 16]);
        let truncated = &bitmap[..33]; // PNG signature and IHDR, but no pixel data.
        std::fs::write(dir.join("truncated.png"), truncated).unwrap();
        let svg = dir.join("drawing.svg");
        std::fs::write(
            &svg,
            page(r#"<rect width="20" height="20"/><image href="truncated.png" width="30" height="40"/>"#),
        )
        .unwrap();

        let mut project = Project::default();
        let result = import_svg(&mut project, &svg, 0.02);
        std::fs::remove_dir_all(&dir).unwrap();
        let (ids, report) = result.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(report.notice().unwrap().contains("\"truncated.png\""));
    }

    #[test]
    fn svg_image_with_file_uri_is_imported() {
        let dir = std::env::temp_dir().join(format!("fluidfire-svg-uri-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bitmap = dir.join("linked bitmap.png");
        std::fs::write(&bitmap, png(2, 2, vec![0; 16])).unwrap();
        let uri = url::Url::from_file_path(&bitmap).unwrap();
        let svg = dir.join("drawing.svg");
        std::fs::write(
            &svg,
            page(&format!(r#"<image xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="{uri}" width="30" height="40"/>"#)),
        )
        .unwrap();

        let mut p = Project::default();
        let result = import_svg(&mut p, &svg, 0.02);
        let _ = std::fs::remove_dir_all(&dir);
        let (ids, report) = result.unwrap();
        assert_eq!(ids.len(), 1, "expected the linked bitmap to be imported");
        assert!(report.notice().is_none());
        assert_eq!(p.layer(p.objects[0].layer).unwrap().mode, LayerMode::Image);
    }

    #[test]
    fn svg_image_with_escaped_relative_href_is_imported() {
        let dir = std::env::temp_dir().join(format!("fluidfire-svg-escaped-href-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("linked bitmap.png"), png(2, 2, vec![0; 16])).unwrap();
        let svg = dir.join("drawing.svg");
        std::fs::write(&svg, page(r#"<image href="linked%20bitmap.png" width="30" height="40"/>"#)).unwrap();

        let mut p = Project::default();
        let result = import_svg(&mut p, &svg, 0.02);
        let _ = std::fs::remove_dir_all(&dir);
        let (ids, report) = result.unwrap();
        assert_eq!(ids.len(), 1, "expected the escaped relative bitmap to be imported");
        assert!(report.notice().is_none());
    }

    #[test]
    fn svg_snapshot_resolves_relative_images_from_source_directory() {
        let dir = std::env::temp_dir().join(format!("fluidfire-svg-snapshot-test-{}", std::process::id()));
        let source = dir.join("source");
        let cache = dir.join("cache");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(source.join("linked.png"), png(2, 2, vec![0; 16])).unwrap();
        let svg = cache.join("drawing.svg");
        std::fs::write(&svg, page(r#"<image href="linked.png" width="30" height="40"/>"#)).unwrap();

        let mut p = Project::default();
        let result = import_svg_with_resources(&mut p, &svg, Some(&source), 0.02);
        let _ = std::fs::remove_dir_all(&dir);
        let (ids, report) = result.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(report.notice().is_none());
        assert_eq!(p.layer(p.objects[0].layer).unwrap().mode, LayerMode::Image);
    }

    #[test]
    fn bitmap_import_is_centred_and_fitted() {
        let dir = std::env::temp_dir().join(format!("fluidfire-import-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.png");
        std::fs::write(&small, png(100, 50, vec![0; 100 * 50 * 4])).unwrap();
        let wide = dir.join("wide.png");
        std::fs::write(&wide, png(4000, 10, vec![0; 4000 * 10 * 4])).unwrap();

        let mut p = Project::default();
        let ids = import_bitmap(&mut p, &small, (400.0, 400.0)).unwrap();
        assert_eq!(ids, vec![1]);
        // 0.1 mm per pixel, centred on the bed
        let b = p.objects[0].bbox();
        assert!(b.min.dist(P::new(195.0, 197.5)) < 1e-9 && b.max.dist(P::new(205.0, 202.5)) < 1e-9, "{b:?}");

        import_bitmap(&mut p, &wide, (400.0, 400.0)).unwrap();
        let b = p.objects[1].bbox();
        assert!((b.width() - 320.0).abs() < 1e-9 && (b.height() - 0.8).abs() < 1e-9, "shrunk to 80% of the bed: {b:?}");
        assert_eq!(p.layers.len(), 1, "both images share the image layer");
        assert!(import_bitmap(&mut p, &dir.join("missing.png"), (400.0, 400.0)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use crate::model::Layer;

    fn layer_modes(p: &Project) -> Vec<LayerMode> {
        p.layers.iter().map(|l| l.mode).collect()
    }

    fn mode_of_object(p: &Project, i: usize) -> (LayerMode, [u8; 3]) {
        let l = p.layer(p.objects[i].layer).unwrap();
        (l.mode, l.color)
    }

    #[test]
    fn svg_zero_opacity_skips_elements_and_groups() {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png(2, 2, vec![0; 16]));
        let svg = page(&format!(
            r#"<rect x="1" y="1" width="10" height="10" opacity="0"/>
            <g style="opacity:0">
                <rect x="20" y="1" width="10" height="10" opacity="1"/>
                <text x="20" y="20">hidden text</text>
            </g>
            <image x="1" y="20" width="10" height="10" opacity="0" href="data:image/png;base64,{data}"/>
            <circle cx="50" cy="20" r="5" opacity="0.1" fill="blue"/>"#
        ));
        let mut p = Project::default();
        let ids = import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(p.layers.len(), 1);
        assert_eq!(mode_of_object(&p, 0), (LayerMode::Fill, [0, 0, 255]));

        let mut root_hidden = Project::default();
        let svg = svg.replacen("<svg ", r#"<svg opacity="0" "#, 1);
        assert!(import_svg_str(&mut root_hidden, &svg, 0.02).unwrap().is_empty());
    }

    #[test]
    fn svg_zero_paint_opacity_keeps_only_visible_paint() {
        let svg = page(
            r#"<defs><clipPath id="clip"><rect width="8" height="8"/></clipPath></defs>
            <rect width="12" height="12" stroke="red" stroke-opacity="0" fill="blue" clip-path="url(#clip)"/>
            <rect x="20" width="10" height="10" fill="red" fill-opacity="0" stroke="green"/>
            <rect x="40" width="10" height="10" stroke="red" stroke-opacity="0" fill-opacity="0"/>
            <rect x="60" width="10" height="10" fill-opacity="0"/>
            <rect x="80" width="10" height="10" fill="none" stroke="red" stroke-opacity="0"/>"#,
        );
        let mut p = Project::default();
        let ids = import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(p.layers.len(), 2);
        assert_eq!(mode_of_object(&p, 0), (LayerMode::Fill, [0, 0, 255]));
        assert_eq!(mode_of_object(&p, 1), (LayerMode::Line, [0, 128, 0]));
        assert!(!p.objects[0].nonzero_fill, "clipping already applies the fill rule");
        let ObjKind::Vector(paths) = &p.objects[0].kind else { panic!("expected a clipped fill") };
        assert_eq!(paths.len(), 1);
        assert!(paths[0].closed);
        assert!((p.objects[0].bbox().width() - 8.0).abs() < 1e-6);
    }

    #[test]
    fn svg_import_puts_cut_layers_last() {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(png(2, 2, vec![0; 16]));
        // cut (red), engrave (green), cut (blue), image, engrave (orange): cuts first in the file
        let svg = page(&format!(
            r##"<rect x="1" y="1" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="1" width="10" height="10" fill="#00ff00"/>
            <circle cx="50" cy="20" r="5" fill="none" stroke="#0000ff"/>
            <image x="10" y="40" width="20" height="20" preserveAspectRatio="none" href="data:image/png;base64,{data}"/>
            <rect x="60" y="60" width="10" height="10" fill="#ff8000"/>"##
        ));
        let mut p = Project::default();
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(p.objects.len(), 5);
        use LayerMode::*;
        assert_eq!(layer_modes(&p), vec![Fill, Image, Fill, Line, Line]);
        // stable within the group: green, image, orange / red, blue
        let colors: Vec<[u8; 3]> = p.layers.iter().map(|l| l.color).collect();
        assert_eq!(colors, vec![[0, 255, 0], [0, 0, 0], [255, 128, 0], [255, 0, 0], [0, 0, 255]]);
        // every object still points at the layer it was imported onto
        assert_eq!(mode_of_object(&p, 0), (Line, [255, 0, 0]));
        assert_eq!(mode_of_object(&p, 1), (Fill, [0, 255, 0]));
        assert_eq!(mode_of_object(&p, 2), (Line, [0, 0, 255]));
        assert_eq!(mode_of_object(&p, 3), (Image, [0, 0, 0]));
        assert_eq!(mode_of_object(&p, 4), (Fill, [255, 128, 0]));
        // ids were not renumbered and are unique
        let mut ids: Vec<u32> = p.layers.iter().map(|l| l.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn imported_job_burns_engraving_before_cutting() {
        let svg = page(
            r##"<rect x="1" y="1" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="1" width="10" height="10" fill="#00ff00"/>"##,
        );
        let mut p = Project::default();
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        let g = crate::gcode::generate(&p, &crate::model::Settings::default(), &Default::default());
        let fill = g.find("(Fill)").expect("fill layer in job");
        let cut = g.find("(Cut)").expect("cut layer in job");
        assert!(fill < cut, "engraving must come before cutting:\n{g}");
    }

    #[test]
    fn all_cut_and_all_fill_files_keep_file_order() {
        let cuts = page(
            r##"<rect x="1" y="1" width="5" height="5" fill="none" stroke="#ff0000"/>
            <rect x="9" y="1" width="5" height="5" fill="none" stroke="#00ff00"/>
            <rect x="17" y="1" width="5" height="5" fill="none" stroke="#0000ff"/>"##,
        );
        let mut p = Project::default();
        import_svg_str(&mut p, &cuts, 0.02).unwrap();
        assert_eq!(p.layers.iter().map(|l| l.color).collect::<Vec<_>>(), vec![[255, 0, 0], [0, 255, 0], [0, 0, 255]]);
        assert!(p.layers.iter().all(|l| l.mode == LayerMode::Line));

        let fills = cuts.replace(r##"fill="none" stroke="#ff0000""##, r##"fill="#ff0000""##)
            .replace(r##"fill="none" stroke="#00ff00""##, r##"fill="#00ff00""##)
            .replace(r##"fill="none" stroke="#0000ff""##, r##"fill="#0000ff""##);
        let mut p = Project::default();
        import_svg_str(&mut p, &fills, 0.02).unwrap();
        assert_eq!(p.layers.iter().map(|l| l.color).collect::<Vec<_>>(), vec![[255, 0, 0], [0, 255, 0], [0, 0, 255]]);
        assert!(p.layers.iter().all(|l| l.mode == LayerMode::Fill));
    }

    #[test]
    fn import_into_existing_design_leaves_its_layers_alone() {
        use LayerMode::*;
        let mut p = Project::default();
        // existing design, arranged by the user: Cut above Fill, plus a Mark layer
        p.layers.push(Layer::with_mode(0, [10, 10, 10], Line));
        p.layers.push(Layer::with_mode(1, [20, 20, 20], Fill));
        p.layers.push(Layer::with_mode(2, [30, 30, 30], Mark));
        for layer in 0..3 {
            let id = p.alloc_id();
            p.objects.push(Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![]), nonzero_fill: false, link_base: None });
        }
        let svg = page(
            r##"<rect x="1" y="1" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="1" width="10" height="10" fill="#00ff00"/>"##,
        );
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        let existing: Vec<u32> = p.layers.iter().map(|l| l.id).filter(|id| *id < 3).collect();
        assert_eq!(existing, vec![0, 1, 2], "existing layers keep their relative order");
        // new engraving layer is placed after the last existing engraving layer, the cut at the end
        assert_eq!(layer_modes(&p), vec![Line, Fill, Fill, Mark, Line]);
        assert_eq!(p.layers.iter().map(|l| l.id).take(2).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(p.layers[2].color, [0, 255, 0]);
        assert_eq!(p.layers[3].id, 2);
        assert_eq!(p.layers[4].color, [255, 0, 0]);
        // old objects still on their layers; new ones on the new layers
        assert_eq!(p.objects[..3].iter().map(|o| o.layer).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(mode_of_object(&p, 3), (Line, [255, 0, 0]));
        assert_eq!(mode_of_object(&p, 4), (Fill, [0, 255, 0]));
    }

    #[test]
    fn user_arranged_order_survives_a_reimport() {
        let svg = page(
            r##"<rect x="1" y="1" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="1" width="10" height="10" fill="#00ff00"/>"##,
        );
        let mut p = Project::default();
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(layer_modes(&p), vec![LayerMode::Fill, LayerMode::Line]);
        // the user moves the cut layer to the top, then the linked file reloads
        p.layers.swap(0, 1);
        p.objects.clear();
        import_svg_str(&mut p, &svg, 0.02).unwrap();
        assert_eq!(layer_modes(&p), vec![LayerMode::Line, LayerMode::Fill]);
        assert_eq!(p.layers.len(), 2, "reload reuses the layers");
    }

    #[test]
    fn bitmap_import_lands_before_existing_cut_layers() {
        let dir = std::env::temp_dir().join(format!("fluidfire-import-order-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pic.png");
        std::fs::write(&file, png(10, 10, vec![0; 400])).unwrap();
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [255, 0, 0], LayerMode::Line));
        let id = p.alloc_id();
        p.objects.push(Object { id, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![]), nonzero_fill: false, link_base: None });
        let ids = import_bitmap(&mut p, &file, (400.0, 400.0)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(layer_modes(&p), vec![LayerMode::Image, LayerMode::Line]);
        assert_eq!(p.objects[0].layer, 0, "the cut object kept its layer");
        let img = p.objects.iter().find(|o| o.id == ids[0]).unwrap();
        assert_eq!(p.layer(img.layer).unwrap().mode, LayerMode::Image);
    }
}
