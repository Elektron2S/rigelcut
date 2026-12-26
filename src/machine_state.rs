//! GUI-independent connection and job lifecycle state.
//!
//! Tracks the controller connection, live status, active job, and SD upload progress,
//! applying [`DevEvent`] transitions and returning [`MachineEffect`] values so callers
//! (GUI or headless) can react without duplicating state-machine logic.

use std::time::{Duration, Instant};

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

    fn stream_eta(&self, elapsed: f64, first_ack: Option<(usize, f64)>) -> Option<f64> {
        // Acknowledged lines can still be executing in the planner.
        if self.total == 0 || self.done >= self.total {
            return None;
        }
        // Don't count the initial burst of acknowledgments as sustained throughput.
        if let Some((done, at)) = first_ack {
            let observed = self.done.saturating_sub(done) as f64;
            let duration = elapsed - at;
            if observed / self.total as f64 >= 0.01 && duration >= 1.0 {
                return Some(duration * (self.total - self.done) as f64 / observed);
            }
        }
        let remaining = self.estimate - elapsed;
        (remaining.is_finite() && remaining > 0.0).then_some(remaining)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PlannerFill {
    pub used: u32,
    pub capacity: u32,
    pub starved: bool,
}

pub struct StreamTelemetry {
    pub feed: Option<f64>,
    pub planner: Option<PlannerFill>,
    pub eta: Option<f64>,
}

#[derive(Default)]
struct StreamTiming {
    first_ack: Option<(usize, f64)>,
    pause_started: Option<Instant>,
    paused: Duration,
}

impl StreamTiming {
    fn update_hold(&mut self, held: bool, now: Instant) {
        if held {
            self.pause_started.get_or_insert(now);
        } else if let Some(started) = self.pause_started.take() {
            self.paused += now.saturating_duration_since(started);
        }
    }

    fn active_elapsed(&self, job: &JobRun, now: Instant) -> f64 {
        self.pause_started.unwrap_or(now).saturating_duration_since(job.started).saturating_sub(self.paused).as_secs_f64()
    }

    fn record_progress(&mut self, job: &JobRun, now: Instant) {
        if job.done > 0 && job.done < job.total && self.first_ack.is_none() {
            self.first_ack = Some((job.done, self.active_elapsed(job, now)));
        }
    }

    fn eta(&self, job: &JobRun, now: Instant) -> Option<f64> {
        if self.pause_started.is_some() { None } else { job.stream_eta(self.active_elapsed(job, now), self.first_ack) }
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
    planner_cap: u32,
    job: Option<JobRun>,
    stream_timing: Option<StreamTiming>,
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

    pub fn stream_telemetry(&self) -> Option<StreamTelemetry> {
        let job = self.job.as_ref()?;
        let timing = self.stream_timing.as_ref()?;
        let feed = self.status.as_ref().map(|s| s.feed).filter(|f| f.is_finite() && *f >= 0.0);
        let planner = self.status.as_ref().and_then(|s| {
            let avail = s.buf_planner?;
            let capacity = self.planner_cap;
            if capacity == 0 {
                return None;
            }
            let used = capacity.saturating_sub(avail);
            let starved = s.state == "Run" && job.fraction() < 0.95 && job.done < job.total && used <= capacity / 5;
            Some(PlannerFill { used, capacity, starved })
        });
        let eta = if self.is_held() { None } else { timing.eta(job, Instant::now()) };
        Some(StreamTelemetry { feed, planner, eta })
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
        self.stream_timing = Some(StreamTiming::default());
    }

    pub fn begin_frame(&mut self, job: JobRun) {
        self.job = Some(job);
        self.stream_timing = None;
    }

    pub fn begin_sd_job(&mut self, job: JobRun) {
        self.upload = None;
        self.job = Some(job);
        self.stream_timing = None;
    }

    pub fn take_job(&mut self) -> Option<JobRun> {
        self.stream_timing = None;
        self.job.take()
    }

    pub fn apply_event(&mut self, ev: DevEvent) -> MachineEffect {
        match ev {
            DevEvent::Connecting(port) => {
                self.conn = Conn::Connecting;
                self.conn_port = port.clone();
                self.detected_baud = None;
                self.planner_cap = 0;
                MachineEffect::Connecting { port }
            }
            DevEvent::Connected(banner) => {
                self.conn = Conn::Connected;
                MachineEffect::Connected { banner, port: self.conn_port.clone() }
            }
            DevEvent::Rehandshaking => {
                self.conn = Conn::Rehandshaking;
                self.status = None;
                self.planner_cap = 0;
                MachineEffect::Rehandshaking
            }
            DevEvent::Disconnected(error) => {
                self.conn = Conn::Disconnected;
                self.status = None;
                self.planner_cap = 0;
                self.upload = None;
                let aborted_job = self.take_job();
                MachineEffect::Disconnected { error, aborted_job }
            }
            DevEvent::Log(kind, msg) => MachineEffect::Log(kind, msg),
            DevEvent::Status(status) => {
                if self.conn == Conn::Rehandshaking {
                    self.conn = Conn::Connected;
                }
                if let Some(avail) = status.buf_planner {
                    self.planner_cap = self.planner_cap.max(avail);
                }
                if let Some(timing) = &mut self.stream_timing {
                    timing.update_hold(status.state.starts_with("Hold"), Instant::now());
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
                    if let Some(timing) = &mut self.stream_timing {
                        timing.record_progress(job, Instant::now());
                    }
                }
                MachineEffect::None
            }
            DevEvent::JobFinished { ok, msg } => {
                self.upload = None;
                let job = self.take_job();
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
        self.planner_cap = 0;
        self.upload = None;
        let aborted_job = self.take_job();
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
        st.begin_frame(JobRun::new("Frame", 4, 0.0, None));
        assert!(matches!(st.worker_disconnected(), MachineEffect::WorkerStopped { .. }));
        assert!(st.is_disconnected());
        assert!(!st.is_busy());
    }

    #[test]
    fn stream_telemetry_exposes_planner_fill_and_warns_only_mid_stream() {
        fn status(machine: &mut MachineState, state: &str, avail: Option<u32>) {
            machine.apply_event(DevEvent::Status(Status { state: state.into(), buf_planner: avail, feed: 600.0, ..Default::default() }));
        }

        let mut st = MachineState::new();
        assert!(st.stream_telemetry().is_none());
        st.begin_frame(JobRun::new("Frame", 4, 0.0, None));
        assert!(st.stream_telemetry().is_none());
        st.begin_sd_job(JobRun::new("SD job", 1000, 50.0, None));
        assert!(st.stream_telemetry().is_none());
        st.begin_job(JobRun::new("Job", 100, 50.0, None));
        assert!(st.stream_telemetry().unwrap().feed.is_none());
        status(&mut st, "Run", Some(0));
        assert!(st.stream_telemetry().unwrap().planner.is_none());
        status(&mut st, "Idle", Some(16));
        assert_eq!(st.stream_telemetry().unwrap().planner, Some(PlannerFill { used: 0, capacity: 16, starved: false }));
        status(&mut st, "Run", Some(2));
        let hud = st.stream_telemetry().unwrap();
        assert_eq!(hud.feed, Some(600.0));
        assert_eq!(hud.planner, Some(PlannerFill { used: 14, capacity: 16, starved: false }));
        status(&mut st, "Run", Some(13));
        assert_eq!(st.stream_telemetry().unwrap().planner, Some(PlannerFill { used: 3, capacity: 16, starved: true }));
        status(&mut st, "Hold:0", Some(16));
        let hud = st.stream_telemetry().unwrap();
        assert!(!hud.planner.unwrap().starved);
        assert!(hud.eta.is_none());
        st.apply_event(DevEvent::Progress { done: 96, total: 100 });
        status(&mut st, "Run", Some(15));
        assert!(!st.stream_telemetry().unwrap().planner.unwrap().starved);
        status(&mut st, "Run", None);
        assert!(st.stream_telemetry().unwrap().planner.is_none());
        st.apply_event(DevEvent::Rehandshaking);
        status(&mut st, "Idle", Some(8));
        assert_eq!(st.stream_telemetry().unwrap().planner, Some(PlannerFill { used: 0, capacity: 8, starved: false }));
        st.apply_event(DevEvent::JobFinished { ok: true, msg: "Job complete".into() });
        assert!(st.stream_telemetry().is_none());
    }

    #[test]
    fn stream_eta_uses_ack_rate_with_a_static_startup_fallback() {
        let mut job = JobRun::new("Job", 1000, 120.0, None);
        assert_eq!(job.stream_eta(0.0, None), Some(120.0));
        let first_ack = Some((100, 1.0));
        job.done = 100;
        assert_eq!(job.stream_eta(1.0, first_ack), Some(119.0));
        job.done = 105;
        assert_eq!(job.stream_eta(10.0, first_ack), Some(110.0));
        job.done = 200;
        assert_eq!(job.stream_eta(1.5, first_ack), Some(118.5));
        assert_eq!(job.stream_eta(21.0, first_ack), Some(160.0));
        job.done = 1000;
        assert_eq!(job.stream_eta(80.0, first_ack), None);
        assert_eq!(JobRun::new("Job", 0, 120.0, None).stream_eta(0.0, None), None);
        assert_eq!(JobRun::new("Job", 100, 120.0, None).stream_eta(121.0, None), None);
        assert_eq!(JobRun::new("Job", 100, 0.0, None).stream_eta(0.0, None), None);
        assert_eq!(JobRun::new("Job", 100, f64::NAN, None).stream_eta(0.0, None), None);
    }

    #[test]
    fn stream_eta_excludes_hold_duration_after_resume() {
        let mut job = JobRun::new("Job", 1000, 120.0, None);
        let start = job.started;
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut timing = StreamTiming::default();

        timing.update_hold(true, at(10));
        timing.update_hold(true, at(20));
        job.done = 100;
        timing.record_progress(&job, at(60));
        assert_eq!(timing.eta(&job, at(60)), None);
        timing.update_hold(false, at(70));
        assert_eq!(timing.eta(&job, at(70)), Some(110.0));

        job.done = 200;
        assert_eq!(timing.eta(&job, at(90)), Some(160.0));
        timing.update_hold(true, at(90));
        timing.update_hold(false, at(150));
        assert_eq!(timing.eta(&job, at(150)), Some(160.0));
    }
}
