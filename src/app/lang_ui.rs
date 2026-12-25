use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};

use crate::i18n::{self, Catalog, Language};

/// Paint a crisp 18×12 vector flag next to each language so flags render
/// consistently on Linux, macOS, and Windows without relying on color emoji fonts.
fn draw_flag(ui: &mut egui::Ui, lang: Language) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 12.0), egui::Sense::hover());
    let p = ui.painter();
    let (l, t, r, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let (w, h) = (rect.width(), rect.height());
    match lang {
        Language::En => {
            // Stripes + blue canton (US flag)
            let red = Color32::from_rgb(191, 44, 52);
            let white = Color32::from_rgb(245, 245, 245);
            let blue = Color32::from_rgb(35, 62, 130);
            let stripes = 6;
            for i in 0..stripes {
                let y0 = t + h * (i as f32 / stripes as f32);
                let y1 = t + h * ((i + 1) as f32 / stripes as f32);
                let color = if i % 2 == 0 { red } else { white };
                p.rect_filled(Rect::from_min_max(Pos2::new(l, y0), Pos2::new(r, y1)), 0.0, color);
            }
            p.rect_filled(Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + w * 0.45, t + h * 0.55)), 0.0, blue);
        }
        Language::Pt => {
            // Brazil: green field, yellow diamond, blue globe
            p.rect_filled(rect, 0.0, Color32::from_rgb(0, 155, 58));
            let c = rect.center();
            let diamond = vec![
                Pos2::new(c.x, t + 1.5),
                Pos2::new(r - 2.0, c.y),
                Pos2::new(c.x, b - 1.5),
                Pos2::new(l + 2.0, c.y),
            ];
            p.add(Shape::convex_polygon(diamond, Color32::from_rgb(254, 223, 0), Stroke::NONE));
            p.circle_filled(c, 2.5, Color32::from_rgb(0, 39, 118));
        }
        Language::Fr => {
            let w3 = w / 3.0;
            p.rect_filled(Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + w3, b)), 0.0, Color32::from_rgb(0, 85, 164));
            p.rect_filled(Rect::from_min_max(Pos2::new(l + w3, t), Pos2::new(l + 2.0 * w3, b)), 0.0, Color32::from_rgb(245, 245, 245));
            p.rect_filled(Rect::from_min_max(Pos2::new(l + 2.0 * w3, t), Pos2::new(r, b)), 0.0, Color32::from_rgb(239, 65, 53));
        }
        Language::It => {
            let w3 = w / 3.0;
            p.rect_filled(Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + w3, b)), 0.0, Color32::from_rgb(0, 146, 70));
            p.rect_filled(Rect::from_min_max(Pos2::new(l + w3, t), Pos2::new(l + 2.0 * w3, b)), 0.0, Color32::from_rgb(245, 245, 245));
            p.rect_filled(Rect::from_min_max(Pos2::new(l + 2.0 * w3, t), Pos2::new(r, b)), 0.0, Color32::from_rgb(206, 43, 55));
        }
        Language::Ar => {
            // Green field with crisp white emblem bar
            p.rect_filled(rect, 0.0, Color32::from_rgb(0, 108, 53));
            let c = rect.center();
            p.rect_filled(Rect::from_center_size(Pos2::new(c.x, c.y - 1.5), Vec2::new(w * 0.55, 1.5)), 0.0, Color32::WHITE);
            p.rect_filled(Rect::from_center_size(Pos2::new(c.x, c.y + 2.0), Vec2::new(w * 0.45, 1.2)), 0.0, Color32::WHITE);
        }
        Language::Ja => {
            p.rect_filled(rect, 0.0, Color32::from_rgb(248, 248, 248));
            p.circle_filled(rect.center(), 3.2, Color32::from_rgb(188, 0, 45));
        }
        Language::Zh => {
            p.rect_filled(rect, 0.0, Color32::from_rgb(222, 41, 16));
            let star = Pos2::new(l + 4.5, t + 4.2);
            p.circle_filled(star, 2.0, Color32::from_rgb(255, 222, 0));
            for (dx, dy) in [(3.5, -1.8), (4.4, -0.3), (4.4, 1.5), (3.5, 2.8)] {
                p.circle_filled(Pos2::new(star.x + dx, star.y + dy), 0.7, Color32::from_rgb(255, 222, 0));
            }
        }
    }
    p.rect_stroke(rect, 1.0, Stroke::new(0.8, Color32::from_white_alpha(55)), StrokeKind::Inside);
}

pub(super) enum LanguageEvent {
    Applied(Language),
    Failed(Language, String),
}

#[derive(Default)]
pub(super) struct LanguageUi {
    pending: Option<(Language, Receiver<Result<Catalog, String>>)>,
    last_error: Option<(Language, String)>,
}

impl LanguageUi {
    pub(super) fn is_downloading(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn poll(&mut self) -> Option<LanguageEvent> {
        let (lang, rx) = self.pending.as_ref()?;
        let lang = *lang;
        match rx.try_recv() {
            Ok(Ok(catalog)) => {
                self.pending = None;
                self.last_error = None;
                i18n::set_catalog(catalog);
                Some(LanguageEvent::Applied(lang))
            }
            Ok(Err(err)) => {
                self.pending = None;
                self.last_error = Some((lang, err.clone()));
                Some(LanguageEvent::Failed(lang, err))
            }
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                let err = "Language pack download stopped unexpectedly.".to_string();
                self.last_error = Some((lang, err.clone()));
                Some(LanguageEvent::Failed(lang, err))
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    fn select_installed(&mut self, lang: Language) -> Option<Language> {
        if i18n::activate_installed(lang).is_ok() {
            self.pending = None;
            self.last_error = None;
            Some(lang)
        } else {
            None
        }
    }

    fn start_download(&mut self, lang: Language, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        self.last_error = None;
        let ctx = ctx.clone();
        let rx = i18n::download::download_language_pack(lang, move || ctx.request_repaint());
        self.pending = Some((lang, rx));
    }

    /// Render the `Language` submenu inside the Help menu.
    /// Returns `Some(lang)` when an already-installed language is immediately activated.
    pub(super) fn menu(&mut self, ui: &mut egui::Ui) -> Option<Language> {
        let mut switched = None;
        let active = i18n::current_language();
        let downloading = self.pending.as_ref().map(|(l, _)| *l);

        ui.menu_button(i18n::t("menu.help.language"), |ui| {
            ui.label(egui::RichText::new(i18n::t("menu.help.language_builtin")).weak().small());
            for lang in Language::BUILTIN {
                let label = if lang == active {
                    format!("✓ {}", lang.native_name())
                } else {
                    format!("   {}", lang.native_name())
                };
                ui.horizontal(|ui| {
                    draw_flag(ui, lang);
                    if ui.button(label).clicked() {
                        switched = self.select_installed(lang);
                        ui.close();
                    }
                });
            }

            ui.separator();
            ui.label(egui::RichText::new(i18n::t("menu.help.language_packs")).weak().small());
            let installed_tag = i18n::t("menu.help.language_installed");
            for lang in Language::DOWNLOADABLE {
                if downloading == Some(lang) {
                    ui.horizontal(|ui| {
                        draw_flag(ui, lang);
                        ui.spinner();
                        ui.label(i18n::tf(
                            "menu.help.language_downloading",
                            &[("language", lang.native_name())],
                        ));
                    });
                    continue;
                }

                let font_ok = crate::uiutil::has_script_font(lang);
                let installed = i18n::is_installed(lang);
                let label = if !font_ok {
                    format!("   {}", lang.english_name())
                } else if lang == active {
                    format!("✓ {}", lang.native_name())
                } else if installed {
                    format!("   {} ({installed_tag})", lang.native_name())
                } else {
                    format!("⬇ {}", lang.native_name())
                };
                let tip = if !font_ok {
                    format!(
                        "No system font installed for {}. Install a system font (e.g. Noto Sans CJK / Noto Sans Arabic) and restart RigelCut.",
                        lang.english_name()
                    )
                } else {
                    i18n::tf(
                        "menu.help.language_download_tip",
                        &[("language", lang.native_name())],
                    )
                };
                ui.horizontal(|ui| {
                    draw_flag(ui, lang);
                    let btn = ui.add_enabled(font_ok && downloading.is_none(), egui::Button::new(label));
                    let btn = if !font_ok {
                        btn.on_disabled_hover_text(tip)
                    } else if !installed {
                        btn.on_hover_text(tip)
                    } else {
                        btn
                    };
                    if btn.clicked() {
                        if installed {
                            if let Some(applied) = self.select_installed(lang) {
                                switched = Some(applied);
                                ui.close();
                            } else {
                                self.start_download(lang, ui.ctx());
                            }
                        } else {
                            self.start_download(lang, ui.ctx());
                        }
                    }
                });
            }

            if let Some((lang, err)) = &self.last_error {
                ui.separator();
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    i18n::tf(
                        "menu.help.language_download_failed",
                        &[("language", lang.native_name()), ("error", err.as_str())],
                    ),
                );
            }
        });

        switched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn switching_language_cancels_pending_download() {
        let (tx, rx) = mpsc::channel();
        let mut ui_state = LanguageUi {
            pending: Some((Language::Fr, rx)),
            last_error: None,
        };
        assert!(ui_state.is_downloading());

        assert_eq!(ui_state.select_installed(Language::Pt), Some(Language::Pt));
        let _ = tx.send(Ok(i18n::Catalog::builtin(Language::En).expect("en catalog")));

        // Stale download must not apply or emit an Applied event.
        assert!(ui_state.poll().is_none());
        assert!(!ui_state.is_downloading());
        assert_eq!(i18n::current_language(), Language::Pt);
        let _ = i18n::activate_installed(Language::En);
    }
}
