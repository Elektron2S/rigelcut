//! Shared typed G-code parser and modal state tracker.
//!
//! Used by both the toolpath preview interpreter (`crate::gcode`, `crate::preview_png`)
//! and job resume (`crate::resume`) so line parsing, command filtering, layer markers,
//! and modal state tracking have a single source of truth.

use crate::geom::P;

/// Strip `;` comments and surrounding whitespace; returns `None` for blank/comment-only lines.
pub fn command_line(raw: &str) -> Option<&str> {
    let line = raw.split(';').next().unwrap_or("").trim();
    (!line.is_empty()).then_some(line)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Motion {
    #[default]
    Rapid,
    Linear,
    ArcCw,
    ArcCcw,
}

impl Motion {
    pub fn code(self) -> u8 {
        match self {
            Motion::Rapid => 0,
            Motion::Linear => 1,
            Motion::ArcCw => 2,
            Motion::ArcCcw => 3,
        }
    }

    pub fn is_arc(self) -> bool {
        matches!(self, Motion::ArcCw | Motion::ArcCcw)
    }

    pub fn is_cutting(self) -> bool {
        !matches!(self, Motion::Rapid)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Spindle {
    #[default]
    Off,
    /// M3 constant power.
    Cw,
    /// M4 dynamic (laser) power.
    Dynamic,
}

impl Spindle {
    pub fn is_on(self) -> bool {
        !matches!(self, Spindle::Off)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Units {
    #[default]
    Millimeters,
    Inches,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DistanceMode {
    #[default]
    Absolute,
    Incremental,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerMark {
    /// 0-based line index of the `; Layer …` comment.
    pub line: usize,
    pub label: String,
}

/// Typed words parsed from a single G-code line (comment stripped).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ParsedLine {
    /// 0-based line index in the source G-code text.
    pub line_idx: usize,
    /// True when the line contains a non-comment command streamed to the controller.
    pub is_command: bool,
    pub motion: Option<Motion>,
    pub units: Option<Units>,
    pub distance_mode: Option<DistanceMode>,
    pub spindle: Option<Spindle>,
    pub air: Option<bool>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub i: Option<f64>,
    pub j: Option<f64>,
    pub s: Option<f64>,
    pub f: Option<f64>,
}

impl ParsedLine {
    pub fn parse(line_idx: usize, raw: &str) -> Self {
        let Some(code) = command_line(raw) else {
            return ParsedLine { line_idx, ..Default::default() };
        };
        let mut parsed = ParsedLine { line_idx, is_command: true, ..Default::default() };
        for word in code.split_whitespace() {
            let mut chars = word.chars();
            let Some(first) = chars.next() else { continue };
            let Ok(v) = chars.as_str().parse::<f64>() else { continue };
            match first.to_ascii_uppercase() {
                'G' if v.fract() == 0.0 => match v as i64 {
                    0 => parsed.motion = Some(Motion::Rapid),
                    1 => parsed.motion = Some(Motion::Linear),
                    2 => parsed.motion = Some(Motion::ArcCw),
                    3 => parsed.motion = Some(Motion::ArcCcw),
                    20 => parsed.units = Some(Units::Inches),
                    21 => parsed.units = Some(Units::Millimeters),
                    90 => parsed.distance_mode = Some(DistanceMode::Absolute),
                    91 => parsed.distance_mode = Some(DistanceMode::Incremental),
                    _ => {}
                },
                'M' if v.fract() == 0.0 => match v as i64 {
                    3 => parsed.spindle = Some(Spindle::Cw),
                    4 => parsed.spindle = Some(Spindle::Dynamic),
                    5 => parsed.spindle = Some(Spindle::Off),
                    7 | 8 => parsed.air = Some(true),
                    9 => parsed.air = Some(false),
                    _ => {}
                },
                'X' => parsed.x = Some(v),
                'Y' => parsed.y = Some(v),
                'I' => parsed.i = Some(v),
                'J' => parsed.j = Some(v),
                'S' => parsed.s = Some(v),
                'F' => parsed.f = Some(v),
                _ => {}
            }
        }
        parsed
    }

    /// Incremental arc center offset (I, J), defaulting a missing component to 0.
    pub fn ij(&self) -> Option<P> {
        (self.i.is_some() || self.j.is_some()).then(|| P::new(self.i.unwrap_or(0.0), self.j.unwrap_or(0.0)))
    }

    /// Effective motion kind if this line performs a move (XY move or IJ arc), given the current modal motion.
    pub fn effective_motion(&self, current: Motion) -> Option<Motion> {
        let m = self.motion.unwrap_or(current);
        let arc = m.is_arc() && self.ij().is_some();
        (self.x.is_some() || self.y.is_some() || arc).then_some(m)
    }
}

/// Modal controller state in effect at a point in a G-code program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModalState {
    pub units: Units,
    pub distance: DistanceMode,
    pub spindle: Spindle,
    pub s: Option<f64>,
    pub f: Option<f64>,
    pub air: bool,
    pub motion: Motion,
    /// Last commanded XY position (`None` before the first move).
    pub pos: Option<P>,
}

impl ModalState {
    pub fn is_mm(&self) -> bool {
        self.units == Units::Millimeters
    }

    pub fn is_absolute(&self) -> bool {
        self.distance == DistanceMode::Absolute
    }

    pub fn apply(&mut self, line: &ParsedLine) {
        if let Some(m) = line.motion {
            self.motion = m;
        }
        if let Some(u) = line.units {
            self.units = u;
        }
        if let Some(d) = line.distance_mode {
            self.distance = d;
        }
        if let Some(sp) = line.spindle {
            self.spindle = sp;
        }
        if let Some(a) = line.air {
            self.air = a;
        }
        if let Some(s) = line.s {
            self.s = Some(s);
        }
        if let Some(f) = line.f {
            self.f = Some(f);
        }
        if line.x.is_some() || line.y.is_some() {
            let p = self.pos.unwrap_or_default();
            self.pos = Some(if self.is_absolute() {
                P::new(line.x.unwrap_or(p.x), line.y.unwrap_or(p.y))
            } else {
                P::new(p.x + line.x.unwrap_or(0.0), p.y + line.y.unwrap_or(0.0))
            });
        }
    }
}

/// A parsed G-code program with raw lines, typed per-line commands, streamed-line index,
/// and `; Layer …` markers.
#[derive(Clone, Debug)]
pub struct ParsedProgram {
    raw_lines: Vec<String>,
    lines: Vec<ParsedLine>,
    /// Original line index of each line the streamer sends (comments/blank lines are not sent).
    command_indices: Vec<usize>,
    layers: Vec<LayerMark>,
}

/// Extract the label from a `; Layer <label>` comment line, if present.
pub fn layer_label(raw: &str) -> Option<&str> {
    raw.strip_prefix("; Layer ").map(str::trim)
}

impl ParsedProgram {
    pub fn parse(gcode: &str) -> Self {
        let mut raw_lines = Vec::new();
        let mut lines = Vec::new();
        let mut command_indices = Vec::new();
        let mut layers = Vec::new();
        for (idx, raw) in gcode.lines().enumerate() {
            if let Some(label) = layer_label(raw) {
                layers.push(LayerMark { line: idx, label: label.to_string() });
            }
            let parsed = ParsedLine::parse(idx, raw);
            if parsed.is_command {
                command_indices.push(idx);
            }
            raw_lines.push(raw.to_string());
            lines.push(parsed);
        }
        ParsedProgram { raw_lines, lines, command_indices, layers }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn raw_lines(&self) -> &[String] {
        &self.raw_lines
    }

    pub fn lines(&self) -> &[ParsedLine] {
        &self.lines
    }

    pub fn command_indices(&self) -> &[usize] {
        &self.command_indices
    }

    pub fn layers(&self) -> &[LayerMark] {
        &self.layers
    }

    /// Layer containing `line`.
    pub fn layer_of(&self, line: usize) -> Option<&LayerMark> {
        self.layers.iter().rev().find(|l| l.line <= line)
    }

    /// Program line of the last acknowledged streamed line (`acked` = number of `ok`s).
    pub fn last_acked_line(&self, acked: usize) -> Option<usize> {
        acked.checked_sub(1).and_then(|i| self.command_indices.get(i).copied())
    }

    /// Modal state in effect *before* `line` runs.
    pub fn modal_at(&self, line: usize) -> ModalState {
        let mut m = ModalState::default();
        for l in &self.lines[..line.min(self.lines.len())] {
            m.apply(l);
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typed_words_comments_and_case() {
        assert!(!ParsedLine::parse(0, "  ; comment only").is_command);
        assert!(!ParsedLine::parse(1, "   ").is_command);

        let l = ParsedLine::parse(2, "g2 x10.5 y-2.5 i-5 j0.25 s500 f1200 ; arc");
        assert!(l.is_command);
        assert_eq!(l.motion, Some(Motion::ArcCw));
        assert_eq!(l.x, Some(10.5));
        assert_eq!(l.y, Some(-2.5));
        assert_eq!(l.ij(), Some(P::new(-5.0, 0.25)));
        assert_eq!(l.s, Some(500.0));
        assert_eq!(l.f, Some(1200.0));
        assert_eq!(l.effective_motion(Motion::Rapid), Some(Motion::ArcCw));
    }

    #[test]
    fn tracks_modal_state_and_incremental_moves() {
        let program = ParsedProgram::parse(
            "; header\nG20\nG91\nM4 S0\nM8\nG1 X5 Y2 S400 F600\n; Layer B\nG1 X3\nM9\nM5\n",
        );
        assert_eq!(program.len(), 10);
        assert_eq!(program.command_indices(), &[1, 2, 3, 4, 5, 7, 8, 9]);
        assert_eq!(program.layers(), &[LayerMark { line: 6, label: "B".into() }]);

        let m = program.modal_at(8);
        assert_eq!(m.units, Units::Inches);
        assert_eq!(m.distance, DistanceMode::Incremental);
        assert_eq!(m.spindle, Spindle::Dynamic);
        assert!(m.air);
        assert_eq!(m.s, Some(400.0));
        assert_eq!(m.f, Some(600.0));
        assert_eq!(m.motion, Motion::Linear);
        assert_eq!(m.pos, Some(P::new(8.0, 2.0)));
    }

    #[test]
    fn effective_motion_handles_modal_ij_arc_without_xy() {
        let l = ParsedLine::parse(0, "G3 I-10");
        assert_eq!(l.effective_motion(Motion::Linear), Some(Motion::ArcCcw));
        assert_eq!(l.ij(), Some(P::new(-10.0, 0.0)));

        let non_move = ParsedLine::parse(1, "G1 F600 S500");
        assert_eq!(non_move.effective_motion(Motion::Rapid), None);
    }
}
