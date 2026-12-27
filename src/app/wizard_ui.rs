use eframe::egui;

use super::{App, MotionAction, baud_combo, probe_ui};
use crate::device::{self, DevCmd};
use crate::geom::{Affine, P};
use crate::i18n;
use crate::machine::{MachineConfig, Source};
use crate::model::{LayerMode, ObjKind, Object, PathData, Project, Settings};

pub(super) struct Wizard {
    step: WizardStep,
    port: String,
    baud: u32,
    host: String,
    auto_pick: bool,
    connecting: bool,
}

enum WizardStep {
    Connect,
    Machine {
        probe: Box<probe_ui::Setup>,
        bed: Option<Bed>,
    },
    Test {
        cut: TestCut,
        loaded: Option<(u64, TestCut)>,
        permits_motion: bool,
    },
}

#[derive(Clone, Copy)]
struct Bed {
    width: f64,
    height: f64,
    s_max: u32,
}

impl Bed {
    fn from_config(config: &MachineConfig, settings: &Settings) -> Self {
        Self {
            width: config.bed_width.unwrap_or(settings.bed_width),
            height: config.bed_height.unwrap_or(settings.bed_height),
            s_max: config.s_max.unwrap_or(settings.s_max),
        }
    }
}

impl Wizard {
    fn new(settings: &Settings) -> Self {
        Self {
            step: WizardStep::Connect,
            port: settings.port.clone(),
            baud: settings.baud,
            host: String::new(),
            auto_pick: true,
            connecting: false,
        }
    }

    pub(super) fn ports_scanned(&mut self, scanned: &[String]) {
        if self.auto_pick
            && matches!(self.step, WizardStep::Connect)
            && !self.connecting
            && let Some(port) = pick_preferred_port(scanned)
            && (port != device::SIMULATOR || !self.port.starts_with("telnet://"))
        {
            self.port.clone_from(port);
        }
    }

    pub(super) fn connected(&mut self, port: &str, settings: &Settings) {
        if self.connecting && self.port == port && matches!(self.step, WizardStep::Connect) {
            self.connecting = false;
            self.start_probe(settings);
        }
    }

    fn start_probe(&mut self, settings: &Settings) {
        self.step = WizardStep::Machine {
            probe: Box::new(probe_ui::Setup::new(self.port.clone(), settings, true)),
            bed: None,
        };
    }

    pub(super) fn probe_mut(&mut self) -> Option<&mut probe_ui::Setup> {
        match &mut self.step {
            WizardStep::Machine { probe, .. } => Some(probe),
            _ => None,
        }
    }

    pub(super) fn disconnected(&mut self) {
        self.connecting = false;
        match &mut self.step {
            WizardStep::Machine { probe, bed } => {
                probe.invalidate();
                *bed = None;
            }
            WizardStep::Test { permits_motion, .. } => *permits_motion = false,
            WizardStep::Connect => {}
        }
    }
}

fn pick_preferred_port(scanned: &[String]) -> Option<&String> {
    scanned
        .iter()
        .find(|p| !p.is_empty() && p.as_str() != device::SIMULATOR && !p.starts_with("telnet://"))
        .or_else(|| scanned.iter().find(|p| !p.is_empty()))
}

#[derive(Clone, Copy, PartialEq)]
struct TestCut {
    size: f64,
    power: f64,
    speed: f64,
}

impl Default for TestCut {
    fn default() -> Self {
        Self {
            size: 20.0,
            power: 15.0,
            speed: 1500.0,
        }
    }
}

impl TestCut {
    fn max_size((width, height): (f64, f64)) -> f64 {
        if width.is_finite() && height.is_finite() {
            (width.min(height) - 2.0).max(0.0)
        } else {
            0.0
        }
    }

    fn project(self, bed: (f64, f64)) -> Option<Project> {
        let max_size = Self::max_size(bed);
        if max_size < 1.0 || !self.size.is_finite() || self.size < 1.0 || !(0.0..=100.0).contains(&self.power) || !self.speed.is_finite() || self.speed < 1.0 {
            return None;
        }
        let size = self.size.min(max_size);
        let x = 20.0_f64.min(bed.0 - size - 1.0);
        let y = 20.0_f64.min(bed.1 - size - 1.0);
        let mut project = Project::default();
        let layer = project.layer_for_color([0, 0, 0], LayerMode::Line);
        let cut = project.layer_mut(layer)?;
        cut.name = i18n::t("wizard.test_cut");
        cut.power = self.power;
        cut.speed = self.speed;
        cut.passes = 1;
        let start = P::new(x, y);
        let id = project.alloc_id();
        project.objects.push(Object {
            id,
            layer,
            transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![PathData {
                pts: vec![start, P::new(x + size, y), P::new(x + size, y + size), P::new(x, y + size), start],
                closed: true,
            }]),
            nonzero_fill: false,
            link_base: None,
        });
        Some(project)
    }
}

impl App {
    pub(super) fn open_wizard(&mut self) {
        let mut wizard = Wizard::new(&self.settings);
        if self.connected() {
            wizard.port = self.machine.conn_port().into();
            wizard.baud = self.machine.detected_baud().unwrap_or(self.settings.baud);
            wizard.auto_pick = false;
        }
        self.wizard = Some(wizard);
        self.port_scan.start(&self.egui_ctx);
    }

    fn wizard_connect(&mut self, wizard: &mut Wizard) {
        wizard.auto_pick = false;
        if self.connected() && self.machine.conn_port() == wizard.port {
            wizard.start_probe(&self.settings);
        } else if self.machine.is_disconnected() {
            wizard.connecting = self
                .dev
                .send(DevCmd::Connect {
                    port: wizard.port.clone(),
                    baud: wizard.baud,
                })
                .is_ok();
        }
    }

    fn wizard_complete(&mut self) {
        self.settings.setup_completed = true;
        if self.settings_load_failed {
            self.error(i18n::t("probe.memory_only"));
        } else {
            self.save_settings();
        }
    }

    fn load_wizard_cut(&mut self, cut: TestCut) -> Option<(u64, TestCut)> {
        let project = cut.project(self.bed())?;
        self.checkpoint();
        self.project = project;
        self.platform.reset_document();
        self.project_path = None;
        self.link_seen = None;
        self.link_pending = None;
        self.sel.clear();
        self.cur_layer = None;
        self.fitted = false;
        Some((self.rev, cut))
    }

    fn wizard_test_step(&mut self, permits_motion: bool) -> WizardStep {
        self.fitted = false;
        self.invalidate_preview();
        let cut = TestCut {
            size: TestCut::default().size.min(TestCut::max_size(self.bed())),
            ..TestCut::default()
        };
        let loaded = if self.project.objects.is_empty() { self.load_wizard_cut(cut) } else { None };
        WizardStep::Test { cut, loaded, permits_motion }
    }

    fn wizard_connection_ui(&mut self, ui: &mut egui::Ui, wizard: &mut Wizard) -> bool {
        let choosing = self.machine.is_disconnected() && !wizard.connecting;
        if !self.machine.is_disconnected() && !self.machine.conn_port().is_empty() {
            wizard.port = self.machine.conn_port().into();
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(choosing, |ui| {
                egui::ComboBox::from_id_salt("wizard_port")
                    .selected_text(self.port_label(&wizard.port))
                    .show_ui(ui, |ui| {
                        for port in &self.ports {
                            if ui.selectable_value(&mut wizard.port, port.clone(), self.port_label(port)).clicked() {
                                wizard.auto_pick = false;
                            }
                        }
                    });
                if wizard.port != device::SIMULATOR && !wizard.port.starts_with("telnet://") {
                    baud_combo(ui, "wizard_baud", &mut wizard.baud, None).on_hover_text(i18n::t("laser.baud_tip"));
                }
            });
            let scanning = self.port_scan.is_scanning();
            if ui
                .add_enabled(!scanning && choosing, egui::Button::new(i18n::t("laser.rescan_ports")))
                .clicked()
            {
                wizard.auto_pick = true;
                self.port_scan.start(ui.ctx());
            }
            if scanning {
                ui.spinner().on_hover_text(i18n::t("laser.scanning_ports"));
            }
        });
        ui.add_enabled_ui(choosing, |ui| {
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut wizard.host).hint_text(i18n::t("laser.ip_hint")));
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button(i18n::t("laser.add")).clicked() || enter {
                    let host = wizard.host.trim().trim_start_matches("telnet://").trim_end_matches('/');
                    let url = format!("telnet://{host}");
                    if crate::discover::parse_telnet_url(&url).is_some() {
                        if !self.ports.contains(&url) {
                            self.ports.push(url.clone());
                        }
                        wizard.port = url;
                        wizard.auto_pick = false;
                        wizard.host.clear();
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            if wizard.connecting || self.machine.is_connecting() {
                ui.spinner();
                ui.label(i18n::t("laser.state.connecting"));
            }
            let ready = (choosing || !wizard.connecting && self.connected() && !self.busy()) && !wizard.port.is_empty();
            if ui.add_enabled(ready, egui::Button::new(i18n::t("wizard.connect_detect"))).clicked() {
                self.wizard_connect(wizard);
            }
            if ui.button(i18n::t("probe.skip")).clicked() {
                self.wizard_complete();
                true
            } else {
                false
            }
        })
        .inner
    }

    pub(super) fn wizard_window(&mut self, ctx: &egui::Context, below_menu: egui::Rect) {
        let Some(mut wizard) = self.wizard.take() else { return };
        let connected = self.connected() && self.machine.conn_port() == wizard.port;
        let mut open = true;
        let mut close = false;
        let mut back = false;
        let mut retry = false;
        let mut applied = None;
        egui::Window::new(i18n::t("wizard.title"))
            .id(egui::Id::unique("setup_wizard"))
            .constrain_to(below_menu)
            .vscroll(true)
            .collapsible(false)
            .open(&mut open)
            .show(ctx, |ui| {
                let (number, title) = match wizard.step {
                    WizardStep::Connect => (1, "laser.connect"),
                    WizardStep::Machine { .. } => (2, "wizard.machine_bed"),
                    WizardStep::Test { .. } => (3, "wizard.test_cut"),
                };
                ui.heading(format!("{number}/3 — {}", i18n::t(title)));
                if self.settings_load_failed {
                    ui.weak(i18n::t("probe.settings_load_failed"));
                }
                match &mut wizard.step {
                    WizardStep::Connect => close = self.wizard_connection_ui(ui, &mut wizard),
                    WizardStep::Machine { probe, bed } => {
                        probe.tick(connected && !self.busy(), self.machine.state_str(), &self.dev, &self.settings);
                        match probe.result() {
                            None => {
                                ui.spinner();
                                ui.label(i18n::t("probe.asking"));
                                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                            }
                            Some(Err(why)) => {
                                ui.label(i18n::tf("probe.read_failed", &[("reason", &i18n::core(why))]));
                                retry = ui.add_enabled(connected, egui::Button::new(i18n::t("probe.retry"))).clicked();
                            }
                            Some(Ok(config)) => {
                                let firmware = match config.source {
                                    Source::FluidNc => "FluidNC",
                                    _ if config.firmware.as_ref().is_some_and(|v| v.contains("FluidNC")) => "FluidNC",
                                    _ => "GRBL",
                                };
                                ui.strong(
                                    [Some(firmware), config.firmware.as_deref()]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join(" — "),
                                );
                                for label in [config.name.as_deref(), config.board.as_deref()].into_iter().flatten() {
                                    ui.label(label);
                                }
                                let bed = bed.get_or_insert_with(|| Bed::from_config(config, &self.settings));
                                egui::Grid::new("wizard_bed").show(ui, |ui| {
                                    number_field(ui, "settings.bed_width", &mut bed.width, 3.0..=f64::MAX, " mm");
                                    number_field(ui, "settings.bed_height", &mut bed.height, 3.0..=f64::MAX, " mm");
                                    ui.label(i18n::t("settings.s_max"));
                                    ui.add(egui::DragValue::new(&mut bed.s_max).range(1..=u32::MAX));
                                    ui.end_row();
                                });
                                probe_ui::controller_notes(ui, config);
                                let valid = TestCut::max_size((bed.width, bed.height)) >= 1.0 && bed.s_max > 0;
                                if ui
                                    .add_enabled(connected && !self.busy() && valid, egui::Button::new(i18n::t("wizard.apply_continue")))
                                    .clicked()
                                {
                                    let permits_motion = match config.source {
                                        Source::FluidNc => config.has_laser,
                                        Source::Grbl => config.laser_mode != Some(false),
                                        Source::None => false,
                                    };
                                    applied = Some((*bed, permits_motion));
                                }
                            }
                        }
                        back = ui.add_enabled(!probe.reading(), egui::Button::new(i18n::t("align.back"))).clicked();
                    }
                    WizardStep::Test { cut, loaded, permits_motion } => {
                        ui.label(i18n::t("wizard.test_hint"));
                        egui::Grid::new("wizard_cut").show(ui, |ui| {
                            number_field(ui, "wizard.size", &mut cut.size, 1.0..=TestCut::max_size(self.bed()).max(1.0), " mm");
                            number_field(ui, "layer.max_power", &mut cut.power, 0.0..=100.0, " %");
                            number_field(ui, "layer.speed", &mut cut.speed, 1.0..=f64::MAX, " mm/min");
                        });
                        if ui.button(i18n::t("wizard.load_cut")).clicked() {
                            if let Some(test) = self.load_wizard_cut(*cut) {
                                *loaded = Some(test);
                            } else {
                                self.error(i18n::t("msg.job_outside"));
                            }
                        }
                        let ready = connected
                            && test_is_current(*cut, *loaded, *permits_motion, self.rev)
                            && self.machine.can_start_job()
                            && self.job_gen.is_none()
                            && self.pending_start.is_none();
                        if ui.add_enabled(ready, egui::Button::new(i18n::t("laser.frame"))).clicked() {
                            self.prepare_motion_for(MotionAction::Frame, true);
                        }
                        if ui.add_enabled(ready, egui::Button::new(i18n::t("wizard.run_cut"))).clicked() {
                            self.prepare_motion_for(MotionAction::Start, true);
                        }
                        close = ui.button(i18n::t("align.finish")).clicked();
                    }
                }
            });
        if let Some((bed, permits_motion)) = applied {
            self.settings.bed_width = bed.width;
            self.settings.bed_height = bed.height;
            self.settings.s_max = bed.s_max;
            self.settings.port.clone_from(&wizard.port);
            self.settings.baud = wizard.baud;
            if let Some((host, _)) = crate::discover::parse_telnet_url(&wizard.port)
                && !self.settings.wifi_hosts.iter().any(|(url, _)| *url == wizard.port)
            {
                self.settings.wifi_hosts.push((wizard.port.clone(), format!("WiFi {host}")));
            }
            if !self.settings.known_machines.contains(&wizard.port) {
                self.settings.known_machines.push(wizard.port.clone());
            }
            self.wizard_complete();
            wizard.step = self.wizard_test_step(permits_motion);
        } else if back {
            wizard.step = WizardStep::Connect;
        } else if retry {
            wizard.start_probe(&self.settings);
        }
        if open && !close {
            self.wizard = Some(wizard);
        }
    }
}

fn number_field(ui: &mut egui::Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, suffix: &str) {
    ui.label(i18n::t(label));
    ui.add(egui::DragValue::new(value).range(range).suffix(suffix));
    ui.end_row();
}

fn test_is_current(cut: TestCut, loaded: Option<(u64, TestCut)>, permits_motion: bool, rev: u64) -> bool {
    permits_motion && loaded == Some((rev, cut))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::platform_ui::tests::{attach_owned_platform_model, has_platform_model};
    use crate::app::tests::headless_app;
    use crate::device::LogKind;
    use crate::materials::MaterialStore;

    #[test]
    fn loading_wizard_cut_detaches_the_online_model() {
        let mut app = headless_app();
        attach_owned_platform_model(&mut app);
        assert!(app.load_wizard_cut(TestCut::default()).is_some());
        assert!(!has_platform_model(&app));
    }

    #[test]
    fn applying_setup_only_loads_the_test_into_an_empty_project() {
        for has_design in [true, false] {
            let (dev, _) = std::sync::mpsc::channel();
            let (_, events) = std::sync::mpsc::channel();
            let mut app = App::with_device(egui::Context::default(), Settings::default(), MaterialStore::default(), dev, events);
            app.fitted = true;
            if has_design {
                app.create_shape(P::new(2.0, 3.0), P::new(5.0, 7.0), false);
                assert!(app.is_dirty());
            }
            let before = app.project.output_bbox();
            let doc_rev = app.doc_rev;

            let WizardStep::Test { cut, loaded, .. } = app.wizard_test_step(true) else {
                panic!("expected the test step")
            };
            assert!(!app.fitted);
            if has_design {
                assert!(loaded.is_none());
                assert_eq!(app.project.output_bbox(), before);
                assert_eq!(app.doc_rev, doc_rev);
                assert!(app.is_dirty());
            } else {
                assert!(loaded == Some((app.rev, cut)));
                assert_eq!(app.project.objects.len(), 1);
                assert_eq!(app.project.output_bbox().width(), 20.0);
            }
        }
    }

    #[test]
    fn detected_serial_wins_over_simulator_and_wifi() {
        let ports = ["Simulator", "telnet://laser", "COM3", "COM4"].map(str::to_owned);
        assert_eq!(pick_preferred_port(&ports).map(String::as_str), Some("COM3"));
        assert_eq!(pick_preferred_port(&ports[..2]).map(String::as_str), Some("Simulator"));
        assert_eq!(pick_preferred_port(&ports[1..2]).map(String::as_str), Some("telnet://laser"));
        assert!(pick_preferred_port(&[]).is_none());
    }

    #[test]
    fn connection_and_probe_advance_only_for_the_selected_controller() {
        let settings = Settings::default();
        let mut wizard = Wizard::new(&settings);
        wizard.ports_scanned(&["COM3".into(), "Simulator".into()]);
        assert_eq!(wizard.port, "COM3");
        assert_eq!(wizard.baud, 115200);
        wizard.connected("COM3", &settings);
        assert!(matches!(wizard.step, WizardStep::Connect));
        wizard.connecting = true;
        wizard.connected("COM4", &settings);
        assert!(matches!(wizard.step, WizardStep::Connect));
        wizard.connected("COM3", &settings);
        let probe = wizard.probe_mut().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        probe.tick(true, Some("Run"), &tx, &settings);
        assert!(rx.try_recv().is_err());
        probe.tick(true, Some("Idle"), &tx, &settings);
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(line)) if line == "$I"));
        for line in ["[VER:1.1h:]", "ok"] {
            probe.on_line(LogKind::Recv, line, &tx, &settings);
        }
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(line)) if line == "$Config/Dump"));
        probe.on_line(LogKind::Error, "error:3", &tx, &settings);
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Line(line)) if line == "$$"));
        for line in ["$130=300", "$131=200", "$30=255", "ok"] {
            probe.on_line(LogKind::Recv, line, &tx, &settings);
        }
        let cfg = probe.result().unwrap().unwrap();
        let bed = Bed::from_config(cfg, &settings);
        assert_eq!(cfg.source, Source::Grbl);
        assert_eq!(cfg.firmware.as_deref(), Some("1.1h"));
        assert_eq!((bed.width, bed.height, bed.s_max), (300.0, 200.0, 255));
    }

    #[test]
    fn probe_can_restart_after_disconnect() {
        let settings = Settings::default();
        let mut wizard = Wizard::new(&settings);
        wizard.start_probe(&settings);
        wizard.disconnected();
        assert!(matches!(wizard.probe_mut().unwrap().result(), Some(Err(_))));
        wizard.start_probe(&settings);
        assert!(wizard.probe_mut().unwrap().result().is_none());
    }

    #[test]
    fn test_cut_is_one_closed_low_power_square_within_the_bed() {
        let cut = TestCut::default();
        let project = cut.project((400.0, 400.0)).unwrap();
        let [object] = project.objects.as_slice() else {
            panic!("expected one object")
        };
        let layer = project.layer(object.layer).unwrap();
        assert_eq!((layer.mode, layer.speed, layer.power, layer.passes), (LayerMode::Line, 1500.0, 15.0, 1));
        let [path] = &object.world_paths()[..] else { panic!("expected one path") };
        assert!(path.closed);
        assert_eq!(
            path.pts,
            [(20., 20.), (40., 20.), (40., 40.), (20., 40.), (20., 20.)].map(|(x, y)| P::new(x, y))
        );
        let bbox = cut.project((10.0, 30.0)).unwrap().output_bbox();
        assert_eq!(bbox.min, P::new(1.0, 20.0));
        assert_eq!(bbox.max, P::new(9.0, 28.0));
        assert!(cut.project((0.0, 0.0)).is_none());
        assert!(cut.project((f64::INFINITY, 40.0)).is_none());
        assert!(TestCut { power: 101.0, ..cut }.project((400.0, 400.0)).is_none());
    }

    #[test]
    fn only_the_loaded_and_unchanged_test_can_run() {
        let mut wizard = Wizard::new(&Settings::default());
        let cut = TestCut::default();
        wizard.step = WizardStep::Test {
            cut,
            loaded: Some((9, cut)),
            permits_motion: true,
        };
        assert!(test_is_current(cut, Some((9, cut)), true, 9));
        assert!(!test_is_current(cut, Some((9, cut)), true, 10));
        assert!(!test_is_current(TestCut { power: 20.0, ..cut }, Some((9, cut)), true, 9));
        assert!(!test_is_current(cut, None, true, 9));
        assert!(!test_is_current(cut, Some((9, cut)), false, 9));
        wizard.disconnected();
        assert!(matches!(wizard.step, WizardStep::Test { permits_motion: false, .. }));
    }
}
