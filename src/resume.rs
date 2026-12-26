//! Resuming an interrupted job: map controller acknowledgements back to program
//! lines, suggest a safe restart point and build the resume program.
//!
//! ```text
//!  Job streaming ──ok──► acked count (device.rs, exact at JobFinished)
//!        │ Stop / error / ALARM / disconnect
//!        ▼
//!  Program::new(gcode) ── last_acked_line(acked) ── suggest(acked, stop_pos)
//!        │                                              │
//!        ▼                                              ▼
//!  user picks "start of layer X" or "line N" ──► build(from) ──► confirm ──► StartJob
//! ```
//!
//! An `ok` means the controller *parsed* a line into its planner, not that it ran,
//! so the last acknowledged line is ahead of the laser by up to a planner's worth
//! of moves. The suggestion therefore backs off from it (and, when the head's stop
//! position is known, starts at the move the head was actually on).
//!
//! Line numbers here are 0-based indices into `gcode.lines()`; the UI shows them 1-based.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use crate::gcode_parse::{LayerMark, ModalState, Motion, ParsedProgram, Spindle};
use crate::geom::P;

/// Streamed lines to back off from the last acknowledged one when the stop
/// position is unknown (FluidNC's planner holds 16+ moves plus the RX buffer).
pub const PLANNER_MARGIN: usize = 32;
/// Motion lines to back off from the move the head stopped on.
pub const POS_MARGIN: usize = 2;
/// How far back from the last acknowledged line to look for the stop position.
const POS_WINDOW: usize = 128;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobCheckpoint {
    pub version: u32,
    #[serde(default, skip_serializing)]
    pub gcode: String,
    pub last_acked_line: Option<usize>,
    pub acked_count: usize,
    pub floor: usize,
    pub wpos: Option<[f64; 2]>,
    pub mpos: Option<[f64; 3]>,
    pub port: String,
    pub reason: Option<String>,
    pub updated_at_secs: u64,
}

impl JobCheckpoint {
    pub const VERSION: u32 = 2;

    pub fn default_path() -> Option<PathBuf> {
        crate::model::config_path("resume_checkpoint.json")
    }

    fn gcode_path(path: &Path) -> PathBuf {
        path.with_extension("gcode")
    }

    /// Install the program before publishing progress for a new stream.
    pub fn save_gcode_to(&self, path: &Path) -> io::Result<()> {
        // Never pair stale progress with a different program, even if interrupted here.
        Self::remove_if_exists(path)?;
        crate::model::write_atomic(&Self::gcode_path(path), self.gcode.as_bytes())
    }

    /// Publish progress for the previously saved program.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        crate::model::write_atomic(path, &json)
    }

    pub fn load_from(path: &Path) -> io::Result<Option<Self>> {
        let json = match std::fs::read(path) {
            Ok(json) => json,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut checkpoint: Self = serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        match checkpoint.version {
            1 => {}
            Self::VERSION => {
                checkpoint.gcode = std::fs::read_to_string(Self::gcode_path(path)).map_err(|err| {
                    if err.kind() == io::ErrorKind::NotFound {
                        io::Error::new(io::ErrorKind::InvalidData, "missing resume checkpoint G-code")
                    } else {
                        err
                    }
                })?;
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported resume checkpoint version")),
        }
        let len = checkpoint.gcode.lines().count();
        if checkpoint.floor >= len.max(1)
            || checkpoint.last_acked_line.is_some_and(|line| line >= len || line < checkpoint.floor)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid resume checkpoint line"));
        }
        Ok(Some(checkpoint))
    }

    pub fn clear_at(path: &Path) -> io::Result<()> {
        Self::remove_if_exists(path)?;
        Self::remove_if_exists(&Self::gcode_path(path))
    }

    fn remove_if_exists(path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

fn fmt(v: f64) -> String {
    let mut s = format!("{v:.3}");
    while s.contains('.') && (s.ends_with('0') || s.ends_with('.')) {
        s.pop();
    }
    if s == "-0" {
        s = "0".into();
    }
    s
}

#[derive(Debug)]
pub struct ResumeProgram {
    pub gcode: String,
    /// Line the program actually resumes from (may be earlier than requested:
    /// a raster/fill row restarts at its lead-in).
    pub from: usize,
    /// Lines before `from`'s line in `gcode` (header + modal restore + reposition).
    pub preamble: usize,
    /// Generated spindle command inserted among the original lines.
    pub spindle_line: Option<usize>,
}

impl ResumeProgram {
    /// Map acknowledgments in the rebuilt program back to the original G-code.
    pub fn last_original_acked_line(&self, run: &Program, acked: usize) -> Option<usize> {
        let mut line = run.last_acked_line(acked)?;
        if self.spindle_line == Some(line) {
            line = run.last_acked_line(acked - 1)?;
        }
        let offset = line.checked_sub(self.preamble)?;
        Some(self.from + offset - usize::from(self.spindle_line.is_some_and(|s| line > s)))
    }
}

pub struct Program {
    parsed: ParsedProgram,
}

impl Program {
    pub fn new(gcode: &str) -> Self {
        Program { parsed: ParsedProgram::parse(gcode) }
    }

    pub fn len(&self) -> usize {
        self.parsed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parsed.is_empty()
    }

    pub fn layers(&self) -> &[LayerMark] {
        self.parsed.layers()
    }

    /// Layer containing `line`.
    pub fn layer_of(&self, line: usize) -> Option<&LayerMark> {
        self.parsed.layer_of(line)
    }

    /// Program line of the last acknowledged streamed line (`acked` = number of `ok`s).
    pub fn last_acked_line(&self, acked: usize) -> Option<usize> {
        self.parsed.last_acked_line(acked)
    }

    /// Modal state before `line` runs.
    pub fn modal_at(&self, line: usize) -> ModalState {
        self.parsed.modal_at(line)
    }

    /// Suggested resume line. With the head's stop position, find the move it was on
    /// among the lines up to the last acknowledged one and back off `POS_MARGIN`
    /// moves; otherwise back off `PLANNER_MARGIN` streamed lines from the last ack.
    pub fn suggest(&self, last_acked: Option<usize>, stop_pos: Option<P>) -> usize {
        let Some(last) = last_acked else { return 0 };
        if let Some(i) = stop_pos.and_then(|sp| self.move_near(last, sp)) {
            let mut m = self.modal_at(0);
            let mut moves = Vec::new();
            for (k, l) in self.parsed.lines()[..=i].iter().enumerate() {
                if l.effective_motion(m.motion).is_some() {
                    moves.push(k);
                }
                m.apply(l);
            }
            return moves[moves.len().saturating_sub(1 + POS_MARGIN)];
        }
        // Streamed lines up to and including `last`.
        let sent = self.parsed.command_indices();
        let acked = sent.partition_point(|&s| s <= last);
        if acked <= PLANNER_MARGIN { 0 } else { sent[acked - 1 - PLANNER_MARGIN] }
    }

    /// Earliest move in the window before `last` whose segment passes within 0.05 mm
    /// of `p` (or the nearest one if none is that close).
    fn move_near(&self, last: usize, p: P) -> Option<usize> {
        let sent = self.parsed.command_indices();
        let k = sent.partition_point(|&s| s < last);
        let lo = sent.get(k.saturating_sub(POS_WINDOW)).copied().unwrap_or(0);
        let mut m = self.modal_at(lo);
        let mut best: Option<(usize, f64)> = None;
        for (i, l) in self.parsed.lines().iter().enumerate().take(last + 1).skip(lo) {
            let from = m.pos;
            let is_move = l.effective_motion(m.motion).is_some();
            m.apply(l);
            if !is_move {
                continue;
            }
            let (Some(a), Some(b)) = (from.or(m.pos), m.pos) else { continue };
            let d = seg_dist(a, b, p);
            if d < 0.05 {
                return Some(i);
            }
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best.filter(|(_, d)| *d < 1.0).map(|(i, _)| i)
    }

    /// If `line` falls inside a raster/fill scan row (a G0 lead-in followed by G1
    /// moves along the same Y), the row's G0 line; otherwise `line`. One forward pass.
    fn row_start(&self, line: usize) -> usize {
        let mut m = ModalState::default();
        // (G0 line, row Y) of the scan row we're on, if any.
        let mut row: Option<(usize, f64)> = None;
        let mut kind = None;
        for (i, l) in self.parsed.lines()[..=line].iter().enumerate() {
            let before = m.pos;
            kind = l.effective_motion(m.motion);
            m.apply(l);
            let Some(k) = kind else { continue };
            let y = m.pos.map(|p| p.y).unwrap_or_default();
            if k == Motion::Rapid {
                row = Some((i, y));
            } else if let Some((_, ry)) = row {
                let on_row = |p: Option<P>| p.is_some_and(|p| (p.y - ry).abs() < 1e-6);
                if !(on_row(before) && on_row(m.pos)) {
                    row = None;
                }
            }
        }
        match (kind, row) {
            (Some(Motion::Linear), Some((g0, _))) => g0,
            _ => line,
        }
    }

    /// Build the resume program starting at `line` (snapped back to a scan row's start).
    pub fn build(&self, line: usize) -> Result<ResumeProgram, String> {
        if line >= self.parsed.len() {
            return Err("Resume line is past the end of the job".into());
        }
        let from = self.row_start(line);
        let m = self.modal_at(from);
        if !m.is_absolute() {
            return Err("Can't resume a program in incremental (G91) mode".into());
        }
        let mut out = String::new();
        let push = |out: &mut String, s: &str| {
            out.push_str(s);
            out.push('\n');
        };
        let layer = self.layer_of(from).map(|l| format!(" (layer {})", l.label)).unwrap_or_default();
        push(&mut out, &format!("; RigelCut resume from line {}{layer}", from + 1));
        push(&mut out, if m.is_mm() { "G21" } else { "G20" });
        push(&mut out, "G90");
        // Laser off for the repositioning move, whatever the job's mode.
        push(&mut out, "M5");
        push(&mut out, if m.air { "M8" } else { "M9" });
        if let Some(p) = m.pos {
            push(&mut out, &format!("G0 X{} Y{}", fmt(p.x), fmt(p.y)));
        }
        // Laser mode back on only right before the first cutting move, so no rapid
        // (ours or the job's lead-in G0) ever runs with M3/M4 active.
        let mut spindle = match m.spindle {
            Spindle::Dynamic => Some("M4 S0"),
            Spindle::Cw => Some("M3 S0"),
            Spindle::Off => None,
        };
        let preamble = out.lines().count();
        // The job only writes S/F when they change, so the first move after the
        // resume point gets the modal S and F it relied on (power only comes on
        // with that move, never while stationary).
        let mut patched = false;
        let mut motion = m.motion;
        let mut spindle_line = None;
        for (offset, (raw, parsed)) in self.parsed.raw_lines()[from..].iter().zip(&self.parsed.lines()[from..]).enumerate() {
            if parsed.spindle.is_some() {
                spindle = None; // the job sets it itself from here
            }
            let eff = parsed.effective_motion(motion);
            if spindle.is_some() && eff.is_some_and(Motion::is_cutting) {
                spindle_line = Some(preamble + offset);
                push(&mut out, spindle.take().unwrap());
            }
            if !patched {
                if let Some(k) = eff {
                    let (code, comment) = match raw.find(';') {
                        Some(c) => (raw[..c].trim_end(), &raw[c..]),
                        None => (raw.as_str(), ""),
                    };
                    let mut nl = code.to_string();
                    if let (Some(s), true) = (m.s, parsed.s.is_none()) {
                        let _ = write!(nl, " S{}", fmt(s));
                    }
                    if let (Some(f), true) = (m.f, parsed.f.is_none()) {
                        let _ = write!(nl, " F{}", fmt(f));
                    }
                    // A move without its own G word would otherwise run as the G0 above.
                    if parsed.motion.is_none() {
                        nl = format!("G{} {nl}", k.code());
                    }
                    if !comment.is_empty() {
                        nl = format!("{nl} {comment}");
                    }
                    push(&mut out, &nl);
                    patched = true;
                    continue;
                }
                if let Some(next_motion) = parsed.motion {
                    motion = next_motion;
                }
            }
            push(&mut out, raw);
        }
        Ok(ResumeProgram { gcode: out, from, preamble, spindle_line })
    }
}

/// Distance from `p` to segment `a`–`b`.
fn seg_dist(a: P, b: P, p: P) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 < 1e-12 { 0.0 } else { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) };
    P::new(a.x + t * dx, a.y + t * dy).dist(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcode::{generate, JobOptions};
    use crate::geom::Affine;
    use crate::model::{Layer, LayerMode, ObjKind, Object, PathData, Project, Settings};

    #[test]
    fn checkpoint_disk_round_trip_and_corrupt_file() {
        let dir = std::env::temp_dir().join(format!("rigelcut-checkpoint-{}", std::process::id()));
        let path = dir.join("resume_checkpoint.json");
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), None);
        let mut checkpoint = JobCheckpoint {
            version: JobCheckpoint::VERSION,
            gcode: "; demo\nG0 X1 Y2\n".into(),
            last_acked_line: Some(1),
            acked_count: 1,
            floor: 0,
            wpos: Some([1.25, 2.5]),
            mpos: Some([3.25, 6.5, 0.0]),
            port: "telnet://test-controller".into(),
            reason: None,
            updated_at_secs: 10,
        };
        checkpoint.save_gcode_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), None);
        checkpoint.save_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), Some(checkpoint.clone()));
        checkpoint.reason = Some("Disconnected".into());
        checkpoint.save_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), Some(checkpoint.clone()));
        let metadata: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(metadata.get("gcode").is_none());
        let gcode_path = JobCheckpoint::gcode_path(&path);
        assert_eq!(std::fs::read_to_string(&gcode_path).unwrap(), checkpoint.gcode);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        std::fs::remove_file(&gcode_path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        checkpoint.save_gcode_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), None);

        let mut legacy = metadata;
        legacy["version"] = 1.into();
        legacy["gcode"] = checkpoint.gcode.clone().into();
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut legacy_checkpoint = checkpoint.clone();
        legacy_checkpoint.version = 1;
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), Some(legacy_checkpoint));

        std::fs::write(&path, b"{").unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        checkpoint.version += 1;
        checkpoint.save_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        checkpoint.version = JobCheckpoint::VERSION;
        checkpoint.last_acked_line = Some(2);
        checkpoint.save_to(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        JobCheckpoint::clear_at(&path).unwrap();
        JobCheckpoint::clear_at(&path).unwrap();
        assert_eq!(JobCheckpoint::load_from(&path).unwrap(), None);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn resumed_acknowledgments_skip_preamble_and_inserted_spindle_line() {
        let original = "G21\nM4\nG0 X2 Y2\n; start\nG1 X3 Y3 F600 S200\nM5\n";
        let rp = Program::new(original).build(2).unwrap();
        let run = Program::new(&rp.gcode);
        let spindle_line = rp.spindle_line.expect("spindle restore");
        let spindle_ack = run.parsed.command_indices().iter().position(|&line| line == spindle_line).unwrap() + 1;
        assert_eq!(rp.last_original_acked_line(&run, 0), None);
        assert_eq!(rp.last_original_acked_line(&run, spindle_ack - 2), None);
        assert_eq!(rp.last_original_acked_line(&run, spindle_ack - 1), Some(2));
        assert_eq!(rp.last_original_acked_line(&run, spindle_ack), Some(2));
        assert_eq!(rp.last_original_acked_line(&run, spindle_ack + 1), Some(4));
    }

    fn line_of(g: &str, needle: &str) -> usize {
        g.lines().position(|l| l.starts_with(needle)).unwrap_or_else(|| panic!("{needle} not in\n{g}"))
    }

    /// The laser must be off (M5) before any move, and M3/M4 may only come back
    /// right before the first cutting (G1) move: no rapid runs with the laser enabled.
    fn assert_laser_off_for_rapid(g: &str) {
        let lines: Vec<&str> = g.lines().collect();
        let m5 = lines.iter().position(|l| *l == "M5").expect("M5");
        let first_move = lines.iter().position(|l| l.starts_with("G0") || l.starts_with("G1")).expect("move");
        assert!(m5 < first_move, "{g}");
        let g1 = lines.iter().position(|l| l.starts_with("G1")).unwrap_or(lines.len());
        let on = lines[..g1].iter().position(|l| l.starts_with("M3") || l.starts_with("M4"));
        assert!(on.is_none_or(|i| i == g1 - 1), "laser enabled before a rapid:\n{g}");
    }

    const JOB: &str = "\
; RigelCut job
G21
G90
M4 S0
; Layer A (Line) 1000mm/min 50% x1
M8
G0 X0 Y0
G1 X10 Y0 S500 F1000
G1 X10 Y10
M9
; Layer B (Line) 300mm/min 100% x1
G0 X20 Y20
G1 X30 Y20 S1000 F300
G1 X30 Y30
G1 X20 Y30
M5
M9
";

    #[test]
    fn modal_state_tracks_changes_mid_job() {
        let p = Program::new(JOB);
        // Before "G1 X10 Y10": S500 F1000 from the previous line, air on.
        let m = p.modal_at(line_of(JOB, "G1 X10 Y10"));
        assert_eq!((m.s, m.f, m.air, m.spindle), (Some(500.0), Some(1000.0), true, Spindle::Dynamic));
        assert_eq!(m.pos, Some(P::new(10.0, 0.0)));
        // Layer B: air off, new S/F.
        let m = p.modal_at(line_of(JOB, "G1 X30 Y30"));
        assert_eq!((m.s, m.f, m.air), (Some(1000.0), Some(300.0), false));

        let r = p.build(line_of(JOB, "G1 X10 Y10")).unwrap();
        assert_laser_off_for_rapid(&r.gcode);
        let g: Vec<&str> = r.gcode.lines().collect();
        assert_eq!(&g[1..], &["G21", "G90", "M5", "M8", "G0 X10 Y0", "M4 S0", "G1 X10 Y10 S500 F1000", "M9", "; Layer B (Line) 300mm/min 100% x1", "G0 X20 Y20", "G1 X30 Y20 S1000 F300", "G1 X30 Y30", "G1 X20 Y30", "M5", "M9"], "{}", r.gcode);

        let r = p.build(line_of(JOB, "G1 X20 Y30")).unwrap();
        assert!(r.gcode.contains("M9\nG0 X30 Y30\nM4 S0\nG1 X20 Y30 S1000 F300\n"), "{}", r.gcode);
    }

    #[test]
    fn resume_at_layer_boundary() {
        let p = Program::new(JOB);
        assert_eq!(p.layers().len(), 2);
        let b = p.layers()[1].clone();
        assert_eq!(b.label, "B (Line) 300mm/min 100% x1");
        let r = p.build(b.line).unwrap();
        assert_eq!(r.from, b.line);
        assert!(r.gcode.starts_with("; RigelCut resume from line 11 (layer B (Line) 300mm/min 100% x1)\n"), "{}", r.gcode);
        assert_laser_off_for_rapid(&r.gcode);
        // Air was off between the layers; the layer's own G0 is the first move and keeps the
        // previous layer's S/F appended (harmless on a G0, overwritten by the next G1).
        assert!(r.gcode.contains("M5\nM9\nG0 X10 Y10\n; Layer B"), "{}", r.gcode);
        assert!(r.gcode.contains("G0 X20 Y20 S500 F1000\nM4 S0\nG1 X30 Y20 S1000 F300"), "{}", r.gcode);
        assert!(!r.gcode.contains("Layer A"));
    }

    fn square(x: f64, y: f64, s: f64) -> PathData {
        PathData { pts: vec![P::new(x, y), P::new(x + s, y), P::new(x + s, y + s), P::new(x, y + s), P::new(x, y)], closed: true }
    }

    #[test]
    fn resume_inside_fill_row_restarts_row() {
        let mut proj = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Fill);
        l.interval = 1.0;
        l.overscan = 2.0;
        l.air_assist = true;
        proj.layers.push(l);
        // Two shapes side by side: each row has two burning segments with a gap.
        proj.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![square(0.0, 0.0, 10.0), square(20.0, 0.0, 10.0)]), nonzero_fill: false, link_base: None });
        let g = generate(&proj, &Settings::default(), &JobOptions::default());
        let p = Program::new(&g);
        let lines: Vec<&str> = g.lines().collect();
        // Row y=5.5: its G0 lead-in, then a burning G1 in the middle of the row.
        let g0 = lines.iter().position(|l| l.starts_with("G0") && l.ends_with("Y5.5")).expect("row y=5.5");
        let mid = g0 + 4;
        assert!(lines[mid].starts_with("G1") && lines[mid].contains(" Y5.5"), "{}", lines[mid]);
        let r = p.build(mid).unwrap();
        assert_eq!(r.from, g0, "snapped to the row's lead-in");
        assert_laser_off_for_rapid(&r.gcode);
        let out: Vec<&str> = r.gcode.lines().collect();
        // Air on, rapid to the previous row's end, then the row's own G0 lead-in.
        assert_eq!(out[4], "M8");
        let m = p.modal_at(g0);
        assert_eq!(out[5], format!("G0 X{} Y{}", fmt(m.pos.unwrap().x), fmt(m.pos.unwrap().y)));
        assert!(out[6].starts_with(lines[g0]), "{}", out[6]);
        assert_eq!(out[7], "M4 S0", "laser mode back on after the lead-in rapid");
        assert_eq!(&out[8..], &lines[g0 + 1..]);

        // A resume line that is the row's G0 itself stays put.
        assert_eq!(p.build(g0).unwrap().from, g0);
    }

    #[test]
    fn resume_restores_each_layers_power_mode() {
        // Fill (M4) then Line (M3): resuming mid-cut must come back in M3, and
        // the rest of the job keeps its own mode switches.
        let mut proj = Project::default();
        proj.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Fill));
        proj.layers.push(Layer::with_mode(1, [255, 0, 0], LayerMode::Line));
        proj.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![square(0.0, 0.0, 5.0)]), nonzero_fill: false, link_base: None });
        proj.objects.push(Object { id: 2, layer: 1, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![square(20.0, 0.0, 10.0)]), nonzero_fill: false, link_base: None });
        let g = generate(&proj, &Settings::default(), &JobOptions::default());
        let p = Program::new(&g);
        let m3 = line_of(&g, "M3 S0");
        let cut = m3 + g.lines().skip(m3).position(|l| l.starts_with("G1")).unwrap() + 1;
        assert_eq!(p.modal_at(cut).spindle, Spindle::Cw);
        let r = p.build(cut).unwrap();
        assert_laser_off_for_rapid(&r.gcode);
        assert!(r.gcode.contains("M3 S0") && !r.gcode.contains("M4 S0"), "{}", r.gcode);
    }

    #[test]
    fn line_job_does_not_snap() {
        let p = Program::new(JOB);
        // "G1 X10 Y10" is vertical, so not part of a scan row.
        let l = line_of(JOB, "G1 X10 Y10");
        assert_eq!(p.build(l).unwrap().from, l);
    }

    #[test]
    fn acked_maps_to_program_lines_and_suggestion_backs_off() {
        let p = Program::new(JOB);
        // Sent lines skip comments: 1st sent = "G21" (line 1).
        assert_eq!(p.last_acked_line(0), None);
        assert_eq!(p.last_acked_line(1), Some(1));
        assert_eq!(p.last_acked_line(5), Some(6)); // G21 G90 M4 M8 G0 → "G0 X0 Y0" at line 6
        // Without a position the margin swallows this short job: start over.
        assert_eq!(p.suggest(p.last_acked_line(12), None), 0);
        // Head stopped halfway along "G1 X30 Y30" while "G1 X20 Y30" was already acked.
        let last = Some(line_of(JOB, "G1 X20 Y30"));
        let on = line_of(JOB, "G1 X30 Y30");
        let s = p.suggest(last, Some(P::new(30.0, 25.0)));
        assert_eq!(s, line_of(JOB, "G0 X20 Y20"), "two moves before the one it was on ({on})");
    }

    #[test]
    fn suggestion_without_position_uses_planner_margin() {
        let mut g = String::from("G21\nG90\nM4 S0\nG0 X0 Y0\n");
        for i in 0..100 {
            g.push_str(&format!("G1 X{} Y0 S100 F1000\n", i + 1));
        }
        let p = Program::new(&g);
        // 80 acks = line 79; back off PLANNER_MARGIN streamed lines (all lines are streamed here).
        assert_eq!(p.suggest(p.last_acked_line(80), None), 79 - PLANNER_MARGIN);
    }

    /// Simulator only: stream a fill job, Stop it, then resume from the suggestion.
    #[test]
    fn simulator_stop_then_resume_completes() {
        use crate::device::{spawn, DevCmd, DevEvent, SIMULATOR};
        use std::time::{Duration, Instant};
        let mut proj = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Fill);
        l.interval = 0.5;
        l.speed = 6000.0;
        proj.layers.push(l);
        proj.objects.push(Object { id: 1, layer: 0, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts: vec![P::new(0.0, 0.0), P::new(40.0, 0.0), P::new(40.0, 8.0), P::new(0.0, 8.0), P::new(0.0, 0.0)], closed: true }]), nonzero_fill: false, link_base: None });
        let g = generate(&proj, &Settings::default(), &JobOptions::default());
        let p = Program::new(&g);
        let lines = |s: &str| s.lines().map(str::to_string).collect::<Vec<_>>();

        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        let (mut started, mut stop_sent, mut resumed) = (None::<Instant>, false, false);
        let (mut acked, mut pos) = (0, None);
        loop {
            assert!(Instant::now() < deadline, "timeout");
            if !stop_sent && started.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                tx.send(DevCmd::Stop).unwrap();
                stop_sent = true;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(DevEvent::Connected(_)) if started.is_none() => {
                    tx.send(DevCmd::StartJob { name: "job".into(), lines: lines(&g) }).unwrap();
                    started = Some(Instant::now());
                }
                Ok(DevEvent::Progress { done, .. }) => acked = done,
                Ok(DevEvent::Status(st)) => pos = Some(st.wpos()),
                Ok(DevEvent::JobFinished { ok, msg }) if !resumed => {
                    assert!(!ok, "{msg}");
                    let last = p.last_acked_line(acked);
                    assert!(last.is_some_and(|l| l > 10 && l < p.len() - 1), "{last:?} of {}", p.len());
                    let from = p.suggest(last, pos);
                    assert!(from <= last.unwrap());
                    let r = p.build(from).unwrap();
                    assert!(r.from > 10, "resumed mid-job, not from the top: {}", r.from);
                    assert_laser_off_for_rapid(&r.gcode);
                    eprintln!("acked {acked} → last line {last:?}, stop {pos:?}, resume from {}\n{}", r.from + 1, r.gcode.lines().take(12).collect::<Vec<_>>().join("\n"));
                    tx.send(DevCmd::StartJob { name: "job (resumed)".into(), lines: lines(&r.gcode) }).unwrap();
                    resumed = true;
                }
                Ok(DevEvent::JobFinished { ok, msg }) => {
                    assert!(ok, "resumed job: {msg}");
                    break;
                }
                _ => {}
            }
        }
    }

    #[test]
    fn incremental_programs_are_refused() {
        let p = Program::new("G91\nG1 X1 S10 F100\nG1 X1\n");
        assert!(p.build(2).is_err());
    }
}
