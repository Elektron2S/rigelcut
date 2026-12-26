//! Single-instance handoff. A second `rigelcut` launch (e.g. from Inkscape's
//! "Send to RigelCut") forwards its request to the running window over a Unix
//! socket or a Windows named pipe instead of opening another window.

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    /// Just bring the window to the front.
    Raise,
    /// Open / import a file.
    Open(PathBuf),
    /// Download and open / import a project from an HTTPS URL.
    OpenUrl(String),
    /// Live-link `watch` (reload whenever it changes); load the current content from `from`.
    Link { watch: PathBuf, from: PathBuf },
}

/// Decode `%XX` escapes (and `+` as space in query values).
fn percent_decode(s: &str, plus_is_space: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' if plus_is_space => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turn a URL argument into a request, or `None` if `arg` is not a URL we handle.
///
/// - `file:///path` → open that file (what the desktop entry's `%U` may pass)
/// - `rigelcut://link?watch=PATH&from=PATH` → live link (what a sandboxed
///   Snap/Flatpak Inkscape sends through the desktop portal, since it can't
///   start programs outside its sandbox)
/// - `rigelcut://open?path=PATH`
/// - `rigelcut://open?url=URL`
pub fn parse_url(arg: &str) -> Option<Msg> {
    if let Some(rest) = arg.strip_prefix("file://") {
        // file://host/path: only local files; drop an optional "localhost"
        let path = rest.strip_prefix("localhost").unwrap_or(rest);
        let path = path.split(['?', '#']).next().unwrap_or(path);
        return path.starts_with('/').then_some(path)
            .and_then(|path| local_url_path(percent_decode(path, false))).map(Msg::Open);
    }
    let rest = arg.strip_prefix("rigelcut:")?;
    let rest = rest.trim_start_matches('/');
    let (action, query) = rest.split_once('?').unwrap_or((rest, ""));
    let get = |key: &str| {
        query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == key).then(|| percent_decode(v, true))
        })
    };
    match action.trim_end_matches('/') {
        "link" => {
            let watch = local_url_path(get("watch")?)?;
            let from = match get("from") {
                Some(path) => local_url_path(path)?,
                None => watch.clone(),
            };
            Some(Msg::Link { watch, from })
        }
        "open" => get("url").map(Msg::OpenUrl)
            .or_else(|| get("path").and_then(local_url_path).map(Msg::Open)),
        _ => Some(Msg::Raise),
    }
}

pub fn is_url(arg: &str) -> bool {
    arg.starts_with("rigelcut:") || arg.starts_with("file://")
}

fn local_url_path(path: String) -> Option<PathBuf> {
    // Windows accepts both kinds of separators in UNC paths, including device namespaces.
    let network = path.trim_start().chars().take(2).filter(|&c| c == '/' || c == '\\').count() == 2;
    (!network).then(|| path.into())
}

#[cfg(unix)]
fn socket_path() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let user = std::env::var("USER").unwrap_or_default();
    Some(dir.join(format!("rigelcut-{user}.sock")))
}

#[cfg(windows)]
fn socket_path() -> Option<PathBuf> {
    let sid = windows_pipe::user_sid().ok()?;
    Some(format!("rigelcut-{sid}").into())
}

/// Try to hand the messages to a running instance. Returns true if it took them.
pub fn forward(msgs: &[Msg]) -> bool {
    socket_path().is_some_and(|path| forward_to(&path, msgs))
}

const END: &str = "\"end\"";

fn encode(msgs: &[Msg]) -> Option<String> {
    let mut payload = String::new();
    for m in msgs {
        // Fails for a path that is not valid UTF-8: let this instance open it instead.
        let json = serde_json::to_string(m).ok()?;
        payload += &json;
        payload.push('\n');
    }
    payload += END;
    payload.push('\n');
    Some(payload)
}

#[cfg(windows)]
use windows_pipe::{forward_to, listen_at};

#[cfg(unix)]
fn forward_to(path: &Path, msgs: &[Msg]) -> bool {
    let Some(payload) = encode(msgs) else { return false };
    let Ok(mut s) = UnixStream::connect(path) else { return false };
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    if s.write_all(payload.as_bytes()).is_err() {
        return false;
    }
    // wait for the ack so we know a live instance handled it
    let mut ack = String::new();
    BufReader::new(s).read_line(&mut ack).is_ok() && ack.trim() == "ok"
}

/// Start listening. Messages arrive on the returned channel; `wake` is called after each.
pub fn listen(wake: impl Fn() + Send + 'static) -> Option<Receiver<Msg>> {
    listen_at(socket_path()?, wake)
}

#[cfg(unix)]
fn listen_at(path: PathBuf, wake: impl Fn() + Send + 'static) -> Option<Receiver<Msg>> {
    // A socket file left by a crashed instance: nobody answers, so replace it.
    if path.exists() && UnixStream::connect(&path).is_err() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path).ok()?;
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                let mut r = BufReader::new(conn);
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.trim() == END {
                        break;
                    }
                    if let Ok(m) = serde_json::from_str::<Msg>(line.trim()) {
                        let _ = tx.send(m);
                    }
                    line.clear();
                }
                let _ = r.get_mut().write_all(b"ok\n");
                wake();
            }
        })
        .ok()?;
    Some(rx)
}

#[cfg(windows)]
mod windows_pipe {
    use super::*;
    use std::ffi::OsString;
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr;

    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName, traits::tokio::Listener as _};
    use interprocess::os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::runtime::{Builder, Runtime};
    use tokio::time::{sleep, timeout};
    use widestring::{U16CStr, U16CString};
    use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, LocalFree};
    use windows_sys::Win32::Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, SECURITY_MAX_SID_SIZE,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const DEADLINE: Duration = Duration::from_secs(2);

    pub(super) fn user_sid() -> io::Result<String> {
        #[repr(C)]
        struct TokenBuffer {
            user: TOKEN_USER,
            sid: [u8; SECURITY_MAX_SID_SIZE as usize],
        }
        let mut handle = ptr::null_mut();
        // The token handle and SID string are owned by this process; release each with its matching API.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(handle);
            let mut buffer = MaybeUninit::<TokenBuffer>::uninit();
            let mut actual_size = 0;
            if GetTokenInformation(
                token.as_raw_handle(), TokenUser, buffer.as_mut_ptr().cast(),
                size_of::<TokenBuffer>() as u32, &mut actual_size,
            ) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut sid = ptr::null_mut();
            if ConvertSidToStringSidW((*buffer.as_ptr()).user.User.Sid, &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let text = U16CStr::from_ptr_str(sid).to_string_lossy();
            LocalFree(sid.cast());
            Ok(text)
        }
    }

    fn runtime() -> std::io::Result<Runtime> {
        Builder::new_current_thread().enable_io().enable_time().build()
    }

    pub(super) fn forward_to(path: &Path, msgs: &[Msg]) -> bool {
        let Some(payload) = encode(msgs) else { return false };
        let Ok(rt) = runtime() else { return false };
        let mut name = OsString::from(r"\\.\pipe\");
        name.push(path);
        rt.block_on(async {
            timeout(DEADLINE, async {
                let mut options = ClientOptions::new();
                options.security_qos_flags(SECURITY_IDENTIFICATION);
                let mut stream = loop {
                    match options.open(&name) {
                        Ok(stream) => break stream,
                        Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => sleep(Duration::from_millis(10)).await,
                        Err(_) => return false,
                    }
                };
                if stream.write_all(payload.as_bytes()).await.is_err() {
                    return false;
                }
                let mut ack = String::new();
                BufReader::new(stream).read_line(&mut ack).await.is_ok() && ack.trim() == "ok"
            }).await.unwrap_or(false)
        })
    }

    pub(super) fn listen_at(path: PathBuf, wake: impl Fn() + Send + 'static) -> Option<Receiver<Msg>> {
        let rt = runtime().ok()?;
        let name = path.as_os_str().to_ns_name::<GenericNamespaced>().ok()?;
        let sddl = U16CString::from_str(format!("D:P(A;;GA;;;{})", user_sid().ok()?)).ok()?;
        let security = SecurityDescriptor::deserialize(&sddl).ok()?;
        let listener = {
            let _guard = rt.enter();
            // Interprocess sets FILE_FLAG_FIRST_PIPE_INSTANCE on the initial server.
            ListenerOptions::new().name(name).security_descriptor(security).create_tokio().ok()?
        };
        let (tx, rx): (Sender<Msg>, Receiver<Msg>) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("ipc".into()).spawn(move || {
            rt.block_on(async {
                while let Ok(stream) = listener.accept().await {
                    let _ = timeout(DEADLINE, async {
                        let mut r = BufReader::new(stream);
                        let mut line = String::new();
                        while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                            if line.trim() == END {
                                let _ = r.get_mut().write_all(b"ok\n").await;
                                break;
                            }
                            if let Ok(m) = serde_json::from_str::<Msg>(line.trim()) {
                                let _ = tx.send(m);
                            }
                            line.clear();
                        }
                    }).await;
                    wake();
                }
            });
        }).ok()?;
        Some(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_endpoint(label: &str) -> PathBuf {
        let name = format!("rigelcut-{label}-{}.sock", std::process::id());
        #[cfg(unix)]
        {
            // macOS temp dir paths may be longer than the Unix socket name limit.
            let path = Path::new("/tmp").join(name);
            let _ = std::fs::remove_file(&path);
            path
        }
        #[cfg(windows)]
        name.into()
    }

    #[test]
    fn forward_reaches_listener() {
        let path = test_endpoint("test");
        assert!(!forward_to(&path, &[Msg::Open("/x.svg".into())]));
        let rx = listen_at(path.clone(), || {}).unwrap();
        let msgs = vec![Msg::Link { watch: "/a.svg".into(), from: "/b.svg".into() }, Msg::Open("/c.png".into())];
        let remote = Msg::OpenUrl("https://example.com/design.svg".into());
        assert!(forward_to(&path, &msgs));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), msgs[0]);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), msgs[1]);
        assert!(forward_to(&path, std::slice::from_ref(&remote)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), remote);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn remote_open_decodes_the_download_url_once() {
        assert_eq!(
            parse_url("rigelcut://open?url=https%3A%2F%2Fexample.com%2Fa%2520b.svg%3Fx%3Da%2Bb%26y%3D%2526&path=/ignored"),
            Some(Msg::OpenUrl("https://example.com/a%20b.svg?x=a+b&y=%26".into())),
        );
        assert_eq!(parse_url("rigelcut://open?url=invalid"), Some(Msg::OpenUrl("invalid".into())));
        assert_eq!(parse_url("rigelcut://open?url=&path=/ignored"), Some(Msg::OpenUrl(String::new())));
    }

    #[test]
    fn urls() {
        assert_eq!(parse_url("plain.svg"), None);
        assert_eq!(parse_url("file:///home/a/My%20Drawing.svg"), Some(Msg::Open("/home/a/My Drawing.svg".into())));
        assert_eq!(parse_url("file://localhost/x.svg"), Some(Msg::Open("/x.svg".into())));
        assert_eq!(parse_url("file://otherhost/x.svg"), None);
        assert_eq!(
            parse_url("rigelcut://link?watch=%2Fhome%2Fa%2Fb+c.svg&from=/tmp/x%25.svg"),
            Some(Msg::Link { watch: "/home/a/b c.svg".into(), from: "/tmp/x%.svg".into() })
        );
        assert_eq!(parse_url("rigelcut://link/?watch=/w.svg"), Some(Msg::Link { watch: "/w.svg".into(), from: "/w.svg".into() }));
        assert_eq!(parse_url("rigelcut://open?path=/p%C3%A9.png"), Some(Msg::Open("/pé.png".into())));
        assert_eq!(parse_url("rigelcut:"), Some(Msg::Raise));
        assert_eq!(parse_url("rigelcut://link"), None);
        assert_eq!(percent_decode("50%", false), "50%");
        assert_eq!(percent_decode("%4", false), "%4");
    }

    #[test]
    fn more_urls() {
        assert_eq!(parse_url("http://example.com/x.svg"), None);
        assert_eq!(parse_url("file:///a+b.svg"), Some(Msg::Open("/a+b.svg".into())), "+ is literal in file URLs");
        assert_eq!(parse_url("file:///x.svg?query#frag"), Some(Msg::Open("/x.svg".into())));
        assert_eq!(parse_url("file:relative.svg"), None);
        assert_eq!(parse_url("rigelcut://open"), None, "open needs a path");
        assert_eq!(parse_url("rigelcut://whatever?x=1"), Some(Msg::Raise));
        assert_eq!(
            parse_url("rigelcut://link?from=/f.svg&watch=/w.svg&extra=1"),
            Some(Msg::Link { watch: "/w.svg".into(), from: "/f.svg".into() }),
            "parameter order does not matter"
        );
    }

    #[test]
    fn urls_reject_network_paths() {
        for path in [
            r"\\server\share\job.svg", "//server/share/job.svg", "%2F%5Cserver/share/job.svg",
            "%5C%5C%3F%5CUNC%5Cserver%5Cshare%5Cjob.svg",
        ] {
            assert_eq!(parse_url(&format!("rigelcut://open?path={path}")), None);
            assert_eq!(parse_url(&format!("rigelcut://link?watch={path}")), None);
            assert_eq!(parse_url(&format!("rigelcut://link?watch=/a.svg&from={path}")), None);
        }
        assert_eq!(parse_url("file://localhost/%2Fserver/share/job.svg"), None);
        assert_eq!(parse_url("rigelcut://open?path=C%3A%5CUsers%5Cjob.svg"), Some(Msg::Open(r"C:\Users\job.svg".into())));
    }

    #[test]
    fn percent_decoding_edge_cases() {
        assert_eq!(percent_decode("%41%42", false), "AB");
        assert_eq!(percent_decode("%zz", false), "%zz");
        assert_eq!(percent_decode("a+b", false), "a+b");
        assert_eq!(percent_decode("a+b", true), "a b");
        assert_eq!(percent_decode("%2B", true), "+", "encoded plus stays a plus");
        assert_eq!(percent_decode("%FF", false), "\u{FFFD}", "invalid UTF-8 is replaced, not a panic");
        assert_eq!(percent_decode("", false), "");
    }

    #[test]
    fn forward_without_listener_fails() {
        let path = test_endpoint("no-listener");
        assert!(!forward_to(&path, &[Msg::Raise]));
    }

    #[cfg(windows)]
    #[test]
    fn pipe_is_user_scoped_and_cannot_be_bound_twice() {
        let sid = windows_pipe::user_sid().unwrap();
        assert!(sid.starts_with("S-1-"));
        assert_eq!(socket_path().unwrap(), PathBuf::from(format!("rigelcut-{sid}")));

        let path = test_endpoint("exclusive");
        let _rx = listen_at(path.clone(), || {}).unwrap();
        assert!(listen_at(path, || {}).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_falls_back_instead_of_panicking() {
        use std::os::unix::ffi::OsStrExt;
        let path = test_endpoint("test-u8");
        let _rx = listen_at(path.clone(), || {}).unwrap();
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe.svg"));
        assert!(!forward_to(&path, &[Msg::Open(bad)]));
        // the listener is still alive
        assert!(forward_to(&path, &[Msg::Raise]));
        let _ = std::fs::remove_file(&path);
    }
}
