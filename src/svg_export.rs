//! Write the project as an Inkscape-friendly SVG (mm units, one Inkscape layer per
//! RigelCut layer). Importing the result gives back the same world coordinates.

use std::fmt::Write as _;

use i_overlay::core::fill_rule::FillRule;
use i_overlay::float::{overlay::OverlayOptions, simplify::SimplifyShape};

use crate::geom::{Affine, P};
use crate::model::{LayerMode, ObjKind, Project};

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

fn has_fillable_area(points: &[P], rule: FillRule) -> bool {
    if points.len() < 3 {
        return false;
    }
    let contour: Vec<_> = points.iter().map(|p| [p.x, p.y]).collect();
    let mut options = OverlayOptions::default();
    options.min_output_area = 1e-9;
    !contour.simplify_shape_custom_as::<i64>(rule, options, Default::default()).is_empty()
}

/// `page` = (width, height) in mm; the page's bottom-left is the bed origin.
pub fn to_svg(project: &Project, page: (f64, f64)) -> String {
    use base64::Engine;
    let (w, h) = page;
    let flip = Affine { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: 0.0, f: h };
    let mut out = String::new();
    let _ = writeln!(out, r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape" width="{w}mm" height="{h}mm" viewBox="0 0 {w} {h}">"#
    );
    for layer in &project.layers {
        let objs: Vec<_> = project.objects.iter().filter(|o| o.layer == layer.id).collect();
        if objs.is_empty() {
            continue;
        }
        let _ = writeln!(out, r#"  <g inkscape:groupmode="layer" id="fb-layer-{}" inkscape:label="{}">"#, layer.id, esc(&layer.name));
        let color = hex(layer.color);
        for o in objs {
            match &o.kind {
                ObjKind::Vector(_) => {
                    let fill = layer.svg_mode.unwrap_or(layer.mode) == LayerMode::Fill;
                    let (rule, rule_name) = if o.nonzero_fill { (FillRule::NonZero, "nonzero") } else { (FillRule::EvenOdd, "evenodd") };
                    let mut d = String::new();
                    let mut stroke_fallback = String::new();
                    for p in o.world_paths() {
                        let data = if fill && !p.closed && !has_fillable_area(&p.pts, rule) { &mut stroke_fallback } else { &mut d };
                        let mut pts = p.pts;
                        if p.closed && pts.len() > 1 && pts[0].dist(*pts.last().unwrap()) < 1e-9 {
                            pts.pop();
                        }
                        for (i, q) in pts.iter().enumerate() {
                            let _ = write!(data, "{}{:.4} {:.4} ", if i == 0 { "M" } else { "L" }, q.x, h - q.y);
                        }
                        if p.closed {
                            data.push_str("Z ");
                        }
                    }
                    let stroke_suffix = if d.is_empty() { "" } else { "-stroke" };
                    for (data, fill, suffix) in [(&d, fill, ""), (&stroke_fallback, false, stroke_suffix)] {
                        if data.is_empty() {
                            continue;
                        }
                        let style = if fill {
                            format!("fill:{color};fill-rule:{rule_name};stroke:none")
                        } else {
                            format!("fill:none;stroke:{color};stroke-width:0.2")
                        };
                        let _ = writeln!(out, r#"    <path id="fb-{}{suffix}" style="{style}" d="{}"/>"#, o.id, data.trim_end());
                    }
                }
                ObjKind::Image(img) => {
                    let Ok(png) = img.to_png_bytes() else { continue };
                    // SVG pixel (s,t), t down  ->  unit square (u,v), v up  ->  world  ->  page
                    let (pw, ph) = (img.width as f64, img.height as f64);
                    let px_to_unit = Affine { a: 1.0 / pw, b: 0.0, c: 0.0, d: -1.0 / ph, e: 0.0, f: 1.0 };
                    let m = flip.then_after(&o.transform).then_after(&px_to_unit);
                    let id = o.id;
                    if let Some(clip) = &img.clip {
                        let mut d = String::new();
                        for contour in clip {
                            for (i, p) in contour.iter().enumerate() {
                                let _ = write!(d, "{}{} {} ", if i == 0 { "M" } else { "L" }, p.x * pw, (1.0 - p.y) * ph);
                            }
                            d.push_str("Z ");
                        }
                        let _ = writeln!(out, r#"    <defs><clipPath id="fb-clip-{id}"><path clip-rule="evenodd" d="{d}"/></clipPath></defs>"#);
                    }
                    let clip_attr = img.clip.as_ref().map_or_else(String::new, |_| format!(r#" clip-path="url(#fb-clip-{id})""#));
                    let _ = writeln!(
                        out,
                        r#"    <image id="fb-{id}" width="{pw}" height="{ph}" preserveAspectRatio="none" transform="matrix({} {} {} {} {} {})"{clip_attr} xlink:href="data:image/png;base64,{}"/>"#,
                        m.a,
                        m.b,
                        m.c,
                        m.d,
                        m.e,
                        m.f,
                        base64::engine::general_purpose::STANDARD.encode(png)
                    );
                }
            }
        }
        let _ = writeln!(out, "  </g>");
    }
    out.push_str("</svg>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Layer, Object, PathData, RasterImage};
    use crate::testgen::{TestKind, TestParams, generate};
    use std::sync::Arc;

    #[test]
    fn roundtrip_keeps_world_coordinates() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [255, 0, 0], LayerMode::Line));
        p.layers.push(Layer::with_mode(1, [0, 0, 255], LayerMode::Fill));
        p.layers.push(Layer::with_mode(2, [0, 0, 0], LayerMode::Image));
        let sq = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 5.0), P::new(0.0, 5.0), P::new(0.0, 0.0)], closed: true };
        p.objects.push(Object { id: 1, layer: 0, transform: Affine::translate(20.0, 30.0), kind: ObjKind::Vector(vec![sq.clone()]), nonzero_fill: false, link_base: None });
        p.objects.push(Object { id: 2, layer: 1, transform: Affine::translate(100.0, 200.0), kind: ObjKind::Vector(vec![sq]), nonzero_fill: false, link_base: None });
        let img = RasterImage::new(4, 2, vec![0, 50, 100, 150, 200, 250, 255, 10]);
        let t = Affine::translate(50.0, 60.0).then_after(&Affine::rotate_deg(30.0)).then_after(&Affine::scale(40.0, 20.0));
        p.objects.push(Object { id: 3, layer: 2, transform: t, kind: ObjKind::Image(Arc::new(img)), nonzero_fill: false, link_base: None });

        let svg = to_svg(&p, (400.0, 400.0));
        let mut q = Project::default();
        crate::import::import_svg_str(&mut q, &svg, 0.01).unwrap();
        assert_eq!(q.objects.len(), 3);
        for (a, b) in p.objects.iter().zip(&q.objects) {
            let (ba, bb) = (a.bbox(), b.bbox());
            assert!(ba.min.dist(bb.min) < 1e-3 && ba.max.dist(bb.max) < 1e-3, "{ba:?} vs {bb:?}");
        }
        let ObjKind::Image(i2) = &q.objects[2].kind else { panic!() };
        assert_eq!(i2.luma, vec![0, 50, 100, 150, 200, 250, 255, 10]);
        assert_eq!(i2.alpha, vec![255; 8]);
        let c1 = p.objects[2].image_corners();
        let c2 = q.objects[2].image_corners();
        for (x, y) in c1.iter().zip(c2.iter()) {
            assert!(x.dist(*y) < 1e-3, "{c1:?} vs {c2:?}");
        }
        assert_eq!(q.layer(q.objects[0].layer).unwrap().color, [255, 0, 0]);
        assert_eq!(q.layer(q.objects[1].layer).unwrap().mode, LayerMode::Fill);
    }

    #[test]
    fn roundtrip_preserves_image_alpha() {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Image));
        let img = RasterImage::with_alpha(3, 1, vec![0, 255, 128], vec![0, 128, 255]);
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::scale(30.0, 10.0),
            kind: ObjKind::Image(Arc::new(img)),
            nonzero_fill: false,
            link_base: None,
        });
        let svg = to_svg(&p, (400.0, 400.0));
        let mut q = Project::default();
        crate::import::import_svg_str(&mut q, &svg, 0.01).unwrap();
        let ObjKind::Image(i2) = &q.objects[0].kind else { panic!() };
        assert_eq!(i2.luma, vec![0, 255, 128]);
        assert_eq!(i2.alpha, vec![0, 128, 255]);
    }

    #[test]
    fn roundtrip_keeps_score_cell_on_its_mark_layer() {
        let mut p = Project::default();
        let bed = (400.0, 400.0);
        let params = TestParams {
            cols: 1,
            rows: 1,
            labels: false,
            border: true,
            ..TestParams::defaults(TestKind::Score)
        };
        generate(&mut p, &params, bed, 0.02).unwrap();
        let mark = p.objects[0].layer;
        let cut = p.objects[1].layer;
        let mark_color = p.layer(mark).unwrap().color;

        for cut_color in [p.layer(cut).unwrap().color, mark_color] {
            let mut p = p.clone();
            p.layer_mut(cut).unwrap().color = cut_color;
            let svg = to_svg(&p, bed);

            for _ in 0..2 {
                p.objects.clear();
                crate::import::import_svg_str(&mut p, &svg, 0.02).unwrap();

                let cell = p.layer(p.objects[0].layer).unwrap();
                assert_eq!(
                    (cell.id, cell.mode, cell.speed, cell.power),
                    (mark, LayerMode::Mark, 1000.0, 8.0)
                );
                assert_eq!(p.objects[1].layer, cut);
                assert_eq!(p.layer(cut).unwrap().mode, LayerMode::Line);
                assert_eq!(p.layers.len(), 2);
            }
        }
    }

    #[test]
    fn roundtrip_keeps_layer_settings_after_output_mode_edit() {
        let mut p = Project::default();
        let original = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
            <rect x="5" y="5" width="10" height="10" fill="#ff0000"/>
            <rect x="25" y="5" width="10" height="10" fill="none" stroke="#ff0000"/>
        </svg>"##;
        crate::import::import_svg_str(&mut p, original, 0.01).unwrap();
        let (fill, line) = (p.objects[0].layer, p.objects[1].layer);
        let layer = p.layer_mut(fill).unwrap();
        layer.mode = LayerMode::Line;
        layer.power = 42.0;

        let svg = to_svg(&p, (50.0, 50.0));
        p.objects.clear();
        crate::import::import_svg_str(&mut p, &svg, 0.01).unwrap();

        assert_eq!(p.layers.len(), 2);
        assert_eq!(p.objects[0].layer, fill);
        assert_eq!(p.objects[1].layer, line);
        let layer = p.layer(fill).unwrap();
        assert_eq!((layer.mode, layer.power), (LayerMode::Line, 42.0));
    }

    #[test]
    fn open_fill_contour_roundtrips_to_its_fill_layer() {
        let mut p = Project::default();
        let original = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
            <path d="M5 5 L15 5 L10 15" fill="#ff0000"/>
            <path d="M25 5 L35 15 L25 15 L35 5" fill="#ff0000" fill-rule="evenodd"/>
        </svg>"##;
        crate::import::import_svg_str(&mut p, original, 0.01).unwrap();
        let fill = p.objects[0].layer;
        p.layer_mut(fill).unwrap().power = 42.0;
        assert!(p.objects.iter().flat_map(Object::world_paths).all(|path| !path.closed));

        let svg = to_svg(&p, (50.0, 50.0));
        p.objects.clear();
        crate::import::import_svg_str(&mut p, &svg, 0.01).unwrap();

        assert_eq!(p.layers.len(), 1);
        assert_eq!(p.objects.len(), 2);
        assert!(p.objects.iter().all(|o| o.layer == fill));
        let layer = p.layer(fill).unwrap();
        assert_eq!((layer.mode, layer.power), (LayerMode::Fill, 42.0));
    }

    #[test]
    fn closed_zero_area_contour_roundtrips_on_its_fill_layer() {
        let mut p = Project::default();
        let original = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
            <path d="M5 5 H20 V20 H5 Z M8 8 L12 8 L12 12 L12 8 Z" fill="#ff0000" fill-rule="evenodd"/>
        </svg>"##;
        crate::import::import_svg_str(&mut p, original, 0.01).unwrap();
        let fill = p.objects[0].layer;
        let paths = p.objects[0].world_paths();
        assert_eq!(paths.len(), 2);
        assert!(paths[1].closed && !has_fillable_area(&paths[1].pts, FillRule::EvenOdd));

        let svg = to_svg(&p, (50.0, 50.0));
        p.objects.clear();
        crate::import::import_svg_str(&mut p, &svg, 0.01).unwrap();

        assert_eq!(p.layers.len(), 1);
        assert_eq!(p.objects.len(), 1);
        assert_eq!(p.objects[0].layer, fill);
        assert_eq!(p.objects[0].world_paths().len(), 2);
    }

    #[test]
    fn open_path_on_an_edited_fill_layer_exports_with_a_stroke() {
        let mut p = Project::default();
        let original = r##"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
            <rect x="5" y="5" width="10" height="10" fill="#ff0000" fill-rule="evenodd"/>
            <path d="M25 5 L35 5" fill="none" stroke="black"/>
            <path d="M25 20 L30 25 L35 30" fill="none" stroke="black"/>
        </svg>"##;
        crate::import::import_svg_str(&mut p, original, 0.01).unwrap();
        let fill = p.objects[0].layer;
        p.layer_mut(fill).unwrap().mode = LayerMode::Line;
        p.objects[1].layer = fill;
        p.objects[2].layer = fill;

        let svg = to_svg(&p, (50.0, 50.0));
        assert!(svg.contains(r#"id="fb-2" style="fill:none;stroke:#ff0000;stroke-width:0.2""#), "{svg}");
        assert!(svg.contains(r#"id="fb-3" style="fill:none;stroke:#ff0000;stroke-width:0.2""#), "{svg}");
        assert!(svg.contains(r#"id="fb-1" style="fill:#ff0000;fill-rule:evenodd;stroke:none""#), "{svg}");
    }

    #[test]
    fn layer_names_are_escaped_and_styles_follow_mode() {
        let mut p = Project::default();
        p.layers.push(Layer { name: r#"A&B <"x">"#.into(), ..Layer::with_mode(0, [18, 52, 86], LayerMode::Fill) });
        p.layers.push(Layer::with_mode(1, [0, 0, 0], LayerMode::Line));
        p.layers.push(Layer::with_mode(2, [9, 9, 9], LayerMode::Line)); // no objects
        let open = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0)], closed: false };
        let closed = PathData { pts: vec![P::new(0.0, 0.0), P::new(10.0, 0.0), P::new(10.0, 10.0), P::new(0.0, 0.0)], closed: true };
        p.objects.push(Object { id: 7, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![closed]), nonzero_fill: false, link_base: None });
        p.objects.push(Object { id: 8, layer: 1, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![open]), nonzero_fill: false, link_base: None });
        let svg = to_svg(&p, (100.0, 50.0));
        assert!(svg.contains(r#"inkscape:label="A&amp;B &lt;&quot;x&quot;>""#), "{svg}");
        assert!(svg.contains("fill:#123456;fill-rule:evenodd;stroke:none"));
        assert!(svg.contains("fill:none;stroke:#000000"));
        assert!(svg.contains(r#"width="100mm" height="50mm""#));
        assert!(!svg.contains("fb-layer-2"), "empty layers are left out");
        // y is flipped onto the page; closing duplicate point dropped in favour of Z
        assert!(svg.contains(r#"id="fb-7" style="fill:#123456;fill-rule:evenodd;stroke:none" d="M0.0000 50.0000 L10.0000 50.0000 L10.0000 40.0000 Z""#), "{svg}");
        assert!(svg.contains(r#"d="M0.0000 50.0000 L10.0000 50.0000""#), "open path has no Z: {svg}");
    }

    #[test]
    fn empty_project_is_valid_svg() {
        let svg = to_svg(&Project::default(), (10.0, 10.0));
        assert!(svg.starts_with("<?xml"));
        assert!(svg.trim_end().ends_with("</svg>"));
        let mut q = Project::default();
        assert!(crate::import::import_svg_str(&mut q, &svg, 0.01).unwrap().is_empty());
    }
}
