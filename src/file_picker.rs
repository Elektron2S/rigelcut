use std::process::{Command, Stdio};
use std::time::Duration;

pub const UNAVAILABLE: &str = "No file picker. Install zenity or xdg-desktop-portal with a backend such as xdg-desktop-portal-gtk.";

pub fn available() -> bool {
    available_with(Command::new("zenity").arg("--version"), || {
        portal_version().is_some_and(|v| v > 0)
    })
}

fn available_with(zenity: &mut Command, portal_available: impl FnOnce() -> bool) -> bool {
    zenity
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
        || portal_available()
}

fn portal_version() -> Option<u32> {
    // zbus 6 has no blocking API; drive the async calls on this thread.
    zbus::block_on(async {
        let bus = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(2))
            .build()
            .await
            .ok()?;
        let reply = bus
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.portal.FileChooser", "version"),
            )
            .await
            .ok()?;
        let version: zbus::OwnedVariant = reply.body().deserialize().ok()?;
        u32::try_from(version).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_zenity_or_file_chooser_suffices() {
        assert!(available_with(&mut Command::new("/bin/true"), || panic!(
            "unneeded portal probe"
        )));
        assert!(available_with(&mut Command::new("/bin/false"), || true));
        assert!(!available_with(&mut Command::new("/bin/false"), || false));
        assert!(!available_with(&mut Command::new("/dev/null"), || false));
    }
}
