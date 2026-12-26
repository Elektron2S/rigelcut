//! Bed auto-nesting dialog. The solver runs on a worker thread.

use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui::{self, RichText};

use super::App;
use crate::geom::BBox;
use crate::i18n;
use crate::nest::{self, AutoNestOptions, AutoNestResult};

const ROTATIONS: [(f64, &str); 6] = [
    (0.0, "fill.rot.0"),
    (180.0, "fill.rot.180"),
    (90.0, "fill.rot.90"),
    (45.0, "fill.rot.45"),
    (30.0, "fill.rot.30"),
    (15.0, "fill.rot.15"),
];

struct Running {
    rx: Receiver<std::thread::Result<AutoNestResult>>,
    rev: u64,
    bed: BBox,
}

pub(super) struct AutoNestState {
    show: bool,
    selected_only: bool,
    options: AutoNestOptions,
    rotation_choice: usize,
    running: Option<Running>,
    last: Option<AutoNestResult>,
}

impl Default for AutoNestState {
    fn default() -> Self {
        Self {
            show: false,
            selected_only: false,
            options: AutoNestOptions::default(),
            rotation_choice: 2,
            running: None,
            last: None,
        }
    }
}

fn summary(r: &AutoNestResult) -> String {
    let count = r.placements.len().to_string();
    let rotated = r.placements.iter().filter(|p| p.angle != 0.0).count().to_string();
    let saved = format!("{:.1}", r.area_saved_pct());
    i18n::tf("nest.summary", &[("count", &count), ("rotated", &rotated), ("saved", &saved)])
}

fn unplaced_warning(r: &AutoNestResult) -> Option<String> {
    (r.unplaced > 0).then(|| i18n::tf("nest.unplaced", &[("count", &r.unplaced.to_string())]))
}

impl App {
    pub(super) fn open_auto_nest(&mut self) {
        if !self.nest.show {
            self.nest.selected_only = !self.sel.is_empty();
        }
        self.nest.show = true;
    }

    fn start_auto_nest(&mut self, ctx: &egui::Context) {
        let ids: Vec<_> = if self.nest.selected_only {
            if self.sel.is_empty() {
                return;
            }
            self.sel.iter().copied().collect()
        } else {
            Vec::new()
        };
        let opts = AutoNestOptions {
            rotations: nest::rotation_steps(ROTATIONS[self.nest.rotation_choice].0),
            ..self.nest.options.clone()
        };
        let bed = self.bed_bbox();
        let input = nest::prepare_auto_nest(&self.project, &ids, &bed, opts);
        if input.items.is_empty() {
            return;
        }
        self.nest.last = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("nest-auto".into()).spawn(move || {
            let result = std::panic::catch_unwind(|| nest::auto_nest(&input));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.error(i18n::t("nest.err_failed"));
            return;
        }
        self.nest.running = Some(Running { rx, rev: self.rev, bed });
    }

    fn poll_auto_nest(&mut self) {
        let Some(run) = &self.nest.running else { return };
        let result = match run.rx.try_recv() {
            Ok(Ok(result)) => result,
            Err(TryRecvError::Empty) => return,
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                self.nest.running = None;
                self.error(i18n::t("nest.err_failed"));
                return;
            }
        };
        let run = self.nest.running.take().unwrap();
        if self.rev != run.rev || self.bed_bbox() != run.bed {
            self.error(i18n::t("nest.err_changed"));
            return;
        }
        if !result.placements.is_empty() {
            self.checkpoint();
            let ids = nest::commit_auto_nest(&mut self.project, &result.placements);
            self.sel = ids.into_iter().collect();
        }
        let mut status = summary(&result);
        if let Some(warning) = unplaced_warning(&result) {
            status.push_str(" — ");
            status.push_str(&warning);
        }
        self.info(status);
        self.nest.last = Some(result);
    }

    pub(super) fn auto_nest_window(&mut self, ctx: &egui::Context, below_menu: egui::Rect) {
        self.poll_auto_nest();
        if !self.nest.show {
            return;
        }
        let mut open = true;
        let mut start = false;
        let selected_count = self.sel.len();
        let has_output = self.project.objects.iter().any(|o| self.project.layer(o.layer).is_some_and(|l| l.output));
        let f = &mut self.nest;
        let busy = f.running.is_some();
        if !busy && selected_count == 0 {
            f.selected_only = false;
        }
        egui::Window::new(i18n::t("nest.title"))
            .id(egui::Id::unique("auto_nest"))
            .open(&mut open)
            .resizable(false)
            .default_width(330.0)
            .constrain_to(below_menu)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.label(i18n::t("nest.desc"));
                ui.separator();
                ui.add_enabled_ui(!busy, |ui| {
                    let selected = i18n::tf("nest.selected", &[("count", &selected_count.to_string())]);
                    ui.add_enabled_ui(selected_count > 0, |ui| {
                        ui.radio_value(&mut f.selected_only, true, selected);
                    });
                    ui.radio_value(&mut f.selected_only, false, i18n::t("nest.all"));
                    ui.separator();
                    egui::Grid::new("auto_nest_grid").num_columns(2).show(ui, |ui| {
                        ui.label(i18n::t("nest.gap"));
                        ui.add(egui::DragValue::new(&mut f.options.gap).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"));
                        ui.end_row();
                        ui.label(i18n::t("nest.margin"));
                        ui.add(egui::DragValue::new(&mut f.options.margin).speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" mm"));
                        ui.end_row();
                        ui.label(i18n::t("nest.kerf"));
                        ui.add(egui::DragValue::new(&mut f.options.kerf).speed(0.05).range(0.0..=10.0).max_decimals(2).suffix(" mm"))
                            .on_hover_text(i18n::t("nest.kerf_tip"));
                        ui.end_row();
                        ui.label(i18n::t("fill.rotations"));
                        egui::ComboBox::from_id_salt("nest_rot")
                            .selected_text(i18n::t(ROTATIONS[f.rotation_choice].1))
                            .show_ui(ui, |ui| {
                                for (index, (_, key)) in ROTATIONS.iter().enumerate() {
                                    ui.selectable_value(&mut f.rotation_choice, index, i18n::t(key));
                                }
                            });
                        ui.end_row();
                    });
                    ui.checkbox(&mut f.options.use_layer_kerf, i18n::t("nest.layer_kerf"));
                });
                ui.separator();
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(i18n::t("nest.working"));
                    });
                } else {
                    let can_start = if f.selected_only { selected_count > 0 } else { has_output };
                    start = ui.add_enabled(can_start, egui::Button::new(RichText::new(i18n::t("nest.title")).strong())).clicked();
                    if !can_start {
                        ui.weak(i18n::t("nest.empty"));
                    }
                }
                if let Some(last) = &f.last {
                    ui.label(summary(last));
                    if let Some(warning) = unplaced_warning(last) {
                        ui.colored_label(ui.visuals().warn_fg_color, warning);
                    }
                }
            });
        self.nest.show = open;
        if start {
            self.start_auto_nest(ctx);
        }
    }
}
