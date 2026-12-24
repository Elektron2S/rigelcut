//! GUI-independent connection and job lifecycle state.
//!
//! Tracks the controller connection, live status, active job, and SD upload progress,
//! applying [`DevEvent`] transitions and returning [`MachineEffect`] values so callers
//! (GUI or headless) can react without duplicating state-machine logic.

use std::time::Instant;

use crate::device::{self, DevEvent, LogKind, Status};
use crate::discover;
use crate::gcode;
use crate::geom::P;
use crate::joblog::{self, JobStart};
use crate::model::{Checklist, ChecklistEntry};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conn {
    #[default]
    Disconnected,
    Connecting,
    Rehandshaking,
    Connected,
}

impl Conn {
    pub fn is_simulator(&self, port: &str) -> bool {
        *self == Self::Connected && port == device::SIMULATOR
    }

    pub fn can_setup_usb_wifi(&self, port: &str, busy: bool) -> bool {
        *self == Self::Connected && !busy && !self.is_simulator(port) && discover::parse_telnet_url(port).is_none()
    }

    pub fn start_checklist(&self, port: &str, checklist: &Checklist, air_assist_layer: Option<&str>) -> Vec<ChecklistEntry> {
        if self.is_simulator(port) { Vec::new() } else { checklist.entries(air_assist_layer) }
    }
}

pub struct JobRun {
    pub name: String,
    pub done: usize,
    pub total: usize,
    pub started: Instant,
    pub estimate: f64,
    /// Job-history record being built (`None` for Frame).
    pub log: Option<JobStart>,
}

impl JobRun {
    pub fn new(name: impl Into<String>, total: usize, estimate: f64, log: Option<JobStart>) -> Self {
        Self { name: name.into(), done: 0, total, started: Instant::now(), estimate, log }
    }

    pub fn fraction(&self) -> f32 {
        if self.total > 0 { self.done as f32 / self.total as f32 } else { 0.0 }
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

pub fn completion_message(name: &str, timing: Option<(f64, f64)>) -> String {
    match timing {
        Some((elapsed, estimate)) => format!("{name} complete — actual {}, estimated {}", gcode::fmt_duration(elapsed), gcode::fmt_duration(estimate)),
        None => format!("{name} complete"),
    }
}

pub struct JobCompletion {
    pub name: String,
    pub ok: bool,
    pub acked: usize,
    pub raw_msg: String,
    pub message: String,
    pub last_pos: Option<P>,
    pub log_result: String,
    pub job: Option<JobRun>,
}

/// Caller-observable outcome of a [`MachineState`] transition.
pub enum MachineEffect {
    None,
    Connecting { port: String },
    Connected { banner: String, port: String },
    Rehandshaking,
    Disconnected { error: Option<String>, aborted_job: Option<JobRun> },
    Log(LogKind, String),
    JobFinished(JobCompletion),
    WorkerStopped { message: &'static str, aborted_job: Option<JobRun> },
}

#[derive(Default)]
pub struct MachineState {
    conn: Conn,
    status: Option<Status>,
    job: Option<JobRun>,
    upload: Option<(usize, usize)>,
    conn_port: String,
    detected_baud: Option<u32>,
}

impl MachineState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn conn(&self) -> Conn {
        self.conn
    }

    pub fn is_connected(&self) -> bool {
        self.conn == Conn::Connected
    }

    pub fn is_connecting(&self) -> bool {
        self.conn == Conn::Connecting
    }

    pub fn is_disconnected(&self) -> bool {
        self.conn == Conn::Disconnected
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn can_start_job(&self) -> bool {
        self.is_connected() && !self.is_busy() && self.state_str() == Some("Idle")
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn state_str(&self) -> Option<&str> {
        self.status.as_ref().map(|s| s.state.as_str())
    }

    pub fn is_alarm(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.state.starts_with("Alarm"))
    }

    pub fn is_held(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.state.starts_with("Hold"))
    }

    pub fn job(&self) -> Option<&JobRun> {
        self.job.as_ref()
    }

    pub fn upload(&self) -> Option<(usize, usize)> {
        self.upload
    }

    pub fn conn_port(&self) -> &str {
        &self.conn_port
    }

    pub fn detected_baud(&self) -> Option<u32> {
        if self.conn == Conn::Disconnected { None } else { self.detected_baud }
    }

    pub fn over_wifi(&self, configured_port: &str) -> bool {
        let port = if self.conn == Conn::Disconnected { configured_port } else { &self.conn_port };
        discover::parse_telnet_url(port).is_some()
    }

    pub fn connection_label(&self, configured_port: &str, sd_upload: bool) -> &'static str {
        if self.conn_port == device::SIMULATOR {
            "Simulator"
        } else if self.over_wifi(configured_port) {
            if sd_upload { "SD" } else { "WiFi" }
        } else {
            "USB"
        }
    }

    pub fn can_setup_usb_wifi(&self) -> bool {
        self.conn.can_setup_usb_wifi(&self.conn_port, self.is_busy())
    }

    pub fn start_checklist(&self, checklist: &Checklist, air_assist_layer: Option<&str>) -> Vec<ChecklistEntry> {
        self.conn.start_checklist(&self.conn_port, checklist, air_assist_layer)
    }

    pub fn begin_job(&mut self, job: JobRun) {
        self.job = Some(job);
    }

    pub fn begin_sd_job(&mut self, job: JobRun) {
        self.upload = None;
        self.job = Some(job);
    }

    pub fn take_job(&mut self) -> Option<JobRun> {
        self.job.take()
    }

    pub fn apply_event(&mut self, ev: DevEvent) -> MachineEffect {
        match ev {
            DevEvent::Connecting(port) => {
                self.conn = Conn::Connecting;
                self.conn_port = port.clone();
                self.detected_baud = None;
                MachineEffect::Connecting { port }
            }
            DevEvent::Connected(banner) => {
                self.conn = Conn::Connected;
                MachineEffect::Connected { banner, port: self.conn_port.clone() }
            }
            DevEvent::Rehandshaking => {
                self.conn = Conn::Rehandshaking;
                self.status = None;
                MachineEffect::Rehandshaking
            }
            DevEvent::Disconnected(error) => {
                self.conn = Conn::Disconnected;
                self.status = None;
                self.upload = None;
                let aborted_job = self.job.take();
                MachineEffect::Disconnected { error, aborted_job }
            }
            DevEvent::Log(kind, msg) => MachineEffect::Log(kind, msg),
            DevEvent::Status(status) => {
                if self.conn == Conn::Rehandshaking {
                    self.conn = Conn::Connected;
                }
                self.status = Some(status);
                MachineEffect::None
            }
            DevEvent::BaudDetected(baud) => {
                self.detected_baud = Some(baud);
                MachineEffect::None
            }
            DevEvent::Upload { sent, total } => {
                self.upload = (sent < total).then_some((sent, total));
                if sent >= total
                    && let Some(job) = &mut self.job
                {
                    job.started = Instant::now();
                }
                MachineEffect::None
            }
            DevEvent::Progress { done, total } => {
                if let Some(job) = &mut self.job {
                    job.done = done;
                    job.total = total;
                }
                MachineEffect::None
            }
            DevEvent::JobFinished { ok, msg } => {
                self.upload = None;
                let job = self.job.take();
                let (name, acked) = job.as_ref().map(|j| (j.name.clone(), j.done)).unwrap_or_default();
                let last_pos = self.status.as_ref().map(|s| s.wpos());
                let message = match job.as_ref() {
                    Some(j) if ok => completion_message(&name, j.log.as_ref().map(|_| (j.elapsed_secs(), j.estimate))),
                    Some(_) => format!("{name}: {msg}"),
                    None => msg.clone(),
                };
                let log_result = joblog::map_result(ok, &msg);
                MachineEffect::JobFinished(JobCompletion {
                    name,
                    ok,
                    acked,
                    raw_msg: msg,
                    message,
                    last_pos,
                    log_result,
                    job,
                })
            }
        }
    }

    pub fn worker_disconnected(&mut self) -> MachineEffect {
        if self.conn == Conn::Disconnected {
            return MachineEffect::None;
        }
        self.conn = Conn::Disconnected;
        self.status = None;
        self.upload = None;
        let aborted_job = self.job.take();
        MachineEffect::WorkerStopped {
            message: "Connection worker stopped unexpectedly; restart RigelCut",
            aborted_job,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulator_skips_checklist_and_usb_wifi_setup() {
        let conn = Conn::Connected;
        let checklist = Checklist::default();
        let serial = "/dev/ttyUSB0";
        let wifi = "telnet://fluidnc.local:23";

        assert!(conn.start_checklist(device::SIMULATOR, &checklist, None).is_empty());
        assert!(!conn.can_setup_usb_wifi(device::SIMULATOR, false));
        assert!(!conn.start_checklist(serial, &checklist, None).is_empty());
        assert!(!conn.start_checklist(wifi, &checklist, None).is_empty());
        assert!(conn.can_setup_usb_wifi(serial, false));
        assert!(!conn.can_setup_usb_wifi(serial, true));
        assert!(!conn.can_setup_usb_wifi(wifi, false));
        assert!(!Conn::Disconnected.can_setup_usb_wifi(serial, false));
        assert!(!Conn::Connecting.is_simulator(device::SIMULATOR));
    }

    #[test]
    fn completion_message_includes_actual_and_estimated_times() {
        assert_eq!(completion_message("Job", Some((64.0, 61.0))), "Job complete — actual 1m 04s, estimated 1m 01s");
        assert_eq!(completion_message("Frame", None), "Frame complete");
    }

    #[test]
    fn connection_and_job_lifecycle_transitions() {
        let mut st = MachineState::new();
        assert!(st.is_disconnected());
        assert!(!st.is_busy());
        assert_eq!(st.detected_baud(), None);

        assert!(matches!(
            st.apply_event(DevEvent::Connecting("/dev/ttyUSB0".into())),
            MachineEffect::Connecting { ref port } if port == "/dev/ttyUSB0"
        ));
        assert!(st.is_connecting());
        assert_eq!(st.conn_port(), "/dev/ttyUSB0");

        st.apply_event(DevEvent::BaudDetected(115_200));
        assert_eq!(st.detected_baud(), Some(115_200));

        assert!(matches!(
            st.apply_event(DevEvent::Connected("Grbl 3.7".into())),
            MachineEffect::Connected { ref banner, ref port } if banner == "Grbl 3.7" && port == "/dev/ttyUSB0"
        ));
        assert!(st.is_connected());
        assert!(st.can_setup_usb_wifi());

        let status = Status { state: "Run".into(), mpos: [12.0, 34.0, 0.0], ..Default::default() };
        st.apply_event(DevEvent::Status(status));
        assert_eq!(st.state_str(), Some("Run"));
        assert!(!st.is_alarm());
        assert!(!st.is_held());

        st.begin_sd_job(JobRun::new("SD job", 1000, 45.0, None));
        assert!(st.is_busy());
        assert!(!st.can_setup_usb_wifi());

        st.apply_event(DevEvent::Upload { sent: 512, total: 1024 });
        assert_eq!(st.upload(), Some((512, 1024)));
        st.apply_event(DevEvent::Upload { sent: 1024, total: 1024 });
        assert_eq!(st.upload(), None);

        st.apply_event(DevEvent::Progress { done: 250, total: 1000 });
        assert_eq!(st.job().unwrap().done, 250);
        assert!((st.job().unwrap().fraction() - 0.25).abs() < 1e-6);

        let effect = st.apply_event(DevEvent::JobFinished { ok: false, msg: "Stopped".into() });
        let MachineEffect::JobFinished(done) = effect else { panic!("expected JobFinished") };
        assert!(!done.ok);
        assert_eq!(done.name, "SD job");
        assert_eq!(done.acked, 250);
        assert_eq!(done.message, "SD job: Stopped");
        assert_eq!(done.last_pos, Some(P::new(12.0, 34.0)));
        assert!(!st.is_busy());
    }

    #[test]
    fn disconnect_and_worker_stop_clear_active_state() {
        let mut st = MachineState::new();
        st.apply_event(DevEvent::Connecting("telnet://192.168.1.5:23".into()));
        st.apply_event(DevEvent::Connected("FluidNC".into()));
        st.apply_event(DevEvent::BaudDetected(115_200));
        assert!(st.over_wifi("/dev/ttyUSB0"));
        assert_eq!(st.connection_label("/dev/ttyUSB0", true), "SD");
        assert_eq!(st.connection_label("/dev/ttyUSB0", false), "WiFi");

        st.begin_job(JobRun::new("Job", 10, 5.0, None));
        st.apply_event(DevEvent::Upload { sent: 10, total: 100 });
        let effect = st.apply_event(DevEvent::Disconnected(Some("link lost".into())));
        let MachineEffect::Disconnected { error, aborted_job } = effect else { panic!("expected Disconnected") };
        assert_eq!(error.as_deref(), Some("link lost"));
        assert_eq!(aborted_job.unwrap().name, "Job");
        assert!(st.is_disconnected());
        assert!(st.status().is_none());
        assert!(st.upload().is_none());
        assert_eq!(st.detected_baud(), None);

        // Worker disconnect when already disconnected is a no-op.
        assert!(matches!(st.worker_disconnected(), MachineEffect::None));

        // Worker disconnect while connected resets state and reports an error.
        st.apply_event(DevEvent::Connecting(device::SIMULATOR.into()));
        st.apply_event(DevEvent::Connected("Sim".into()));
        assert_eq!(st.connection_label("", false), "Simulator");
        st.begin_job(JobRun::new("Frame", 4, 0.0, None));
        assert!(matches!(st.worker_disconnected(), MachineEffect::WorkerStopped { .. }));
        assert!(st.is_disconnected());
        assert!(!st.is_busy());
    }
}
