use std::cmp::Ordering;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use url::Url;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = "https://github.com/Elektron2S/rigelcut";
pub(crate) const RELEASE_API: &str = "https://api.github.com/repos/Elektron2S/rigelcut/releases/latest";
const USER_AGENT: &str = concat!("RigelCut/", env!("CARGO_PKG_VERSION"));
const ACCEPT: &str = "application/vnd.github+json";
const PYTHON_TRANSFER: &str = r#"
import sys
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPSHandler, HTTPRedirectHandler, Request, build_opener

class HTTPSRedirects(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlsplit(newurl).scheme != "https":
            raise ValueError("Refusing an insecure redirect")
        return super().redirect_request(req, fp, code, msg, headers, newurl)

url, timeout, agent, accept, limit, dest = sys.argv[1:]
if urlsplit(url).scheme != "https":
    raise ValueError("Expected an HTTPS URL")
headers = {"User-Agent": agent}
if accept:
    headers["Accept"] = accept

def copy_response(response, output, remaining):
    received = 0
    while chunk := response.read(65536 if remaining is None else min(65536, remaining + 1)):
        if remaining is not None:
            remaining -= len(chunk)
            if remaining < 0:
                raise ValueError("Installer exceeds its expected size")
        output.write(chunk)
        received += len(chunk)
    return received

with build_opener(HTTPSHandler(), HTTPSRedirects()).open(Request(url, headers=headers), timeout=int(timeout)) as response:
    expected = None
    if not (response.headers.get("Content-Encoding") or "").strip():
        length = response.headers.get("Content-Length", "").strip()
        if length.isascii() and length.isdecimal():
            try:
                expected = int(length)
            except ValueError:
                pass
    if not dest:
        received = copy_response(response, sys.stdout.buffer, None)
    else:
        with open(dest, "wb") as output:
            received = copy_response(response, output, int(limit))
    if expected is not None and received < expected:
        if dest:
            Path(dest).unlink()
        sys.exit(f"Incomplete download: expected {expected} bytes, received {received}")
"#;

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
    pub name: Option<String>,
    pub published_at: Option<String>,
    pub body: Option<String>,
    pub(crate) assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
    pub(crate) size: u64,
}

#[derive(Debug)]
pub enum Update {
    UpToDate,
    Available(Release),
}

pub enum Download {
    Ready(PathBuf),
    Launched(PathBuf),
    Manual(PathBuf, String),
}

impl Release {
    pub fn installer(&self) -> Option<&Asset> {
        select_asset(&self.assets, std::env::consts::OS, std::env::consts::ARCH)
    }
}

fn select_asset<'a>(assets: &'a [Asset], os: &str, arch: &str) -> Option<&'a Asset> {
    let suffix = match (os, arch) {
        ("windows", "x86_64") => "-windows-x86_64-setup.exe",
        ("macos", "aarch64") => "-macos-arm64.pkg",
        ("macos", "x86_64") => "-macos-x86_64.pkg",
        ("linux", "x86_64") => "-linux-x86_64.run",
        _ => return None,
    };
    assets.iter().find(|asset| asset.name.ends_with(suffix))
}

struct Version<'a> {
    core: [u64; 3],
    pre: Option<&'a str>,
}

fn identifiers(text: &str) -> bool {
    text.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn numeric(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn leading_zero(text: &str) -> bool {
    text.len() > 1 && text.starts_with('0')
}

fn parse_semver(text: &str) -> Option<Version<'_>> {
    let text = text.strip_prefix('v').unwrap_or(text);
    let (text, build) = text
        .split_once('+')
        .map_or((text, None), |(v, b)| (v, Some(b)));
    let (text, pre) = text
        .split_once('-')
        .map_or((text, None), |(v, p)| (v, Some(p)));
    if build.is_some_and(|b| !identifiers(b))
        || pre.is_some_and(|p| {
            !identifiers(p) || p.split('.').any(|part| numeric(part) && leading_zero(part))
        })
    {
        return None;
    }
    let mut parts = text.split('.');
    let mut core = [0; 3];
    for number in &mut core {
        let part = parts.next()?;
        if !numeric(part) || leading_zero(part) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(Version { core, pre })
}

fn compare_pre(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut b = b.split('.');
            for a in a.split('.') {
                let Some(b) = b.next() else {
                    return Ordering::Greater;
                };
                let order = match (numeric(a), numeric(b)) {
                    (true, true) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => a.cmp(b),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            if b.next().is_some() {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        }
    }
}

fn is_newer_version(current: &str, latest: &str) -> Result<bool, String> {
    let parse = |text| parse_semver(text).ok_or_else(|| format!("Invalid version: {text}"));
    let current = parse(current)?;
    let latest = parse(latest)?;
    Ok(latest
        .core
        .cmp(&current.core)
        .then_with(|| compare_pre(latest.pre, current.pre))
        .is_gt())
}

pub(crate) fn release_url(action: &str, tag: &str, name: Option<&str>) -> Url {
    let mut url = Url::parse(REPOSITORY).expect("valid repository URL");
    {
        let mut path = url
            .path_segments_mut()
            .expect("repository URL supports paths");
        path.extend(["releases", action, tag]);
        if let Some(name) = name {
            path.push(name);
        }
    }
    url
}

pub(crate) fn parse_release(bytes: &[u8]) -> Result<Release, String> {
    let release: Release = serde_json::from_slice(bytes)
        .map_err(|error| format!("Could not read the GitHub release: {error}"))?;
    if parse_semver(&release.tag_name).is_none() {
        return Err(format!("Invalid release version: {}", release.tag_name));
    }
    if release.html_url != release_url("tag", &release.tag_name, None).as_str() {
        return Err("Unexpected GitHub release page URL".into());
    }
    Ok(release)
}

pub(crate) fn transfer(
    url: &str,
    download: Option<(&Path, u64)>,
    run: impl FnMut(&mut Command) -> io::Result<Output>,
) -> Result<Vec<u8>, String> {
    let (seconds, accept) = if download.is_some() {
        ("300", "")
    } else {
        ("15", ACCEPT)
    };
    transfer_with(url, download, seconds, accept, run)
}

fn transfer_with(
    url: &str,
    download: Option<(&Path, u64)>,
    seconds: &str,
    accept: &str,
    mut run: impl FnMut(&mut Command) -> io::Result<Output>,
) -> Result<Vec<u8>, String> {
    for program in ["curl", "wget", "python3"] {
        match run_transfer(program, url, download, seconds, accept, &mut run) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("Could not run {program}: {error}")),
            Ok(output) if output.status.success() => return Ok(output.stdout),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let detail = if program == "wget" {
                    stderr
                        .lines()
                        .map(str::trim)
                        .rfind(|line| line.starts_with("HTTP/"))
                        .unwrap_or("See the release page for a manual download.")
                } else {
                    stderr.trim()
                };
                return Err(format!(
                    "GitHub request failed ({program}, {}): {detail}",
                    output.status
                ));
            }
        }
    }
    Err("Could not find curl, wget, or python3. Install one to check for updates.".into())
}

pub fn transfer_bounded(
    url: &Url,
    dest: &Path,
    max_bytes: u64,
    mut run: impl FnMut(&mut Command, &Path, u64) -> io::Result<Output>,
) -> Result<(), String> {
    // Stream to the file ourselves: wget and older versions of curl don't
    // enforce a byte limit on responses with an unknown length.
    transfer_with(url.as_str(), None, "300", "", |cmd| run(cmd, dest, max_bytes))?;
    Ok(())
}

pub fn stream_download(command: &mut Command, dest: &Path, max_bytes: u64) -> io::Result<Output> {
    let mut file = fs::File::create(dest)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().unwrap();
    let stderr_reader = thread::spawn(move || {
        let mut stderr = stderr.take(64 * 1024);
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes)?;
        io::copy(&mut stderr.into_inner(), &mut io::sink())?;
        Ok::<_, io::Error>(bytes)
    });
    let mut stdout = child.stdout.take().unwrap();
    let copied = io::copy(&mut stdout.by_ref().take(max_bytes), &mut file)
        .and_then(|_| {
            if stdout.read(&mut [0])? > 0 {
                return Err(io::Error::new(ErrorKind::InvalidData, "Download exceeds its size limit"));
            }
            Ok(())
        });
    if copied.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    let stderr = stderr_reader.join().expect("download stderr reader panicked")?;
    copied?;
    Ok(Output { status: status?, stdout: Vec::new(), stderr })
}

fn run_transfer(
    program: &str,
    url: &str,
    download: Option<(&Path, u64)>,
    seconds: &str,
    accept: &str,
    run: &mut impl FnMut(&mut Command) -> io::Result<Output>,
) -> io::Result<Output> {
    let mut url = url.to_owned();
    for _ in 0..10 {
        let output = run(&mut transfer_command(
            program, &url, download, seconds, accept,
        ))?;
        if program != "wget" || output.status.success() {
            return Ok(output);
        }
        let Some(location) = wget_redirect(&output.stderr) else {
            return Ok(output);
        };
        let next = Url::parse(&url)
            .and_then(|base| base.join(&location))
            .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
        if next.scheme() != "https" {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "Refusing an insecure redirect",
            ));
        }
        url = next.into();
    }
    Err(io::Error::new(ErrorKind::InvalidData, "Too many redirects"))
}

fn wget_redirect(stderr: &[u8]) -> Option<String> {
    let stderr = String::from_utf8_lossy(stderr);
    let response = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("HTTP/"))?;
    let status = response.split_whitespace().nth(1)?;
    if !matches!(status, "301" | "302" | "303" | "307" | "308") {
        return None;
    }
    let (_, headers) = stderr.rsplit_once(response)?;
    headers.lines().find_map(|line| {
        let (name, value) = line.trim().split_once(':')?;
        name.eq_ignore_ascii_case("Location")
            .then(|| value.trim().to_owned())
    })
}

fn transfer_command(
    program: &str,
    url: &str,
    download: Option<(&Path, u64)>,
    seconds: &str,
    accept: &str,
) -> Command {
    let mut command = Command::new(program);
    match program {
        "curl" => {
            command.args([
                "--disable",
                "-fSLs",
                "--globoff",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-time",
                seconds,
                "--user-agent",
                USER_AGENT,
            ]);
            if let Some((path, size)) = download {
                command
                    .args(["--max-filesize", &size.to_string(), "-o"])
                    .arg(path);
            } else if !accept.is_empty() {
                command.args(["--header", &format!("Accept: {accept}")]);
            }
            command.args(["--", url]);
        }
        "wget" => {
            command.args([
                "--no-config",
                "--server-response",
                "--max-redirect=0",
                "--no-verbose",
                "--tries=1",
                "--timeout",
                seconds,
                "--user-agent",
                USER_AGENT,
            ]);
            if let Some((path, _)) = download {
                command.arg("-O").arg(path);
            } else {
                command.args(["-O", "-"]);
                if !accept.is_empty() {
                    command.args(["--header", &format!("Accept: {accept}")]);
                }
            }
            command.args(["--", url]);
        }
        "python3" => {
            let (path, size) = download.unwrap_or((Path::new(""), 0));
            command
                .args([
                    "-I",
                    "-c",
                    PYTHON_TRANSFER,
                    url,
                    seconds,
                    USER_AGENT,
                    accept,
                    &size.to_string(),
                ])
                .arg(path);
        }
        _ => unreachable!(),
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
}

pub fn worker<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
    repaint: impl FnOnce() + Send + 'static,
) -> Receiver<Result<T, String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(work());
        repaint();
    });
    rx
}

pub fn check_for_updates(
    repaint: impl FnOnce() + Send + 'static,
) -> Receiver<Result<Update, String>> {
    worker(
        || {
            let data = transfer(RELEASE_API, None, Command::output)?;
            let release = parse_release(&data)?;
            if is_newer_version(VERSION, &release.tag_name)? {
                Ok(Update::Available(release))
            } else {
                Ok(Update::UpToDate)
            }
        },
        repaint,
    )
}

fn installer_path(tag: &str, asset: &Asset) -> Result<PathBuf, String> {
    if !asset.name.starts_with("RigelCut-")
        || !asset
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
        || asset.browser_download_url != release_url("download", tag, Some(&asset.name)).as_str()
        || asset.size == 0
    {
        return Err("Unexpected GitHub installer name, URL, or size".into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rigelcut-update-{}-{stamp}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|error| format!("Could not create installer directory: {error}"))?;
    Ok(dir.join(&asset.name))
}

pub fn download_update(
    release: &Release,
    repaint: impl FnOnce() + Send + 'static,
) -> Option<Receiver<Result<Download, String>>> {
    let asset = release.installer()?;
    let asset = Asset {
        name: asset.name.clone(),
        browser_download_url: asset.browser_download_url.clone(),
        size: asset.size,
    };
    let tag = release.tag_name.clone();
    Some(worker(
        move || {
            let path = installer_path(&tag, &asset)?;
            let result = download_installer(&asset, &path);
            if let Err(error) = result {
                let _ = fs::remove_file(&path);
                if let Some(dir) = path.parent() {
                    let _ = fs::remove_dir(dir);
                }
                return Err(error);
            }
            Ok(Download::Ready(path))
        },
        repaint,
    ))
}

fn download_installer(asset: &Asset, path: &Path) -> Result<(), String> {
    transfer(
        &asset.browser_download_url,
        Some((path, asset.size)),
        Command::output,
    )?;
    let size = fs::metadata(path)
        .map_err(|error| format!("Could not read the downloaded installer: {error}"))?
        .len();
    if size != asset.size {
        return Err("Downloaded installer size does not match the release".into());
    }
    Ok(())
}

pub fn launch_installer(path: &Path) -> Download {
    match installer_command(path).and_then(|mut command| {
        let mut child = command
            .stdin(Stdio::null())
            .spawn()
            .map_err(|error| format!("Could not open the installer: {error}"))?;
        thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }) {
        Ok(()) => Download::Launched(path.into()),
        Err(error) => Download::Manual(path.into(), error),
    }
}

fn installer_command(path: &Path) -> Result<Command, String> {
    match std::env::consts::OS {
        "windows" => Ok(Command::new(path)),
        "macos" => {
            let mut command = Command::new("open");
            command.arg(path);
            Ok(command)
        }
        #[cfg(target_os = "linux")]
        "linux" => {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("Could not make the installer executable: {error}"))?;
            let display = ["DISPLAY", "WAYLAND_DISPLAY"]
                .into_iter()
                .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()));
            if !display || !linux_installer_frontend() {
                return Err(
                    "No graphical dialog or terminal available. Run the installer in a terminal."
                        .into(),
                );
            }
            // The standalone installer opens its own graphical wizard or terminal.
            let mut command = Command::new("sh");
            command.arg(path);
            Ok(command)
        }
        _ => Err("Open the installer manually on this platform.".into()),
    }
}

#[cfg(target_os = "linux")]
fn linux_installer_frontend() -> bool {
    use std::os::unix::fs::PermissionsExt;

    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        [
            "zenity",
            "kdialog",
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "xterm",
        ]
        .into_iter()
        .any(|name| {
            fs::metadata(dir.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exit_status(code: i32) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code as u32)
        }
    }

    #[test]
    fn uses_the_first_installed_transfer_client_for_checks_and_downloads() {
        let path = Path::new("an installer with spaces.run");
        for download in [None, Some((path, 123))] {
            let url = if download.is_some() {
                REPOSITORY
            } else {
                RELEASE_API
            };
            let programs = ["curl", "wget", "python3"];
            for available in 0..programs.len() {
                let mut seen = Vec::new();
                let result = transfer(url, download, |command| {
                    let program = command.get_program().to_str().unwrap();
                    seen.push(program.to_owned());
                    if program != programs[available] {
                        return Err(ErrorKind::NotFound.into());
                    }
                    let args: Vec<_> = command.get_args().collect();
                    assert!(args.contains(&std::ffi::OsStr::new(url)));
                    assert!(args.contains(&std::ffi::OsStr::new(USER_AGENT)));
                    if let Some((path, _)) = download {
                        assert!(args.contains(&path.as_os_str()));
                    } else if program == "python3" {
                        assert!(args.contains(&std::ffi::OsStr::new(ACCEPT)));
                    } else {
                        assert!(args.contains(&std::ffi::OsStr::new(&format!("Accept: {ACCEPT}"))));
                    }
                    Ok(Output {
                        status: exit_status(0),
                        stdout: b"response".to_vec(),
                        stderr: vec![],
                    })
                });
                assert_eq!(result.unwrap(), b"response");
                assert_eq!(seen, programs[..=available]);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn stream_download_stops_at_the_limit_even_without_a_content_length() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download");
        for (data, ok) in [("", true), ("12345", true), ("1234567", false)] {
            let result = stream_download(Command::new("printf").arg(data), &dest, 5);
            assert_eq!(result.is_ok(), ok);
            assert_eq!(fs::read(&dest).unwrap(), &data.as_bytes()[..data.len().min(5)]);
        }
    }

    #[test]
    fn python_transfer_rejects_truncated_responses() {
        let Some(python) = ["python3", "python"].into_iter().find(|program| {
            Command::new(program)
                .args(["-I", "-c", "import sys; sys.exit(sys.version_info < (3, 8))"])
                .output()
                .is_ok_and(|output| output.status.success())
        }) else {
            eprintln!("Skipping Python transfer test: Python 3.8+ is unavailable");
            return;
        };
        let mock_response = r#"
import io
import urllib.request
from http.client import HTTPResponse
from types import SimpleNamespace

header = sys.argv.pop(1).encode()

class Socket:
    def makefile(self, *args):
        return io.BytesIO(b"HTTP/1.1 200 OK\r\n" + header + b"\r\n\r\nabc")

def open_response(*args, **kwargs):
    response = HTTPResponse(Socket())
    response.begin()
    return response

urllib.request.build_opener = lambda *args: SimpleNamespace(open=open_response)
"#;
        let script = format!("import sys\n{mock_response}\n{PYTHON_TRANSFER}");
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("download.dxf");
        for header in [
            "Connection: close",
            "Content-Length: 5",
            "Content-Length: 3",
            "Content-Length: invalid",
            "Content-Length: -1",
            "Content-Length: 5\r\nContent-Encoding: gzip",
        ] {
            let truncated = header == "Content-Length: 5";
            for path in [Path::new(""), dest.as_path()] {
                let output = Command::new(python)
                    .args(["-I", "-c", &script, header, "https://example.com/download.dxf", "15", USER_AGENT, "", "100"])
                    .arg(path)
                    .output()
                    .unwrap();
                if truncated {
                    assert!(!output.status.success());
                    assert!(String::from_utf8_lossy(&output.stderr).contains("Incomplete download: expected 5 bytes, received 3"));
                    assert!(!dest.exists());
                } else {
                    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                    if path.as_os_str().is_empty() {
                        assert_eq!(output.stdout, b"abc");
                    } else {
                        assert_eq!(fs::read(path).unwrap(), b"abc");
                        fs::remove_file(path).unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn does_not_fall_back_after_a_request_or_permission_failure() {
        let error = transfer(RELEASE_API, None, |command| {
            assert_eq!(command.get_program(), "curl");
            Ok(Output {
                status: exit_status(22),
                stdout: vec![],
                stderr: b"HTTP 403".to_vec(),
            })
        })
        .unwrap_err();
        assert!(error.contains("HTTP 403"));
        let error = transfer(RELEASE_API, None, |command| {
            assert_eq!(command.get_program(), "curl");
            Err(ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert!(error.contains("Could not run curl"));
        assert!(
            transfer(RELEASE_API, None, |_| Err(ErrorKind::NotFound.into()))
                .unwrap_err()
                .contains("Could not find curl, wget, or python3")
        );
    }

    #[test]
    fn wget_only_follows_https_redirects() {
        for (location, allowed) in [("/installer", true), ("http://example.com/file", false)] {
            let mut requests = 0;
            let result = transfer(
                RELEASE_API,
                Some((Path::new("update.run"), 123)),
                |command| {
                    if command.get_program() == "curl" {
                        return Err(ErrorKind::NotFound.into());
                    }
                    assert_eq!(command.get_program(), "wget");
                    requests += 1;
                    if requests == 1 {
                        return Ok(Output {
                        status: exit_status(8), stdout: vec![],
                        stderr: format!("  HTTP/1.1 302 Found\n  Location: {location}\n0 redirections exceeded.").into_bytes(),
                    });
                    }
                    assert_eq!(
                        command.get_args().last().unwrap(),
                        "https://api.github.com/installer"
                    );
                    Ok(Output {
                        status: exit_status(0),
                        stdout: vec![],
                        stderr: vec![],
                    })
                },
            );
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(requests, if allowed { 2 } else { 1 });
        }
    }

    #[test]
    fn semver_orders_core_and_prerelease_versions() {
        for (current, latest, newer) in [
            ("1.2.3", "v1.2.3", false),
            ("1.2.3", "1.2.3+other", false),
            ("1.2.3", "1.2.4", true),
            ("1.2.3", "1.3.0", true),
            ("1.2.3", "2.0.0", true),
            ("1.2.3", "1.1.9", false),
            ("1.2.3", "1.2.3-rc.1", false),
            ("1.2.3-rc.1", "1.2.3", true),
            ("1.2.3-rc.2", "1.2.3-rc.10", true),
            ("1.2.3-alpha", "1.2.3-alpha.1", true),
            ("1.2.3-1", "1.2.3-alpha", true),
        ] {
            assert_eq!(
                is_newer_version(current, latest),
                Ok(newer),
                "{current}, {latest}"
            );
        }
        for invalid in [
            "",
            "v",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.2.3-rc.01",
            "1.2.3+",
            "1.2.3--$",
        ] {
            assert!(parse_semver(invalid).is_none(), "{invalid}");
        }
        assert!(is_newer_version("1.2.3", "").is_err());
    }

    const TAG: &str = "v1.2.3";

    fn release_json() -> serde_json::Value {
        json!({
            "tag_name": TAG,
            "html_url": format!("{REPOSITORY}/releases/tag/{TAG}"),
            "name": "Test release",
            "published_at": "2026-01-01T00:00:00Z",
            "body": "Release notes.",
            "assets": [{
                "name": "RigelCut-1.2.3-linux-x86_64.run",
                "browser_download_url": format!("{REPOSITORY}/releases/download/{TAG}/RigelCut-1.2.3-linux-x86_64.run"),
                "size": 123,
            }]
        })
    }

    #[test]
    fn reads_github_release_metadata_and_assets() {
        let release = parse_release(release_json().to_string().as_bytes()).unwrap();
        assert_eq!(release.tag_name, TAG);
        assert_eq!(release.html_url, format!("{REPOSITORY}/releases/tag/{TAG}"));
        assert_eq!(release.name.as_deref(), Some("Test release"));
        assert_eq!(
            release.published_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(release.body.as_deref(), Some("Release notes."));
        assert_eq!(release.assets[0].size, 123);
        assert!(
            release.assets[0]
                .browser_download_url
                .ends_with(&release.assets[0].name)
        );
    }

    #[test]
    fn handles_missing_optional_metadata_and_empty_assets() {
        let mut data = release_json();
        data.as_object_mut().unwrap().remove("name");
        data["published_at"] = serde_json::Value::Null;
        data["body"] = serde_json::Value::Null;
        data["assets"] = json!([]);
        let release = parse_release(data.to_string().as_bytes()).unwrap();
        assert!(release.name.is_none() && release.published_at.is_none() && release.body.is_none());
        assert!(release.installer().is_none());
    }

    #[test]
    fn rejects_malformed_incomplete_and_unexpected_release_data() {
        assert!(parse_release(b"{").is_err());
        for field in ["tag_name", "html_url", "assets"] {
            let mut data = release_json();
            data.as_object_mut().unwrap().remove(field);
            assert!(
                parse_release(data.to_string().as_bytes()).is_err(),
                "{field}"
            );
        }
        let mut data = release_json();
        data["html_url"] = json!("https://other.example/release");
        assert!(parse_release(data.to_string().as_bytes()).is_err());
    }

    #[test]
    fn finds_only_the_platform_installer() {
        let platforms = [
            ("linux", "x86_64", "linux-x86_64.run"),
            ("macos", "aarch64", "macos-arm64.pkg"),
            ("macos", "x86_64", "macos-x86_64.pkg"),
            ("windows", "x86_64", "windows-x86_64-setup.exe"),
        ];
        let assets: Vec<_> = platforms
            .iter()
            .map(|(_, _, suffix)| Asset {
                name: format!("RigelCut-1.2.3-{suffix}"),
                browser_download_url: String::new(),
                size: 123,
            })
            .collect();
        for (index, (os, arch, _)) in platforms.into_iter().enumerate() {
            assert_eq!(
                select_asset(&assets, os, arch).unwrap().name,
                assets[index].name
            );
        }
        assert!(select_asset(&assets, "linux", "aarch64").is_none());
        assert!(select_asset(&assets[..1], "windows", "x86_64").is_none());
        assert!(select_asset(&[], "linux", "x86_64").is_none());
    }

    #[test]
    fn rejects_unsafe_installer_inputs_before_creating_a_path() {
        let mut release = parse_release(release_json().to_string().as_bytes()).unwrap();
        let asset = &mut release.assets[0];
        let url = asset.browser_download_url.clone();
        asset.browser_download_url = "https://other.example/file.run".into();
        assert!(installer_path(TAG, asset).is_err());
        asset.browser_download_url = url;
        asset.name = "../RigelCut-1.2.3-linux-x86_64.run".into();
        assert!(installer_path(TAG, asset).is_err());
    }
}
