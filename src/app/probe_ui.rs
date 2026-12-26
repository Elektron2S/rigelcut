//! "Machine setup" dialog: probe the controller for its machine parameters (see [`crate::machine`]),
//! show each detected value next to the current one with a tick box, and apply only the ticked
//! ones once the user has confirmed them.
//!
//! ```text
//!  first connection to a port (or "Probe machine…")
//!        │  wait for Idle/Alarm
//!        ▼
//!   $I ──► $Config/Dump ──(error / empty / timeout)──► $$ ──► Done | Failed
//!        ▼
//!   table: [☑] setting │ current │ detected      ☐ "I confirm these match my laser"
//!        ▼
//!   Apply (needs the confirmation when anything is ticked) │ Skip │ close (ask again next time)
//! ```

use std::sync::mpsc::Sender;
use std::time::Instant;

use eframe::egui::{self, Rect, RichText};

use super::{short_port, App};
use crate::device::{DevCmd, LogKind};
use crate::i18n;
use crate::uiutil::{self, Tone, BLUE};
use crate::machine::{self, MachineConfig, Probe, Proposal, Source, Step};
use crate::model::Settings;

/// How long to wait for the controller to become Idle before giving up on the probe.
const IDLE_WAIT_SECS: u64 = 5;

pub(super) struct Setup {
    /// Port (serial path or `telnet://` URL) this setup is for.
    port: String,
    /// Opened from a menu / button rather than by a first connection.
    manual: bool,
    read: ConfigRead,
    cfg: Option<MachineConfig>,
    /// Detected values next to the current ones, each with its tick box.
    props: Vec<Proposal>,
    /// "I confirm these values match my laser."
    confirmed: bool,
    /// "Don't ask for new machines" (saved as `probe_new_machines = false`).
    dont_ask: bool,
    frame_power: f64,
    return_to_origin: bool,
}

enum ConfigRead {
    /// Waiting for the controller to be Idle/Alarm before probing it.
    Waiting(Instant),
    /// A probe command is out; `since` is when the current one was sent.
    Reading { since: Instant, probe: Box<Probe> },
    Done,
    Failed(String),
}

impl Setup {
    pub(super) fn new(port: String, s: &Settings, manual: bool) -> Self {
        Setup {
            port,
            manual,
            read: ConfigRead::Waiting(Instant::now()),
            cfg: None,
            props: Vec::new(),
            confirmed: false,
            dont_ask: !s.probe_new_machines,
            frame_power: s.frame_power,
            return_to_origin: s.return_to_origin,
        }
    }

    pub(super) fn reading(&self) -> bool {
        matches!(self.read, ConfigRead::Waiting(_) | ConfigRead::Reading { .. })
    }

    pub(super) fn result(&self) -> Option<Result<&MachineConfig, &str>> {
        match &self.read {
            ConfigRead::Done => self.cfg.as_ref().map(Ok),
            ConfigRead::Failed(why) => Some(Err(why)),
            _ => None,
        }
    }

    /// The link dropped: a probe in progress can't finish.
    pub(super) fn disconnected(&mut self) {
        if self.reading() {
            self.read = ConfigRead::Failed("disconnected".into());
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.read = ConfigRead::Failed("disconnected".into());
    }

    /// Whether Apply is allowed: anything ticked has to be confirmed first.
    fn can_apply(&self) -> bool {
        !self.reading() && (self.confirmed || !self.any_ticked())
    }

    fn any_ticked(&self) -> bool {
        self.props.iter().any(|p| p.accept && p.differs())
    }

    /// A line from the controller while a probe command is out.
    pub(super) fn on_line(&mut self, kind: LogKind, line: &str, dev: &Sender<DevCmd>, settings: &Settings) {
        let ConfigRead::Reading { probe, .. } = &mut self.read else { return };
        let step = match kind {
            LogKind::Recv => probe.on_reply(line, false),
            LogKind::Error if line.starts_with("error") => probe.on_reply(line, true),
            _ => return,
        };
        self.handle_step(step, dev, settings);
    }

    /// Advance the probe: start it once the controller is idle, move on after a silent stage.
    pub(super) fn tick(&mut self, connected: bool, state: Option<&str>, dev: &Sender<DevCmd>, settings: &Settings) {
        let step = match &mut self.read {
            ConfigRead::Waiting(since) => {
                let idle = state.is_some_and(|s| s.starts_with("Idle") || s.starts_with("Alarm"));
                if connected && idle {
                    let probe = Box::new(Probe::new());
                    let _ = dev.send(DevCmd::Line(probe.first_command().into()));
                    self.read = ConfigRead::Reading { since: Instant::now(), probe };
                } else if since.elapsed().as_secs() >= IDLE_WAIT_SECS {
                    let why = match state {
                        Some(s) => i18n::tf("probe.busy", &[("state", s)]),
                        None => i18n::t("probe.no_status"),
                    };
                    self.read = ConfigRead::Failed(why);
                }
                return;
            }
            ConfigRead::Reading { since, probe } if since.elapsed() >= probe.stage_timeout() => probe.on_timeout(),
            _ => return,
        };
        self.handle_step(step, dev, settings);
    }

    fn handle_step(&mut self, step: Step, dev: &Sender<DevCmd>, settings: &Settings) {
        match step {
            Step::Wait => {}
            Step::Send(cmd) => {
                if let ConfigRead::Reading { since, .. } = &mut self.read {
                    *since = Instant::now();
                }
                let _ = dev.send(DevCmd::Line(cmd.into()));
            }
            Step::Done => {
                let cfg = match &self.read {
                    ConfigRead::Reading { probe, .. } => probe.result(),
                    _ => return,
                };
                self.props = machine::proposals(&cfg, settings);
                self.cfg = Some(cfg);
                self.confirmed = false;
                self.read = ConfigRead::Done;
            }
            Step::Failed(why) => self.read = ConfigRead::Failed(why),
        }
    }
}

/// `400`, `380.5` with the unit.
fn fmt_value(v: f64, unit: &str) -> String {
    let n = if v.fract().abs() < 1e-9 { format!("{v:.0}") } else { format!("{v:.1}") };
    if unit.is_empty() { n } else { format!("{n} {unit}") }
}

impl App {
    pub(super) fn open_setup(&mut self, manual: bool) {
        self.setup = Some(Setup::new(self.machine.conn_port().to_string(), &self.settings, manual));
    }

    /// Feed a controller line to the probe while the setup dialog is reading.
    pub(super) fn capture_config(&mut self, k: LogKind, line: &str) {
        if let Some(st) = self.wizard.as_mut().and_then(|w| w.probe_mut()) {
            st.on_line(k, line, &self.dev, &self.settings);
        } else if let Some(st) = &mut self.setup {
            st.on_line(k, line, &self.dev, &self.settings);
        }
    }

    pub(super) fn setup_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        let connected = self.connected();
        let settings_load_failed = self.settings_load_failed;
        let state = self.machine.state_str().map(str::to_string);
        let Some(st) = &mut self.setup else { return };
        st.tick(connected, state.as_deref(), &self.dev, &self.settings);
        let mut apply = false;
        let mut skip = false;
        let mut open = true;
        egui::Window::new(i18n::t("dialog.machine_setup"))
            .id(egui::Id::unique("machine_setup"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .constrain_to(below_menu)
            .show(ctx, |ui| {
                // leaves room for the title bar and frame, so Apply / Skip can always be scrolled to
                egui::ScrollArea::vertical().max_height((below_menu.height() - 70.0).max(60.0)).show(ui, |ui| {
                    ui.heading(i18n::t("probe.heading"));
                    let sp = short_port(&st.port);
                    if st.manual {
                        ui.label(i18n::tf("probe.reading_port", &[("port", &sp)]));
                    } else {
                        ui.label(i18n::tf("probe.first_connection", &[("port", &sp)]));
                    }
                    if let Some(c) = &st.cfg {
                        let name = [c.name.as_deref(), c.board.as_deref(), c.firmware.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" — ");
                        if !name.is_empty() {
                            ui.label(RichText::new(name).strong());
                        }
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| match &st.read {
                        ConfigRead::Waiting(_) | ConfigRead::Reading { .. } => {
                            ui.spinner();
                            ui.label(i18n::t("probe.asking"));
                        }
                        ConfigRead::Done => {
                            let (src, color) = match st.cfg.as_ref().map(|c| c.source) {
                                Some(Source::Grbl) => (i18n::t("probe.source_grbl"), uiutil::tone(ui.visuals(), Tone::Success)),
                                _ => (i18n::t("probe.source_config"), uiutil::tone(ui.visuals(), Tone::Success)),
                            };
                            ui.label(RichText::new(i18n::tf("probe.read_ok", &[("source", &src)])).color(color));
                        }
                        ConfigRead::Failed(why) => {
                            ui.label(RichText::new(i18n::tf("probe.read_failed", &[("reason", why)])).color(uiutil::tone(ui.visuals(), Tone::Warning)));
                            if connected && ui.button(i18n::t("probe.retry")).clicked() {
                                st.read = ConfigRead::Waiting(Instant::now());
                            }
                        }
                    });
                    if matches!(st.read, ConfigRead::Done) {
                        ui.add_space(4.0);
                        let source = st.cfg.as_ref().map(|c| c.source).unwrap_or_default();
                        if st.props.is_empty() {
                            ui.label(i18n::t("probe.no_changes"));
                        } else {
                            egui::Grid::new("probe_props").num_columns(4).striped(true).spacing([14.0, 4.0]).show(ui, |ui| {
                                ui.strong(i18n::t("probe.col_apply"));
                                ui.strong(i18n::t("probe.col_setting"));
                                ui.strong(i18n::t("probe.col_current"));
                                ui.strong(i18n::t("probe.col_detected"));
                                ui.end_row();
                                for p in &mut st.props {
                                    let differs = p.differs();
                                    ui.add_enabled(differs, egui::Checkbox::without_text(&mut p.accept));
                                    ui.label(i18n::core(p.param.label())).on_hover_text(i18n::tf("probe.from", &[("source", &i18n::core(p.param.source_hint(source)))]));
                                    ui.label(fmt_value(p.current, p.param.unit()));
                                    if differs {
                                        ui.label(RichText::new(fmt_value(p.detected, p.param.unit())).strong());
                                    } else {
                                        ui.weak(i18n::t("probe.same"));
                                    }
                                    ui.end_row();
                                }
                            });
                        }
                        if let Some(c) = &st.cfg {
                            controller_notes(ui, c);
                        }
                    }
                    ui.add_space(6.0);
                    egui::Grid::new("setup_grid").num_columns(2).show(ui, |ui| {
                        ui.label(i18n::t("settings.frame_power"));
                        ui.add(egui::Slider::new(&mut st.frame_power, 0.0..=10.0).suffix(" %")).on_hover_text(i18n::t("settings.frame_power_tip"));
                        ui.end_row();
                        ui.label(i18n::t("settings.return_to_origin"));
                        ui.checkbox(&mut st.return_to_origin, "");
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    ui.weak(i18n::t("probe.next_hint"));
                    ui.separator();
                    if st.any_ticked() {
                        ui.checkbox(&mut st.confirmed, i18n::t("probe.confirm")).on_hover_text(i18n::t("probe.confirm_tip"));
                    }
                    ui.checkbox(&mut st.dont_ask, i18n::t("probe.dont_ask")).on_hover_text(i18n::t("probe.dont_ask_tip"));
                    if settings_load_failed {
                        ui.colored_label(
                            uiutil::tone(ui.visuals(), Tone::Warning),
                            i18n::t("probe.settings_load_failed"),
                        );
                    }
                    ui.horizontal(|ui| {
                        let label = if st.any_ticked() { i18n::t("probe.apply_ticked") } else { i18n::t("probe.save") };
                        if ui.add_enabled(st.can_apply(), uiutil::primary_button(label, BLUE)).clicked() {
                            apply = true;
                        }
                        if ui.button(i18n::t("probe.skip")).on_hover_text(i18n::t("probe.skip_tip")).clicked() {
                            skip = true;
                        }
                    });
                });
            });
        if apply || skip {
            let st = self.setup.take().unwrap();
            let s = &mut self.settings;
            if apply {
                let changed: Vec<String> = st
                    .props
                    .iter()
                    .filter(|p| p.accept && p.differs())
                    .map(|p| format!("{} {}", i18n::core(p.param.label()), fmt_value(p.detected, p.param.unit())))
                    .collect();
                machine::apply(s, &st.props);
                s.frame_power = st.frame_power;
                s.return_to_origin = st.return_to_origin;
                if !changed.is_empty() {
                    self.fitted = false;
                    self.invalidate_preview();
                    self.info(i18n::tf("probe.machine_set_up", &[("summary", &changed.join(", "))]));
                }
            }
            let s = &mut self.settings;
            s.probe_new_machines = !st.dont_ask;
            if !s.known_machines.contains(&st.port) {
                s.known_machines.push(st.port);
            }
            if self.settings_load_failed {
                self.error(
                    i18n::t("probe.memory_only"),
                );
            } else {
                self.save_settings();
            }
        } else if !open {
            // closed without choosing: ask again on the next connection
            self.setup = None;
        }
    }
}

/// Warnings and the extra parameters the controller reported (shown, not saved).
pub(super) fn controller_notes(ui: &mut egui::Ui, c: &MachineConfig) {
    let warn = uiutil::tone(ui.visuals(), Tone::Warning);
    match c.source {
        Source::FluidNc => {
            if !c.has_laser {
                ui.label(RichText::new(i18n::t("probe.warn_no_laser")).color(warn));
            } else if c.s_max.is_none() {
                ui.label(RichText::new(i18n::t("probe.warn_no_speed_map")).color(warn));
            }
        }
        Source::Grbl => {
            if c.laser_mode == Some(false) {
                ui.label(RichText::new(i18n::t("probe.warn_laser_mode_off")).color(warn));
            }
        }
        Source::None => {}
    }
    if !c.homing {
        ui.label(RichText::new(i18n::t("probe.info_no_homing")));
    }
    let rows: Vec<(String, String)> = [
        (i18n::t("probe.info.max_rate_x"), c.max_rate_x.map(|v| fmt_value(v, "mm/min"))),
        (i18n::t("probe.info.max_rate_y"), c.max_rate_y.map(|v| fmt_value(v, "mm/min"))),
        (i18n::t("probe.info.accel_x"), c.accel_x.map(|v| fmt_value(v, "mm/s²"))),
        (i18n::t("probe.info.accel_y"), c.accel_y.map(|v| fmt_value(v, "mm/s²"))),
        (i18n::t("probe.info.laser_mode"), c.laser_mode.map(|m| if m { i18n::t("probe.laser_on") } else { i18n::t("probe.laser_off") })),
        (i18n::t("probe.info.laser_pwm"), c.laser_pwm_hz.map(|v| format!("{v} Hz"))),
    ]
    .into_iter()
    .filter_map(|(k, v)| Some((k, v?)))
    .collect();
    if !rows.is_empty() {
        egui::CollapsingHeader::new(i18n::t("probe.also_reported")).show(ui, |ui| {
            egui::Grid::new("probe_info").num_columns(2).show(ui, |ui| {
                for (k, v) in rows {
                    ui.label(k);
                    ui.label(v);
                    ui.end_row();
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn settings() -> Settings {
        Settings { bed_width: 400.0, bed_height: 400.0, s_max: 1000, travel_speed: 12000.0, ..Settings::default() }
    }

    /// Drive a setup through a fake GRBL controller: Idle, then the replies to each command.
    fn done_setup(s: &Settings) -> Setup {
        let (tx, rx) = channel();
        let mut st = Setup::new("/dev/ttyUSB0".into(), s, false);
        st.tick(true, Some("Idle"), &tx, s);
        assert!(matches!(st.read, ConfigRead::Reading { .. }));
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(l)) if l == "$I"));
        for l in ["[VER:1.1h:]", "ok"] {
            st.on_line(LogKind::Recv, l, &tx, s);
        }
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(l)) if l == "$Config/Dump"));
        st.on_line(LogKind::Error, "error:3", &tx, s);
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(l)) if l == "$$"));
        for l in ["$130=300.000", "$131=200.000", "$30=255.000", "$32=1", "ok"] {
            st.on_line(LogKind::Recv, l, &tx, s);
        }
        assert!(matches!(st.read, ConfigRead::Done), "setup should be done");
        st
    }

    #[test]
    fn nothing_is_applied_without_the_confirmation_checkbox() {
        let s = settings();
        let mut st = done_setup(&s);
        assert_eq!(st.props.len(), 3);
        assert!(st.any_ticked());
        assert!(!st.can_apply(), "ticked values need the confirmation");
        st.confirmed = true;
        assert!(st.can_apply());
        // untick everything: no confirmation needed (only preferences get saved)
        st.confirmed = false;
        for p in &mut st.props {
            p.accept = false;
        }
        assert!(st.can_apply());
        let mut out = s.clone();
        assert_eq!(machine::apply(&mut out, &st.props), 0);
        assert_eq!((out.bed_width, out.bed_height, out.s_max), (400.0, 400.0, 1000));
    }

    #[test]
    fn ticked_values_reach_the_settings() {
        let s = settings();
        let mut st = done_setup(&s);
        st.props.iter_mut().find(|p| p.param == machine::Param::SMax).unwrap().accept = false;
        st.confirmed = true;
        let mut out = s.clone();
        assert_eq!(machine::apply(&mut out, &st.props), 2);
        assert_eq!((out.bed_width, out.bed_height, out.s_max), (300.0, 200.0, 1000));
        assert_eq!(st.cfg.as_ref().unwrap().firmware.as_deref(), Some("1.1h"));
    }

    #[test]
    fn busy_or_silent_controller_fails_without_sending() {
        let s = settings();
        let (tx, rx) = channel();
        let mut st = Setup::new("p".into(), &s, true);
        st.tick(true, Some("Run"), &tx, &s);
        assert!(matches!(st.read, ConfigRead::Waiting(_)), "still waiting for Idle");
        assert!(rx.try_recv().is_err(), "never probes a running machine");
        st.read = ConfigRead::Waiting(Instant::now() - Duration::from_secs(IDLE_WAIT_SECS + 1));
        st.tick(true, Some("Run"), &tx, &s);
        let ConfigRead::Failed(why) = &st.read else { panic!("expected failure") };
        assert!(why.contains("busy"), "{why}");
        assert!(rx.try_recv().is_err());
        assert!(st.props.is_empty() && st.can_apply(), "a failed probe changes nothing");
    }

    #[test]
    fn silent_stages_time_out_and_disconnect_is_handled() {
        let s = settings();
        let (tx, rx) = channel();
        let mut st = Setup::new("p".into(), &s, false);
        st.tick(true, Some("Alarm"), &tx, &s);
        assert!(rx.try_recv().is_ok());
        // each stage times out in turn: $I -> $Config/Dump -> $$ -> failed
        for expected in ["$Config/Dump", "$$"] {
            if let ConfigRead::Reading { since, .. } = &mut st.read {
                *since = Instant::now() - Duration::from_secs(60);
            }
            st.tick(true, Some("Alarm"), &tx, &s);
            assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(l)) if l == expected));
        }
        if let ConfigRead::Reading { since, .. } = &mut st.read {
            *since = Instant::now() - Duration::from_secs(60);
        }
        st.tick(true, Some("Alarm"), &tx, &s);
        assert!(matches!(st.read, ConfigRead::Failed(_)));

        let mut st = Setup::new("p".into(), &s, false);
        st.disconnected();
        assert!(matches!(&st.read, ConfigRead::Failed(w) if w == "disconnected"));
    }

    #[test]
    fn dont_ask_follows_the_saved_preference() {
        let mut s = settings();
        assert!(!Setup::new("p".into(), &s, false).dont_ask);
        s.probe_new_machines = false;
        assert!(Setup::new("p".into(), &s, true).dont_ask);
    }

    #[test]
    fn value_formatting() {
        assert_eq!(fmt_value(400.0, "mm"), "400 mm");
        assert_eq!(fmt_value(380.5, "mm"), "380.5 mm");
        assert_eq!(fmt_value(1000.0, ""), "1000");
    }
}
