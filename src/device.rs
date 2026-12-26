//! FluidNC / GRBL connection running on its own thread.
//!
//! Streaming uses GRBL character counting: lines are sent while the bytes
//! still un-acknowledged fit in the controller's RX buffer.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;
#[cfg(target_family = "wasm")]
use web_time::Instant;

use crate::discover::parse_telnet_url;
use crate::gcode::command_line;
use crate::geom::P;

pub const SIMULATOR: &str = "Simulator";
const RX_BUFFER: usize = 127;
const STATUS_INTERVAL: Duration = Duration::from_millis(200);
const TCP_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Longest line accepted from the controller. GRBL lines are < 256 bytes and
/// FluidNC JSON replies a few kB; anything longer is noise (wrong baud rate,
/// binary data) and is dropped instead of growing the buffer without bound.
const MAX_RX_LINE: usize = 64 * 1024;

/// `baud` value meaning "detect the baud rate automatically".
pub const BAUD_AUTO: u32 = 0;
/// Baud rates offered in the UI (besides Auto).
pub const BAUD_RATES: &[u32] = &[9600, 19200, 38400, 57600, 115200, 230400, 250000, 460800, 500000, 921600, 1000000, 2000000];
/// Order tried by auto-detection: FluidNC/GRBL default first, then the common fast
/// rates, then the slow ones.
const AUTO_BAUD_ORDER: &[u32] = &[115200, 250000, 230400, 460800, 500000, 921600, 1000000, 2000000, 57600, 38400, 19200, 9600];
/// Auto-detection: how long to wait for an answer to `?` before trying the next rate.
const AUTO_BAUD_WAIT: Duration = Duration::from_millis(700);
/// How long to hold back G-code after a soft reset while waiting for the controller's banner.
const RESET_BANNER_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum DevCmd {
    Connect { port: String, baud: u32 },
    /// Attach an already-open transport managed by the caller's platform.
    ConnectTransport { name: String, transport: Box<dyn Transport> },
    Disconnect,
    /// A single line from the console / buttons.
    Line(String),
    /// Real-time byte (`?`, `!`, `~`, 0x18, 0x85 …).
    Realtime(u8),
    StartJob { name: String, lines: Vec<String> },
    /// Feed hold, then soft reset once stopped.
    Stop,
    /// WiFi only: upload the job to the SD card over HTTP, then `$SD/Run` it.
    UploadAndRun { name: String, gcode: String, http_port: u16 },
    /// Internal: progress or completion of a specific upload.
    UploadUpdate { token: Arc<()>, update: UploadUpdate },
}

#[derive(Debug)]
pub enum UploadUpdate {
    Progress { sent: usize, total: usize },
    Finished(Result<String, String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    Sent,
    Recv,
    Info,
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub state: String,
    pub mpos: [f64; 3],
    pub wco: [f64; 3],
    pub feed: f64,
    pub spindle: f64,
    pub buf_planner: Option<u32>,
    pub buf_rx: Option<u32>,
    /// Coordinates in this report, without substituting zeros for unknown positions.
    pub checkpoint_wpos: Option<[f64; 2]>,
    pub checkpoint_mpos: Option<[f64; 3]>,
    /// A valid work offset was reported on the current connection.
    pub has_wco: bool,
    /// Exact streamed-job acknowledgment count when this report was received.
    pub stream_acked: Option<usize>,
    /// Percent complete of a file running from SD (`|SD:12.34,/job.gcode`).
    pub sd_progress: Option<f64>,
    /// The report carries an `SD:` field, i.e. a file job is active on the controller
    /// (FluidNC also sends `SD: <name>: Sent` between end of file and job end).
    pub sd_active: bool,
}

impl Status {
    pub fn wpos(&self) -> P {
        P::new(self.mpos[0] - self.wco[0], self.mpos[1] - self.wco[1])
    }
}

#[derive(Debug)]
pub enum DevEvent {
    Connecting(String),
    Connected(String),
    Rehandshaking,
    Disconnected(Option<String>),
    Log(LogKind, String),
    Status(Status),
    Progress { done: usize, total: usize },
    /// Bytes uploaded to the SD card so far.
    Upload { sent: usize, total: usize },
    JobFinished { ok: bool, msg: String },
    /// Auto-detection found the controller at this baud rate.
    BaudDetected(u32),
}

/// Parse a `<State|MPos:..|FS:..|WCO:..>` report, updating `st`.
pub fn parse_status(line: &str, st: &mut Status) -> bool {
    let Some(inner) = line.strip_prefix('<').and_then(|l| l.strip_suffix('>')) else { return false };
    let mut parts = inner.split('|');
    st.state = parts.next().unwrap_or("").to_string();
    let triple = |v: &str| {
        let mut a = [0.0; 3];
        let mut known = true;
        let mut axes = 0;
        for (i, x) in v.split(',').take(3).enumerate() {
            let value = x.parse::<f64>();
            known &= value.as_ref().is_ok_and(|axis| axis.is_finite());
            a[i] = value.unwrap_or(0.0);
            axes += 1;
        }
        (a, (known && axes >= 2).then_some(a))
    };
    let mut wpos = None;
    let mut reported_wpos = None;
    let mut reported_mpos = None;
    st.buf_planner = None;
    st.buf_rx = None;
    st.sd_progress = None;
    st.sd_active = false;
    for p in parts {
        if let Some(v) = p.strip_prefix("SD:") {
            st.sd_active = true;
            st.sd_progress = v.split(',').next().and_then(|x| x.trim().parse().ok());
            continue;
        }
        if let Some(v) = p.strip_prefix("MPos:") {
            (st.mpos, reported_mpos) = triple(v);
        } else if let Some(v) = p.strip_prefix("WPos:") {
            let (pos, reported) = triple(v);
            wpos = Some(pos);
            reported_wpos = reported;
        } else if let Some(v) = p.strip_prefix("WCO:") {
            let (pos, reported) = triple(v);
            st.wco = pos;
            st.has_wco = reported.is_some();
        } else if let Some(v) = p.strip_prefix("FS:") {
            let mut it = v.split(',');
            st.feed = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
            st.spindle = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        } else if let Some(v) = p.strip_prefix("F:") {
            st.feed = v.parse().unwrap_or(0.0);
        } else if let Some(v) = p.strip_prefix("Bf:")
            && let Some((planner, rx)) = v.split_once(',')
            && let (Ok(planner), Ok(rx)) = (planner.parse(), rx.parse())
        {
            st.buf_planner = Some(planner);
            st.buf_rx = Some(rx);
        }
    }
    if let Some(w) = wpos {
        for (i, m) in st.mpos.iter_mut().enumerate() {
            *m = w[i] + st.wco[i];
        }
    }
    st.checkpoint_wpos = reported_wpos.map(|w| [w[0], w[1]]).or_else(|| {
        reported_mpos.filter(|_| st.has_wco).map(|m| [m[0] - st.wco[0], m[1] - st.wco[1]])
    }).filter(|w| w.iter().all(|axis| axis.is_finite()));
    st.checkpoint_mpos = reported_mpos.or_else(|| {
        reported_wpos.filter(|_| st.has_wco).map(|w| std::array::from_fn(|i| w[i] + st.wco[i]))
    }).filter(|m| m.iter().all(|axis| axis.is_finite()));
    true
}

/// Byte stream used by the GRBL worker (USB serial, TCP, or a platform adapter).
pub trait Transport: Send {
    /// Read up to `buf.len()` bytes. Return `Ok(0)` when no data is available,
    /// or an error when the connection closes. Do not block indefinitely.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Write the complete slice or report a connection error.
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
    /// Change the line speed without reopening (serial only).
    fn set_baud(&mut self, _baud: u32) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "not a serial port"))
    }
}

impl std::fmt::Debug for dyn Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport").finish_non_exhaustive()
    }
}

#[cfg(feature = "serial")]
struct Serial(Box<dyn serialport::SerialPort>);

#[cfg(feature = "serial")]
impl Transport for Serial {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e),
        }
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)?;
        self.0.flush()
    }
    fn set_baud(&mut self, baud: u32) -> io::Result<()> {
        self.0.set_baud_rate(baud).map_err(io::Error::from)?;
        // Drop anything received at the old rate.
        let _ = self.0.clear(serialport::ClearBuffer::Input);
        Ok(())
    }
}

struct Tcp(TcpStream);

impl Transport for Tcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Ok(0) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, "connection closed by controller")),
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e),
        }
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match self.0.write_all(data) {
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "TCP write timed out"))
            }
            result => result,
        }
    }
}

fn open_tcp(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}"));
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(4)) {
            Ok(s) => {
                s.set_nodelay(true)?;
                s.set_read_timeout(Some(Duration::from_millis(10)))?;
                s.set_write_timeout(Some(TCP_WRITE_TIMEOUT))?;
                // TCP keepalive is not exposed by std; status polling every 200 ms detects drops instead.
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub fn list_ports() -> Vec<String> {
    #[cfg(feature = "serial")]
    let serial = list_serial_ports();
    #[cfg(not(feature = "serial"))]
    let serial = Vec::new();
    serial.into_iter().chain([SIMULATOR.into()]).collect()
}

#[cfg(feature = "serial")]
fn list_serial_ports() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    // Prefer stable by-id paths (ttyUSB numbers change between plugs).
    #[cfg(target_os = "linux")]
    if let Ok(rd) = std::fs::read_dir("/dev/serial/by-id") {
        for e in rd.flatten() {
            v.push(e.path().to_string_lossy().into_owned());
        }
    }
    v.sort();
    let mut ports = serialport::available_ports().unwrap_or_default();
    ports.retain(supported_serial_port);
    ports.sort_by(|a, b| serial_port_priority(a).cmp(&serial_port_priority(b)).then_with(|| a.port_name.cmp(&b.port_name)));
    for p in ports {
        if !v.contains(&p.port_name) {
            v.push(p.port_name);
        }
    }
    v
}

#[cfg(feature = "serial")]
fn supported_serial_port(port: &serialport::SerialPortInfo) -> bool {
    if cfg!(target_os = "linux") {
        matches!(port.port_type, serialport::SerialPortType::UsbPort(_)) || !port.port_name.starts_with("/dev/ttyS")
    } else if cfg!(target_os = "macos") {
        port.port_name.starts_with("/dev/cu.")
    } else if cfg!(windows) {
        port.port_name.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("COM"))
            && port.port_name[3..].parse::<u32>().is_ok_and(|n| n > 0)
    } else {
        true
    }
}

#[cfg(feature = "serial")]
fn serial_port_priority(port: &serialport::SerialPortInfo) -> u8 {
    if cfg!(windows) {
        match &port.port_type {
            serialport::SerialPortType::UsbPort(info) if (info.vid, info.pid) == (0x1a86, 0x7523) => 0,
            serialport::SerialPortType::UsbPort(_) => 1,
            _ => 2,
        }
    } else {
        0
    }
}

#[derive(PartialEq)]
enum LinkState {
    /// Waiting for the boot banner (opening the port may reboot the ESP32).
    Booting { since: Instant, last_rx: Instant, probe_sent: bool },
    /// Waiting for a status reply after a controller reset interrupted the job.
    Rehandshaking { probe_sent: bool },
    Ready,
}

/// Baud-rate auto-detection in progress: the port is open at `AUTO_BAUD_ORDER[idx]`.
struct AutoBaud {
    idx: usize,
    /// When `?` was sent at the current rate (None: still waiting for boot output to settle).
    probe_at: Option<Instant>,
}

struct Pending {
    len: usize,
    job_line: Option<String>,
}

struct Worker {
    tx: Sender<DevEvent>,
    repaint: std::sync::Arc<dyn Fn() + Send + Sync>,
    port: Option<Box<dyn Transport>>,
    link: LinkState,
    rx_line: Vec<u8>,
    /// An over-long line was dropped: ignore bytes up to the next newline.
    rx_discard: bool,
    in_flight: VecDeque<Pending>,
    in_flight_bytes: usize,
    manual: VecDeque<String>,
    job: VecDeque<String>,
    job_total: usize,
    job_done: usize,
    job_active: bool,
    job_rejection: Option<String>,
    status: Status,
    last_poll: Instant,
    stop_at: Option<Instant>,
    /// Set by a soft reset until the controller's banner comes back (or the deadline passes), so
    /// a job started right after Stop is not streamed into the reset and its banner.
    reset_until: Option<Instant>,
    self_tx: Sender<DevCmd>,
    /// Host name when connected over WiFi (telnet).
    host: Option<String>,
    sd_job: bool,
    /// A status report has shown the SD file job running on the controller.
    sd_seen: bool,
    upload: Option<PendingUpload>,
    auto_baud: Option<AutoBaud>,
}

enum PendingUpload {
    Uploading(Arc<()>),
    Stopping,
}

impl Worker {
    fn emit(&self, e: DevEvent) {
        let _ = self.tx.send(e);
        (self.repaint)();
    }
    fn log(&self, k: LogKind, s: impl Into<String>) {
        self.emit(DevEvent::Log(k, s.into()));
    }

    fn disconnect(&mut self, err: Option<String>) {
        self.finish_upload("Disconnected during upload");
        self.host = None;
        self.stop_at = None;
        if self.port.take().is_some() {
            if self.job_active {
                let msg = if err.is_some() { "connection lost" } else { "Disconnected" };
                self.finish_job(false, msg.into());
            }
            self.emit(DevEvent::Disconnected(err));
        }
        self.stop_at = None;
        self.reset_queues();
    }

    fn reset_queues(&mut self) {
        self.in_flight.clear();
        self.in_flight_bytes = 0;
        self.manual.clear();
        self.job.clear();
        self.rx_line.clear();
        self.rx_discard = false;
        self.stop_at = None;
        self.reset_until = None;
    }

    fn finish_job(&mut self, ok: bool, msg: String) {
        if !self.sd_job {
            // Progress is throttled while streaming; send the exact `ok` count so an
            // interrupted job can be resumed from the right line.
            self.emit(DevEvent::Progress { done: self.job_done, total: self.job_total });
        }
        self.job_active = false;
        self.sd_job = false;
        self.sd_seen = false;
        self.job.clear();
        let msg = self.job_rejection.take().unwrap_or(msg);
        self.emit(DevEvent::JobFinished { ok, msg });
    }

    fn finish_upload(&mut self, msg: &str) {
        if self.upload.take().is_some() {
            self.emit(DevEvent::JobFinished { ok: false, msg: msg.into() });
        }
    }

    fn write(&mut self, data: &[u8]) {
        let r = match self.port.as_mut() {
            Some(p) => p.write_all(data),
            None => return,
        };
        if let Err(e) = r {
            self.disconnect(Some(format!("write failed: {e}")));
        }
    }

    fn connect(&mut self, port: &str, baud: u32) {
        self.begin_connect(port);
        let t: Box<dyn Transport> = if port == SIMULATOR {
            Box::new(Simulator::new())
        } else if let Some((host, tport)) = parse_telnet_url(port) {
            match open_tcp(&host, tport) {
                Ok(s) => {
                    self.host = Some(host);
                    Box::new(Tcp(s))
                }
                Err(e) => {
                    self.emit(DevEvent::Disconnected(Some(format!("{port}: {e}"))));
                    return;
                }
            }
        } else {
            match self.open_serial(port, baud) {
                Ok(t) => t,
                Err(e) => {
                    self.emit(DevEvent::Disconnected(Some(format!("{port}: {e}"))));
                    return;
                }
            }
        };
        self.attach_transport(port, t);
    }

    fn begin_connect(&mut self, port: &str) {
        self.disconnect(None);
        self.emit(DevEvent::Connecting(port.to_string()));
        self.auto_baud = None;
    }

    #[cfg(feature = "serial")]
    fn open_serial(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Transport>> {
        let auto = baud == BAUD_AUTO;
        let rate = if auto { AUTO_BAUD_ORDER[0] } else { baud };
        let mut p = serialport::new(port, rate).timeout(Duration::from_millis(10)).open()?;
        let _ = p.write_data_terminal_ready(false);
        let _ = p.write_request_to_send(false);
        if auto {
            self.auto_baud = Some(AutoBaud { idx: 0, probe_at: None });
            self.log(LogKind::Info, format!("Detecting baud rate, trying {rate}…"));
        }
        Ok(Box::new(Serial(p)))
    }

    #[cfg(not(feature = "serial"))]
    fn open_serial(&mut self, _port: &str, _baud: u32) -> io::Result<Box<dyn Transport>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "built-in serial support requires the serial feature"))
    }

    fn attach_transport(&mut self, port: &str, transport: Box<dyn Transport>) {
        self.port = Some(transport);
        self.status = Status::default();
        let now = Instant::now();
        self.link = LinkState::Booting { since: now, last_rx: now, probe_sent: false };
        self.log(LogKind::Info, format!("Opened {port}, waiting for controller…"));
    }

    fn handle_line(&mut self, line: String) {
        if line.is_empty() {
            return;
        }
        if matches!(self.link, LinkState::Rehandshaking { probe_sent: false }) && line.starts_with('<') {
            return;
        }
        if parse_status(&line, &mut self.status) {
            match self.link {
                LinkState::Booting { .. } => {
                    self.link_ready();
                    self.emit(DevEvent::Connected(format!("controller answered ({})", self.status.state)));
                }
                LinkState::Rehandshaking { .. } => self.link_ready(),
                LinkState::Ready => {}
            }
            if self.sd_job
                && let Some(p) = self.status.sd_progress
            {
                self.emit(DevEvent::Progress { done: (p * 10.0) as usize, total: 1000 });
            }
            if self.job_active && self.sd_job && self.status.sd_active && self.job.is_empty() {
                self.sd_seen = true;
            }
            self.status.stream_acked = (self.job_active && !self.sd_job).then_some(self.job_done);
            self.emit(DevEvent::Status(self.status.clone()));
            if let Some(t) = self.stop_at
                && (self.status.state.starts_with("Hold:0") || Instant::now() > t)
            {
                self.stop_at = None;
                self.soft_reset();
            }
            // A streamed move can still be in the planner after its acknowledgment, unless the controller is checking syntax only.
            if self.job_active
                && !self.sd_job
                && self.stop_at.is_none()
                && self.job_done == self.job_total
                && matches!(self.status.state.as_str(), "Idle" | "Check")
            {
                self.finish_job(true, "Job complete".into());
            }
            // The `ok` for `$SD/Run` should mark the end of an SD job, but it does not always
            // reach us (firmware differences, other channels), so also finish once the file
            // job has left the status report and the machine is idle.
            if self.job_active
                && self.sd_job
                && self.sd_seen
                && self.stop_at.is_none()
                && !self.status.sd_active
                && self.status.state == "Idle"
            {
                self.emit(DevEvent::Progress { done: 1000, total: 1000 });
                self.finish_job(true, "Job complete".into());
            }
            return;
        }
        let is_banner = line.starts_with("Grbl ") || line.starts_with("FluidNC ") || line.starts_with("[MSG:INFO: FluidNC v");
        let is_reset_message = line.strip_prefix("[MSG:").and_then(|msg| msg.strip_suffix(']')).is_some_and(|msg| {
            let msg = msg.strip_prefix("INFO:").or_else(|| msg.strip_prefix("ERR:")).unwrap_or(msg);
            msg.trim_start().starts_with("Reset")
        });
        if matches!(self.link, LinkState::Booting { .. }) && (is_banner || line.contains("FluidNC")) {
            self.link_ready();
            self.emit(DevEvent::Connected(line.clone()));
        } else if is_banner && self.reset_until.take().is_some() {
            // The banner of our own soft reset: anything still in flight was dropped by it.
            self.in_flight.clear();
            self.in_flight_bytes = 0;
        } else if is_banner || is_reset_message {
            if self.job_active && matches!(self.link, LinkState::Ready) {
                self.link = LinkState::Rehandshaking { probe_sent: false };
                self.reset_queues();
                self.stop_at = None;
                self.status = Status::default();
                self.emit(DevEvent::Rehandshaking);
                self.finish_job(false, "Controller reset during the job. Wait for the controller to respond before starting again.".into());
            } else if matches!(self.link, LinkState::Rehandshaking { .. }) {
                self.link = LinkState::Rehandshaking { probe_sent: false };
            } else if is_banner && matches!(self.link, LinkState::Ready) {
                self.in_flight.clear();
                self.in_flight_bytes = 0;
            }
        }
        if self.auto_baud.is_some() {
            // Still detecting the baud rate: whatever else arrives is line noise.
            return;
        }
        if line == "ok" || line.starts_with("error") {
            let p = self.in_flight.pop_front();
            if let Some(p) = &p {
                // Invariant: in_flight_bytes == sum of in_flight lens (both are always cleared
                // together), so this never underflows; saturate anyway rather than panic.
                self.in_flight_bytes = self.in_flight_bytes.saturating_sub(p.len);
            }
            if let Some(command) = p.and_then(|p| p.job_line) {
                if !self.job_active || self.job_rejection.is_some() {
                    return;
                }
                if line != "ok" {
                    if self.sd_job {
                        self.log(LogKind::Error, format!("{line} (job line 1)"));
                        self.finish_job(false, format!("Job finished with errors ({line})"));
                    } else {
                        let msg = format!("Controller rejected job line {}: {command} ({line})", self.job_done + 1);
                        self.log(LogKind::Error, msg.clone());
                        self.job_rejection = Some(msg);
                        if self.stop_at.is_none() {
                            self.begin_stop();
                        }
                    }
                    return;
                }
                self.job_done += 1;
                if self.job_done.is_multiple_of(20) || self.job_done == self.job_total {
                    self.emit(DevEvent::Progress { done: self.job_done, total: self.job_total });
                }
                if self.sd_job {
                    self.finish_job(true, "Job complete".into());
                }
                return;
            }
            if line.starts_with("error") {
                self.log(LogKind::Error, line);
            } else {
                self.log(LogKind::Recv, line);
            }
            return;
        }
        let kind = if line.starts_with("ALARM") || line.contains("MSG:ERR") { LogKind::Error } else { LogKind::Recv };
        if kind == LogKind::Error && self.job_active && line.starts_with("ALARM") {
            self.finish_job(false, line.clone());
        }
        self.log(kind, line);
    }

    /// The handshake succeeded.
    fn link_ready(&mut self) {
        self.link = LinkState::Ready;
        if let Some(a) = self.auto_baud.take() {
            let rate = AUTO_BAUD_ORDER[a.idx];
            self.log(LogKind::Info, format!("Baud rate detected: {rate}"));
            self.emit(DevEvent::BaudDetected(rate));
        }
    }

    /// Auto-detection: no answer at the current rate, switch to the next one.
    /// Returns false (after disconnecting) when every rate has been tried.
    fn next_auto_baud(&mut self, now: Instant) -> bool {
        let Some(a) = self.auto_baud.as_mut() else { return false };
        a.idx += 1;
        let Some(&rate) = AUTO_BAUD_ORDER.get(a.idx) else {
            self.auto_baud = None;
            self.disconnect(Some("No answer from the controller at any baud rate – check the cable and that it is powered".into()));
            return false;
        };
        a.probe_at = Some(now);
        self.rx_line.clear();
        self.rx_discard = false;
        let r = self.port.as_mut().map(|p| p.set_baud(rate).and_then(|_| p.write_all(b"\n?")));
        if let Some(Err(e)) = r {
            self.auto_baud = None;
            self.disconnect(Some(format!("could not switch to {rate} baud: {e}")));
            return false;
        }
        self.log(LogKind::Info, format!("Trying {rate} baud…"));
        true
    }

    fn begin_stop(&mut self) {
        self.job.clear();
        self.manual.clear();
        self.write(b"!");
        if self.port.is_some() {
            self.stop_at = Some(Instant::now() + Duration::from_millis(800));
            self.log(LogKind::Info, "Stopping…");
        }
    }

    fn soft_reset(&mut self) {
        self.write(&[0x18]);
        if self.port.is_some() {
            self.reset_until = Some(Instant::now() + RESET_BANNER_WAIT);
        }
        self.in_flight.clear();
        self.in_flight_bytes = 0;
        self.manual.clear();
        if self.job_active {
            self.finish_job(false, "Job stopped".into());
        }
        if matches!(self.upload, Some(PendingUpload::Stopping)) {
            self.finish_upload("Job stopped");
        }
    }

    fn pump(&mut self) {
        if let Some(t) = self.reset_until {
            if Instant::now() < t {
                return;
            }
            self.reset_until = None;
        }
        if !matches!(self.link, LinkState::Ready) || self.stop_at.is_some() {
            return;
        }
        loop {
            let (line, job) = if let Some(l) = self.manual.front() {
                (l.clone(), false)
            } else if let Some(l) = self.job.front() {
                (l.clone(), true)
            } else {
                return;
            };
            let len = line.len() + 1;
            if self.in_flight_bytes + len > RX_BUFFER && !self.in_flight.is_empty() {
                return;
            }
            if job {
                self.job.pop_front();
            } else {
                self.manual.pop_front();
                let shown = match line.split_once('=') {
                    Some((k, _)) if k.to_ascii_lowercase().contains("password") => format!("{k}=********"),
                    _ => line.clone(),
                };
                self.log(LogKind::Sent, shown);
            }
            self.in_flight_bytes += len;
            let mut data = Vec::with_capacity(len);
            data.extend_from_slice(line.as_bytes());
            data.push(b'\n');
            self.in_flight.push_back(Pending { len, job_line: job.then_some(line) });
            self.write(&data);
            if self.port.is_none() {
                return;
            }
        }
    }

    fn command(&mut self, c: DevCmd) {
        if matches!(self.link, LinkState::Rehandshaking { .. }) {
            match &c {
                DevCmd::StartJob { .. } | DevCmd::UploadAndRun { .. } => {
                    self.emit(DevEvent::JobFinished { ok: false, msg: "Controller is still restarting; start again after it responds".into() });
                    return;
                }
                DevCmd::Line(_) => return,
                _ => {}
            }
        }
        match c {
            DevCmd::Connect { port, baud } => self.connect(&port, baud),
            DevCmd::ConnectTransport { name, transport } => {
                self.begin_connect(&name);
                self.attach_transport(&name, transport);
            }
            DevCmd::Disconnect => {
                self.disconnect(None);
            }
            DevCmd::Line(l) => {
                let l = l.trim().to_string();
                if !l.is_empty() && self.port.is_some() {
                    self.manual.push_back(l);
                }
            }
            DevCmd::Realtime(b) => {
                if b == 0x18 {
                    self.log(LogKind::Sent, "[soft reset]");
                    self.soft_reset();
                } else if b != b'~' || self.job_rejection.is_none() {
                    self.write(&[b]);
                }
            }
            DevCmd::StartJob { name, lines } => {
                if self.port.is_none() {
                    self.emit(DevEvent::JobFinished { ok: false, msg: "Not connected".into() });
                    return;
                }
                if self.job_active {
                    self.emit(DevEvent::JobFinished { ok: false, msg: "A job is already running".into() });
                    return;
                }
                let lines: VecDeque<String> = lines
                    .iter()
                    .filter_map(|l| command_line(l).map(str::to_string))
                    .collect();
                self.job_total = lines.len();
                self.job_done = 0;
                self.job = lines;
                self.job_active = true;
                self.log(LogKind::Info, format!("Starting {name} ({} lines)", self.job_total));
                self.emit(DevEvent::Progress { done: 0, total: self.job_total });
            }
            DevCmd::UploadAndRun { name, gcode, http_port } => {
                let Some(host) = self.host.clone() else {
                    self.emit(DevEvent::JobFinished { ok: false, msg: "SD upload needs a WiFi connection".into() });
                    return;
                };
                if self.job_active || self.upload.is_some() {
                    self.emit(DevEvent::JobFinished { ok: false, msg: "A job is already running".into() });
                    return;
                }
                let token = Arc::new(());
                self.upload = Some(PendingUpload::Uploading(token.clone()));
                self.log(LogKind::Info, format!("Uploading {name} ({} kB) to SD card on {host}…", gcode.len() / 1024));
                let tx = self.self_tx.clone();
                let worker_token = token.clone();
                // Builder instead of `thread::spawn`, which panics if the OS refuses a thread.
                let spawned = std::thread::Builder::new().name("sd-upload".into()).spawn(move || {
                    let progress = |sent, total| {
                        let _ = tx.send(DevCmd::UploadUpdate { token: worker_token.clone(), update: UploadUpdate::Progress { sent, total } });
                    };
                    // Always answer, even if the upload code panics.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::upload::sd_upload(&host, http_port, &name, gcode.as_bytes(), &progress)
                    }));
                    let result = match r {
                        Ok(r) => r.map_err(|e| format!("{e:#}")),
                        Err(p) => Err(format!("SD upload crashed: {}", panic_message(&*p))),
                    };
                    let _ = tx.send(DevCmd::UploadUpdate { token: worker_token, update: UploadUpdate::Finished(result) });
                });
                if let Err(e) = spawned {
                    self.command(DevCmd::UploadUpdate { token, update: UploadUpdate::Finished(Err(format!("cannot start SD upload: {e}"))) });
                }
            }
            DevCmd::UploadUpdate { token, update } => {
                if !matches!(&self.upload, Some(PendingUpload::Uploading(active)) if Arc::ptr_eq(active, &token)) {
                    return;
                }
                let result = match update {
                    UploadUpdate::Progress { sent, total } => {
                        self.emit(DevEvent::Upload { sent, total });
                        return;
                    }
                    UploadUpdate::Finished(result) => result,
                };
                let path = match result {
                    Ok(path) => path,
                    Err(e) => {
                        self.log(LogKind::Error, e.clone());
                        self.finish_upload(&e);
                        return;
                    }
                };
                self.upload = None;
                self.log(LogKind::Info, format!("Uploaded; running {path} from SD card"));
                // `$SD/Run` is acknowledged only when the file has finished, so the job is a
                // single line whose `ok` marks completion; progress comes from status reports.
                self.job = VecDeque::from([format!("$SD/Run={path}")]);
                self.job_total = 1;
                self.job_done = 0;
                self.job_active = true;
                self.sd_job = true;
                self.sd_seen = false;
                self.emit(DevEvent::Progress { done: 0, total: 1000 });
            }
            DevCmd::Stop => {
                if self.upload.is_some() {
                    self.upload = Some(PendingUpload::Stopping);
                }
                self.begin_stop();
            }
        }
    }

    /// Split received bytes into lines and handle each one. Never panics on
    /// garbage: bytes are decoded lossily and over-long lines are dropped.
    fn feed_rx(&mut self, data: &[u8]) {
        for &b in data {
            if b == b'\n' {
                if std::mem::take(&mut self.rx_discard) {
                    continue;
                }
                let line = String::from_utf8_lossy(&self.rx_line).trim_end().to_string(); // keep indentation (config dumps)
                self.rx_line.clear();
                self.handle_line(line);
            } else if b != b'\r' && !self.rx_discard {
                if self.rx_line.len() >= MAX_RX_LINE {
                    self.rx_line.clear();
                    self.rx_discard = true;
                    self.log(LogKind::Error, format!("Dropped a line longer than {} kB from the controller", MAX_RX_LINE / 1024));
                    continue;
                }
                self.rx_line.push(b);
            }
        }
    }

    /// The worker loop panicked: stop motion as best we can and tell the UI.
    fn crashed(&mut self, why: &str) {
        if let Some(p) = self.port.as_mut() {
            // Feed hold only (no reset): decelerates without losing position.
            let _ = p.write_all(b"!");
        }
        self.log(LogKind::Error, format!("Connection worker crashed: {why}"));
        self.finish_upload("connection worker crashed");
        if self.job_active {
            self.finish_job(false, "connection worker crashed".into());
        }
        self.port = None;
        self.emit(DevEvent::Disconnected(Some(format!(
            "Connection worker crashed ({why}). Feed hold sent; check the machine, then reconnect."
        ))));
    }

    fn poll_status(&mut self, now: Instant) {
        let due = now.duration_since(self.last_poll) >= STATUS_INTERVAL;
        match &mut self.link {
            LinkState::Ready if due => {}
            LinkState::Rehandshaking { probe_sent } if !*probe_sent => {
                self.rx_line.clear();
                *probe_sent = true;
            }
            LinkState::Rehandshaking { .. } if due => {}
            _ => return,
        }
        self.last_poll = now;
        self.write(b"?");
    }

    fn drain_commands(&mut self, rx: &Receiver<DevCmd>) -> bool {
        loop {
            match rx.try_recv() {
                Ok(c) => self.command(c),
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn run(&mut self, rx: &Receiver<DevCmd>) {
        while self.drain_commands(rx) {
            if self.port.is_none() {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(c) => self.command(c),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => return,
                }
            } else if !self.tick() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn tick(&mut self) -> bool {
        let Some(port) = self.port.as_mut() else { return false };
        let mut buf = [0u8; 1024];
        let n = match port.read(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => 0,
            Err(e) => {
                self.disconnect(Some(format!("read failed: {e}")));
                return false;
            }
        };
        let now = Instant::now();
        if n > 0 {
            if let LinkState::Booting { last_rx, .. } = &mut self.link {
                *last_rx = now;
            }
            // `Read` guarantees n <= buf.len(); clamp anyway for a misbehaving driver.
            self.feed_rx(&buf[..n.min(buf.len())]);
        }
        // Handshake: opening USB serial may reboot the ESP32, so wait for the boot output
        // to go quiet, then ask for a status report (never a reset: a job may be running).
        if let Some(a) = &mut self.auto_baud
            && matches!(self.link, LinkState::Booting { .. })
        {
            // Auto baud: the first rate gets the normal boot wait (opening the port may
            // reboot the ESP32); after that the controller is up, so probe each rate
            // right away and move on if nothing sensible comes back.
            if let LinkState::Booting { since, last_rx, probe_sent } = &mut self.link {
                match a.probe_at {
                    None => {
                        let quiet = now.duration_since(*last_rx) > Duration::from_millis(1500);
                        if quiet || now.duration_since(*since) > Duration::from_secs(6) {
                            *probe_sent = true;
                            a.probe_at = Some(now);
                            let _ = self.port.as_mut().map(|p| p.write_all(b"\n?"));
                        }
                    }
                    Some(t) if now.duration_since(t) > AUTO_BAUD_WAIT => {
                        self.next_auto_baud(now);
                    }
                    Some(_) => {}
                }
            }
        } else if let LinkState::Booting { since, last_rx, probe_sent } = &mut self.link {
            let quiet = if self.host.is_some() { 200 } else { 1500 };
            if !*probe_sent && now.duration_since(*last_rx) > Duration::from_millis(quiet) {
                *probe_sent = true;
                if self.host.is_some() {
                    self.write(b"?");
                } else {
                    let _ = self.port.as_mut().map(|p| p.write_all(b"?"));
                }
            } else if *probe_sent && now.duration_since(*last_rx) > Duration::from_millis(2500) {
                *probe_sent = false;
                *last_rx = now;
            } else if now.duration_since(*since) > Duration::from_secs(12) {
                self.link = LinkState::Ready;
                self.emit(DevEvent::Connected("(no banner received)".into()));
            }
        }
        self.poll_status(now);
        if let Some(t) = self.stop_at
            && now > t + Duration::from_millis(500)
        {
            self.stop_at = None;
            self.soft_reset();
        }
        self.pump();
        n > 0
    }
}

impl Worker {
    fn new(tx: Sender<DevEvent>, repaint: std::sync::Arc<dyn Fn() + Send + Sync>, self_tx: Sender<DevCmd>) -> Self {
        Worker {
            tx,
            repaint,
            port: None,
            link: LinkState::Ready,
            rx_line: Vec::new(),
            rx_discard: false,
            in_flight: VecDeque::new(),
            in_flight_bytes: 0,
            manual: VecDeque::new(),
            job: VecDeque::new(),
            job_total: 0,
            job_done: 0,
            job_active: false,
            job_rejection: None,
            status: Status::default(),
            last_poll: Instant::now(),
            stop_at: None,
            reset_until: None,
            self_tx,
            host: None,
            sd_job: false,
            sd_seen: false,
            upload: None,
            auto_baud: None,
        }
    }
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Run the worker, catching panics at the thread boundary. A panic sends a
/// best-effort feed hold, reports the crash to the UI and starts a fresh worker
/// (disconnected) so the user can reconnect. Returns once the UI hangs up.
fn run_supervised(mut w: Worker, rx: Receiver<DevCmd>) {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    loop {
        // AssertUnwindSafe: after a panic the worker state is only used to send `!`,
        // report the crash and is then replaced.
        let Err(p) = catch_unwind(AssertUnwindSafe(|| w.run(&rx))) else { return };
        let why = panic_message(&*p);
        let _ = catch_unwind(AssertUnwindSafe(|| w.crashed(&why)));
        w = Worker::new(w.tx.clone(), w.repaint.clone(), w.self_tx.clone());
    }
}

/// A GRBL worker driven by the caller's event loop rather than a native thread.
/// Use non-blocking transports with `DevCmd::ConnectTransport`.
pub struct PolledWorker {
    worker: Worker,
    commands: Receiver<DevCmd>,
}

impl PolledWorker {
    /// Create a disconnected worker and its command and event channels.
    pub fn new() -> (Self, Sender<DevCmd>, Receiver<DevEvent>) {
        let (cmd_tx, commands) = std::sync::mpsc::channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let worker = Worker::new(ev_tx, std::sync::Arc::new(|| {}), cmd_tx.clone());
        (Self { worker, commands }, cmd_tx, ev_rx)
    }

    /// Process commands and advance streaming once. With a non-blocking transport,
    /// call regularly while connected, including when no commands are pending.
    pub fn poll(&mut self) {
        self.worker.drain_commands(&self.commands);
        self.worker.tick();
    }
}

/// Start a worker on a native thread. On threadless platforms use [`PolledWorker`].
pub fn spawn(repaint: impl Fn() + Send + Sync + 'static) -> (Sender<DevCmd>, Receiver<DevEvent>) {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let w = Worker::new(ev_tx, std::sync::Arc::new(repaint), cmd_tx.clone());
    // Spawning only fails if the OS is out of threads at startup, before any machine is
    // connected; the app cannot work without this thread, so failing loudly is right.
    std::thread::Builder::new().name("controller".into()).spawn(move || run_supervised(w, cmd_rx)).expect("spawn device thread");
    (cmd_tx, ev_rx)
}

// ------------------------------------------------------------------ Simulator

struct SimMove {
    to: [f64; 2],
    feed: f64,
}

/// What the simulator prints for `$Config/Dump`.
const SIM_CONFIG: &str = "name: RigelCut simulator
board: Simulator
axes:
  x:
    max_rate_mm_per_min: 20000.000
    acceleration_mm_per_sec2: 500.000
    max_travel_mm: 400.000
    homing:
      cycle: 1
  y:
    max_rate_mm_per_min: 20000.000
    acceleration_mm_per_sec2: 500.000
    max_travel_mm: 400.000
    homing:
      cycle: 1
Laser:
  speed_map: 0=0.000% 1000=100.000%";

const SIM_PLANNER_CAPACITY: usize = 16;
const SIM_RX_CAPACITY: usize = 128;

/// An in-process fake FluidNC for trying the software without hardware.
pub struct Simulator {
    out: VecDeque<u8>,
    line: Vec<u8>,
    pending: VecDeque<String>,
    planner: VecDeque<SimMove>,
    pos: [f64; 2],
    wco: [f64; 2],
    feed: f64,
    rapid: bool,
    hold: bool,
    alarm: bool,
    spindle: f64,
    last: Instant,
}

impl Simulator {
    pub fn new() -> Self {
        let mut s = Simulator {
            out: VecDeque::new(),
            line: Vec::new(),
            pending: VecDeque::new(),
            planner: VecDeque::new(),
            pos: [0.0, 0.0],
            wco: [0.0, 0.0],
            feed: 1000.0,
            rapid: true,
            hold: false,
            alarm: false,
            spindle: 0.0,
            last: Instant::now(),
        };
        s.say("Grbl 3.7 [FluidNC v4.1.1 (simulator) '$' for help]");
        s
    }

    fn say(&mut self, s: &str) {
        self.out.extend(s.as_bytes());
        self.out.extend(b"\r\n");
    }

    fn state(&self) -> &'static str {
        if self.alarm {
            "Alarm"
        } else if self.hold {
            if self.planner.is_empty() { "Hold:0" } else { "Hold:1" }
        } else if self.planner.is_empty() {
            "Idle"
        } else {
            "Run"
        }
    }

    fn exec_line(&mut self, l: &str) {
        let up = l.trim().to_ascii_uppercase();
        if up.is_empty() {
            return;
        }
        if let Some(rest) = up.strip_prefix('$') {
            if rest == "H" {
                self.planner.clear();
                self.pos = [0.0, 400.0];
                self.alarm = false;
            } else if rest == "X" {
                self.alarm = false;
                self.say("[MSG:Caution: Unlocked]");
            } else if let Some(j) = rest.strip_prefix("J=") {
                let rel = j.contains("G91");
                self.parse_motion(j, rel, false);
            } else if rest == "I" {
                self.say("[VER:3.7 FluidNC v4.1.1 (simulator):]");
            } else if rest == "CD" || rest == "CONFIG/DUMP" {
                for l in SIM_CONFIG.lines() {
                    self.say(l);
                }
            }
            self.say("ok");
            return;
        }
        if self.alarm {
            self.say("error:9");
            return;
        }
        if let Some(rest) = up.strip_prefix("G10 L20 P1") {
            for w in rest.split_whitespace() {
                let Some((k, v)) = split_word(w) else { continue };
                let v: f64 = v.parse().unwrap_or(0.0);
                match k {
                    "X" => self.wco[0] = self.pos[0] - v,
                    "Y" => self.wco[1] = self.pos[1] - v,
                    _ => {}
                }
            }
        } else {
            self.parse_motion(&up, false, true);
        }
        self.say("ok");
    }

    fn parse_motion(&mut self, l: &str, relative: bool, modal: bool) {
        let mut target = self.planner.back().map(|m| m.to).unwrap_or(self.pos);
        let base = target;
        let mut moved = false;
        let mut feed = self.feed;
        let mut rapid = if modal { self.rapid } else { false };
        for w in l.split_whitespace() {
            let Some((k, v)) = split_word(w) else { continue };
            if v.is_empty() {
                continue;
            }
            let Ok(v) = v.parse::<f64>() else { continue };
            match k {
                "G" if v == 0.0 => rapid = true,
                "G" if v == 1.0 => rapid = false,
                "X" => {
                    target[0] = if relative { base[0] + v } else { v + self.wco[0] };
                    moved = true;
                }
                "Y" => {
                    target[1] = if relative { base[1] + v } else { v + self.wco[1] };
                    moved = true;
                }
                "F" => feed = v,
                "S" => self.spindle = v,
                "M" if v == 5.0 => self.spindle = 0.0,
                _ => {}
            }
        }
        if modal {
            self.feed = feed;
            self.rapid = rapid;
        }
        if moved {
            let f = if rapid { 18000.0 } else { feed.min(18000.0) };
            self.planner.push_back(SimMove { to: target, feed: f });
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let mut dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        while !self.hold && dt > 0.0 {
            let Some(m) = self.planner.front() else { break };
            let (dx, dy) = (m.to[0] - self.pos[0], m.to[1] - self.pos[1]);
            let d = (dx * dx + dy * dy).sqrt();
            let step = m.feed / 60.0 * dt;
            if step >= d {
                self.pos = m.to;
                dt -= d / (m.feed / 60.0).max(1e-6);
                self.planner.pop_front();
            } else {
                self.pos[0] += dx / d * step;
                self.pos[1] += dy / d * step;
                dt = 0.0;
            }
        }
        while self.planner.len() < SIM_PLANNER_CAPACITY {
            let Some(l) = self.pending.pop_front() else { break };
            self.exec_line(&l);
        }
    }
}

impl Default for Simulator {
    fn default() -> Self {
        Self::new()
    }
}

/// Split a G-code word (`X12.5`) into its letter and value. `str::split_at(1)`
/// would panic on a non-ASCII first character (e.g. `é5` typed in the console).
fn split_word(w: &str) -> Option<(&str, &str)> {
    let c = w.chars().next()?;
    Some(w.split_at(c.len_utf8()))
}

impl Transport for Simulator {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.tick();
        if self.out.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(self.out.len());
        for (b, o) in buf.iter_mut().zip(self.out.drain(..n)) {
            *b = o;
        }
        Ok(n)
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.tick();
        for &b in data {
            match b {
                b'?' => {
                    let planner_avail = SIM_PLANNER_CAPACITY.saturating_sub(self.planner.len());
                    let pending_bytes = self.pending.iter().map(|line| line.len() + 1).sum::<usize>() + self.line.len();
                    let rx_avail = SIM_RX_CAPACITY.saturating_sub(pending_bytes);
                    let s = format!(
                        "<{}|MPos:{:.3},{:.3},0.000|FS:{:.0},{:.0}|WCO:{:.3},{:.3},0.000|Bf:{planner_avail},{rx_avail}>",
                        self.state(),
                        self.pos[0],
                        self.pos[1],
                        if self.planner.is_empty() || self.hold { 0.0 } else { self.planner[0].feed },
                        self.spindle,
                        self.wco[0],
                        self.wco[1]
                    );
                    self.say(&s);
                }
                b'!' => self.hold = true,
                b'~' => self.hold = false,
                0x85 => self.planner.clear(),
                0x18 => {
                    if !self.planner.is_empty() && !self.hold {
                        self.alarm = true;
                    }
                    self.planner.clear();
                    self.pending.clear();
                    self.line.clear();
                    self.hold = false;
                    self.spindle = 0.0;
                    self.say("Grbl 3.7 [FluidNC v4.1.1 (simulator) '$' for help]");
                    if self.alarm {
                        self.say("ALARM:3");
                    }
                }
                b'\n' => {
                    let l = String::from_utf8_lossy(&self.line).to_string();
                    self.line.clear();
                    self.pending.push_back(l);
                }
                b'\r' => {}
                _ => self.line.push(b),
            }
        }
        self.tick();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "serial")]
    #[test]
    fn serial_candidates_follow_platform_conventions() {
        use serialport::{SerialPortInfo, SerialPortType, UsbPortInfo};

        let unknown = |name: &str| SerialPortInfo { port_name: name.into(), port_type: SerialPortType::Unknown };
        let usb = |name: &str, vid, pid| SerialPortInfo {
            port_name: name.into(),
            port_type: SerialPortType::UsbPort(UsbPortInfo {
                vid, pid, serial_number: None, manufacturer: None, product: None,
            }),
        };
        #[cfg(target_os = "linux")]
        {
            assert!(supported_serial_port(&usb("/dev/ttyUSB0", 0x1a86, 0x7523)));
            assert!(!supported_serial_port(&unknown("/dev/ttyS0")));
        }
        #[cfg(target_os = "macos")]
        {
            assert!(supported_serial_port(&usb("/dev/cu.usbserial-0", 0x1a86, 0x7523)));
            assert!(!supported_serial_port(&unknown("/dev/tty.usbserial-0")));
        }
        #[cfg(windows)]
        {
            let ch340 = usb("COM11", 0x1a86, 0x7523);
            let other_usb = usb("COM3", 0x10c4, 0xea60);
            let legacy = unknown("COM1");
            assert!(supported_serial_port(&ch340));
            assert!(supported_serial_port(&other_usb));
            assert!(supported_serial_port(&legacy));
            assert!(!supported_serial_port(&unknown("/dev/cu.usbserial-0")));
            assert!(serial_port_priority(&ch340) < serial_port_priority(&other_usb));
            assert!(serial_port_priority(&other_usb) < serial_port_priority(&legacy));
        }
        assert_eq!(list_ports().last().map(String::as_str), Some(SIMULATOR));
    }

    /// Connect a polled worker to the simulator and drain events until it reports in.
    fn polled_simulator() -> (PolledWorker, Sender<DevCmd>, Receiver<DevEvent>) {
        let (mut worker, tx, rx) = PolledWorker::new();
        tx.send(DevCmd::ConnectTransport { name: SIMULATOR.into(), transport: Box::new(Simulator::new()) }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "simulator never connected");
            worker.poll();
            if rx.try_iter().any(|e| matches!(e, DevEvent::Connected(_))) {
                return (worker, tx, rx);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn finished(rx: &Receiver<DevEvent>) -> Vec<(bool, String)> {
        rx.try_iter()
            .filter_map(|e| match e {
                DevEvent::JobFinished { ok, msg } => Some((ok, msg)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn job_commands_are_refused_while_disconnected() {
        let (mut worker, tx, rx) = PolledWorker::new();
        tx.send(DevCmd::StartJob { name: "t".into(), lines: vec!["G0 X1".into()] }).unwrap();
        tx.send(DevCmd::UploadAndRun { name: "t".into(), gcode: "G0 X1".into(), http_port: 80 }).unwrap();
        tx.send(DevCmd::Line("G0 X1".into())).unwrap();
        worker.poll();
        assert_eq!(
            finished(&rx),
            [(false, "Not connected".into()), (false, "SD upload needs a WiFi connection".into())],
        );
    }

    #[test]
    fn second_job_is_refused_while_one_is_running() {
        let (mut worker, tx, rx) = polled_simulator();
        let slow: Vec<String> = (0..20).map(|i| format!("G1 X{} F600 S100", if i % 2 == 0 { 100 } else { 0 })).collect();
        tx.send(DevCmd::StartJob { name: "first".into(), lines: slow }).unwrap();
        tx.send(DevCmd::StartJob { name: "second".into(), lines: vec!["G0 X0".into()] }).unwrap();
        worker.poll();
        assert_eq!(finished(&rx), [(false, "A job is already running".into())]);
    }

    #[test]
    fn console_passwords_are_masked_in_the_log() {
        let (mut worker, tx, rx) = polled_simulator();
        tx.send(DevCmd::Line("  $Sta/Password=hunter2  ".into())).unwrap();
        tx.send(DevCmd::Line("$Sta/SSID=home".into())).unwrap();
        tx.send(DevCmd::Line("   ".into())).unwrap();
        worker.poll();
        let sent: Vec<String> = rx
            .try_iter()
            .filter_map(|e| match e {
                DevEvent::Log(LogKind::Sent, l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(sent, ["$Sta/Password=********", "$Sta/SSID=home"]);
    }

    #[test]
    fn status_parse() {
        let mut s = Status::default();
        assert!(parse_status("<Idle|MPos:10.000,390.500,0.000|FS:0,0|WCO:5.000,0.000,0.000>", &mut s));
        assert_eq!(s.state, "Idle");
        assert_eq!(s.wpos(), P::new(5.0, 390.5));
        assert!(parse_status("<Run|WPos:1.000,2.000,0.000|FS:1200,500>", &mut s));
        assert_eq!(s.wpos(), P::new(1.0, 2.0));
        assert_eq!(s.feed, 1200.0);
        assert!(parse_status("<Run|MPos:1.000,2.000,0.000|FS:600,300|SD:42.50,/fluidfire.gcode>", &mut s));
        assert_eq!(s.sd_progress, Some(42.5));
        assert!(parse_status("<Idle|MPos:1.000,2.000,0.000|FS:0,0>", &mut s));
        assert_eq!(s.sd_progress, None);
        assert!(!parse_status("ok", &mut s));
    }

    #[test]
    fn status_reports_buffer_availability_only_for_valid_pairs() {
        let mut s = Status::default();
        for field in ["Bf:3", "Bf:,4", "Bf:3,", "Bf:-1,4", "Bf:3,4294967296", "Bf:3,4,5", ""] {
            assert!(parse_status("<Run|Bf:0,128>", &mut s));
            assert_eq!((s.buf_planner, s.buf_rx), (Some(0), Some(128)));
            assert!(parse_status(&format!("<Run|{field}>"), &mut s));
            assert_eq!((s.buf_planner, s.buf_rx), (None, None), "{field}");
        }
    }

    #[test]
    fn simulator_reports_idle_and_occupied_buffers() {
        fn report(sim: &mut Simulator) -> Status {
            sim.write_all(b"?").unwrap();
            let bytes: Vec<u8> = sim.out.drain(..).collect();
            let mut s = Status::default();
            assert!(parse_status(std::str::from_utf8(&bytes).unwrap().lines().last().unwrap(), &mut s));
            s
        }
        let mut sim = Simulator::new();
        let idle = report(&mut sim);
        assert_eq!((idle.buf_planner, idle.buf_rx), (Some(16), Some(128)));

        sim.write_all(b"!G1 X100 F60\nG1").unwrap();
        let held = report(&mut sim);
        assert_eq!(held.state, "Hold:1");
        assert_eq!((held.buf_planner, held.buf_rx), (Some(15), Some(126)));
    }

    #[test]
    fn simulator_job_streams_to_completion() {
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        let lines: Vec<String> = (0..200).map(|i| format!("G1 X{} Y{} F60000 S100", i % 3, i % 2)).collect();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut started = false;
        loop {
            assert!(Instant::now() < deadline, "timeout");
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DevEvent::Connected(_)) if !started => {
                    started = true;
                    tx.send(DevCmd::StartJob { name: "t".into(), lines: lines.clone() }).unwrap();
                }
                Ok(DevEvent::JobFinished { ok, msg }) => {
                    assert!(ok, "{msg}");
                    break;
                }
                _ => {}
            }
        }
    }

    #[test]
    fn stop_holds_then_resets_without_alarm() {
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        // slow job: 50 x 100 mm at 600 mm/min would take ~8 minutes
        let lines: Vec<String> = (0..50).map(|i| format!("G1 X{} Y0 F600 S100", if i % 2 == 0 { 100 } else { 0 })).collect();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut started: Option<Instant> = None;
        let mut stop_sent = false;
        let mut alarm = false;
        let mut acked = None;
        loop {
            assert!(Instant::now() < deadline, "timeout");
            if let Some(t) = started
                && !stop_sent && t.elapsed() > Duration::from_millis(600)
            {
                tx.send(DevCmd::Stop).unwrap();
                stop_sent = true;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(DevEvent::Connected(_)) if started.is_none() => {
                    tx.send(DevCmd::StartJob { name: "t".into(), lines: lines.clone() }).unwrap();
                    started = Some(Instant::now());
                }
                Ok(DevEvent::Log(_, l)) if l.starts_with("ALARM") => alarm = true,
                Ok(DevEvent::Progress { done, total }) => acked = Some((done, total)),
                Ok(DevEvent::JobFinished { ok, msg }) => {
                    assert!(!ok);
                    assert_eq!(msg, "Job stopped");
                    // The exact ack count (for resume) arrives right before JobFinished.
                    let (done, total) = acked.expect("progress before JobFinished");
                    assert_eq!(total, 50);
                    assert!(done > 0 && done < 50, "acked {done}");
                    break;
                }
                _ => {}
            }
        }
        // give a late ALARM a chance to show up
        let end = Instant::now() + Duration::from_millis(300);
        while Instant::now() < end {
            if let Ok(DevEvent::Log(_, l)) = rx.recv_timeout(Duration::from_millis(50)) {
                alarm |= l.starts_with("ALARM");
            }
        }
        assert!(!alarm, "stop should decelerate (feed hold) before reset");
    }

    #[test]
    fn simulator_config_dump_reads_machine_settings() {
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut dump: Option<Vec<String>> = None;
        loop {
            assert!(Instant::now() < deadline, "timeout");
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DevEvent::Connected(_)) if dump.is_none() => {
                    dump = Some(Vec::new());
                    tx.send(DevCmd::Line("$Config/Dump".into())).unwrap();
                }
                Ok(DevEvent::Log(LogKind::Recv, l)) if dump.is_some() => {
                    if l == "ok" {
                        break;
                    }
                    if crate::machine::is_config_line(&l) {
                        dump.as_mut().unwrap().push(l);
                    }
                }
                _ => {}
            }
        }
        let c = crate::machine::parse_config(&dump.unwrap().join("\n"));
        assert_eq!((c.bed_width, c.bed_height, c.s_max, c.has_laser), (Some(400.0), Some(400.0), Some(1000), true));
    }

    #[test]
    fn simulator_answers_the_machine_probe() {
        use crate::machine::{Probe, Source, Step};
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut probe: Option<Probe> = None;
        let mut result = None;
        while result.is_none() {
            assert!(Instant::now() < deadline, "timeout");
            let step = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DevEvent::Connected(_)) if probe.is_none() => {
                    let p = Probe::new();
                    tx.send(DevCmd::Line(p.first_command().into())).unwrap();
                    probe = Some(p);
                    continue;
                }
                Ok(DevEvent::Log(LogKind::Recv, l)) if probe.is_some() => probe.as_mut().unwrap().on_reply(&l, false),
                Ok(DevEvent::Log(LogKind::Error, l)) if probe.is_some() && l.starts_with("error") => probe.as_mut().unwrap().on_reply(&l, true),
                _ => continue,
            };
            match step {
                Step::Send(c) => tx.send(DevCmd::Line(c.into())).unwrap(),
                Step::Done => result = Some(probe.as_ref().unwrap().result()),
                Step::Failed(why) => panic!("probe failed: {why}"),
                Step::Wait => {}
            }
        }
        let c = result.unwrap();
        assert_eq!(c.source, Source::FluidNc);
        assert_eq!(c.firmware.as_deref(), Some("3.7 FluidNC v4.1.1 (simulator)"));
        assert_eq!((c.bed_width, c.bed_height, c.s_max), (Some(400.0), Some(400.0), Some(1000)));
        assert_eq!((c.max_rate_x, c.accel_y), (Some(20000.0), Some(500.0)));
    }

    // ------------------------------------------------- malformed controller input

    #[test]
    fn status_parse_survives_malformed_reports() {
        let bad: &[&str] = &[
            "<",
            ">",
            "<>",
            "<|||>",
            "<Idle|MPos:",
            "<Idle|MPos:>",
            "<Idle|MPos:1,2,3,4,5,6|WCO:|FS:|F:>",
            "<Idle|MPos:a,b,c|FS:x,y|WCO:,,|WPos:nan,inf,-inf>",
            "<Run|WPos:1|SD:|SD:,|SD:abc,/x>",
            "<Hold:0|Bf:15,128|Ln:99999999999999999999999|Ov:100,100,100>",
            "<é|MPos:é,ü,中>",
        ];
        for l in bad {
            let mut s = Status::default();
            parse_status(l, &mut s);
        }
        let mut s = Status::default();
        assert!(!parse_status("<Idle|MPos:", &mut s), "truncated report is not a status");
        let huge = format!("<Idle|{}>", "MPos:1,2,3|".repeat(50_000));
        assert!(parse_status(&huge, &mut s));
    }

    /// Transport that records writes and returns scripted reads, then EOF.
    struct Scripted {
        reads: VecDeque<Vec<u8>>,
        written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        panic_on_read: bool,
    }

    impl Transport for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.panic_on_read {
                panic!("injected test panic");
            }
            match self.reads.pop_front() {
                Some(d) => {
                    let n = d.len().min(buf.len());
                    buf[..n].copy_from_slice(&d[..n]);
                    Ok(n)
                }
                None => Err(io::Error::new(io::ErrorKind::ConnectionAborted, "connection closed by controller")),
            }
        }
        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            self.written.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn set_baud(&mut self, _baud: u32) -> io::Result<()> {
            Ok(())
        }
    }

    type Written = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

    /// A connected worker (link ready) on a scripted transport.
    fn test_worker(reads: Vec<Vec<u8>>, panic_on_read: bool) -> (Worker, Receiver<DevEvent>, Sender<DevCmd>, Receiver<DevCmd>, Written) {
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let written = Written::default();
        let mut w = Worker::new(ev_tx, std::sync::Arc::new(|| {}), cmd_tx.clone());
        w.port = Some(Box::new(Scripted { reads: reads.into(), written: written.clone(), panic_on_read }));
        (w, ev_rx, cmd_tx, cmd_rx, written)
    }

    fn start_job(w: &mut Worker, n: usize) {
        let lines = (0..n).map(|i| format!("G1 X{i}")).collect();
        w.command(DevCmd::StartJob { name: "t".into(), lines });
        w.pump();
    }

    /// Puts the worker in the state right after a finished SD upload: `$SD/Run` sent, awaiting its `ok`.
    fn start_sd_job(w: &mut Worker) {
        w.host = Some("127.0.0.1".into());
        let token = Arc::new(());
        w.upload = Some(PendingUpload::Uploading(token.clone()));
        w.command(DevCmd::UploadUpdate { token, update: UploadUpdate::Finished(Ok("/job.gcode".into())) });
        w.pump();
        assert!(w.job_active && w.sd_job && w.job.is_empty());
    }

    #[test]
    fn sd_job_finishes_when_file_job_ends_without_ok() {
        let (mut w, ev, _, _, _) = test_worker(vec![], false);
        start_sd_job(&mut w);
        // Idle before the file job shows up must not count as done.
        w.feed_rx(b"<Idle|MPos:0,0,0|FS:0,0>\n");
        assert!(w.job_active);
        w.feed_rx(b"<Run|MPos:1,0,0|FS:600,300|SD:50.00,/sd/job.gcode>\n");
        w.feed_rx(b"<Run|MPos:2,0,0|FS:600,300|SD: job.gcode: Sent>\n");
        assert!(w.job_active);
        // File job gone but still moving: not done yet.
        w.feed_rx(b"<Run|MPos:3,0,0|FS:600,300>\n");
        assert!(w.job_active);
        w.feed_rx(b"<Idle|MPos:3,0,0|FS:0,0>\n");
        assert!(!w.job_active && !w.sd_job);
        let events: Vec<_> = ev.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: true, .. })), "{events:?}");
        // A late `ok` for `$SD/Run` must not finish anything twice.
        w.feed_rx(b"ok\n");
        assert!(!ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { .. })));
    }

    #[test]
    fn sd_job_still_finishes_on_ok() {
        let (mut w, ev, _, _, _) = test_worker(vec![], false);
        start_sd_job(&mut w);
        w.feed_rx(b"<Run|MPos:1,0,0|FS:600,300|SD:50.00,/sd/job.gcode>\n");
        w.feed_rx(b"ok\n");
        assert!(!w.job_active);
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { ok: true, .. })));
    }

    #[test]
    fn unexpected_simulator_reset_aborts_stream_and_requires_new_start() {
        struct RecordedSimulator {
            sim: std::sync::Arc<std::sync::Mutex<Simulator>>,
            written: Written,
        }
        impl Transport for RecordedSimulator {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.sim.lock().unwrap().read(buf)
            }
            fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
                self.written.lock().unwrap().extend_from_slice(data);
                self.sim.lock().unwrap().write_all(data)
            }
        }

        fn read_simulator(w: &mut Worker) {
            let mut buf = [0; 1024];
            let n = w.port.as_mut().unwrap().read(&mut buf).unwrap();
            w.feed_rx(&buf[..n]);
        }

        let (mut w, ev, _, _, written) = test_worker(vec![], false);
        let sim = std::sync::Arc::new(std::sync::Mutex::new(Simulator::new()));
        w.port = Some(Box::new(RecordedSimulator { sim: sim.clone(), written: written.clone() }));
        read_simulator(&mut w);
        start_job(&mut w, 80);
        read_simulator(&mut w);
        assert!(w.job_active && !w.job.is_empty());
        assert!(w.job_done > 0);
        let acked = w.job_done;

        // Reset at the controller, bypassing the worker's explicit Stop/reset commands.
        // Hold first so the simulator emits only the startup banner, not ALARM:3.
        sim.lock().unwrap().write_all(b"!\x18").unwrap();
        written.lock().unwrap().clear();
        read_simulator(&mut w);
        w.pump();
        let post_reset = written.lock().unwrap().clone();
        assert!(post_reset.is_empty(), "sent G-code after the controller reset: {:?}", String::from_utf8_lossy(&post_reset));
        let events: Vec<_> = ev.try_iter().collect();
        assert!(events.windows(3).any(|triple| matches!(triple,
            [DevEvent::Rehandshaking, DevEvent::Progress { done, total: 80 }, DevEvent::JobFinished { ok: false, msg }]
                if *done == acked && msg.contains("Controller reset"))), "{events:?}");
        assert!(!w.job_active && w.job.is_empty() && w.in_flight.is_empty() && w.in_flight_bytes == 0);
        println!("Controller reset: {acked}/80 lines acknowledged; wrote no G-code after reset. Events: {events:?}");

        start_job(&mut w, 1);
        assert!(written.lock().unwrap().is_empty(), "accepted Start before the handshake");

        w.feed_rx(b"<Idle>\n");
        assert!(!matches!(w.link, LinkState::Ready), "accepted a status received before the recovery probe");
        w.feed_rx(b"<Id");
        w.poll_status(Instant::now());
        w.feed_rx(b"le>\n");
        assert!(!matches!(w.link, LinkState::Ready), "accepted a status that began before the recovery probe");
        read_simulator(&mut w);
        assert!(matches!(w.link, LinkState::Ready));
        w.pump();
        assert_eq!(written.lock().unwrap().as_slice(), b"?", "replayed queued G-code after the handshake");

        start_job(&mut w, 2);
        assert_eq!(written.lock().unwrap().as_slice(), b"?G1 X0\nG1 X1\n");
    }

    #[test]
    fn reset_message_interrupts_but_version_reply_does_not() {
        let (mut w, ev, ..) = test_worker(vec![], false);
        start_job(&mut w, 2);
        w.feed_rx(b"[VER:3.7 FluidNC v4.1.1:]\nok\n");
        assert!(w.job_active);
        assert_eq!(w.job_done, 1);
        w.feed_rx(b"[MSG:ERR: Reset during job]\nok\n");
        assert!(!w.job_active);
        assert_eq!(w.job_done, 1, "late acknowledgment after reset");
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg.contains("Controller reset"))));
    }

    #[test]
    fn start_log_counts_the_same_commands_as_the_preview() {
        let gcode = "; header\r\n\r\n G0 X1 ; inline comment\r\n  ; comment\r\n  \r\nM5\r\n";
        let settings = crate::model::Settings::default();
        let (_, stats) = crate::gcode::interpret(gcode, &settings, crate::gcode::EST_MAX_RATE, crate::gcode::EST_ACCEL);
        let (mut w, ev, ..) = test_worker(vec![], false);
        w.command(DevCmd::StartJob { name: "job".into(), lines: gcode.lines().map(str::to_string).collect() });
        assert_eq!(stats.lines, 2);
        assert_eq!(w.job, ["G0 X1", "M5"]);
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::Log(LogKind::Info, msg) if msg == format!("Starting job ({} lines)", stats.lines))));
    }

    /// A worker mid auto-detection, probing the first rate.
    fn auto_baud_worker() -> (Worker, Receiver<DevEvent>, Written) {
        let (mut w, ev, _, _, written) = test_worker(vec![], false);
        let now = Instant::now();
        w.link = LinkState::Booting { since: now, last_rx: now, probe_sent: true };
        w.auto_baud = Some(AutoBaud { idx: 0, probe_at: Some(now) });
        (w, ev, written)
    }

    #[test]
    fn auto_baud_moves_to_next_rate_and_reports_the_one_that_answers() {
        let (mut w, ev, written) = auto_baud_worker();
        w.feed_rx(b"\xf0\x81garbage\n");
        assert!(w.next_auto_baud(Instant::now()));
        assert_eq!(w.auto_baud.as_ref().map(|a| a.idx), Some(1));
        assert!(written.lock().unwrap().ends_with(b"\n?"));
        w.feed_rx(b"<Idle|MPos:0.000,0.000,0.000|FS:0,0>\n");
        assert!(matches!(w.link, LinkState::Ready));
        assert!(w.auto_baud.is_none());
        let evs: Vec<_> = ev.try_iter().collect();
        assert!(evs.iter().any(|e| matches!(e, DevEvent::BaudDetected(b) if *b == AUTO_BAUD_ORDER[1])));
        assert!(evs.iter().any(|e| matches!(e, DevEvent::Connected(_))));
        // Line noise received while detecting is not shown in the console.
        assert!(!evs.iter().any(|e| matches!(e, DevEvent::Log(LogKind::Recv, l) if l.contains("garbage"))));
    }

    #[test]
    fn auto_baud_gives_up_after_the_last_rate() {
        let (mut w, ev, _) = auto_baud_worker();
        w.auto_baud.as_mut().unwrap().idx = AUTO_BAUD_ORDER.len() - 1;
        assert!(!w.next_auto_baud(Instant::now()));
        assert!(w.port.is_none());
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::Disconnected(Some(m)) if m.contains("any baud rate"))));
    }

    #[test]
    fn garbage_and_invalid_utf8_do_not_panic() {
        let (mut w, ev, ..) = test_worker(vec![], false);
        start_job(&mut w, 3);
        let mut noise: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        noise.extend_from_slice(b"\xff\xfe\xc3(\xe2\x82\n\r\n\n\x00\x00ok?\n<Idle|MPos:\n<Idle|MPos:1,\xff,3>\n");
        w.feed_rx(&noise);
        w.feed_rx(b"\xf0\x9f\x92"); // truncated multi-byte char, no newline yet
        w.feed_rx(b"\n");
        assert!(w.port.is_some(), "garbage must not drop the connection");
        assert!(ev.try_iter().count() > 0);
    }

    #[test]
    fn streamed_error_stops_before_sending_tenth_command() {
        let rejected = "G123 X12345678";
        let lines = (1..=10).map(|i| if i == 2 { rejected.into() } else { format!("G1 X{i:09}") }).collect();
        let (mut w, ev, _, _, written) = test_worker(vec![b"ok\nerror:20\nok\nerror:21\n".to_vec(), b"<Hold:0>\n".to_vec()], false);
        w.command(DevCmd::StartJob { name: "stream".into(), lines });
        w.pump();
        let before = written.lock().unwrap().clone();
        assert_eq!(before.iter().filter(|&&b| b == b'\n').count(), 9);

        w.tick();
        assert_eq!(&written.lock().unwrap()[before.len()..], b"!", "sent a command after error:20");
        w.command(DevCmd::Realtime(b'~'));
        w.tick();
        assert_eq!(&written.lock().unwrap()[before.len()..], b"!\x18");
        let events: Vec<_> = ev.try_iter().collect();
        assert!(events.windows(2).any(|pair| matches!(pair,
            [DevEvent::Progress { done: 1, total: 10 }, DevEvent::JobFinished { ok: false, msg }]
                if msg.contains("line 2") && msg.contains(rejected) && msg.contains("error:20")
        )), "{events:?}");
        assert_eq!(events.iter().filter(|e| matches!(e, DevEvent::JobFinished { .. })).count(), 1);
    }

    #[test]
    fn unsolicited_ok_and_error_lines_are_harmless() {
        let (mut w, ev, ..) = test_worker(vec![], false);
        // nothing in flight: these used to be one `-=` away from an underflow panic
        w.feed_rx(b"ok\nok\nerror:20\nerror\nerror:\nerror:99999999999999999999\n");
        assert_eq!(w.in_flight_bytes, 0);
        start_job(&mut w, 2);
        w.feed_rx(b"error:22\nok\nok\nok\n");
        w.feed_rx(b"<Hold:0>\n");
        let evs: Vec<_> = ev.try_iter().collect();
        let fin = evs.iter().find_map(|e| match e {
            DevEvent::JobFinished { ok, msg } => Some((*ok, msg.clone())),
            _ => None,
        });
        assert_eq!(fin, Some((false, "Controller rejected job line 1: G1 X0 (error:22)".into())));
        assert_eq!((w.in_flight.len(), w.in_flight_bytes), (0, 0));
    }

    #[test]
    fn huge_line_is_dropped_without_unbounded_growth() {
        let (mut w, ev, ..) = test_worker(vec![], false);
        start_job(&mut w, 1);
        let big = vec![b'A'; MAX_RX_LINE * 3];
        for c in big.chunks(1024) {
            w.feed_rx(c);
            assert!(w.rx_line.len() <= MAX_RX_LINE);
        }
        // The tail of the over-long line must not be parsed as an `ok`.
        w.feed_rx(b"ok\n");
        assert!(w.job_active, "tail of a dropped line was taken as an ack");
        w.feed_rx(b"ok\n");
        assert!(w.job_active, "a queued move hasn't necessarily run yet");
        w.feed_rx(b"<Run>\n");
        assert!(w.job_active, "the controller is still running");
        w.feed_rx(b"<Idle>\n");
        let evs: Vec<_> = ev.try_iter().collect();
        assert!(evs.iter().any(|e| matches!(e, DevEvent::Log(LogKind::Error, l) if l.starts_with("Dropped a line"))));
        assert!(evs.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: true, .. })));
    }

    #[test]
    fn streamed_job_finishes_in_check_mode_after_final_ack() {
        let (mut w, ev, ..) = test_worker(vec![], false);
        start_job(&mut w, 2);
        w.feed_rx(b"ok\n<Check>\n");
        assert!(w.job_active, "job completed before the final acknowledgment");
        w.feed_rx(b"ok\n<Check>\n");
        assert!(!w.job_active, "the controller cannot become Idle in check mode");
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { ok: true, .. })));
    }

    fn run_in_thread(w: Worker, rx: Receiver<DevCmd>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || run_supervised(w, rx))
    }

    fn collect_until(ev: &Receiver<DevEvent>, pred: impl Fn(&DevEvent) -> bool) -> Vec<DevEvent> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut out = Vec::new();
        while Instant::now() < deadline {
            if let Ok(e) = ev.recv_timeout(Duration::from_millis(50)) {
                let done = pred(&e);
                out.push(e);
                if done {
                    return out;
                }
            }
        }
        panic!("timeout; events: {out:?}");
    }

    #[test]
    fn sudden_eof_mid_job_fails_the_job_and_disconnects() {
        let (mut w, ev, cmd_tx, cmd_rx, _) = test_worker(vec![b"ok\n<Run|MPos:1,2".to_vec()], false);
        start_job(&mut w, 5);
        let h = run_in_thread(w, cmd_rx);
        let evs = collect_until(&ev, |e| matches!(e, DevEvent::Disconnected(_)));
        assert!(evs.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg == "connection lost")), "{evs:?}");
        assert!(matches!(evs.last(), Some(DevEvent::Disconnected(Some(m))) if m.starts_with("read failed")));
        // No join: the worker keeps a sender to itself (`self_tx`), so it runs until process exit.
        drop((cmd_tx, h));
    }

    #[test]
    fn disconnect_mid_job_reports_disconnected_not_stopped() {
        let (mut w, ev, cmd_tx, cmd_rx, _) = test_worker(vec![], false);
        start_job(&mut w, 5);
        // Queue the Disconnect before the worker runs: the scripted port has nothing to read, so
        // its first read fails with "connection closed", and that read must not win the race.
        cmd_tx.send(DevCmd::Disconnect).unwrap();
        let h = run_in_thread(w, cmd_rx);
        let evs = collect_until(&ev, |e| matches!(e, DevEvent::Disconnected(_)));
        assert!(
            evs.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg == "Disconnected")),
            "{evs:?}"
        );
        assert!(matches!(evs.last(), Some(DevEvent::Disconnected(None))));
        drop((cmd_tx, h));
    }

    #[test]
    fn job_started_right_after_stop_waits_for_the_reset_banner() {
        let (mut w, ev, _cmd_tx, _cmd_rx, written) = test_worker(vec![], false);
        start_job(&mut w, 5);
        w.soft_reset();
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg == "Job stopped")));
        let after_reset = written.lock().unwrap().len();

        w.command(DevCmd::StartJob { name: "resume".into(), lines: vec!["G1 X9".into()] });
        w.pump();
        assert_eq!(written.lock().unwrap().len(), after_reset, "streamed into the reset");

        // The banner of our own reset neither aborts the new job nor is it an unexpected reset.
        w.feed_rx(b"Grbl 3.7 [FluidNC v4.1.1 (simulator) '$' for help]\n");
        let evs: Vec<_> = ev.try_iter().collect();
        assert!(!evs.iter().any(|e| matches!(e, DevEvent::JobFinished { .. } | DevEvent::Rehandshaking)), "{evs:?}");
        assert!(w.job_active);
        w.pump();
        assert!(String::from_utf8_lossy(&written.lock().unwrap()[after_reset..]).contains("G1 X9"));

        // A later banner, with no reset of ours pending, still aborts the job.
        w.feed_rx(b"Grbl 3.7 [FluidNC v4.1.1 (simulator) '$' for help]\n");
        assert!(ev.try_iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg.contains("Controller reset"))));
    }

    #[test]
    fn missing_reset_banner_holds_the_stream_only_until_the_deadline() {
        let (mut w, _ev, _cmd_tx, _cmd_rx, written) = test_worker(vec![], false);
        w.soft_reset();
        w.command(DevCmd::StartJob { name: "t".into(), lines: vec!["G1 X9".into()] });
        w.pump();
        assert!(!String::from_utf8_lossy(&written.lock().unwrap()).contains("G1 X9"));
        w.reset_until = Some(Instant::now() - Duration::from_millis(1));
        w.pump();
        assert!(String::from_utf8_lossy(&written.lock().unwrap()).contains("G1 X9"));
        assert!(w.reset_until.is_none());
    }

    #[test]
    fn disconnect_during_pending_stop_clears_stop_and_reports_disconnected() {
        let (mut w, ev, _cmd_tx, _cmd_rx, _) = test_worker(vec![], false);
        start_job(&mut w, 5);
        w.command(DevCmd::Stop);
        assert!(w.stop_at.is_some());
        w.command(DevCmd::Disconnect);
        assert!(w.stop_at.is_none());
        let evs: Vec<_> = ev.try_iter().collect();
        assert!(
            evs.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg == "Disconnected")),
            "{evs:?}"
        );
        assert!(evs.iter().any(|e| matches!(e, DevEvent::Disconnected(None))));
    }

    #[test]
    fn worker_panic_sends_feed_hold_reports_and_recovers() {
        let (mut w, ev, cmd_tx, cmd_rx, written) = test_worker(vec![], true);
        start_job(&mut w, 3);
        written.lock().unwrap().clear();
        let h = run_in_thread(w, cmd_rx);
        let evs = collect_until(&ev, |e| matches!(e, DevEvent::Disconnected(_)));
        assert_eq!(written.lock().unwrap().as_slice(), b"!", "feed hold, and nothing else (no reset)");
        assert!(evs.iter().any(|e| matches!(e, DevEvent::Log(LogKind::Error, l) if l.contains("Connection worker crashed: injected test panic"))));
        assert!(evs.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: false, msg } if msg == "connection worker crashed")));
        assert!(matches!(evs.last(), Some(DevEvent::Disconnected(Some(m))) if m.contains("crashed")));
        // A fresh worker took over: the user can reconnect.
        cmd_tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        collect_until(&ev, |e| matches!(e, DevEvent::Connected(_)));
        // No join: the worker keeps a sender to itself (`self_tx`), so it runs until process exit.
        drop((cmd_tx, h));
    }

    #[test]
    fn simulator_survives_non_ascii_gcode_words() {
        let mut sim = Simulator::new();
        sim.write_all("G1 é5 X1\nG10 L20 P1 ü2 X\n$J=G91 中1 Y1\nX\n\u{fffd}\n".as_bytes()).unwrap();
        let mut buf = [0u8; 4096];
        let n = Transport::read(&mut sim, &mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).matches("ok").count() >= 4);
    }

    /// Serve the simulator on a TCP socket, like FluidNC's telnet server.
    fn fake_fluidnc_telnet() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
            let mut sim = Simulator::new();
            sim.out.clear(); // telnet sends no banner
            let mut buf = [0u8; 1024];
            loop {
                match s.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => sim.write_all(&buf[..n]).unwrap(),
                    Err(_) => {}
                }
                let n = Transport::read(&mut sim, &mut buf).unwrap();
                if n > 0 && s.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
        });
        port
    }

    #[test]
    fn stalled_tcp_write_fails_job_and_disconnects() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stream = open_tcp("127.0.0.1", port).unwrap();
        // Keep the peer connected without reading, so the socket buffers fill.
        let (_peer, _) = listener.accept().unwrap();
        let (mut w, events, cmd_tx, cmd_rx, _) = test_worker(vec![], false);
        w.port = Some(Box::new(Tcp(stream)));
        let worker = run_in_thread(w, cmd_rx);
        // The sender allows one line larger than the controller's RX window.
        let line = format!("G1 X{}", "0".repeat(16 * 1024 * 1024));
        cmd_tx
            .send(DevCmd::StartJob {
                name: "stalled".into(),
                lines: vec![line],
            })
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut job_failed = false;
        loop {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(DevEvent::JobFinished { ok: false, .. }) => job_failed = true,
                Ok(DevEvent::Disconnected(Some(err))) => {
                    assert_eq!(err, "write failed: TCP write timed out");
                    assert!(job_failed, "disconnect must fail the active job");
                    break;
                }
                Ok(_) => {}
                Err(err) => panic!("worker did not report the stalled TCP write: {err}"),
            }
        }
        drop((cmd_tx, worker));
    }

    fn fake_webui() -> (u16, std::sync::mpsc::Receiver<String>) {
        let (port, bodies, reply) = gated_webui();
        reply.send(()).unwrap();
        (port, bodies)
    }

    fn gated_webui() -> (u16, Receiver<String>, Sender<()>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        let (reply, gate) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                std::io::BufRead::read_line(&mut r, &mut line).unwrap();
                if let Some(v) = line.strip_prefix("Content-Length: ") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            tx.send(String::from_utf8_lossy(&body).into_owned()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut s = s;
            s.write_all(b"HTTP/1.1 200 OK\r\n\r\n{\"status\":\"Ok\"}").unwrap();
        });
        (port, rx, reply)
    }

    fn late_upload_does_not_run(disconnect: bool) {
        let (mut w, ev, _, cmd_rx, _) = test_worker(vec![], false);
        w.host = Some("127.0.0.1".into());
        let (http_port, bodies, reply) = gated_webui();
        w.command(DevCmd::UploadAndRun { name: "stale.gcode".into(), gcode: "G0 X1\n".into(), http_port });
        assert!(bodies.recv_timeout(Duration::from_secs(5)).unwrap().contains("G0 X1"));

        if disconnect {
            w.command(DevCmd::Disconnect);
            w.command(DevCmd::Connect { port: SIMULATOR.into(), baud: BAUD_AUTO });
            w.feed_rx(b"<Idle>\n");
        } else {
            w.command(DevCmd::Stop);
            w.feed_rx(b"<Hold:0>\n");
        }
        let before_reply: Vec<_> = ev.try_iter().collect();
        reply.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let c = cmd_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            let finished = matches!(c, DevCmd::UploadUpdate { update: UploadUpdate::Finished(_), .. });
            w.command(c);
            if finished {
                break;
            }
        }
        w.pump();

        let after_reply: Vec<_> = ev.try_iter().collect();
        assert!(w.upload.is_none());
        assert!(!w.job_active, "late reply started stale SD job: {after_reply:?}");
        assert!(after_reply.is_empty(), "late reply changed job state: {after_reply:?}");
        assert_eq!(before_reply.iter().filter(|e| matches!(e, DevEvent::JobFinished { ok: false, .. })).count(), 1, "{before_reply:?}");
    }

    #[test]
    fn late_sd_upload_after_stop_does_not_run() {
        late_upload_does_not_run(false);
    }

    #[test]
    fn late_sd_upload_after_disconnect_and_reconnect_does_not_run() {
        late_upload_does_not_run(true);
    }

    #[test]
    fn wifi_stream_and_sd_upload_run() {
        let tport = fake_fluidnc_telnet();
        let (hport, bodies) = fake_webui();
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: format!("telnet://127.0.0.1:{tport}"), baud: 0 }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut phase = 0;
        let mut logs = Vec::new();
        loop {
            assert!(Instant::now() < deadline, "timeout in phase {phase}; logs: {logs:?}");
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DevEvent::Connected(_)) if phase == 0 => {
                    phase = 1;
                    let lines = (0..60).map(|i| format!("G1 X{} F60000 S10", i % 5)).collect();
                    tx.send(DevCmd::StartJob { name: "stream".into(), lines }).unwrap();
                }
                Ok(DevEvent::JobFinished { ok, msg }) if phase == 1 => {
                    assert!(ok, "{msg}");
                    phase = 2;
                    tx.send(DevCmd::UploadAndRun { name: "job.gcode".into(), gcode: "G0 X1\nG1 X2 S5\n".into(), http_port: hport }).unwrap();
                }
                Ok(DevEvent::JobFinished { ok, msg }) if phase == 2 => {
                    assert!(ok, "{msg}; logs: {logs:?}");
                    break;
                }
                Ok(DevEvent::Log(_, l)) => logs.push(l),
                Ok(DevEvent::Disconnected(e)) => panic!("disconnected: {e:?}"),
                _ => {}
            }
        }
        let body = bodies.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(body.contains("filename=\"/job.gcode\"") && body.contains("G1 X2 S5"));
        assert!(logs.iter().any(|l| l.contains("running /job.gcode from SD")), "{logs:?}");
    }

    #[test]
    fn streamed_status_captures_exact_ack_count_and_known_positions() {
        let (mut w, ev, _, _, _) = test_worker(vec![], false);
        start_job(&mut w, 8);
        w.feed_rx(b"ok\nok\n<Hold:0|MPos:3,4,0>\n<Hold:0|WPos:1.25,2.5,0|WCO:2,3,0>\n<Hold:0|WPos:bad,2,0>\n");
        let positions: Vec<_> = ev.try_iter().filter_map(|event| match event {
            DevEvent::Status(status) => Some((status.stream_acked, status.checkpoint_wpos, status.checkpoint_mpos)),
            _ => None,
        }).collect();
        assert_eq!(positions, [
            (Some(2), None, Some([3.0, 4.0, 0.0])),
            (Some(2), Some([1.25, 2.5]), Some([3.25, 5.5, 0.0])),
            (Some(2), None, None),
        ]);
    }

    #[test]
    fn status_parse_edge_cases() {
        let mut s = Status::default();
        assert!(parse_status("<Alarm>", &mut s));
        assert_eq!(s.state, "Alarm");
        assert!(parse_status("<Jog|MPos:1,2,3|F:500>", &mut s));
        assert_eq!((s.state.as_str(), s.feed), ("Jog", 500.0));
        assert_eq!(s.mpos, [1.0, 2.0, 3.0]);
        // WPos plus WCO in one report: MPos = WPos + WCO, regardless of field order
        assert!(parse_status("<Idle|WPos:1,1,0|WCO:2,3,0>", &mut s));
        assert_eq!(s.mpos, [3.0, 4.0, 0.0]);
        assert_eq!(s.wpos(), P::new(1.0, 1.0));
        // a WCO is remembered between reports (FluidNC only sends it now and then)
        assert!(parse_status("<Idle|MPos:10,10,0|FS:0,0>", &mut s));
        assert_eq!(s.wpos(), P::new(8.0, 7.0));
        assert!(parse_status("<Idle|MPos:abc,2|FS:x,y>", &mut s));
        assert_eq!(s.mpos, [0.0, 2.0, 0.0]);
        assert_eq!((s.feed, s.spindle), (0.0, 0.0));
        assert!(parse_status("<Run|MPos:0,0,0|SD:bad,/x.gcode>", &mut s));
        assert_eq!(s.sd_progress, None);
        assert!(!parse_status("<Idle|MPos:0,0,0", &mut s));
        assert!(!parse_status("[MSG:INFO]", &mut s));
    }
}
