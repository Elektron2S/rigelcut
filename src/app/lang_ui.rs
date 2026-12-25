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
    let bands = |bands: &[(f32, Color32)]| {
        let mut y = t;
        for &(fraction, color) in bands {
            let next = y + h * fraction;
            p.rect_filled(Rect::from_min_max(Pos2::new(l, y), Pos2::new(r, next)), 0.0, color);
            y = next;
        }
    };
    let star = |center: Pos2, radius: f32, rotation: f32, color: Color32| {
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(center, color);
        for i in 0..10 {
            let angle = rotation + i as f32 * std::f32::consts::TAU / 10.0;
            let radius = if i % 2 == 0 { radius } else { radius * 0.382 };
            mesh.colored_vertex(center + Vec2::angled(angle) * radius, color);
            mesh.add_triangle(0, i + 1, (i + 1) % 10 + 1);
        }
        p.add(Shape::mesh(mesh));
    };
    let third = 1.0 / 3.0;
    let white = Color32::from_rgb(248, 248, 248);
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
        Language::De => bands(&[
            (third, Color32::BLACK),
            (third, Color32::from_rgb(221, 0, 0)),
            (third, Color32::from_rgb(255, 206, 0)),
        ]),
        Language::Ru => bands(&[
            (third, white),
            (third, Color32::from_rgb(0, 57, 166)),
            (third, Color32::from_rgb(213, 43, 30)),
        ]),
        Language::Ko => {
            p.rect_filled(rect, 0.0, white);
            let center = rect.center();
            let red = Color32::from_rgb(205, 46, 58);
            let blue = Color32::from_rgb(0, 71, 160);
            let radius = 2.8;
            let tilt = 0.55;
            let direction = Vec2::angled(tilt);
            p.circle_filled(center, radius, red);
            let lower_half = (0..=12)
                .map(|i| center + Vec2::angled(tilt + i as f32 * std::f32::consts::PI / 12.0) * radius)
                .collect();
            p.add(Shape::convex_polygon(lower_half, blue, Stroke::NONE));
            p.circle_filled(center - direction * (radius / 2.0), radius / 2.0, red);
            p.circle_filled(center + direction * (radius / 2.0), radius / 2.0, blue);

            for (x, y, broken) in [
                (-1.0, -1.0, [false, false, false]),
                (1.0, -1.0, [true, false, true]),
                (-1.0, 1.0, [false, true, false]),
                (1.0, 1.0, [true, true, true]),
            ] {
                let middle = center + Vec2::new(x * 5.7, y * 3.4);
                let along = Vec2::new(0.55, -x * y * 0.83);
                let across = along.rot90();
                let stroke = Stroke::new(0.6, Color32::BLACK);
                for (i, split) in broken.into_iter().enumerate() {
                    let row = middle + across * (i as f32 - 1.0) * 0.95;
                    let start = row - along * 1.65;
                    let end = row + along * 1.65;
                    if split {
                        p.line_segment([start, row - along * 0.34], stroke);
                        p.line_segment([row + along * 0.34, end], stroke);
                    } else {
                        p.line_segment([start, end], stroke);
                    }
                }
            }
        }
        Language::Hi => {
            bands(&[
                (third, Color32::from_rgb(255, 153, 51)),
                (third, white),
                (third, Color32::from_rgb(19, 136, 8)),
            ]);
            let center = rect.center();
            let navy = Color32::from_rgb(0, 0, 128);
            p.circle_stroke(center, 1.45, Stroke::new(0.55, navy));
            for i in 0..4 {
                let ray = Vec2::angled(i as f32 * std::f32::consts::PI / 4.0) * 1.25;
                p.line_segment([center - ray, center + ray], Stroke::new(0.35, navy));
            }
        }
        Language::Id => bands(&[(0.5, Color32::from_rgb(206, 17, 38)), (0.5, white)]),
        Language::Tr => {
            let red = Color32::from_rgb(227, 10, 23);
            p.rect_filled(rect, 0.0, red);
            let moon = Pos2::new(l + w * 0.40, rect.center().y);
            p.circle_filled(moon, 3.5, white);
            p.circle_filled(moon + Vec2::new(1.05, 0.0), 2.8, red);
            star(moon + Vec2::new(4.35, 0.0), 1.9, std::f32::consts::PI, white);
        }
        Language::Pl => bands(&[(0.5, white), (0.5, Color32::from_rgb(220, 20, 60))]),
        Language::Vi => {
            p.rect_filled(rect, 0.0, Color32::from_rgb(218, 37, 29));
            star(rect.center(), 3.8, -std::f32::consts::FRAC_PI_2, Color32::from_rgb(255, 255, 0));
        }
        Language::Th => {
            let red = Color32::from_rgb(165, 25, 49);
            bands(&[
                (1.0 / 6.0, red),
                (1.0 / 6.0, white),
                (third, Color32::from_rgb(45, 42, 74)),
                (1.0 / 6.0, white),
                (1.0 / 6.0, red),
            ]);
        }
        Language::Nl => bands(&[
            (third, Color32::from_rgb(174, 28, 40)),
            (third, white),
            (third, Color32::from_rgb(33, 70, 139)),
        ]),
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
        let config = egui::menu::MenuConfig::find(ui)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (_, submenu) = egui::menu::SubMenuButton::new(i18n::t("menu.help.language"))
            .config(config)
            .ui(ui, |ui| self.menu_contents(ui).inner);
        submenu.and_then(|popup| popup.inner)
    }

    fn menu_contents(&mut self, ui: &mut egui::Ui) -> egui::scroll_area::ScrollAreaOutput<Option<Language>> {
        let active = i18n::current_language();
        let downloading = self.pending.as_ref().map(|(l, _)| *l);
        let frame_height = egui::Frame::menu(ui.style()).total_margin().sum().y;
        let max_height = (ui.ctx().content_rect().height() - frame_height).clamp(0.0, 400.0);

        egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
            let mut switched = None;
            ui.label(egui::RichText::new(i18n::t("menu.help.language_builtin")).weak().small());
            for lang in Language::BUILTIN {
                let label = if lang == active {
                    format!("✓ {}", lang.native_name())
                } else {
                    format!("   {}", lang.native_name())
                };
                ui.horizontal(|ui| {
                    draw_flag(ui, lang);
                    let button = ui.button(label);
                    if button.gained_focus() {
                        button.scroll_to_me(None);
                    }
                    if button.clicked() {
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
                        "No system font installed for {}. Install a system font that supports this language and restart RigelCut.",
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
                    if btn.gained_focus() {
                        btn.scroll_to_me(None);
                    }
                    if btn.clicked() {
                        if installed {
                            if let Some(applied) = self.select_installed(lang) {
                                switched = Some(applied);
                            } else {
                                self.start_download(lang, ui.ctx());
                            }
                        } else {
                            self.start_download(lang, ui.ctx());
                        }
                        ui.close();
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
            switched
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn language_menu_scrolls_to_the_end_in_a_short_viewport() {
        let ctx = egui::Context::default();
        let mut language_ui = LanguageUi::default();
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 240.0));
        let mut viewport = egui::Rect::NOTHING;
        let render = |events, language_ui: &mut LanguageUi, viewport: &mut egui::Rect| {
            let mut scroll_at_end = false;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen_rect), events, ..Default::default() }, |ui| {
                let menu = language_ui.menu_contents(ui);
                *viewport = menu.inner_rect;
                let max_offset = menu.content_size.y - viewport.height();
                assert!(max_offset > 0.0);
                assert!(viewport.height() < screen_rect.height());
                scroll_at_end = menu.state.clamped_offset().y >= max_offset - 1.0;
            }).drop_without_applying_deltas();
            scroll_at_end
        };

        assert!(!render(Vec::new(), &mut language_ui, &mut viewport));
        let scroll = vec![
            egui::Event::PointerMoved(viewport.center()),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -10_000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        render(scroll, &mut language_ui, &mut viewport);
        assert!(render(Vec::new(), &mut language_ui, &mut viewport));
    }

    #[test]
    fn language_menu_scrolls_new_keyboard_focus_into_view_without_overriding_wheel_scroll() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
        let mut language_ui = LanguageUi::default();
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 240.0));
        let mut render = |events| {
            let mut offset = 0.0;
            let mut viewport = egui::Rect::NOTHING;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen_rect), events, ..Default::default() }, |ui| {
                let menu = language_ui.menu_contents(ui);
                offset = menu.state.clamped_offset().y;
                viewport = menu.inner_rect;
            }).drop_without_applying_deltas();
            (offset, viewport)
        };
        assert_eq!(render(Vec::new()).0, 0.0);
        for _ in Language::ALL {
            render(vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let (focused_offset, viewport) = render(Vec::new());
        assert!(focused_offset > 0.0);
        let focus = ctx.memory(|mem| mem.focused()).expect("language button has focus");

        render(vec![
            egui::Event::PointerMoved(viewport.center()),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 10_000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        for _ in 0..60 {
            render(Vec::new());
        }
        assert_eq!(render(Vec::new()).0, 0.0);
        assert_eq!(ctx.memory(|mem| mem.focused()), Some(focus));
    }

    #[test]
    fn clicking_the_language_scrollbar_keeps_help_open() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.spacing.scroll = egui::style::ScrollStyle::solid());
        let mut language_ui = LanguageUi::default();
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 240.0));
        let mut render = |events| {
            let mut help_rect = egui::Rect::NOTHING;
            let mut help_id = egui::Id::NULL;
            let mut language_id = egui::Id::NULL;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen_rect), events, ..Default::default() }, |ui| {
                let help = egui::MenuBar::new().ui(ui, |ui| ui.menu_button("Help", |ui| {
                    language_id = ui.next_auto_id();
                    language_ui.menu(ui);
                })).inner;
                help_rect = help.response.rect;
                help_id = egui::Popup::menu(&help.response).get_id();
            }).drop_without_applying_deltas();
            (help_rect, help_id, language_id)
        };
        let pointer_button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (help, help_id, _) = render(Vec::new());
        let help = help.center();
        render(vec![egui::Event::PointerMoved(help), pointer_button(help, true)]);
        render(vec![pointer_button(help, false)]);
        let (_, _, language_id) = render(Vec::new());
        assert!(egui::Popup::is_id_open(&ctx, help_id));
        let language = ctx.memory(|mem| mem.area_rect(help_id)).expect("open Help menu").center();
        assert_eq!(ctx.layer_id_at(language).map(|layer| layer.id), Some(help_id));
        render(vec![egui::Event::PointerMoved(language), pointer_button(language, true)]);
        render(vec![pointer_button(language, false)]);
        render(Vec::new());
        let submenu_id = egui::menu::SubMenu::id_from_widget_id(language_id);
        let submenu = ctx.memory(|mem| mem.area_rect(submenu_id))
            .unwrap_or_else(|| panic!("Language submenu {submenu_id:?} did not open at {language:?}"));
        let style = ctx.global_style();
        let margin = egui::Frame::menu(&style).total_margin();
        let track = egui::pos2(submenu.right() - margin.right - style.spacing.scroll.bar_width / 2.0,
                               submenu.bottom() - margin.bottom - 4.0);
        assert_eq!(ctx.layer_id_at(track).map(|layer| layer.id), Some(submenu_id));
        render(vec![egui::Event::PointerMoved(track), pointer_button(track, true)]);
        render(vec![pointer_button(track, false)]);
        assert!(egui::Popup::is_id_open(&ctx, help_id));
        assert_eq!(ctx.layer_id_at(track).map(|layer| layer.id), Some(submenu_id));

        let outside = screen_rect.right_center() - egui::vec2(10.0, 0.0);
        render(vec![egui::Event::PointerMoved(outside), pointer_button(outside, true)]);
        render(vec![pointer_button(outside, false)]);
        assert!(!egui::Popup::is_id_open(&ctx, help_id));
    }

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
