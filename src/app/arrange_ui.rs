//! Canvas UI for arrays, align / distribute and snap-to-grid. The maths lives
//! in `crate::arrange`; this file only holds dialog state and egui code.

use eframe::egui::{self, Color32, Painter, Rect, RichText, Shape, Stroke};

use super::App;
use crate::arrange::{self, CircleCentre, CircularArray, GridArray, HAlign, Spacing, VAlign, MAX_ARRAY_ITEMS};
use crate::geom::{Affine, BBox, P};
use crate::i18n;
use crate::icons::{self, Icon, IconButton};
use crate::uiutil::{self, Tone};
use crate::model::ObjKind;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArrayKind {
    Grid,
    Circular,
}

pub(super) struct ArrangeState {
    pub(super) show_array: bool,
    kind: ArrayKind,
    grid: GridArray,
    circ: CircularArray,
    /// Circular: use `centre` instead of `radius`.
    use_point: bool,
    radius: f64,
    centre: P,
    /// Align relative to the bed instead of the selection bounding box.
    align_to_bed: bool,
}

impl Default for ArrangeState {
    fn default() -> Self {
        ArrangeState {
            show_array: false,
            kind: ArrayKind::Grid,
            grid: GridArray::default(),
            circ: CircularArray::default(),
            use_point: false,
            radius: 40.0,
            centre: P::new(0.0, 0.0),
            align_to_bed: false,
        }
    }
}

impl App {
    /// Transforms of the array as currently set up (first = original).
    fn array_transforms(&self) -> Vec<Affine> {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            return Vec::new();
        }
        let a = &self.arrange;
        match a.kind {
            ArrayKind::Grid => a.grid.transforms((bb.width(), bb.height())),
            ArrayKind::Circular => {
                let centre = if a.use_point { CircleCentre::Point(a.centre) } else { CircleCentre::Radius(a.radius) };
                CircularArray { centre, ..a.circ }.transforms(bb.center())
            }
        }
    }

    pub(super) fn open_array(&mut self) {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            self.info(i18n::t("arrange.select_first"));
            return;
        }
        if !self.arrange.show_array {
            // A sensible fixed centre to start from: below the selection by the radius.
            let c = bb.center();
            self.arrange.centre = P::new(c.x, c.y - self.arrange.radius);
        }
        self.arrange.show_array = true;
    }

    fn apply_array(&mut self) {
        let ts = self.array_transforms();
        if ts.len() < 2 {
            return;
        }
        let out = arrange::result_bbox(&self.sel_bbox(), &ts);
        self.checkpoint();
        let ids: Vec<u64> = self.sel.iter().copied().collect();
        let new = arrange::apply_array(&mut self.project, &ids, &ts);
        let n = new.len();
        self.sel.extend(new);
        let n_str = n.to_string();
        if self.bed_bbox().contains_box(&out) {
            self.info(i18n::tf("arrange.added", &[("count", &n_str)]));
        } else {
            self.error(i18n::tf("arrange.added_outside", &[("count", &n_str)]));
        }
    }

    pub(super) fn array_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        if !self.arrange.show_array {
            return;
        }
        let bb = self.sel_bbox();
        let mut open = true;
        let mut apply = false;
        let mut close = false;
        egui::Window::new(i18n::t("dialog.array")).id(egui::Id::unique("arrange_array")).open(&mut open).resizable(false).default_width(300.0).constrain_to(below_menu).vscroll(true).show(ctx, |ui| {
            if bb.is_empty() {
                ui.label(i18n::t("arrange.select_prompt"));
                return;
            }
            let a = &mut self.arrange;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut a.kind, ArrayKind::Grid, i18n::t("arrange.grid"));
                ui.selectable_value(&mut a.kind, ArrayKind::Circular, i18n::t("arrange.circular"));
            });
            ui.separator();
            match a.kind {
                ArrayKind::Grid => {
                    let g = &mut a.grid;
                    egui::Grid::new("array_grid").num_columns(2).show(ui, |ui| {
                        ui.label(i18n::t("arrange.columns"));
                        ui.add(egui::DragValue::new(&mut g.cols).range(1..=100));
                        ui.end_row();
                        ui.label(i18n::t("arrange.rows"));
                        ui.add(egui::DragValue::new(&mut g.rows).range(1..=100));
                        ui.end_row();
                        ui.label(i18n::t("arrange.spacing"));
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut g.spacing, Spacing::Gap, i18n::t("arrange.gap")).on_hover_text(i18n::t("arrange.gap_tip"));
                            ui.radio_value(&mut g.spacing, Spacing::Pitch, i18n::t("arrange.pitch")).on_hover_text(i18n::t("arrange.pitch_tip"));
                        });
                        ui.end_row();
                        let lo = if g.spacing == Spacing::Gap { -1000.0 } else { 0.0 };
                        ui.label(i18n::t("arrange.x_spacing"));
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut g.dx).speed(0.1).range(lo..=3000.0).max_decimals(3).suffix(" mm"));
                            ui.selectable_value(&mut g.left, false, "→");
                            ui.selectable_value(&mut g.left, true, "←");
                        });
                        ui.end_row();
                        ui.label(i18n::t("arrange.y_spacing"));
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut g.dy).speed(0.1).range(lo..=3000.0).max_decimals(3).suffix(" mm"));
                            ui.selectable_value(&mut g.down, true, "↓");
                            ui.selectable_value(&mut g.down, false, "↑");
                        });
                        ui.end_row();
                    });
                    // keep the item count sane
                    while (g.cols * g.rows) as usize > MAX_ARRAY_ITEMS {
                        if g.cols >= g.rows { g.cols -= 1 } else { g.rows -= 1 }
                    }
                }
                ArrayKind::Circular => {
                    let c = &mut a.circ;
                    egui::Grid::new("array_circ").num_columns(2).show(ui, |ui| {
                        ui.label(i18n::t("arrange.count"));
                        ui.add(egui::DragValue::new(&mut c.count).range(1..=360)).on_hover_text(i18n::t("arrange.count_tip"));
                        ui.end_row();
                        ui.label(i18n::t("arrange.centre"));
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut a.use_point, false, i18n::t("arrange.radius"));
                            ui.radio_value(&mut a.use_point, true, i18n::t("arrange.point"));
                        });
                        ui.end_row();
                        if a.use_point {
                            ui.label(i18n::t("arrange.centre_xy"));
                            ui.horizontal(|ui| {
                                ui.add(egui::DragValue::new(&mut a.centre.x).speed(0.1).max_decimals(3).suffix(" mm"));
                                ui.add(egui::DragValue::new(&mut a.centre.y).speed(0.1).max_decimals(3).suffix(" mm"));
                            });
                            ui.end_row();
                        } else {
                            ui.label(i18n::t("arrange.radius"));
                            ui.add(egui::DragValue::new(&mut a.radius).speed(0.1).range(0.0..=3000.0).max_decimals(3).suffix(" mm"));
                            ui.end_row();
                            ui.label(i18n::t("arrange.start_angle"));
                            ui.add(egui::DragValue::new(&mut c.start_deg).speed(1.0).range(-360.0..=360.0).suffix("°"))
                                .on_hover_text(i18n::t("arrange.start_angle_tip"));
                            ui.end_row();
                        }
                        ui.label(i18n::t("arrange.rotate_copies"));
                        ui.checkbox(&mut c.rotate, "").on_hover_text(i18n::t("arrange.rotate_copies_tip"));
                        ui.end_row();
                    });
                    if a.use_point {
                        let (_, r, ang) = CircularArray { centre: CircleCentre::Point(a.centre), ..*c }.geometry(bb.center());
                        ui.weak(i18n::tf("arrange.radius_summary", &[("r", &format!("{r:.2}")), ("ang", &format!("{ang:.1}"))]));
                    }
                }
            }
            ui.separator();
            let ts = self.array_transforms();
            let out = arrange::result_bbox(&bb, &ts);
            ui.label(i18n::tf(
                "arrange.result_summary",
                &[
                    ("total", &ts.len().to_string()),
                    ("new", &ts.len().saturating_sub(1).to_string()),
                    ("w", &format!("{:.1}", out.width())),
                    ("h", &format!("{:.1}", out.height())),
                ],
            ));
            if !out.is_empty() && !self.bed_bbox().contains_box(&out) {
                ui.label(RichText::new(i18n::t("arrange.outside_bed")).color(uiutil::tone(ui.visuals(), Tone::Warning)));
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(ts.len() > 1, egui::Button::new(RichText::new(i18n::t("arrange.apply")).strong())).clicked() {
                    apply = true;
                }
                if ui.button(i18n::t("dialog.close")).clicked() {
                    close = true;
                }
            });
        });
        if apply {
            self.apply_array();
            close = true;
        }
        if !open || close {
            self.arrange.show_array = false;
        }
    }

    /// Faint outlines of the copies the open Array dialog would create.
    pub(super) fn draw_array_ghost(&self, painter: &Painter) {
        if !self.arrange.show_array || self.sel.is_empty() {
            return;
        }
        let ts = self.array_transforms();
        if ts.len() < 2 {
            return;
        }
        let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(40, 120, 230, 140));
        let mut budget: usize = 200_000; // points; keeps huge arrays of detailed art responsive
        for o in self.project.objects.iter().filter(|o| self.sel.contains(&o.id)) {
            let world: Vec<Vec<P>> = match &o.kind {
                ObjKind::Vector(_) => o.world_paths().into_iter().map(|p| p.pts).collect(),
                ObjKind::Image(_) => {
                    let c = o.image_corners();
                    vec![vec![c[0], c[1], c[2], c[3], c[0]]]
                }
            };
            for t in &ts[1..] {
                for pts in &world {
                    if budget < pts.len() {
                        return;
                    }
                    budget -= pts.len();
                    painter.add(Shape::line(pts.iter().map(|q| self.to_screen(t.apply(*q))).collect(), stroke));
                }
            }
        }
        if self.arrange.kind == ArrayKind::Circular {
            let a = &self.arrange;
            let centre = if a.use_point { CircleCentre::Point(a.centre) } else { CircleCentre::Radius(a.radius) };
            let (o, r, _) = CircularArray { centre, ..a.circ }.geometry(self.sel_bbox().center());
            let s = self.to_screen(o);
            painter.circle_stroke(s, r as f32 * self.zoom, Stroke::new(1.0, Color32::from_rgba_unmultiplied(40, 120, 230, 60)));
            painter.line_segment([s - egui::Vec2::new(6.0, 0.0), s + egui::Vec2::new(6.0, 0.0)], stroke);
            painter.line_segment([s - egui::Vec2::new(0.0, 6.0), s + egui::Vec2::new(0.0, 6.0)], stroke);
        }
    }

    fn offset_objects(&mut self, offsets: &[(u64, (f64, f64))]) {
        self.checkpoint();
        for (id, (dx, dy)) in offsets {
            if let Some(o) = self.project.objects.iter_mut().find(|o| o.id == *id) {
                o.transform = Affine::translate(*dx, *dy).then_after(&o.transform);
            }
        }
    }

    fn selected_boxes(&self) -> (Vec<u64>, Vec<BBox>) {
        self.project.objects.iter().filter(|o| self.sel.contains(&o.id)).map(|o| (o.id, o.bbox())).unzip()
    }

    fn align(&mut self, h: Option<HAlign>, v: Option<VAlign>) {
        let (ids, boxes) = self.selected_boxes();
        if boxes.is_empty() {
            return;
        }
        let to_bed = self.arrange.align_to_bed;
        if !to_bed && boxes.len() < 2 {
            self.info(i18n::t("arrange.align_need_two"));
            return;
        }
        let target = if to_bed { self.bed_bbox() } else { self.sel_bbox() };
        let offs = arrange::align_offsets(&boxes, &target, h, v);
        if offs.iter().all(|(x, y)| x.abs() < 1e-12 && y.abs() < 1e-12) {
            return;
        }
        self.offset_objects(&ids.into_iter().zip(offs).collect::<Vec<_>>());
    }

    fn distribute(&mut self, horizontal: bool) {
        let (ids, boxes) = self.selected_boxes();
        if boxes.len() < 3 {
            self.info(i18n::t("arrange.distribute_need_three"));
            return;
        }
        let offs = arrange::distribute_offsets(&boxes, horizontal);
        let offs: Vec<(u64, (f64, f64))> =
            ids.into_iter().zip(offs).map(|(id, d)| (id, if horizontal { (d, 0.0) } else { (0.0, d) })).collect();
        self.offset_objects(&offs);
    }

    /// Align / distribute entries for the Arrange menu.
    pub(super) fn align_menu(&mut self, ui: &mut egui::Ui) {
        let has = !self.sel.is_empty();
        ui.menu_button(i18n::t("arrange.align"), |ui| {
            ui.checkbox(&mut self.arrange.align_to_bed, i18n::t("arrange.relative_to_bed")).on_hover_text(i18n::t("arrange.relative_to_bed_tip"));
            ui.separator();
            let items: [(&str, Option<HAlign>, Option<VAlign>); 6] = [
                ("arrange.align_left", Some(HAlign::Left), None),
                ("arrange.align_centre", Some(HAlign::Center), None),
                ("arrange.align_right", Some(HAlign::Right), None),
                ("arrange.align_top", None, Some(VAlign::Top)),
                ("arrange.align_middle", None, Some(VAlign::Middle)),
                ("arrange.align_bottom", None, Some(VAlign::Bottom)),
            ];
            for (i, (key, h, v)) in items.into_iter().enumerate() {
                if i == 3 {
                    ui.separator();
                }
                if ui.add_enabled(has, egui::Button::new(i18n::t(key))).clicked() {
                    self.align(h, v);
                }
            }
        });
        ui.menu_button(i18n::t("arrange.distribute"), |ui| {
            let ok = self.sel.len() >= 3;
            if ui.add_enabled(ok, egui::Button::new(i18n::t("arrange.dist_h"))).clicked() {
                self.distribute(true);
            }
            if ui.add_enabled(ok, egui::Button::new(i18n::t("arrange.dist_v"))).clicked() {
                self.distribute(false);
            }
        });
    }

    /// Toolbar controls: Array… and the snap-to-grid toggle.
    pub(super) fn arrange_toolbar(&mut self, ui: &mut egui::Ui) {
        if ui.add_enabled(!self.sel.is_empty(), IconButton::icon(Icon::Array, i18n::t("arrange.toolbar_array_tip"))).on_hover_text(i18n::t("arrange.toolbar_array_tip")).clicked() {
            self.open_array();
        }
        if ui.add(IconButton::icon(Icon::Fill, i18n::t("arrange.toolbar_fill_tip"))).on_hover_text(i18n::t("arrange.toolbar_fill_tip")).clicked() {
            self.open_fill();
        }
        let s = &mut self.settings;
        icons::toggle(ui, &mut s.snap_grid, IconButton::icon(Icon::Magnet, i18n::t("settings.snap_grid"))).on_hover_text(i18n::t("settings.snap_grid_tip"));
        if s.snap_grid {
            ui.add(egui::DragValue::new(&mut s.snap_size).speed(0.1).range(0.01..=100.0).max_decimals(2).suffix(" mm"))
                .on_hover_text(i18n::t("settings.snap_size"));
        }
    }

    /// Grid size to snap drags to right now, if any (Ctrl enables snapping, Alt disables it).
    pub(super) fn snap_grid(&self, ctrl: bool, alt: bool) -> Option<f64> {
        ((self.settings.snap_grid || ctrl) && !alt && self.settings.snap_size > 1e-6).then_some(self.settings.snap_size)
    }
}
