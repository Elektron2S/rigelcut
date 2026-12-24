use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use rigelcut::geom::{Affine, P};
use rigelcut::model::{Layer, LayerMode, ObjKind, Object, PathData, Project};
#[cfg(target_os = "linux")]
use rigelcut::{gcode, model::Settings};

#[test]
fn help_flags_print_usage_to_stdout_and_succeed() {
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
            .arg(flag)
            .output()
            .expect("run rigelcut");
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert!(output.stdout.starts_with(b"usage: rigelcut"), "{flag}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("compatible with FluidNC and GRBL"), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
    }
}

#[test]
fn malformed_export_prints_usage_to_stderr_and_exits_with_code_2() {
    let output = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .arg("--export")
        .output()
        .expect("run rigelcut");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with(b"usage: rigelcut"));
}

#[test]
fn preview_rejects_invalid_widths_and_writes_png_for_valid_width() {
    let dir = std::env::temp_dir().join(format!("rigelcut-cli-preview-width-{}", std::process::id()));
    fs::create_dir(&dir).expect("create preview directory");
    let png = dir.join("preview.png");
    let stats = png.with_extension("stats.json");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nested_squares_line.svg");
    let run = |width| {
        Command::new(env!("CARGO_BIN_EXE_rigelcut"))
            .arg("--preview-png")
            .arg(&png)
            .args(["--width", width, "--default-settings"])
            .arg(&fixture)
            .output()
            .expect("run rigelcut --preview-png")
    };

    for width in ["0", "10000"] {
        let output = run(width);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.starts_with("error: preview --width"), "{stderr}");
        assert!(stderr.contains(&format!("got {width}")), "{stderr}");
        assert!(!png.exists());
        assert!(!stats.exists());
    }

    let output = run("320");
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(image::open(&png).unwrap().width(), 320);
    assert!(stats.is_file());
    fs::remove_dir_all(&dir).expect("remove preview directory");
}

#[cfg(target_os = "linux")]
#[test]
fn corrupt_settings_fails_export_instead_of_resetting_to_defaults() {
    let dir = std::env::temp_dir().join(format!("fluidfire-cli-corrupt-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg_dir = dir.join("config");
    let settings_dir = cfg_dir.join("rigelcut");
    std::fs::create_dir_all(&settings_dir).unwrap();

    let settings_path = settings_dir.join("settings.json");
    let corrupt = "{ corrupt settings";
    std::fs::write(&settings_path, corrupt).unwrap();

    let svg = dir.join("box.svg");
    std::fs::write(
        &svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm"><rect x="1" y="1" width="8" height="8" fill="none" stroke="black"/></svg>"#,
    )
    .unwrap();
    let out = dir.join("out.gcode");

    let fail = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .env("XDG_CONFIG_HOME", &cfg_dir)
        .args(["--export", out.to_str().unwrap(), svg.to_str().unwrap()])
        .output()
        .expect("run rigelcut --export");
    assert_eq!(fail.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&fail.stderr);
    assert!(stderr.contains("parsing settings"), "stderr was: {stderr}");
    assert!(!out.exists(), "export must not write output when settings fail to load");
    assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), corrupt, "corrupt settings must stay untouched");

    // --default-settings bypasses the corrupt file and still leaves it untouched
    let ok = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .env("XDG_CONFIG_HOME", &cfg_dir)
        .args(["--export", out.to_str().unwrap(), "--default-settings", svg.to_str().unwrap()])
        .output()
        .expect("run rigelcut --export --default-settings");
    assert_eq!(ok.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&ok.stderr));
    assert!(out.exists());
    assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), corrupt);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn headless_export_writes_gcode_from_svg() {
    let dir = std::env::temp_dir().join(format!("fluidfire-cli-export-{}", std::process::id()));
    fs::create_dir(&dir).expect("create export directory");
    let output_path = dir.join("job.gcode");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nested_squares_line.svg");
    let output = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .arg("--export")
        .arg(&output_path)
        .arg("--default-settings")
        .arg(fixture)
        .output()
        .expect("run rigelcut");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let gcode = fs::read_to_string(&output_path).expect("read exported G-code");
    fs::remove_dir_all(&dir).expect("remove export directory");
    assert!(gcode.starts_with("; RigelCut job\nG21\nG90\n"));
    assert!(gcode.lines().any(|line| line.starts_with("G1 X")));
    assert!(gcode.lines().any(|line| line == "M5"));
}

fn run_with_stats(dir: &Path, mode: &str, out: &Path, stats: &Path) -> Output {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nested_squares_line.svg");
    Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .current_dir(dir)
        .arg(mode)
        .arg(out)
        .arg("--stats-json")
        .arg(stats)
        .arg("--default-settings")
        .arg(fixture)
        .output()
        .expect("run rigelcut")
}

fn assert_stats_collision(output: Output, stats_option: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(stats_option) && stderr.contains("same file"),
        "{stderr}"
    );
}

#[test]
fn headless_export_rejects_stats_json_at_gcode_output() {
    let dir = std::env::temp_dir().join(format!(
        "rigelcut-cli-export-collision-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("job.gcode");
    fs::write(&out, "existing G-code").unwrap();

    let output = run_with_stats(&dir, "--export", &out, &out);
    let contents = fs::read(&out).unwrap();
    fs::remove_dir_all(&dir).unwrap();

    assert_stats_collision(output, "--stats-json");
    assert_eq!(contents, b"existing G-code");
}

#[test]
fn headless_preview_rejects_stats_json_at_equivalent_png_output() {
    let dir = std::env::temp_dir().join(format!(
        "rigelcut-cli-preview-collision-{}",
        std::process::id()
    ));
    fs::create_dir_all(dir.join("subdir")).unwrap();
    let out = dir.join("job.png");
    let stats = Path::new("subdir/../job.png");

    let output = run_with_stats(&dir, "--preview-png", &out, stats);
    let wrote_png = out.exists();
    let wrote_sidecar = out.with_extension("stats.json").exists();
    fs::remove_dir_all(&dir).unwrap();

    assert_stats_collision(output, "--stats-json");
    assert!(!wrote_png);
    assert!(!wrote_sidecar);
}

#[cfg(unix)]
#[test]
fn headless_preview_rejects_default_stats_json_linked_to_png_output() {
    let dir = std::env::temp_dir().join(format!(
        "rigelcut-cli-sidecar-collision-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("job.png");
    let sidecar = out.with_extension("stats.json");
    std::os::unix::fs::symlink("job.png", &sidecar).unwrap();
    let stats = dir.join("custom.json");

    let output = run_with_stats(&dir, "--preview-png", &out, &stats);
    let wrote_png = out.exists();
    let sidecar_target = fs::read_link(&sidecar).unwrap();
    let wrote_explicit_stats = stats.exists();
    fs::remove_dir_all(&dir).unwrap();

    assert_stats_collision(output, "default stats JSON");
    assert!(!wrote_png);
    assert_eq!(sidecar_target, Path::new("job.png"));
    assert!(!wrote_explicit_stats);
}

#[test]
fn headless_export_warns_and_skips_masked_svg_art() {
    let dir = std::env::temp_dir().join(format!("rigelcut-cli-svg-mask-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("masked.svg");
    let output_path = dir.join("job.gcode");
    fs::write(
        &input,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
          <defs><mask id="hide"><rect width="100" height="100" fill="black"/></mask></defs>
          <rect x="1" y="1" width="20" height="20" fill="none" stroke="red" mask="url(#hide)"/>
          <g mask="url(#hide)"><rect x="30" y="1" width="20" height="20" fill="none" stroke="red"/></g>
          <rect x="60" y="1" width="10" height="10" fill="none" stroke="blue"/>
          <image href="missing-mask-test-image.png" width="10" height="10"/>
        </svg>"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .arg("--export")
        .arg(&output_path)
        .arg("--default-settings")
        .arg(&input)
        .output()
        .expect("run rigelcut");
    fs::remove_dir_all(&dir).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("burn 40 mm,"), "{stderr}");
    assert_eq!(stderr.matches("SVG masks are unsupported; masked artwork was skipped").count(), 1, "{stderr}");
    assert!(stderr.contains("could not load linked SVG image(s): \"missing-mask-test-image.png\""), "{stderr}");
}

#[test]
fn headless_export_warns_when_large_cut_layer_skips_lead_in_and_overcut() {
    let dir = std::env::temp_dir().join(format!("rigelcut-cli-large-cut-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create export directory");
    let input = dir.join("large-cut.rcut");
    let output_path = dir.join("job.gcode");
    let mut layer = Layer::with_mode(0, [0, 0, 0], LayerMode::Line);
    layer.name = "Large cut".into();
    layer.lead_in = 0.5;
    layer.overcut = 0.5;
    let paths = (0..4_001)
        .map(|i| {
            let x = (i % 64) as f64 * 3.0;
            let y = (i / 64) as f64 * 3.0;
            PathData {
                pts: vec![P::new(x, y), P::new(x + 1.0, y), P::new(x + 1.0, y + 1.0), P::new(x, y + 1.0), P::new(x, y)],
                closed: true,
            }
        })
        .collect();
    Project {
        layers: vec![layer],
        objects: vec![Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None }],
        next_id: 1,
        ..Project::default()
    }
    .save(&input)
    .expect("save large cut fixture");
    let output = Command::new(env!("CARGO_BIN_EXE_rigelcut"))
        .arg("--export")
        .arg(&output_path)
        .arg("--default-settings")
        .arg(&input)
        .output()
        .expect("run rigelcut");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let wrote_gcode = output_path.is_file();
    fs::remove_dir_all(&dir).expect("remove export directory");
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(wrote_gcode);
    assert!(stderr.contains("warning: Layer \"Large cut\": skipped lead-in and overcut (4001 prepared paths; limit 4000)."), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn headless_material_test_reports_the_gcode_estimate_for_both_formats() {
    let dir =
        std::env::temp_dir().join(format!("rigelcut-cli-material-test-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create material test directory");
    let gcode_path = dir.join("test.gcode");
    let svg_path = dir.join("test.svg");
    let run = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_rigelcut"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .args(["--test", "engrave,cut"])
            .arg(path)
            .output()
            .expect("run rigelcut --test")
    };
    let gcode_output = run(&gcode_path);
    let svg_output = run(&svg_path);
    let gcode = fs::read_to_string(&gcode_path);
    let svg = fs::read_to_string(&svg_path);
    fs::remove_dir_all(&dir).expect("remove material test directory");

    let gcode = gcode.expect("read material test G-code");
    assert!(gcode.starts_with("; RigelCut job\nG21\nG90\n"));
    assert!(svg.expect("read material test SVG").contains("<svg "));
    let (_, stats) = gcode::interpret(
        &gcode,
        &Settings::default(),
        gcode::EST_MAX_RATE,
        gcode::EST_ACCEL,
    );
    assert!(stats.seconds > 0.0);
    let duration = gcode::fmt_duration(stats.seconds);
    for output in [gcode_output, svg_output] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        assert!(stderr.contains("(2 tests, "), "{stderr}");
        assert!(
            stderr.ends_with(&format!(", est. {duration})\n")),
            "{stderr}"
        );
    }
}
