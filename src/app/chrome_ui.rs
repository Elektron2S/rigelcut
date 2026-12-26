//! Canvas-first minimal chrome overlays: floating contextual selection bar,
//! inline layer/colour popover, floating tool dock, and sidebar restore pill.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Order, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};

use super::{c32, App, LayerEditTracker, Tool, MAX_RATE};
use crate::geom::{Affine, BBox};
use crate::i18n;
use crate::icons::{self, Icon, IconButton};
use crate::model::{LayerMode, PALETTE};

#[derive(Default)]
pub(super) struct ChromeState {
    pub(super) layer_popover: bool,
}

fn floating_frame(ui: &egui::Ui) -> egui::Frame {
    let dark = ui.visuals().dark_mode;
    let (fill, stroke, shadow_alpha) = if dark {
        (
            Color32::from_rgba_unmultiplied(15, 23, 42, 240),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(124, 196, 255, 68)),
            115,
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(248, 249, 253, 244),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(31, 95, 167, 56)),
            36,
        )
    };
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 6))
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(shadow_alpha),
        })
}

enum SelectionLayer {
    Single(u32),
    Mixed,
    None,
}

impl App {
    pub(super) fn chrome_sidebar_visible(&self) -> bool {
        !self.settings.minimal_chrome && self.settings.show_sidebar
    }

    pub(super) fn toggle_minimal_chrome(&mut self) {
        self.settings.minimal_chrome = !self.settings.minimal_chrome;
        self.chrome.layer_popover = false;
        self.fitted = false;
        self.save_settings();
    }

    pub(super) fn toggle_sidebar(&mut self) {
        self.settings.show_sidebar = !self.settings.show_sidebar;
        self.fitted = false;
        self.save_settings();
    }

    pub(super) fn toggle_machine_panel(&mut self) {
        if self.settings.minimal_chrome {
            self.settings.minimal_chrome = false;
            self.settings.show_sidebar = true;
            self.settings.show_machine_panel = true;
            self.chrome.layer_popover = false;
            self.fitted = false;
        } else if !self.settings.show_sidebar {
            self.settings.show_sidebar = true;
            self.settings.show_machine_panel = true;
            self.fitted = false;
        } else {
            self.settings.show_machine_panel = !self.settings.show_machine_panel;
        }
        self.save_settings();
    }

    fn selection_layer(&self) -> SelectionLayer {
        let mut found: Option<u32> = None;
        for o in &self.project.objects {
            if !self.sel.contains(&o.id) {
                continue;
            }
            match found {
                None => found = Some(o.layer),
                Some(id) if id != o.layer => return SelectionLayer::Mixed,
                Some(_) => {}
            }
        }
        match found {
            Some(id) => SelectionLayer::Single(id),
            None => SelectionLayer::None,
        }
    }

    /// Numeric X/Y/W/H and aspect-lock controls shared between the normal toolbar
    /// and the floating contextual selection bar.
    pub(super) fn selection_transform_controls(&mut self, ui: &mut egui::Ui, bb: BBox, include_rotate: bool) {
        let (mut x, mut y, mut w, mut h) = if bb.is_empty() {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (bb.min.x, bb.min.y, bb.width(), bb.height())
        };
        let (ox, oy, ow, oh) = (x, y, w, h);
        let mut edited = false;
        ui.label("X");
        edited |= ui.add(egui::DragValue::new(&mut x).speed(0.1).max_decimals(3).suffix(" mm")).changed();
        ui.label("Y");
        edited |= ui.add(egui::DragValue::new(&mut y).speed(0.1).max_decimals(3).suffix(" mm")).changed();
        ui.separator();
        ui.label("W");
        let wc = ui
            .add(egui::DragValue::new(&mut w).speed(0.1).range(0.01..=10000.0).max_decimals(3).suffix(" mm"))
            .changed();
        ui.label("H");
        let hc = ui
            .add(egui::DragValue::new(&mut h).speed(0.1).range(0.01..=10000.0).max_decimals(3).suffix(" mm"))
            .changed();
        icons::toggle(ui, &mut self.lock_ratio, IconButton::icon(Icon::Lock, i18n::t("toolbar.lock_ratio")))
            .on_hover_text(i18n::t("toolbar.lock_ratio"));
        if include_rotate {
            ui.separator();
            ui.add(egui::DragValue::new(&mut self.rotate_deg).speed(1.0).range(-360.0..=360.0).suffix("°"));
            if ui.button(i18n::t("toolbar.rotate")).clicked() {
                self.rotate(self.rotate_deg);
            }
        }
        if !bb.is_empty() && (edited || wc || hc) {
            self.checkpoint();
            if edited {
                self.transform_selection(Affine::translate(x - ox, y - oy));
            }
            if (wc || hc) && ow > 1e-9 && oh > 1e-9 {
                let (mut sx, mut sy) = (w / ow, h / oh);
                if self.lock_ratio {
                    if wc {
                        sy = sx;
                    } else {
                        sx = sy;
                    }
                }
                self.transform_selection(Affine::scale_about(sx, sy, bb.min));
            }
        }
    }

    /// Floating canvas overlays for minimal-chrome mode and collapsed sidebar state.
    pub(super) fn canvas_overlays(&mut self, ctx: &egui::Context, canvas_rect: Rect) {
        if canvas_rect.width() < 40.0 || canvas_rect.height() < 40.0 {
            return;
        }
        let bounds = canvas_rect.shrink(8.0);

        if !self.settings.minimal_chrome {
            self.chrome.layer_popover = false;
            self.sidebar_divider_handle(ctx, canvas_rect);
            return;
        }

        if self.sel.is_empty() {
            self.chrome.layer_popover = false;
        } else {
            let bar_rect = self.contextual_selection_bar(ctx, canvas_rect, bounds);
            if self.chrome.layer_popover {
                self.contextual_layer_popover(ctx, bar_rect, bounds);
            }
        }

        self.minimal_toast(ctx, canvas_rect, bounds);
        self.minimal_tool_dock(ctx, canvas_rect, bounds);
    }

    /// Collapse/expand handle centered vertically on the canvas/sidebar division bar.
    fn sidebar_divider_handle(&mut self, ctx: &egui::Context, canvas_rect: Rect) {
        const HANDLE_W: f32 = 18.0;
        const HANDLE_H: f32 = 52.0;

        let open = self.settings.show_sidebar;
        let glyph = if open { "▸" } else { "◂" };
        let tip = if open {
            i18n::t("chrome.hide_sidebar_tip")
        } else {
            i18n::t("chrome.show_panels_tip")
        };

        egui::Area::new(egui::Id::unique("chrome_sidebar_divider_handle"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(canvas_rect.right() - HANDLE_W, canvas_rect.center().y - HANDLE_H * 0.5))
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(HANDLE_W, HANDLE_H), Sense::click());
                let dark = ui.visuals().dark_mode;
                let hovered = resp.hovered();
                let (fill, stroke, text_color) = if dark {
                    (
                        if hovered {
                            Color32::from_rgba_unmultiplied(30, 46, 78, 248)
                        } else {
                            Color32::from_rgba_unmultiplied(15, 23, 42, 236)
                        },
                        Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(124, 196, 255, if hovered { 145 } else { 72 }),
                        ),
                        if hovered {
                            Color32::from_rgb(236, 245, 255)
                        } else {
                            ui.visuals().text_color()
                        },
                    )
                } else {
                    (
                        if hovered {
                            Color32::from_rgba_unmultiplied(232, 240, 252, 250)
                        } else {
                            Color32::from_rgba_unmultiplied(248, 249, 253, 240)
                        },
                        Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(31, 95, 167, if hovered { 130 } else { 64 }),
                        ),
                        ui.visuals().text_color(),
                    )
                };
                let radius = CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 };
                ui.painter().rect(rect, radius, fill, stroke, StrokeKind::Inside);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    glyph,
                    egui::FontId::proportional(13.0),
                    text_color,
                );
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
                if resp.clicked() {
                    self.toggle_sidebar();
                }
            });
    }

    fn contextual_selection_bar(&mut self, ctx: &egui::Context, canvas_rect: Rect, bounds: Rect) -> Rect {
        let bb = self.sel_bbox();
        let sel_layer = self.selection_layer();
        let resp = egui::Area::new(egui::Id::unique("chrome_selection_bar"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(canvas_rect.center().x, canvas_rect.top() + 12.0))
            .pivot(Align2::CENTER_TOP)
            .constrain_to(bounds)
            .show(ctx, |ui| {
                floating_frame(ui).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        self.layer_pill_button(ui, &sel_layer);
                        ui.separator();
                        self.selection_transform_controls(ui, bb, false);
                        ui.separator();
                        if ui.button("⇔").on_hover_text(i18n::t("menu.arrange.mirror_h")).clicked() {
                            self.mirror(true);
                        }
                        if ui.button("⇕").on_hover_text(i18n::t("menu.arrange.mirror_v")).clicked() {
                            self.mirror(false);
                        }
                        if ui.button("⟲").on_hover_text(i18n::t("menu.arrange.rotate_ccw")).clicked() {
                            self.rotate(90.0);
                        }
                        if ui.button("⟳").on_hover_text(i18n::t("menu.arrange.rotate_cw")).clicked() {
                            self.rotate(-90.0);
                        }
                        if ui.button("⊕").on_hover_text(i18n::t("menu.arrange.center_bed")).clicked() {
                            self.center_on_bed();
                        }
                        if ui.button("⧉").on_hover_text(i18n::t("chrome.duplicate")).clicked() {
                            self.duplicate_selection();
                        }
                        if self.sel.len() >= 2
                            && ui.button(i18n::t("chrome.weld")).on_hover_text(i18n::t("menu.edit.weld_tip")).clicked()
                        {
                            self.weld_selection();
                        }
                        if ui.button("🗑").on_hover_text(i18n::t("toolbar.delete")).clicked() {
                            self.delete_selection();
                        }
                    });
                });
            });
        resp.response.rect
    }

    fn layer_pill_button(&mut self, ui: &mut egui::Ui, sel_layer: &SelectionLayer) {
        let (swatch_color, text) = match sel_layer {
            SelectionLayer::Single(id) => {
                if let Some(l) = self.project.layer(*id) {
                    (
                        Some(c32(l.color)),
                        format!("{} · {:.0} / {:.0}%", i18n::core(l.mode.label()), l.speed, l.power),
                    )
                } else {
                    (None, i18n::t("chrome.mixed_layers"))
                }
            }
            SelectionLayer::Mixed | SelectionLayer::None => (None, i18n::t("chrome.mixed_layers")),
        };

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let (r, sw_resp) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::click());
            if let Some(color) = swatch_color {
                ui.painter().rect_filled(r, 3.0, color);
            } else {
                let half = Rect::from_min_max(r.min, Pos2::new(r.center().x, r.max.y));
                let right = Rect::from_min_max(Pos2::new(r.center().x, r.min.y), r.max);
                ui.painter().rect_filled(half, 2.0, c32(PALETTE[2]));
                ui.painter().rect_filled(right, 2.0, c32(PALETTE[5]));
            }
            ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, Color32::GRAY), StrokeKind::Inside);
            let btn_resp = ui
                .selectable_label(self.chrome.layer_popover, format!("{text} ▾"))
                .on_hover_text(i18n::t("chrome.layer_settings_tip"));
            if sw_resp.on_hover_text(i18n::t("chrome.layer_settings_tip")).clicked() || btn_resp.clicked() {
                self.chrome.layer_popover = !self.chrome.layer_popover;
            }
        });
    }

    fn contextual_layer_popover(&mut self, ctx: &egui::Context, bar_rect: Rect, bounds: Rect) {
        let sel_layer = self.selection_layer();
        let active_color = match sel_layer {
            SelectionLayer::Single(id) => self.project.layer(id).map(|l| l.color),
            _ => None,
        };
        let mut open_full_for: Option<u32> = None;
        let mut close_popover = false;

        egui::Area::new(egui::Id::unique("chrome_layer_popover"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(bar_rect.center().x, bar_rect.bottom() + 6.0))
            .pivot(Align2::CENTER_TOP)
            .constrain_to(bounds)
            .show(ctx, |ui| {
                floating_frame(ui).show(ui, |ui| {
                    ui.set_min_width(240.0);
                    ui.horizontal(|ui| {
                        ui.strong(i18n::t("chrome.layer_color"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✕").clicked() {
                                close_popover = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    // 2 rows of 8 palette swatches
                    for row in PALETTE.chunks(8) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for &c in row {
                                let (r, resp) = ui.allocate_exact_size(Vec2::new(24.0, 18.0), Sense::click());
                                ui.painter().rect_filled(r, 3.0, c32(c));
                                let is_cur = active_color == Some(c);
                                let stroke = if is_cur || resp.hovered() {
                                    Stroke::new(2.0, ui.visuals().strong_text_color())
                                } else {
                                    Stroke::new(1.0, Color32::GRAY)
                                };
                                ui.painter().rect_stroke(r, 3.0, stroke, StrokeKind::Inside);
                                if resp.on_hover_text(i18n::t("status.assign_color_tip")).clicked() {
                                    self.assign_color(c);
                                }
                            }
                        });
                    }

                    if let SelectionLayer::Single(id) = sel_layer
                        && self.project.layer(id).is_some()
                    {
                        ui.separator();
                        let before_layers = self.project.layers.clone();
                        let mut tracker = LayerEditTracker::new(
                            self.layer_edit_coalesce.filter(|(lid, _, _)| *lid == id).map(|(_, field, g)| (field, g)),
                        );
                        let l = self.project.layer_mut(id).unwrap();
                        egui::Grid::new("chrome_ctx_layer_grid").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                            ui.label(i18n::t("layers.col_mode"));
                            egui::ComboBox::from_id_salt(("chrome_mode", id))
                                .selected_text(i18n::core(l.mode.label()))
                                .show_ui(ui, |ui| {
                                    for m in LayerMode::ALL {
                                        tracker.discrete(ui.selectable_value(&mut l.mode, m, i18n::core(m.label())).changed());
                                    }
                                });
                            ui.end_row();
                            ui.label(i18n::t("layer.speed"));
                            tracker.track_drag("speed", ui, &mut l.speed, 1.0..=MAX_RATE, |dv| {
                                dv.speed(10.0).suffix(" mm/min")
                            });
                            ui.end_row();
                            ui.label(i18n::t("layer.max_power"));
                            tracker.track_slider("power", ui, &mut l.power, 0.0..=100.0, |s| s.suffix(" %"));
                            ui.end_row();
                            ui.label(i18n::t("layers.col_out"));
                            tracker.discrete(ui.checkbox(&mut l.output, "").changed());
                            ui.end_row();
                        });
                        self.finish_layer_edits(id, before_layers, tracker);

                        ui.separator();
                        if ui.button(i18n::t("chrome.open_layer_settings")).clicked() {
                            open_full_for = Some(id);
                        }
                    }
                });
            });

        if close_popover {
            self.chrome.layer_popover = false;
        }
        if let Some(id) = open_full_for {
            self.cur_layer = Some(id);
            self.settings.minimal_chrome = false;
            self.settings.show_sidebar = true;
            self.chrome.layer_popover = false;
            self.fitted = false;
            self.save_settings();
        }
    }

    fn minimal_toast(&self, ctx: &egui::Context, canvas_rect: Rect, bounds: Rect) {
        let Some((msg, err, t)) = &self.message else {
            return;
        };
        if t.elapsed().as_secs() >= 8 {
            return;
        }
        egui::Area::new(egui::Id::unique("chrome_toast"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(canvas_rect.center().x, canvas_rect.bottom() - 56.0))
            .pivot(Align2::CENTER_BOTTOM)
            .constrain_to(bounds)
            .show(ctx, |ui| {
                floating_frame(ui).show(ui, |ui| {
                    let color = if *err { Color32::RED } else { ui.visuals().text_color() };
                    ui.label(RichText::new(msg).color(color));
                });
            });
    }

    fn minimal_tool_dock(&mut self, ctx: &egui::Context, canvas_rect: Rect, bounds: Rect) {
        egui::Area::new(egui::Id::unique("chrome_tool_dock"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(canvas_rect.center().x, canvas_rect.bottom() - 12.0))
            .pivot(Align2::CENTER_BOTTOM)
            .constrain_to(bounds)
            .show(ctx, |ui| {
                floating_frame(ui).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.tool, Tool::Select, i18n::t("toolbar.select"))
                            .on_hover_text(i18n::t("toolbar.select_tip"));
                        ui.selectable_value(&mut self.tool, Tool::Rect, i18n::t("toolbar.rect"))
                            .on_hover_text(i18n::t("toolbar.rect_tip"));
                        ui.selectable_value(&mut self.tool, Tool::Ellipse, i18n::t("toolbar.ellipse"))
                            .on_hover_text(i18n::t("toolbar.ellipse_tip"));
                        ui.separator();
                        if ui.button(i18n::t("toolbar.import")).clicked() {
                            self.dialog_import();
                        }
                        let snap = &mut self.settings;
                        ui.toggle_value(&mut snap.snap_grid, "🧲").on_hover_text(i18n::t("settings.snap_grid_tip"));
                        if snap.snap_grid {
                            ui.add(
                                egui::DragValue::new(&mut snap.snap_size)
                                    .speed(0.1)
                                    .range(0.01..=100.0)
                                    .max_decimals(2)
                                    .suffix(" mm"),
                            )
                            .on_hover_text(i18n::t("settings.snap_size"));
                        }
                        ui.toggle_value(&mut self.show_preview, i18n::t("toolbar.preview"));
                        if ui.button(i18n::t("toolbar.fit")).on_hover_text(i18n::t("menu.view.zoom_bed")).clicked() {
                            self.fitted = false;
                        }
                        ui.separator();
                        if ui
                            .button(format!("◧ {}", i18n::t("chrome.panels")))
                            .on_hover_text(i18n::t("chrome.focus_tip"))
                            .clicked()
                        {
                            self.toggle_minimal_chrome();
                        }
                    });
                });
            });
    }
}
