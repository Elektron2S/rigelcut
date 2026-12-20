use std::path::Path;
use std::sync::mpsc::Sender;

use eframe::egui;

pub(super) fn available_path(path: Option<&Path>) -> Result<&Path, &'static str> {
    let path = path.ok_or("No job history file is configured")?;
    match path.metadata() {
        Ok(metadata) if metadata.is_file() => Ok(path),
        Ok(_) => Err("The job history path is not a file"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err("The job history file does not exist")
        }
        Err(_) => Err("The job history file is not accessible"),
    }
}

pub(super) fn open_in_background(
    path: Option<&Path>,
    ctx: egui::Context,
    errors: Sender<String>,
) -> Result<(), String> {
    spawn_opener(path, ctx, errors, open_file)
}

fn spawn_opener(
    path: Option<&Path>,
    ctx: egui::Context,
    errors: Sender<String>,
    open: impl FnOnce(&Path) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let path = available_path(path)?.to_owned();
    std::thread::Builder::new()
        .name("job-history-opener".into())
        .spawn(move || {
            let result = std::path::absolute(path)
                .map_err(|err| err.to_string())
                .and_then(|path| open(&path));
            if let Err(err) = result {
                let _ = errors.send(err);
                ctx.request_repaint();
            }
        })
        .map(|_| ())
        .map_err(|err| err.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum Opener {
    Command(&'static str),
    WindowsShell,
}

fn opener_for(os: &str) -> Option<Opener> {
    match os {
        "linux" => Some(Opener::Command("xdg-open")),
        "macos" => Some(Opener::Command("open")),
        "windows" => Some(Opener::WindowsShell),
        _ => None,
    }
}

fn open_file(path: &Path) -> Result<(), String> {
    match opener_for(std::env::consts::OS) {
        Some(Opener::Command(program)) => run_opener(program, path),
        #[cfg(windows)]
        Some(Opener::WindowsShell) => open_in_windows_shell(path),
        _ => Err("Opening files is not supported on this platform".into()),
    }
}

fn run_opener(program: &str, path: &Path) -> Result<(), String> {
    let status = std::process::Command::new(program)
        .arg(path)
        .status()
        .map_err(|err| format!("Could not run {program}: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} failed ({status})"))
    }
}

#[cfg(windows)]
fn open_in_windows_shell(path: &Path) -> Result<(), String> {
    use std::ptr::{null, null_mut};
    use widestring::U16CString;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SE_ERR_NOASSOC, ShellExecuteW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = U16CString::from_os_str(path).map_err(|err| err.to_string())?;
    // Shell extensions may use COM; pair successful initialization on this thread with cleanup.
    let result = unsafe {
        let hr = CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        if hr < 0 {
            return Err(format!(
                "Could not initialize the Windows shell (0x{hr:08x})"
            ));
        }
        let result = ShellExecuteW(
            null_mut(),
            null(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
        CoUninitialize();
        result as isize
    };
    match result {
        33.. => Ok(()),
        code if code == SE_ERR_NOASSOC as isize => {
            Err("No app is associated with the job history file".into())
        }
        code => Err(format!(
            "Windows could not open the file (shell error {code})"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn selects_native_opener() {
        assert_eq!(opener_for("linux"), Some(Opener::Command("xdg-open")));
        assert_eq!(opener_for("macos"), Some(Opener::Command("open")));
        assert_eq!(opener_for("windows"), Some(Opener::WindowsShell));
        assert_eq!(opener_for("unknown"), None);
    }

    #[test]
    fn only_enables_open_file_for_an_existing_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = root.join("Cargo.toml");
        let missing = root.join("nonexistent-job-history.jsonl");
        assert_eq!(available_path(Some(&file)), Ok(file.as_path()));
        assert!(available_path(Some(root)).is_err());
        assert!(available_path(None).is_err());
        let reason = available_path(Some(&missing)).unwrap_err();
        assert_eq!(reason, "The job history file does not exist");
        let (errors, _) = mpsc::channel();
        assert_eq!(
            open_in_background(Some(&missing), egui::Context::default(), errors).unwrap_err(),
            reason,
        );
    }

    #[test]
    fn another_open_can_finish_while_the_first_viewer_is_running() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let ctx = egui::Context::default();
        let (errors, received) = mpsc::channel();
        let (started, first_started) = mpsc::channel();
        let (release, wait_for_release) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        spawn_opener(Some(&file), ctx.clone(), errors.clone(), move |_| {
            started.send(()).unwrap();
            wait_for_release.recv().unwrap();
            Err("first opener failed".into())
        })
        .unwrap();
        first_started.recv_timeout(timeout).unwrap();

        spawn_opener(Some(&file), ctx, errors, |_| {
            Err("second opener failed".into())
        })
        .unwrap();
        let second = received.recv_timeout(timeout);
        release.send(()).unwrap();
        assert_eq!(second.unwrap(), "second opener failed");
        assert_eq!(
            received.recv_timeout(timeout).unwrap(),
            "first opener failed"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn reports_spawn_and_exit_failures() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = root.join("Cargo.toml");
        let missing_program = root.join("nonexistent-opener");
        assert!(
            run_opener(missing_program.to_str().unwrap(), &file)
                .unwrap_err()
                .starts_with("Could not run ")
        );
        assert!(
            run_opener("false", &file)
                .unwrap_err()
                .contains("exit status: 1")
        );
    }
}
