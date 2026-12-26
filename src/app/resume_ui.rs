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

use std::{io, path::PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, RichText};

use super::{App, ACCEL, MAX_RATE};
use crate::device::{DevCmd, LogKind, Status};
use crate::gcode;
use crate::geom::P;
use crate::i18n;
use crate::icons::{Icon, IconButton};
use crate::uiutil::{self, Tone};
use crate::machine_state::JobRun;
use crate::resume::{JobCheckpoint, Program, ResumeProgram};

/// The job currently streaming.
struct Source {
    checkpoint: JobCheckpoint,
    gcode_saved: bool,
    program: Box<Program>,
    resumed: Option<(Program, ResumeProgram)>,
    last_saved: Option<(Instant, usize)>,
    dirty: bool,
}

enum Offer {
    Stream { program: Box<Program>, checkpoint: JobCheckpoint },
    Sd(String),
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
    pub(super) checkpoint_path: Option<PathBuf>,
    pending_reconnect_resume: bool,
    checkpoint_warned: bool,
    checkpoint_warning: Option<String>,
}

impl ResumeUi {
    /// A job (not a frame) was sent to the controller.
    pub(super) fn started(&mut self, gcode: &str, sd: bool, port: &str, status: Option<&Status>) {
        self.offer = None;
        self.dialog = None;
        self.pending_reconnect_resume = false;
        if sd {
            self.source = None;
            self.clear_finished_checkpoint();
        } else {
            self.start_stream(gcode.into(), Box::new(Program::new(gcode)), None, port, status);
        }
    }

    fn start_stream(&mut self, gcode: String, program: Box<Program>, resumed: Option<ResumeProgram>, port: &str, status: Option<&Status>) {
        self.checkpoint_warned = false;
        self.checkpoint_warning = None;
        let floor = resumed.as_ref().map_or(0, |run| run.from);
        self.source = Some(Source {
            checkpoint: JobCheckpoint {
                version: JobCheckpoint::VERSION,
                gcode,
                last_acked_line: None,
                acked_count: 0,
                floor,
                wpos: None,
                mpos: None,
                port: port.into(),
                reason: None,
                updated_at_secs: 0,
            },
            gcode_saved: false,
            program,
            resumed: resumed.map(|run| (Program::new(&run.gcode), run)),
            last_saved: None,
            dirty: true,
        });
        self.checkpoint_progress(None, status, true);
    }

    pub(super) fn checkpoint_progress(&mut self, acked: Option<usize>, status: Option<&Status>, force: bool) {
        let Some(src) = &mut self.source else { return };
        let cp = &mut src.checkpoint;
        if let Some(acked) = acked
            && acked > cp.acked_count
        {
            cp.acked_count = acked;
            cp.last_acked_line = match &src.resumed {
                Some((program, run)) => run.last_original_acked_line(program, acked),
                None => src.program.last_acked_line(acked),
            };
            src.dirty = true;
        }
        if let Some(status) = status {
            if status.checkpoint_wpos.is_some() && cp.wpos != status.checkpoint_wpos {
                cp.wpos = status.checkpoint_wpos;
                src.dirty = true;
            }
            if status.checkpoint_mpos.is_some() && cp.mpos != status.checkpoint_mpos {
                cp.mpos = status.checkpoint_mpos;
                src.dirty = true;
            }
        }
        if force || src.last_saved.is_none_or(|(last, done)| {
            last.elapsed() >= Duration::from_millis(500) || cp.acked_count - done >= 25
        }) {
            self.flush_checkpoint();
        }
    }

    fn flush_checkpoint(&mut self) {
        let (Some(src), Some(path)) = (&mut self.source, &self.checkpoint_path) else { return };
        if !src.dirty {
            return;
        }
        let cp = &mut src.checkpoint;
        cp.updated_at_secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let save = (|| {
            if !src.gcode_saved {
                cp.save_gcode_to(path)?;
                src.gcode_saved = true;
            }
            cp.save_to(path)
        })();
        match save {
            Ok(()) => src.dirty = false,
            Err(err) if !self.checkpoint_warned => {
                self.checkpoint_warned = true;
                self.checkpoint_warning = Some(format!("{}: {err}", path.display()));
            }
            Err(_) => {}
        }
        src.last_saved = Some((Instant::now(), cp.acked_count));
    }

    pub(super) fn load_checkpoint(&mut self) {
        let Some(path) = &self.checkpoint_path else { return };
        match JobCheckpoint::load_from(path) {
            Ok(Some(checkpoint)) => {
                self.offer = Some(Offer::Stream { program: Box::new(Program::new(&checkpoint.gcode)), checkpoint });
                self.pending_reconnect_resume = true;
                self.open();
            }
            Ok(None) => {}
            Err(err) => eprintln!("{}: {err}", path.display()),
        }
    }

    fn clear_checkpoint(&self) -> io::Result<()> {
        self.checkpoint_path.as_deref().map_or(Ok(()), JobCheckpoint::clear_at)
    }

    fn clear_finished_checkpoint(&self) {
        if let Err(err) = self.clear_checkpoint() {
            eprintln!("Could not clear resume checkpoint: {err}");
        }
    }

    fn discard(&mut self) -> io::Result<()> {
        self.clear_checkpoint()?;
        self.offer = None;
        self.dialog = None;
        self.pending_reconnect_resume = false;
        Ok(())
    }

    pub(super) fn finished(&mut self, name: &str, ok: bool, acked: usize, msg: &str) {
        if name != "Job" && name != "SD job" {
            return;
        }
        if ok {
            self.source = None;
            self.offer = None;
            self.pending_reconnect_resume = false;
            self.clear_finished_checkpoint();
            return;
        }
        if name == "SD job" {
            self.offer = Some(Offer::Sd(msg.into()));
            return;
        }
        let Some(src) = &mut self.source else { return };
        src.checkpoint.reason = Some(msg.into());
        if msg.starts_with("ALARM") {
            src.checkpoint.wpos = None;
            src.checkpoint.mpos = None;
        }
        src.dirty = true;
        self.checkpoint_progress(Some(acked), None, true);
        let src = self.source.take().unwrap();
        self.offer = Some(Offer::Stream { program: src.program, checkpoint: src.checkpoint });
        self.pending_reconnect_resume = matches!(msg, "connection lost" | "Disconnected" | "connection worker crashed");
    }

    pub(super) fn on_connected(&mut self) {
        if std::mem::take(&mut self.pending_reconnect_resume) && self.dialog.is_none() {
            self.open();
        }
    }

    pub(super) fn available(&self) -> bool {
        self.offer.is_some()
    }

    pub(super) fn open(&mut self) {
        let Some(o) = &self.offer else { return };
        let (s, layer) = match o {
            Offer::Stream { program, checkpoint } => {
                let pos = checkpoint.wpos.map(|[x, y]| P::new(x, y));
                let s = program.suggest(checkpoint.last_acked_line, pos).max(checkpoint.floor);
                let layer = program.layers().iter().rposition(|l| l.line <= s).unwrap_or(0);
                (s, layer)
            }
            Offer::Sd(_) => (0, 0),
        };
        self.dialog = Some(Dialog { by_layer: false, layer, line: s + 1, suggested: s + 1, built: None });
    }
}

impl App {
    pub(super) fn log_checkpoint_warning(&mut self) {
        if let Some(error) = self.resume.checkpoint_warning.take() {
            self.push_log(LogKind::Error, i18n::tf("resume.checkpoint_save_failed", &[("error", &error)]));
        }
    }

    pub(super) fn resume_window(&mut self, ctx: &egui::Context) {
        let (Some(o), Some(d)) = (&self.resume.offer, &mut self.resume.dialog) else { return };
        let mut close = false;
        let mut discard = false;
        let mut go: Option<ResumeProgram> = None;
        let can_start = self.machine.can_start_job();
        let alarm = self.machine.is_alarm();
        egui::Modal::new(egui::Id::unique("resume_job")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading(i18n::t("dialog.resume_job"));
            let Offer::Stream { program: p, checkpoint } = o else {
                if let Offer::Sd(reason) = o {
                    ui.label(i18n::tf("resume.ended_early", &[("reason", &i18n::core(reason))]));
                }
                ui.label(
                    i18n::t("resume.sd_explain"),
                );
                if ui.button(i18n::t("dialog.close")).clicked() {
                    close = true;
                }
                return;
            };
            if let Some(reason) = &checkpoint.reason {
                ui.label(i18n::tf("resume.ended_early", &[("reason", &i18n::core(reason))]));
            } else {
                ui.label(i18n::t("resume.crash_recovery"));
            }
            if let Some([x, y]) = checkpoint.wpos {
                ui.label(i18n::tf("resume.checkpoint_work_position", &[("x", &format!("{x:.3}")), ("y", &format!("{y:.3}"))]));
            } else if let Some([x, y, _]) = checkpoint.mpos {
                ui.label(i18n::tf("resume.checkpoint_machine_position", &[("x", &format!("{x:.3}")), ("y", &format!("{y:.3}"))]));
            }
            match checkpoint.last_acked_line {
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
                discard = ui.button(i18n::t("resume.discard")).clicked();
            });
            if resume {
                go = d.built.take().and_then(|(_, r, _)| r.ok());
            }
        });
        if discard {
            if let Err(err) = self.resume.discard() {
                self.error(i18n::tf("resume.discard_failed", &[("error", &err.to_string())]));
            }
        } else if close {
            self.resume.dialog = None;
        }
        if let Some(rp) = go {
            self.resume.dialog = None;
            self.start_resume(rp);
        }
    }

    fn start_resume(&mut self, rp: ResumeProgram) {
        let Some(Offer::Stream { program, checkpoint }) = self.resume.offer.take() else { return };
        let lines: Vec<String> = rp.gcode.lines().map(str::to_string).collect();
        let (segs, stats) = gcode::interpret(&rp.gcode, &self.settings, MAX_RATE, ACCEL);
        let from = rp.from;
        self.machine.begin_job(JobRun::new("Job", stats.lines, stats.seconds, Some(self.job_log_start(stats.seconds, false))));
        self.begin_live_preview(segs, stats, false);
        self.resume.pending_reconnect_resume = false;
        self.resume.start_stream(checkpoint.gcode, program, Some(rp), self.machine.conn_port(), self.machine.status());
        self.log_checkpoint_warning();
        self.push_log(LogKind::Info, i18n::tf("resume.resuming", &[("line", &(from + 1).to_string())]));
        let _ = self.dev.send(DevCmd::StartJob { name: "job (resumed)".into(), lines });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PendingStart;
    use crate::device::{DevEvent, parse_status};
    use crate::geom::BBox;
    use crate::model::Settings;
    use std::sync::mpsc::{self, Receiver, Sender};

    const GCODE: &str = "G21\nG90\nG0 X0 Y0\n; cutting\nG1 X1 Y1\nG1 X2 Y2\nG1 X3 Y3\nG1 X4 Y4\nG1 X5 Y5\n";

    fn app(name: &str) -> (App, Sender<DevEvent>, Receiver<DevCmd>, PathBuf) {
        let (dev, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let settings = Settings { probe_new_machines: false, sd_upload: false, ..Default::default() };
        let mut app = App::with_device(egui::Context::default(), settings, Default::default(), dev, rx);
        let path = std::env::temp_dir().join(format!("rigelcut-resume-{name}-{}", std::process::id())).join("resume_checkpoint.json");
        assert!(app.resume.checkpoint_path.is_none());
        app.resume.checkpoint_path = Some(path.clone());
        app.job_log_path = None;
        (app, events, commands, path)
    }

    fn connect(events: &Sender<DevEvent>, port: &str) {
        events.send(DevEvent::Connecting(port.into())).unwrap();
        events.send(DevEvent::Connected("test controller".into())).unwrap();
        events.send(DevEvent::Status(Status { state: "Idle".into(), ..Default::default() })).unwrap();
    }

    fn start(app: &mut App, commands: &Receiver<DevCmd>) {
        app.poll_device();
        app.start_job(PendingStart {
            rev: app.rev,
            placement: app.job_placement(BBox::empty()).unwrap(),
            stream_only: false,
            gcode: GCODE.into(),
            stats: gcode::Stats { lines: 8, ..Default::default() },
            segs: Vec::new(),
            warnings: Vec::new(),
            checklist: Vec::new(),
            ticks: Vec::new(),
        });
        assert!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })));
    }

    fn status(events: &Sender<DevEvent>, report: &str, acked: usize) {
        let mut status = Status { stream_acked: Some(acked), ..Default::default() };
        assert!(parse_status(report, &mut status));
        events.send(DevEvent::Status(status)).unwrap();
    }

    fn read(path: &std::path::Path) -> JobCheckpoint {
        JobCheckpoint::load_from(path).unwrap().unwrap()
    }

    #[test]
    fn streaming_progress_and_hold_checkpoint_and_success_clears_it() {
        let (mut app, events, commands, path) = app("success");
        connect(&events, "/dev/ttyUSB0");
        status(&events, "<Idle>", 7);
        start(&mut app, &commands);
        let initial = read(&path);
        assert_eq!(initial.port, "/dev/ttyUSB0");
        assert_eq!(initial.gcode, GCODE);
        assert_eq!(initial.last_acked_line, None);
        assert_eq!(initial.wpos, None);
        let gcode_path = path.with_extension("gcode");
        std::fs::File::options().write(true).open(&gcode_path).unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
        let original_mtime = std::fs::metadata(&gcode_path).unwrap().modified().unwrap();

        let src = app.resume.source.as_mut().unwrap();
        src.last_saved = Some((Instant::now() - Duration::from_millis(500), 0));
        events.send(DevEvent::Progress { done: 4, total: 8 }).unwrap();
        app.poll_device();
        let progress = read(&path);
        assert_eq!((progress.acked_count, progress.last_acked_line), (4, Some(4)));

        status(&events, "<Hold:0|MPos:5.5,7.25,0|WCO:3,4,0>", 5);
        app.poll_device();
        let held = read(&path);
        assert_eq!((held.acked_count, held.last_acked_line), (5, Some(5)));
        assert_eq!(held.wpos, Some([2.5, 3.25]));
        assert_eq!(held.mpos, Some([5.5, 7.25, 0.0]));
        assert_eq!(held.reason, None);
        assert_eq!(std::fs::metadata(&gcode_path).unwrap().modified().unwrap(), original_mtime);
        assert!(app.resume.dialog.is_none());

        events.send(DevEvent::JobFinished { ok: true, msg: "Job complete".into() }).unwrap();
        app.poll_device();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), None);
        assert!(!gcode_path.exists());
        assert!(!app.resume.available());
        assert!(!app.resume.pending_reconnect_resume);
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn fresh_app_recovers_crash_and_discard_prevents_later_recovery() {
        let (mut running, events, commands, path) = app("crash");
        connect(&events, "/dev/ttyUSB0");
        start(&mut running, &commands);
        status(&events, "<Hold:0|WPos:4.25,4.25,0|WCO:10,20,0>", 8);
        running.poll_device();
        drop(running);

        let (mut fresh, fresh_events, _, fresh_path) = app("crash");
        assert_eq!(fresh_path, path);
        fresh.resume.load_checkpoint();
        let Some(Offer::Stream { checkpoint, .. }) = &fresh.resume.offer else { panic!("expected recovered checkpoint") };
        assert_eq!(checkpoint.last_acked_line, Some(8));
        assert_eq!(checkpoint.wpos, Some([4.25, 4.25]));
        assert_eq!(checkpoint.mpos, Some([14.25, 24.25, 0.0]));
        assert_eq!(checkpoint.reason, None);
        assert_eq!(fresh.resume.dialog.as_ref().unwrap().line, 7);
        fresh.resume.dialog = None;
        connect(&fresh_events, "/dev/ttyUSB0");
        fresh.poll_device();
        assert_eq!(fresh.resume.dialog.as_ref().unwrap().line, 7);
        fresh.resume.discard().unwrap();
        assert!(!fresh.resume.available());
        assert!(fresh.resume.dialog.is_none());
        fresh.resume.load_checkpoint();
        assert!(!fresh.resume.available());
        assert!(!path.exists());

        std::fs::write(&path, b"corrupt").unwrap();
        fresh.resume.load_checkpoint();
        assert!(!fresh.resume.available());
        assert!(fresh.resume.dialog.is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn exiting_with_an_active_stream_saves_an_interruption() {
        let (mut app, events, commands, path) = app("exit");
        connect(&events, "/dev/ttyUSB0");
        start(&mut app, &commands);
        status(&events, "<Run|WPos:2.25,2.25,0>", 6);
        app.settings_load_failed = true;
        eframe::App::on_exit(&mut app);
        assert!(matches!(commands.try_recv(), Ok(DevCmd::Disconnect)));
        let checkpoint = read(&path);
        assert_eq!(checkpoint.reason.as_deref(), Some("Disconnected"));
        assert_eq!((checkpoint.acked_count, checkpoint.last_acked_line), (6, Some(6)));
        assert_eq!(checkpoint.wpos, Some([2.25, 2.25]));
        app.resume.discard().unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn logs_the_first_checkpoint_write_failure_of_each_stream() {
        fn warnings(app: &App) -> usize {
            app.log.iter().filter(|(kind, line)| matches!(kind, LogKind::Error) && line.contains("resume_checkpoint.json")).count()
        }

        let (mut app, events, commands, path) = app("write-warning");
        let payload = path.with_extension("gcode");
        std::fs::create_dir_all(&payload).unwrap();
        connect(&events, "/dev/ttyUSB0");
        start(&mut app, &commands);
        assert_eq!(warnings(&app), 1);
        assert!(!path.exists());

        status(&events, "<Hold:1>", 2);
        app.poll_device();
        assert_eq!(warnings(&app), 1);
        std::fs::remove_dir(&payload).unwrap();
        status(&events, "<Hold:0>", 3);
        app.poll_device();
        assert_eq!(read(&path).acked_count, 3);
        assert_eq!(warnings(&app), 1);

        events.send(DevEvent::JobFinished { ok: true, msg: "Job complete".into() }).unwrap();
        app.poll_device();
        std::fs::create_dir(&payload).unwrap();
        status(&events, "<Idle>", 0);
        start(&mut app, &commands);
        assert_eq!(warnings(&app), 2);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn usb_and_wifi_reconnect_auto_open_without_starting_motion() {
        for (name, port, disconnect_reason) in [
            ("usb", "/dev/ttyUSB0", "connection lost"),
            ("wifi", "telnet://laser.local", "Disconnected"),
        ] {
            let (mut app, events, commands, path) = app(name);
            connect(&events, port);
            start(&mut app, &commands);
            status(&events, "<Run|MPos:5,7,0|WCO:2,4,0>", 5);
            events.send(DevEvent::Progress { done: 6, total: 8 }).unwrap();
            events.send(DevEvent::JobFinished { ok: false, msg: disconnect_reason.into() }).unwrap();
            events.send(DevEvent::Disconnected(None)).unwrap();
            app.poll_device();
            let interrupted = read(&path);
            assert_eq!(interrupted.port, port);
            assert_eq!(interrupted.reason.as_deref(), Some(disconnect_reason));
            assert_eq!((interrupted.acked_count, interrupted.last_acked_line), (6, Some(6)));
            assert_eq!(interrupted.wpos, Some([3.0, 3.0]));
            assert_eq!(interrupted.mpos, Some([5.0, 7.0, 0.0]));
            assert!(app.resume.available());
            assert!(app.resume.dialog.is_none());

            connect(&events, port);
            app.poll_device();
            assert!(app.resume.dialog.is_some());
            assert!(commands.try_recv().is_err());
            assert!(!app.resume.pending_reconnect_resume);
            app.resume.discard().unwrap();
            std::fs::remove_dir(path.parent().unwrap()).unwrap();
        }
    }
}
