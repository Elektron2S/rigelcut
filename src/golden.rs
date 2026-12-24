//! Golden tests: pin the G-code produced for each fixture in `tests/fixtures/`.
//!
//! Snapshots live in `tests/golden/<fixture>.gcode`. To accept intended output
//! changes, run `UPDATE_GOLDEN=1 cargo test golden` and commit the diff.
//! Default `Settings` are used so the result never depends on the user's config.

use std::path::{Path, PathBuf};

use crate::gcode::{self, JobOptions};
use crate::model::{Layer, LeadKind, Seam, Settings};
use crate::preview_png;

const FIXTURES: &[&str] = &[
    "nested_squares_line.svg",
    "text_holes_fill.svg",
    "two_shapes_apart_fill.svg",
    "gradient_image.png",
    "circles_line.svg",
    "nested_squares_line_kerf.rcut",
    "circles_line_kerf.rcut",
    "nested_squares_line_tabs.rcut",
    "circles_line_tabs.rcut",
    "nested_squares_line_lead_in.rcut",
    "circles_line_lead_in.rcut",
    "overlap_script_line.svg",
    "overlap_script_line_weld.rcut",
    "text_holes_fill_45_xhatch.rcut",
    "two_shapes_apart_fill_45.rcut",
];

/// `.rcut` fixtures derived from an SVG fixture with a non-default setting
/// (golden G-code always uses defaults, so this is how a feature gets coverage).
/// `derived_fixtures_are_in_sync` regenerates them with `UPDATE_GOLDEN=1`.
/// (fixture written, SVG it is made from, layer setting applied to every layer)
type Derived = (&'static str, &'static str, fn(&mut Layer));
const DERIVED_FIXTURES: &[Derived] = &[
    ("nested_squares_line_kerf.rcut", "nested_squares_line.svg", kerf),
    ("circles_line_kerf.rcut", "circles_line.svg", kerf),
    ("nested_squares_line_tabs.rcut", "nested_squares_line.svg", tabs),
    ("circles_line_tabs.rcut", "circles_line.svg", tabs),
    ("nested_squares_line_lead_in.rcut", "nested_squares_line.svg", lead_in_straight),
    ("circles_line_lead_in.rcut", "circles_line.svg", lead_in_arc),
    ("overlap_script_line_weld.rcut", "overlap_script_line.svg", |l| l.weld = true),
];

/// Kerf offset exaggerated so it is visible in previews.
fn kerf(l: &mut Layer) {
    l.kerf_offset = 1.0;
}

/// 4 tabs of 2 mm (fewer fit on the small circles) on top of a 0.5 mm kerf
/// offset (tabs go on the offset path). One pass so the gaps show in previews.
fn tabs(l: &mut Layer) {
    l.kerf_offset = 0.5;
    l.tab_count = 4;
    l.tab_width = 2.0;
}

/// The tabs setup plus a lower-left seam, a 3 mm straight lead-in and 1 mm overcut.
fn lead_in_straight(l: &mut Layer) {
    tabs(l);
    l.seam = Seam::LowerLeft;
    l.lead_in = 3.0;
    l.lead_in_kind = LeadKind::Straight;
    l.overcut = 1.0;
}

/// Same with a 3 mm arc lead-in.
fn lead_in_arc(l: &mut Layer) {
    lead_in_straight(l);
    l.lead_in_kind = LeadKind::Arc;
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn gcode_for(fixture: &str, settings: &Settings) -> String {
    let project = crate::import::load_inputs(&[root().join("fixtures").join(fixture)], settings, |_, _| {}).unwrap();
    gcode::generate(&project, settings, &JobOptions::default())
}

fn check(fixture: &str) {
    check_with(fixture, &Settings::default(), "");
}

/// Same with G2/G3 arcs on; the snapshot is `<fixture>_arcs.gcode`.
fn check_arcs(fixture: &str) {
    check_with(fixture, &Settings { emit_arcs: true, ..Settings::default() }, "_arcs");
}

fn check_with(fixture: &str, settings: &Settings, suffix: &str) {
    let got = gcode_for(fixture, settings);
    // generating twice must give identical bytes (no HashMap order / float noise)
    assert_eq!(got, gcode_for(fixture, settings), "{fixture}: output is not deterministic");
    let stem = Path::new(fixture).file_stem().unwrap().to_string_lossy();
    let golden = root().join("golden").join(format!("{stem}{suffix}.gcode"));
    if std::env::var_os("UPDATE_GOLDEN").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
        std::fs::write(&golden, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&golden)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1 to create it)", golden.display()));
    if got != want {
        let (gl, wl): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
        let first = gl.iter().zip(&wl).position(|(a, b)| a != b).unwrap_or(gl.len().min(wl.len()));
        panic!(
            "{fixture}: G-code differs from {} at line {} (got {} lines, want {}):\n  got:  {:?}\n  want: {:?}\n\
             If the change is intended, run `UPDATE_GOLDEN=1 cargo test golden` and commit the snapshot.",
            golden.display(),
            first + 1,
            gl.len(),
            wl.len(),
            gl.get(first),
            wl.get(first)
        );
    }
}

#[test]
fn golden_nested_squares_line() {
    check(FIXTURES[0]);
}

#[test]
fn golden_text_holes_fill() {
    check(FIXTURES[1]);
}

#[test]
fn golden_two_shapes_apart_fill() {
    check(FIXTURES[2]);
}

#[test]
fn golden_gradient_image() {
    check(FIXTURES[3]);
}

#[test]
fn golden_circles_line() {
    check(FIXTURES[4]);
}

#[test]
fn golden_nested_squares_line_kerf() {
    check(FIXTURES[5]);
}

#[test]
fn golden_circles_line_kerf() {
    check(FIXTURES[6]);
}

#[test]
fn golden_nested_squares_line_tabs() {
    check(FIXTURES[7]);
}

#[test]
fn golden_circles_line_tabs() {
    check(FIXTURES[8]);
}

#[test]
fn golden_nested_squares_line_lead_in() {
    check(FIXTURES[9]);
}

#[test]
fn golden_circles_line_lead_in() {
    check(FIXTURES[10]);
}

#[test]
fn golden_overlap_script_line() {
    check(FIXTURES[11]);
}

#[test]
fn golden_overlap_script_line_weld() {
    check(FIXTURES[12]);
}

#[test]
fn derived_fixtures_are_in_sync() {
    let settings = Settings::default();
    for (name, svg, set) in DERIVED_FIXTURES {
        let mut project = crate::import::load_inputs(&[root().join("fixtures").join(svg)], &settings, |_, _| {}).unwrap();
        project.layers.iter_mut().for_each(set);
        let want = serde_json::to_string_pretty(&project).unwrap() + "\n";
        let path = root().join("fixtures").join(name);
        if std::env::var_os("UPDATE_GOLDEN").is_some_and(|v| v == "1") {
            std::fs::write(&path, &want).unwrap();
            continue;
        }
        let got = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(got == want, "{} is stale: run `UPDATE_GOLDEN=1 cargo test golden derived_fixtures`", path.display());
    }
}

#[test]
fn golden_text_holes_fill_45_xhatch() {
    check(FIXTURES[13]);
}

#[test]
fn golden_two_shapes_apart_fill_45() {
    check(FIXTURES[14]);
}

#[test]
fn preview_png_has_requested_width() {
    let settings = Settings::default();
    let project = crate::import::load_inputs(&[root().join("fixtures").join("text_holes_fill.svg")], &settings, |_, _| {}).unwrap();
    let g = gcode::generate(&project, &settings, &JobOptions::default());
    let (segs, stats) = gcode::interpret(&g, &settings, 18000.0, 2000.0);
    let spans = preview_png::layer_spans(&g, &project, &settings);
    assert_eq!(spans.len(), 1);
    let opts = preview_png::RenderOptions {
        width: 640,
        view: preview_png::View::Job,
        bed: (settings.bed_width, settings.bed_height),
        s_max: settings.s_max,
        title: "text_holes_fill.svg".into(),
        gcode_bytes: g.len(),
    };
    let img = preview_png::render(&segs, &stats, &spans, &opts).unwrap();
    assert_eq!(img.width(), 640);
    assert!(img.height() > 100);
    // the fill is black: plenty of dark pixels must be present
    let dark = img.pixels().filter(|p| p[0] < 100 && p[1] < 100 && p[2] < 100).count();
    assert!(dark > 1000, "only {dark} dark pixels");
    // and the render is deterministic
    assert_eq!(img, preview_png::render(&segs, &stats, &spans, &opts).unwrap());
}

#[test]
fn golden_circles_line_arcs() {
    check_arcs(FIXTURES[4]);
}

#[test]
fn golden_nested_squares_line_kerf_arcs() {
    check_arcs(FIXTURES[5]);
}

#[test]
fn golden_circles_line_lead_in_arcs() {
    check_arcs(FIXTURES[10]);
}

/// With arcs on, every burned point of the interpreted job lies within the
/// curve tolerance (+ preview chords + 3-decimal rounding) of the G1 job's
/// burn moves, and the burn length barely changes.
#[test]
fn arcs_stay_on_the_polyline_for_fixtures() {
    use crate::geom::{dist_point_segment, P};
    let off = Settings::default();
    let on = Settings { emit_arcs: true, ..Settings::default() };
    for fixture in ["circles_line.svg", "nested_squares_line_kerf.rcut", "circles_line_lead_in.rcut"] {
        let burns = |s: &Settings| {
            let (segs, stats) = gcode::interpret(&gcode_for(fixture, s), s, 18000.0, 2000.0);
            (segs.into_iter().filter(|g| g.s.is_some()).map(|g| (g.a, g.b)).collect::<Vec<(P, P)>>(), stats)
        };
        let ((a, sa), (b, sb)) = (burns(&on), burns(&off));
        let worst = a
            .iter()
            .flat_map(|&(p, q)| [p, q, P::new((p.x + q.x) / 2.0, (p.y + q.y) / 2.0)])
            .map(|p| b.iter().map(|&(c, d)| dist_point_segment(p, c, d)).fold(f64::INFINITY, f64::min))
            .fold(0.0, f64::max);
        eprintln!("{fixture}: max deviation {worst:.4} mm, burn {:.3} vs {:.3} mm", sa.cut_mm, sb.cut_mm);
        assert!(worst <= off.curve_tolerance + 0.005 + 0.001, "{fixture}: max deviation {worst}");
        assert!((sa.cut_mm - sb.cut_mm).abs() < 1e-3 * sb.cut_mm, "{fixture}: {} vs {}", sa.cut_mm, sb.cut_mm);
    }
}

/// Box vs hull framing for two fixtures. Always checks that the hull frame
/// is a tighter closed loop inside the box; with `FRAME_PREVIEW_DIR=dir` it
/// also writes `<fixture>.frame.png` (job + box frame in blue + hull frame in
/// red, burned at 100% so both show) and `<fixture>.frame.txt` (ASCII).
#[test]
fn frame_box_vs_hull_previews() {
    use crate::geom::{BBox, P};
    use crate::model::FrameShape;
    let out_dir = std::env::var_os("FRAME_PREVIEW_DIR").map(PathBuf::from);
    for fixture in ["two_shapes_apart_fill.svg", "circles_line.svg"] {
        // preview only: burn the frame at 100% so it is visible
        let settings = Settings { frame_power: 100.0, ..Settings::default() };
        let project = crate::import::load_inputs(&[root().join("fixtures").join(fixture)], &settings, |_, _| {}).unwrap();
        let bb = project.output_bbox();
        let boxed = gcode::frame_outline(&project, FrameShape::Box);
        let hull = gcode::frame_outline(&project, FrameShape::Hull);
        let perim = |pts: &[P]| pts.windows(2).map(|w| w[0].dist(w[1])).sum::<f64>();
        assert_eq!(hull.first(), hull.last(), "{fixture}");
        assert!(hull.iter().all(|p| bb.contains(*p)), "{fixture}: hull leaves bbox");
        assert!(perim(&hull) < perim(&boxed), "{fixture}: hull {} !< box {}", perim(&hull), perim(&boxed));
        // the box frame G-code is byte-identical to the pre-existing bbox frame
        assert_eq!(gcode::frame_path(&boxed, &settings, &JobOptions::default()), gcode::frame(&bb, &settings, &JobOptions::default()));

        let Some(dir) = &out_dir else { continue };
        std::fs::create_dir_all(dir).unwrap();
        let job = gcode::generate(&project, &settings, &JobOptions::default());
        let fbox = gcode::frame_path(&boxed, &settings, &JobOptions::default());
        let fhull = gcode::frame_path(&hull, &settings, &JobOptions::default());
        let mut spans = preview_png::layer_spans(&job, &project, &settings);
        let n_job = gcode::interpret(&job, &settings, 18000.0, 2000.0).0.len();
        let n_box = gcode::interpret(&format!("{job}{fbox}"), &settings, 18000.0, 2000.0).0.len();
        spans.push(preview_png::LayerSpan { first_seg: n_job, name: "Frame: Box".into(), color: [30, 90, 230] });
        spans.push(preview_png::LayerSpan { first_seg: n_box, name: "Frame: Hull".into(), color: [220, 30, 30] });
        let all = format!("{job}{fbox}{fhull}");
        let (segs, stats) = gcode::interpret(&all, &settings, 18000.0, 2000.0);
        let opts = preview_png::RenderOptions {
            width: 1000,
            view: preview_png::View::Job,
            bed: (settings.bed_width, settings.bed_height),
            s_max: settings.s_max,
            title: format!("{fixture} — blue: Frame Box, red: Frame Hull"),
            gcode_bytes: all.len(),
        };
        let stem = Path::new(fixture).file_stem().unwrap().to_string_lossy().to_string();
        preview_png::render(&segs, &stats, &spans, &opts).unwrap().save(dir.join(format!("{stem}.frame.png"))).unwrap();

        // ASCII: '#' job burn, 'B' box frame, 'H' hull frame (H wins over B)
        let (cols, rows) = (72usize, 30usize);
        let mut grid = vec![vec![' '; cols]; rows];
        let view = BBox { min: P::new(bb.min.x - 2.0, bb.min.y - 2.0), max: P::new(bb.max.x + 2.0, bb.max.y + 2.0) };
        let mut plot = |a: P, b: P, ch: char| {
            let steps = ((a.dist(b) / view.width().max(view.height())) * 400.0).ceil().max(1.0) as usize;
            for i in 0..=steps {
                let t = i as f64 / steps as f64;
                let p = P::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                let c = (((p.x - view.min.x) / view.width()) * (cols - 1) as f64).round() as usize;
                let r = (((view.max.y - p.y) / view.height()) * (rows - 1) as f64).round() as usize;
                let cell = &mut grid[r.min(rows - 1)][c.min(cols - 1)];
                if ch == 'H' || *cell == ' ' || (ch == 'B' && *cell == '#') {
                    *cell = ch;
                }
            }
        };
        for s in segs[..n_job].iter().filter(|s| s.s.is_some()) {
            plot(s.a, s.b, '#');
        }
        for w in boxed.windows(2) {
            plot(w[0], w[1], 'B');
        }
        for w in hull.windows(2) {
            plot(w[0], w[1], 'H');
        }
        let mut txt = format!(
            "{fixture}: '#' job burn, 'B' Frame: Box ({:.1} mm), 'H' Frame: Hull ({:.1} mm, {} vertices)\n",
            perim(&boxed),
            perim(&hull),
            hull.len() - 1
        );
        for row in grid {
            txt.push_str(row.iter().collect::<String>().trim_end());
            txt.push('\n');
        }
        std::fs::write(dir.join(format!("{stem}.frame.txt")), &txt).unwrap();
    }
}
