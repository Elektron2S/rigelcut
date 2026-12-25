//! "Fill empty space with SVG…": dialog state and egui code. The solver lives in
//! `crate::nest` and runs on a worker thread.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use eframe::egui::{self, RichText};

use super::App;
use crate::nest::{self, FillPlan, NestOptions, NestResult};

/// Rotation choices offered in the dialog: (step in degrees, label).
const ROTATIONS: [(f64, &str); 6] = [
    (0.0, "0° only"),
    (180.0, "0° / 180°"),
    (90.0, "Every 90°"),
    (45.0, "Every 45°"),
    (30.0, "Every 30°"),
    (15.0, "Every 15°"),
];

struct Running {
    rx: Receiver<NestResult>,
    plan: FillPlan,
    rev: u64,
    started: Instant,
    name: String,
}

pub(super) struct FillState {
    show: bool,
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
            self.error("Fill: the selection has no closed outline to fill");
            return;
        }
        let plan = match nest::prepare_fill(&self.project, &path, self.settings.curve_tolerance, area, &skip, f.use_holes, opts) {
            Ok(p) => p,
            Err(e) => {
                self.error(format!("Fill: could not use {}: {e:#}", path.display()));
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
            self.error("Fill: could not start the worker thread");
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
                self.error("Fill failed");
            }
            return;
        };
        let run = self.fill.running.take().unwrap();
        let secs = run.started.elapsed().as_secs_f64();
        if self.rev != run.rev {
            self.error("Fill: the design changed while it was running – nothing was added, run Fill again");
            return;
        }
        let n = r.placements.len();
        let mut msg = if n == 0 {
            let msg = format!("No room for a copy of {} (gap {} mm)", run.name, self.fill.gap);
            self.fill.last = Some(msg.clone());
            msg
        } else {
            self.checkpoint();
            let ids = nest::commit_fill(&mut self.project, &run.plan, &r.placements);
            self.sel = ids.into_iter().collect();
            let rotated = r.angles.iter().filter(|a| **a != 0.0).count();
            self.fill.last = Some(format!("Placed {n} copies ({rotated} rotated)"));
            format!("Placed {n} copies of {} ({rotated} rotated) in {secs:.1} s – Ctrl+Z to undo", run.name)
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

    pub(super) fn fill_window(&mut self, ctx: &egui::Context) {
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
        egui::Window::new(crate::i18n::t("dialog.fill_svg")).id(egui::Id::unique("fill_empty_space")).open(&mut open).resizable(false).default_width(320.0).show(ctx, |ui| {
            ui.label("Adds as many moved / rotated copies of one SVG as fit around the current design.");
            ui.separator();
            let f = &mut self.fill;
            egui::Grid::new("fill_grid").num_columns(2).show(ui, |ui| {
                ui.label("Artwork");
                ui.horizontal(|ui| {
                    let name = f.filler.as_ref().and_then(|p| p.file_name()).map_or("(none)".into(), |n| n.to_string_lossy().into_owned());
                    ui.label(RichText::new(name).strong());
                    if ui.button("Browse…").clicked() {
                        browse = true;
                    }
                });
                ui.end_row();
                ui.label("Gap");
                ui.add(egui::DragValue::new(&mut f.gap).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"))
                    .on_hover_text("Minimum empty space between a copy and any other art (and between copies)");
                ui.end_row();
                ui.label("Edge margin");
                ui.add(egui::DragValue::new(&mut f.margin).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"))
                    .on_hover_text("Keep copies this far inside the bed (or the selected outline)");
                ui.end_row();
                ui.label("Rotations");
                egui::ComboBox::from_id_salt("fill_rot")
                    .selected_text(ROTATIONS.iter().find(|r| r.0 == f.rot_step).map_or("Custom", |r| r.1))
                    .show_ui(ui, |ui| {
                        for (s, l) in ROTATIONS {
                            ui.selectable_value(&mut f.rot_step, s, l);
                        }
                    })
                    .response
                    .on_hover_text("Angles each copy may be turned to; finer steps pack odd shapes better");
                ui.end_row();
                ui.label("Max copies");
                ui.add(egui::DragValue::new(&mut f.max_copies).range(0..=nest::MAX_COPIES))
                    .on_hover_text("0 = as many as fit");
                ui.end_row();
            });
            ui.checkbox(&mut f.use_holes, "Use holes inside cut-out parts")
                .on_hover_text("Free space inside a closed cut (Line layer) outline that sits inside another one, like a window in a part, can take copies");
            ui.add_enabled(has_outline, egui::Checkbox::new(&mut f.inside_selection, "Only inside the selected outline"))
                .on_hover_text("Use the selected closed shape as the material edge instead of the whole bed (it is not treated as art)");
            ui.separator();
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                    ui.label("Placing copies…");
                } else if ui.add_enabled(f.filler.is_some(), egui::Button::new(RichText::new("Fill").strong())).clicked() {
                    start = true;
                }
                if let Some(l) = &f.last {
                    ui.label(l);
                }
            });
            ui.weak("Copies keep the SVG's colours (layers). Uses the true outlines; gaps may come out a fraction of a millimetre larger than set.");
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
