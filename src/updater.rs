use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use url::Url;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = "https://github.com/Elektron2S/rigelcut";
const RELEASE_API: &str = "https://api.github.com/repos/Elektron2S/rigelcut/releases/latest";

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
    pub name: Option<String>,
    pub published_at: Option<String>,
    pub body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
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

fn release_url(action: &str, tag: &str, name: Option<&str>) -> Url {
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

fn parse_release(bytes: &[u8]) -> Result<Release, String> {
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

fn curl(seconds: &str) -> Command {
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "-fSLs",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        seconds,
        "--user-agent",
        concat!("RigelCut/", env!("CARGO_PKG_VERSION")),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
}

fn curl_output(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command
        .output()
        .map_err(|error| format!("Could not run curl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "GitHub request failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn worker<T: Send + 'static>(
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
            let data = curl_output(curl("15").args([
                "--header",
                "Accept: application/vnd.github+json",
                RELEASE_API,
            ]))?;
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
    curl_output(
        curl("300")
            .args(["--max-filesize", &asset.size.to_string(), "-o"])
            .arg(path)
            .args(["--", &asset.browser_download_url]),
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
