//! Find compatible laser controllers on the network.
//!
//! 1. mDNS: FluidNC advertises `_telnet._tcp` and `_http._tcp`
//!    (hostname `fluidnc.local` by default).
//! 2. Fallback: probe TCP port 23 on every host of the local private IPv4
//!    subnets, capped at a /22 each
//!    (plus 192.168.0.1, FluidNC's own access-point address).
//!
//! Every candidate is verified by sending `?` and waiting for a GRBL status
//! report (`<Idle|MPos:...>`), so random telnet servers are not listed.

#[cfg(not(target_family = "wasm"))]
use std::collections::BTreeMap;
#[cfg(not(target_family = "wasm"))]
use std::io::{Read, Write};
use std::net::Ipv4Addr;
#[cfg(not(target_family = "wasm"))]
use std::net::{IpAddr, SocketAddr, TcpStream};
#[cfg(not(target_family = "wasm"))]
use std::sync::{Arc, Mutex, MutexGuard};
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

pub const TELNET_PORT: u16 = 23;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// mDNS hostname (without `.local.`) or the IP address.
    pub name: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    /// First status report seen, e.g. `<Idle|MPos:0.000,400.000,0.000|FS:0,0>`.
    pub status: String,
}

impl Found {
    pub fn url(&self) -> String {
        telnet_url(&self.ip.to_string(), self.port)
    }
    pub fn label(&self) -> String {
        if self.name == self.ip.to_string() {
            format!("WiFi {}", self.ip)
        } else {
            format!("WiFi {} ({})", self.name, self.ip)
        }
    }
}

pub fn telnet_url(host: &str, port: u16) -> String {
    if port == TELNET_PORT { format!("telnet://{host}") } else { format!("telnet://{host}:{port}") }
}

/// Parse `telnet://host[:port]` → (host, port).
pub fn parse_telnet_url(s: &str) -> Option<(String, u16)> {
    let rest = s.strip_prefix("telnet://")?.trim_end_matches('/');
    if rest.is_empty() {
        return None;
    }
    match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        _ => Some((rest.to_string(), TELNET_PORT)),
    }
}

/// Connect, send `?`, and return the status report if this is a GRBL/FluidNC controller.
#[cfg(not(target_family = "wasm"))]
pub fn probe(addr: SocketAddr, connect_timeout: Duration) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&addr, connect_timeout).ok()?;
    s.set_nodelay(true).ok();
    s.write_all(b"?").ok()?;
    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while Instant::now() < deadline && buf.len() < 4096 {
        s.set_read_timeout(Some(Duration::from_millis(150))).ok()?;
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
        let text = String::from_utf8_lossy(&buf);
        if let Some(line) = text.lines().map(str::trim).find(|l| l.starts_with('<') && l.ends_with('>') && l.contains('|')) {
            return Some(line.to_string());
        }
    }
    None
}

#[cfg(not(target_family = "wasm"))]
fn mdns_candidates(wait: Duration) -> Vec<(String, Ipv4Addr, u16)> {
    let mut out = Vec::new();
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return out };
    let mut rxs = Vec::new();
    for ty in ["_telnet._tcp.local.", "_http._tcp.local."] {
        if let Ok(rx) = daemon.browse(ty) {
            rxs.push((ty, rx));
        }
    }
    let end = Instant::now() + wait;
    while Instant::now() < end {
        for (ty, rx) in &rxs {
            while let Ok(ev) = rx.try_recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = ev {
                    let host = info.get_hostname().trim_end_matches('.').trim_end_matches(".local").to_string();
                    // For an HTTP advertisement, the telnet server is on the default port.
                    let port = if ty.starts_with("_telnet") { info.get_port() } else { TELNET_PORT };
                    for ip in info.get_addresses_v4() {
                        out.push((host.clone(), ip, port));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for (ty, _) in &rxs {
        let _ = daemon.stop_browse(ty);
    }
    let _ = daemon.shutdown();
    out
}

/// Virtual interfaces (containers, VPNs) that won't have a laser on them.
#[cfg(not(target_family = "wasm"))]
fn is_virtual(name: &str) -> bool {
    ["docker", "br-", "veth", "virbr", "lxc", "lxd", "zt", "tailscale", "tun", "tap", "wg", "vmnet", "vboxnet"]
        .iter()
        .any(|p| name.starts_with(p))
}

#[cfg(not(target_family = "wasm"))]
fn subnet_candidates() -> Vec<Ipv4Addr> {
    let mut v = vec![Ipv4Addr::new(192, 168, 0, 1)];
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if is_virtual(&i.name) {
                continue;
            }
            if let if_addrs::IfAddr::V4(a) = i.addr {
                for cand in subnet_hosts(a.ip, a.netmask) {
                    if !v.contains(&cand) {
                        v.push(cand);
                    }
                }
            }
        }
    }
    v
}

/// Other hosts on a private interface's subnet, never more than a /22 (1022 hosts)
/// to keep the scan quick. Loopback, link-local and public addresses give none.
#[cfg(not(target_family = "wasm"))]
fn subnet_hosts(ip: Ipv4Addr, netmask: Ipv4Addr) -> impl Iterator<Item = Ipv4Addr> {
    let scan = !(ip.is_loopback() || ip.is_link_local()) && ip.is_private();
    let mask = u32::from(netmask) | 0xFFFF_FC00;
    let own = u32::from(ip);
    let net = own & mask;
    let bcast = net | !mask;
    let hosts = if scan { (net + 1)..bcast } else { 0..0 };
    hosts.filter(move |&h| h != own).map(Ipv4Addr::from)
}

/// Lock, ignoring poisoning: the guarded data (a host queue, a result map, a
/// counter) stays valid even if another probe thread panicked mid-update.
#[cfg(not(target_family = "wasm"))]
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run a full search (takes ~3 s). `progress` receives (checked, total).
#[cfg(not(target_family = "wasm"))]
pub fn search(progress: impl Fn(usize, usize) + Send + Sync + 'static) -> Vec<Found> {
    let progress = Arc::new(progress);
    // `std::thread::spawn` panics when the OS refuses a thread; use the Builder and
    // degrade (fewer probe threads, no mDNS) instead.
    let mdns = std::thread::Builder::new().spawn(|| mdns_candidates(Duration::from_millis(2500))).ok();
    let hosts = subnet_candidates();
    let total = hosts.len();
    let found: Arc<Mutex<BTreeMap<Ipv4Addr, Found>>> = Arc::default();
    let queue = Arc::new(Mutex::new(hosts));
    let checked = Arc::new(Mutex::new(0usize));
    let worker = {
        let (queue, found, checked, progress) = (queue.clone(), found.clone(), checked.clone(), progress.clone());
        move || loop {
            let Some(ip) = lock(&queue).pop() else { break };
            if let Some(st) = probe(SocketAddr::new(IpAddr::V4(ip), TELNET_PORT), Duration::from_millis(350)) {
                lock(&found).entry(ip).or_insert(Found { name: ip.to_string(), ip, port: TELNET_PORT, status: st });
            }
            let mut c = lock(&checked);
            *c += 1;
            progress(*c, total);
        }
    };
    let workers: Vec<_> = (0..128).filter_map(|_| std::thread::Builder::new().spawn(worker.clone()).ok()).collect();
    for w in workers {
        let _ = w.join();
    }
    // Whatever is left (all of it if no thread could be started) is probed here.
    worker();
    // mDNS results give names (and may live outside the scanned /24).
    for (name, ip, port) in mdns.and_then(|h| h.join().ok()).unwrap_or_default() {
        let mut map = lock(&found);
        if let Some(f) = map.get_mut(&ip) {
            f.name = name;
            f.port = port;
        } else if let Some(st) = probe(SocketAddr::new(IpAddr::V4(ip), port), Duration::from_millis(800)) {
            map.insert(ip, Found { name, ip, port, status: st });
        }
    }
    let map = lock(&found);
    map.values().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn url_parsing() {
        assert_eq!(parse_telnet_url("telnet://192.168.1.5"), Some(("192.168.1.5".into(), 23)));
        assert_eq!(parse_telnet_url("telnet://fluidnc.local:2323"), Some(("fluidnc.local".into(), 2323)));
        assert_eq!(parse_telnet_url("/dev/ttyUSB0"), None);
        assert_eq!(telnet_url("10.0.0.2", 23), "telnet://10.0.0.2");
    }

    #[test]
    fn probe_accepts_grbl_and_rejects_others() {
        let grbl = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let (ga, oa) = (grbl.local_addr().unwrap(), other.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = grbl.accept().unwrap();
            let mut b = [0u8; 1];
            s.read_exact(&mut b).unwrap();
            assert_eq!(&b, b"?");
            s.write_all(b"<Idle|MPos:0.000,400.000,0.000|FS:0,0>\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        std::thread::spawn(move || {
            let (mut s, _) = other.accept().unwrap();
            s.write_all(b"login: ").unwrap();
            std::thread::sleep(Duration::from_millis(1500));
        });
        assert_eq!(probe(ga, Duration::from_millis(500)).as_deref(), Some("<Idle|MPos:0.000,400.000,0.000|FS:0,0>"));
        assert_eq!(probe(oa, Duration::from_millis(500)), None);
    }

    #[test]
    fn url_parsing_edge_cases() {
        assert_eq!(parse_telnet_url("telnet://"), None);
        assert_eq!(parse_telnet_url("telnet://host/"), Some(("host".into(), 23)));
        assert_eq!(parse_telnet_url("telnet://host:notaport"), None);
        assert_eq!(parse_telnet_url("telnet://host:99999"), None);
        assert_eq!(parse_telnet_url("telnet://fe80::1"), Some(("fe80::1".into(), 23)), "bare IPv6 keeps the default port");
        assert_eq!(telnet_url("h", 2323), "telnet://h:2323");
        assert_eq!(parse_telnet_url(&telnet_url("10.1.2.3", 8023)), Some(("10.1.2.3".into(), 8023)));
    }

    #[test]
    fn virtual_interfaces_are_skipped() {
        for name in ["docker0", "br-1a2b", "veth12", "virbr0", "tailscale0", "tun0", "wg0", "vboxnet0"] {
            assert!(is_virtual(name), "{name}");
        }
        for name in ["eth0", "wlan0", "enp3s0", "wlp2s0", "en0", "Wi-Fi"] {
            assert!(!is_virtual(name), "{name}");
        }
    }

    #[test]
    fn subnet_hosts_cover_the_lan_but_not_self_or_broadcast() {
        let ip = Ipv4Addr::new(192, 168, 1, 37);
        let hosts: Vec<_> = subnet_hosts(ip, Ipv4Addr::new(255, 255, 255, 0)).collect();
        assert_eq!(hosts.len(), 253);
        assert_eq!(hosts.first(), Some(&Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(hosts.last(), Some(&Ipv4Addr::new(192, 168, 1, 254)));
        assert!(!hosts.contains(&ip));
    }

    #[test]
    fn subnet_hosts_cap_wide_networks_at_a_slash_22() {
        let ip = Ipv4Addr::new(10, 20, 30, 40);
        let hosts: Vec<_> = subnet_hosts(ip, Ipv4Addr::new(255, 0, 0, 0)).collect();
        assert_eq!(hosts.len(), 1021);
        assert_eq!(hosts.first(), Some(&Ipv4Addr::new(10, 20, 28, 1)));
        assert_eq!(hosts.last(), Some(&Ipv4Addr::new(10, 20, 31, 254)));
    }

    #[test]
    fn subnet_hosts_skip_public_loopback_link_local_and_tiny_networks() {
        let c = Ipv4Addr::new(255, 255, 255, 0);
        assert_eq!(subnet_hosts(Ipv4Addr::new(8, 8, 8, 8), c).count(), 0);
        assert_eq!(subnet_hosts(Ipv4Addr::new(127, 0, 0, 1), c).count(), 0);
        assert_eq!(subnet_hosts(Ipv4Addr::new(169, 254, 3, 4), c).count(), 0);
        assert_eq!(subnet_hosts(Ipv4Addr::new(192, 168, 1, 2), Ipv4Addr::new(255, 255, 255, 255)).count(), 0);
        assert_eq!(subnet_hosts(Ipv4Addr::new(192, 168, 1, 2), Ipv4Addr::new(255, 255, 255, 252)).collect::<Vec<_>>(), [Ipv4Addr::new(192, 168, 1, 1)]);
    }

    #[test]
    fn found_labels() {
        let ip = Ipv4Addr::new(192, 168, 1, 9);
        let f = Found { name: "192.168.1.9".into(), ip, port: 23, status: String::new() };
        assert_eq!(f.label(), "WiFi 192.168.1.9");
        assert_eq!(f.url(), "telnet://192.168.1.9");
        let f = Found { name: "fluidnc".into(), ip, port: 2323, status: String::new() };
        assert_eq!(f.label(), "WiFi fluidnc (192.168.1.9)");
        assert_eq!(f.url(), "telnet://192.168.1.9:2323");
    }
}
