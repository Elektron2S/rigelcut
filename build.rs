use std::path::Path;
use std::process::Command;

fn command_text(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_owned()).filter(|text| output.status.success() && !text.is_empty())
}

fn build_metadata() {
    let head_ref = command_text("git", &["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", "logs/HEAD", "packed-refs"]
        .into_iter()
        .chain(head_ref.as_deref())
    {
        if let Some(path) = command_text("git", &["rev-parse", "--git-path", name])
            && Path::new(&path).is_file()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    let sha = command_text("git", &["rev-parse", "--short", "HEAD"]);
    let date = if cfg!(windows) {
        command_text(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "[DateTime]::UtcNow.ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture)",
            ],
        )
    } else {
        command_text("date", &["-u", "+%Y-%m-%d"])
    };
    println!(
        "cargo:rustc-env=RIGELCUT_GIT_SHA={}",
        sha.as_deref().unwrap_or("unknown")
    );
    println!(
        "cargo:rustc-env=RIGELCUT_BUILD_DATE={}",
        date.as_deref().unwrap_or("unknown")
    );
    for name in ["TARGET", "PROFILE"] {
        println!(
            "cargo:rustc-env=RIGELCUT_{name}={}",
            std::env::var(name).unwrap_or_else(|_| "unknown".into())
        );
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/rigelcut.ico");
    build_metadata();
    // Give rigelcut.exe the RigelCut logo, so Explorer, the taskbar and the Start menu
    // shortcut show it. Only when building on Windows for Windows: the resource compiler
    // comes with the Windows toolchain.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rigelcut.ico");
        res.set("ProductName", "RigelCut");
        res.set("FileDescription", "RigelCut");
        res.compile().expect("embedding the Windows icon");
    }
}
