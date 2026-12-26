use crate::device::BAUD_AUTO;
use crate::machine_state::{Conn, MachineState};
use crate::model::Settings;
use crate::updater::VERSION;

fn endpoint(port: &str) -> &str {
    if port.is_empty() {
        return "None";
    }
    if let Some((_, address)) = port.split_once("://") {
        let authority = address.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@')
            || address.contains(['?', '#'])
            || port.chars().any(char::is_control)
        {
            return "[redacted endpoint]";
        }
    }
    port
}

fn error_text(error: Option<&str>, ports: [&str; 2]) -> String {
    let mut error = error
        .map(str::trim)
        .filter(|error| !error.is_empty())
        .unwrap_or("None")
        .to_owned();
    for port in ports {
        if !port.is_empty() && endpoint(port) != port {
            error = error.replace(port, endpoint(port));
        }
    }
    error
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if ["password", "passwd", "token", "secret", "api_key"]
                .iter()
                .any(|key| {
                    lower.match_indices(key).any(|(index, key)| {
                        lower[index + key.len()..]
                            .trim_start_matches(['"', '\'', ' ', '\t'])
                            .starts_with(['=', ':'])
                    })
                })
            {
                "[redacted credential line]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn format(
    settings: &Settings,
    machine: &MachineState,
    last_error: Option<&str>,
) -> String {
    let conn = machine.conn();
    let active_port = if conn == Conn::Disconnected {
        ""
    } else {
        machine.conn_port()
    };
    let baud = if settings.baud == BAUD_AUTO {
        "Auto".into()
    } else {
        settings.baud.to_string()
    };
    let detected_baud = machine
        .detected_baud()
        .map_or_else(|| "None".into(), |baud| baud.to_string());
    let last_error = error_text(last_error, [&settings.port, machine.conn_port()]);

    format!(
        "RigelCut {VERSION} ({os}/{arch})\n\
         \nController configuration (RigelCut settings)\n\
         Connection: {conn:?}\n\
         Configured endpoint: {port}\n\
         Active endpoint: {active_port}\n\
         Configured serial baud: {baud}\n\
         Detected serial baud: {detected_baud}\n\
         HTTP port: {http_port}\n\
         Wi-Fi SD upload: {sd_upload}\n\
         Bed: {width} × {height} mm\n\
         Machine origin: {origin}\n\
         S-max: {s_max}\n\
         Travel speed: {travel_speed} mm/min\n\
         Frame speed: {frame_speed} mm/min\n\
         Frame power: {frame_power}%\n\
         Return to origin: {return_to_origin}\n\
         \nLast error: {last_error}\n",
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        port = endpoint(&settings.port),
        active_port = endpoint(active_port),
        http_port = settings.http_port,
        sd_upload = settings.sd_upload,
        width = settings.bed_width,
        height = settings.bed_height,
        origin = settings.machine_origin.label(),
        s_max = settings.s_max,
        travel_speed = settings.travel_speed,
        frame_speed = settings.frame_speed,
        frame_power = settings.frame_power,
        return_to_origin = settings.return_to_origin,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DevEvent;
    use crate::model::MachineOrigin;

    #[test]
    fn reports_controller_settings_connection_and_error() {
        let settings = Settings {
            port: "telnet://fluidnc.local:2323".into(),
            bed_width: 600.0,
            bed_height: 300.0,
            s_max: 255,
            machine_origin: MachineOrigin::TopRight,
            ..Settings::default()
        };
        let mut machine = MachineState::new();
        machine.apply_event(DevEvent::Connecting(settings.port.clone()));
        machine.apply_event(DevEvent::Connected("Grbl 1.1f".into()));
        let text = format(&settings, &machine, Some("error:9\nPlease unlock"));
        assert!(text.starts_with(&format!(
            "RigelCut {VERSION} ({}/{})\n",
            std::env::consts::OS,
            std::env::consts::ARCH
        )));
        assert!(text.contains("Connection: Connected\nConfigured endpoint: telnet://fluidnc.local:2323\nActive endpoint: telnet://fluidnc.local:2323"));
        assert!(text.contains("Bed: 600 × 300 mm\nMachine origin: Back-right\nS-max: 255"));
        assert!(text.ends_with("Last error: error:9\nPlease unlock\n"));
    }

    #[test]
    fn reports_no_active_endpoint_or_error_when_missing() {
        let settings = Settings {
            port: String::new(),
            ..Settings::default()
        };
        let text = format(&settings, &MachineState::new(), None);
        assert!(text.contains(
            "Connection: Disconnected\nConfigured endpoint: None\nActive endpoint: None"
        ));
        assert!(text.contains("Configured serial baud: 115200\nDetected serial baud: None"));
        assert!(text.ends_with("Last error: None\n"));
    }

    #[test]
    fn omits_credentials_and_unrelated_settings() {
        let settings = Settings {
            port: "telnet://operator:private-value@fluidnc.local?key=private-query".into(),
            wifi_hosts: vec![(
                "telnet://other-machine.local".into(),
                "Private label".into(),
            )],
            recent_files: vec!["private-design.svg".into()],
            ..Settings::default()
        };
        let error = format!(
            "Could not connect to {}\n$Sta/Password=private-password\nToken: private-token",
            settings.port
        );
        let text = format(&settings, &MachineState::new(), Some(&error));
        assert!(!text.contains("private-"));
        assert!(!text.contains("other-machine"));
        assert!(text.contains("Configured endpoint: [redacted endpoint]"));
        assert!(text.ends_with("Last error: Could not connect to [redacted endpoint]\n[redacted credential line]\n[redacted credential line]\n"));
    }
}
