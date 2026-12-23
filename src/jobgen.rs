//! G-code generation on a worker thread, so a big raster job doesn't freeze the UI.
//!
//! ```text
//!  UI thread                                   worker thread
//!  ─────────                                   ─────────────
//!  GenTask::spawn(rev, project.clone(), …) ──► generate_job_with(…, hook)
//!        │                                        │  hook(f): progress.store(f)
//!        │◄── progress (AtomicU32, f32 bits) ─────┤         return !cancel
//!        │─── cancel (AtomicBool) ───────────────►│
//!        │                                        │  interpret_with(…, hook)
//!  poll(current_rev) ◄── mpsc channel ────────────┘  repaint()
//!   ├ Pending      still running (progress() for the bar)
//!   ├ Done(out)    finished and `rev` still current
//!   ├ Stale        finished but the project changed since → discard
//!   ├ Cancelled    cancelled (never yields partial G-code)
//!   └ Failed       worker exited without a result
//! ```

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use crate::gcode::{self, JobOptions, PlannerNotice, Seg, Stats};
use crate::model::{Project, Settings};

/// Share of the progress bar given to G-code generation (the rest is interpret).
const GEN_SHARE: f32 = 0.9;

pub struct GenOutput {
    pub gcode: String,
    pub notices: Vec<PlannerNotice>,
    /// Preview segments (empty unless requested).
    pub segs: Vec<Seg>,
    pub stats: Stats,
}

pub enum Poll {
    Pending,
    Done(GenOutput),
    Stale,
    Cancelled,
    Failed(String),
}

/// One background generation run. Dropping it cancels the worker.
pub struct GenTask {
    /// Project revision the task was started from.
    pub rev: u64,
    pub started: Instant,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Option<GenOutput>>,
}

pub struct Limits {
    pub max_rate: f64,
    pub accel: f64,
}

impl GenTask {
    /// Start generating `project` (a cheap clone: images are `Arc`-shared).
    /// `keep_segs` keeps the interpreted segments (for the preview overlay).
    pub fn spawn(
        rev: u64,
        project: Project,
        settings: Settings,
        opts: JobOptions,
        limits: Limits,
        keep_segs: bool,
        repaint: impl Fn() + Send + 'static,
    ) -> Self {
        let progress = Arc::new(AtomicU32::new(0f32.to_bits()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (p, c) = (progress.clone(), cancel.clone());
        std::thread::Builder::new()
            .name("gcode-gen".into())
            .spawn(move || {
                // Positive f32 bit patterns order like the floats, so fetch_max keeps the bar monotonic.
                let hook = |f: f32| {
                    p.fetch_max((f * GEN_SHARE).to_bits(), Ordering::Relaxed);
                    !c.load(Ordering::Relaxed)
                };
                let interpret_hook = |f: f32| {
                    p.fetch_max((GEN_SHARE + f * (1.0 - GEN_SHARE)).to_bits(), Ordering::Relaxed);
                    !c.load(Ordering::Relaxed)
                };
                let out = gcode::generate_job_with(&project, &settings, &opts, &hook).and_then(|job| {
                    let (segs, stats) = gcode::interpret_with(&job.gcode, &settings, limits.max_rate, limits.accel, keep_segs, &interpret_hook)?;
                    Some(GenOutput { gcode: job.gcode, notices: job.notices, segs, stats })
                });
                let _ = tx.send(out);
                repaint();
            })
            .expect("spawn gcode worker");
        GenTask { rev, started: Instant::now(), progress, cancel, rx }
    }

    pub fn progress(&self) -> f32 {
        f32::from_bits(self.progress.load(Ordering::Relaxed))
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Check for a result. `current_rev` is the project's revision now: a result
    /// generated from an older revision is reported as `Stale` and dropped.
    pub fn poll(&self, current_rev: u64) -> Poll {
        match self.rx.try_recv() {
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Failed("G-code worker exited without returning a result".into()),
            Ok(None) => Poll::Cancelled,
            Ok(Some(_)) if self.cancel.load(Ordering::Relaxed) => Poll::Cancelled,
            Ok(Some(_)) if self.rev != current_rev => Poll::Stale,
            Ok(Some(out)) => Poll::Done(out),
        }
    }

    /// Block until finished (for tests and synchronous native callers).
    #[cfg(not(target_family = "wasm"))]
    pub fn wait(&self, current_rev: u64) -> Poll {
        loop {
            match self.poll(current_rev) {
                Poll::Pending => std::thread::sleep(std::time::Duration::from_millis(1)),
                other => return other,
            }
        }
    }
}

impl Drop for GenTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Affine;
    use crate::model::{Dither, Layer, LayerMode, ObjKind, Object, RasterImage};
    use std::cell::Cell;

    /// `mm` × `mm` grayscale gradient photo at `interval` mm.
    fn photo(mm: f64, interval: f64) -> Project {
        let (w, h) = (400u32, 400u32);
        let luma = (0..w * h).map(|i| ((i % w) * 255 / w) as u8 ^ ((i / w) as u8 & 0x1f)).collect();
        let mut p = Project::default();
        let mut l = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        l.dither = Dither::Grayscale;
        l.interval = interval;
        p.layers.push(l);
        p.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::scale(mm, mm),
            kind: ObjKind::Image(Arc::new(RasterImage::new(w, h, luma))),
            nonzero_fill: false,
            link_base: None,
        });
        p
    }

    const LIM: Limits = Limits { max_rate: 18000.0, accel: 2000.0 };

    #[test]
    fn generate_with_matches_generate() {
        let p = photo(20.0, 0.1);
        let s = Settings::default();
        let calls = Cell::new(0usize);
        let last = Cell::new(-1f32);
        let hook = |f: f32| {
            calls.set(calls.get() + 1);
            assert!((0.0..=1.0).contains(&f), "{f}");
            last.set(f);
            true
        };
        let a = gcode::generate(&p, &s, &JobOptions::default());
        let b = gcode::generate_with(&p, &s, &JobOptions::default(), &hook).unwrap();
        assert_eq!(a, b);
        assert!(calls.get() >= 200, "hook called per row, got {}", calls.get());
        assert_eq!(last.get(), 1.0);
    }

    #[test]
    fn cancel_stops_early() {
        let p = photo(200.0, 0.05); // 4000 rows
        let calls = Cell::new(0usize);
        let hook = |_f: f32| {
            calls.set(calls.get() + 1);
            calls.get() < 10
        };
        let t = Instant::now();
        assert!(gcode::generate_with(&p, &Settings::default(), &JobOptions::default(), &hook).is_none());
        assert_eq!(calls.get(), 10, "hook not called again after returning false");
        assert!(t.elapsed().as_millis() < 500, "{:?}", t.elapsed());
    }

    #[test]
    fn task_cancel_yields_nothing() {
        let task = GenTask::spawn(1, photo(200.0, 0.05), Settings::default(), JobOptions::default(), LIM, true, || {});
        task.cancel();
        assert!(matches!(task.wait(1), Poll::Cancelled));
    }

    #[test]
    fn disconnected_worker_is_a_failure() {
        let (tx, rx) = mpsc::channel();
        let task = GenTask {
            rev: 1,
            started: Instant::now(),
            progress: Arc::new(AtomicU32::new(0f32.to_bits())),
            cancel: Arc::new(AtomicBool::new(false)),
            rx,
        };
        drop(tx);
        assert!(matches!(task.poll(1), Poll::Failed(message) if !message.is_empty()));
    }

    #[test]
    fn stats_only_task_completes_without_preview_segments() {
        let task = GenTask::spawn(1, photo(10.0, 0.5), Settings::default(), JobOptions::default(), LIM, false, || {});
        let Poll::Done(out) = task.wait(1) else { panic!("expected Done") };
        assert!(out.segs.is_empty());
        assert!(out.stats.cut_mm > 0.0);
        assert_eq!(task.progress(), 1.0);
    }

    #[test]
    fn stale_result_discarded() {
        let p = photo(10.0, 0.5);
        let task = GenTask::spawn(1, p.clone(), Settings::default(), JobOptions::default(), LIM, false, || {});
        assert!(matches!(task.wait(2), Poll::Stale), "project edited (rev 1 → 2) while generating");
        let task = GenTask::spawn(2, p.clone(), Settings::default(), JobOptions::default(), LIM, true, || {});
        match task.wait(2) {
            Poll::Done(out) => {
                assert_eq!(out.gcode, gcode::generate(&p, &Settings::default(), &JobOptions::default()));
                assert!(!out.segs.is_empty());
                assert_eq!(task.progress(), 1.0);
            }
            _ => panic!("expected Done"),
        }
    }

    #[test]
    fn repaint_called_on_completion() {
        let (tx, rx) = mpsc::channel();
        let task = GenTask::spawn(0, photo(5.0, 0.5), Settings::default(), JobOptions::default(), LIM, false, move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert!(matches!(task.poll(0), Poll::Done(_)));
    }

    /// `cargo test --release --locked interpret_measure -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn interpret_measure() {
        let s = Settings::default();
        let g = gcode::generate(&photo(200.0, 0.05), &s, &JobOptions::default());
        println!("Raster G-code: {} bytes", g.len());
        for (label, keep_segs) in [("stats-only", false), ("preview", true)] {
            let mut samples = Vec::new();
            let mut count = 0;
            for _ in 0..5 {
                let t = Instant::now();
                let (segs, stats) = gcode::interpret_with(&g, &s, LIM.max_rate, LIM.accel, keep_segs, &|_| true).unwrap();
                samples.push(t.elapsed());
                count = segs.len();
                std::hint::black_box((segs, stats));
            }
            samples.sort_unstable();
            println!("{label}: {:?} median, {count} segments built", samples[2]);
        }
    }

    /// Freeze measurement for the PR: how long the UI thread used to block (sync
    /// generate + interpret) versus how long `spawn` + `poll` take on it now.
    /// `cargo test --release freeze_measure -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn freeze_measure() {
        let p = photo(200.0, 0.05);
        let s = Settings::default();
        let t = Instant::now();
        let g = gcode::generate(&p, &s, &JobOptions::default());
        let (segs, _) = gcode::interpret(&g, &s, LIM.max_rate, LIM.accel);
        let sync = t.elapsed();
        println!("sync generate+interpret (old UI-thread block): {sync:?}, {} bytes, {} segs", g.len(), segs.len());

        let t = Instant::now();
        let task = GenTask::spawn(1, p.clone(), s.clone(), JobOptions::default(), LIM, true, || {});
        let spawn = t.elapsed();
        let mut max_poll = std::time::Duration::ZERO;
        let mut frames = 0;
        let total = Instant::now();
        let out = loop {
            let t = Instant::now();
            let r = task.poll(1);
            max_poll = max_poll.max(t.elapsed());
            match r {
                Poll::Pending => {
                    frames += 1;
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
                Poll::Done(o) => break o,
                _ => panic!(),
            }
        };
        let t = Instant::now();
        drop(out); // the UI drops the old preview when replacing it
        let drop_t = t.elapsed();
        println!(
            "async: clone+spawn {spawn:?}, max poll {max_poll:?}, result drop {drop_t:?}, {frames} frames while generating, total {:?}",
            total.elapsed()
        );
    }
}
