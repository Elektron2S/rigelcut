//! Probing a controller for its machine parameters: FluidNC's config (`$Config/Dump`) or, for
//! GRBL and older firmware, the numbered settings (`$$`), plus `$I` build info.
//!
//! [`Probe`] is the (UI-independent) command sequence, [`parse_config`] / [`parse_grbl_settings`]
//! turn the replies into a [`MachineConfig`], and [`proposals`] / [`apply`] map that onto the
//! app's [`Settings`] one checkbox at a time.

use std::time::Duration;

use crate::model::Settings;

/// Which kind of reply a [`MachineConfig`] was read from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    None,
    /// FluidNC YAML config (`$Config/Dump`).
    FluidNc,
    /// GRBL numbered settings (`$$`).
    Grbl,
}

/// What RigelCut can learn from a controller: FluidNC `config.yaml` or GRBL `$$` settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineConfig {
    pub source: Source,
    /// Firmware version from `$I` (`[VER:…]`), e.g. `3.7 FluidNC v3.7.8`.
    pub firmware: Option<String>,
    /// `axes: x: max_rate_mm_per_min` / `$110`
    pub max_rate_x: Option<f64>,
    /// `axes: y: max_rate_mm_per_min` / `$111`
    pub max_rate_y: Option<f64>,
    /// `axes: x: acceleration_mm_per_sec2` / `$120`
    pub accel_x: Option<f64>,
    /// `axes: y: acceleration_mm_per_sec2` / `$121`
    pub accel_y: Option<f64>,
    /// GRBL `$32` laser mode (None when the controller didn't say).
    pub laser_mode: Option<bool>,
    /// `Laser: pwm_hz`
    pub laser_pwm_hz: Option<u32>,
    pub name: Option<String>,
    pub board: Option<String>,
    /// `axes: x: max_travel_mm`
    pub bed_width: Option<f64>,
    /// `axes: y: max_travel_mm`
    pub bed_height: Option<f64>,
    /// Top of the laser's `speed_map` (the S value for 100 %).
    pub s_max: Option<u32>,
    /// The config has a `Laser:` spindle section.
    pub has_laser: bool,
    /// At least one of X/Y has a homing cycle.
    pub homing: bool,
}

/// Parse FluidNC's YAML config (as printed by `$Config/Dump`) into the values RigelCut uses.
///
/// This is a small indentation-based reader, enough for FluidNC's flat key/value YAML.
pub fn parse_config(text: &str) -> MachineConfig {
    let mut cfg = MachineConfig::default();
    // (indent, key) of the enclosing sections
    let mut stack: Vec<(usize, String)> = Vec::new();
    for raw in text.lines() {
        let line = strip_comment(raw);
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let Some((key, value)) = line.trim().split_once(':') else { continue };
        let key = key.trim().to_string();
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        while stack.last().is_some_and(|(i, _)| *i >= indent) {
            stack.pop();
        }
        let path: Vec<String> = stack.iter().map(|(_, k)| k.to_ascii_lowercase()).chain([key.to_ascii_lowercase()]).collect();
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        if value.is_empty() {
            if path == ["laser"] {
                cfg.has_laser = true;
            }
            stack.push((indent, key));
            continue;
        }
        match path.as_slice() {
            ["name"] => cfg.name = Some(value.to_string()),
            ["board"] => cfg.board = Some(value.to_string()),
            ["axes", "x", "max_travel_mm"] => cfg.bed_width = positive(value),
            ["axes", "y", "max_travel_mm"] => cfg.bed_height = positive(value),
            ["axes", "x" | "y", "homing", "cycle"] => cfg.homing |= value.parse::<i32>().is_ok_and(|c| c > 0),
            ["axes", "x", "max_rate_mm_per_min"] => cfg.max_rate_x = positive(value),
            ["axes", "y", "max_rate_mm_per_min"] => cfg.max_rate_y = positive(value),
            ["axes", "x", "acceleration_mm_per_sec2"] => cfg.accel_x = positive(value),
            ["axes", "y", "acceleration_mm_per_sec2"] => cfg.accel_y = positive(value),
            ["laser", "pwm_hz"] => cfg.laser_pwm_hz = positive(value).map(|v| v.round() as u32),
            ["laser", "speed_map"] => cfg.s_max = speed_map_max(value),
            _ => {}
        }
    }
    cfg
}

/// A strictly positive, finite number.
fn positive(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|x| x.is_finite() && *x > 0.0)
}

/// Parse GRBL's `$$` listing (`$130=400.000` …) into the values RigelCut uses.
///
/// Unknown settings, comments and garbage lines are ignored; a missing setting stays `None`.
pub fn parse_grbl_settings(text: &str) -> MachineConfig {
    let mut cfg = MachineConfig { source: Source::Grbl, ..Default::default() };
    for raw in text.lines() {
        let Some((key, value)) = raw.trim().strip_prefix('$').and_then(|l| l.split_once('=')) else { continue };
        let Ok(key) = key.trim().parse::<u32>() else { continue };
        let value = value.split(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("");
        let Ok(num) = value.parse::<f64>() else { continue };
        if !num.is_finite() {
            continue;
        }
        let pos = (num > 0.0).then_some(num);
        match key {
            22 => cfg.homing = num != 0.0,
            30 => cfg.s_max = pos.map(|s| s.round() as u32).filter(|s| *s >= 1),
            32 => {
                cfg.laser_mode = Some(num != 0.0);
                cfg.has_laser = num != 0.0;
            }
            110 => cfg.max_rate_x = pos,
            111 => cfg.max_rate_y = pos,
            120 => cfg.accel_x = pos,
            121 => cfg.accel_y = pos,
            130 => cfg.bed_width = pos,
            131 => cfg.bed_height = pos,
            _ => {}
        }
    }
    cfg
}

/// Firmware version from `$I`: `[VER:3.7 FluidNC v3.7.8:]` → `3.7 FluidNC v3.7.8`.
pub fn parse_build_info(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let v = l.trim().strip_prefix("[VER:")?;
        let v = v.split(':').next().unwrap_or("").trim_end_matches(']').trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

impl MachineConfig {
    /// At least one value RigelCut (or the dialog) can show was read.
    pub fn has_data(&self) -> bool {
        self.bed_width.is_some()
            || self.bed_height.is_some()
            || self.s_max.is_some()
            || self.max_rate_x.is_some()
            || self.max_rate_y.is_some()
            || self.accel_x.is_some()
            || self.accel_y.is_some()
            || self.laser_mode.is_some()
            || self.laser_pwm_hz.is_some()
            || self.has_laser
            || self.homing
    }

    /// The slower of the X/Y max rates (what a diagonal G0 can reach), if known.
    pub fn max_rate(&self) -> Option<f64> {
        match (self.max_rate_x, self.max_rate_y) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        }
    }
}

// ------------------------------------------------------------------ probe command sequence

/// What the probe is waiting on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// `$I` build info (optional).
    Info,
    /// `$Config/Dump` (FluidNC).
    Dump,
    /// `$$` (GRBL, FluidNC without a YAML dump).
    Grbl,
}

/// What to do after a reply or a timeout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keep waiting for more lines.
    Wait,
    /// Send this line (and restart the timeout).
    Send(&'static str),
    /// Everything we could read is in [`Probe::result`].
    Done,
    /// Nothing usable could be read.
    Failed(String),
}

/// The probe: `$I`, then `$Config/Dump` (FluidNC), falling back to `$$` (GRBL) when the dump is
/// rejected, empty or times out. Feed it each reply line; it says what to send next. It never
/// disconnects or blocks: a failed or silent stage only moves on to the next one.
#[derive(Debug)]
pub struct Probe {
    stage: Stage,
    lines: Vec<String>,
    firmware: Option<String>,
    cfg: MachineConfig,
}

impl Default for Probe {
    fn default() -> Self {
        Self::new()
    }
}

impl Probe {
    pub fn new() -> Self {
        Probe { stage: Stage::Info, lines: Vec::new(), firmware: None, cfg: MachineConfig::default() }
    }

    /// The first line to send.
    pub fn first_command(&self) -> &'static str {
        "$I"
    }

    /// How long to wait for the current stage before moving on.
    pub fn stage_timeout(&self) -> Duration {
        match self.stage {
            Stage::Info => Duration::from_secs(3),
            Stage::Dump | Stage::Grbl => Duration::from_secs(8),
        }
    }

    /// One line from the controller: `ok`, an `error:N` (`is_error`) or anything else.
    pub fn on_reply(&mut self, line: &str, is_error: bool) -> Step {
        if !is_error && line != "ok" {
            let keep = match self.stage {
                Stage::Info => line.starts_with("[VER:"),
                Stage::Dump => is_config_line(line),
                Stage::Grbl => line.trim_start().starts_with('$'),
            };
            if keep {
                self.lines.push(line.to_string());
            }
            return Step::Wait;
        }
        if is_error { self.failed_stage(line) } else { self.finished_stage() }
    }

    /// The current stage got no `ok` in [`Probe::stage_timeout`].
    pub fn on_timeout(&mut self) -> Step {
        self.failed_stage("timed out")
    }

    fn finished_stage(&mut self) -> Step {
        let text = std::mem::take(&mut self.lines).join("\n");
        match self.stage {
            Stage::Info => {
                self.firmware = parse_build_info(&text);
                self.stage = Stage::Dump;
                Step::Send("$Config/Dump")
            }
            Stage::Dump => {
                let cfg = parse_config(&text);
                if cfg.has_data() {
                    self.cfg = MachineConfig { source: Source::FluidNc, ..cfg };
                    Step::Done
                } else {
                    self.stage = Stage::Grbl;
                    Step::Send("$$")
                }
            }
            Stage::Grbl => {
                let cfg = parse_grbl_settings(&text);
                if cfg.has_data() {
                    self.cfg = cfg;
                    Step::Done
                } else {
                    Step::Failed("the controller reported no machine parameters".into())
                }
            }
        }
    }

    fn failed_stage(&mut self, why: &str) -> Step {
        self.lines.clear();
        match self.stage {
            Stage::Info => {
                // `$I` is only for the firmware label; carry on without it
                self.stage = Stage::Dump;
                Step::Send("$Config/Dump")
            }
            Stage::Dump => {
                self.stage = Stage::Grbl;
                Step::Send("$$")
            }
            Stage::Grbl => Step::Failed(format!("the controller didn't answer `$Config/Dump` or `$$` ({why})")),
        }
    }

    /// What was read (call after [`Step::Done`]).
    pub fn result(&self) -> MachineConfig {
        MachineConfig { firmware: self.firmware.clone(), ..self.cfg.clone() }
    }
}

// ------------------------------------------------------------------ mapping onto Settings

/// A RigelCut setting the probe can propose a value for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param {
    BedWidth,
    BedHeight,
    SMax,
    TravelSpeed,
}

impl Param {
    pub fn label(self) -> &'static str {
        match self {
            Param::BedWidth => "Bed width (X)",
            Param::BedHeight => "Bed height (Y)",
            Param::SMax => "Max S value",
            Param::TravelSpeed => "Travel speed (G0)",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Param::BedWidth | Param::BedHeight => "mm",
            Param::SMax => "",
            Param::TravelSpeed => "mm/min",
        }
    }

    /// Where the value comes from, for tooltips.
    pub fn source_hint(self, source: Source) -> &'static str {
        match (self, source) {
            (Param::BedWidth, Source::Grbl) => "$130 (X max travel)",
            (Param::BedHeight, Source::Grbl) => "$131 (Y max travel)",
            (Param::SMax, Source::Grbl) => "$30 (max spindle / laser S)",
            (Param::TravelSpeed, Source::Grbl) => "slower of $110 / $111 (max rate)",
            (Param::BedWidth, _) => "axes: x: max_travel_mm",
            (Param::BedHeight, _) => "axes: y: max_travel_mm",
            (Param::SMax, _) => "top of Laser: speed_map",
            (Param::TravelSpeed, _) => "slower of the X / Y max_rate_mm_per_min",
        }
    }

    pub fn get(self, s: &Settings) -> f64 {
        match self {
            Param::BedWidth => s.bed_width,
            Param::BedHeight => s.bed_height,
            Param::SMax => f64::from(s.s_max),
            Param::TravelSpeed => s.travel_speed,
        }
    }

    fn set(self, s: &mut Settings, v: f64) {
        match self {
            Param::BedWidth => s.bed_width = v,
            Param::BedHeight => s.bed_height = v,
            Param::SMax => s.s_max = v.round() as u32,
            Param::TravelSpeed => s.travel_speed = v,
        }
    }

    /// Values outside what the machine settings window accepts are never proposed.
    fn valid(self, v: f64) -> bool {
        match self {
            Param::BedWidth | Param::BedHeight => (10.0..=3000.0).contains(&v),
            Param::SMax => (1.0..=100000.0).contains(&v),
            Param::TravelSpeed => v >= 1.0,
        }
    }
}

/// One detected value next to the current one, with the user's tick box.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub param: Param,
    pub current: f64,
    pub detected: f64,
    /// Apply this one? Starts ticked when the values differ.
    pub accept: bool,
}

impl Proposal {
    pub fn differs(&self) -> bool {
        (self.current - self.detected).abs() > 1e-6
    }
}

/// Settings the probe can fill in, each only when the controller actually reported it.
///
/// The travel speed is only proposed to *lower* it, to the controller's max rate.
pub fn proposals(cfg: &MachineConfig, s: &Settings) -> Vec<Proposal> {
    let mut out = Vec::new();
    let mut add = |param: Param, detected: Option<f64>| {
        let Some(detected) = detected.filter(|d| param.valid(*d)) else { return };
        let current = param.get(s);
        let accept = (current - detected).abs() > 1e-6;
        out.push(Proposal { param, current, detected, accept });
    };
    add(Param::BedWidth, cfg.bed_width);
    add(Param::BedHeight, cfg.bed_height);
    add(Param::SMax, cfg.s_max.map(f64::from));
    add(Param::TravelSpeed, cfg.max_rate().filter(|r| *r < s.travel_speed));
    out
}

/// Write the ticked proposals into `s`; unticked ones leave their setting untouched.
/// Returns how many settings changed.
pub fn apply(s: &mut Settings, props: &[Proposal]) -> usize {
    let mut n = 0;
    for p in props.iter().filter(|p| p.accept && p.differs()) {
        p.param.set(s, p.detected);
        n += 1;
    }
    n
}

/// Drop a YAML `# comment` (a `#` at the start or after whitespace).
fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
    }
    line
}

/// `0=0% 1000=100%` → 1000 (the largest S value in the map).
fn speed_map_max(v: &str) -> Option<u32> {
    v.split_whitespace()
        .filter_map(|p| p.split_once('=')?.0.trim().parse::<f64>().ok())
        .fold(None, |m: Option<f64>, s| Some(m.map_or(s, |m| m.max(s))))
        .filter(|s| *s >= 1.0)
        .map(|s| s.round() as u32)
}

/// A line printed by `$Config/Dump` that is part of the YAML (not a message or status report).
pub fn is_config_line(line: &str) -> bool {
    !(line.starts_with('[') || line.starts_with('<') || line.starts_with("ALARM") || line.starts_with("Grbl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DLC32: &str = "\
board: MKS-DLC32 V2.1
name: CO2 Laser 400x400

kinematics:
  Cartesian:

axes:
  shared_stepper_disable_pin: I2SO.0

  x:
    steps_per_mm: 160         # measured: GT2 20T pulley
    max_rate_mm_per_min: 18000
    max_travel_mm: 400
    homing:
      cycle: 1
      positive_direction: false
    motor0:
      limit_neg_pin: gpio.36:high
      stepstick:
        direction_pin: I2SO.2:low

  y:
    max_travel_mm: 380.5
    homing:
      cycle: 1
      mpos_mm: 400
  z:
    max_travel_mm: 50

# CO2 laser power supply
Laser:
  pwm_hz: 1000
  output_pin: gpio.32          # board TTL pin
  speed_map: 0=0% 1000=100%

start:
  must_home: false
";

    #[test]
    fn reads_dlc32_laser_config() {
        let c = parse_config(DLC32);
        assert_eq!(c.name.as_deref(), Some("CO2 Laser 400x400"));
        assert_eq!(c.board.as_deref(), Some("MKS-DLC32 V2.1"));
        assert_eq!(c.bed_width, Some(400.0));
        assert_eq!(c.bed_height, Some(380.5));
        assert_eq!(c.s_max, Some(1000));
        assert!(c.has_laser);
        assert!(c.homing);
    }

    #[test]
    fn missing_sections() {
        let c = parse_config("name: x\naxes:\n  x:\n    max_travel_mm: 300\nPWM:\n  speed_map: 0=0% 255=100%\n");
        assert_eq!(c.bed_width, Some(300.0));
        assert_eq!(c.bed_height, None);
        assert_eq!(c.s_max, None, "speed_map outside Laser: is a spindle, not the laser");
        assert!(!c.has_laser);
        assert!(!c.homing);
    }

    #[test]
    fn speed_maps() {
        assert_eq!(speed_map_max("0=0% 255=100%"), Some(255));
        assert_eq!(speed_map_max("0=0.000% 0=12.5% 1000=100.000%"), Some(1000));
        assert_eq!(speed_map_max("junk"), None);
        assert_eq!(strip_comment("pin: gpio.1#2 # c"), "pin: gpio.1#2 ");
    }

    #[test]
    fn quoting_case_and_comments() {
        let c = parse_config("# full line comment\nname: \"Quoted Name\"\nboard: 'B1' # trailing\nAXES:\n  X:\n    MAX_TRAVEL_MM: 250\n");
        assert_eq!(c.name.as_deref(), Some("Quoted Name"));
        assert_eq!(c.board.as_deref(), Some("B1"));
        assert_eq!(c.bed_width, Some(250.0), "keys are matched case-insensitively");
    }

    #[test]
    fn sections_close_when_indent_drops() {
        // `max_travel_mm` at top level must not be read as an axis value
        let c = parse_config("axes:\n  x:\n    homing:\n      cycle: 0\n  y:\n    max_travel_mm: 200\nmax_travel_mm: 999\n");
        assert_eq!(c.bed_height, Some(200.0));
        assert_eq!(c.bed_width, None);
        assert!(!c.homing, "cycle 0 means no homing");
        let c = parse_config("axes:\n  y:\n    homing:\n      cycle: -1\n");
        assert!(!c.homing);
        let c = parse_config("axes:\n  y:\n    homing:\n      cycle: 2\n");
        assert!(c.homing);
        assert_eq!(parse_config(""), MachineConfig::default());
    }

    #[test]
    fn bad_numbers_are_ignored() {
        let c = parse_config("axes:\n  x:\n    max_travel_mm: lots\nLaser:\n  speed_map: 0=0%\n");
        assert_eq!(c.bed_width, None);
        assert_eq!(c.s_max, None, "a map whose top is 0 is useless");
        assert!(c.has_laser);
        assert_eq!(speed_map_max("0=0% 255.6=100%"), Some(256));
    }

    const FLUIDNC_FULL: &str = "\
board: MKS-DLC32 V2.1
name: Diode 300x200

axes:
  x:
    steps_per_mm: 80
    max_rate_mm_per_min: 12000
    acceleration_mm_per_sec2: 800
    max_travel_mm: 300
    homing:
      cycle: 2
  y:
    steps_per_mm: 80
    max_rate_mm_per_min: 9000.5
    acceleration_mm_per_sec2: 600
    max_travel_mm: 200
    homing:
      cycle: 1

Laser:
  pwm_hz: 5000
  output_pin: gpio.32
  speed_map: 0=0% 255=100%
";

    #[test]
    fn fluidnc_rates_accel_and_pwm() {
        let c = parse_config(FLUIDNC_FULL);
        assert_eq!((c.max_rate_x, c.max_rate_y), (Some(12000.0), Some(9000.5)));
        assert_eq!((c.accel_x, c.accel_y), (Some(800.0), Some(600.0)));
        assert_eq!(c.laser_pwm_hz, Some(5000));
        assert_eq!(c.max_rate(), Some(9000.5), "slower axis");
        assert_eq!((c.bed_width, c.bed_height, c.s_max), (Some(300.0), Some(200.0), Some(255)));
        assert!(c.homing && c.has_laser);
        // z / other sections must not leak into x / y
        let c = parse_config("axes:\n  z:\n    max_rate_mm_per_min: 500\n    acceleration_mm_per_sec2: 50\nspindle:\n  pwm_hz: 1\n");
        assert_eq!((c.max_rate_x, c.max_rate_y, c.accel_x, c.accel_y, c.laser_pwm_hz), (None, None, None, None, None));
        assert!(!c.has_data());
        // zero / negative / junk numbers are not values
        let c = parse_config("axes:\n  x:\n    max_rate_mm_per_min: 0\n    acceleration_mm_per_sec2: -5\n    max_travel_mm: nan\n");
        assert!(!c.has_data(), "{c:?}");
    }

    const GRBL: &str = "\
$0=10
$1=25
$2=0
$22=1
$30=1000.000
$31=0
$32=1
$100=250.000
$110=8000.000
$111=6000.000
$120=500.000
$121=400.000
$130=410.500
$131=300.000
$132=50.000
ok
";

    #[test]
    fn grbl_settings_listing() {
        let c = parse_grbl_settings(GRBL);
        assert_eq!(c.source, Source::Grbl);
        assert_eq!((c.bed_width, c.bed_height), (Some(410.5), Some(300.0)));
        assert_eq!(c.s_max, Some(1000));
        assert_eq!(c.laser_mode, Some(true));
        assert!(c.has_laser && c.homing);
        assert_eq!((c.max_rate_x, c.max_rate_y), (Some(8000.0), Some(6000.0)));
        assert_eq!((c.accel_x, c.accel_y), (Some(500.0), Some(400.0)));
        assert_eq!(c.max_rate(), Some(6000.0));
    }

    #[test]
    fn grbl_settings_edge_cases() {
        let c = parse_grbl_settings("$32=0\n$22=0\n$30=0\n$130=-5\n$131=abc\n$110=8000.000 (x rate)\n$x=1\n$=3\nnoise\n  $120 = 5\n$111=inf\n");
        assert_eq!(c.laser_mode, Some(false));
        assert!(!c.has_laser && !c.homing);
        assert_eq!(c.s_max, None, "$30=0 is not a usable max S");
        assert_eq!((c.bed_width, c.bed_height), (None, None));
        assert_eq!(c.max_rate_x, Some(8000.0), "trailing comment ignored");
        assert_eq!(c.accel_x, None, "spaces around = are not GRBL output");
        assert_eq!(c.max_rate_y, None);
        assert!(c.has_data(), "laser mode alone counts");
        assert!(!parse_grbl_settings("").has_data());
        assert!(!parse_grbl_settings("ok\nerror:3\n").has_data());
        assert_eq!(parse_grbl_settings("$30=255.6").s_max, Some(256));
    }

    #[test]
    fn build_info() {
        assert_eq!(parse_build_info("[VER:3.7 FluidNC v3.7.8:]\n[OPT:PH]\n").as_deref(), Some("3.7 FluidNC v3.7.8"));
        assert_eq!(parse_build_info("[OPT:V]\n[VER:1.1h.20190825:Laser]\n").as_deref(), Some("1.1h.20190825"));
        assert_eq!(parse_build_info("[VER::]\n"), None);
        assert_eq!(parse_build_info("ok"), None);
        assert_eq!(parse_build_info(""), None);
    }

    fn settings() -> Settings {
        Settings { bed_width: 400.0, bed_height: 400.0, s_max: 1000, travel_speed: 12000.0, ..Settings::default() }
    }

    #[test]
    fn proposals_cover_only_what_was_detected() {
        let s = settings();
        let none = proposals(&MachineConfig::default(), &s);
        assert!(none.is_empty(), "nothing reported, nothing proposed");

        let p = proposals(&parse_config("axes:\n  x:\n    max_travel_mm: 300\n"), &s);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].param, p[0].current, p[0].detected, p[0].accept), (Param::BedWidth, 400.0, 300.0, true));

        let p = proposals(&parse_config(FLUIDNC_FULL), &s);
        let params: Vec<Param> = p.iter().map(|p| p.param).collect();
        assert_eq!(params, [Param::BedWidth, Param::BedHeight, Param::SMax, Param::TravelSpeed]);
        let travel = p.iter().find(|p| p.param == Param::TravelSpeed).unwrap();
        assert_eq!(travel.detected, 9000.5);
    }

    #[test]
    fn matching_values_start_unticked_and_travel_speed_only_lowers() {
        let s = settings();
        let p = proposals(&parse_grbl_settings("$130=400\n$131=250\n$30=1000\n$110=20000\n$111=20000\n"), &s);
        let get = |param| p.iter().find(|p| p.param == param);
        assert!(!get(Param::BedWidth).unwrap().accept, "same as current");
        assert!(!get(Param::BedWidth).unwrap().differs());
        assert!(get(Param::BedHeight).unwrap().accept);
        assert!(get(Param::TravelSpeed).is_none(), "a faster machine never raises the G0 speed");
        let mut s2 = s.clone();
        assert_eq!(apply(&mut s2, &p), 1);
        assert_eq!((s2.bed_width, s2.bed_height, s2.s_max, s2.travel_speed), (400.0, 250.0, 1000, 12000.0));
    }

    #[test]
    fn out_of_range_values_are_never_proposed() {
        let s = settings();
        let p = proposals(&parse_grbl_settings("$130=5\n$131=99999\n$30=1000000\n"), &s);
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn apply_only_ticked_and_leaves_the_rest_unchanged() {
        let s = settings();
        let mut props = proposals(&parse_grbl_settings(GRBL), &s);
        assert_eq!(props.len(), 3 + 1, "bed x/y, s_max same -> kept, travel lowered");
        // untick bed height and travel speed
        for p in &mut props {
            if matches!(p.param, Param::BedHeight | Param::TravelSpeed) {
                p.accept = false;
            }
        }
        let mut out = s.clone();
        let n = apply(&mut out, &props);
        assert_eq!(n, 1, "only the bed width differs and is ticked");
        assert_eq!(out.bed_width, 410.5);
        assert_eq!(out.bed_height, s.bed_height);
        assert_eq!(out.s_max, s.s_max);
        assert_eq!(out.travel_speed, s.travel_speed);
        assert_eq!(out.baud, s.baud);
        assert_eq!(out.frame_speed, s.frame_speed);

        // nothing ticked: settings identical
        for p in &mut props {
            p.accept = false;
        }
        let mut same = s.clone();
        assert_eq!(apply(&mut same, &props), 0);
        assert_eq!(serde_json::to_string(&same).unwrap(), serde_json::to_string(&s).unwrap());

        // everything ticked
        for p in &mut props {
            p.accept = true;
        }
        let mut all = s.clone();
        apply(&mut all, &props);
        assert_eq!((all.bed_width, all.bed_height, all.s_max, all.travel_speed), (410.5, 300.0, 1000, 6000.0));
    }

    fn feed(p: &mut Probe, lines: &[&str]) -> Step {
        let mut last = Step::Wait;
        for l in lines {
            last = p.on_reply(l, l.starts_with("error"));
        }
        last
    }

    #[test]
    fn probe_fluidnc_sequence() {
        let mut p = Probe::new();
        assert_eq!(p.first_command(), "$I");
        assert_eq!(feed(&mut p, &["[VER:3.7 FluidNC v3.7.8:]", "[OPT:PH]"]), Step::Wait);
        assert_eq!(feed(&mut p, &["ok"]), Step::Send("$Config/Dump"));
        let dump: Vec<&str> = FLUIDNC_FULL.lines().chain(["[MSG:INFO: noise]", "ALARM:1"]).collect();
        assert_eq!(feed(&mut p, &dump), Step::Wait);
        assert_eq!(feed(&mut p, &["ok"]), Step::Done);
        let c = p.result();
        assert_eq!(c.source, Source::FluidNc);
        assert_eq!(c.firmware.as_deref(), Some("3.7 FluidNC v3.7.8"));
        assert_eq!(c.name.as_deref(), Some("Diode 300x200"));
        assert_eq!((c.bed_width, c.bed_height, c.s_max), (Some(300.0), Some(200.0), Some(255)));
    }

    #[test]
    fn probe_falls_back_to_grbl_when_the_dump_is_rejected() {
        let mut p = Probe::new();
        assert_eq!(feed(&mut p, &["[VER:1.1h.20190825:]", "ok"]), Step::Send("$Config/Dump"));
        assert_eq!(feed(&mut p, &["error:3"]), Step::Send("$$"));
        assert_eq!(feed(&mut p, &["$30=1000.000", "$32=1", "$130=410.500", "$131=300.000"]), Step::Wait);
        assert_eq!(feed(&mut p, &["ok"]), Step::Done);
        let c = p.result();
        assert_eq!(c.source, Source::Grbl);
        assert_eq!(c.firmware.as_deref(), Some("1.1h.20190825"));
        assert_eq!((c.bed_width, c.bed_height, c.s_max, c.laser_mode), (Some(410.5), Some(300.0), Some(1000), Some(true)));
    }

    #[test]
    fn probe_falls_back_on_timeout_or_empty_dump() {
        // $I unsupported (error) is not fatal
        let mut p = Probe::new();
        assert_eq!(feed(&mut p, &["error:20"]), Step::Send("$Config/Dump"));
        assert_eq!(p.stage_timeout().as_secs(), 8);
        assert_eq!(p.on_timeout(), Step::Send("$$"));
        assert_eq!(feed(&mut p, &["$130=100", "ok"]), Step::Done);
        assert_eq!(p.result().firmware, None);

        // $I silent: time out and carry on; dump answers "ok" with nothing useful
        let mut p = Probe::new();
        assert_eq!(p.stage_timeout().as_secs(), 3);
        assert_eq!(p.on_timeout(), Step::Send("$Config/Dump"));
        assert_eq!(feed(&mut p, &["ok"]), Step::Send("$$"));
        assert_eq!(feed(&mut p, &["$30=255", "ok"]), Step::Done);
        assert_eq!(p.result().s_max, Some(255));
    }

    #[test]
    fn probe_fails_cleanly_when_nothing_answers() {
        let mut p = Probe::new();
        p.on_timeout();
        p.on_timeout();
        let Step::Failed(why) = p.on_timeout() else { panic!("expected failure") };
        assert!(why.contains("timed out"), "{why}");

        let mut p = Probe::new();
        feed(&mut p, &["ok", "error:3"]);
        assert!(matches!(feed(&mut p, &["error:3"]), Step::Failed(_)));

        let mut p = Probe::new();
        feed(&mut p, &["ok", "ok"]);
        let Step::Failed(why) = feed(&mut p, &["$99=1", "ok"]) else { panic!("expected failure") };
        assert!(why.contains("no machine parameters"), "{why}");
    }

    #[test]
    fn probe_ignores_lines_from_the_wrong_stage() {
        let mut p = Probe::new();
        // status chatter / echoes during $I
        feed(&mut p, &["$G echo", "name: not-a-config", "[VER:3.7 FluidNC:]"]);
        assert_eq!(feed(&mut p, &["ok"]), Step::Send("$Config/Dump"));
        assert_eq!(p.result().firmware.as_deref(), Some("3.7 FluidNC"));
        // a "$..." line inside the dump stage is plain config noise, not a GRBL setting
        feed(&mut p, &["$130=999", "axes:", "  x:", "    max_travel_mm: 250"]);
        assert_eq!(feed(&mut p, &["ok"]), Step::Done);
        assert_eq!(p.result().bed_width, Some(250.0));
    }

    #[test]
    fn config_lines_vs_messages() {
        assert!(is_config_line("  max_travel_mm: 400"));
        assert!(is_config_line("name: x"));
        assert!(!is_config_line("[MSG:INFO: something]"));
        assert!(!is_config_line("<Idle|MPos:0,0,0>"));
        assert!(!is_config_line("ALARM:1"));
        assert!(!is_config_line("Grbl 3.7 [FluidNC]"));
        assert_eq!(strip_comment("#all comment"), "");
        assert_eq!(strip_comment("no comment"), "no comment");
    }
}
