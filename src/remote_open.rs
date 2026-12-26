use std::fs;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use url::{Host, Url};

use crate::updater;

const MAX_BYTES: u64 = 50 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
pub const INVALID_URL: &str = "msg.remote_open_invalid_url";
pub const UNSUPPORTED_FILE: &str = "msg.remote_open_unsupported_file";
pub const DOWNLOAD_FAILED: &str = "msg.remote_open_download_failed";

pub struct DownloadUrl {
    url: Url,
    filename: String,
}

#[derive(Debug)]
pub struct DownloadedFile {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl DownloadedFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub fn fixture(source: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(source.file_name().unwrap());
        fs::copy(source, &path).unwrap();
        Self { path, _dir: dir }
    }
}

impl PartialEq for DownloadedFile {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Eq for DownloadedFile {}

fn is_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !matches!(ip.octets(),
                [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0, 0..=8 | 11..=255]
                | [192, 0, 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]),
        IpAddr::V6(ip) => {
            if let Some(ip) = ip.to_ipv4_mapped() {
                return is_global_ip(ip.into());
            }
            match ip.segments() {
                [0x0064, 0xff9b, 0, 0, 0, 0, hi, lo] => {
                    is_global_ip(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)).into())
                }
                // Globally reachable assignments within the IETF protocol block.
                [0x2001, 1, 0, 0, 0, 0, 0, 1..=3]
                | [0x2001, 3, ..]
                | [0x2001, 4, 0x112, ..]
                | [0x2001, 0x20..=0x3f, ..] => true,
                [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..] => false,
                [0x2000..=0x3fff, ..] => true,
                _ => false,
            }
        }
    }
}

fn literal_ip(host: Host<&str>) -> Option<IpAddr> {
    match host {
        Host::Ipv4(ip) => Some(ip.into()),
        Host::Ipv6(ip) => Some(ip.into()),
        Host::Domain(_) => None,
    }
}

fn resolve_public(
    url: &Url,
    resolve: &mut impl FnMut(&str, u16) -> io::Result<Vec<SocketAddr>>,
) -> Result<Vec<SocketAddr>, &'static str> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(DOWNLOAD_FAILED);
    }
    let port = url
        .port_or_known_default()
        .filter(|&port| port != 0)
        .ok_or(DOWNLOAD_FAILED)?;
    let host = url.host().ok_or(DOWNLOAD_FAILED)?;
    let addresses = match host {
        Host::Domain(host) => resolve(host, port).map_err(|_| DOWNLOAD_FAILED)?,
        literal => vec![SocketAddr::new(literal_ip(literal).unwrap(), port)],
    };
    if addresses.is_empty() || addresses.iter().any(|addr| !is_global_ip(addr.ip())) {
        return Err(DOWNLOAD_FAILED);
    }
    Ok(addresses)
}

#[derive(Debug)]
struct PinnedAddresses(Vec<SocketAddr>);

impl Resolver for PinnedAddresses {
    fn resolve(
        &self,
        _uri: &Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        for &addr in &self.0 {
            if addresses.try_push(addr).is_err() {
                break;
            }
        }
        Ok(addresses)
    }
}

enum Response<R> {
    Redirect(String),
    Body(R),
}

fn request(
    url: &Url,
    addresses: Vec<SocketAddr>,
) -> Result<Response<impl Read + use<>>, &'static str> {
    #[allow(
        deprecated,
        reason = "ring builds on all supported installers without requiring CMake"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let config = ureq::config::Config::builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(300)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(provider))
                .build(),
        )
        .build();
    // TLS still authenticates the original hostname; the connector receives
    // only these verified addresses, with no second DNS lookup or proxy.
    let agent = ureq::Agent::with_parts(
        config,
        DefaultConnector::default(),
        PinnedAddresses(addresses),
    );
    let response = agent
        .get(url.as_str())
        .call()
        .map_err(|_| DOWNLOAD_FAILED)?;
    match response.status().as_u16() {
        301 | 302 | 303 | 307 | 308 => {
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .ok_or(DOWNLOAD_FAILED)?;
            Ok(Response::Redirect(location.to_owned()))
        }
        200 => Ok(Response::Body(
            response
                .into_body()
                .into_with_config()
                .limit(MAX_BYTES)
                .reader(),
        )),
        _ => Err(DOWNLOAD_FAILED),
    }
}

fn copy_download(mut body: impl Read, dest: &Path) -> Result<(), &'static str> {
    let mut file = fs::File::create(dest).map_err(|_| DOWNLOAD_FAILED)?;
    let len =
        io::copy(&mut body.by_ref().take(MAX_BYTES), &mut file).map_err(|_| DOWNLOAD_FAILED)?;
    if len == 0 || body.read(&mut [0]).map_err(|_| DOWNLOAD_FAILED)? != 0 {
        return Err(DOWNLOAD_FAILED);
    }
    Ok(())
}

impl DownloadUrl {
    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        let mut url = Url::parse(raw).map_err(|_| INVALID_URL)?;
        if url.scheme() != "https"
            || raw.contains(['\\', '\r', '\n', '\t'])
            || !raw
                .trim()
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            || !raw.trim()[8..]
                .split(['/', '?', '#'])
                .next()
                .is_some_and(|authority| !authority.is_empty() && !authority.contains('@'))
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(INVALID_URL);
        }
        if url
            .host()
            .and_then(literal_ip)
            .is_some_and(|ip| !is_global_ip(ip))
        {
            return Err(INVALID_URL);
        }
        url.set_fragment(None);
        let segment = url
            .path_segments()
            .and_then(|mut parts| parts.next_back())
            .ok_or(UNSUPPORTED_FILE)?;
        let name = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| UNSUPPORTED_FILE)?;
        let (stem, ext) = name.rsplit_once('.').ok_or(UNSUPPORTED_FILE)?;
        let ext = ext.to_ascii_lowercase();
        if stem.is_empty()
            || name.contains(['/', '\\', '\0'])
            || !matches!(ext.as_str(), "rcut" | "svg" | "dxf")
        {
            return Err(UNSUPPORTED_FILE);
        }
        let stem: String = stem
            .chars()
            .take(80)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        // The prefix also avoids reserved Windows basenames such as CON and NUL.
        Ok(Self {
            url,
            filename: format!("rigelcut-{stem}.{ext}"),
        })
    }

    pub fn start(
        self,
        repaint: impl FnOnce() + Send + 'static,
    ) -> Receiver<Result<DownloadedFile, String>> {
        updater::worker(
            move || {
                self.download(
                    |host, port| Ok((host, port).to_socket_addrs()?.collect()),
                    request,
                )
                .map_err(str::to_owned)
            },
            repaint,
        )
    }

    fn download<R: Read>(
        self,
        mut resolve: impl FnMut(&str, u16) -> io::Result<Vec<SocketAddr>>,
        mut request: impl FnMut(&Url, Vec<SocketAddr>) -> Result<Response<R>, &'static str>,
    ) -> Result<DownloadedFile, &'static str> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("rigelcut-open-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().map_err(|_| DOWNLOAD_FAILED)?;
        let path = dir.path().join(self.filename);
        let mut url = self.url;
        for _ in 0..=MAX_REDIRECTS {
            let addresses = resolve_public(&url, &mut resolve)?;
            match request(&url, addresses)? {
                Response::Redirect(location) => {
                    url = url.join(&location).map_err(|_| DOWNLOAD_FAILED)?;
                    url.set_fragment(None);
                }
                Response::Body(body) => {
                    copy_download(body, &path)?;
                    return Ok(DownloadedFile { path, _dir: dir });
                }
            }
        }
        Err(DOWNLOAD_FAILED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn validates_and_sanitizes_the_download_url() {
        for (raw, name) in [
            (
                "https://example.com/folder/My%20file.RCUT?token=a+b#ignored",
                "rigelcut-My_file.rcut",
            ),
            ("HTTPS://example.com/folder/CON.SvG", "rigelcut-CON.svg"),
            ("https://example.com/folder/job%2EDxF", "rigelcut-job.dxf"),
        ] {
            let download = DownloadUrl::parse(raw).unwrap();
            assert_eq!(download.filename, name);
            assert!(download.url.fragment().is_none());
        }
        for raw in [
            "",
            "not a URL",
            "http://example.com/a.svg",
            "file:///tmp/a.svg",
            "ftp://example.com/a.svg",
            "https://user@example.com/a.svg",
            "https://user:password@example.com/a.svg",
            "https://@example.com/a.svg",
            "https:///a.svg",
            "https:a.svg",
        ] {
            assert_eq!(DownloadUrl::parse(raw).err(), Some(INVALID_URL), "{raw}");
        }
        for raw in [
            "https://example.com/a.exe",
            "https://example.com/a.png",
            "https://example.com/job",
            "https://example.com/?file=a.dxf",
            "https://example.com/a.svg/",
            "https://example.com/a%2Fb.svg",
            "https://example.com/a%5Cb.svg",
        ] {
            assert_eq!(
                DownloadUrl::parse(raw).err(),
                Some(UNSUPPORTED_FILE),
                "{raw}"
            );
        }
    }

    #[test]
    fn classifies_public_ipv4_and_ipv6_addresses() {
        for addr in [
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.31.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::10.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2001:2::1",
            "2002::1",
            "3fff::1",
        ] {
            assert!(!is_global_ip(addr.parse().unwrap()), "{addr}");
        }
        for addr in [
            "8.8.8.8",
            "100.128.0.1",
            "192.0.0.9",
            "::ffff:1.1.1.1",
            "2606:4700::1111",
        ] {
            assert!(is_global_ip(addr.parse().unwrap()), "{addr}");
        }
    }

    #[test]
    fn private_ip_literals_are_rejected_before_resolving() {
        for host in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "[::1]",
            "[::ffff:192.168.0.1]",
        ] {
            let url = format!("https://{host}/job.svg");
            assert_eq!(DownloadUrl::parse(&url).err(), Some(INVALID_URL));
            assert_eq!(
                resolve_public(&Url::parse(&url).unwrap(), &mut |_, _| panic!(
                    "literal must not use DNS"
                )),
                Err(DOWNLOAD_FAILED)
            );
        }
    }

    #[test]
    fn well_known_nat64_prefix_requires_a_public_ipv4_address() {
        assert!(is_global_ip("64:ff9b::93.184.216.34".parse().unwrap()));
        assert!(!is_global_ip("64:ff9b::127.0.0.1".parse().unwrap()));
        assert!(!is_global_ip("64:ff9b::10.0.0.1".parse().unwrap()));
    }

    fn public_address(port: u16) -> SocketAddr {
        SocketAddr::from(([8, 8, 8, 8], port))
    }

    #[test]
    fn checks_all_dns_results_before_connecting() {
        let private = "[fd00::1]:8443".parse().unwrap();
        for ips in [vec![], vec![private], vec![public_address(8443), private]] {
            let result = DownloadUrl::parse("https://example.com:8443/job.svg")
                .unwrap()
                .download(
                    |host, port| {
                        assert_eq!((host, port), ("example.com", 8443));
                        Ok(ips.clone())
                    },
                    |_, _| -> Result<Response<Cursor<&[u8]>>, _> {
                        panic!("blocked before connecting")
                    },
                );
            assert_eq!(result.unwrap_err(), DOWNLOAD_FAILED);
        }
    }

    #[test]
    fn checks_each_redirect_before_connecting_again() {
        for (location, allowed) in [
            ("https://127.0.0.1/job.svg", false),
            ("https://[fe80::1]/job.svg", false),
            ("https://private.example/job.svg", false),
            ("http://public.example/job.svg", false),
            ("https://public.example/signed?token=abc", true),
            ("/signed?token=abc", true),
        ] {
            let mut requests = 0;
            let result = DownloadUrl::parse("https://example.com/job.svg")
                .unwrap()
                .download(
                    |host, port| {
                        Ok(vec![if host == "private.example" {
                            SocketAddr::from(([192, 168, 1, 1], port))
                        } else {
                            public_address(port)
                        }])
                    },
                    |url, addresses| {
                        assert_eq!(addresses, [public_address(443)]);
                        requests += 1;
                        if requests == 1 {
                            Ok(Response::Redirect(location.into()))
                        } else {
                            assert_eq!(url.query(), Some("token=abc"));
                            Ok(Response::Body(Cursor::new(b"art")))
                        }
                    },
                );
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(requests, if allowed { 2 } else { 1 });
        }
    }

    #[test]
    fn stops_after_ten_redirects() {
        let mut requests = 0;
        let result = DownloadUrl::parse("https://example.com/job.svg")
            .unwrap()
            .download(
                |_, port| Ok(vec![public_address(port)]),
                |_, _| -> Result<Response<Cursor<&[u8]>>, _> {
                    requests += 1;
                    Ok(Response::Redirect("/redirect".into()))
                },
            );
        assert_eq!(result.unwrap_err(), DOWNLOAD_FAILED);
        assert_eq!(requests, 11);
    }

    #[test]
    fn checks_download_size_and_cleans_up_results() {
        let url = "https://example.com/job.DXF?key=a+b";
        for (size, ok) in [(MAX_BYTES, true), (MAX_BYTES + 1, false), (0, false)] {
            let result = DownloadUrl::parse(url).unwrap().download(
                |_, port| Ok(vec![public_address(port)]),
                |target, addresses| {
                    assert_eq!(target.as_str(), url);
                    assert_eq!(addresses, [public_address(443)]);
                    Ok(Response::Body(io::repeat(1).take(size)))
                },
            );
            if ok {
                let file = result.unwrap();
                let path = file.path().to_owned();
                assert_eq!(path.extension().unwrap(), "dxf");
                assert_eq!(fs::metadata(&path).unwrap().len(), size);
                drop(file);
                assert!(!path.parent().unwrap().exists());
            } else {
                assert_eq!(result.unwrap_err(), DOWNLOAD_FAILED);
            }
        }
    }
}
