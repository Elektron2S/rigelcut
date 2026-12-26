//! Job history: one JSON line per finished job in `jobs.jsonl`.
//!
//! Timestamps are ISO-8601 in UTC (`2026-12-13T10:15:00Z`) because the
//! standard library cannot give the local UTC offset without a new crate.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::i18n;
use crate::model::{LayerMode, Project};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayerSummary {
    pub name: String,
    pub mode: String,
    pub speed: f64,
    pub power: f64,
    pub passes: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub start: String,
    pub end: String,
    pub duration_s: f64,
    pub estimate_s: f64,
    pub file: String,
    /// USB / WiFi / SD / Simulator
    pub connection: String,
    pub layers: Vec<LayerSummary>,
    pub result: String,
}

/// What is known when a job starts; turned into a [`JobRecord`] at the end.
#[derive(Clone, Debug)]
pub struct JobStart {
    pub started_at: SystemTime,
    pub file: String,
    pub connection: String,
    pub estimate_s: f64,
    pub layers: Vec<LayerSummary>,
}

impl JobStart {
    pub fn new(project: &Project, file: String, connection: &str, estimate_s: f64) -> Self {
        JobStart { started_at: SystemTime::now(), file, connection: connection.into(), estimate_s, layers: summarize_layers(project) }
    }

    pub fn finish(&self, end: SystemTime, result: String) -> JobRecord {
        let dur = end.duration_since(self.started_at).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        JobRecord {
            start: iso_utc(self.started_at),
            end: iso_utc(end),
            duration_s: (dur * 10.0).round() / 10.0,
            estimate_s: (self.estimate_s * 10.0).round() / 10.0,
            file: self.file.clone(),
            connection: self.connection.clone(),
            layers: self.layers.clone(),
            result,
        }
    }
}

/// Output layers that actually have objects.
pub fn summarize_layers(p: &Project) -> Vec<LayerSummary> {
    p.layers
        .iter()
        .filter(|l| l.output && p.objects.iter().any(|o| o.layer == l.id))
        .map(|l| LayerSummary {
            name: l.name.clone(),
            mode: match l.mode {
                LayerMode::Line => "Cut",
                LayerMode::Mark => "Mark",
                LayerMode::Fill => "Fill",
                LayerMode::Image => "Image",
            }
            .into(),
            speed: l.speed,
            power: l.power,
            passes: l.passes,
        })
        .collect()
}

/// Map the device's `JobFinished` outcome to the logged result string.
pub fn map_result(ok: bool, msg: &str) -> String {
    if ok {
        "completed".into()
    } else if msg == "Job stopped" {
        "stopped".into()
    } else if msg.starts_with("Disconnected") || msg == "connection lost" {
        "disconnected".into()
    } else {
        format!("error: {msg}")
    }
}

pub fn default_path() -> Option<PathBuf> {
    crate::model::config_path("jobs.jsonl")
}

/// Job history path in an application-provided directory.
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join("jobs.jsonl")
}

pub fn append(path: &Path, rec: &JobRecord) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_string(rec).map_err(std::io::Error::other)?;
    line.push('\n');
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(line.as_bytes())
}

/// Read all records in file order; missing file → empty, corrupt lines skipped.
pub fn read_all(path: &Path) -> std::io::Result<Vec<JobRecord>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(String::from_utf8_lossy(&bytes).lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect())
}

pub fn clear(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn iso_utc(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn fmt_duration(s: f64) -> String {
    let t = s.round() as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

pub fn layers_text(r: &JobRecord) -> String {
    r.layers.iter().map(|l| format!("{} {} {:.0} mm/min {:.0}% ×{}", l.name, i18n::core(&l.mode), l.speed, l.power, l.passes)).collect::<Vec<_>>().join("; ")
}

/// Settings summary for "Copy settings to clipboard".
pub fn settings_text(r: &JobRecord) -> String {
    let mut s = format!("{} — {} ({}, {})\n", r.file, r.start, i18n::core(&r.connection), i18n::core(&r.result));
    for l in &r.layers {
        s += &i18n::tf(
            "core.history.settings_line",
            &[
                ("layer", &l.name),
                ("mode", &i18n::core(&l.mode)),
                ("speed", &format!("{:.0}", l.speed)),
                ("power", &format!("{:.0}", l.power)),
                ("passes", &l.passes.to_string()),
            ],
        );
        s.push('\n');
    }
    s
}

pub fn matches_filter(r: &JobRecord, f: &str) -> bool {
    matches_filter_with(r, f, i18n::core)
}

fn matches_filter_with(r: &JobRecord, f: &str, translate: impl Fn(&str) -> String) -> bool {
    let f = f.trim().to_lowercase();
    f.is_empty()
        || format!(
            "{} {} {} {} {} {} {} {}",
            r.start,
            r.file,
            translate(&r.file),
            r.connection,
            translate(&r.connection),
            r.result,
            translate(&r.result),
            layers_text(r)
        )
        .to_lowercase()
        .contains(&f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fluidfire-joblog-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("jobs.jsonl")
    }

    fn rec(result: &str) -> JobRecord {
        let st = JobStart {
            started_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            file: "box.svg".into(),
            connection: "Simulator".into(),
            estimate_s: 61.0,
            layers: vec![LayerSummary { name: "Cut".into(), mode: "Line".into(), speed: 600.0, power: 80.0, passes: 2 }],
        };
        st.finish(UNIX_EPOCH + Duration::from_secs(1_700_000_075), result.into())
    }

    #[test]
    fn filter_matches_stored_and_translated_values() {
        let mut r = rec("completed");
        r.file = "(unsaved)".into();
        let translate = |s: &str| {
            match s {
                "(unsaved)" => "(não salvo)",
                "Simulator" => "Simulador",
                "completed" => "concluído",
                other => other,
            }
            .to_string()
        };
        for f in ["(unsaved)", "NÃO SALVO", "simulator", "simulador", "completed", "concluído"] {
            assert!(matches_filter_with(&r, f, translate), "{f}");
        }
        assert!(!matches_filter_with(&r, "stopped", translate));
    }

    #[test]
    fn missing_history_is_empty() {
        assert!(read_all(&tmp("missing")).unwrap().is_empty());
    }

    #[test]
    fn directory_is_not_readable_as_history() {
        let p = tmp("directory");
        std::fs::create_dir_all(&p).unwrap();
        assert!(read_all(&p).is_err());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn round_trip() {
        let p = tmp("rt");
        assert!(read_all(&p).unwrap().is_empty());
        append(&p, &rec("completed")).unwrap();
        append(&p, &rec("stopped")).unwrap();
        let v = read_all(&p).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], rec("completed"));
        assert_eq!(v[0].start, "2023-11-14T22:13:20Z");
        assert_eq!(v[0].duration_s, 75.0);
        assert_eq!(v[1].result, "stopped");
        clear(&p).unwrap();
        assert!(read_all(&p).unwrap().is_empty());
        clear(&p).unwrap();
    }

    #[test]
    fn corrupt_lines_skipped() {
        let p = tmp("bad");
        append(&p, &rec("completed")).unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{not json\n\n{\"start\":1}\n\xff\xfe\n").unwrap();
        drop(f);
        append(&p, &rec("stopped")).unwrap();
        assert_eq!(read_all(&p).unwrap().len(), 2);
    }

    #[test]
    fn result_mapping() {
        assert_eq!(map_result(true, "Job finished"), "completed");
        assert_eq!(map_result(false, "Job stopped"), "stopped");
        assert_eq!(map_result(false, "Disconnected"), "disconnected");
        assert_eq!(map_result(false, "Disconnected during upload"), "disconnected");
        assert_eq!(map_result(false, "connection lost"), "disconnected");
        assert_eq!(map_result(false, "ALARM:1"), "error: ALARM:1");
    }

    /// Same sequence the app performs: start a job on the Simulator, log on `JobFinished`.
    #[test]
    fn simulator_job_writes_a_line() {
        use crate::device::{spawn, DevCmd, DevEvent, SIMULATOR};
        let p = tmp("sim");
        let (tx, rx) = spawn(|| {});
        tx.send(DevCmd::Connect { port: SIMULATOR.into(), baud: 115200 }).unwrap();
        let lines: Vec<String> = (0..50).map(|i| format!("G1 X{} Y{} F60000 S100", i % 3, i % 2)).collect();
        let mut start = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DevEvent::Connected(_)) if start.is_none() => {
                    start = Some(JobStart { started_at: SystemTime::now(), file: "t.svg".into(), connection: "Simulator".into(), estimate_s: 1.0, layers: vec![] });
                    tx.send(DevCmd::StartJob { name: "t".into(), lines: lines.clone() }).unwrap();
                }
                Ok(DevEvent::JobFinished { ok, msg }) => {
                    append(&p, &start.take().unwrap().finish(SystemTime::now(), map_result(ok, &msg))).unwrap();
                    break;
                }
                _ => {}
            }
        }
        let v = read_all(&p).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].result, "completed");
        assert_eq!(v[0].connection, "Simulator");
    }

    #[test]
    fn filter_and_text() {
        let r = rec("completed");
        assert!(matches_filter(&r, "BOX"));
        assert!(matches_filter(&r, "cut line"));
        assert!(!matches_filter(&r, "stopped"));
        assert!(settings_text(&r).contains("600 mm/min"));
    }
}
