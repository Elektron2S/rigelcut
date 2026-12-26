//! Small egui helpers shared by the app.

use std::sync::atomic::{AtomicU16, Ordering};

use eframe::egui::{self, Color32, Stroke, ViewportCommand};

use crate::i18n::Language;

const FONT_PROBED: u16 = 1 << 0;
const FONT_AR: u16 = 1 << 1;
const FONT_JA: u16 = 1 << 2;
const FONT_ZH: u16 = 1 << 3;
const FONT_KO: u16 = 1 << 4;
const FONT_HI: u16 = 1 << 5;
const FONT_TH: u16 = 1 << 6;
const FONT_VI: u16 = 1 << 7;

static SCRIPT_FONTS: AtomicU16 = AtomicU16::new(0);

fn has_script_font_bits(bits: u16, lang: Language) -> bool {
    if bits & FONT_PROBED == 0 {
        return true;
    }
    match lang {
        Language::En | Language::Pt | Language::Fr | Language::It | Language::De | Language::Ru
        | Language::Id | Language::Tr | Language::Pl | Language::Nl => true,
        Language::Ar => bits & FONT_AR != 0,
        Language::Ja => bits & FONT_JA != 0,
        Language::Zh => bits & FONT_ZH != 0,
        Language::Ko => bits & FONT_KO != 0,
        Language::Hi => bits & FONT_HI != 0,
        Language::Th => bits & FONT_TH != 0,
        Language::Vi => bits & FONT_VI != 0,
    }
}

/// Returns whether a usable font is available for `lang`'s script.
/// Languages covered by the default fonts always return `true`. Before `install_system_fallback_fonts`
/// runs (e.g. in headless tests), returns `true`.
pub fn has_script_font(lang: Language) -> bool {
    has_script_font_bits(SCRIPT_FONTS.load(Ordering::Relaxed), lang)
}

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
    ctx.all_styles_mut(brand_metrics);
    install_system_fallback_fonts(ctx);
}

/// Length of hover, popup, window and tab transitions, in seconds.
pub const TRANSITION: f32 = 0.12;

/// Type scale, spacing and motion shared by both themes.
fn brand_metrics(style: &mut egui::Style) {
    use egui::{FontFamily::{Monospace, Proportional}, FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(16.0, Proportional)),
        (TextStyle::Body, FontId::new(13.0, Proportional)),
        (TextStyle::Button, FontId::new(13.0, Proportional)),
        (TextStyle::Small, FontId::new(11.0, Proportional)),
        (TextStyle::Monospace, FontId::new(12.5, Monospace)),
    ]
    .into();
    style.animation_time = TRANSITION;
    let s = &mut style.spacing;
    s.item_spacing = egui::vec2(8.0, 5.0);
    s.button_padding = egui::vec2(8.0, 3.0);
    s.interact_size.y = 22.0;
    s.window_margin = egui::Margin::same(12);
    s.menu_margin = egui::Margin::same(8);
    s.icon_width = 15.0;
}

/// Meaning of a coloured message; each theme has its own readable shade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Success,
    Warning,
    Error,
    Info,
}

pub fn tone(visuals: &egui::Visuals, tone: Tone) -> Color32 {
    let (dark, light) = match tone {
        Tone::Success => (Color32::from_rgb(101, 223, 171), Color32::from_rgb(15, 115, 79)),
        Tone::Warning => (Color32::from_rgb(255, 186, 94), Color32::from_rgb(153, 84, 14)),
        Tone::Error => (Color32::from_rgb(255, 125, 115), Color32::from_rgb(184, 35, 30)),
        Tone::Info => (ICE, BLUE),
    };
    if visuals.dark_mode { dark } else { light }
}

/// Fills for buttons with white text.
pub const GO_FILL: Color32 = Color32::from_rgb(28, 120, 62);
pub const STOP_FILL: Color32 = Color32::from_rgb(185, 28, 28);

/// The one button a dialog expects to be pressed.
pub fn primary_button(label: impl Into<String>, fill: Color32) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label.into()).color(Color32::WHITE).strong()).fill(fill)
}

/// Fade `ui` in whenever `key` differs from the value last shown under `id`.
/// The first value is shown at once.
pub fn fade_on_change<K>(ui: &mut egui::Ui, id: &str, key: K)
where
    K: Copy + PartialEq + Send + Sync + 'static,
{
    let id = egui::Id::unique(id);
    let now = ui.input(|i| i.time);
    let since = match ui.data(|d| d.get_temp::<(K, f64)>(id)) {
        Some((shown, since)) if shown == key => since,
        previous => {
            let since = if previous.is_some() { now } else { f64::NEG_INFINITY };
            ui.data_mut(|d| d.insert_temp(id, (key, since)));
            since
        }
    };
    let progress = ((now - since) as f32 / TRANSITION).clamp(0.0, 1.0);
    if progress < 1.0 {
        // never fully invisible: the first frame after a click already shows the new content
        ui.multiply_opacity(egui::lerp(0.25..=1.0, progress));
        ui.ctx().request_repaint();
    }
}

/// egui's fonts, with Hack also backing proportional text so arrows and other
/// symbols never show as empty boxes.
fn base_fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        list.push("Hack".to_owned());
    }
    fonts
}

/// Register system fallbacks for scripts and letters absent from the default fonts.
pub fn install_system_fallback_fonts(ctx: &egui::Context) {
    use std::collections::HashSet;
    use std::sync::Arc;
    use usvg::fontdb::{Database, Family, Query, Source, Style, Weight};

    const CANDIDATES: &[(u16, &str, &[&str])] = &[
        (
            FONT_AR,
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
            FONT_JA,
            "fallback_ja",
            &[
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "Noto Serif CJK JP",
                "Source Han Sans JP",
                "IPAexGothic",
                "IPAGothic",
                "IPAPGothic",
                "VL Gothic",
                "TakaoPGothic",
                "Hiragino Sans",
                "Hiragino Kaku Gothic ProN",
                "Yu Gothic UI",
                "Yu Gothic",
                "Meiryo",
                "Droid Sans Fallback",
            ],
        ),
        (
            FONT_ZH,
            "fallback_zh",
            &[
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Noto Serif CJK SC",
                "Source Han Sans SC",
                "WenQuanYi Micro Hei",
                "WenQuanYi Zen Hei",
                "Droid Sans Fallback",
                "PingFang SC",
                "Microsoft YaHei UI",
                "Microsoft YaHei",
                "SimHei",
            ],
        ),
        (
            FONT_KO,
            "fallback_ko",
            &[
                "Noto Sans CJK KR",
                "Noto Sans KR",
                "Noto Serif CJK KR",
                "Nanum Gothic",
                "UnDotum",
                "Apple SD Gothic Neo",
                "AppleGothic",
                "Malgun Gothic",
                "Gulim",
            ],
        ),
        (
            FONT_HI,
            "fallback_hi",
            &[
                "Noto Sans Devanagari",
                "Noto Serif Devanagari",
                "Lohit Devanagari",
                "Devanagari Sangam MN",
                "Kohinoor Devanagari",
                "Nirmala UI",
                "Mangal",
            ],
        ),
        (
            FONT_TH,
            "fallback_th",
            &[
                "Noto Sans Thai",
                "Noto Looped Thai",
                "Loma",
                "Garuda",
                "Thonburi",
                "Sukhumvit Set",
                "Leelawadee UI",
                "Tahoma",
            ],
        ),
        (
            FONT_VI,
            "fallback_vi",
            &["Noto Sans", "DejaVu Sans", "Arial", "Helvetica Neue", "Segoe UI", "Tahoma"],
        ),
    ];

    let mut db = Database::new();
    db.load_system_fonts();

    let mut fonts = base_fonts();
    let mut loaded_faces = HashSet::new();
    let mut found_bits = FONT_PROBED;

    for (bit, key, names) in CANDIDATES {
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
            found_bits |= *bit;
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
            break;
        }
    }

    SCRIPT_FONTS.store(found_bits, Ordering::Relaxed);
    ctx.set_fonts(fonts);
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
    v.window_corner_radius = 10.into();
    v.menu_corner_radius = 8.into();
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
        widget.fg_stroke = Stroke::new(1.5, foreground);
        widget.corner_radius = 6.into();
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

    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let channel = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_colours_meet_wcag_aa_in_both_themes() {
        for dark in [true, false] {
            let v = brand_visuals(dark);
            let tones = [Tone::Success, Tone::Warning, Tone::Error, Tone::Info].map(|t| tone(&v, t));
            for color in [v.text_color(), v.weak_text_color()].into_iter().chain(tones) {
                for background in [v.panel_fill, v.extreme_bg_color] {
                    assert!(contrast(color, background) >= 4.5, "dark={dark}: {color:?} on {background:?}");
                }
            }
        }
        for fill in [BLUE, GO_FILL, STOP_FILL] {
            assert!(contrast(Color32::WHITE, fill) >= 4.5, "white on {fill:?}");
        }
    }

    #[test]
    fn both_themes_share_type_spacing_and_motion() {
        let ctx = egui::Context::default();
        apply_brand_theme(&ctx);
        let (dark, light) = (ctx.style_of(egui::Theme::Dark), ctx.style_of(egui::Theme::Light));
        assert_eq!(dark.text_styles, light.text_styles);
        assert_eq!(dark.spacing, light.spacing);
        assert_eq!((dark.animation_time, light.animation_time), (TRANSITION, TRANSITION));
    }

    #[test]
    fn content_fades_only_after_a_change_and_then_settles() {
        let ctx = egui::Context::default();
        let run = |time: f64, key: u8| {
            let input = egui::RawInput { time: Some(time), ..Default::default() };
            let mut opacity = 0.0;
            let mut out = ctx.run_ui(input, |ui| {
                fade_on_change(ui, "test", key);
                opacity = ui.opacity();
            });
            out.textures_delta.clear();
            opacity
        };
        assert_eq!(run(1.0, 1), 1.0);
        assert!(run(2.0, 2) < 0.5);
        assert_eq!(run(2.5, 2), 1.0);
    }

    #[test]
    fn interface_symbols_have_glyphs() {
        let ctx = egui::Context::default();
        ctx.set_fonts(base_fonts());
        let mut out = ctx.run_ui(Default::default(), |_| {});
        out.textures_delta.clear();
        let english: serde_json::Value = serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        let symbols: String = english["strings"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|v| v.as_str())
            .flat_map(str::chars)
            .filter(|c| !c.is_ascii() && !c.is_alphanumeric())
            .collect();
        let font = egui::FontId::proportional(13.0);
        let missing: std::collections::BTreeSet<char> =
            symbols.chars().filter(|&c| !ctx.fonts_mut(|f| f.has_glyph(&font, c))).collect();
        assert!(missing.is_empty(), "no glyph for {missing:?}");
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

    #[test]
    fn script_font_gate_disables_languages_without_required_fallbacks() {
        assert!(has_script_font_bits(0, Language::Ja));
        assert!(has_script_font_bits(FONT_PROBED, Language::En));
        assert!(has_script_font_bits(FONT_PROBED, Language::Pt));
        assert!(has_script_font_bits(FONT_PROBED, Language::Fr));
        assert!(has_script_font_bits(FONT_PROBED, Language::It));
        for lang in [Language::De, Language::Ru, Language::Id, Language::Tr, Language::Pl, Language::Nl] {
            assert!(has_script_font_bits(FONT_PROBED, lang));
        }
        assert!(!has_script_font_bits(FONT_PROBED, Language::Ar));
        assert!(!has_script_font_bits(FONT_PROBED, Language::Ja));
        assert!(!has_script_font_bits(FONT_PROBED, Language::Zh));
        assert!(has_script_font_bits(FONT_PROBED | FONT_JA | FONT_ZH, Language::Ja));
        assert!(has_script_font_bits(FONT_PROBED | FONT_JA | FONT_ZH, Language::Zh));
        assert!(!has_script_font_bits(FONT_PROBED | FONT_JA | FONT_ZH, Language::Ar));
        for (lang, bit) in [
            (Language::Ko, FONT_KO),
            (Language::Hi, FONT_HI),
            (Language::Vi, FONT_VI),
            (Language::Th, FONT_TH),
        ] {
            assert!(has_script_font_bits(0, lang));
            assert!(!has_script_font_bits(FONT_PROBED, lang));
            assert!(!has_script_font_bits(FONT_PROBED | FONT_AR, lang));
            assert!(has_script_font_bits(FONT_PROBED | bit, lang));
        }
    }
}
