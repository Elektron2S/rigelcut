//! Short stationary test-fire pulse for aligning mirrors and the lens.
//!
//! In GRBL / FluidNC laser mode (`$32=1`) `M4` only fires while the head moves. `M3` also fires
//! while stationary, but only if the active motion mode is `G1`/`G2`/`G3`: in `G0`, which is the
//! power-up default and the mode a job ends in, the beam is held off and the controller still
//! answers `ok`. A stationary pulse is therefore `G1 F<feed> M3 S<power>` without axis words (no
//! motion), a dwell, then `M5`. `G4 P` is in **seconds** on GRBL / FluidNC (not milliseconds as on
//! Marlin).

/// Lowest / highest pulse power accepted, in percent.
pub const MIN_POWER: f64 = 0.5;
pub const MAX_POWER: f64 = 100.0;
/// Shortest / longest pulse accepted, in milliseconds.
pub const MIN_MS: u32 = 10;
pub const MAX_MS: u32 = 1000;
/// Defaults: low enough to be safe, high enough for most CO2 tubes / diodes to mark paper.
pub const DEFAULT_POWER: f64 = 10.0;
pub const DEFAULT_MS: u32 = 100;
/// Extra time after a pulse before the next one is accepted (covers status-report latency).
pub const COOLDOWN_MS: u32 = 400;

/// Feed sent along with `G1`. Nothing moves, but the controller rejects `G1` (error 22) while no
/// feed has been set since power-up.
const PULSE_FEED: u32 = 1000;

/// Clamp the configured power (%) to `MIN_POWER..=MAX_POWER`; a non-finite value becomes the default.
pub fn clamp_power(pct: f64) -> f64 {
    if pct.is_finite() { pct.clamp(MIN_POWER, MAX_POWER) } else { DEFAULT_POWER }
}

/// Clamp the configured duration (ms) to `MIN_MS..=MAX_MS`.
pub fn clamp_ms(ms: u32) -> u32 {
    ms.clamp(MIN_MS, MAX_MS)
}

/// The `S` value for `pct` percent of `s_max`: at least 1 (never a silent no-op) and at most `s_max`.
pub fn power_s(pct: f64, s_max: u32) -> u32 {
    let s_max = s_max.max(1);
    (((clamp_power(pct) / 100.0) * s_max as f64).round() as u32).clamp(1, s_max)
}

/// Seconds as a `G4 P` argument: `100` ms → `0.1`, `1000` ms → `1`.
fn seconds(ms: u32) -> String {
    let mut s = format!("{:.3}", clamp_ms(ms) as f64 / 1000.0);
    while s.contains('.') && (s.ends_with('0') || s.ends_with('.')) {
        s.pop();
    }
    s
}

/// The lines (sent one after the other) that fire one stationary pulse.
///
/// `G1`, `M3` and `S` share one line so the beam can never come on with an `S` left over from
/// earlier commands. Always ends with `M5`, `S0` and `G0`; the `G0` makes laser mode hold the beam
/// off again. There are no axis words, so the head does not move, and `G90`/`G91`, the units and
/// the work offset are left alone.
pub fn pulse_lines(power_pct: f64, ms: u32, s_max: u32) -> Vec<String> {
    vec![
        format!("G1 F{PULSE_FEED} M3 S{}", power_s(power_pct, s_max)),
        format!("G4 P{}", seconds(ms)),
        "M5".into(),
        "S0".into(),
        "G0".into(),
    ]
}

/// Why a pulse must not be fired now (`None` = allowed). `state` is the controller state from the
/// last status report (`Idle`, `Run`, `Hold:0`, `Alarm`, …). Only `Idle` is accepted.
pub fn blocked_reason(connected: bool, job_running: bool, state: Option<&str>) -> Option<&'static str> {
    if !connected {
        return Some("Connect to the machine first");
    }
    if job_running {
        return Some("A job is running");
    }
    match state {
        Some("Idle") => None,
        Some(s) if s.starts_with("Alarm") => Some("Controller is in ALARM – home ($H) or unlock ($X) first"),
        Some(s) if s.starts_with("Hold") => Some("Controller is on hold – resume or stop first"),
        Some(_) => Some("Machine is busy – wait until it is Idle"),
        None => Some("Waiting for the controller's status"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Settings;

    #[test]
    fn default_pulse_sequence() {
        let l = pulse_lines(DEFAULT_POWER, DEFAULT_MS, 1000);
        assert_eq!(l, ["G1 F1000 M3 S100", "G4 P0.1", "M5", "S0", "G0"]);
    }

    /// The beam-relevant part of the GRBL 1.1 / FluidNC parser, freshly booted.
    struct Controller {
        laser_mode: bool,
        feed: f64,
        cutting: bool,
        spindle_on: bool,
        s: f64,
    }

    impl Controller {
        fn new(laser_mode: bool) -> Self {
            Controller { laser_mode, feed: 0.0, cutting: false, spindle_on: false, s: 0.0 }
        }

        fn beam(&self) -> f64 {
            if self.spindle_on && (self.cutting || !self.laser_mode) { self.s } else { 0.0 }
        }

        /// Run `line`; `Some((beam power, seconds))` for a dwell.
        fn exec(&mut self, line: &str) -> Result<Option<(f64, f64)>, u8> {
            let words: Vec<(&str, f64)> = line.split_whitespace().map(|w| (&w[..1], w[1..].parse().unwrap())).collect();
            let get = |k| words.iter().find(|w| w.0 == k).map(|w| w.1);
            let feed = get("F").unwrap_or(self.feed);
            if words.contains(&("G", 1.0)) && feed == 0.0 {
                return Err(22); // undefined feed rate; the whole line is ignored
            }
            self.feed = feed;
            self.s = get("S").unwrap_or(self.s);
            for w in &words {
                match *w {
                    ("G", 0.0) => self.cutting = false,
                    ("G", 1.0) => self.cutting = true,
                    ("M", 3.0) => self.spindle_on = true,
                    ("M", 5.0) => self.spindle_on = false,
                    ("G", 4.0) => return Ok(Some((self.beam(), get("P").unwrap()))),
                    ("F" | "S", _) => {}
                    other => panic!("unexpected word {other:?} in {line}"),
                }
            }
            Ok(None)
        }
    }

    #[test]
    fn pulse_fires_while_stationary_with_and_without_laser_mode() {
        for laser_mode in [true, false] {
            let mut c = Controller::new(laser_mode);
            // the second pulse starts from the state the first one leaves behind
            for _ in 0..2 {
                let fired: Vec<_> = pulse_lines(10.0, 100, 1000).iter().filter_map(|l| c.exec(l).unwrap()).collect();
                assert_eq!(fired, [(100.0, 0.1)], "laser_mode={laser_mode}");
                assert_eq!(c.beam(), 0.0, "off after the pulse");
                assert!(!c.cutting && !c.spindle_on && c.s == 0.0, "left in G0 / M5 / S0");
            }
        }
    }

    #[test]
    fn laser_mode_holds_the_beam_off_without_g1() {
        let mut c = Controller::new(true);
        c.exec("M3 S100").unwrap();
        assert_eq!(c.exec("G4 P0.1"), Ok(Some((0.0, 0.1))));
        assert_eq!(c.exec("G1 M3 S100"), Err(22), "G1 needs a feed after power-up");
    }

    #[test]
    fn s_value_scales_with_s_max() {
        assert_eq!(power_s(10.0, 1000), 100);
        assert_eq!(power_s(100.0, 1000), 1000);
        assert_eq!(power_s(10.0, 255), 26); // 25.5 rounds up
        assert_eq!(power_s(50.0, 12000), 6000);
        assert_eq!(power_s(12.5, 1000), 125);
        assert_eq!(pulse_lines(50.0, 100, 255)[0], "G1 F1000 M3 S128");
    }

    #[test]
    fn s_value_is_never_zero_or_above_s_max() {
        assert_eq!(power_s(0.5, 100), 1, "0.5 % of 100 would round to 1 anyway");
        assert_eq!(power_s(0.5, 10), 1, "must not round to S0 (no pulse)");
        assert_eq!(power_s(0.0, 1000), 5, "0 is clamped to the 0.5 % minimum");
        assert_eq!(power_s(250.0, 1000), 1000);
        assert_eq!(power_s(50.0, 0), 1, "s_max 0 is treated as 1");
    }

    #[test]
    fn dwell_is_in_seconds() {
        let p = |ms| pulse_lines(10.0, ms, 1000)[1].clone();
        assert_eq!(p(50), "G4 P0.05");
        assert_eq!(p(100), "G4 P0.1");
        assert_eq!(p(250), "G4 P0.25");
        assert_eq!(p(10), "G4 P0.01");
        assert_eq!(p(1000), "G4 P1");
    }

    #[test]
    fn bounds_are_clamped() {
        assert_eq!(clamp_power(0.0), MIN_POWER);
        assert_eq!(clamp_power(-5.0), MIN_POWER);
        assert_eq!(clamp_power(1000.0), MAX_POWER);
        assert_eq!(clamp_power(12.5), 12.5);
        assert_eq!(clamp_power(f64::NAN), DEFAULT_POWER);
        assert_eq!(clamp_power(f64::INFINITY), DEFAULT_POWER);
        assert_eq!(clamp_ms(0), MIN_MS);
        assert_eq!(clamp_ms(5), MIN_MS);
        assert_eq!(clamp_ms(60_000), MAX_MS);
        assert_eq!(clamp_ms(75), 75);
        // out-of-range input still produces a bounded pulse
        assert_eq!(pulse_lines(500.0, 60_000, 1000), ["G1 F1000 M3 S1000", "G4 P1", "M5", "S0", "G0"]);
        assert_eq!(pulse_lines(-1.0, 0, 1000), ["G1 F1000 M3 S5", "G4 P0.01", "M5", "S0", "G0"]);
    }

    #[test]
    fn laser_is_always_switched_off_and_nothing_moves() {
        for (p, ms, smax) in [(0.5, 10, 1), (10.0, 100, 1000), (100.0, 1000, 255), (f64::NAN, 0, 0), (99.9, 7, 65535)] {
            let l = pulse_lines(p, ms, smax);
            assert_eq!(l.len(), 5, "{l:?}");
            assert!(l[0].starts_with("G1 F1000 M3 S"), "{l:?}");
            assert!(l[1].starts_with("G4 P"), "{l:?}");
            assert_eq!(&l[2..], ["M5", "S0", "G0"], "pulse must end with M5, S0, G0: {l:?}");
            for line in &l {
                assert!(!line.contains("G90") && !line.contains("G91") && !line.contains(['X', 'Y', 'Z']), "{line}");
                assert!(!line.contains("M4"), "M4 does not fire while stationary: {line}");
            }
        }
    }

    #[test]
    fn only_an_idle_connected_machine_may_fire() {
        assert_eq!(blocked_reason(true, false, Some("Idle")), None);
        assert!(blocked_reason(false, false, Some("Idle")).is_some(), "disconnected");
        assert!(blocked_reason(true, true, Some("Idle")).is_some(), "job running");
        for s in ["Run", "Hold:0", "Hold:1", "Jog", "Alarm", "Door:0", "Check", "Home", "Sleep"] {
            assert!(blocked_reason(true, false, Some(s)).is_some(), "{s}");
        }
        assert!(blocked_reason(true, false, Some("Alarm")).unwrap().contains("ALARM"));
        assert!(blocked_reason(true, false, Some("Hold:0")).unwrap().contains("hold"));
        assert!(blocked_reason(true, false, None).is_some(), "no status yet");
    }

    #[test]
    fn defaults_are_inside_bounds() {
        assert!((MIN_POWER..=MAX_POWER).contains(&DEFAULT_POWER));
        assert!((MIN_MS..=MAX_MS).contains(&DEFAULT_MS));
        let s = Settings::default();
        assert_eq!((s.pulse_power, s.pulse_ms), (DEFAULT_POWER, DEFAULT_MS));
    }

    #[test]
    fn old_settings_files_get_pulse_defaults() {
        let s: Settings = serde_json::from_str(r#"{"bed_width": 300, "s_max": 255}"#).unwrap();
        assert_eq!((s.pulse_power, s.pulse_ms), (DEFAULT_POWER, DEFAULT_MS));
        assert_eq!(s.s_max, 255);
        let s: Settings = serde_json::from_str(r#"{"pulse_power": 15.5, "pulse_ms": 50}"#).unwrap();
        assert_eq!((s.pulse_power, s.pulse_ms), (15.5, 50));
    }

    #[test]
    fn pulse_settings_round_trip() {
        let s = Settings { pulse_power: 12.5, pulse_ms: 80, ..Settings::default() };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!((back.pulse_power, back.pulse_ms), (12.5, 80));
    }
}
