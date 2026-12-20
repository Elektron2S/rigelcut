//! Material library: named presets of layer settings, stored in
//! `materials.json` next to `settings.json`.
//!
//! Loading is tolerant: a missing file is an empty library, a corrupt one is an
//! empty library plus a warning (the file is left alone until the next save).
//! Saving writes a temp file and renames it over the old one, so a crash never
//! leaves a half-written library behind.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{Dither, Layer, LayerMode};

/// One named set of layer settings. Fields mirror [`Layer`]; anything missing in
/// the file falls back to the layer defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub mode: LayerMode,
    /// mm/min
    pub speed: f64,
    /// Max power, percent.
    pub power: f64,
    /// Min power, percent.
    pub min_power: f64,
    pub passes: u32,
    /// Fill / image line interval in mm.
    pub interval: f64,
    pub air_assist: bool,
    pub dither: Dither,
    pub threshold: u8,
    pub bidirectional: bool,
    pub overscan: f64,
}

impl Default for Preset {
    fn default() -> Self {
        Preset::from_layer(String::new(), &Layer::default())
    }
}

impl Preset {
    pub fn from_layer(name: String, l: &Layer) -> Self {
        Preset {
            name,
            mode: l.mode,
            speed: l.speed,
            power: l.power,
            min_power: l.min_power,
            passes: l.passes,
            interval: l.interval,
            air_assist: l.air_assist,
            dither: l.dither,
            threshold: l.threshold,
            bidirectional: l.bidirectional,
            overscan: l.overscan,
        }
    }

    /// Copy the preset's settings onto a layer (name, colour, output/visibility
    /// and invert are layer-specific and left untouched).
    pub fn apply_to(&self, l: &mut Layer) {
        l.mode = self.mode;
        l.speed = self.speed;
        l.power = self.power;
        l.min_power = self.min_power;
        l.passes = self.passes.max(1);
        l.interval = self.interval;
        l.air_assist = self.air_assist;
        l.dither = self.dither;
        l.threshold = self.threshold;
        l.bidirectional = self.bidirectional;
        l.overscan = self.overscan;
    }

    /// The settings that differ from `other` (the name is ignored), existing
    /// value first. Empty = the same settings.
    pub fn diff(&self, other: &Preset) -> Vec<FieldDiff> {
        let mut d = Vec::new();
        let mut add = |field: &'static str, from: String, to: String| {
            if from != to {
                d.push(FieldDiff { field, from, to });
            }
        };
        add("Mode", self.mode.label().into(), other.mode.label().into());
        add("Speed", num(self.speed, "mm/min"), num(other.speed, "mm/min"));
        add("Max power", num(self.power, "%"), num(other.power, "%"));
        add("Min power", num(self.min_power, "%"), num(other.min_power, "%"));
        add("Passes", self.passes.to_string(), other.passes.to_string());
        add("Interval", num(self.interval, "mm"), num(other.interval, "mm"));
        add("Air assist", on_off(self.air_assist), on_off(other.air_assist));
        add("Dither", self.dither.label().into(), other.dither.label().into());
        add("Threshold", self.threshold.to_string(), other.threshold.to_string());
        add("Bi-directional", on_off(self.bidirectional), on_off(other.bidirectional));
        add("Overscan", num(self.overscan, "mm"), num(other.overscan, "mm"));
        d
    }

    /// Short one-line summary for menus.
    pub fn summary(&self) -> String {
        let mut s = format!("{} · {:.0} mm/min · {:.0}%", self.mode.label(), self.speed, self.power);
        if self.passes > 1 {
            s += &format!(" · x{}", self.passes);
        }
        if !self.mode.is_path() {
            s += &format!(" · {:.3} mm", self.interval);
        }
        s
    }
}

/// One setting that differs between two presets, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldDiff {
    pub field: &'static str,
    /// Existing value, with unit.
    pub from: String,
    /// Imported value, with unit.
    pub to: String,
}

/// An imported preset whose name is taken by a preset with other settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    pub existing: Preset,
    pub incoming: Preset,
    pub diffs: Vec<FieldDiff>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportPlan {
    pub added: Vec<Preset>,
    pub conflicts: Vec<Conflict>,
    /// Same name and same settings as a preset already in the library.
    pub unchanged: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub added: usize,
    pub replaced: usize,
    pub kept: usize,
    pub unchanged: usize,
}

fn num(v: f64, unit: &str) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if unit.is_empty() { s.to_string() } else { format!("{s} {unit}") }
}

fn on_off(b: bool) -> String {
    if b { "On" } else { "Off" }.to_string()
}

#[derive(Serialize, Deserialize)]
struct FileFormat {
    #[serde(default = "one")]
    version: u32,
    #[serde(default)]
    presets: Vec<Preset>,
}

fn one() -> u32 {
    1
}

/// Drop unnamed entries and keep the first of any duplicate names.
fn clean(presets: Vec<Preset>) -> Vec<Preset> {
    let mut out: Vec<Preset> = Vec::new();
    for mut p in presets {
        p.name = p.name.trim().to_string();
        if !p.name.is_empty() && !out.iter().any(|q| same_name(&q.name, &p.name)) {
            p.passes = p.passes.max(1);
            out.push(p);
        }
    }
    out
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

#[derive(Clone, Debug, Default)]
pub struct MaterialStore {
    /// Where the library is saved. `None` = nowhere (no HOME / config dir).
    pub path: Option<PathBuf>,
    pub presets: Vec<Preset>,
}

impl MaterialStore {
    /// The material library lives next to settings.
    pub fn default_path() -> Option<PathBuf> {
        crate::model::config_path("materials.json")
    }

    /// Load from the default location.
    pub fn load() -> (MaterialStore, Option<String>) {
        match Self::default_path() {
            Some(p) => Self::load_from(&p),
            None => (MaterialStore::default(), None),
        }
    }

    /// Load the library from an application-provided directory.
    pub fn load_in(dir: &Path) -> (MaterialStore, Option<String>) {
        Self::load_from(&dir.join("materials.json"))
    }

    /// Load from `path`. Never fails: a missing file gives an empty library, an
    /// unreadable or corrupt one gives an empty library and a warning.
    pub fn load_from(path: &Path) -> (MaterialStore, Option<String>) {
        let mut store = MaterialStore { path: Some(path.to_path_buf()), presets: Vec::new() };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (store, None),
            Err(e) => return (store, Some(format!("Could not read material library {}: {e}", path.display()))),
        };
        match serde_json::from_str::<FileFormat>(&text) {
            Ok(f) => {
                store.presets = clean(f.presets);
                (store, None)
            }
            Err(e) => (store, Some(format!("Material library {} is corrupt and was ignored: {e}", path.display()))),
        }
    }

    /// Write the library atomically (temp file in the same directory + rename).
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        let data = self.to_json().map_err(std::io::Error::other)?;
        crate::model::write_atomic(path, data.as_bytes())
    }

    /// The library as pretty JSON, in the same format as `materials.json`
    /// (`{"version": 1, "presets": [...]}`), which is also the export file format.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(&FileFormat { version: 1, presets: self.presets.clone() })
    }

    /// Read presets from exported / `materials.json` text. Unnamed and duplicate
    /// entries are dropped. The error is meant to be shown to the user.
    pub fn parse_presets(text: &str) -> Result<Vec<Preset>, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not a valid JSON file ({e})"))?;
        if !value.get("presets").is_some_and(|p| p.is_array()) {
            return Err("not a material preset file (expected {\"presets\": [...]})".into());
        }
        let file: FileFormat = serde_json::from_value(value).map_err(|e| format!("presets are malformed ({e})"))?;
        let presets = clean(file.presets);
        if presets.is_empty() {
            return Err("the file has no named presets".into());
        }
        Ok(presets)
    }

    /// Sort incoming presets into new ones, identical ones (same name, same
    /// settings) and conflicts (same name, different settings). Nothing changes yet.
    pub fn plan_import(&self, presets: Vec<Preset>) -> ImportPlan {
        let mut plan = ImportPlan::default();
        for p in clean(presets) {
            match self.find(&p.name) {
                None => plan.added.push(p),
                Some(i) => {
                    let existing = &self.presets[i];
                    let diffs = existing.diff(&p);
                    if diffs.is_empty() {
                        plan.unchanged += 1;
                    } else {
                        plan.conflicts.push(Conflict { existing: existing.clone(), incoming: p, diffs });
                    }
                }
            }
        }
        plan
    }

    /// Apply a plan: add the new presets and, per conflict, replace the existing
    /// preset (`replace[i]` true) or keep it. Missing flags mean keep.
    pub fn apply_import(&mut self, plan: ImportPlan, replace: &[bool]) -> ImportResult {
        let mut r = ImportResult { unchanged: plan.unchanged, ..Default::default() };
        for p in plan.added {
            self.upsert(p);
            r.added += 1;
        }
        for (i, c) in plan.conflicts.into_iter().enumerate() {
            if replace.get(i).copied().unwrap_or(false) {
                self.upsert(c.incoming);
                r.replaced += 1;
            } else {
                r.kept += 1;
            }
        }
        r
    }

    /// Index of the preset with this name (case-insensitive, ignoring surrounding spaces).
    pub fn find(&self, name: &str) -> Option<usize> {
        self.presets.iter().position(|p| same_name(&p.name, name))
    }

    /// Insert, or replace the preset with the same name. Returns true if one was replaced.
    pub fn upsert(&mut self, mut preset: Preset) -> bool {
        preset.name = preset.name.trim().to_string();
        match self.find(&preset.name) {
            Some(i) => {
                self.presets[i] = preset;
                true
            }
            None => {
                self.presets.push(preset);
                false
            }
        }
    }

    pub fn delete(&mut self, name: &str) -> bool {
        match self.find(name) {
            Some(i) => {
                self.presets.remove(i);
                true
            }
            None => false,
        }
    }

    /// Rename `old` to `new`. Fails if `new` is empty or taken by another preset.
    pub fn rename(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim();
        if new.is_empty() {
            return Err("name is empty".into());
        }
        let Some(i) = self.find(old) else { return Err(format!("no preset named \"{old}\"")) };
        if self.find(new).is_some_and(|j| j != i) {
            return Err(format!("a preset named \"{new}\" already exists"));
        }
        self.presets[i].name = new.to_string();
        Ok(())
    }

    /// Presets of `mode` first, then the rest; each group sorted by name.
    pub fn ordered_for(&self, mode: LayerMode) -> Vec<&Preset> {
        let mut v: Vec<&Preset> = self.presets.iter().collect();
        v.sort_by_key(|p| (p.mode != mode, p.name.to_lowercase()));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fluidfire-materials-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn preset(name: &str, mode: LayerMode, speed: f64) -> Preset {
        Preset { name: name.into(), mode, speed, ..Preset::default() }
    }

    #[test]
    fn round_trip() {
        let dir = tmpdir("rt");
        let path = dir.join("sub").join("materials.json");
        let mut s = MaterialStore { path: Some(path.clone()), presets: Vec::new() };
        let mut p = preset("3mm plywood cut", LayerMode::Line, 450.0);
        p.power = 85.0;
        p.passes = 2;
        s.upsert(p);
        let mut e = preset("Slate photo", LayerMode::Image, 8000.0);
        e.dither = Dither::Grayscale;
        e.threshold = 90;
        e.min_power = 7.5;
        s.upsert(e);
        s.save().unwrap();
        let (loaded, warn) = MaterialStore::load_from(&path);
        assert!(warn.is_none());
        assert_eq!(loaded.presets, s.presets);
        // no temp files left behind
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_is_empty_without_warning() {
        let dir = tmpdir("missing");
        let (s, warn) = MaterialStore::load_from(&dir.join("materials.json"));
        assert!(s.presets.is_empty());
        assert!(warn.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_file_is_empty_with_warning() {
        let dir = tmpdir("corrupt");
        let path = dir.join("materials.json");
        for junk in ["{ not json", "[1,2,3]", "{\"presets\": 5}", ""] {
            std::fs::write(&path, junk).unwrap();
            let (s, warn) = MaterialStore::load_from(&path);
            assert!(s.presets.is_empty(), "{junk:?}");
            assert!(warn.is_some_and(|w| w.contains("corrupt")), "{junk:?}");
            // the corrupt file is not touched by loading
            assert_eq!(std::fs::read_to_string(&path).unwrap(), junk);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_entries_use_defaults() {
        let dir = tmpdir("partial");
        let path = dir.join("materials.json");
        std::fs::write(&path, r#"{"presets":[{"name":"Cardboard","mode":"Line","speed":900},{"speed":5},{"name":"cardboard"}]}"#).unwrap();
        let (s, warn) = MaterialStore::load_from(&path);
        assert!(warn.is_none());
        assert_eq!(s.presets.len(), 1, "unnamed and duplicate entries dropped");
        let p = &s.presets[0];
        assert_eq!(p.speed, 900.0);
        assert_eq!(p.power, Layer::default().power);
        assert_eq!(p.passes, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_by_name_rename_delete() {
        let mut s = MaterialStore::default();
        assert!(!s.upsert(preset("Acrylic 3mm", LayerMode::Line, 300.0)));
        assert!(!s.upsert(preset("Oak engrave", LayerMode::Fill, 9000.0)));
        // same name, different case / whitespace → replaces
        assert!(s.upsert(preset("  acrylic 3MM ", LayerMode::Line, 250.0)));
        assert_eq!(s.presets.len(), 2);
        assert_eq!(s.presets[s.find("Acrylic 3mm").unwrap()].speed, 250.0);
        assert_eq!(s.presets[0].name, "acrylic 3MM");

        assert!(s.rename("oak engrave", "Oak").is_ok());
        assert!(s.rename("Oak", "ACRYLIC 3mm").is_err());
        assert!(s.rename("Oak", "  ").is_err());
        assert!(s.rename("Oak", "oak").is_ok(), "case-only rename of itself is fine");
        assert!(s.delete("OAK"));
        assert!(!s.delete("Oak"));
        assert_eq!(s.presets.len(), 1);
    }

    #[test]
    fn ordered_for_mode_first() {
        let mut s = MaterialStore::default();
        s.upsert(preset("b line", LayerMode::Line, 1.0));
        s.upsert(preset("z fill", LayerMode::Fill, 1.0));
        s.upsert(preset("a fill", LayerMode::Fill, 1.0));
        s.upsert(preset("A line", LayerMode::Line, 1.0));
        let names: Vec<&str> = s.ordered_for(LayerMode::Fill).iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a fill", "z fill", "A line", "b line"]);
    }

    #[test]
    fn apply_keeps_layer_identity() {
        let mut l = Layer::with_mode(3, [255, 0, 0], LayerMode::Line);
        l.name = "Outline".into();
        l.output = false;
        let p = Preset { name: "x".into(), mode: LayerMode::Fill, speed: 7000.0, power: 33.0, passes: 0, ..Preset::default() };
        p.apply_to(&mut l);
        assert_eq!((l.id, l.color, l.name.as_str(), l.output), (3, [255, 0, 0], "Outline", false));
        assert_eq!((l.mode, l.speed, l.power, l.passes), (LayerMode::Fill, 7000.0, 33.0, 1));
        assert_eq!(Preset::from_layer("x".into(), &l).speed, 7000.0);
    }

    #[test]
    fn export_then_parse_round_trips_every_preset_field() {
        let mut s = MaterialStore::default();
        s.upsert(Preset {
            name: "Slate photo".into(),
            mode: LayerMode::Image,
            speed: 8000.0,
            power: 41.0,
            min_power: 6.0,
            passes: 2,
            interval: 0.08,
            air_assist: false,
            dither: Dither::Grayscale,
            threshold: 99,
            bidirectional: false,
            overscan: 4.0,
        });
        s.upsert(preset("3mm plywood cut", LayerMode::Line, 450.0));
        let text = s.to_json().unwrap();
        assert!(text.contains("\"version\": 1") && text.contains('\n'));
        assert_eq!(MaterialStore::parse_presets(&text).unwrap(), s.presets);
    }

    #[test]
    fn parse_accepts_a_materials_json_with_missing_fields() {
        let p = MaterialStore::parse_presets(r#"{"presets":[{"name":"Cardboard","mode":"Line","speed":900},{"name":" "},{"name":"CARDBOARD"},{"name":"Zero","passes":0}]}"#).unwrap();
        assert_eq!(p.len(), 2, "unnamed and duplicate dropped");
        assert_eq!(p[0].speed, 900.0);
        assert_eq!(p[0].power, Preset::default().power);
        assert_eq!(p[1].passes, 1);
    }

    #[test]
    fn parse_rejects_malformed_files() {
        let err = |s: &str| MaterialStore::parse_presets(s).unwrap_err();
        assert!(err("{ not json").contains("not a valid JSON"));
        assert!(err("").contains("not a valid JSON"));
        assert!(err("[1,2,3]").contains("not a material preset file"));
        assert!(err("{}").contains("not a material preset file"));
        assert!(err(r#"{"presets": 5}"#).contains("not a material preset file"));
        assert!(err(r#"{"presets": [{"name":"x","speed":"fast"}]}"#).contains("malformed"));
        assert!(err(r#"{"presets": [{"mode":"Teleport","name":"x"}]}"#).contains("malformed"));
        assert!(err(r#"{"presets": [{"speed": 5}]}"#).contains("no named presets"));
        assert!(err(r#"{"presets": []}"#).contains("no named presets"));
    }

    fn fields(d: &[FieldDiff]) -> Vec<(&'static str, &str, &str)> {
        d.iter().map(|x| (x.field, x.from.as_str(), x.to.as_str())).collect()
    }

    #[test]
    fn diff_lists_only_changed_fields_and_ignores_the_name() {
        let a = Preset { name: "Birch".into(), mode: LayerMode::Line, speed: 400.0, power: 80.0, passes: 1, ..Preset::default() };
        assert!(a.diff(&Preset { name: "BIRCH ".into(), ..a.clone() }).is_empty(), "identical apart from the name");
        let b = Preset { mode: LayerMode::Mark, speed: 600.0, power: 65.5, passes: 2, air_assist: !a.air_assist, ..a.clone() };
        assert_eq!(
            fields(&a.diff(&b)),
            vec![
                ("Mode", "Cut", "Mark"),
                ("Speed", "400 mm/min", "600 mm/min"),
                ("Max power", "80 %", "65.5 %"),
                ("Passes", "1", "2"),
                ("Air assist", "On", "Off"),
            ]
        );
    }

    #[test]
    fn diff_covers_image_settings() {
        let a = Preset::default();
        let b = Preset { min_power: 7.0, interval: 0.08, dither: Dither::Grayscale, threshold: 10, bidirectional: !a.bidirectional, overscan: 5.0, ..a.clone() };
        let names: Vec<_> = a.diff(&b).iter().map(|x| x.field).collect();
        assert_eq!(names, ["Min power", "Interval", "Dither", "Threshold", "Bi-directional", "Overscan"]);
    }

    fn library() -> MaterialStore {
        let mut s = MaterialStore::default();
        s.upsert(preset("Birch 3mm", LayerMode::Line, 400.0));
        s.upsert(preset("Keep me", LayerMode::Fill, 5.0));
        s.upsert(preset("Same", LayerMode::Mark, 100.0));
        s
    }

    fn incoming() -> Vec<Preset> {
        vec![
            preset("  birch 3MM ", LayerMode::Line, 600.0), // conflict
            preset("same", LayerMode::Mark, 100.0),          // identical, other case
            preset("Slate", LayerMode::Image, 8000.0),       // new
            preset("", LayerMode::Line, 1.0),                // unnamed, dropped
        ]
    }

    #[test]
    fn plan_separates_new_identical_and_conflicting() {
        let plan = library().plan_import(incoming());
        assert_eq!(plan.added.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Slate"]);
        assert_eq!(plan.unchanged, 1);
        assert_eq!(plan.conflicts.len(), 1);
        let c = &plan.conflicts[0];
        assert_eq!((c.existing.name.as_str(), c.incoming.speed), ("Birch 3mm", 600.0));
        assert_eq!(fields(&c.diffs), vec![("Speed", "400 mm/min", "600 mm/min")]);
    }

    #[test]
    fn no_conflicts_when_only_new_or_identical() {
        let plan = library().plan_import(vec![preset("Same", LayerMode::Mark, 100.0), preset("Slate", LayerMode::Image, 1.0)]);
        assert!(plan.conflicts.is_empty());
        assert_eq!((plan.added.len(), plan.unchanged), (1, 1));
    }

    #[test]
    fn apply_with_mixed_keep_and_replace() {
        let mut s = library();
        s.upsert(preset("Other", LayerMode::Line, 1.0));
        let inc = vec![
            preset("Birch 3mm", LayerMode::Line, 600.0),
            preset("Other", LayerMode::Line, 2.0),
            preset("Slate", LayerMode::Image, 8000.0),
        ];
        let plan = s.plan_import(inc);
        assert_eq!(plan.conflicts.len(), 2);
        let r = s.apply_import(plan, &[true, false]);
        assert_eq!(r, ImportResult { added: 1, replaced: 1, kept: 1, unchanged: 0 });
        assert_eq!(s.presets[s.find("Birch 3mm").unwrap()].speed, 600.0, "replaced");
        assert_eq!(s.presets[s.find("Other").unwrap()].speed, 1.0, "kept");
        assert_eq!(s.presets[s.find("Keep me").unwrap()].speed, 5.0);
        assert!(s.find("Slate").is_some());
        assert_eq!(s.presets.len(), 5);
    }

    #[test]
    fn apply_keep_all_and_replace_all() {
        let plan = library().plan_import(incoming());
        let mut keep = library();
        assert_eq!(keep.apply_import(plan.clone(), &[]).kept, 1);
        assert_eq!(keep.presets[keep.find("Birch 3mm").unwrap()].speed, 400.0);
        let mut all = library();
        assert_eq!(all.apply_import(plan, &[true]).replaced, 1);
        assert_eq!(all.presets[all.find("Birch 3mm").unwrap()].speed, 600.0);
        assert_eq!(all.presets.len(), 4);
    }
}
