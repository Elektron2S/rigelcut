//! Small egui helpers shared by the app.

use eframe::egui::{self, Color32, Stroke, ViewportCommand};

pub const MIDNIGHT: Color32 = Color32::from_rgb(10, 16, 32);
pub const NAVY: Color32 = Color32::from_rgb(15, 23, 42);
pub const SLATE: Color32 = Color32::from_rgb(22, 32, 54);
pub const BLUE: Color32 = Color32::from_rgb(31, 95, 167);
pub const ICE: Color32 = Color32::from_rgb(124, 196, 255);
pub const FROST: Color32 = Color32::from_rgb(244, 249, 255);
pub const PAPER: Color32 = Color32::from_rgb(248, 249, 253);
pub const COOL: Color32 = Color32::from_rgb(233, 238, 244);

pub fn brand_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/rigelcut.png")).expect("embedded RigelCut icon")
}

pub fn apply_brand_theme(ctx: &egui::Context) {
    ctx.set_visuals_of(egui::Theme::Dark, brand_visuals(true));
    ctx.set_visuals_of(egui::Theme::Light, brand_visuals(false));
    install_system_fallback_fonts(ctx);
}

/// Register system fallback fonts for non-Latin scripts (Arabic, Japanese, Chinese)
/// so downloaded language packs and native language names in the Help menu render cleanly.
pub fn install_system_fallback_fonts(ctx: &egui::Context) {
    use std::collections::HashSet;
    use std::sync::Arc;
    use usvg::fontdb::{Database, Family, Query, Source, Style, Weight};

    const CANDIDATES: &[(&str, &[&str])] = &[
        (
            "fallback_ar",
            &[
                "Noto Sans Arabic",
                "Noto Naskh Arabic",
                "DejaVu Sans",
                "Geeza Pro",
                "Segoe UI",
                "Tahoma",
                "Arial",
            ],
        ),
        (
            "fallback_ja",
            &[
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "IPAexGothic",
                "IPAGothic",
                "VL Gothic",
                "Hiragino Sans",
                "Hiragino Kaku Gothic ProN",
                "Yu Gothic UI",
                "Yu Gothic",
                "Meiryo",
                "Droid Sans Fallback",
            ],
        ),
        (
            "fallback_zh",
            &[
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "WenQuanYi Micro Hei",
                "WenQuanYi Zen Hei",
                "Droid Sans Fallback",
                "PingFang SC",
                "Microsoft YaHei",
                "SimHei",
            ],
        ),
    ];

    let mut db = Database::new();
    db.load_system_fonts();

    let mut fonts = egui::FontDefinitions::default();
    let mut loaded_faces = HashSet::new();
    let mut added = false;

    for (key, names) in CANDIDATES {
        for name in *names {
            let query = Query {
                families: &[Family::Name(name)],
                weight: Weight::NORMAL,
                style: Style::Normal,
                ..Default::default()
            };
            let Some(id) = db.query(&query) else { continue };
            let Some(face) = db.face(id) else { continue };
            let Some((bytes, dedup_key)) = (match &face.source {
                Source::File(path) => std::fs::read(path)
                    .ok()
                    .map(|b| (b, format!("{}:{}", path.display(), face.index))),
                Source::Binary(bin) => Some((
                    (**bin).as_ref().to_vec(),
                    format!("bin:{name}:{}", face.index),
                )),
                Source::SharedFile(path, bin) => Some((
                    (**bin).as_ref().to_vec(),
                    format!("{}:{}", path.display(), face.index),
                )),
            }) else {
                continue;
            };
            if !loaded_faces.insert(dedup_key) {
                break;
            }
            let mut data = egui::FontData::from_owned(bytes);
            data.index = face.index;
            fonts.font_data.insert((*key).to_string(), Arc::new(data));
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.push((*key).to_string());
                }
            }
            added = true;
            break;
        }
    }

    if added {
        ctx.set_fonts(fonts);
    }
}

fn brand_visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let (panel, field, button, hovered, border, text, muted, accent) = if dark {
        (NAVY, MIDNIGHT, SLATE, Color32::from_rgb(33, 53, 81), Color32::from_rgb(42, 59, 85),
         FROST, Color32::from_rgb(167, 185, 209), ICE)
    } else {
        (PAPER, Color32::WHITE, COOL, Color32::from_rgb(219, 232, 247), Color32::from_rgb(191, 206, 222),
         MIDNIGHT, Color32::from_rgb(80, 100, 128), BLUE)
    };
    v.panel_fill = panel;
    v.window_fill = panel;
    v.window_stroke.color = border;
    v.extreme_bg_color = field;
    v.weak_text_color = Some(muted);
    v.hyperlink_color = accent;
    v.widgets.noninteractive.bg_fill = panel;
    v.widgets.noninteractive.bg_stroke.color = border;
    v.widgets.noninteractive.fg_stroke.color = text;
    v.selection.bg_fill = if dark { Color32::from_rgb(24, 73, 127) } else { Color32::from_rgb(217, 235, 255) };
    v.selection.stroke = Stroke::new(1.0, accent);
    let pressed = if dark { BLUE } else { Color32::from_rgb(191, 220, 255) };
    for (widget, fill, outline, foreground) in [
        (&mut v.widgets.inactive, button, border, text),
        (&mut v.widgets.hovered, hovered, accent, text),
        (&mut v.widgets.active, pressed, accent, text),
        (&mut v.widgets.open, hovered, accent, text),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, outline);
        widget.fg_stroke.color = foreground;
    }
    v
}

/// Set the window title, but only when it differs from the one set last time.
///
/// `Context::send_viewport_cmd` always requests another repaint and makes the platform call
/// (`SetWindowTextW` on Windows). Sending the title every frame therefore kept the
/// app repainting forever, even when idle. Returns true when a command was sent.
pub fn set_title_if_changed(ctx: &egui::Context, title: &str) -> bool {
    let id = egui::Id::NULL.with("rigelcut_window_title");
    let unchanged = ctx.data(|d| d.get_temp::<String>(id)).is_some_and(|last| last == title);
    if unchanged {
        return false;
    }
    ctx.data_mut(|d| d.insert_temp(id, title.to_string()));
    ctx.send_viewport_cmd(ViewportCommand::Title(title.to_string()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_brand_icon_has_rounded_navy_tile_and_ice_focal_point() {
        let icon = brand_icon();
        assert_eq!((icon.width, icon.height), (128, 128));
        let pixel = |x: usize, y: usize| &icon.rgba[(y * 128 + x) * 4..][..4];
        assert_eq!(pixel(0, 0)[3], 0);
        assert_eq!(pixel(12, 64), MIDNIGHT.to_array());
        assert_eq!(pixel(64, 64), ICE.to_array());
    }

    #[test]
    fn brand_theme_styles_both_system_modes() {
        let ctx = egui::Context::default();
        apply_brand_theme(&ctx);
        for (theme, panel, accent, text) in [(egui::Theme::Dark, NAVY, ICE, FROST), (egui::Theme::Light, PAPER, BLUE, MIDNIGHT)] {
            let style = ctx.style_of(theme);
            assert_eq!(style.visuals.panel_fill, panel);
            assert_eq!(style.visuals.selection.stroke.color, accent);
            assert_eq!(style.visuals.widgets.active.bg_stroke.color, accent);
            assert_eq!(style.visuals.strong_text_color(), text);
        }
    }

    fn frame(ctx: &egui::Context, title: &str) -> (Vec<String>, std::time::Duration) {
        let mut out = ctx.run_ui(Default::default(), |ui| {
            set_title_if_changed(ui.ctx(), title);
        });
        out.textures_delta.clear();
        let v = out.viewport_output.get(&egui::ViewportId::ROOT).expect("root viewport");
        let titles = v
            .commands
            .iter()
            .filter_map(|c| if let ViewportCommand::Title(t) = c { Some(t.clone()) } else { None })
            .collect();
        (titles, v.repaint_delay)
    }

    #[test]
    fn title_is_sent_only_when_it_changes() {
        let ctx = egui::Context::default();
        assert!(set_title_if_changed(&ctx, "a"));
        assert!(!set_title_if_changed(&ctx, "a"));
        assert!(set_title_if_changed(&ctx, "b"));
        assert!(!set_title_if_changed(&ctx, "b"));
        assert!(set_title_if_changed(&ctx, "a"));
    }

    #[test]
    fn idle_frames_emit_no_title_and_stop_repainting() {
        let ctx = egui::Context::default();
        let (t, _) = frame(&ctx, "RigelCut — untitled");
        assert_eq!(t, vec!["RigelCut — untitled".to_string()], "first frame sets the title once");
        // settle: first-frame repaints (fonts, layout) may still be pending
        let mut last = (Vec::new(), std::time::Duration::ZERO);
        for _ in 0..4 {
            last = frame(&ctx, "RigelCut — untitled");
            assert!(last.0.is_empty(), "unchanged title must not be re-sent");
        }
        assert_eq!(last.1, std::time::Duration::MAX, "idle app must not ask for another repaint");
    }

    #[test]
    fn title_change_is_sent_once_and_repaints_once() {
        let ctx = egui::Context::default();
        for _ in 0..4 {
            frame(&ctx, "one");
        }
        let (t, d) = frame(&ctx, "two");
        assert_eq!(t, vec!["two".to_string()]);
        assert_eq!(d, std::time::Duration::ZERO, "a real title change repaints");
        let (t, _) = frame(&ctx, "two");
        assert!(t.is_empty());
        let (t, d) = frame(&ctx, "two");
        assert!(t.is_empty());
        assert_eq!(d, std::time::Duration::MAX);
    }

    #[test]
    fn regression_sending_every_frame_never_idles() {
        let ctx = egui::Context::default();
        for _ in 0..5 {
            let mut out = ctx.run_ui(Default::default(), |ui| ui.ctx().send_viewport_cmd(ViewportCommand::Title("x".into())));
            out.textures_delta.clear();
            assert_eq!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay, std::time::Duration::ZERO);
        }
    }
}
