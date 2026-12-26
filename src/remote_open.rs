use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Receiver;

use url::Url;

use crate::updater;

const MAX_BYTES: u64 = 50 * 1024 * 1024;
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
                self.download(updater::stream_download)
                    .map_err(str::to_owned)
            },
            repaint,
        )
    }

    fn download(
        self,
        run: impl FnMut(&mut Command, &Path, u64) -> std::io::Result<std::process::Output>,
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
        updater::transfer_bounded(&self.url, &path, MAX_BYTES, run).map_err(|_| DOWNLOAD_FAILED)?;
        let len = fs::metadata(&path).map_err(|_| DOWNLOAD_FAILED)?.len();
        if !(1..=MAX_BYTES).contains(&len) {
            return Err(DOWNLOAD_FAILED);
        }
        Ok(DownloadedFile { path, _dir: dir })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::process::{ExitStatus, Output};

    fn exit_status(code: i32) -> ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code as u32)
        }
    }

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
    fn checks_download_size_and_cleans_up_all_results() {
        let url = "https://example.com/job.DXF?key=a+b";
        for (client, size, code, ok) in [
            ("curl", MAX_BYTES, 0, true),
            ("wget", MAX_BYTES + 1, 0, false),
            ("python3", 0, 0, false),
            ("curl", 1, 22, false),
        ] {
            let mut path = None;
            let result = DownloadUrl::parse(url)
                .unwrap()
                .download(|command, dest, max| {
                    if command.get_program() != client {
                        return Err(ErrorKind::NotFound.into());
                    }
                    assert!(command.get_args().any(|arg| arg == url));
                    assert_eq!(max, MAX_BYTES);
                    assert_eq!(dest.extension().unwrap(), "dxf");
                    fs::File::create(dest)?.set_len(size)?;
                    path = Some(dest.to_owned());
                    Ok(Output {
                        status: exit_status(code),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    })
                });
            let path = path.unwrap();
            if ok {
                let file = result.unwrap();
                assert_eq!(file.path(), path);
                assert_eq!(fs::metadata(file.path()).unwrap().len(), size);
                drop(file);
            } else {
                assert_eq!(result.unwrap_err(), DOWNLOAD_FAILED);
            }
            assert!(!path.parent().unwrap().exists());
        }
    }
}
