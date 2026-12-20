//! Serial-port enumeration off the UI thread.
//!
//! `serialport::available_ports()` goes through SetupAPI/WMI on Windows and can take hundreds of
//! milliseconds, so calling it from `update()` freezes the window. [PortScan] runs it on a worker
//! thread, wakes the UI when the result is ready and refuses to start a second scan while one
//! is still running (so rapid clicks on "rescan" cannot pile up threads).

use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::device;

#[derive(Default)]
pub struct PortScan {
    rx: Option<Receiver<Vec<String>>>,
}

impl PortScan {
    pub fn is_scanning(&self) -> bool {
        self.rx.is_some()
    }

    /// Start a scan of the real ports. No-op (returns false) while one is already running.
    pub fn start(&mut self, ctx: &eframe::egui::Context) -> bool {
        self.start_with(ctx, device::list_ports)
    }

    /// [Self::start] with a custom scan function.
    pub fn start_with(&mut self, ctx: &eframe::egui::Context, scan: impl FnOnce() -> Vec<String> + Send + 'static) -> bool {
        if self.rx.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("port-scan".into()).spawn(move || {
            let _ = tx.send(scan());
            ctx.request_repaint();
        });
        if spawned.is_err() {
            return false;
        }
        self.rx = Some(rx);
        true
    }

    /// The finished scan result, once. Also clears the "scanning" state when the worker died.
    pub fn poll(&mut self) -> Option<Vec<String>> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(v) => {
                self.rx = None;
                Some(v)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                None
            }
        }
    }
}

/// Combine a scan result with the entries that don't come from enumeration: saved Wi-Fi
/// hosts, and the currently selected port (kept first, so it never vanishes from the list
/// when the device is unplugged).
pub fn merge_ports(scanned: Vec<String>, wifi_hosts: &[(String, String)], selected: &str) -> Vec<String> {
    let mut ports = scanned;
    for (url, _) in wifi_hosts {
        if !ports.contains(url) {
            ports.push(url.clone());
        }
    }
    if !selected.is_empty() && !ports.iter().any(|p| p == selected) {
        ports.insert(0, selected.to_string());
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    fn wait(scan: &mut PortScan) -> Option<Vec<String>> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(v) = scan.poll() {
                return Some(v);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn scan_delivers_result_and_returns_to_idle() {
        let ctx = eframe::egui::Context::default();
        let mut s = PortScan::default();
        assert!(!s.is_scanning());
        assert!(s.poll().is_none());
        assert!(s.start_with(&ctx, || vec!["COM3".into(), "Simulator".into()]));
        assert!(s.is_scanning());
        assert_eq!(wait(&mut s).unwrap(), vec!["COM3".to_string(), "Simulator".to_string()]);
        assert!(!s.is_scanning());
        assert!(s.poll().is_none(), "result is delivered once");
    }

    #[test]
    fn second_start_while_scanning_is_ignored() {
        let ctx = eframe::egui::Context::default();
        let gate = Arc::new(Barrier::new(2));
        let g = gate.clone();
        let mut s = PortScan::default();
        assert!(s.start_with(&ctx, move || {
            g.wait();
            vec!["first".into()]
        }));
        for _ in 0..20 {
            assert!(!s.start_with(&ctx, || vec!["second".into()]), "rapid clicks must not spawn more scans");
        }
        assert!(s.poll().is_none());
        assert!(s.is_scanning());
        gate.wait();
        assert_eq!(wait(&mut s).unwrap(), vec!["first".to_string()]);
        assert!(s.start_with(&ctx, || vec!["again".into()]), "a new scan may start once the last one finished");
        assert_eq!(wait(&mut s).unwrap(), vec!["again".to_string()]);
    }

    #[test]
    fn panicking_scan_does_not_leave_scanning_stuck() {
        let ctx = eframe::egui::Context::default();
        let mut s = PortScan::default();
        assert!(s.start_with(&ctx, || panic!("boom")));
        let end = Instant::now() + Duration::from_secs(5);
        while s.is_scanning() && Instant::now() < end {
            assert!(s.poll().is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!s.is_scanning());
        assert!(s.start_with(&ctx, Vec::new), "can retry after a failed scan");
    }

    #[test]
    fn finished_scan_requests_a_repaint() {
        let ctx = eframe::egui::Context::default();
        for _ in 0..6 {
            // settle first-frame repaints
            ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        }
        assert!(!ctx.has_requested_repaint());
        let mut s = PortScan::default();
        s.start_with(&ctx, || vec!["x".into()]);
        wait(&mut s).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !ctx.has_requested_repaint() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(ctx.has_requested_repaint());
    }

    #[test]
    fn merge_keeps_wifi_hosts_and_selected_port() {
        let wifi = vec![("telnet://192.168.1.5:23".to_string(), "Laser".to_string())];
        let m = merge_ports(vec!["COM3".into(), "Simulator".into()], &wifi, "COM9");
        assert_eq!(m, vec!["COM9", "COM3", "Simulator", "telnet://192.168.1.5:23"]);
        // already present: no duplicates, no reordering
        let m = merge_ports(vec!["COM3".into(), "Simulator".into()], &wifi, "COM3");
        assert_eq!(m, vec!["COM3", "Simulator", "telnet://192.168.1.5:23"]);
        let m = merge_ports(vec!["Simulator".into()], &[], "");
        assert_eq!(m, vec!["Simulator"]);
    }
}
