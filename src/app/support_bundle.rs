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

fn redact_locations(mut line: &str) -> String {
    let mut redacted = String::with_capacity(line.len());
    while let Some((start, path)) = line.char_indices().find_map(|(index, ch)| {
        let tail = &line[index..];
        let bytes = tail.as_bytes();
        let scheme_char = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.');
        if tail.starts_with("/home/")
            || tail.starts_with("/Users/")
            || (ch.is_ascii_alphabetic()
                && matches!(bytes, [_, b':', b'/' | b'\\', ..])
                && !matches!(bytes, [_, b':', b'/', b'/', ..]))
        {
            Some((index, true))
        } else if ch.is_ascii_alphabetic()
            && (index == 0 || !scheme_char(&line.as_bytes()[index - 1]))
        {
            let scheme_len = bytes.iter().take_while(|b| scheme_char(b)).count();
            tail[scheme_len..]
                .starts_with("://")
                .then_some((index, false))
        } else {
            None
        }
    }) {
        let (prefix, location) = line.split_at(start);
        redacted.push_str(prefix);
        if path {
            let quoted_end = prefix
                .chars()
                .next_back()
                .filter(|ch| matches!(ch, '"' | '\'' | '“' | '‘' | '«'))
                .and_then(|quote| {
                    location[1..]
                        .find(match quote {
                            '“' => '”',
                            '‘' => '’',
                            '«' => '»',
                            other => other,
                        })
                        .map(|end| end + 1)
                });
            let end = quoted_end
                .or_else(|| {
                    location
                        .match_indices([':', '：'])
                        .find_map(|(index, delimiter)| {
                            (delimiter == "：" || location[index..].starts_with(": "))
                                .then_some(index)
                        })
                })
                .unwrap_or(location.len());
            redacted.push_str("[redacted path]");
            line = &location[end..];
        } else {
            let end = location.find(char::is_whitespace).unwrap_or(location.len());
            let end = location[..end]
                .trim_end_matches([':', ',', ';', ')', ']', '"', '\''])
                .len();
            redacted.push_str(endpoint(&location[..end]));
            line = &location[end..];
        }
    }
    redacted.push_str(line);
    redacted
}

fn error_text(error: Option<&str>) -> String {
    let error = error
        .map(str::trim)
        .filter(|error| !error.is_empty())
        .unwrap_or("None");
    error
        .lines()
        .map(|line| {
            let line = redact_locations(line);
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
                "[redacted credential line]".into()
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
    let last_error = error_text(last_error);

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

    #[test]
    fn redacts_old_endpoints_after_switching_controllers() {
        let settings = Settings {
            port: "/dev/ttyUSB0".into(),
            ..Settings::default()
        };
        let mut machine = MachineState::new();
        machine.apply_event(DevEvent::Connecting(settings.port.clone()));
        let text = format(
            &settings,
            &machine,
            Some(concat!(
                "Could not connect to telnet://operator:private-value@old-machine:23: timed out\n",
                "Previous attempts: http://old-machine?key=private-query HTTPS://old-machine#private-fragment\n",
                "Documentation: https://example.test/setup",
            )),
        );
        assert!(text.ends_with(concat!(
            "Last error: Could not connect to [redacted endpoint]: timed out\n",
            "Previous attempts: [redacted endpoint] [redacted endpoint]\n",
            "Documentation: https://example.test/setup\n",
        )));
    }

    #[test]
    fn redacts_local_file_paths_but_keeps_serial_devices() {
        let error = concat!(
            "Open failed: reading project /home/alice/My project.rcut: No such file or directory\n",
            "Parsing project ‘/Users/alice/Private Design.rcut’ failed\n",
            "Reading project C:\\Users\\alice\\My project.rcut: Access denied\n",
            "Reading project D:/Projects/private.rcut: Access denied\n",
            "Controller /dev/ttyUSB0: Permission denied",
        );
        assert_eq!(
            error_text(Some(error)),
            concat!(
                "Open failed: reading project [redacted path]: No such file or directory\n",
                "Parsing project ‘[redacted path]’ failed\n",
                "Reading project [redacted path]: Access denied\n",
                "Reading project [redacted path]: Access denied\n",
                "Controller /dev/ttyUSB0: Permission denied",
            )
        );
    }

    #[test]
    fn preserves_preset_read_failure_after_full_width_colon() {
        assert_eq!(
            error_text(Some(concat!(
                "/Users/alice/presets.json を読み込めませんでした：Permission denied\n",
                "无法读取 /home/alice/presets.json：Permission denied",
            ))),
            "[redacted path]：Permission denied\n无法读取 [redacted path]：Permission denied",
        );
    }
}
