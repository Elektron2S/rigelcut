//! "Fill empty space with SVG…": dialog state and egui code. The solver lives in
//! `crate::nest` and runs on a worker thread.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use eframe::egui::{self, Rect, RichText};

use super::App;
use crate::i18n;
use crate::nest::{self, FillPlan, NestOptions, NestResult};

/// Rotation choices offered in the dialog: (step in degrees, i18n key).
const ROTATIONS: [(f64, &str); 6] = [
    (0.0, "fill.rot.0"),
    (180.0, "fill.rot.180"),
    (90.0, "fill.rot.90"),
    (45.0, "fill.rot.45"),
    (30.0, "fill.rot.30"),
    (15.0, "fill.rot.15"),
];

struct Running {
    rx: Receiver<NestResult>,
    plan: FillPlan,
    rev: u64,
    started: Instant,
    name: String,
}

pub(super) struct FillState {
    pub(super) show: bool,
    filler: Option<PathBuf>,
    gap: f64,
    margin: f64,
    rot_step: f64,
    max_copies: usize,
    use_holes: bool,
    inside_selection: bool,
    running: Option<Running>,
    last: Option<String>,
}

impl Default for FillState {
    fn default() -> Self {
        FillState {
            show: false,
            filler: None,
            gap: 2.0,
            margin: 2.0,
            rot_step: 90.0,
            max_copies: 0,
            use_holes: true,
            inside_selection: false,
            running: None,
            last: None,
        }
    }
}

impl App {
    pub(super) fn open_fill(&mut self) {
        self.fill.show = true;
        if self.fill.filler.is_none() {
            self.pick_filler();
        }
    }

    fn pick_filler(&mut self) {
        if let Some(p) = self.pick_file(|d| d.add_filter("SVG", &["svg", "svgz"])) {
            self.fill.filler = Some(p);
            self.fill.last = None;
        }
    }

    /// Closed outlines of the selection, usable as the material boundary.
    fn selection_outline(&self) -> Vec<Vec<crate::geom::P>> {
        let ids: Vec<u64> = self.sel.iter().copied().collect();
        nest::outline_loops(&self.project, &ids)
    }

    fn start_fill(&mut self, ctx: &egui::Context) {
        let Some(path) = self.fill.filler.clone() else { return };
        let f = &self.fill;
        let opts = NestOptions { gap: f.gap, margin: f.margin, rotations: nest::rotation_steps(f.rot_step), max_copies: f.max_copies, resolution: None };
        let (area, skip) = if f.inside_selection {
            (self.selection_outline(), self.sel.iter().copied().collect::<Vec<_>>())
        } else {
            (nest::rect_area(&self.bed_bbox()), Vec::new())
        };
        if area.is_empty() {
            self.error(i18n::t("fill.err_no_outline"));
            return;
        }
        let plan = match nest::prepare_fill(&self.project, &path, self.settings.curve_tolerance, area, &skip, f.use_holes, opts) {
            Ok(p) => p,
            Err(e) => {
                self.error(i18n::tf("fill.load_failed", &[("path", &path.display().to_string()), ("error", &i18n::core(&format!("{e:#}")))]));
                return;
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let input = plan.input.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("nest-fill".into()).spawn(move || {
            let r = std::panic::catch_unwind(|| nest::nest(&input)).unwrap_or_default();
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.error(i18n::t("fill.thread_failed"));
            return;
        }
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        self.fill.last = plan.import_notice.clone();
        self.fill.running = Some(Running { rx, plan, rev: self.rev, started: Instant::now(), name });
    }

    fn poll_fill(&mut self) {
        let Some(run) = &self.fill.running else { return };
        let Ok(r) = run.rx.try_recv() else {
            if matches!(run.rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)) {
                self.fill.running = None;
                self.error(i18n::t("fill.err_failed"));
            }
            return;
        };
        let run = self.fill.running.take().unwrap();
        let secs = run.started.elapsed().as_secs_f64();
        if self.rev != run.rev {
            self.error(i18n::t("fill.err_changed"));
            return;
        }
        let n = r.placements.len();
        let mut msg = if n == 0 {
            let msg = i18n::tf("fill.no_room", &[("name", &run.name), ("gap", &self.fill.gap.to_string())]);
            self.fill.last = Some(msg.clone());
            msg
        } else {
            self.checkpoint();
            let ids = nest::commit_fill(&mut self.project, &run.plan, &r.placements);
            self.sel = ids.into_iter().collect();
            let rotated = r.angles.iter().filter(|a| **a != 0.0).count();
            let count_s = n.to_string();
            let rot_s = rotated.to_string();
            let secs_s = format!("{secs:.1}");
            self.fill.last = Some(i18n::tf("fill.placed_short", &[("count", &count_s), ("rotated", &rot_s)]));
            i18n::tf(
                "fill.placed_status",
                &[("count", &count_s), ("name", &run.name), ("rotated", &rot_s), ("secs", &secs_s)],
            )
        };
        if let Some(note) = &run.plan.import_notice {
            msg.push_str("; ");
            msg.push_str(note);
            if let Some(last) = &mut self.fill.last {
                last.push_str("; ");
                last.push_str(note);
            }
        }
        self.info(msg);
    }

    pub(super) fn fill_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        self.poll_fill();
        if !self.fill.show {
            return;
        }
        let has_outline = !self.sel.is_empty() && !self.selection_outline().is_empty();
        if !has_outline {
            self.fill.inside_selection = false;
        }
        let mut open = true;
        let mut start = false;
        let mut browse = false;
        let busy = self.fill.running.is_some();
        egui::Window::new(i18n::t("dialog.fill_svg")).id(egui::Id::unique("fill_empty_space")).open(&mut open).resizable(false).default_width(320.0).constrain_to(below_menu).vscroll(true).show(ctx, |ui| {
            ui.label(i18n::t("fill.desc"));
            ui.separator();
            let f = &mut self.fill;
            egui::Grid::new("fill_grid").num_columns(2).show(ui, |ui| {
                ui.label(i18n::t("fill.artwork"));
                ui.horizontal(|ui| {
                    let name = f.filler.as_ref().and_then(|p| p.file_name()).map_or_else(|| i18n::t("fill.none"), |n| n.to_string_lossy().into_owned());
                    ui.label(RichText::new(name).strong());
                    if ui.button(i18n::t("fill.browse")).clicked() {
                        browse = true;
                    }
                });
                ui.end_row();
                ui.label(i18n::t("fill.gap"));
                ui.add(egui::DragValue::new(&mut f.gap).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"))
                    .on_hover_text(i18n::t("fill.gap_tip"));
                ui.end_row();
                ui.label(i18n::t("fill.margin"));
                ui.add(egui::DragValue::new(&mut f.margin).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"))
                    .on_hover_text(i18n::t("fill.margin_tip"));
                ui.end_row();
                ui.label(i18n::t("fill.rotations"));
                let sel_rot = ROTATIONS.iter().find(|r| r.0 == f.rot_step).map_or_else(|| i18n::t("fill.rot.custom"), |r| i18n::t(r.1));
                egui::ComboBox::from_id_salt("fill_rot")
                    .selected_text(sel_rot)
                    .show_ui(ui, |ui| {
                        for (s, key) in ROTATIONS {
                            ui.selectable_value(&mut f.rot_step, s, i18n::t(key));
                        }
                    })
                    .response
                    .on_hover_text(i18n::t("fill.rotations_tip"));
                ui.end_row();
                ui.label(i18n::t("fill.max_copies"));
                ui.add(egui::DragValue::new(&mut f.max_copies).range(0..=nest::MAX_COPIES))
                    .on_hover_text(i18n::t("fill.max_copies_tip"));
                ui.end_row();
            });
            ui.checkbox(&mut f.use_holes, i18n::t("fill.use_holes"))
                .on_hover_text(i18n::t("fill.use_holes_tip"));
            ui.add_enabled(has_outline, egui::Checkbox::new(&mut f.inside_selection, i18n::t("fill.inside_selection")))
                .on_hover_text(i18n::t("fill.inside_selection_tip"));
            ui.separator();
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                    ui.label(i18n::t("fill.placing"));
                } else if ui.add_enabled(f.filler.is_some(), egui::Button::new(RichText::new(i18n::t("fill.action")).strong())).clicked() {
                    start = true;
                }
                if let Some(l) = &f.last {
                    ui.label(l);
                }
            });
            ui.weak(i18n::t("fill.footnote"));
        });
        if browse {
            self.pick_filler();
        }
        if start {
            self.start_fill(ctx);
        }
        if !open {
            self.fill.show = false;
        }
    }
}
