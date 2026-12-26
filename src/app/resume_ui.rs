//! "Resume job…" offer and dialog (pure logic lives in `crate::resume`).
//!
//! ```text
//!  start_job ──► Source (what is streaming)
//!                   │ JobFinished{ok:false} (Stop / error / ALARM / disconnect)
//!                   ▼
//!               Offer (program, last acked line, stop position) ──► "↻ Resume job…" button
//!                   │ click
//!                   ▼
//!               Dialog: layer X | line N ──► build() + estimate ──► ▶ Resume ──► StartJob
//!                                                                      └► Source{resumed}
//! ```

use std::sync::Arc;

use eframe::egui::{self, RichText};

use super::{App, ACCEL, MAX_RATE};
use crate::device::DevCmd;
use crate::gcode;
use crate::geom::P;
use crate::i18n;
use crate::icons::{Icon, IconButton};
use crate::uiutil::{self, Tone};
use crate::machine_state::JobRun;
use crate::resume::{Program, ResumeProgram};

/// The job currently streaming.
struct Source {
    /// G-code as sent (empty for SD jobs); parsed lazily into `Program` only if interrupted.
    run: String,
    sd: bool,
    /// When `run` is itself a resume program: the original and how lines map back.
    orig: Option<(Arc<Program>, usize, usize)>,
}

struct Offer {
    program: Arc<Program>,
    sd: bool,
    /// Last acknowledged line of the original program.
    last: Option<usize>,
    stop_pos: Option<P>,
    /// Lower bound for the suggestion (start of a previous resume).
    floor: usize,
    reason: String,
}

struct Dialog {
    by_layer: bool,
    layer: usize,
    /// 1-based, as shown.
    line: usize,
    suggested: usize,
    /// (requested 0-based line, build result, G-code stats)
    built: Option<(usize, Result<ResumeProgram, String>, gcode::Stats)>,
}

#[derive(Default)]
pub(super) struct ResumeUi {
    source: Option<Source>,
    offer: Option<Offer>,
    dialog: Option<Dialog>,
}

impl ResumeUi {
    /// A job (not a frame) was sent to the controller.
    pub(super) fn started(&mut self, gcode: &str, sd: bool) {
        self.source = Some(Source { run: if sd { String::new() } else { gcode.to_string() }, sd, orig: None });
        self.offer = None;
        self.dialog = None;
    }

    /// A job ended. `acked` = lines the controller acknowledged; `pos` = last known head position.
    pub(super) fn finished(&mut self, name: &str, ok: bool, acked: usize, msg: &str, pos: Option<P>) {
        if name != "Job" && name != "SD job" {
            return;
        }
        let Some(src) = self.source.take() else { return };
        if ok {
            self.offer = None;
            return;
        }
        // After an alarm (e.g. a limit switch) the reported position may be wrong.
        let stop_pos = if msg.starts_with("ALARM") { None } else { pos };
        let offer = match src.orig {
            _ if src.sd => Offer { program: Arc::new(Program::new("")), sd: true, last: None, stop_pos: None, floor: 0, reason: msg.into() },
            Some((program, from, preamble)) => {
                let run = Program::new(&src.run);
                let last = run.last_acked_line(acked).filter(|&l| l >= preamble).map(|l| from + l - preamble);
                Offer { program, sd: false, last, stop_pos, floor: from, reason: msg.into() }
            }
            None => {
                let program = Program::new(&src.run);
                let last = program.last_acked_line(acked);
                Offer { program: Arc::new(program), sd: false, last, stop_pos, floor: 0, reason: msg.into() }
            }
        };
        self.offer = Some(offer);
    }

    pub(super) fn available(&self) -> bool {
        self.offer.is_some()
    }

    pub(super) fn open(&mut self) {
        let Some(o) = &self.offer else { return };
        let s = o.program.suggest(o.last, o.stop_pos).max(o.floor);
        let layer = o.program.layers().iter().rposition(|l| l.line <= s).unwrap_or(0);
        self.dialog = Some(Dialog { by_layer: false, layer, line: s + 1, suggested: s + 1, built: None });
    }
}

impl App {
    pub(super) fn resume_window(&mut self, ctx: &egui::Context) {
        let (Some(o), Some(d)) = (&self.resume.offer, &mut self.resume.dialog) else { return };
        let p = &o.program;
        let mut close = false;
        let mut go: Option<ResumeProgram> = None;
        let can_start = self.machine.is_connected() && !self.machine.is_busy();
        let alarm = self.machine.is_alarm();
        egui::Modal::new(egui::Id::unique("resume_job")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading(i18n::t("dialog.resume_job"));
            ui.label(i18n::tf("resume.ended_early", &[("reason", &i18n::core(&o.reason))]));
            if o.sd {
                ui.label(
                    i18n::t("resume.sd_explain"),
                );
                if ui.button(i18n::t("dialog.close")).clicked() {
                    close = true;
                }
                return;
            }
            match o.last {
                Some(l) => ui.label(i18n::tf("resume.last_ack", &[("line", &(l + 1).to_string()), ("total", &p.len().to_string())])),
                None => ui.label(i18n::t("resume.no_ack")),
            };
            ui.weak(i18n::t("resume.ack_note"));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.by_layer, false, i18n::t("resume.from_line"));
                ui.add_enabled(!d.by_layer, egui::DragValue::new(&mut d.line).range(1..=p.len().max(1)));
                if ui.add_enabled(!d.by_layer && d.line != d.suggested, IconButton::icon(Icon::RotateCcw, i18n::tf("resume.suggested", &[("line", &d.suggested.to_string())]))).on_hover_text(i18n::tf("resume.suggested", &[("line", &d.suggested.to_string())])).clicked() {
                    d.line = d.suggested;
                }
            });
            if !p.layers().is_empty() {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut d.by_layer, true, i18n::t("resume.from_layer"));
                    ui.add_enabled_ui(d.by_layer, |ui| {
                        egui::ComboBox::from_id_salt("resume_layer").selected_text(p.layers()[d.layer].label.clone()).show_ui(ui, |ui| {
                            for (i, l) in p.layers().iter().enumerate() {
                                ui.selectable_value(&mut d.layer, i, i18n::tf("resume.layer_line", &[("layer", &l.label), ("line", &(l.line + 1).to_string())]));
                            }
                        });
                    });
                });
            }
            let want = if d.by_layer { p.layers()[d.layer].line } else { d.line.saturating_sub(1) };
            if d.built.as_ref().is_none_or(|b| b.0 != want) {
                let r = p.build(want);
                let stats = r.as_ref().map(|r| gcode::interpret(&r.gcode, &self.settings, MAX_RATE, ACCEL).1).unwrap_or_default();
                d.built = Some((want, r, stats));
            }
            let (_, r, stats) = d.built.as_ref().unwrap();
            ui.separator();
            match r {
                Ok(rp) => {
                    let layer = p.layer_of(rp.from).map(|l| i18n::tf("resume.in_layer", &[("layer", &l.label)])).unwrap_or_default();
                    ui.label(i18n::tf("resume.resumes_at", &[("line", &(rp.from + 1).to_string()), ("layer", &layer)]));
                    if rp.from != want {
                        ui.weak(i18n::t("resume.row_note"));
                    }
                    ui.label(i18n::tf("resume.remaining", &[("time", &gcode::fmt_duration(stats.seconds)), ("lines", &stats.lines.to_string())]));
                    ui.weak(i18n::t("resume.m5_note"));
                }
                Err(e) => {
                    ui.label(RichText::new(format!("▲ {}", i18n::core(e))).color(uiutil::tone(ui.visuals(), Tone::Warning)));
                }
            }
            ui.label(
                RichText::new(i18n::t("resume.workpiece"))
                    .color(uiutil::tone(ui.visuals(), Tone::Warning)),
            );
            if alarm {
                ui.label(RichText::new(i18n::t("resume.alarm")).color(uiutil::tone(ui.visuals(), Tone::Warning)));
            }
            ui.label(RichText::new(i18n::t("resume.checks")).strong());
            let ok = r.is_ok() && can_start;
            let mut resume = false;
            ui.horizontal(|ui| {
                let b = ui.add_enabled(ok, uiutil::primary_button(i18n::t("resume.resume"), uiutil::GO_FILL));
                let b = if can_start { b } else { b.on_disabled_hover_text(i18n::t("resume.wait")) };
                resume = b.clicked();
                if ui.button(i18n::t("dialog.cancel")).clicked() {
                    close = true;
                }
            });
            if resume {
                go = d.built.take().and_then(|(_, r, _)| r.ok());
            }
        });
        if close {
            self.resume.dialog = None;
        }
        if let Some(rp) = go {
            self.resume.dialog = None;
            self.start_resume(rp);
        }
    }

    fn start_resume(&mut self, rp: ResumeProgram) {
        let Some(o) = self.resume.offer.take() else { return };
        let lines: Vec<String> = rp.gcode.lines().map(str::to_string).collect();
        let (segs, stats) = gcode::interpret(&rp.gcode, &self.settings, MAX_RATE, ACCEL);
        self.machine.begin_job(JobRun::new("Job", stats.lines, stats.seconds, Some(self.job_log_start(stats.seconds))));
        self.begin_live_preview(segs, stats, false);
        self.resume.source = Some(Source { orig: Some((o.program, rp.from, rp.preamble)), run: rp.gcode, sd: false });
        self.push_log(crate::device::LogKind::Info, i18n::tf("resume.resuming", &[("line", &(rp.from + 1).to_string())]));
        let _ = self.dev.send(DevCmd::StartJob { name: "job (resumed)".into(), lines });
    }
}
