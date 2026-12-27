use std::ops::RangeInclusive;

use eframe::egui::{self, Rect, RichText};
use rigelcut::partgen::{self, CodeGenParams, CodeKind, PartKind, PartParams};

use super::{App, JobPurpose};
use crate::gcode::JobOptions;
use crate::i18n;
use crate::model::Project;

pub(super) struct PartGenState {
    open: bool,
    params: PartParams,
    alternate_code: CodeGenParams,
    auto_place: bool,
    replace: bool,
}

impl Default for PartGenState {
    fn default() -> Self {
        Self {
            open: false,
            params: PartParams::default(),
            alternate_code: CodeGenParams::defaults(CodeKind::Code128),
            auto_place: true,
            replace: false,
        }
    }
}

enum Action {
    Add,
    SaveSvg,
}

impl App {
    pub(super) fn open_partgen(&mut self) {
        self.partgen.open = true;
    }

    pub(super) fn partgen_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        if !self.partgen.open {
            return;
        }
        let bed = self.bed();
        let state = &mut self.partgen;
        let mut open = state.open;
        let mut action = None;
        window(below_menu).open(&mut open).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                for kind in PartKind::ALL {
                    ui.selectable_value(&mut state.params.kind, kind, i18n::t(kind_keys(kind).0));
                }
            });
            ui.weak(i18n::t(kind_keys(state.params.kind).1));
            ui.separator();

            egui::Grid::new(("partgen_fields", state.params.kind.slug())).num_columns(2).show(ui, |ui| {
                fields(ui, state);
                let mut origin = state.params.origin();
                ui.label(i18n::t("testgen.position"));
                ui.horizontal(|ui| {
                    ui.add(mm_input(&mut origin.x, 0.0..=bed.0).prefix("X "));
                    ui.add(mm_input(&mut origin.y, 0.0..=bed.1).prefix("Y "));
                });
                ui.end_row();
                state.params.set_origin(origin);
            });

            let (w, h) = state.params.footprint();
            ui.label(i18n::tf("partgen.footprint", &[("w", &format!("{w:.1}")), ("h", &format!("{h:.1}"))]));
            if w > bed.0 || h > bed.1 {
                ui.colored_label(ui.visuals().warn_fg_color, i18n::t("partgen.too_large"));
            }
            ui.separator();
            ui.checkbox(&mut state.auto_place, i18n::t("partgen.auto_place")).on_hover_text(i18n::t("testgen.autoplace"));
            ui.checkbox(&mut state.replace, i18n::t("partgen.replace_design"))
                .on_hover_text(i18n::t("testgen.replace_design"));
            ui.horizontal_wrapped(|ui| {
                if ui.button(RichText::new(i18n::t("testgen.add_to_design")).strong()).clicked() {
                    action = Some(Action::Add);
                }
                if ui.button(i18n::t("testgen.save_svg")).on_hover_text(i18n::t("testgen.save_svg_tip")).clicked() {
                    action = Some(Action::SaveSvg);
                }
            });
        });
        self.partgen.open = open;
        match action {
            Some(Action::Add) => self.add_part_to_design(),
            Some(Action::SaveSvg) => self.save_part_svg(),
            None => {}
        }
    }

    fn add_part_to_design(&mut self) {
        let bed = self.bed();
        let before = self.project.clone();
        let mut replacement = self.partgen.replace.then(Project::default);
        let target = replacement.as_mut().unwrap_or(&mut self.project);
        let result =
            partgen::add_part(target, &self.partgen.params, bed, self.settings.curve_tolerance, self.partgen.auto_place);
        match result {
            Ok(added) => {
                if let Some(project) = replacement {
                    self.project = project;
                    self.platform.reset_document();
                    self.project_path = None;
                    self.link_seen = None;
                }
                self.record_edit(before);
                self.sel = added.ids.into_iter().collect();
                self.show_preview = true;
                self.preview_t = 1.0;
                let at = if added.moved {
                    i18n::tf(
                        "msg.test_free_spot",
                        &[("x", &format!("{:.0}", added.origin.x)), ("y", &format!("{:.0}", added.origin.y))],
                    )
                } else {
                    String::new()
                };
                self.info(i18n::tf("partgen.estimating", &[("at", &at)]));
                self.spawn_job_gen(self.project.clone(), JobOptions::default(), JobPurpose::PartEstimate);
            }
            Err(e) => self.partgen_error(&e),
        }
    }

    fn partgen_error(&mut self, error: &anyhow::Error) {
        self.error(i18n::tf("partgen.failed", &[("error", &i18n::core(&format!("{error:#}")))]));
    }

    fn part_svg_project(&self, bed: (f64, f64)) -> anyhow::Result<Project> {
        let mut project = Project::default();
        partgen::add_part(&mut project, &self.partgen.params, bed, self.settings.curve_tolerance, self.partgen.auto_place)?;
        Ok(project)
    }

    fn save_part_svg(&mut self) {
        let bed = self.bed();
        let project = match self.part_svg_project(bed) {
            Ok(project) => project,
            Err(e) => {
                self.partgen_error(&e);
                return;
            }
        };
        let name = format!("part-{}.svg", self.partgen.params.kind.slug());
        let Some(mut path) = self.save_file(|d| d.add_filter("SVG", &["svg"]).set_file_name(name)) else { return };
        if path.extension().is_none() {
            path.set_extension("svg");
        }
        match std::fs::write(&path, crate::svg_export::to_svg(&project, bed)) {
            Ok(()) => self.info(i18n::tf("msg.wrote", &[("path", &path.display().to_string())])),
            Err(e) => self.error(i18n::tf("msg.write_failed", &[("error", &e.to_string())])),
        }
    }
}

fn window(below_menu: Rect) -> egui::Window<'static> {
    egui::Window::new(i18n::t("partgen.title"))
        .id(egui::Id::unique("part_generators"))
        .resizable(false)
        .default_width(460.0)
        .default_height(540.0)
        .constrain_to(below_menu)
        .vscroll(true)
}

fn kind_keys(kind: PartKind) -> (&'static str, &'static str) {
    match kind {
        PartKind::FingerBox => ("partgen.kind.box", "partgen.desc.box"),
        PartKind::KerfGauge => ("partgen.kind.gauge", "partgen.desc.gauge"),
        PartKind::QrBarcode => ("partgen.kind.code", "partgen.desc.code"),
        PartKind::SerialBatch => ("partgen.kind.serial", "partgen.desc.serial"),
    }
}

fn mm_input(value: &mut f64, range: RangeInclusive<f64>) -> egui::DragValue<'_> {
    egui::DragValue::new(value).range(range).speed(0.1).max_decimals(3).suffix(format!(" {}", i18n::t("partgen.unit_mm")))
}

fn field(ui: &mut egui::Ui, label: &str, widget: impl egui::Widget) {
    let label = ui.label(i18n::t(label));
    ui.add(widget).labelled_by(label.id);
    ui.end_row();
}

fn mm(ui: &mut egui::Ui, label: &str, value: &mut f64, range: RangeInclusive<f64>) {
    field(ui, label, mm_input(value, range));
}

fn check(ui: &mut egui::Ui, label: &str, value: &mut bool) {
    field(ui, label, egui::Checkbox::new(value, ""));
}

fn fields(ui: &mut egui::Ui, state: &mut PartGenState) {
    match state.params.kind {
        PartKind::FingerBox => {
            let p = &mut state.params.finger_box;
            mm(ui, "partgen.width", &mut p.width, 1.0..=5000.0);
            mm(ui, "partgen.depth", &mut p.depth, 1.0..=5000.0);
            mm(ui, "partgen.height", &mut p.height, 1.0..=5000.0);
            mm(ui, "partgen.thickness", &mut p.thickness, 0.1..=100.0);
            mm(ui, "partgen.finger_width", &mut p.finger_width, 0.1..=1000.0);
            mm(ui, "partgen.kerf", &mut p.kerf, 0.0..=10.0);
            mm(ui, "partgen.panel_gap", &mut p.panel_gap, 0.1..=500.0);
            check(ui, "partgen.open_top", &mut p.open_top);
            check(ui, "testgen.labels", &mut p.include_labels);
        }
        PartKind::KerfGauge => {
            let p = &mut state.params.kerf_gauge;
            mm(ui, "partgen.thickness", &mut p.thickness, 0.1..=100.0);
            mm(ui, "partgen.kerf_min", &mut p.kerf_min, 0.0..=10.0);
            mm(ui, "partgen.kerf_max", &mut p.kerf_max, 0.0..=10.0);
            field(ui, "partgen.steps", egui::DragValue::new(&mut p.steps).range(2..=15));
            mm(ui, "partgen.slot_depth", &mut p.slot_depth, 0.1..=500.0);
            mm(ui, "partgen.tab_width", &mut p.tab_width, 0.1..=500.0);
            check(ui, "testgen.labels", &mut p.include_labels);
        }
        PartKind::QrBarcode => {
            let p = &mut state.params.code;
            ui.label(i18n::t("partgen.code_format"));
            ui.horizontal_wrapped(|ui| {
                for (kind, label) in [(CodeKind::Qr, "QR"), (CodeKind::Code128, "Code 128")] {
                    if ui.selectable_label(p.kind == kind, label).clicked() && p.kind != kind {
                        std::mem::swap(p, &mut state.alternate_code);
                    }
                }
            });
            ui.end_row();
            field(ui, "partgen.code_text", egui::TextEdit::singleline(&mut p.text).desired_width(204.0));
            mm(ui, "partgen.width", &mut p.size_mm, 1.0..=2000.0);
            if p.kind == CodeKind::Code128 {
                mm(ui, "partgen.bar_height", &mut p.bar_height_mm, 1.0..=1000.0);
            }
            check(ui, "partgen.include_text", &mut p.include_text);
            check(ui, "testgen.cut_border", &mut p.cut_border);
        }
        PartKind::SerialBatch => {
            let p = &mut state.params.serial_batch;
            field(ui, "partgen.prefix", egui::TextEdit::singleline(&mut p.prefix).desired_width(164.0));
            field(ui, "partgen.suffix", egui::TextEdit::singleline(&mut p.suffix).desired_width(164.0));
            field(ui, "partgen.start_number", egui::DragValue::new(&mut p.start).range(0..=u32::MAX));
            field(ui, "arrange.count", egui::DragValue::new(&mut p.count).range(1..=200));
            field(ui, "partgen.pad_width", egui::DragValue::new(&mut p.pad_width).range(0..=64));
            field(ui, "arrange.columns", egui::DragValue::new(&mut p.cols).range(1..=200));
            mm(ui, "partgen.width", &mut p.tag_width, 1.0..=2000.0);
            mm(ui, "partgen.height", &mut p.tag_height, 1.0..=2000.0);
            mm(ui, "arrange.gap", &mut p.gap, 0.0..=500.0);
            check(ui, "partgen.cut_tags", &mut p.cut_tags);
            if p.cut_tags {
                mm(ui, "partgen.corner_radius", &mut p.corner_radius, 0.0..=1000.0);
                mm(ui, "partgen.hole_diameter", &mut p.hole_diameter, 0.0..=1000.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::platform_ui::tests::{attach_owned_platform_model, has_platform_model};
    use crate::app::tests::headless_app;

    #[test]
    fn partgen_opens_below_top_panel() {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 320.0))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let menu = egui::Panel::top("menu").show(ui, |ui| ui.set_min_height(64.0));
                let below_menu = ui.available_rect_before_wrap();
                let partgen = window(below_menu).show(ui.ctx(), |ui| ui.add_space(400.0)).unwrap();
                assert!(partgen.response.rect.top() >= menu.response.rect.bottom());
                assert!(partgen.response.rect.bottom() <= below_menu.bottom());
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn partgen_add_selects_new_objects_and_records_undo() {
        let mut app = headless_app();
        app.partgen.params.kind = PartKind::KerfGauge;
        app.add_part_to_design();

        assert!(!app.project.objects.is_empty());
        assert!(app.project.objects.iter().all(|o| app.sel.contains(&o.id)));
        assert!(app.show_preview);
        assert!(matches!(app.job_gen.as_ref().map(|job| &job.purpose), Some(JobPurpose::PartEstimate)));
        assert!(app.is_dirty());
        assert_eq!(app.undo.len(), 1);
        assert!(app.undo[0].0.objects.is_empty());
    }

    #[test]
    fn partgen_replacement_detaches_the_online_model_but_adding_does_not() {
        for replace in [false, true] {
            let mut app = headless_app();
            attach_owned_platform_model(&mut app);
            app.partgen.replace = replace;
            app.partgen.params.kind = PartKind::KerfGauge;
            app.add_part_to_design();

            assert!(!app.project.objects.is_empty());
            assert_eq!(has_platform_model(&app), !replace);
        }
    }

    #[test]
    fn partgen_svg_export_uses_auto_place_for_an_out_of_bed_origin() {
        let mut app = headless_app();
        let bed = app.bed();
        app.partgen.params = PartParams::defaults(PartKind::KerfGauge);
        app.partgen.params.set_origin(rigelcut::geom::P::new(bed.0, 0.0));
        app.partgen.auto_place = false;
        assert!(app.part_svg_project(bed).is_err());

        app.partgen.auto_place = true;
        let project = app.part_svg_project(bed).unwrap();
        let bbox = project.bbox_of(project.objects.iter().map(|o| &o.id));
        assert!(!bbox.is_empty());
        assert!((bbox.max.x - (bed.0 - 2.5)).abs() < 1e-9);
        assert!(app.project.objects.is_empty());
    }

    #[test]
    fn partgen_invalid_replacement_preserves_open_project() {
        let mut app = headless_app();
        let bed = app.bed();
        let p = PartParams::defaults(PartKind::KerfGauge);
        partgen::generate(&mut app.project, &p, bed, 0.05).unwrap();
        let before = serde_json::to_vec(&app.project).unwrap();
        let path = std::path::PathBuf::from("saved.rcut");
        app.project_path = Some(path.clone());
        app.mark_clean();

        app.partgen.replace = true;
        app.partgen.params.kind = PartKind::QrBarcode;
        app.partgen.params.code.text.clear();
        app.add_part_to_design();

        assert_eq!(serde_json::to_vec(&app.project).unwrap(), before);
        assert_eq!(app.project_path.as_ref(), Some(&path));
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());
        assert!(app.message.as_ref().is_some_and(|(_, is_error, _)| *is_error));
    }
}
