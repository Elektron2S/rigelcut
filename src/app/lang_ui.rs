use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui;

use crate::i18n::{self, Catalog, Language};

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
                if ui.button(label).clicked() {
                    switched = self.select_installed(lang);
                    ui.close();
                }
            }

            ui.separator();
            ui.label(egui::RichText::new(i18n::t("menu.help.language_packs")).weak().small());
            let installed_tag = i18n::t("menu.help.language_installed");
            for lang in Language::DOWNLOADABLE {
                if downloading == Some(lang) {
                    ui.horizontal(|ui| {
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
