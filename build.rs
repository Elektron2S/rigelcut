fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/rigelcut.ico");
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
