// Release builds are GUI programs on Windows, so no console window opens next to the app.
// Command-line modes reattach to the console they were started from (see attach_parent_console).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
#[cfg(target_os = "linux")]
mod file_picker;
mod icons;
mod ipc;
#[cfg(target_os = "macos")]
mod macos_urls;
mod materials_ui;
mod portscan;
mod recent;
mod remote_open;
mod uiutil;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rigelcut::{
    arrange, device, discover, dxf, gcode, geom, i18n, import, jobgen, joblog, machine, machine_state,
    materials, model, nest, preview_png, pulse, resume, svg_export, testgen, updater, viewcache, weld,
};

const USAGE: &str = "usage: rigelcut [FILE...]                 open/import files in the GUI
                                            laser engraving software compatible with FluidNC and GRBL
       rigelcut --link SVG [--from COPY]   live-link SVG (reload on save); used by Inkscape
       rigelcut --export OUT.gcode [--stats-json OUT.json] [--default-settings] FILE...
                                            import files (SVG, DXF, images) and write G-code (no GUI)
       rigelcut --preview-png OUT.png [--width 1600] [--bed] [--stats-json OUT.json]
                 [--default-settings] FILE...   render a toolpath preview (+ OUT.stats.json)
       rigelcut --fill-svg OUT.rcut FILLER.svg [--gap MM] [--margin MM] [--rot-step DEG]
                 [--max N] [--no-holes] [--default-settings] FILE...
                                            fill the empty bed space around FILE... with copies
       rigelcut --search                   find laser controllers on WiFi
       rigelcut --test engrave|fill|image|score|score-spiral|cut[,KIND...] OUT.gcode|OUT.svg
                                            write default material test(s); with several kinds they share one job";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}

/// Import files the way `--export` does (a project file replaces the design, SVGs and
/// bitmaps are added).
fn load_inputs(inputs: &[std::path::PathBuf], settings: &model::Settings) -> anyhow::Result<model::Project> {
    import::load_inputs(inputs, settings, |f, note| eprintln!("{}: {note}", f.display()))
}

/// Options shared by the headless commands, removed from `args`.
struct HeadlessOpts {
    stats_json: Option<std::path::PathBuf>,
    width: u32,
    bed: bool,
    default_settings: bool,
}

fn take_headless_opts(args: &mut Vec<std::path::PathBuf>) -> HeadlessOpts {
    let mut o = HeadlessOpts { stats_json: None, width: 1600, bed: false, default_settings: false };
    let mut i = 0;
    while i < args.len() {
        match args[i].to_str() {
            Some("--stats-json") if i + 1 < args.len() => {
                o.stats_json = Some(args.remove(i + 1));
                args.remove(i);
            }
            Some("--width") if i + 1 < args.len() => {
                let Some(w) = args[i + 1].to_str().and_then(|w| w.parse().ok()) else { usage() };
                o.width = w;
                args.drain(i..i + 2);
            }
            Some("--bed") => {
                o.bed = true;
                args.remove(i);
            }
            Some("--default-settings") => {
                o.default_settings = true;
                args.remove(i);
            }
            _ => i += 1,
        }
    }
    o
}

fn file_names(inputs: &[std::path::PathBuf]) -> Vec<String> {
    inputs.iter().map(|f| f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned())).collect()
}

fn write_stats_json(path: &std::path::Path, value: &serde_json::Value) -> anyhow::Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(value)? + "\n")?;
    Ok(())
}

fn headless_stats(gcode: &str, settings: &model::Settings) -> gcode::Stats {
    let (_, stats) = gcode::interpret_with(
        gcode,
        settings,
        gcode::EST_MAX_RATE,
        gcode::EST_ACCEL,
        false,
        &|_| true,
    )
    .expect("interpretation without a cancel hook cannot be cancelled");
    stats
}

fn resolved_output_path(path: &Path) -> Option<PathBuf> {
    let mut path = path.to_path_buf();
    let mut seen = HashSet::new();
    loop {
        if let Ok(resolved) = std::fs::canonicalize(&path) {
            return Some(resolved);
        }
        let parent = path.parent()?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let resolved = std::fs::canonicalize(parent).ok()?.join(path.file_name()?);
        let Ok(target) = std::fs::read_link(&path) else {
            return Some(resolved);
        };
        if !seen.insert(resolved) {
            return None;
        }
        path = parent.join(target);
    }
}

fn check_stats_path(
    out: &Path,
    output_kind: &str,
    stats: &Path,
    stats_kind: &str,
) -> anyhow::Result<()> {
    let collision = out == stats
        || resolved_output_path(out)
            .zip(resolved_output_path(stats))
            .is_some_and(|(out, stats)| out == stats);
    anyhow::ensure!(
        !collision,
        "{stats_kind} path '{}' and {output_kind} output path '{}' refer to the same file",
        stats.display(),
        out.display()
    );
    Ok(())
}

fn export(out: &std::path::Path, inputs: &[std::path::PathBuf], o: &HeadlessOpts) -> anyhow::Result<()> {
    if let Some(stats) = &o.stats_json {
        check_stats_path(out, "G-code", stats, "--stats-json")?;
    }
    let settings = if o.default_settings { model::Settings::default() } else { model::Settings::load()? };
    let project = load_inputs(inputs, &settings)?;
    let gcode::GeneratedJob { gcode: g, notices } = gcode::generate_job(&project, &settings, &gcode::JobOptions::default());
    let stats = headless_stats(&g, &settings);
    std::fs::write(out, &g)?;
    if let Some(j) = &o.stats_json {
        write_stats_json(j, &preview_png::stats_json(&stats, g.len(), &project, &file_names(inputs)))?;
    }
    for l in &project.layers {
        eprintln!(
            "layer {:<6} {:<5} {:>6.0} mm/min {:>5.1}% x{} output={}",
            l.name,
            l.mode.label(),
            l.speed,
            l.power,
            l.passes,
            l.output
        );
    }
    for notice in notices {
        eprintln!("warning: {notice}");
    }
    eprintln!(
        "wrote {} ({} lines, burn {:.0} mm, travel {:.0} mm, est. {})",
        out.display(),
        stats.lines,
        stats.cut_mm,
        stats.rapid_mm,
        gcode::fmt_duration(stats.seconds)
    );
    Ok(())
}

fn preview(out: &std::path::Path, inputs: &[std::path::PathBuf], o: &HeadlessOpts) -> anyhow::Result<()> {
    preview_png::validate_width(o.width)?;
    if let Some(stats) = &o.stats_json {
        check_stats_path(out, "PNG", stats, "--stats-json")?;
    }
    let sidecar = out.with_extension("stats.json");
    check_stats_path(out, "PNG", &sidecar, "default stats JSON")?;
    let settings = if o.default_settings { model::Settings::default() } else { model::Settings::load()? };
    let project = load_inputs(inputs, &settings)?;
    let g = gcode::generate(&project, &settings, &gcode::JobOptions::default());
    let (segs, stats, layer_offsets) = gcode::interpret_with_layers(&g, &settings, 18000.0, 2000.0);
    let names = file_names(inputs);
    let opts = preview_png::RenderOptions {
        width: o.width,
        view: if o.bed { preview_png::View::Bed } else { preview_png::View::Job },
        bed: (settings.bed_width, settings.bed_height),
        s_max: settings.s_max,
        title: names.join(" + "),
        gcode_bytes: g.len(),
    };
    let spans = preview_png::layer_spans_from_offsets(&project, &layer_offsets);
    let img = preview_png::render(&segs, &stats, &spans, &opts)?;
    img.save(out)?;
    let json = preview_png::stats_json(&stats, g.len(), &project, &names);
    write_stats_json(&sidecar, &json)?;
    if let Some(j) = &o.stats_json {
        write_stats_json(j, &json)?;
    }
    eprintln!(
        "wrote {} ({}x{}; {} lines, burn {:.0} mm, travel {:.0} mm, est. {})",
        out.display(),
        img.width(),
        img.height(),
        stats.lines,
        stats.cut_mm,
        stats.rapid_mm,
        gcode::fmt_duration(stats.seconds)
    );
    Ok(())
}

fn fill_svg(
    out: &std::path::Path,
    filler: &std::path::Path,
    inputs: &[std::path::PathBuf],
    o: &HeadlessOpts,
    opts: nest::NestOptions,
    use_holes: bool,
) -> anyhow::Result<()> {
    let settings = if o.default_settings { model::Settings::default() } else { model::Settings::load()? };
    let mut project = load_inputs(inputs, &settings)?;
    let bed = geom::BBox { min: geom::P::default(), max: geom::P::new(settings.bed_width, settings.bed_height) };
    let plan = nest::prepare_fill(&project, filler, settings.curve_tolerance, nest::rect_area(&bed), &[], use_holes, opts)?;
    if let Some(note) = &plan.import_notice {
        eprintln!("{}: {note}", filler.display());
    }
    let t0 = std::time::Instant::now();
    let r = nest::nest(&plan.input);
    let secs = t0.elapsed().as_secs_f64();
    nest::commit_fill(&mut project, &plan, &r.placements);
    project.save(out)?;
    let mut rot: Vec<String> = Vec::new();
    for a in &r.angles {
        let s = format!("{a}°");
        if !rot.contains(&s) {
            rot.push(s);
        }
    }
    eprintln!(
        "wrote {} ({} copies, rotations used: {}, grid {:.3} mm, {:.2} s)",
        out.display(),
        r.placements.len(),
        if rot.is_empty() { "-".into() } else { rot.join(" ") },
        r.resolution,
        secs
    );
    Ok(())
}

/// A GUI-subsystem exe gets no console, so `--help`, `--export` and friends would print
/// nothing when run from a terminal. Attach to the parent's console when there is one and
/// output is not already redirected (to a pipe or file, as in the CLI tests).
#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: plain Win32 calls that take no pointers; failure (no parent console) is harmless.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    attach_parent_console();
    let mut files: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    #[cfg(target_os = "linux")]
    if files.first().is_some_and(|f| f.as_os_str() == "--check-file-picker") {
        if !file_picker::available() {
            eprintln!("{}", file_picker::UNAVAILABLE);
            std::process::exit(1);
        }
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--help" || f.as_os_str() == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--search") {
        let found = discover::search(|_, _| {});
        if found.is_empty() {
            eprintln!("no laser controller found");
        }
        for f in found {
            println!("{}\t{}\t{}", f.url(), f.name, f.status);
        }
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--test") {
        let (Some(kinds), Some(out)) = (files.get(1).and_then(|k| k.to_str()), files.get(2)) else { usage() };
        // one test, or several separated by commas (e.g. engrave,cut): all in one job
        let Some(kinds) = kinds.split(',').map(testgen::parse_kind).collect::<Option<Vec<_>>>() else { usage() };
        let settings = match model::Settings::load() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        };
        let bed = (settings.bed_width, settings.bed_height);
        let mut p = model::Project::default();
        for (kind, cell_shape) in kinds {
            let t = testgen::TestParams { border: true, cell_shape, ..testgen::TestParams::defaults(kind) };
            if let Err(e) = testgen::add_test(&mut p, &t, bed, settings.curve_tolerance, true) {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        }
        let g = gcode::generate(&p, &settings, &gcode::JobOptions::default());
        let st = headless_stats(&g, &settings);
        let data = if out.extension().is_some_and(|e| e == "svg") {
            svg_export::to_svg(&p, bed)
        } else {
            g
        };
        if let Err(e) = std::fs::write(out, data) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        eprintln!("wrote {} ({} tests, {} layers, est. {})", out.display(), testgen::test_count(&p), p.layers.len(), gcode::fmt_duration(st.seconds));
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--export") {
        if files.len() < 3 {
            usage();
        }
        let out = files.remove(1);
        let o = take_headless_opts(&mut files);
        if files.len() < 2 {
            usage();
        }
        if let Err(e) = export(&out, &files[1..], &o) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--fill-svg") {
        if files.len() < 4 {
            usage();
        }
        let out = files.remove(1);
        let filler = files.remove(1);
        let o = take_headless_opts(&mut files);
        let mut opts = nest::NestOptions::default();
        let mut use_holes = true;
        let mut i = 1;
        while i < files.len() {
            let num = |k: usize| files.get(k).and_then(|v| v.to_str()).and_then(|v| v.parse::<f64>().ok()).unwrap_or_else(|| usage());
            match files[i].to_str() {
                Some("--gap") => opts.gap = num(i + 1),
                Some("--margin") => opts.margin = num(i + 1),
                Some("--rot-step") => opts.rotations = nest::rotation_steps(num(i + 1)),
                Some("--max") => opts.max_copies = num(i + 1) as usize,
                Some("--no-holes") => {
                    use_holes = false;
                    files.remove(i);
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
            files.drain(i..i + 2);
        }
        if let Err(e) = fill_svg(&out, &filler, &files[1..], &o, opts, use_holes) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if files.first().is_some_and(|f| f.as_os_str() == "--preview-png") {
        if files.len() < 3 {
            usage();
        }
        let out = files.remove(1);
        let o = take_headless_opts(&mut files);
        if files.len() < 2 {
            usage();
        }
        if let Err(e) = preview(&out, &files[1..], &o) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // Build requests: --link WATCH [--from CONTENT], plus plain files to open.
    let abs = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut msgs = Vec::new();
    let mut i = 0;
    while i < files.len() {
        if files[i].as_os_str() == "--link" {
            let Some(watch) = files.get(i + 1).map(|p| abs(p)) else { usage() };
            let mut from = watch.clone();
            i += 2;
            if files.get(i).is_some_and(|f| f.as_os_str() == "--from") {
                let Some(f) = files.get(i + 1) else { usage() };
                from = abs(f);
                i += 2;
            }
            msgs.push(ipc::Msg::Link { watch, from });
        } else if let Some(url) = files[i].to_str().filter(|s| ipc::is_url(s)) {
            // Custom protocol requests and file:// desktop entry arguments.
            if let Some(m) = ipc::parse_url(url) {
                msgs.push(match m {
                    ipc::Msg::Open(p) => ipc::Msg::Open(abs(&p)),
                    ipc::Msg::Link { watch, from } => ipc::Msg::Link { watch: abs(&watch), from: abs(&from) },
                    m @ (ipc::Msg::Raise | ipc::Msg::OpenUrl(_)) => m,
                });
            }
            i += 1;
        } else {
            msgs.push(ipc::Msg::Open(abs(&files[i])));
            i += 1;
        }
    }
    // Already running? Hand over and exit.
    if !msgs.is_empty() && ipc::forward(&msgs) {
        return Ok(());
    }
    if msgs.is_empty() && ipc::forward(&[ipc::Msg::Raise]) {
        eprintln!("RigelCut is already running");
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("RigelCut")
            .with_app_id("rigelcut")
            .with_icon(uiutil::brand_icon())
            .with_inner_size([1400.0, 900.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    let create: eframe::AppCreator<'_> = Box::new(move |cc| Ok(Box::new(app::App::new(cc, msgs))));
    #[cfg(target_os = "macos")]
    return macos_urls::run(options, create);
    #[cfg(not(target_os = "macos"))]
    eframe::run_native("RigelCut", options, create)
}

#[cfg(test)]
mod load_inputs_tests {
    use super::*;
    use model::{Layer, LayerMode, Project};

    #[test]
    fn rcut_keeps_saved_layer_order_and_svgs_add_layers_after_it() {
        let dir = std::env::temp_dir().join(format!("fluidfire-load-inputs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // saved project: Cut layer above an engraving layer, on purpose
        let mut saved = Project::default();
        saved.layers.push(Layer::with_mode(0, [1, 2, 3], LayerMode::Line));
        saved.layers.push(Layer::with_mode(1, [4, 5, 6], LayerMode::Fill));
        let rcut = dir.join("job.rcut");
        std::fs::write(&rcut, serde_json::to_string(&saved).unwrap()).unwrap();
        let svg = dir.join("art.svg");
        std::fs::write(
            &svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="50mm" height="50mm" viewBox="0 0 50 50">
            <rect x="1" y="1" width="10" height="10" fill="none" stroke="#ff0000"/>
            <rect x="20" y="1" width="10" height="10" fill="#00ff00"/></svg>"##,
        )
        .unwrap();
        let settings = model::Settings::default();

        let only_saved = load_inputs(std::slice::from_ref(&rcut), &settings).unwrap();
        let modes = |p: &Project| p.layers.iter().map(|l| l.mode).collect::<Vec<_>>();
        assert_eq!(modes(&only_saved), vec![LayerMode::Line, LayerMode::Fill], ".rcut is not re-sorted");

        let both = load_inputs(&[rcut, svg.clone()], &settings).unwrap();
        assert_eq!(both.layers.iter().map(|l| l.id).take(2).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(modes(&both), vec![LayerMode::Line, LayerMode::Fill, LayerMode::Fill, LayerMode::Line]);

        let fresh = load_inputs(&[svg], &settings).unwrap();
        assert_eq!(modes(&fresh), vec![LayerMode::Fill, LayerMode::Line]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_import_accepts_rcut_case_insensitively() {
        let dir = std::env::temp_dir().join(format!("rigelcut-project-formats-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = model::Settings::default();
        let mut project = Project::default();
        project.layers.push(Layer::with_mode(0, [1, 2, 3], LayerMode::Line));
        for ext in ["rcut", "RCUT"] {
            let path = dir.join(format!("job.{ext}"));
            project.save(&path).unwrap();
            let loaded = load_inputs(&[path], &settings).unwrap();
            assert_eq!(loaded.layers.len(), 1);
            assert_eq!(loaded.layers[0].mode, LayerMode::Line);
        }

        let path = dir.join("empty.rcut");
        Project::default().save(&path).unwrap();
        let loaded = load_inputs(std::slice::from_ref(&path), &settings).unwrap();
        assert!(loaded.objects.is_empty() && loaded.layers.is_empty());
        std::fs::write(&path, "").unwrap();
        let err = load_inputs(&[path], &settings).expect_err("empty project file should fail");
        assert!(err.to_string().contains("parsing project"));

        let path = dir.join("job.json");
        assert!(project.save(&path).is_err());
        std::fs::write(&path, serde_json::to_string(&project).unwrap()).unwrap();
        assert!(Project::load(&path).is_err());
        assert!(load_inputs(&[path], &settings).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
