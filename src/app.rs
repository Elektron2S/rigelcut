//! The main window: workspace with canvas, Cuts/Layers,
//! Laser / Move / Console panels and a colour palette.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::time::{Instant, UNIX_EPOCH};

use eframe::egui::{
    self, Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use rigelcut::preflight::PreflightReport;

use crate::device::{self, DevCmd, DevEvent, LogKind};
use crate::discover::{self, Found};
use crate::gcode::{self, JobOptions, Seg, Stats};
use crate::geom::{dist_point_segment, point_in_polygon, Affine, BBox, P};
use crate::dxf;
use crate::i18n;
use crate::icons::{self, Icon, IconButton};
use crate::import;
use crate::joblog::{self, JobStart};
use crate::machine_state::{Conn, JobRun, MachineEffect, MachineState, StreamTelemetry};
use crate::jobgen::{GenOutput, GenTask, Limits, Poll};
use crate::testgen::{self, CellShape, RowVar, TestKind, TestParams};
use crate::ipc;
use crate::remote_open::{DownloadError, DownloadUrl, DownloadedFile};
use crate::pulse;
use crate::materials::{MaterialStore, Preset};
use crate::materials_ui::{Notice, PresetsUi};
use crate::model::{Checklist, ChecklistEntry, Dither, FrameShape, Layer, LayerMode, LeadKind, LinkedFileStamp, MachineOrigin, ObjKind, Object, PathData, Project, RasterImage, Seam, Settings, StartAnchor, StartFrom, PALETTE};
use crate::uiutil::{self, Tone, BLUE, COOL, ICE, MIDNIGHT, PAPER, SLATE};

mod about_ui;
mod align_ui;
mod arrange_ui;
mod chrome_ui;
mod fill_ui;
mod handles_ui;
mod nest_ui;
mod history_file;
mod lang_ui;
mod layers_ui;
mod partgen_ui;
mod platform_ui;
mod playback_ui;
mod preview_raster;
mod probe_ui;
mod resume_ui;
mod support_bundle;
mod wizard_ui;

const MAX_RATE: f64 = gcode::EST_MAX_RATE;
const ACCEL: f64 = gcode::EST_ACCEL;
const LIMITS: Limits = Limits { max_rate: MAX_RATE, accel: ACCEL };
const UNDO_LIMIT: usize = 100;

fn link_transforms_match(a: Affine, b: Affine) -> bool {
    const EPSILON: f64 = 1e-9;
    [a.a - b.a, a.b - b.b, a.c - b.c, a.d - b.d, a.e - b.e, a.f - b.f]
        .into_iter()
        .all(|delta| delta.abs() <= EPSILON)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Rect,
    Ellipse,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Laser,
    Move,
    Console,
}

enum Drag {
    None,
    Move { start: P, start_bb: BBox, orig: Vec<(u64, Affine)>, targets: Vec<BBox> },
    Scale { anchor: P, corner: P, size: (f64, f64), orig: Vec<(u64, Affine)>, targets: Vec<BBox>, snapped: [Option<f64>; 2] },
    Rotate { center: P, from: f64, turned: f64, orig: Vec<(u64, Affine)> },
    Rubber { start: Pos2 },
    Create { start: P },
}

fn create_corners(raw_start: P, raw_end: P, snap: Option<f64>, shift: bool) -> (P, P) {
    let snap_point = |p| snap.map_or(p, |grid| crate::arrange::snap_point(p, grid));
    let (start, end) = (snap_point(raw_start), snap_point(raw_end));
    if shift {
        let side = (end.x - start.x).abs().max((end.y - start.y).abs());
        let end = P::new(
            start.x + side.copysign(raw_end.x - raw_start.x),
            start.y + side.copysign(raw_end.y - raw_start.y),
        );
        (start, end)
    } else {
        (start, end)
    }
}

/// Job history window state.
struct History {
    open: bool,
    rows: Vec<joblog::JobRecord>,
    load_error: Option<String>,
    filter: String,
    /// 0 start, 1 file, 2 connection, 3 est, 4 actual, 5 result
    sort_col: usize,
    sort_desc: bool,
    filtered_idx: Vec<usize>,
    index_key: Option<(String, usize, bool, i18n::Language)>,
    confirm_clear: bool,
    open_error_tx: Sender<String>,
    open_error_rx: Receiver<String>,
}

impl History {
    fn refresh_index(&mut self) {
        let language = i18n::current_language();
        if self.index_key.as_ref().is_some_and(|(filter, col, desc, lang)| {
            (filter, *col, *desc, *lang) == (&self.filter, self.sort_col, self.sort_desc, language)
        }) {
            return;
        }
        let mut idx: Vec<_> = (0..self.rows.len())
            .filter(|&i| joblog::matches_filter(&self.rows[i], &self.filter))
            .collect();
        idx.sort_by(|&a, &b| {
            let order = compare_records(&self.rows[a], &self.rows[b], self.sort_col, i18n::core);
            if self.sort_desc { order.reverse() } else { order }
        });
        self.filtered_idx = idx;
        self.index_key = Some((self.filter.clone(), self.sort_col, self.sort_desc, language));
    }
}

fn compare_records(x: &joblog::JobRecord, y: &joblog::JobRecord, col: usize, translate: impl Fn(&str) -> String) -> std::cmp::Ordering {
    let shown = |value: &str| translate(value).to_lowercase();
    match col {
        1 => shown(&x.file).cmp(&shown(&y.file)),
        2 => shown(&x.connection).cmp(&shown(&y.connection)),
        3 => x.estimate_s.total_cmp(&y.estimate_s),
        4 => x.duration_s.total_cmp(&y.duration_s),
        5 => shown(&x.result).cmp(&shown(&y.result)),
        _ => x.start.cmp(&y.start),
    }
}

struct Preview {
    segs: Vec<Seg>,
    stats: Stats,
    texture: Option<PreviewTexture>,
}

struct LivePreview {
    path: Preview,
    sd: bool,
}

struct PreviewTexture {
    handle: egui::TextureHandle,
    key: preview_raster::CacheKey,
}

#[derive(PartialEq)]
struct PreflightKey {
    doc_rev: u64,
    bed_and_travel: [u64; 3],
    placement: Option<JobPlacement>,
}

#[derive(Clone, Copy)]
enum MotionAction {
    Start,
    Frame,
}

impl MotionAction {
    fn not_idle_key(self) -> &'static str {
        match self {
            Self::Start => "msg.job_not_idle",
            Self::Frame => "msg.frame_not_idle",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct JobPlacement {
    design: BBox,
    offset: P,
    work_offset: P,
    bed: (f64, f64),
    origin: MachineOrigin,
}

impl JobPlacement {
    fn placed_design(&self) -> BBox {
        self.origin.bbox_to_machine(&self.design, self.bed).translated(self.offset)
    }

    fn preflight(&self, stats: &Stats) -> BoundsPreflight {
        BoundsPreflight { design: self.placed_design(), motion: stats.motion_bbox, work_offset: self.work_offset }
    }
}

/// The design outline and generated motion, both in controller work coordinates.
struct BoundsPreflight {
    design: BBox,
    motion: Option<BBox>,
    work_offset: P,
}

impl BoundsPreflight {
    fn fits(&self, bed: &BBox, bounds: &BBox) -> bool {
        let on_axis = |work: f64, offset: f64, min: f64, max: f64| {
            let machine = work + offset;
            // Allow floating-point error from combining the work coordinate and offset.
            let tolerance = f64::EPSILON * work.abs().max(offset.abs()).max(min.abs()).max(max.abs());
            machine.is_finite() && (min - tolerance..=max + tolerance).contains(&machine)
        };
        [bounds.min, bounds.max].into_iter().all(|p| {
            on_axis(p.x, self.work_offset.x, bed.min.x, bed.max.x)
                && on_axis(p.y, self.work_offset.y, bed.min.y, bed.max.y)
        })
    }

    fn frame_fits(&self, bed: &BBox) -> bool {
        let rounded = |p: P| P::new(gcode::round_output_coordinate(p.x), gcode::round_output_coordinate(p.y));
        self.fits(bed, &BBox { min: rounded(self.design.min), max: rounded(self.design.max) })
    }

    fn motion_warning(&self, bed: &BBox) -> Option<String> {
        self.motion.filter(|bbox| !self.fits(bed, bbox))
            .map(|_| i18n::t("msg.job_outside"))
    }
}

/// What a background job-generation run is for.
enum JobPurpose {
    /// Start or frame a job after checking its bounds.
    Motion { action: MotionAction, placement: JobPlacement },
    WizardMotion { action: MotionAction, placement: JobPlacement },
    /// Write the captured project's G-code to a file.
    Export(PathBuf),
    /// Time estimate message after adding a material test.
    TestEstimate,
    PartEstimate,
}

impl JobPurpose {
    fn label(&self) -> &'static str {
        match self {
            JobPurpose::Motion { action: MotionAction::Start, .. } | JobPurpose::WizardMotion { action: MotionAction::Start, .. } => "task.job",
            JobPurpose::Motion { action: MotionAction::Frame, .. } | JobPurpose::WizardMotion { action: MotionAction::Frame, .. } => "task.frame",
            JobPurpose::Export(_) => "task.export",
            JobPurpose::TestEstimate | JobPurpose::PartEstimate => "task.estimate",
        }
    }
}

struct JobGen {
    task: GenTask,
    purpose: JobPurpose,
}

/// Only show the progress bar for runs longer than this (avoids flicker).
const GEN_BAR_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

struct PendingStart {
    rev: u64,
    placement: JobPlacement,
    stream_only: bool,
    gcode: String,
    stats: Stats,
    segs: Vec<Seg>,
    warnings: Vec<String>,
    /// Pre-start checklist items and their tick state (reset for every job).
    checklist: Vec<ChecklistEntry>,
    ticks: Vec<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum PendingUnsaved {
    New,
    OpenFile(PathBuf),
    OpenDownloaded(DownloadedFile),
    OpenOnline(Box<platform_ui::DownloadedModel>),
    Quit,
}

const STREAM_HUD_AUTO_SECS: f64 = 5.0;

#[derive(Default)]
struct StreamHud {
    pinned: bool,
    dismissed_job: Option<Instant>,
}

impl StreamHud {
    fn is_open(&self, started: Instant, elapsed: f64) -> bool {
        self.pinned || (self.dismissed_job != Some(started) && elapsed < STREAM_HUD_AUTO_SECS)
    }

    fn toggle(&mut self, started: Instant, elapsed: f64) {
        self.pinned = !self.is_open(started, elapsed);
        self.dismissed_job = (!self.pinned).then_some(started);
    }
}

pub struct App {
    /// Set once the first frame has checked the window against the monitor size.
    window_fitted: bool,
    project: Project,
    settings: Settings,
    /// True when `settings.json` failed to load on startup; suppresses automatic
    /// saves so we never overwrite a corrupt or unreadable file with defaults.
    settings_load_failed: bool,
    undo: Vec<(Project, u64)>,
    redo: Vec<(Project, u64)>,
    sel: BTreeSet<u64>,
    origin: Pos2,
    zoom: f32,
    fitted: bool,
    tool: Tool,
    drag: Drag,
    drag_checkpointed: bool,
    /// Active continuous layer-setting edit (`(layer_id, field, gesture)`) whose undo
    /// checkpoint has already been recorded for the current drag or text entry.
    layer_edit_coalesce: Option<(u32, &'static str, LayerEditGesture)>,
    layer_settings_scope: u64,
    // The Weak keeps each cached address reserved without retaining the raster data.
    textures: HashMap<usize, (Weak<RasterImage>, egui::TextureHandle)>,
    dev: Sender<DevCmd>,
    events: Receiver<DevEvent>,
    /// Connection, controller status and active job lifecycle.
    machine: MachineState,
    stream_hud: StreamHud,
    log: VecDeque<(LogKind, String)>,
    console_in: String,
    ports: Vec<String>,
    /// Background serial-port enumeration (never blocks the UI thread).
    port_scan: crate::portscan::PortScan,
    /// Cached bounding boxes / frame outline for the canvas.
    geom: crate::viewcache::GeomCache,
    rev: u64,
    doc_rev: u64,
    next_doc_rev: u64,
    saved_doc_rev: u64,
    preview_rev: u64,
    preview: Option<Preview>,
    live_preview: Option<LivePreview>,
    show_preview: bool,
    show_preflight: bool,
    preflight_expanded: bool,
    preflight: Option<(PreflightKey, PreflightReport)>,
    preview_t: f32,
    preview_playing: bool,
    preview_started_frame: Option<u64>,
    preview_speed: u32,
    cur_layer: Option<u32>,
    project_path: Option<PathBuf>,
    pending_unsaved: Option<PendingUnsaved>,
    allow_close: bool,
    message: Option<(String, bool, Instant)>,
    last_error: Option<String>,
    /// Earliest time the next alignment pulse is accepted (the last pulse is still firing / settling).
    pulse_ready_at: Option<Instant>,
    pending_start: Option<PendingStart>,
    /// Background preview generation (`rev` = revision it was started from).
    preview_task: Option<GenTask>,
    /// Background generation for start / export / test estimate (one at a time).
    job_gen: Option<JobGen>,
    egui_ctx: egui::Context,
    brand_icon: egui::TextureHandle,
    about: about_ui::AboutUi,
    lang_ui: lang_ui::LanguageUi,
    show_settings: bool,
    lock_ratio: bool,
    rotate_deg: f64,
    tab: Tab,
    cursor_world: Option<P>,
    search: Option<Receiver<SearchMsg>>,
    search_progress: (usize, usize),
    manual_host: String,
    wifi_ssid: String,
    wifi_pass: String,
    wifi_hostname: String,
    ipc: Option<Receiver<ipc::Msg>>,
    remote_open: Option<Receiver<Result<DownloadedFile, DownloadError>>>,
    platform: platform_ui::PlatformUi,
    remote_open_queue: VecDeque<DownloadUrl>,
    link_seen: Option<LinkedFileStamp>,
    link_pending: Option<(LinkedFileStamp, Instant)>,
    link_checked: Instant,
    show_test: bool,
    test: TestParams,
    /// "Replace the design" instead of adding the test next to what is there.
    test_clear: bool,
    /// Move a new test to a free spot when its position is already taken.
    test_autoplace: bool,
    partgen: partgen_ui::PartGenState,
    setup: Option<probe_ui::Setup>,
    wizard: Option<wizard_ui::Wizard>,
    align: Option<align_ui::AlignState>,
    arrange: arrange_ui::ArrangeState,
    fill: fill_ui::FillState,
    nest: nest_ui::AutoNestState,
    history: History,
    /// Where the job history is written (None disables logging).
    job_log_path: Option<PathBuf>,
    /// Material library (layer setting presets) and its dialogs.
    presets: PresetsUi,
    /// Resume-after-interruption offer and dialog.
    resume: resume_ui::ResumeUi,
    /// Ephemeral UI state for canvas-first minimal chrome overlays.
    chrome: chrome_ui::ChromeState,
}

/// Whether a window of `window` points leaves too little room on a `monitor` of that
/// many points for the title bar and taskbar.
fn window_too_big(window: egui::Vec2, monitor: egui::Vec2) -> bool {
    window.x > monitor.x * 0.95 || window.y > monitor.y * 0.9
}

/// Where "Edit in Inkscape" writes a design that has no project file yet.
/// `$HOME` is usually unset on Windows, so use the platform data folder.
fn unsaved_designs_dir() -> PathBuf {
    dirs::data_dir()
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_default()
        .join("rigelcut/designs")
}

fn file_key(p: &Path) -> Option<LinkedFileStamp> {
    let m = std::fs::metadata(p).ok()?;
    let nanos = match m.modified().ok()?.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    Some((nanos, m.len()))
}

enum SearchMsg {
    Progress(usize, usize),
    Done(Vec<Found>),
}

fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn shape_layer(project: &mut Project, active: Option<u32>) -> u32 {
    if let Some(layer) = active.and_then(|id| project.layer(id)).filter(|l| l.mode != LayerMode::Image) {
        return layer.id;
    }
    project.layer_for_color([0, 0, 0], LayerMode::Line)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, msgs: Vec<ipc::Msg>) -> Self {
        uiutil::apply_brand_theme(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let ipc_ctx = cc.egui_ctx.clone();
        let ipc_rx = ipc::listen(move || ipc_ctx.request_repaint());
        let (dev, events) = device::spawn(move || ctx.request_repaint());
        let (settings, first_run, settings_error) = match Settings::load_default_path() {
            Ok(Some(s)) => (s, false, None),
            Ok(None) => (Settings::default(), true, None),
            Err(e) => (
                Settings::default(),
                false,
                Some(i18n::tf("core.settings.load_failed", &[("error", &format!("{e:#}"))])),
            ),
        };
        let settings_load_failed = settings_error.is_some();
        let active_lang = i18n::init_from_code(&settings.language);
        if !uiutil::has_script_font(active_lang) {
            let _ = i18n::activate_installed(i18n::Language::En);
        }
        let (materials, materials_warning) = MaterialStore::load();
        let mut app = Self::with_device(cc.egui_ctx.clone(), settings, materials, dev, events);
        app.resume.checkpoint_path = crate::resume::JobCheckpoint::default_path();
        app.resume.load_checkpoint();
        app.settings_load_failed = settings_load_failed;
        app.ipc = ipc_rx;
        // Enumerating serial ports can take hundreds of ms on Windows: scan in the background.
        if first_run && !settings_load_failed {
            app.open_wizard();
        } else {
            app.port_scan.start(&cc.egui_ctx);
        }
        let startup_errors: Vec<String> = [settings_error, materials_warning].into_iter().flatten().collect();
        for w in &startup_errors {
            eprintln!("{w}");
        }
        if !startup_errors.is_empty() {
            app.error(startup_errors.join(" | "));
        }
        for m in msgs {
            app.handle_msg(m);
        }
        app
    }

    fn with_device(egui_ctx: egui::Context, settings: Settings, materials: MaterialStore, dev: Sender<DevCmd>, events: Receiver<DevEvent>) -> Self {
        let ports = crate::portscan::merge_ports(vec![device::SIMULATOR.into()], &settings.wifi_hosts, &settings.port);
        let icon = uiutil::brand_icon();
        let brand_icon = egui_ctx.load_texture(
            "RigelCut icon",
            egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba),
            egui::TextureOptions::LINEAR,
        );
        let (open_error_tx, open_error_rx) = mpsc::channel();
        App {
            project: Project::default(),
            settings,
            settings_load_failed: false,
            undo: Vec::new(),
            redo: Vec::new(),
            sel: BTreeSet::new(),
            origin: Pos2::ZERO,
            zoom: 1.0,
            fitted: false,
            tool: Tool::Select,
            drag: Drag::None,
            drag_checkpointed: false,
            layer_edit_coalesce: None,
            layer_settings_scope: 0,
            textures: HashMap::new(),
            dev,
            events,
            machine: MachineState::new(),
            stream_hud: StreamHud::default(),
            log: VecDeque::new(),
            console_in: String::new(),
            ports,
            port_scan: Default::default(),
            geom: Default::default(),
            rev: 1,
            doc_rev: 1,
            next_doc_rev: 2,
            saved_doc_rev: 1,
            preview_rev: 0,
            preview: None,
            live_preview: None,
            show_preview: false,
            show_preflight: true,
            preflight_expanded: false,
            preflight: None,
            preview_t: 1.0,
            preview_playing: false,
            preview_started_frame: None,
            preview_speed: 1,
            cur_layer: None,
            project_path: None,
            pending_unsaved: None,
            allow_close: false,
            message: None,
            last_error: None,
            pulse_ready_at: None,
            pending_start: None,
            preview_task: None,
            about: Default::default(),
            lang_ui: Default::default(),
            job_gen: None,
            egui_ctx,
            brand_icon,
            show_settings: false,
            lock_ratio: true,
            rotate_deg: 90.0,
            tab: Tab::Laser,
            cursor_world: None,
            search: None,
            search_progress: (0, 0),
            manual_host: String::new(),
            wifi_ssid: String::new(),
            wifi_pass: String::new(),
            wifi_hostname: "laser-controller".into(),
            ipc: None,
            remote_open: None,
            platform: platform_ui::PlatformUi::default(),
            remote_open_queue: VecDeque::new(),
            link_seen: None,
            link_pending: None,
            window_fitted: false,
            link_checked: Instant::now(),
            history: History {
                open: false,
                rows: Vec::new(),
                load_error: None,
                filter: String::new(),
                sort_col: 0,
                sort_desc: true,
                filtered_idx: Vec::new(),
                index_key: None,
                confirm_clear: false,
                open_error_tx,
                open_error_rx,
            },
            job_log_path: joblog::default_path(),
            show_test: false,
            test: TestParams::defaults(TestKind::Engrave),
            test_clear: false,
            test_autoplace: true,
            partgen: Default::default(),
            setup: None,
            wizard: None,
            align: None,
            arrange: Default::default(),
            fill: Default::default(),
            nest: Default::default(),
            presets: PresetsUi::new(materials),
            resume: Default::default(),
            chrome: Default::default(),
        }
    }

    // ------------------------------------------------------------ helpers

    fn to_screen(&self, p: P) -> Pos2 {
        Pos2::new(self.origin.x + p.x as f32 * self.zoom, self.origin.y - p.y as f32 * self.zoom)
    }
    fn to_world(&self, s: Pos2) -> P {
        P::new(((s.x - self.origin.x) / self.zoom) as f64, ((self.origin.y - s.y) / self.zoom) as f64)
    }

    fn info(&mut self, s: impl Into<String>) {
        self.message = Some((s.into(), false, Instant::now()));
    }
    fn error(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.last_error = Some(s.clone());
        self.message = Some((s, true, Instant::now()));
    }

    fn copy_support_bundle(&mut self, ctx: &egui::Context) {
        ctx.copy_text(support_bundle::format(&self.settings, &self.machine, self.last_error.as_deref()));
        self.info(i18n::t("menu.help.support_bundle_copied"));
    }

    pub(crate) fn save_settings(&mut self) {
        if self.settings_load_failed {
            return;
        }
        if let Err(e) = self.settings.save() {
            let msg = i18n::tf("msg.save_settings_failed", &[("error", &format!("{e:#}"))]);
            eprintln!("{msg}");
            self.error(msg);
        }
    }

    fn save_settings_explicit(&mut self) {
        match self.settings.save() {
            Ok(()) => {
                self.settings_load_failed = false;
                self.info(i18n::t("msg.saved_settings"));
            }
            Err(e) => {
                let msg = i18n::tf("msg.save_settings_failed", &[("error", &format!("{e:#}"))]);
                eprintln!("{msg}");
                self.error(msg);
            }
        }
    }

    fn push_undo_snapshot(&mut self, snapshot: (Project, u64)) {
        self.undo.push(snapshot);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    fn checkpoint(&mut self) {
        self.record_edit(self.project.clone());
    }
    fn record_edit(&mut self, before: Project) {
        self.push_undo_snapshot((before, self.doc_rev));
        self.redo.clear();
        self.layer_edit_coalesce = None;
        self.changed();
    }
    fn record_layer_edit(&mut self, before_layers: Vec<Layer>) {
        let mut before = self.project.clone();
        before.layers = before_layers;
        self.record_edit(before);
    }
    fn finish_layer_edits(&mut self, layer_id: u32, before_layers: Vec<Layer>, tracker: LayerEditTracker) {
        if tracker.discrete_changed {
            self.record_layer_edit(before_layers);
        } else if let Some((field, edit_gesture, active_gesture)) = tracker.continuous {
            let same_gesture = edit_gesture.is_some_and(|g| self.layer_edit_coalesce == Some((layer_id, field, g)));
            if same_gesture {
                self.changed();
            } else {
                self.record_layer_edit(before_layers);
            }
            self.layer_edit_coalesce = active_gesture.map(|g| (layer_id, field, g));
        } else if !tracker.coalesced_active {
            self.layer_edit_coalesce = None;
        }
    }
    fn advance_doc_rev(&mut self) {
        self.doc_rev = self.next_doc_rev;
        self.next_doc_rev += 1;
    }
    fn changed(&mut self) {
        self.advance_doc_rev();
        self.invalidate_preview();
    }
    fn invalidate_preview(&mut self) {
        self.preview_playing = false;
        self.rev += 1;
    }
    fn do_undo(&mut self) {
        if let Some(snapshot) = self.undo.pop() {
            let before = self.restore_snapshot(snapshot);
            self.redo.push(before);
        }
    }
    fn do_redo(&mut self) {
        if let Some(snapshot) = self.redo.pop() {
            let before = self.restore_snapshot(snapshot);
            self.push_undo_snapshot(before);
        }
    }
    fn restore_snapshot(&mut self, (project, doc_rev): (Project, u64)) -> (Project, u64) {
        let before = (std::mem::replace(&mut self.project, project), std::mem::replace(&mut self.doc_rev, doc_rev));
        let ids: BTreeSet<u64> = self.project.objects.iter().map(|o| o.id).collect();
        self.sel.retain(|i| ids.contains(i));
        self.layer_edit_coalesce = None;
        self.invalidate_preview();
        before
    }

    fn sel_bbox(&self) -> BBox {
        self.project.bbox_of(self.sel.iter())
    }

    fn transform_selection(&mut self, t: Affine) {
        for o in &mut self.project.objects {
            if self.sel.contains(&o.id) {
                o.transform = t.then_after(&o.transform);
            }
        }
        self.changed();
    }

    fn connected(&self) -> bool {
        self.machine.is_connected()
    }
    fn busy(&self) -> bool {
        self.machine.is_busy()
    }

    fn send(&self, line: &str) {
        let _ = self.dev.send(DevCmd::Line(line.to_string()));
    }

    // ------------------------------------------------------------ files

    fn is_dirty(&self) -> bool {
        self.doc_rev != self.saved_doc_rev
    }

    fn mark_clean(&mut self) {
        self.saved_doc_rev = self.doc_rev;
    }

    fn window_title(&self) -> String {
        let name = self.project_path.as_deref().and_then(Path::file_name)
            .map_or_else(|| i18n::t("file.untitled").into(), |name| name.to_string_lossy());
        let marker = if self.is_dirty() { "*" } else { "" };
        format!("RigelCut — {marker}{name}")
    }

    fn request_transition(&mut self, ctx: &egui::Context, action: PendingUnsaved) {
        if self.is_dirty() {
            self.pending_unsaved.get_or_insert(action);
        } else {
            self.run_transition(ctx, action);
        }
    }

    fn run_transition(&mut self, ctx: &egui::Context, action: PendingUnsaved) {
        match action {
            PendingUnsaved::New => {
                self.checkpoint();
                self.project = Project::default();
                self.platform.reset_document();
                self.layer_settings_scope += 1;
                self.sel.clear();
                self.project_path = None;
                self.link_seen = None;
                self.link_pending = None;
                self.mark_clean();
            }
            PendingUnsaved::OpenFile(path) => self.open_project_now(path),
            PendingUnsaved::OpenDownloaded(file) => self.load_project(file.path().to_path_buf(), false),
            PendingUnsaved::OpenOnline(download) => self.install_online_model(*download),
            PendingUnsaved::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        self.request_transition(ctx, PendingUnsaved::Quit);
    }

    fn handle_close_request(&mut self, ctx: &egui::Context, close_requested: bool) -> bool {
        if !close_requested || self.allow_close || !self.is_dirty() {
            return false;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.request_quit(ctx);
        true
    }

    fn resolve_unsaved_discard(&mut self, ctx: &egui::Context) {
        if let Some(action) = self.pending_unsaved.take() {
            self.run_transition(ctx, action);
        }
    }

    fn resolve_unsaved_cancel(&mut self) {
        self.pending_unsaved = None;
    }

    fn resolve_unsaved_save_with(&mut self, ctx: &egui::Context, save_ok: bool) {
        if save_ok {
            self.resolve_unsaved_discard(ctx);
        } else {
            self.resolve_unsaved_cancel();
        }
    }

    fn open_any(&mut self, path: PathBuf) {
        if Project::has_extension(&path) {
            self.request_transition(&self.egui_ctx.clone(), PendingUnsaved::OpenFile(path));
        } else {
            self.import(path);
        }
    }

    fn open_project_now(&mut self, path: PathBuf) {
        self.load_project(path, true);
    }

    fn load_project(&mut self, path: PathBuf, local: bool) {
        match Project::load(&path) {
            Ok(project) => self.install_project(project, local.then_some(path)),
            Err(e) => self.error(i18n::tf("msg.open_failed", &[("error", &format!("{e:#}"))])),
        }
    }

    fn install_project(&mut self, mut project: Project, path: Option<PathBuf>) {
        if let Some(path) = &path {
            self.note_file(path, false);
        } else {
            project.linked_file = None;
            project.linked_file_stamp = None;
            project.linked_source_ids.clear();
            for object in &mut project.objects {
                object.link_base = None;
            }
        }
        self.platform.reset_document();
        self.project = project;
        self.layer_settings_scope += 1;
        self.undo.clear();
        self.redo.clear();
        self.layer_edit_coalesce = None;
        self.sel.clear();
        self.project_path = path;
        self.link_seen = self.project.linked_file_stamp
            .or_else(|| self.project.linked_file.as_deref().and_then(file_key));
        self.link_pending = None;
        self.changed();
        if self.project_path.is_some() {
            self.mark_clean();
        }
    }

    fn import(&mut self, path: PathBuf) {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "svg" || ext == "svgz" {
            // SVGs are live-linked: saving them (e.g. in Inkscape) reloads them here.
            self.link_file(path.clone(), path);
        } else if self.import_unlinked(&path, &ext) {
            self.note_file(&path, false);
        }
    }

    fn import_unlinked(&mut self, path: &std::path::Path, ext: &str) -> bool {
        let before = self.project.clone();
        let mut note = String::new();
        let r = match ext {
            "svg" => import::import_downloaded_svg(&mut self.project, path, self.settings.curve_tolerance).map(|(ids, report)| {
                if let Some(message) = report.notice() {
                    note = format!("; {}", i18n::core(&message));
                }
                ids
            }),
            "dxf" => dxf::import_dxf(&mut self.project, path, self.settings.curve_tolerance).map(|(ids, report)| {
                let s = report.summary();
                note = i18n::tf("msg.dxf_note", &[("layers", &report.layers.to_string()), ("units", &report.units.to_string())]);
                if !s.is_empty() {
                    note.push_str("; ");
                    note.push_str(&i18n::core(&s));
                }
                ids
            }),
            _ => import::import_bitmap(&mut self.project, path, (self.settings.bed_width, self.settings.bed_height)),
        };
        match r {
            Ok(ids) => {
                self.record_edit(before);
                self.sel = ids.iter().copied().collect();
                self.info(i18n::tf("msg.imported", &[("count", &ids.len().to_string()), ("path", &path.display().to_string()), ("note", &note)]));
                true
            }
            Err(e) => {
                self.project = before;
                self.error(i18n::tf("msg.import_failed", &[("error", &format!("{e:#}"))]));
                false
            }
        }
    }

    fn handle_msg(&mut self, m: ipc::Msg) {
        match m {
            ipc::Msg::Raise => {}
            ipc::Msg::Open(p) => self.open_any(p),
            ipc::Msg::OpenUrl(url) => match DownloadUrl::parse(&url) {
                Ok(url) => {
                    self.remote_open_queue.push_back(url);
                    self.start_remote_open();
                }
                Err(key) => self.error(i18n::t(key)),
            },
            ipc::Msg::Link { watch, from } => self.link_file(watch, from),
        }
    }

    fn start_remote_open(&mut self) {
        if self.remote_open.is_none() && self.pending_unsaved.is_none()
            && let Some(url) = self.remote_open_queue.pop_front()
        {
            let ctx = self.egui_ctx.clone();
            self.remote_open = Some(url.start(move || ctx.request_repaint()));
        }
    }

    fn poll_remote_open(&mut self) {
        // Keep completed requests until an existing unsaved-changes prompt is resolved.
        if self.pending_unsaved.is_some() {
            return;
        }
        if let Some(rx) = &self.remote_open {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err(DownloadError::Worker),
            };
            self.remote_open = None;
            match result {
                Ok(file) if Project::has_extension(file.path()) => {
                    self.request_transition(&self.egui_ctx.clone(), PendingUnsaved::OpenDownloaded(file));
                }
                Ok(file) => {
                    let path = file.path();
                    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
                    self.import_unlinked(path, ext);
                }
                Err(error) => self.error(error.message()),
            }
        }
        self.start_remote_open();
    }

    /// Live-link `watch`, loading its current content from `from`.
    fn link_file(&mut self, watch: PathBuf, from: PathBuf) {
        let mut project = self.project.clone();
        if project.linked_file.as_ref() != Some(&watch) {
            // A different file: earlier linked objects stay, but stop following their file.
            for o in &mut project.objects {
                o.link_base = None;
            }
            project.linked_source_ids.clear();
            project.linked_file = Some(watch.clone());
        }
        if self.import_link(project, &from) && watch.exists() {
            self.note_file(&watch, false);
        }
    }

    fn reload_link(&mut self, content: &Path) {
        self.import_link(self.project.clone(), content);
    }

    /// Replace the linked objects with a fresh import of `content`, keeping the
    /// per-object placement applied in RigelCut and the layer settings (by colour and SVG paint mode).
    fn import_link(&mut self, mut project: Project, content: &Path) -> bool {
        let placements: HashMap<_, _> = project
            .objects
            .iter()
            .filter_map(|o| {
                let base = o.link_base?;
                let placement = if link_transforms_match(o.transform, base) {
                    Affine::IDENTITY
                } else {
                    base.inverse().map_or(Affine::IDENTITY, |inv| o.transform.then_after(&inv))
                };
                Some((o.id, placement))
            })
            .collect();
        let had_linked = !placements.is_empty();
        let was_selected = project.objects.iter().any(|o| o.link_base.is_some() && self.sel.contains(&o.id));
        let prev_source_ids = std::mem::take(&mut project.linked_source_ids);
        let legacy_order = prev_source_ids.is_empty();
        let mut by_source: HashMap<_, VecDeque<_>> = HashMap::new();
        if legacy_order {
            let ordered = project.objects.iter().filter_map(|o| placements.get(&o.id).copied());
            by_source.insert(None, ordered.collect());
        } else {
            for (id, source_id) in &prev_source_ids {
                by_source
                    .entry(source_id.as_deref())
                    .or_default()
                    .push_back(placements.get(id).copied().unwrap_or(Affine::IDENTITY));
            }
        }
        let uniform_placements: HashMap<_, _> = by_source
            .iter()
            .filter_map(|(&key, placements)| {
                let source_id = key?;
                let first = *placements.front()?;
                placements
                    .iter()
                    .all(|&placement| link_transforms_match(placement, first))
                    .then_some((source_id, first))
            })
            .collect();
        project.objects.retain(|o| o.link_base.is_none());
        let first_imported = project.objects.len();
        let resources_dir = project.linked_file.as_deref().unwrap_or(content).parent().map(std::path::Path::to_path_buf);
        let stamp = project.linked_file.as_deref().and_then(file_key);
        match import::import_svg_with_source_ids(&mut project, content, resources_dir.as_deref(), self.settings.curve_tolerance) {
            Ok((source_ids, report)) => {
                for (o, (_, source_id)) in project.objects[first_imported..].iter_mut().zip(&source_ids) {
                    let key = if legacy_order { None } else { source_id.as_deref() };
                    let placement = by_source
                        .get_mut(&key)
                        .and_then(VecDeque::pop_front)
                        .or_else(|| key.and_then(|id| uniform_placements.get(id).copied()));
                    o.link_base = Some(o.transform);
                    if let Some(placement) = placement.filter(|&p| !link_transforms_match(p, Affine::IDENTITY)) {
                        o.transform = placement.then_after(&o.transform);
                    }
                }
                let count = source_ids.len();
                let ids_set: BTreeSet<u64> = source_ids.iter().map(|(id, _)| *id).collect();
                project.linked_source_ids = source_ids;
                project.linked_file_stamp = stamp;
                let before = std::mem::replace(&mut self.project, project);
                self.link_seen = stamp;
                self.link_pending = None;
                self.record_edit(before);
                self.sel.retain(|i| self.project.objects.iter().any(|o| o.id == *i));
                if was_selected || !had_linked {
                    self.sel.extend(ids_set);
                }
                let name = self.project.linked_file.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                let key = if had_linked { "msg.reloaded" } else { "msg.linked" };
                let mut message = i18n::tf(key, &[("name", &name), ("count", &count.to_string())]);
                if let Some(note) = report.notice() {
                    let note = i18n::core(&note);
                    if report.masked_artwork_skipped {
                        message = note;
                    } else {
                        message.push_str("; ");
                        message.push_str(&note);
                    }
                }
                self.info(message);
                true
            }
            Err(e) => {
                self.error(i18n::tf("msg.load_failed", &[("path", &content.display().to_string()), ("error", &format!("{e:#}"))]));
                false
            }
        }
    }

    fn unlink(&mut self) {
        if self.project.linked_file.take().is_some() {
            self.changed();
        }
        for o in &mut self.project.objects {
            o.link_base = None;
        }
        self.project.linked_source_ids.clear();
        self.project.linked_file_stamp = None;
        self.link_seen = None;
        self.link_pending = None;
        self.info(i18n::t("msg.unlinked"));
    }

    /// Poll the linked file; reload once a change has been stable for 300 ms.
    fn watch_link(&mut self, ctx: &egui::Context) {
        let Some(path) = self.project.linked_file.clone() else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
        if self.link_checked.elapsed() < std::time::Duration::from_millis(250) || !matches!(self.drag, Drag::None) {
            return;
        }
        self.link_checked = Instant::now();
        let Some(key) = file_key(&path) else { return };
        if Some(key) == self.link_seen {
            self.link_pending = None;
            return;
        }
        match self.link_pending {
            Some((k, since)) if k == key && since.elapsed() > std::time::Duration::from_millis(300) => {
                self.link_seen = Some(key);
                self.link_pending = None;
                self.reload_link(&path);
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            }
            Some((k, _)) if k == key => {}
            _ => self.link_pending = Some((key, Instant::now())),
        }
    }

    /// The default window size does not fit small or high-DPI screens (1400x900 points
    /// is 1750x1125 pixels at 125% scaling on a 1080p display), which pushes the status
    /// bar and palette off-screen. Maximize instead when the window would not fit.
    fn fit_window_to_monitor(&mut self, ctx: &egui::Context) {
        if self.window_fitted {
            return;
        }
        let (monitor, inner) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().inner_rect));
        let (Some(monitor), Some(inner)) = (monitor, inner) else { return };
        self.window_fitted = true;
        if window_too_big(inner.size(), monitor) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
    }

    fn edit_in_inkscape(&mut self) {
        let linked = self.project.linked_file.clone().filter(|p| p.exists());
        let (path, new_link) = match linked {
            Some(p) => (p, None),
            None => {
                if self.project.objects.is_empty() {
                    self.error(i18n::t("msg.nothing_to_edit"));
                    return;
                }
                // Write the design out as SVG, then link it so saves come back here.
                let dir = match &self.project_path {
                    Some(p) => p.parent().map(|d| d.to_path_buf()).unwrap_or_default(),
                    None => unsaved_designs_dir(),
                };
                let stem = self.project_path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "design".into());
                let mut path = dir.join(format!("{stem}.svg"));
                let mut n = 2;
                while path.exists() {
                    path = dir.join(format!("{stem}-{n}.svg"));
                    n += 1;
                }
                let svg = crate::svg_export::to_svg(&self.project, (self.settings.bed_width, self.settings.bed_height));
                if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, svg)) {
                    self.error(i18n::tf("msg.write_path_failed", &[("path", &path.display().to_string()), ("error", &e.to_string())]));
                    return;
                }
                (path.clone(), Some(path))
            }
        };
        let started = std::process::Command::new(&self.settings.inkscape_cmd)
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Err(e) = started {
            // Leave the project as it was: no link to a file nobody will edit.
            if new_link.is_some() {
                let _ = std::fs::remove_file(&path);
            }
            self.error(i18n::tf("msg.inkscape_failed", &[("command", &self.settings.inkscape_cmd), ("error", &e.to_string())]));
            return;
        }
        if new_link.is_some() {
            // everything now comes from (and follows) that file
            let mut project = self.project.clone();
            for o in &mut project.objects {
                o.link_base = Some(o.transform);
            }
            project.linked_source_ids.clear();
            project.linked_file = Some(path.clone());
            if !self.import_link(project, &path) {
                return;
            }
        }
        self.info(i18n::tf("msg.inkscape_opened", &[("path", &path.display().to_string())]));
    }

    /// Remember `path` in the recent list and its folder as the last open (or save) folder.
    fn note_file(&mut self, path: &std::path::Path, saved: bool) {
        let canon = crate::recent::canonical(path);
        if let Some(dir) = canon.parent() {
            if saved {
                self.settings.last_save_dir = Some(dir.to_path_buf());
            } else {
                self.settings.last_open_dir = Some(dir.to_path_buf());
            }
        }
        crate::recent::push(&mut self.settings.recent_files, path);
        self.save_settings();
    }

    fn file_dialog(last_dir: &Option<PathBuf>) -> rfd::FileDialog {
        let d = rfd::FileDialog::new();
        match crate::recent::dialog_dir(last_dir) {
            Some(dir) => d.set_directory(dir),
            None => d,
        }
    }

    fn file_dialog_result(&mut self, path: Option<PathBuf>) -> Option<PathBuf> {
        // rfd returns None both for cancellation and when neither backend works.
        #[cfg(target_os = "linux")]
        if path.is_none() && !crate::file_picker::available() {
            self.error(i18n::core(crate::file_picker::UNAVAILABLE));
        }
        path
    }

    fn pick_file(&mut self, configure: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog) -> Option<PathBuf> {
        let dialog = configure(Self::file_dialog(&self.settings.last_open_dir));
        self.file_dialog_result(dialog.pick_file())
    }

    fn save_file(&mut self, configure: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog) -> Option<PathBuf> {
        let dialog = configure(Self::file_dialog(&self.settings.last_save_dir));
        self.file_dialog_result(dialog.save_file())
    }

    /// Open an entry of the recent list; missing files are dropped with a message.
    fn open_recent(&mut self, path: PathBuf) {
        if path.exists() {
            self.open_any(path);
        } else {
            crate::recent::remove(&mut self.settings.recent_files, &path);
            self.error(i18n::tf("msg.recent_missing", &[("path", &path.display().to_string())]));
            self.save_settings();
        }
    }

    fn dialog_import(&mut self) {
        let mut extensions = vec!["svg", "svgz", "dxf", "png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff"];
        extensions.push(Project::EXTENSION);
        if let Some(p) = self.pick_file(|d| d
            .add_filter(i18n::t("file.supported"), &extensions)
            .add_filter(i18n::t("file.all"), &["*"]))
        {
            self.open_any(p);
        }
    }

    fn dialog_open(&mut self) {
        if let Some(p) = self.pick_file(|d| d.add_filter(i18n::t("file.project"), &[Project::EXTENSION])) {
            self.open_any(p);
        }
    }

    fn save_project(&mut self, save_as: bool) -> bool {
        let path = if save_as || self.project_path.is_none() {
            self.save_file(|d| d.add_filter(i18n::t("file.project"), &[Project::EXTENSION]).set_file_name(format!("project.{}", Project::EXTENSION)))
        } else {
            self.project_path.clone()
        };
        path.is_some_and(|path| self.save_project_to(path))
    }

    fn save_project_to(&mut self, mut path: PathBuf) -> bool {
        if path.extension().is_none() {
            path.set_extension(Project::EXTENSION);
        }
        match self.project.save(&path) {
            Ok(()) => {
                self.info(i18n::tf("msg.saved", &[("path", &path.display().to_string())]));
                self.note_file(&path, true);
                self.project_path = Some(path);
                self.mark_clean();
                true
            }
            Err(e) => {
                self.error(i18n::tf("msg.save_failed", &[("error", &format!("{e:#}"))]));
                false
            }
        }
    }

    fn save_gcode(&mut self) {
        if self.project.objects.is_empty() {
            self.error(i18n::t("msg.nothing_to_export"));
            return;
        }
        let Some(mut path) = self.save_file(|d| d.add_filter("G-code", &["gcode", "nc", "gc"]).set_file_name("job.gcode"))
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("gcode");
        }
        self.spawn_job_gen(self.project.clone(), JobOptions::default(), JobPurpose::Export(path));
    }

    /// Start a background generation for `purpose`; refuses while one is running.
    fn spawn_job_gen(&mut self, project: Project, opts: JobOptions, purpose: JobPurpose) -> bool {
        if self.job_gen.is_some() {
            self.error(i18n::t("msg.already_generating"));
            return false;
        }
        let ctx = self.egui_ctx.clone();
        let keep_segs = matches!(purpose, JobPurpose::Motion { action: MotionAction::Start, .. });
        let task = GenTask::spawn(self.rev, project, self.settings.clone(), opts, LIMITS, keep_segs, move || ctx.request_repaint());
        self.job_gen = Some(JobGen { task, purpose });
        true
    }

    /// Collect finished background runs. Called once per frame.
    fn poll_preview(&mut self) {
        if !self.show_preview {
            self.preview_playing = false;
            self.preview_task = None; // dropping cancels it
        }
        if let Some(t) = &self.preview_task {
            match t.poll(self.rev) {
                Poll::Pending => {}
                Poll::Done(GenOutput { segs, stats, .. }) => {
                    self.preview = Some(Preview { segs, stats, texture: None });
                    self.preview_rev = t.rev;
                    self.preview_task = None;
                }
                // stale: ensure_preview restarts it for the current revision
                Poll::Stale | Poll::Cancelled => self.preview_task = None,
                Poll::Failed(error) => {
                    self.preview_task = None;
                    self.close_playback();
                    self.error(i18n::tf("msg.preview_failed", &[("error", &error.to_string())]));
                }
            }
        }
    }

    fn poll_gen(&mut self, ctx: &egui::Context) {
        if let Some(jg) = &self.job_gen {
            let rev = match jg.purpose {
                JobPurpose::Export(_) => jg.task.rev,
                JobPurpose::Motion { .. } | JobPurpose::WizardMotion { .. } | JobPurpose::TestEstimate | JobPurpose::PartEstimate => self.rev,
            };
            let r = jg.task.poll(rev);
            if !matches!(r, Poll::Pending) {
                let purpose = self.job_gen.take().unwrap().purpose;
                self.finish_job_gen(purpose, r);
                ctx.request_repaint();
            }
        }
        if self.preview_task.is_some() || self.job_gen.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn finish_job_gen(&mut self, purpose: JobPurpose, r: Poll) {
        let out = match r {
            Poll::Done(out) => out,
            Poll::Cancelled => {
                self.info(i18n::tf("msg.task_cancelled", &[("task", &i18n::t(purpose.label()))]));
                return;
            }
            Poll::Failed(error) => {
                self.error(i18n::tf("msg.task_failed", &[("task", &i18n::t(purpose.label())), ("error", &error.to_string())]));
                return;
            }
            Poll::Stale => {
                // The design changed while generating: never use the old G-code.
                match purpose {
                    JobPurpose::Motion { action: MotionAction::Start, .. } => {
                        self.info(i18n::t("msg.changed_regenerating"));
                        self.prepare_motion(MotionAction::Start);
                    }
                    JobPurpose::Motion { action: MotionAction::Frame, .. } =>
                        self.error(i18n::t("msg.changed_frame")),
                    JobPurpose::WizardMotion { action, .. } => self.error(i18n::t(match action {
                        MotionAction::Start => "msg.changed_start",
                        MotionAction::Frame => "msg.changed_frame",
                    })),
                    JobPurpose::Export(_) | JobPurpose::TestEstimate | JobPurpose::PartEstimate => {}
                }
                return;
            }
            Poll::Pending => unreachable!(),
        };
        match purpose {
            JobPurpose::Motion { action, placement } => self.finish_motion(action, placement, out, false),
            JobPurpose::WizardMotion { action, placement } => self.finish_motion(action, placement, out, true),
            JobPurpose::Export(path) => match std::fs::write(&path, out.gcode) {
                Ok(()) => {
                    self.info(i18n::tf("msg.wrote", &[("path", &path.display().to_string())]));
                    if let Some(d) = crate::recent::canonical(&path).parent() {
                        self.settings.last_save_dir = Some(d.to_path_buf());
                        self.save_settings();
                    }
                }
                Err(e) => self.error(i18n::tf("msg.write_failed", &[("error", &e.to_string())])),
            },
            JobPurpose::TestEstimate => {
                self.info(i18n::tf("msg.test_added", &[("duration", &gcode::fmt_duration(out.stats.seconds))]))
            }
            JobPurpose::PartEstimate => {
                self.info(i18n::tf("partgen.added", &[("duration", &gcode::fmt_duration(out.stats.seconds))]))
            }
        }
    }

    /// Floating progress bar(s) with Cancel for background generation.
    fn gen_progress_window(&mut self, ctx: &egui::Context) {
        let mut rows: Vec<(&'static str, f32, u8)> = Vec::new();
        if let Some(jg) = self.job_gen.as_ref().filter(|j| j.task.started.elapsed() > GEN_BAR_DELAY) {
            rows.push((jg.purpose.label(), jg.task.progress(), 1));
        }
        if let Some(t) = self.preview_task.as_ref().filter(|t| t.started.elapsed() > GEN_BAR_DELAY) {
            rows.push(("task.preview", t.progress(), 2));
        }
        if rows.is_empty() {
            return;
        }
        let mut cancel = 0;
        egui::Window::new("gen_progress")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_BOTTOM, [0.0, -70.0])
            .show(ctx, |ui| {
                for (label, f, which) in rows {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(i18n::t(label));
                        ui.add(egui::ProgressBar::new(f).desired_width(220.0).show_percentage());
                        if ui.button(i18n::t("dialog.cancel")).clicked() {
                            cancel = which;
                        }
                    });
                }
            });
        match cancel {
            1 => {
                if let Some(jg) = &self.job_gen {
                    jg.task.cancel();
                }
            }
            2 => {
                self.preview_task = None;
                self.close_playback();
            }
            _ => {}
        }
    }

    fn update_generation(&mut self, ctx: &egui::Context) {
        self.gen_progress_window(ctx);
        self.poll_gen(ctx);
    }

    // ------------------------------------------------------------ editing

    fn delete_selection(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        self.project.objects.retain(|o| !self.sel.contains(&o.id));
        self.sel.clear();
    }

    /// Edit → Weld: replace the selected vector objects (all on one layer) by
    /// one object holding the union of their closed contours. One undo step.
    fn weld_selection(&mut self) {
        let picked: Vec<&Object> = self
            .project
            .objects
            .iter()
            .filter(|o| self.sel.contains(&o.id) && matches!(o.kind, ObjKind::Vector(_)))
            .collect();
        if picked.len() < 2 && picked.iter().all(|o| crate::weld::closed_count(&o.world_paths()) < 2) {
            self.error(i18n::t("msg.weld_two"));
            return;
        }
        let layer = picked[0].layer;
        if picked.iter().any(|o| o.layer != layer) {
            self.error(i18n::t("msg.weld_layers"));
            return;
        }
        let groups: Vec<Vec<PathData>> = picked.iter().map(|o| o.world_paths()).collect();
        let before: usize = groups.iter().map(|g| crate::weld::closed_count(g)).sum();
        let fill = self.project.layer(layer).is_some_and(|l| l.mode == LayerMode::Fill);
        let paths = crate::weld::weld_with_fill_rules(
            groups.iter().zip(&picked).map(|(paths, o)| (paths.as_slice(), fill && o.nonzero_fill)),
        );
        if crate::weld::closed_count(&paths) == 0 {
            self.error(i18n::t("msg.weld_no_closed"));
            return;
        }
        let after = crate::weld::closed_count(&paths);
        let ids: BTreeSet<u64> = picked.iter().map(|o| o.id).collect();
        let n = ids.len();
        self.checkpoint();
        // the welded object takes the place (drawing order) of the first selected one
        let at = self.project.objects.iter().position(|o| ids.contains(&o.id)).unwrap_or(0);
        self.project.objects.retain(|o| !ids.contains(&o.id));
        let id = self.project.alloc_id();
        let obj = Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(paths), nonzero_fill: false, link_base: None };
        self.project.objects.insert(at.min(self.project.objects.len()), obj);
        self.sel.clear();
        self.sel.insert(id);
        self.info(i18n::tf("msg.welded", &[("count", &n.to_string()), ("before", &before.to_string()), ("after", &after.to_string())]));
    }

    fn duplicate_selection(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        let copies: Vec<Object> = self.project.objects.iter().filter(|o| self.sel.contains(&o.id)).cloned().collect();
        self.sel.clear();
        for mut o in copies {
            o.id = self.project.alloc_id();
            o.transform = Affine::translate(5.0, -5.0).then_after(&o.transform);
            self.sel.insert(o.id);
            self.project.objects.push(o);
        }
    }

    fn mirror(&mut self, horizontal: bool) {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            return;
        }
        self.checkpoint();
        let (sx, sy) = if horizontal { (-1.0, 1.0) } else { (1.0, -1.0) };
        self.transform_selection(Affine::scale_about(sx, sy, bb.center()));
    }

    fn rotate(&mut self, deg: f64) {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            return;
        }
        self.checkpoint();
        self.transform_selection(Affine::rotate_about(deg, bb.center()));
    }

    fn center_on_bed(&mut self) {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            return;
        }
        self.checkpoint();
        let c = bb.center();
        self.transform_selection(Affine::translate(self.settings.bed_width / 2.0 - c.x, self.settings.bed_height / 2.0 - c.y));
    }

    fn assign_color(&mut self, color: [u8; 3]) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        let sel: Vec<(u64, bool, LayerMode)> = self
            .project
            .objects
            .iter()
            .filter(|o| self.sel.contains(&o.id))
            .map(|o| {
                let cur = self.project.layer(o.layer).map(|l| l.mode).unwrap_or(LayerMode::Line);
                (o.id, matches!(o.kind, ObjKind::Image(_)), cur)
            })
            .collect();
        for (id, is_img, cur) in sel {
            let mode = if is_img { LayerMode::Image } else if cur == LayerMode::Image { LayerMode::Line } else { cur };
            let lid = self.project.layer_for_color(color, mode);
            if let Some(o) = self.project.objects.iter_mut().find(|o| o.id == id) {
                o.layer = lid;
            }
            self.cur_layer = Some(lid);
        }
        self.project.prune_layers();
    }

    fn create_shape(&mut self, a: P, b: P, ellipse: bool) {
        let bb = BBox::of_points(&[a, b]);
        if bb.width() < 0.2 || bb.height() < 0.2 {
            return;
        }
        let pts = if ellipse {
            let c = bb.center();
            let (rx, ry) = (bb.width() / 2.0, bb.height() / 2.0);
            let n = ((rx.max(ry) * 4.0) as usize).clamp(24, 360).next_multiple_of(4);
            let mut v: Vec<P> = (0..n)
                .map(|i| {
                    let t = i as f64 / n as f64 * std::f64::consts::TAU;
                    P::new(c.x + rx * t.cos(), c.y + ry * t.sin())
                })
                .collect();
            v.push(v[0]);
            v
        } else {
            vec![bb.min, P::new(bb.max.x, bb.min.y), bb.max, P::new(bb.min.x, bb.max.y), bb.min]
        };
        self.checkpoint();
        self.sync_cur_layer();
        let lid = shape_layer(&mut self.project, self.cur_layer);
        let id = self.project.alloc_id();
        self.project.objects.push(Object { id, layer: lid, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts, closed: true }]), nonzero_fill: false, link_base: None });
        self.sel = [id].into_iter().collect();
    }

    // ------------------------------------------------------------ machine

    fn job_placement(&self, design: BBox) -> Option<JobPlacement> {
        let status = self.machine.status();
        let work_offset = status.map_or(P::default(), |st| P::new(st.wco[0], st.wco[1]));
        let offset = match self.settings.start_from {
            StartFrom::Absolute => P::default(),
            StartFrom::CurrentPosition => {
                let st = status?;
                gcode::placement_offset(&design, self.settings.start_anchor, st.wpos(), &self.settings)
            }
        };
        Some(JobPlacement { design, offset, work_offset, bed: self.settings.bed(), origin: self.settings.machine_origin })
    }

    /// Where the job lands on the bed (machine coords) for the current start
    /// settings, or `None` when it can't be known yet.
    fn landing_bbox(&self) -> Option<BBox> {
        let bb = self.project.output_bbox();
        if bb.is_empty() {
            return None;
        }
        Some(self.job_placement(bb)?.placed_design())
    }

    /// A point of the job (bed coordinates) shifted by the start-from `offset`, as a bed point
    /// again: where it lands on the canvas. The offset lives in controller coordinates.
    fn job_point_on_bed(&self, p: P, off: P) -> P {
        let m = self.settings.to_machine(p);
        self.settings.to_bed(P::new(m.x + off.x, m.y + off.y))
    }

    fn bed_bbox(&self) -> BBox {
        BBox { min: P::default(), max: P::new(self.settings.bed_width, self.settings.bed_height) }
    }

    fn prepare_motion(&mut self, action: MotionAction) {
        self.prepare_motion_for(action, false);
    }

    fn prepare_motion_for(&mut self, action: MotionAction, wizard: bool) {
        if !self.machine.can_start_job() {
            self.error(i18n::t(action.not_idle_key()));
            return;
        }
        let bb = self.project.output_bbox();
        if bb.is_empty() {
            self.error(i18n::t(match action {
                MotionAction::Start => "msg.nothing_to_burn",
                MotionAction::Frame => "msg.nothing_to_frame",
            }));
            return;
        }
        let Some(placement) = self.job_placement(bb) else {
            self.error(i18n::t("msg.no_position"));
            return;
        };
        let purpose = if wizard { JobPurpose::WizardMotion { action, placement } } else { JobPurpose::Motion { action, placement } };
        self.spawn_job_gen(self.project.clone(), JobOptions { offset: placement.offset }, purpose);
    }

    fn finish_motion(&mut self, action: MotionAction, placement: JobPlacement, out: GenOutput, wizard: bool) {
        if !self.machine.can_start_job() {
            self.error(i18n::t(action.not_idle_key()));
            return;
        }
        if self.job_placement(placement.design) != Some(placement) {
            self.error(i18n::t(match action {
                MotionAction::Start => "msg.placement_start",
                MotionAction::Frame => "msg.placement_frame",
            }));
            return;
        }
        let bounds = placement.preflight(&out.stats);
        let bed = self.bed_bbox();
        let warning = bounds.motion_warning(&bed);
        let warning = warning.as_deref();
        if wizard {
            if let Some(warning) = warning {
                self.error(warning);
                return;
            }
            if !bounds.frame_fits(&bed) {
                self.error(i18n::t("msg.frame_outside"));
                return;
            }
        }
        match action {
            MotionAction::Start => self.confirm_start(out, placement, warning, wizard),
            MotionAction::Frame if !bounds.frame_fits(&bed) => {
                self.error(i18n::t("msg.frame_outside"));
            }
            MotionAction::Frame => {
                if let Some(warning) = warning {
                    self.push_log(LogKind::Error, warning.into());
                    self.error(warning);
                }
                self.send_frame(placement, wizard);
            }
        }
    }

    fn cancel_frame_preflight(&mut self) {
        if let Some(jg) = &self.job_gen
            && matches!(jg.purpose, JobPurpose::Motion { action: MotionAction::Frame, .. } | JobPurpose::WizardMotion { .. })
        {
            jg.task.cancel();
        }
    }

    fn set_work_origin(&mut self, at_head: bool) {
        self.cancel_frame_preflight();
        self.send(if at_head { "G10 L20 P1 X0 Y0" } else { "G10 L2 P1 X0 Y0" });
    }

    fn confirm_start(&mut self, out: GenOutput, placement: JobPlacement, warning: Option<&str>, stream_only: bool) {
        let GenOutput { gcode: g, stats, notices, segs } = out;
        let mut warnings = Vec::new();
        if let Some(warning) = warning {
            warnings.push(warning.into());
        }
        warnings.extend(notices.iter().map(|notice| i18n::core(&notice.to_string())));
        let checklist = self.machine.start_checklist(&self.settings.checklist, self.project.air_assist_layer().as_deref());
        let ticks = vec![false; checklist.len()];
        self.pending_start = Some(PendingStart { rev: self.rev, placement, stream_only, gcode: g, stats, segs, warnings, checklist, ticks });
    }

    fn over_wifi(&self) -> bool {
        self.machine.over_wifi(&self.settings.port)
    }

    fn start_job(&mut self, p: PendingStart) {
        if !self.machine.can_start_job() {
            self.error(i18n::t("msg.job_not_idle"));
            return;
        }
        if p.rev != self.rev {
            self.error(i18n::t("msg.changed_start"));
            return;
        }
        if self.job_placement(p.placement.design) != Some(p.placement) {
            self.error(i18n::t("msg.placement_review"));
            return;
        }
        let sd = !p.stream_only && self.over_wifi() && self.settings.sd_upload;
        let (seconds, commands) = (p.stats.seconds, p.stats.lines);
        self.begin_live_preview(p.segs, p.stats, sd);
        self.resume.started(&p.gcode, sd, self.machine.conn_port(), self.machine.status());
        self.log_checkpoint_warning();
        let log = Some(self.job_log_start(seconds, sd));
        if sd {
            self.machine.begin_sd_job(JobRun::new("SD job", 1000, seconds, log));
            let _ = self.dev.send(DevCmd::UploadAndRun { name: "rigelcut.gcode".into(), gcode: p.gcode, http_port: self.settings.http_port });
            return;
        }
        let lines: Vec<String> = p.gcode.lines().map(str::to_string).collect();
        self.machine.begin_job(JobRun::new("Job", commands, seconds, log));
        let _ = self.dev.send(DevCmd::StartJob { name: "job".into(), lines });
    }

    fn job_log_start(&self, estimate: f64, sd: bool) -> JobStart {
        let conn = self.machine.connection_label(&self.settings.port, sd);
        let file = self.project_path.as_ref().or(self.project.linked_file.as_ref()).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "(unsaved)".into());
        JobStart::new(&self.project, file, conn, estimate)
    }

    /// Append the finished job to the history file.
    fn log_job(&self, job: Option<JobRun>, result: String) {
        if let (Some(JobRun { log: Some(l), .. }), Some(path)) = (job, &self.job_log_path) {
            let _ = joblog::append(path, &l.finish(std::time::SystemTime::now(), result));
        }
    }

    fn send_frame(&mut self, placement: JobPlacement, laser_off: bool) {
        let opts = JobOptions { offset: placement.offset };
        let safe_settings = laser_off.then(|| Settings { frame_power: 0.0, ..self.settings.clone() });
        let settings = safe_settings.as_ref().unwrap_or(&self.settings);
        let g = match settings.frame_shape {
            FrameShape::Box => gcode::frame(&placement.design, settings, &opts),
            FrameShape::Hull => gcode::frame_path(&gcode::frame_outline(&self.project, FrameShape::Hull), settings, &opts),
        };
        self.start_frame(&g);
    }

    fn frame_selection(&mut self) {
        if !self.machine.can_start_job() {
            self.error(i18n::t("msg.frame_not_idle"));
            return;
        }
        let bb = self.project.selection_output_bbox(&self.sel);
        if bb.is_empty() {
            self.error(i18n::t("msg.nothing_selected_frame"));
            return;
        }
        let Some(placement) = self.job_placement(bb) else {
            self.error(i18n::t("msg.no_position"));
            return;
        };
        let bounds = BoundsPreflight { design: placement.placed_design(), motion: None, work_offset: placement.work_offset };
        if !bounds.frame_fits(&self.bed_bbox()) {
            self.error(i18n::t("msg.frame_outside"));
            return;
        }
        let outline = gcode::frame_outline_for_selection(&self.project, &self.sel, bb, self.settings.frame_shape);
        self.start_frame(&gcode::frame_path(&outline, &self.settings, &JobOptions { offset: placement.offset }));
    }

    fn start_frame(&mut self, g: &str) {
        let lines: Vec<String> = g.lines().map(str::to_string).collect();
        self.machine.begin_frame(JobRun::new("Frame", lines.len(), 0.0, None));
        let _ = self.dev.send(DevCmd::StartJob { name: "frame".into(), lines });
        self.reveal_laser_controls();
    }

    fn sync_cur_layer(&mut self) {
        if self.cur_layer.is_none_or(|id| self.project.layer(id).is_none()) {
            self.cur_layer = self.project.layers.first().map(|l| l.id);
        }
    }

    fn reveal_laser_controls(&mut self) {
        let chrome_changed = self.settings.minimal_chrome || !self.settings.show_sidebar || !self.settings.show_machine_panel;
        if chrome_changed {
            self.settings.minimal_chrome = false;
            self.settings.show_sidebar = true;
            self.settings.show_machine_panel = true;
            self.chrome.layer_popover = false;
            self.fitted = false;
        }
        self.tab = Tab::Laser;
    }

    /// 3×3 picker for which point of the job's bounding box sits at the head.
    fn anchor_picker(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(i18n::t("anchor.label")).on_hover_text(i18n::t("anchor.tip"));
            egui::Grid::new("start_anchor").spacing(Vec2::splat(2.0)).show(ui, |ui| {
                for (i, a) in StartAnchor::GRID.into_iter().enumerate() {
                    let on = self.settings.start_anchor == a;
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                    let v = ui.visuals();
                    let fill = if on { v.selection.bg_fill } else if resp.hovered() { v.widgets.hovered.bg_fill } else { v.widgets.inactive.bg_fill };
                    ui.painter().rect_filled(rect, 2.0, fill);
                    ui.painter().circle_filled(rect.center(), if on { 4.0 } else { 2.0 }, if on { v.selection.stroke.color } else { v.weak_text_color() });
                    if resp.on_hover_text(i18n::core(a.label())).clicked() {
                        self.settings.start_anchor = a;
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
            ui.weak(i18n::core(self.settings.start_anchor.label()));
        });
        match self.landing_bbox() {
            None if self.machine.status().is_none() => {
                ui.weak(i18n::t("anchor.unknown"));
            }
            Some(b) if !self.bed_bbox().contains_box(&b) => {
                ui.colored_label(
                    Color32::from_rgb(220, 120, 0),
                    i18n::tf(
                        "anchor.leave_bed",
                        &[("x1", &format!("{:.1}", b.min.x)), ("x2", &format!("{:.1}", b.max.x)), ("y1", &format!("{:.1}", b.min.y)), ("y2", &format!("{:.1}", b.max.y))],
                    ),
                );
            }
            _ => {}
        }
    }

    /// Pick up a finished background port scan.
    fn poll_ports(&mut self) {
        if let Some(scanned) = self.port_scan.poll() {
            if let Some(wizard) = &mut self.wizard {
                wizard.ports_scanned(&scanned);
            }
            self.ports = crate::portscan::merge_ports(scanned, &self.settings.wifi_hosts, &self.settings.port);
        }
    }

    fn poll_device(&mut self) {
        loop {
            let effect = match self.events.try_recv() {
                Ok(ev) => {
                    match &ev {
                        DevEvent::Log(k, line) => self.capture_config(*k, line),
                        DevEvent::Progress { done, .. } => self.resume.checkpoint_progress(Some(*done), None, false),
                        DevEvent::Status(status) => {
                            let hold = status.state.starts_with("Hold") && self.machine.state_str() != Some(status.state.as_str());
                            self.resume.checkpoint_progress(status.stream_acked, Some(status), hold);
                        }
                        _ => {}
                    }
                    self.machine.apply_event(ev)
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // The worker catches its own panics, so this should never happen; if it
                // does, never show a live connection that nothing is driving any more.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let effect = self.machine.worker_disconnected();
                    self.apply_machine_effect(effect);
                    break;
                }
            };
            self.apply_machine_effect(effect);
        }
        self.log_checkpoint_warning();
    }

    /// React in the GUI to a connection / job transition reported by [`MachineState`].
    fn apply_machine_effect(&mut self, effect: MachineEffect) {
        match effect {
            MachineEffect::None => {}
            MachineEffect::Connecting { port } => self.push_log(LogKind::Info, i18n::tf("msg.connecting", &[("port", &port)])),
            MachineEffect::Connected { banner, port } => {
                self.resume.on_connected();
                self.push_log(LogKind::Info, i18n::tf("msg.connected", &[("banner", &banner)]));
                if let Some(wizard) = &mut self.wizard {
                    wizard.connected(&port, &self.settings);
                } else if port != device::SIMULATOR && self.settings.probe_new_machines && !self.settings.known_machines.contains(&port) {
                    self.open_setup(false);
                }
            }
            MachineEffect::Disconnected { error, aborted_job } => {
                self.live_preview = None;
                self.cancel_frame_preflight();
                self.pending_start = None;
                if let Some(job) = &aborted_job {
                    let reason = if error.is_some() { "connection lost" } else { "Disconnected" };
                    self.resume.finished(&job.name, false, job.done, reason);
                }
                self.log_job(aborted_job, "disconnected".into());
                if let Some(st) = &mut self.setup {
                    st.disconnected();
                }
                if let Some(wizard) = &mut self.wizard {
                    wizard.disconnected();
                }
                match error {
                    Some(e) => {
                        let e = i18n::core(&e);
                        self.push_log(LogKind::Error, e.clone());
                        self.error(e);
                    }
                    None => self.push_log(LogKind::Info, i18n::t("laser.state.disconnected")),
                }
            }
            MachineEffect::Rehandshaking => {
                self.cancel_frame_preflight();
                self.pending_start = None;
                if let Some(wizard) = &mut self.wizard {
                    wizard.disconnected();
                }
            }
            MachineEffect::Log(k, line) => {
                let line = if matches!(k, LogKind::Info | LogKind::Error) { i18n::core(&line) } else { line };
                self.push_log(k, line)
            }
            MachineEffect::JobFinished(done) => {
                self.live_preview = None;
                self.resume.finished(&done.name, done.ok, done.acked, &done.raw_msg);
                self.log_job(done.job, done.log_result);
                let message = if done.ok {
                    i18n::core(&done.message)
                } else if done.name.is_empty() {
                    i18n::core(&done.raw_msg)
                } else {
                    format!("{}: {}", i18n::core(&done.name), i18n::core(&done.raw_msg))
                };
                self.push_log(if done.ok { LogKind::Info } else { LogKind::Error }, message.clone());
                if done.ok { self.info(message) } else { self.error(message) }
            }
            MachineEffect::WorkerStopped { message, aborted_job } => {
                self.live_preview = None;
                self.cancel_frame_preflight();
                if let Some(job) = &aborted_job {
                    self.resume.finished(&job.name, false, job.done, "connection worker crashed");
                }
                self.log_job(aborted_job, "disconnected".into());
                self.pending_start = None;
                if let Some(wizard) = &mut self.wizard {
                    wizard.disconnected();
                }
                let message = i18n::core(message);
                self.push_log(LogKind::Error, message.clone());
                self.error(message);
            }
        }
    }

    fn push_log(&mut self, k: LogKind, s: String) {
        if k == LogKind::Error {
            self.last_error = Some(s.clone());
        }
        self.log.push_back((k, s));
        while self.log.len() > 2000 {
            self.log.pop_front();
        }
    }

    // ------------------------------------------------------------ preview

    fn ensure_preview(&mut self, ctx: &egui::Context, bed: Rect, viewport: Rect) {
        if !self.show_preview {
            return;
        }
        if self.live_preview.is_none() && matches!(self.drag, Drag::None)
            && (self.preview_rev != self.rev || self.preview.is_none())
            && self.preview_task.as_ref().is_none_or(|t| t.rev != self.rev)
        {
            // Replacing an older task drops (cancels) it. The old preview stays up until the new one lands.
            let c = ctx.clone();
            self.preview_task = Some(GenTask::spawn(
                self.rev,
                self.project.clone(),
                self.settings.clone(),
                JobOptions::default(),
                LIMITS,
                true,
                move || c.request_repaint(),
            ));
        }
        let t_end = self.preview_seconds();
        let (bw, bh, smax) = (self.settings.bed_width, self.settings.bed_height, self.settings.s_max.max(1));
        let pv = if let Some(live) = &mut self.live_preview { Some(&mut live.path) } else { self.preview.as_mut() };
        let Some(pv) = pv else { return };
        let visible = bed.intersect(viewport);
        if !visible.is_positive() {
            return;
        }
        let to_uv = egui::emath::RectTransform::from_to(bed, preview_raster::FULL_UV);
        let visible_uv = to_uv.transform_rect(visible);
        let raster = preview_raster::Raster::new(bw, bh, visible_uv);
        let completed = pv.segs.partition_point(|s| s.t_end <= t_end);
        if pv.texture.as_ref().is_none_or(|tex| !tex.key.covers(&raster, self.zoom, completed, smax)) {
            let key = preview_raster::CacheKey::padded(bw, bh, visible_uv, self.zoom, completed, smax);
            let img = key.raster.image(&key.raster.burn(&pv.segs, t_end, smax));
            pv.texture = Some(PreviewTexture {
                handle: ctx.load_texture("preview", img, egui::TextureOptions::NEAREST),
                key,
            });
        }
    }

    fn prune_canvas_textures(&mut self) {
        if self.textures.is_empty() {
            return;
        }
        // Undo/redo can keep images alive, but only the active project needs their textures.
        let active_images: HashSet<_> = self
            .project
            .objects
            .iter()
            .filter_map(|o| match &o.kind {
                ObjKind::Image(img) => Some(Arc::as_ptr(img) as usize),
                ObjKind::Vector(_) => None,
            })
            .collect();
        self.textures.retain(|key, _| active_images.contains(key));
    }

    fn texture_for(&mut self, ctx: &egui::Context, img: &Arc<RasterImage>) -> egui::TextureId {
        let key = Arc::as_ptr(img) as usize;
        if let Some((_, t)) = self.textures.get(&key) {
            return t.id();
        }
        let (mut w, mut h) = (img.width as usize, img.height as usize);
        let has_alpha = img.has_transparency();
        let (mut luma, mut alpha) = (img.luma.clone(), if has_alpha { Some(img.alpha.clone()) } else { None });
        if w.max(h) > 4096 {
            let f = 4096.0 / w.max(h) as f64;
            let (nw, nh) = ((w as f64 * f) as u32, (h as f64 * f) as u32);
            if let Some(a_buf) = alpha {
                let mut la = Vec::with_capacity(luma.len() * 2);
                for (&l, &a) in luma.iter().zip(&a_buf) {
                    la.push(l);
                    la.push(a);
                }
                let ga = image::GrayAlphaImage::from_raw(w as u32, h as u32, la).unwrap();
                let r = image::imageops::resize(&ga, nw, nh, image::imageops::FilterType::Triangle);
                (w, h) = (r.width() as usize, r.height() as usize);
                luma = Vec::with_capacity(w * h);
                let mut ra = Vec::with_capacity(w * h);
                for p in r.pixels() {
                    luma.push(p.0[0]);
                    ra.push(p.0[1]);
                }
                alpha = Some(ra);
            } else {
                let g = image::GrayImage::from_raw(w as u32, h as u32, luma).unwrap();
                let r = image::imageops::resize(&g, nw, nh, image::imageops::FilterType::Triangle);
                (w, h) = (r.width() as usize, r.height() as usize);
                luma = r.into_raw();
            }
        }
        let pixels = if img.clip.is_some() || alpha.is_some() {
            let pixels = luma.into_iter().enumerate().map(|(i, l)| {
                let a = alpha.as_ref().map_or(255, |buf| buf[i]);
                let inside = img.clip.as_ref().is_none_or(|clip| {
                    let u = (i % w) as f64 + 0.5;
                    let v = (i / w) as f64 + 0.5;
                    let p = P::new(u / w as f64, 1.0 - v / h as f64);
                    clip.iter().fold(false, |inside, contour| inside ^ point_in_polygon(p, contour))
                });
                if inside {
                    Color32::from_rgba_unmultiplied(l, l, l, a)
                } else {
                    Color32::TRANSPARENT
                }
            }).collect();
            egui::ColorImage::new([w, h], pixels)
        } else {
            egui::ColorImage::from_gray([w, h], &luma)
        };
        let tex = ctx.load_texture(format!("img{key}"), pixels, egui::TextureOptions::LINEAR);
        let id = tex.id();
        self.textures.insert(key, (Arc::downgrade(img), tex));
        id
    }

    // ------------------------------------------------------------ hit testing

    fn hit(&self, p: P) -> Option<u64> {
        let tol = 6.0 / self.zoom as f64;
        for o in self.project.objects.iter().rev() {
            if !self.project.layer(o.layer).is_some_and(|l| l.visible) {
                continue;
            }
            let bb = o.bbox();
            if !(BBox { min: P::new(bb.min.x - tol, bb.min.y - tol), max: P::new(bb.max.x + tol, bb.max.y + tol) }).contains(p) {
                continue;
            }
            match &o.kind {
                ObjKind::Image(_) => {
                    if point_in_polygon(p, &o.image_corners()) {
                        return Some(o.id);
                    }
                }
                ObjKind::Vector(_) => {
                    let filled = self.project.layer(o.layer).is_some_and(|l| l.mode == LayerMode::Fill);
                    for path in o.world_paths() {
                        if path.pts.windows(2).any(|w| dist_point_segment(p, w[0], w[1]) < tol) {
                            return Some(o.id);
                        }
                        if (filled || path.closed) && point_in_polygon(p, &path.pts) {
                            return Some(o.id);
                        }
                    }
                }
            }
        }
        None
    }

    // ------------------------------------------------------------ UI sections

    fn port_label(&self, p: &str) -> String {
        if p.is_empty() {
            return i18n::t("laser.select_port");
        }
        if p == device::SIMULATOR {
            return i18n::t("laser.simulator");
        }
        if let Some((_, l)) = self.settings.wifi_hosts.iter().find(|(u, _)| u == p) {
            return format!("WiFi · {}", l.trim_start_matches("WiFi "));
        }
        if discover::parse_telnet_url(p).is_some() {
            return format!("WiFi · {}", p.trim_start_matches("telnet://"));
        }
        format!("USB · {}", short_port(p))
    }

    fn remember_host(&mut self, url: String, label: String) {
        if let Some(e) = self.settings.wifi_hosts.iter_mut().find(|(u, _)| *u == url) {
            e.1 = label;
        } else {
            self.settings.wifi_hosts.push((url.clone(), label));
        }
        if !self.ports.contains(&url) {
            self.ports.push(url);
        }
        self.save_settings();
    }

    fn start_search(&mut self, ctx: egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.search = Some(rx);
        self.search_progress = (0, 0);
        let done_tx = tx.clone();
        let spawned = std::thread::Builder::new().name("wifi-search".into()).spawn(move || {
            let ptx = tx.clone();
            let pctx = ctx.clone();
            // Always send Done, even on a panic, so the search spinner never hangs.
            let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                discover::search(move |c, t| {
                    if c % 8 == 0 || c == t {
                        let _ = ptx.send(SearchMsg::Progress(c, t));
                        pctx.request_repaint();
                    }
                })
            }))
            .unwrap_or_default();
            let _ = tx.send(SearchMsg::Done(found));
            ctx.request_repaint();
        });
        if spawned.is_err() {
            let _ = done_tx.send(SearchMsg::Done(Vec::new()));
        }
    }

    fn poll_search(&mut self) {
        let Some(rx) = &self.search else { return };
        let mut done = None;
        while let Ok(m) = rx.try_recv() {
            match m {
                SearchMsg::Progress(c, t) => self.search_progress = (c, t),
                SearchMsg::Done(f) => done = Some(f),
            }
        }
        if let Some(found) = done {
            self.search = None;
            if found.is_empty() {
                self.error(i18n::t("msg.no_controller_found"));
            } else {
                for f in &found {
                    self.push_log(LogKind::Info, i18n::tf("msg.found_at", &[("name", &f.name), ("url", &f.url()), ("status", &f.status)]));
                    self.remember_host(f.url(), f.label());
                }
                if found.len() == 1 && self.machine.is_disconnected() {
                    self.settings.port = found[0].url();
                }
                self.info(i18n::tf("msg.found_count", &[("count", &found.len().to_string())]));
            }
        }
    }

    /// Materials → Export presets…
    fn export_presets(&mut self) {
        let n = self.presets.store.presets.len();
        let json = match self.presets.store.to_json() {
            Ok(j) => j,
            Err(e) => return self.error(i18n::tf("msg.presets_export_failed", &[("error", &e.to_string())])),
        };
        let Some(mut path) = self.save_file(|d| {
            d.add_filter(i18n::t("file.presets"), &["json"]).add_filter(i18n::t("file.all"), &["*"]).set_file_name("material-presets.json")
        }) else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("json");
        }
        match std::fs::write(&path, json) {
            Ok(()) => self.info(i18n::tf("msg.presets_exported", &[("count", &n.to_string()), ("path", &path.display().to_string())])),
            Err(e) => self.error(i18n::tf("msg.save_path_failed", &[("path", &path.display().to_string()), ("error", &e.to_string())])),
        }
    }

    /// Materials → Load presets…
    fn load_presets(&mut self) {
        let Some(path) = self.pick_file(|d| d.add_filter(i18n::t("file.presets"), &["json"]).add_filter(i18n::t("file.all"), &["*"])) else {
            return;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => return self.error(i18n::tf("msg.read_path_failed", &[("path", &path.display().to_string()), ("error", &e.to_string())])),
        };
        match MaterialStore::parse_presets(&text) {
            Ok(presets) => match self.presets.import(presets, &name) {
                Some(Notice::Info(m)) => self.info(m),
                Some(Notice::Error(m)) => self.error(m),
                None => {} // conflicts: the dialog reports when the user has chosen
            },
            Err(e) => self.error(i18n::tf("msg.load_name_failed", &[("name", &name), ("error", &i18n::core(&e.to_string()))])),
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            let accent = if ui.visuals().dark_mode { ICE } else { BLUE };
            let mut wordmark = egui::text::LayoutJob::default();
            RichText::new("Rigel").color(ui.visuals().text_color()).append_to(&mut wordmark, ui.style(), egui::FontSelection::Default, egui::Align::Center);
            RichText::new("Cut").color(accent).append_to(&mut wordmark, ui.style(), egui::FontSelection::Default, egui::Align::Center);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.image((self.brand_icon.id(), Vec2::splat(23.0)));
                ui.label(wordmark);
            }).response.on_hover_text(i18n::t("app.tagline"));
            ui.separator();
            ui.menu_button(i18n::t("menu.file"), |ui| {
                if ui.button(i18n::t("menu.file.new")).clicked() {
                    self.request_transition(ui.ctx(), PendingUnsaved::New);
                }
                if ui.button(i18n::t("menu.file.open")).clicked() {
                    self.dialog_open();
                }
                let mut open_recent = None;
                let mut clear_recent = false;
                ui.add_enabled_ui(!self.settings.recent_files.is_empty(), |ui| {
                    ui.menu_button(i18n::t("menu.file.open_recent"), |ui| {
                        for p in &self.settings.recent_files {
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
                            let missing = !p.exists();
                            let label = if missing { egui::RichText::new(name).weak().strikethrough() } else { egui::RichText::new(name) };
                            let path_str = p.display().to_string();
                            let tip = if missing { i18n::tf("menu.file.not_found_remove", &[("path", path_str.as_str())]) } else { p.parent().map(|d| d.display().to_string()).unwrap_or_default() };
                            if ui.button(label).on_hover_text(tip).clicked() {
                                open_recent = Some(p.clone());
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button(i18n::t("menu.file.clear_recent")).clicked() {
                            clear_recent = true;
                            ui.close();
                        }
                    });
                });
                if let Some(p) = open_recent {
                    self.open_recent(p);
                }
                if clear_recent {
                    self.settings.recent_files.clear();
                    self.save_settings();
                }
                if ui.button(i18n::t("menu.file.import")).clicked() {
                    self.dialog_import();
                }
                if ui.button(i18n::t("menu.file.edit_inkscape")).clicked() {
                    self.edit_in_inkscape();
                }
                if ui.add_enabled(self.project.linked_file.is_some(), egui::Button::new(i18n::t("menu.file.unlink_svg"))).clicked() {
                    self.unlink();
                }
                ui.separator();
                if ui.button(i18n::t("menu.file.save")).clicked() {
                    self.save_project(false);
                }
                if ui.button(i18n::t("menu.file.save_as")).clicked() {
                    self.save_project(true);
                }
                self.platform_file_menu(ui);
                if ui.add_enabled(self.job_gen.is_none(), egui::Button::new(i18n::t("menu.file.save_gcode"))).clicked() {
                    self.save_gcode();
                }
                ui.separator();
                if ui.button(i18n::t("menu.file.machine_settings")).clicked() {
                    self.show_settings = true;
                }
                if ui.add_enabled(self.connected() && self.setup.is_none() && self.wizard.is_none(), egui::Button::new(i18n::t("menu.file.machine_setup"))).clicked() {
                    self.open_setup(true);
                }
                if ui.add_enabled(self.wizard.is_none() && self.setup.is_none(), egui::Button::new(i18n::t("wizard.title"))).clicked() {
                    self.open_wizard();
                    ui.close();
                }
                if ui.button(i18n::t("menu.file.quit")).clicked() {
                    self.request_quit(ui.ctx());
                }
            });
            ui.menu_button(i18n::t("menu.edit"), |ui| {
                if ui.add_enabled(!self.undo.is_empty(), egui::Button::new(i18n::t("menu.edit.undo"))).clicked() {
                    self.do_undo();
                }
                if ui.add_enabled(!self.redo.is_empty(), egui::Button::new(i18n::t("menu.edit.redo"))).clicked() {
                    self.do_redo();
                }
                ui.separator();
                if ui.button(i18n::t("menu.edit.select_all")).clicked() {
                    self.sel = self.project.objects.iter().map(|o| o.id).collect();
                }
                if ui.button(i18n::t("menu.edit.duplicate")).clicked() {
                    self.duplicate_selection();
                }
                if ui.button(i18n::t("menu.edit.delete")).clicked() {
                    self.delete_selection();
                }
                ui.separator();
                if ui
                    .add_enabled(!self.sel.is_empty(), egui::Button::new(i18n::t("menu.edit.weld")))
                    .on_hover_text(i18n::t("menu.edit.weld_tip"))
                    .clicked()
                {
                    self.weld_selection();
                }
                if ui.add_enabled(!self.sel.is_empty(), egui::Button::new(i18n::t("menu.edit.array"))).clicked() {
                    self.open_array();
                }
            });
            ui.menu_button(i18n::t("menu.arrange"), |ui| {
                if ui.button(i18n::t("menu.arrange.mirror_h")).clicked() {
                    self.mirror(true);
                }
                if ui.button(i18n::t("menu.arrange.mirror_v")).clicked() {
                    self.mirror(false);
                }
                if ui.button(i18n::t("menu.arrange.rotate_cw")).clicked() {
                    self.rotate(-90.0);
                }
                if ui.button(i18n::t("menu.arrange.rotate_ccw")).clicked() {
                    self.rotate(90.0);
                }
                if ui.button(i18n::t("menu.arrange.center_bed")).clicked() {
                    self.center_on_bed();
                }
                ui.separator();
                if ui.button(i18n::t("menu.arrange.fill_svg")).clicked() {
                    self.open_fill();
                }
                if ui.button(i18n::t("menu.arrange.auto_nest")).clicked() {
                    self.open_auto_nest();
                    ui.close();
                }
                ui.separator();
                self.align_menu(ui);
            });
            ui.menu_button(i18n::t("menu.materials"), |ui| {
                if ui
                    .add_enabled(!self.presets.store.presets.is_empty(), egui::Button::new(i18n::t("menu.materials.export")))
                    .on_hover_text(i18n::t("menu.materials.export_tip"))
                    .clicked()
                {
                    self.export_presets();
                    ui.close();
                }
                if ui
                    .button(i18n::t("menu.materials.load"))
                    .on_hover_text(i18n::t("menu.materials.load_tip"))
                    .clicked()
                {
                    self.load_presets();
                    ui.close();
                }
                if ui.button(i18n::t("menu.materials.starter")).clicked() {
                    self.presets.open_starter();
                    ui.close();
                }
                ui.separator();
                if ui.button(i18n::t("menu.materials.manage")).clicked() {
                    self.presets.open_manager();
                    ui.close();
                }
            });
            ui.menu_button(i18n::t("menu.tools"), |ui| {
                if ui.button(i18n::t("menu.tools.material_test")).clicked() {
                    self.show_test = true;
                }
                if ui.button(i18n::t("menu.tools.part_generators")).clicked() {
                    self.open_partgen();
                    ui.close();
                }
                if ui.button(i18n::t("align.menu")).clicked() {
                    self.open_alignment();
                    ui.close();
                }
                if ui.button(i18n::t("menu.tools.job_history")).clicked() {
                    self.open_history();
                }
            });
            ui.menu_button(i18n::t("menu.view"), |ui| {
                if ui.button(i18n::t("menu.view.zoom_bed")).clicked() {
                    self.fitted = false;
                }
                ui.checkbox(&mut self.show_preview, i18n::t("menu.view.preview_toolpaths"));
                ui.checkbox(&mut self.show_preflight, i18n::t("preflight.overlay"));
                ui.separator();
                let mut focus = self.settings.minimal_chrome;
                if ui.checkbox(&mut focus, i18n::t("menu.view.canvas_focus")).changed() {
                    self.toggle_minimal_chrome();
                }
                ui.add_enabled_ui(!self.settings.minimal_chrome, |ui| {
                    let mut sidebar = self.settings.show_sidebar;
                    if ui.checkbox(&mut sidebar, i18n::t("menu.view.show_sidebar")).changed() {
                        self.toggle_sidebar();
                    }
                });
                let mut machine = self.chrome_sidebar_visible() && self.settings.show_machine_panel;
                if ui.checkbox(&mut machine, i18n::t("menu.view.show_machine")).changed() {
                    self.toggle_machine_panel();
                }
            });
            ui.menu_button(i18n::t("menu.help"), |ui| {
                if let Some(lang) = self.lang_ui.menu(ui) {
                    self.settings.language = lang.code().into();
                    self.save_settings();
                    self.info(i18n::tf("menu.help.language_applied", &[("language", lang.native_name())]));
                }
                ui.separator();
                if ui.button(i18n::t("menu.help.copy_support_bundle")).clicked() {
                    self.copy_support_bundle(ui.ctx());
                    ui.close();
                }
                if ui.button(i18n::t("menu.help.about")).clicked() {
                    self.about.open(ui.ctx());
                    ui.close();
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(i18n::t("platform.short")).on_hover_text(i18n::t("platform.title")).clicked() {
                    self.platform.open_browser(ui.ctx());
                }
                if self.settings.minimal_chrome {
                    if ui
                        .button(i18n::t("chrome.exit_focus"))
                        .on_hover_text(i18n::t("chrome.focus_tip"))
                        .clicked()
                    {
                        self.toggle_minimal_chrome();
                    }
                    if !self.machine.is_disconnected() {
                        let (state, color) = self.machine_status_summary(ui.visuals());
                        if ui
                            .button(RichText::new(format!("● {state}")).color(color))
                            .on_hover_text(i18n::t("chrome.toggle_machine_tip"))
                            .clicked()
                        {
                            self.toggle_machine_panel();
                        }
                    }
                } else if ui
                    .button(format!("⛶ {}", i18n::t("chrome.focus")))
                    .on_hover_text(i18n::t("chrome.focus_tip"))
                    .clicked()
                {
                    self.toggle_minimal_chrome();
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::horizontal().id_salt("toolbar").auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                for (tool, icon, label, tip) in [
                    (Tool::Select, Icon::Select, "toolbar.select", "toolbar.select_tip"),
                    (Tool::Rect, Icon::Rect, "toolbar.rect", "toolbar.rect_tip"),
                    (Tool::Ellipse, Icon::Ellipse, "toolbar.ellipse", "toolbar.ellipse_tip"),
                ] {
                    if ui.add(IconButton::new(icon, i18n::t(label)).selected(self.tool == tool)).on_hover_text(i18n::t(tip)).clicked() {
                        self.tool = tool;
                    }
                }
                ui.separator();
                if ui.add(IconButton::new(Icon::Import, i18n::t("toolbar.import"))).clicked() {
                    self.dialog_import();
                }
                if ui.add(IconButton::new(Icon::Save, i18n::t("toolbar.save"))).clicked() {
                    self.save_project(false);
                }
                if ui.add(IconButton::new(Icon::TestGrid, i18n::t("toolbar.material_test"))).on_hover_text(i18n::t("toolbar.material_test_tip")).clicked() {
                    self.show_test = true;
                }
                if ui.add(IconButton::new(Icon::Edit, i18n::t("toolbar.edit_inkscape"))).on_hover_text(i18n::t("toolbar.edit_inkscape_tip")).clicked() {
                    self.edit_in_inkscape();
                }
                ui.separator();
                let has = !self.sel.is_empty();
                if ui.add_enabled(has, IconButton::icon(Icon::MirrorH, i18n::t("menu.arrange.mirror_h"))).on_hover_text(i18n::t("menu.arrange.mirror_h")).clicked() {
                    self.mirror(true);
                }
                if ui.add_enabled(has, IconButton::icon(Icon::MirrorV, i18n::t("menu.arrange.mirror_v"))).on_hover_text(i18n::t("menu.arrange.mirror_v")).clicked() {
                    self.mirror(false);
                }
                if ui.add_enabled(has, IconButton::icon(Icon::RotateCcw, i18n::t("menu.arrange.rotate_ccw"))).on_hover_text(i18n::t("menu.arrange.rotate_ccw")).clicked() {
                    self.rotate(90.0);
                }
                if ui.add_enabled(has, IconButton::icon(Icon::RotateCw, i18n::t("menu.arrange.rotate_cw"))).on_hover_text(i18n::t("menu.arrange.rotate_cw")).clicked() {
                    self.rotate(-90.0);
                }
                if ui.add_enabled(has, IconButton::icon(Icon::Center, i18n::t("menu.arrange.center_bed"))).on_hover_text(i18n::t("menu.arrange.center_bed")).clicked() {
                    self.center_on_bed();
                }
                if ui.add_enabled(has, IconButton::icon(Icon::Trash, i18n::t("toolbar.delete"))).on_hover_text(i18n::t("toolbar.delete")).clicked() {
                    self.delete_selection();
                }
                self.arrange_toolbar(ui);
                ui.separator();
                icons::toggle(ui, &mut self.show_preview, IconButton::new(Icon::Preview, i18n::t("toolbar.preview")));
                ui.toggle_value(&mut self.show_preflight, i18n::t("preflight.overlay"));
                if ui.add(IconButton::new(Icon::Fit, i18n::t("toolbar.fit"))).on_hover_text(i18n::t("menu.view.zoom_bed")).clicked() {
                    self.fitted = false;
                }
                ui.separator();
                if ui.add(IconButton::new(Icon::Info, i18n::t("toolbar.about"))).clicked() {
                    self.about.open(ui.ctx());
                }
            });
            scroll_to_new_focus(ui);
        });
        // numeric edit bar
        let bb = self.sel_bbox();
        if bb.is_empty() {
            ui.horizontal(|ui| {
                ui.weak(i18n::t("toolbar.nothing_selected"));
            });
            return;
        }
        ui.add_enabled_ui(true, |ui| {
            ui.horizontal(|ui| {
                self.selection_transform_controls(ui, bb, true);
            });
        });
    }

    /// The "Cuts / Layers" section: the scrollable layer list, then the selected layer's settings.
    /// panel_height is the side panel's height, used to bound the list (see layers_ui.rs).
    fn layers_panel(&mut self, ui: &mut egui::Ui, panel_height: f32) {
        ui.heading(i18n::t("layers.heading"));
        if self.project.layers.is_empty() {
            ui.weak(i18n::t("layers.empty_hint"));
        }
        let before_list = self.project.layers.clone();
        if self.layer_list(ui, panel_height) {
            self.record_layer_edit(before_list);
        }
        self.sync_cur_layer();
        let Some(id) = self.cur_layer else {
            self.layer_edit_coalesce = None;
            return;
        };
        ui.separator();
        let has_sel = !self.sel.is_empty();
        let ids: Vec<u64> = self.project.objects.iter().filter(|o| o.layer == id).map(|o| o.id).collect();
        let mut before_layers = self.project.layers.clone();
        let mut tracker = LayerEditTracker::new(self.layer_edit_coalesce.filter(|(lid, _, _)| *lid == id).map(|(_, field, g)| (field, g)));
        let l = self.project.layer_mut(id).unwrap();
        let name_resp = ui
            .horizontal(|ui| {
                ui.label(i18n::t("layer.name"));
                ui.text_edit_singleline(&mut l.name)
            })
            .inner;
        tracker.track("name", name_resp);
        let mut apply_preset: Option<Preset> = None;
        ui.horizontal(|ui| {
            apply_preset = self.presets.apply_combo(ui, l.mode);
            if ui.button(i18n::t("layer.save_preset")).on_hover_text(i18n::t("layer.save_preset_tip")).clicked() {
                self.presets.begin_save(Preset::from_layer(String::new(), l));
            }
        });
        if let Some(p) = apply_preset {
            // Through checkpoint() so Ctrl+Z restores the previous settings.
            self.checkpoint();
            if let Some(l) = self.project.layer_mut(id) {
                p.apply_to(l);
            }
            self.info(i18n::tf("msg.preset_applied", &[("name", &p.name)]));
            before_layers = self.project.layers.clone();
        }
        let l = self.project.layer_mut(id).unwrap();
        egui::Grid::new("layer_settings").num_columns(2).show(ui, |ui| {
            ui.label(i18n::t("layer.speed"));
            tracker.track_drag("speed", ui, &mut l.speed, 1.0..=MAX_RATE, |dv| dv.speed(10.0).suffix(" mm/min"));
            ui.end_row();
            ui.label(i18n::t("layer.max_power"));
            tracker.track_slider("power", ui, &mut l.power, 0.0..=100.0, |s| s.suffix(" %"));
            ui.end_row();
            ui.label(i18n::t("layer.passes"));
            tracker.track_drag("passes", ui, &mut l.passes, 1..=50, |dv| dv);
            ui.end_row();
        });
        egui::CollapsingHeader::new(i18n::t("layer.advanced"))
            .id_salt(("layer_advanced", self.layer_settings_scope, id))
            .show(ui, |ui| Self::advanced_layer_settings(ui, l, &mut tracker));
        if layer_selection_controls(ui, has_sel) {
            self.sel = ids.into_iter().collect();
        }
        self.finish_layer_edits(id, before_layers, tracker);
    }

    fn advanced_layer_settings(ui: &mut egui::Ui, l: &mut Layer, tracker: &mut LayerEditTracker) {
        egui::Grid::new("layer_advanced_settings").num_columns(2).show(ui, |ui| {
            if l.mode == LayerMode::Image && l.dither == Dither::Grayscale {
                ui.label(i18n::t("layer.min_power"));
                tracker.track_slider("min_power", ui, &mut l.min_power, 0.0..=100.0, |s| s.suffix(" %"));
                ui.end_row();
            }
            ui.label(i18n::t("layer.air_assist"));
            tracker.discrete(ui.checkbox(&mut l.air_assist, "M8").changed());
            ui.end_row();
            let cut = l.mode == LayerMode::Line;
            if l.mode.is_path() {
                if cut {
                    ui.label(i18n::t("layer.kerf"));
                    tracker
                        .track_drag("kerf_offset", ui, &mut l.kerf_offset, -5.0..=5.0, |dv| dv.speed(0.005).max_decimals(3).suffix(" mm"))
                        .on_hover_text(
                            i18n::t("layer.kerf_tip"),
                        );
                    ui.end_row();
                }
                ui.label(i18n::t("layer.weld"));
                tracker.discrete(
                    ui.checkbox(&mut l.weld, i18n::t("layer.weld_before"))
                        .on_hover_text(
                            i18n::t("layer.weld_tip"),
                        )
                        .changed(),
                );
                ui.end_row();
                if cut {
                    ui.label(i18n::t("layer.tabs"));
                    ui.horizontal(|ui| {
                        tracker.track_drag("tab_count", ui, &mut l.tab_count, 0..=20, |dv| dv).on_hover_text(
                            i18n::t("layer.tabs_tip"),
                        );
                        ui.add_enabled_ui(l.tab_count > 0, |ui| {
                            ui.label(i18n::t("layer.tab_width"));
                            tracker.track_drag("tab_width", ui, &mut l.tab_width, 0.1..=20.0, |dv| dv.speed(0.05).max_decimals(2).suffix(" mm"));
                        });
                    });
                    ui.end_row();
                    if l.tab_count > 0 && l.passes > 1 {
                        ui.label("");
                        tracker.discrete(
                            ui.checkbox(&mut l.tabs_on_last_passes_only, i18n::t("layer.tabs_last"))
                                .on_hover_text(i18n::t("layer.tabs_last_tip"))
                                .changed(),
                        );
                        ui.end_row();
                    }
                }
                ui.label(i18n::t("layer.seam"));
                egui::ComboBox::from_id_salt(("seam", l.id))
                    .selected_text(i18n::core(l.seam.label()))
                    .show_ui(ui, |ui| {
                        for m in Seam::ALL {
                            tracker.discrete(ui.selectable_value(&mut l.seam, m, i18n::core(m.label())).changed());
                        }
                    })
                    .response
                    .on_hover_text(
                        i18n::t("layer.seam_tip"),
                    );
                ui.end_row();
                if cut {
                    ui.label(i18n::t("layer.lead_in"));
                    ui.horizontal(|ui| {
                        tracker.track_drag("lead_in", ui, &mut l.lead_in, 0.0..=20.0, |dv| dv.speed(0.05).max_decimals(2).suffix(" mm")).on_hover_text(
                            i18n::t("layer.lead_in_tip"),
                        );
                        ui.add_enabled_ui(l.lead_in > 0.0, |ui| {
                            egui::ComboBox::from_id_salt(("lead_kind", l.id)).width(70.0).selected_text(i18n::core(l.lead_in_kind.label())).show_ui(ui, |ui| {
                                for k in LeadKind::ALL {
                                    tracker.discrete(ui.selectable_value(&mut l.lead_in_kind, k, i18n::core(k.label())).changed());
                                }
                            });
                        });
                    });
                    ui.end_row();
                    ui.label(i18n::t("layer.overcut"));
                    tracker
                        .track_drag("overcut", ui, &mut l.overcut, 0.0..=10.0, |dv| dv.speed(0.05).max_decimals(2).suffix(" mm"))
                        .on_hover_text(i18n::t("layer.overcut_tip"));
                    ui.end_row();
                }
            }
            if !l.mode.is_path() {
                ui.label(i18n::t("layer.interval"));
                ui.horizontal(|ui| {
                    tracker.track_drag("interval", ui, &mut l.interval, 0.02..=2.0, |dv| dv.speed(0.005).max_decimals(3).suffix(" mm"));
                    ui.weak(format!("{:.0} DPI", 25.4 / l.interval.max(1e-3)));
                });
                ui.end_row();
                ui.label(i18n::t("layer.overscan"));
                tracker.track_drag("overscan", ui, &mut l.overscan, 0.0..=20.0, |dv| dv.speed(0.1).suffix(" mm"));
                ui.end_row();
                ui.label(i18n::t("layer.bidirectional"));
                tracker.discrete(ui.checkbox(&mut l.bidirectional, "").changed());
                ui.end_row();
            }
            if l.mode == LayerMode::Fill {
                ui.label(i18n::t("layer.scan_angle"));
                ui.horizontal(|ui| {
                    tracker
                        .track_drag("scan_angle", ui, &mut l.scan_angle, -180.0..=180.0, |dv| dv.speed(1.0).max_decimals(1).suffix("°"))
                        .on_hover_text(i18n::t("layer.scan_angle_tip"));
                    for a in [0.0, 45.0, 90.0] {
                        if ui.selectable_label(l.scan_angle == a, format!("{a:.0}°")).clicked() && l.scan_angle != a {
                            l.scan_angle = a;
                            tracker.discrete(true);
                        }
                    }
                });
                ui.end_row();
                ui.label(i18n::t("layer.crosshatch"));
                tracker.discrete(
                    ui.checkbox(&mut l.crosshatch, i18n::t("layer.crosshatch_pass"))
                        .on_hover_text(i18n::t("layer.crosshatch_tip"))
                        .changed(),
                );
                ui.end_row();
                ui.label(i18n::t("layer.fill_shapes"));
                tracker.discrete(
                    ui.checkbox(&mut l.fill_individually, i18n::t("layer.individually"))
                        .on_hover_text(i18n::t("layer.individually_tip"))
                        .changed(),
                );
                ui.end_row();
            }
            if l.mode == LayerMode::Image {
                ui.label(i18n::t("layer.dither"));
                egui::ComboBox::from_id_salt("dither").selected_text(i18n::core(l.dither.label())).show_ui(ui, |ui| {
                    for d in Dither::ALL {
                        tracker.discrete(ui.selectable_value(&mut l.dither, d, i18n::core(d.label())).changed());
                    }
                });
                ui.end_row();
                if l.dither == Dither::Threshold {
                    ui.label(i18n::t("layer.threshold"));
                    tracker.track_slider("threshold", ui, &mut l.threshold, 0..=255, |s| s);
                    ui.end_row();
                }
                ui.label(i18n::t("layer.invert"));
                tracker.discrete(ui.checkbox(&mut l.invert, "").changed());
                ui.end_row();
            }
        });
    }

    fn stream_progress(&mut self, ui: &mut egui::Ui, progress: egui::ProgressBar, hud: StreamTelemetry, started: Instant, elapsed: f64) {
        let open = self.stream_hud.is_open(started, elapsed);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let row_size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(row_size, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (icon, label) = if open {
                    (Icon::ChevronUp, i18n::t("laser.telemetry.collapse"))
                } else {
                    (Icon::ChevronDown, i18n::t("laser.telemetry.expand"))
                };
                let mut toggle = IconButton::icon(icon, &label).selected(open);
                let tip = if !open && let Some(fill) = hud.planner.as_ref().filter(|fill| fill.starved) {
                    let color = if fill.used == 0 { ui.visuals().error_fg_color } else { ui.visuals().warn_fg_color };
                    toggle = toggle.solid(ui.visuals().widgets.inactive.weak_bg_fill, color);
                    format!("{}\n{}", label, i18n::t("laser.telemetry.planner_low"))
                } else {
                    label
                };
                if ui.add(toggle).on_hover_text(tip).clicked() {
                    self.stream_hud.toggle(started, elapsed);
                }
                ui.add(progress);
            });
            if self.stream_hud.is_open(started, elapsed) {
                Self::stream_hud_rows(ui, hud);
                if !self.stream_hud.pinned {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(STREAM_HUD_AUTO_SECS - elapsed));
                }
            }
        });
    }

    fn stream_hud_rows(ui: &mut egui::Ui, hud: StreamTelemetry) {
        egui::Grid::new("stream_hud").num_columns(2).show(ui, |ui| {
            ui.label(i18n::t("laser.telemetry.feed"));
            ui.label(hud.feed.map_or_else(|| "—".into(), |f| i18n::tf("laser.telemetry.feed_value", &[("value", &format!("{f:.0}"))])));
            ui.end_row();
            ui.label(i18n::t("laser.telemetry.planner"));
            if let Some(fill) = hud.planner {
                let color = match (fill.starved, fill.used) {
                    (true, 0) => ui.visuals().error_fg_color,
                    (true, _) => ui.visuals().warn_fg_color,
                    _ => ui.visuals().selection.bg_fill,
                };
                let tip = i18n::t(if fill.starved { "laser.telemetry.planner_low" } else { "laser.telemetry.planner_tip" });
                ui.horizontal(|ui| {
                    let fill_text = RichText::new(format!("{}/{}", fill.used, fill.capacity)).monospace();
                    ui.label(if fill.starved { fill_text.color(color).strong() } else { fill_text }).on_hover_text(&tip);
                    ui.add(egui::ProgressBar::new(fill.used as f32 / fill.capacity as f32).desired_width(60.0).desired_height(8.0).corner_radius(0).fill(color))
                        .on_hover_text(&tip);
                });
            } else {
                ui.label("—").on_hover_text(i18n::t("laser.telemetry.planner_unavailable"));
            }
            ui.end_row();
            ui.label(i18n::t("laser.telemetry.eta"));
            ui.label(hud.eta.map_or_else(|| "—".into(), gcode::fmt_duration)).on_hover_text(i18n::t("laser.telemetry.eta_tip"));
            ui.end_row();
        });
    }

    fn machine_status_summary(&self, visuals: &egui::Visuals) -> (String, Color32) {
        match (self.machine.conn(), self.machine.status()) {
            (Conn::Disconnected, _) => (i18n::t("laser.state.disconnected"), visuals.weak_text_color()),
            (Conn::Connecting, _) => (i18n::t("laser.state.connecting"), uiutil::tone(visuals, Tone::Warning)),
            (Conn::Rehandshaking, _) => (i18n::t("laser.state.rehandshaking"), uiutil::tone(visuals, Tone::Warning)),
            (Conn::Connected, None) => (i18n::t("laser.state.connected"), uiutil::tone(visuals, Tone::Success)),
            (Conn::Connected, Some(s)) => {
                let c = if s.state.starts_with("Alarm") {
                    uiutil::tone(visuals, Tone::Error)
                } else if s.state.starts_with("Run") || s.state.starts_with("Jog") {
                    uiutil::tone(visuals, Tone::Info)
                } else if s.state.starts_with("Hold") {
                    uiutil::tone(visuals, Tone::Warning)
                } else {
                    uiutil::tone(visuals, Tone::Success)
                };
                (s.state.clone(), c)
            }
        }
    }

    fn laser_tab(&mut self, ui: &mut egui::Ui) {
        self.poll_search();
        ui.horizontal(|ui| {
            let label = self.port_label(&self.settings.port);
            egui::ComboBox::from_id_salt("port").width(230.0).selected_text(label).show_ui(ui, |ui| {
                for p in self.ports.clone() {
                    let l = self.port_label(&p);
                    ui.selectable_value(&mut self.settings.port, p, l);
                }
            });
            let serial = self.settings.port != device::SIMULATOR && discover::parse_telnet_url(&self.settings.port).is_none();
            if serial {
                let detected = self.machine.detected_baud();
                ui.add_enabled_ui(self.machine.is_disconnected(), |ui| {
                    baud_combo(ui, "conn_baud", &mut self.settings.baud, detected)
                        .on_hover_text(i18n::t("laser.baud_tip"));
                });
            }
            let scanning = self.port_scan.is_scanning();
            if ui.add_enabled(!scanning, IconButton::icon(Icon::RotateCw, i18n::t("laser.rescan_ports"))).on_hover_text(i18n::t("laser.rescan_ports")).clicked() {
                self.port_scan.start(ui.ctx());
            }
            if scanning {
                ui.spinner().on_hover_text(i18n::t("laser.scanning_ports"));
            }
            match self.machine.conn() {
                Conn::Disconnected => {
                    if ui.add_enabled(!self.settings.port.is_empty(), egui::Button::new(i18n::t("laser.connect"))).clicked() {
                        self.save_settings();
                        let _ = self.dev.send(DevCmd::Connect { port: self.settings.port.clone(), baud: self.settings.baud });
                    }
                }
                _ => {
                    if ui.button(i18n::t("laser.disconnect")).clicked() {
                        self.cancel_frame_preflight();
                        let _ = self.dev.send(DevCmd::Disconnect);
                    }
                }
            }
        });
        ui.horizontal(|ui| {
            if self.search.is_some() {
                ui.spinner();
                let (c, t) = self.search_progress;
                let cs = c.to_string();
                let ts = t.to_string();
                ui.label(i18n::tf("laser.searching_wifi", &[("current", &cs), ("total", &ts)]));
            } else if ui.add(IconButton::new(Icon::Wifi, i18n::t("laser.search_wifi"))).on_hover_text(i18n::t("laser.search_wifi_tip")).clicked() {
                self.start_search(ui.ctx().clone());
            }
            let r = ui.add(egui::TextEdit::singleline(&mut self.manual_host).hint_text(i18n::t("laser.ip_hint")).desired_width(120.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button(i18n::t("laser.add")).clicked() || enter) && !self.manual_host.trim().is_empty() {
                let h = std::mem::take(&mut self.manual_host);
                let h = h.trim().trim_start_matches("telnet://").trim_start_matches("http://").trim_end_matches('/');
                let url = if h.contains(':') { format!("telnet://{h}") } else { discover::telnet_url(h, discover::TELNET_PORT) };
                self.remember_host(url.clone(), format!("WiFi {h}"));
                self.settings.port = url;
            }
        });
        if self.over_wifi() {
            ui.checkbox(&mut self.settings.sd_upload, i18n::t("laser.sd_upload"))
                .on_hover_text(i18n::t("laser.sd_upload_tip"));
        }
        let (state, color) = self.machine_status_summary(ui.visuals());
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("● {state}")).color(color).strong());
            if let Some(s) = self.machine.status() {
                let w = s.wpos();
                ui.monospace(format!("X {:8.2}  Y {:8.2}", w.x, w.y));
            }
        });
        ui.separator();
        let ok = self.connected();
        let busy = self.busy();
        let generating = self.job_gen.is_some();
        let can_start = self.machine.can_start_job();
        ui.horizontal(|ui| {
            if ui.add_enabled(ok && !busy, IconButton::new(Icon::Home, i18n::t("laser.home"))).clicked() {
                self.send("$H");
            }
            if ui.add_enabled(ok && !busy, IconButton::new(Icon::Unlock, i18n::t("laser.unlock"))).clicked() {
                self.send("$X");
            }
            if ui.add_enabled(can_start && !generating, IconButton::new(Icon::Frame, i18n::t("laser.frame"))).on_hover_text(i18n::t("laser.frame_tip")).clicked() {
                self.prepare_motion(MotionAction::Frame);
            }
        });
        ui.horizontal(|ui| {
            let start = IconButton::new(Icon::Play, i18n::t("laser.start")).solid(uiutil::GO_FILL, Color32::WHITE);
            let r = ui.add_enabled(can_start && !generating, start);
            let r = if generating { r.on_disabled_hover_text(i18n::t("laser.generating")) } else { r };
            if r.clicked() {
                self.prepare_motion(MotionAction::Start);
            }
            let held = self.machine.is_held();
            if held {
                if ui.add_enabled(ok, IconButton::new(Icon::Play, i18n::t("laser.resume"))).clicked() {
                    let _ = self.dev.send(DevCmd::Realtime(b'~'));
                }
            } else if ui.add_enabled(ok, IconButton::new(Icon::Pause, i18n::t("laser.pause"))).clicked() {
                let _ = self.dev.send(DevCmd::Realtime(b'!'));
            }
            let stop = IconButton::new(Icon::Stop, i18n::t("laser.stop")).solid(uiutil::STOP_FILL, Color32::WHITE);
            if ui.add_enabled(ok, stop).clicked() {
                self.cancel_frame_preflight();
                let _ = self.dev.send(DevCmd::Stop);
            }
        });
        if self.resume.available() && !busy && ui.button(i18n::t("laser.resume_job")).on_hover_text(i18n::t("laser.resume_job_tip")).clicked() {
            self.resume.open();
        }
        ui.horizontal(|ui| {
            ui.label(i18n::t("laser.start_from"));
            egui::ComboBox::from_id_salt("startfrom")
                .selected_text(match self.settings.start_from {
                    StartFrom::Absolute => i18n::t("laser.start_from.absolute"),
                    StartFrom::CurrentPosition => i18n::t("laser.start_from.current"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.settings.start_from, StartFrom::Absolute, i18n::t("laser.start_from.absolute"));
                    ui.selectable_value(&mut self.settings.start_from, StartFrom::CurrentPosition, i18n::t("laser.start_from.current"));
                });
            ui.label(i18n::t("laser.frame_label"));
            egui::ComboBox::from_id_salt("frameshape")
                .selected_text(match self.settings.frame_shape {
                    FrameShape::Box => i18n::t("laser.frame_shape.box"),
                    FrameShape::Hull => i18n::t("laser.frame_shape.hull"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.settings.frame_shape, FrameShape::Box, i18n::t("laser.frame_shape.box"))
                        .on_hover_text(i18n::t("laser.frame_shape.box_tip"));
                    ui.selectable_value(&mut self.settings.frame_shape, FrameShape::Hull, i18n::t("laser.frame_shape.hull"))
                        .on_hover_text(i18n::t("laser.frame_shape.hull_tip"));
                });
        });
        if self.settings.start_from == StartFrom::CurrentPosition {
            self.anchor_picker(ui);
        }
        if let Some((sent, total)) = self.machine.upload() {
            ui.add(egui::ProgressBar::new(sent as f32 / total.max(1) as f32).text(i18n::tf("laser.uploading", &[("sent", &(sent / 1024).to_string()), ("total", &(total / 1024).to_string())])));
        } else if let Some(j) = self.machine.job() {
            let f = j.fraction();
            let el = j.elapsed_secs();
            let text = if j.estimate > 0.0 {
                format!("{} {:.0}% — {} / ~{}", i18n::core(&j.name), f * 100.0, gcode::fmt_duration(el), gcode::fmt_duration(j.estimate))
            } else {
                format!("{} {:.0}%", i18n::core(&j.name), f * 100.0)
            };
            let progress = egui::ProgressBar::new(f).text(text);
            if let Some(hud) = self.machine.stream_telemetry() {
                self.stream_progress(ui, progress, hud, j.started, el);
            } else {
                ui.add(progress);
            }
        }
        if self.machine.can_setup_usb_wifi() {
            egui::CollapsingHeader::new(i18n::t("laser.wifi_setup")).id_salt("wifi_setup").show(ui, |ui| {
                ui.weak(i18n::t("laser.wifi_setup_hint"));
                egui::Grid::new("wifi").num_columns(2).show(ui, |ui| {
                    ui.label(i18n::t("laser.wifi_ssid"));
                    ui.text_edit_singleline(&mut self.wifi_ssid);
                    ui.end_row();
                    ui.label(i18n::t("laser.wifi_password"));
                    ui.add(egui::TextEdit::singleline(&mut self.wifi_pass).password(true));
                    ui.end_row();
                    ui.label(i18n::t("laser.wifi_hostname"));
                    ui.text_edit_singleline(&mut self.wifi_hostname);
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    let ok = !self.wifi_ssid.trim().is_empty() && !self.wifi_hostname.trim().is_empty();
                    if ui.add_enabled(ok, egui::Button::new(i18n::t("laser.wifi_apply"))).clicked() {
                        self.send(&format!("$Sta/SSID={}", self.wifi_ssid.trim()));
                        self.send(&format!("$Sta/Password={}", self.wifi_pass));
                        self.send(&format!("$Hostname={}", self.wifi_hostname.trim()));
                        self.send("$WiFi/Mode=STA>AP");
                        self.send("$Bye");
                        self.wifi_pass.clear();
                        self.info(i18n::t("msg.wifi_sent"));
                    }
                    if ui.button(i18n::t("laser.wifi_status")).clicked() {
                        self.send("[ESP420]");
                        self.tab = Tab::Console;
                    }
                });
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(self.job_gen.is_none(), egui::Button::new(i18n::t("menu.file.save_gcode"))).clicked() {
                self.save_gcode();
            }
            if ui.button(i18n::t("menu.file.machine_settings")).clicked() {
                self.show_settings = true;
            }
        });
        if self.show_preview
            && let Some(p) = self.displayed_preview()
        {
            let mut stats = i18n::tf(
                "laser.preview_stats",
                &[
                    ("time", &gcode::fmt_duration(p.stats.seconds)),
                    ("burn", &format!("{:.0}", p.stats.cut_mm)),
                    ("travel", &format!("{:.0}", p.stats.rapid_mm)),
                    ("lines", &p.stats.lines.to_string()),
                ],
            );
            if self.preview_task.is_some() {
                stats.push_str(&i18n::t("laser.preview_updating"));
            }
            ui.label(stats);
        }
    }

    fn move_tab(&mut self, ui: &mut egui::Ui) {
        let ok = self.connected() && !self.busy();
        ui.horizontal(|ui| {
            ui.label(i18n::t("move.step"));
            for s in [0.1, 1.0, 10.0, 50.0] {
                ui.selectable_value(&mut self.settings.jog_step, s, format!("{s}"));
            }
            ui.add(egui::DragValue::new(&mut self.settings.jog_step).speed(0.1).range(0.01..=400.0).suffix(" mm"));
        });
        ui.horizontal(|ui| {
            ui.label(i18n::t("move.speed"));
            ui.add(egui::DragValue::new(&mut self.settings.jog_feed).speed(10.0).range(10.0..=MAX_RATE).suffix(" mm/min"));
        });
        let step = self.settings.jog_step;
        let feed = self.settings.jog_feed;
        // arrows are as seen on screen / on the bed (↑ = towards the back); the controller gets
        // the machine-space move for the configured origin corner
        let mut jog: Option<(f64, f64)> = None;
        let mo = self.settings.machine_origin;
        ui.add_enabled_ui(ok, |ui| {
            egui::Grid::new("jog").show(ui, |ui| {
                let b = |ui: &mut egui::Ui, angle: i16| {
                    let name = match angle {
                        0 => "move.jog_right",
                        45 => "move.jog_up_right",
                        90 => "move.jog_up",
                        135 => "move.jog_up_left",
                        180 => "move.jog_left",
                        225 => "move.jog_down_left",
                        270 => "move.jog_down",
                        _ => "move.jog_down_right",
                    };
                    ui.add_sized([44.0, 36.0], IconButton::icon(Icon::Arrow(angle), i18n::t(name))).clicked()
                };
                if b(ui, 135) { jog = Some(mo.jog_vector(-step, step)); }
                if b(ui, 90) { jog = Some(mo.jog_vector(0.0, step)); }
                if b(ui, 45) { jog = Some(mo.jog_vector(step, step)); }
                ui.end_row();
                if b(ui, 180) { jog = Some(mo.jog_vector(-step, 0.0)); }
                if ui.add_sized([44.0, 36.0], IconButton::icon(Icon::Home, i18n::t("move.go_origin_tip"))).on_hover_text(i18n::t("move.go_origin_tip")).clicked() {
                    self.send("G0 X0 Y0");
                }
                if b(ui, 0) { jog = Some(mo.jog_vector(step, 0.0)); }
                ui.end_row();
                if b(ui, 225) { jog = Some(mo.jog_vector(-step, -step)); }
                if b(ui, 270) { jog = Some(mo.jog_vector(0.0, -step)); }
                if b(ui, 315) { jog = Some(mo.jog_vector(step, -step)); }
                ui.end_row();
            });
            if let Some((dx, dy)) = jog {
                self.send(&format!("$J=G91 G21 X{dx:.3} Y{dy:.3} F{feed:.0}"));
            }
            ui.horizontal(|ui| {
                if ui.button(i18n::t("move.set_origin")).on_hover_text("G10 L20 P1 X0 Y0").clicked() {
                    self.set_work_origin(true);
                }
                if ui.button(i18n::t("move.clear_origin")).on_hover_text(i18n::t("move.work_machine_tip")).clicked() {
                    self.set_work_origin(false);
                }
            });
        });
        self.pulse_ui(ui);
        if self.connected() && ui.button(i18n::t("move.cancel_jog")).clicked() {
            let _ = self.dev.send(DevCmd::Realtime(0x85));
        }
        ui.weak(i18n::t(match mo {
            MachineOrigin::BottomLeft => "move.axes_front_left",
            MachineOrigin::TopLeft => "move.axes_back_left",
            MachineOrigin::BottomRight => "move.axes_front_right",
            MachineOrigin::TopRight => "move.axes_back_right",
        }));
    }

    /// "Pulse" button with power / duration: a short stationary test fire for aligning mirrors and lens.
    fn pulse_ui(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.label(RichText::new(i18n::t("move.pulse_heading")).strong());
        ui.horizontal(|ui| {
            ui.label(i18n::t("move.power"));
            ui.add(
                egui::DragValue::new(&mut self.settings.pulse_power)
                    .speed(0.1)
                    .range(pulse::MIN_POWER..=pulse::MAX_POWER)
                    .max_decimals(1)
                    .suffix(" %"),
            )
            .on_hover_text(i18n::tf("move.power_tip", &[("min", &pulse::MIN_POWER.to_string()), ("max", &pulse::MAX_POWER.to_string()), ("smax", &self.settings.s_max.to_string())]));
            ui.label(i18n::t("move.time"));
            ui.add(egui::DragValue::new(&mut self.settings.pulse_ms).speed(1.0).range(pulse::MIN_MS..=pulse::MAX_MS).suffix(" ms"))
                .on_hover_text(format!("{} – {} ms", pulse::MIN_MS, pulse::MAX_MS));
        });
        // keep typed / stale values inside the safe bounds
        self.settings.pulse_power = pulse::clamp_power(self.settings.pulse_power);
        self.settings.pulse_ms = pulse::clamp_ms(self.settings.pulse_ms);
        let blocked = self.pulse_button_blocked_reason(ui.ctx());
        let tip = i18n::tf(
            "move.pulse_tip",
            &[("s", &pulse::power_s(self.settings.pulse_power, self.settings.s_max).to_string()), ("ms", &self.settings.pulse_ms.to_string())],
        );
        let btn = IconButton::new(Icon::Pulse, i18n::t("move.pulse"));
        let r = ui.add_enabled(blocked.is_none(), btn).on_hover_text(tip);
        let r = match &blocked {
            Some(why) => r.on_disabled_hover_text(why),
            None => r,
        };
        if r.clicked() && blocked.is_none() {
            self.fire_pulse();
        }
        ui.weak(i18n::t("move.pulse_hint"));
        if ui.button(i18n::t("align.guided")).clicked() {
            self.open_alignment();
        }
    }

    fn pulse_blocked_reason(&self) -> Option<String> {
        pulse::blocked_reason(self.connected(), self.busy(), self.machine.state_str())
            .map(i18n::core)
            .or_else(|| self.pulse_ready_at.filter(|&t| Instant::now() < t).map(|_| i18n::t("msg.pulse_busy")))
    }

    fn pulse_button_blocked_reason(&self, ctx: &egui::Context) -> Option<String> {
        if let Some(remaining) = self.pulse_ready_at.and_then(|t| t.checked_duration_since(Instant::now())) {
            ctx.request_repaint_after(remaining);
        }
        self.pulse_blocked_reason()
    }

    /// Send one alignment pulse (see `pulse::pulse_lines`), if the machine is connected and idle.
    fn fire_pulse(&mut self) -> bool {
        if let Some(why) = self.pulse_blocked_reason() {
            self.error(i18n::tf("msg.pulse_not_fired", &[("reason", &why)]));
            return false;
        }
        let (pct, ms) = (pulse::clamp_power(self.settings.pulse_power), pulse::clamp_ms(self.settings.pulse_ms));
        for l in pulse::pulse_lines(pct, ms, self.settings.s_max) {
            self.send(&l);
        }
        self.pulse_ready_at = Some(Instant::now() + std::time::Duration::from_millis((ms + pulse::COOLDOWN_MS) as u64));
        self.info(i18n::tf("msg.test_pulse", &[("power", &format!("{pct:.1}")), ("s", &pulse::power_s(pct, self.settings.s_max).to_string()), ("ms", &ms.to_string())]));
        true
    }

    fn console_tab(&mut self, ui: &mut egui::Ui, log_height: f32) {
        // Virtualised: only the visible rows are laid out (the log holds up to 2000 lines).
        // Rows are single-line (truncated, full text on hover) so they all have the same height.
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::ScrollArea::vertical().id_salt("console_scroll").max_height(log_height).stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, row_h, self.log.len(), |ui, rows| {
            for (k, s) in self.log.iter().skip(rows.start).take(rows.len()) {
                let (prefix, color) = match k {
                    LogKind::Sent => ("> ", uiutil::tone(ui.visuals(), Tone::Info)),
                    LogKind::Recv => ("", ui.visuals().text_color()),
                    LogKind::Info => ("# ", uiutil::tone(ui.visuals(), Tone::Success)),
                    LogKind::Error => ("! ", uiutil::tone(ui.visuals(), Tone::Error)),
                };
                let line = format!("{prefix}{s}");
                ui.add(egui::Label::new(RichText::new(&line).monospace().color(color)).truncate()).on_hover_text(line);
            }
        });
        let ok = self.connected();
        ui.horizontal(|ui| {
            let r = ui.add_enabled(ok, egui::TextEdit::singleline(&mut self.console_in).hint_text(i18n::t("console.hint")).desired_width(220.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.add_enabled(ok, egui::Button::new(i18n::t("console.send"))).clicked() || enter) && !self.console_in.trim().is_empty() {
                let l = std::mem::take(&mut self.console_in);
                self.send(&l);
                r.request_focus();
            }
        });
        ui.add_enabled_ui(ok, |ui| {
            ui.horizontal(|ui| {
                for c in ["$I", "$$", "$G", "$X", "$H"] {
                    if ui.small_button(c).clicked() {
                        self.send(c);
                    }
                }
                if ui.small_button(i18n::t("console.clear")).clicked() {
                    self.log.clear();
                }
            });
        });
    }

    fn palette(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for c in PALETTE {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(22.0, 18.0), Sense::click());
                ui.painter().rect_filled(r, 3.0, c32(c));
                ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color), StrokeKind::Inside);
                if resp.hovered() {
                    ui.painter().rect_stroke(r, 2.0, Stroke::new(2.0, ui.visuals().strong_text_color()), StrokeKind::Outside);
                }
                if resp.on_hover_text(i18n::t("status.assign_color_tip")).clicked() {
                    self.assign_color(c);
                }
            }
            ui.separator();
            if let Some(p) = self.cursor_world {
                ui.monospace(format!("{:7.2}, {:7.2} mm", p.x, p.y));
            }
            ui.separator();
            let obj_s = self.project.objects.len().to_string();
            let sel_s = self.sel.len().to_string();
            ui.label(i18n::tf("status.objects_selected", &[("objects", &obj_s), ("selected", &sel_s)]));
            if let Some(p) = self.project.linked_file.clone() {
                ui.separator();
                let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                icons::show(ui, Icon::Link);
                ui.label(name).on_hover_text(i18n::tf("status.reloads", &[("path", &p.display().to_string())]));
                if ui.small_button(i18n::t("status.unlink")).clicked() {
                    self.unlink();
                }
            }
            if let Some((m, err, t)) = &self.message
                && t.elapsed().as_secs() < 8
            {
                ui.separator();
                ui.label(RichText::new(m).color(if *err { uiutil::tone(ui.visuals(), Tone::Error) } else { ui.visuals().text_color() })).on_hover_text(m);
            }
            if self.remote_open.is_some() {
                ui.separator();
                ui.label(i18n::t("status.remote_open_downloading"));
            }
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        self.playback_timeline(ui.ctx(), rect);
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let ctx = ui.ctx().clone();
        let (bw, bh) = (self.settings.bed_width, self.settings.bed_height);
        if !self.fitted && rect.width() > 10.0 {
            self.zoom = ((rect.width() - 40.0) / bw as f32).min((rect.height() - 40.0) / bh as f32).max(0.05);
            self.origin = Pos2::new(rect.center().x - bw as f32 * self.zoom / 2.0, rect.center().y + bh as f32 * self.zoom / 2.0);
            self.fitted = true;
        }

        // ---- input: zoom & pan
        let hover = resp.hover_pos();
        self.cursor_world = hover.map(|h| self.to_world(h));
        if let Some(h) = hover {
            let (scroll, zd) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = (scroll * 0.0025).exp() * zd;
            if (factor - 1.0).abs() > 1e-4 {
                let nz = (self.zoom * factor).clamp(0.05, 200.0);
                let f = nz / self.zoom;
                self.origin = h + (self.origin - h) * f;
                self.zoom = nz;
            }
        }
        if resp.dragged_by(egui::PointerButton::Middle) || resp.dragged_by(egui::PointerButton::Secondary) {
            self.origin += resp.drag_delta();
        }

        let modifiers = ui.input(|i| i.modifiers);
        let shift = modifiers.shift;
        if resp.secondary_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
            && let Some(id) = self.hit(self.to_world(pos))
            && !self.sel.contains(&id)
        {
            if !shift {
                self.sel.clear();
            }
            self.sel.insert(id);
        }
        resp.context_menu(|ui| {
            let disabled_reason = if self.sel.is_empty() {
                Some("canvas.select_to_frame")
            } else if self.job_gen.is_some() {
                Some("canvas.generating")
            } else if !self.machine.can_start_job() {
                Some("canvas.wait_idle")
            } else {
                None
            };
            let button = ui.add_enabled(disabled_reason.is_none(), egui::Button::new(i18n::t("canvas.frame_selected")));
            let button = if let Some(reason) = disabled_reason { button.on_disabled_hover_text(i18n::t(reason)) } else { button };
            if button.clicked() {
                ui.close();
                self.frame_selection();
            }
        });

        // ---- input: primary tool
        let press = ui.input(|i| i.pointer.press_origin());
        let snap = self.snap_grid(modifiers.ctrl, modifiers.alt);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            self.drag_checkpointed = false;
            let s = press.unwrap_or_default();
            let w = self.to_world(s);
            self.drag = match self.tool {
                Tool::Rect | Tool::Ellipse => Drag::Create { start: w },
                Tool::Select => {
                    if let Some(handle) = self.handle_at(s) {
                        self.handle_drag(handle, w)
                    } else if let Some(id) = self.hit(w) {
                        if !self.sel.contains(&id) {
                            if !shift {
                                self.sel.clear();
                            }
                            self.sel.insert(id);
                        }
                        Drag::Move { start: w, start_bb: self.sel_bbox(), orig: self.sel_transforms(), targets: self.snap_targets() }
                    } else {
                        Drag::Rubber { start: s }
                    }
                }
            };
        }
        let cur = resp.interact_pointer_pos().or(hover);
        if resp.dragged_by(egui::PointerButton::Primary)
            && let Some(c) = cur
        {
            let w = self.to_world(c);
            self.drag_to(w, snap, modifiers);
        }
        if resp.drag_stopped_by(egui::PointerButton::Primary) {
            let end = cur.unwrap_or_default();
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Rubber { start } => {
                    let r = Rect::from_two_pos(start, end);
                    let wb = BBox::of_points(&[self.to_world(r.min), self.to_world(r.max)]);
                    if !shift {
                        self.sel.clear();
                    }
                    for o in &self.project.objects {
                        if self.project.layer(o.layer).is_some_and(|l| l.visible) && wb.contains_box(&o.bbox()) {
                            self.sel.insert(o.id);
                        }
                    }
                }
                Drag::Create { start } => {
                    let (start, e) = create_corners(start, self.to_world(end), snap, shift);
                    self.create_shape(start, e, self.tool == Tool::Ellipse);
                }
                _ => {}
            }
        }
        if resp.clicked_by(egui::PointerButton::Primary) && self.tool == Tool::Select
            && let Some(c) = resp.interact_pointer_pos()
            && !matches!(self.handle_at(c), Some(handles_ui::Handle::Rotate))
        {
            match self.hit(self.to_world(c)) {
                Some(id) => {
                    if shift {
                        if !self.sel.remove(&id) {
                            self.sel.insert(id);
                        }
                    } else {
                        self.sel = [id].into_iter().collect();
                    }
                    if let Some(o) = self.project.objects.iter().find(|o| o.id == id) {
                        self.cur_layer = Some(o.layer);
                    }
                }
                None => {
                    if !shift {
                        self.sel.clear();
                    }
                }
            }
        }

        // ---- drawing
        self.prune_canvas_textures();
        self.geom.refresh(&self.project, self.rev);
        // World-space viewport (with a margin for stroke widths) so off-screen objects are skipped.
        let view = {
            let mut v = BBox::of_points(&[self.to_world(rect.min), self.to_world(rect.max)]);
            let m = 8.0 / self.zoom as f64;
            v.min = P::new(v.min.x - m, v.min.y - m);
            v.max = P::new(v.max.x + m, v.max.y + m);
            v
        };
        let dark = ui.visuals().dark_mode;
        let accent = if dark { ICE } else { BLUE };
        painter.rect_filled(rect, 0.0, if dark { MIDNIGHT } else { COOL });
        let bed = Rect::from_two_pos(self.to_screen(P::new(0.0, 0.0)), self.to_screen(P::new(bw, bh)));
        painter.rect_filled(bed, 0.0, if dark { SLATE } else { PAPER });
        let minor = if dark { Color32::from_rgb(32, 46, 69) } else { Color32::from_rgb(225, 233, 242) };
        let major = if dark { Color32::from_rgb(53, 71, 97) } else { Color32::from_rgb(194, 207, 222) };
        let grid = if self.zoom * 10.0 >= 6.0 { 10.0 } else { 50.0 };
        // Grid and rulers count from the machine origin corner (machine coordinates, mapped
        // to bed space for drawing), so they read like the controller's X/Y.
        let mo = self.settings.machine_origin;
        let (flip_x, flip_y) = mo.flips();
        let on_bed = |p: P| self.to_screen(self.settings.to_bed(p));
        let mut g = 0.0;
        while g <= bw + 1e-9 {
            let c = if (g as i64) % 50 == 0 { major } else { minor };
            painter.line_segment([on_bed(P::new(g, 0.0)), on_bed(P::new(g, bh))], Stroke::new(1.0, c));
            g += grid;
        }
        let mut g = 0.0;
        while g <= bh + 1e-9 {
            let c = if (g as i64) % 50 == 0 { major } else { minor };
            painter.line_segment([on_bed(P::new(0.0, g)), on_bed(P::new(bw, g))], Stroke::new(1.0, c));
            g += grid;
        }
        let label_c = ui.visuals().weak_text_color();
        // X ruler runs along the origin's bottom/top edge, Y ruler along its left/right edge
        let (x_dy, x_align) = if flip_y { (-3.0, Align2::CENTER_BOTTOM) } else { (3.0, Align2::CENTER_TOP) };
        let (y_dx, y_align) = if flip_x { (4.0, Align2::LEFT_CENTER) } else { (-4.0, Align2::RIGHT_CENTER) };
        let mut g = 0.0;
        while g <= bw + 1e-9 {
            painter.text(on_bed(P::new(g, 0.0)) + Vec2::new(0.0, x_dy), x_align, format!("{g:.0}"), FontId::proportional(11.0), label_c);
            g += 50.0;
        }
        let mut g = 50.0;
        while g <= bh + 1e-9 {
            painter.text(on_bed(P::new(0.0, g)) + Vec2::new(y_dx, 0.0), y_align, format!("{g:.0}"), FontId::proportional(11.0), label_c);
            g += 50.0;
        }
        painter.rect_stroke(bed, 0.0, Stroke::new(1.0, major), StrokeKind::Middle);
        // machine origin marker: (0, 0) with the X / Y axes pointing into the bed
        {
            let o = on_bed(P::new(0.0, 0.0));
            let len = 26.0;
            let (xd, yd) = (Vec2::new(if flip_x { -len } else { len }, 0.0), Vec2::new(0.0, if flip_y { len } else { -len }));
            let (xc, yc) = (Color32::from_rgb(220, 50, 50), Color32::from_rgb(40, 160, 60));
            painter.arrow(o, xd, Stroke::new(2.0, xc));
            painter.arrow(o, yd, Stroke::new(2.0, yc));
            painter.circle_filled(o, 3.5, if dark { Color32::WHITE } else { Color32::BLACK });
            painter.text(o + xd * 1.0 + Vec2::new(if flip_x { -3.0 } else { 3.0 }, 0.0), if flip_x { Align2::RIGHT_CENTER } else { Align2::LEFT_CENTER }, "X", FontId::proportional(11.0), xc);
            painter.text(o + yd * 1.0 + Vec2::new(0.0, if flip_y { 3.0 } else { -3.0 }), if flip_y { Align2::CENTER_TOP } else { Align2::CENTER_BOTTOM }, "Y", FontId::proportional(11.0), yc);
        }

        // objects
        let sel_stroke = Stroke::new(3.5, accent.gamma_multiply(0.43));
        let objects: Vec<(u64, u32, bool)> = self.project.objects.iter().map(|o| (o.id, o.layer, matches!(o.kind, ObjKind::Image(_)))).collect();
        for (idx, (id, lid, is_img)) in objects.iter().enumerate() {
            let Some(layer) = self.project.layer(*lid) else { continue };
            if !layer.visible || !self.geom.object_bbox(idx).is_some_and(|bb| crate::viewcache::bbox_visible(&view, bb)) {
                continue;
            }
            let color = c32(layer.color);
            let fill_mode = layer.mode == LayerMode::Fill;
            let selected = self.sel.contains(id);
            if *is_img {
                let o = &self.project.objects[idx];
                let corners = o.image_corners().map(|c| self.to_screen(c));
                let ObjKind::Image(img) = &o.kind else { continue };
                let img = img.clone();
                let tex = self.texture_for(&ctx, &img);
                let mut mesh = egui::Mesh::with_texture(tex);
                let uvs = [Pos2::new(0.0, 1.0), Pos2::new(1.0, 1.0), Pos2::new(1.0, 0.0), Pos2::new(0.0, 0.0)];
                let tint = if self.show_preview { Color32::from_white_alpha(70) } else { Color32::WHITE };
                for (p, uv) in corners.iter().zip(uvs) {
                    mesh.vertices.push(egui::epaint::Vertex { pos: *p, uv, color: tint });
                }
                mesh.add_triangle(0, 1, 2);
                mesh.add_triangle(0, 2, 3);
                painter.add(Shape::mesh(mesh));
                let mut outline = corners.to_vec();
                outline.push(corners[0]);
                if selected {
                    painter.add(Shape::line(outline.clone(), sel_stroke));
                }
                painter.add(Shape::line(outline, Stroke::new(1.0, color)));
            } else {
                let o = &self.project.objects[idx];
                let ObjKind::Vector(paths) = &o.kind else { continue };
                // object space -> screen in one pass (no intermediate world-space copy)
                let screen_pts = |p: &PathData| -> Vec<Pos2> { p.pts.iter().map(|q| self.to_screen(o.transform.apply(*q))).collect() };
                if fill_mode && !self.show_preview {
                    // light hatch hint for fill layers: translucent polygon outline thicker
                    for p in paths {
                        painter.add(Shape::line(screen_pts(p), Stroke::new(2.5, color.gamma_multiply(0.25))));
                    }
                }
                for p in paths {
                    let pts = screen_pts(p);
                    if selected {
                        painter.add(Shape::line(pts.clone(), sel_stroke));
                    }
                    painter.add(Shape::line(pts, Stroke::new(1.2, color)));
                }
            }
        }

        self.draw_array_ghost(&painter);

        // preview overlay
        if self.show_preview {
            self.ensure_preview(&ctx, bed, painter.clip_rect().expand(1.0 / ctx.pixels_per_point()));
            if let Some(p) = self.displayed_preview() {
                if let Some(t) = &p.texture {
                    let from_uv = egui::emath::RectTransform::from_to(preview_raster::FULL_UV, bed);
                    painter.image(t.handle.id(), from_uv.transform_rect(t.key.raster.window.uv()), preview_raster::FULL_UV, Color32::WHITE);
                }
                let t_end = self.preview_seconds();
                let prefix = &p.segs[..p.segs.partition_point(|s| s.t_end <= t_end)];
                // Long travel moves only: per-row raster/fill hops would bury the burn preview.
                let min_len = 4.0 / self.zoom as f64 + 3.0;
                let rapid_stroke = Stroke::new(0.8, Color32::from_rgba_unmultiplied(230, 60, 60, 90));
                for s in prefix.iter().filter(|s| s.s.is_none() && s.a.dist(s.b) > min_len).take(5000) {
                    painter.line_segment([self.to_screen(s.a), self.to_screen(s.b)], rapid_stroke);
                }
                if self.live_preview.is_none() && let Some(head) = playback_ui::sample_playback_head(&p.segs, t_end) {
                    let active = &p.segs[head.seg_idx];
                    playback_ui::draw_playback_head(&painter, self.to_screen(active.a), self.to_screen(head.pos),
                        &head, self.settings.s_max, dark);
                }
            }
        }

        self.draw_selection(&painter, accent, modifiers.alt);

        // rubber band / create preview
        if let (Some(c), true) = (cur, resp.dragged_by(egui::PointerButton::Primary)) {
            match &self.drag {
                Drag::Rubber { start } => {
                    let r = Rect::from_two_pos(*start, c);
                    painter.rect_filled(r, 0.0, accent.gamma_multiply(0.12));
                    painter.rect_stroke(r, 0.0, Stroke::new(1.0, accent), StrokeKind::Middle);
                }
                Drag::Create { start } => {
                    let (start, end) = create_corners(*start, self.to_world(c), snap, shift);
                    let r = Rect::from_two_pos(self.to_screen(start), self.to_screen(end));
                    if self.tool == Tool::Ellipse {
                        painter.add(egui::epaint::EllipseShape::stroke(r.center(), r.size() / 2.0, Stroke::new(1.0, accent)));
                    } else {
                        painter.rect_stroke(r, 0.0, Stroke::new(1.0, accent), StrokeKind::Middle);
                    }
                    let (width, height) = ((end.x - start.x).abs(), (end.y - start.y).abs());
                    if width > 0.0 || height > 0.0 {
                        painter.text(
                            r.center_top() - Vec2::new(0.0, 4.0),
                            Align2::CENTER_BOTTOM,
                            format!("{width:.2} × {height:.2} mm"),
                            FontId::proportional(11.0),
                            accent,
                        );
                    }
                }
                _ => {}
            }
        }

        let placement = if (self.show_preflight || self.settings.start_from == StartFrom::CurrentPosition)
            && let design = self.geom.output_bbox(&self.project)
            && !design.is_empty()
        {
            self.job_placement(design)
        } else {
            None
        };

        // where the job will land when starting from the current position
        if self.settings.start_from == StartFrom::CurrentPosition && let Some(placement) = placement {
            // the hull is cached per project state; skip it while dragging to stay responsive
            let shape = if matches!(self.drag, Drag::None) { self.settings.frame_shape } else { FrameShape::Box };
            self.geom.ensure_outline(&self.project, shape);
            let design = placement.placed_design();
            let bounds = BoundsPreflight { design, motion: None, work_offset: placement.work_offset };
            let inside = bounds.fits(&self.bed_bbox(), &design);
            let c = if inside { Color32::from_rgb(230, 140, 0) } else { Color32::from_rgb(220, 30, 30) };
            let pts: Vec<Pos2> = self.geom.outline(shape).iter().map(|p| self.to_screen(self.job_point_on_bed(*p, placement.offset))).collect();
            painter.extend(Shape::dashed_line(&pts, Stroke::new(1.5, c), 6.0, 4.0));
        }

        // laser head
        if let Some(st) = self.machine.status() {
            let s = self.to_screen(self.settings.to_bed(st.wpos()));
            let c = Color32::from_rgb(230, 40, 40);
            painter.circle_stroke(s, 7.0, Stroke::new(2.0, c));
            painter.line_segment([s - Vec2::new(11.0, 0.0), s + Vec2::new(11.0, 0.0)], Stroke::new(1.0, c));
            painter.line_segment([s - Vec2::new(0.0, 11.0), s + Vec2::new(0.0, 11.0)], Stroke::new(1.0, c));
        }

        self.draw_preflight(ui, &painter, rect, placement);

        if matches!(self.tool, Tool::Rect | Tool::Ellipse) && resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        self.handle_feedback(&ctx, resp);
    }

    fn draw_preflight(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, rect: Rect, placement: Option<JobPlacement>) {
        let settings = &self.settings;
        let key = PreflightKey {
            doc_rev: self.doc_rev,
            bed_and_travel: [settings.bed_width, settings.bed_height, settings.travel_speed].map(f64::to_bits),
            placement,
        };
        if self.show_preflight && self.preflight.as_ref().is_none_or(|(cached, _)| *cached != key) {
            let shift = placement.map_or(P::default(), |p| {
                let (x, y) = p.origin.jog_vector(p.offset.x + p.work_offset.x, p.offset.y + p.work_offset.y);
                P::new(x, y)
            });
            self.preflight = Some((key, PreflightReport::analyze(&self.project, settings, shift)));
        }
        if let Some((_, report)) = self.preflight.as_ref().filter(|_| self.show_preflight) {
            self.paint_preflight_warnings(painter, report);
        }
        self.preflight_hud(ui, painter, rect);
    }

    fn paint_preflight_warnings(&self, painter: &egui::Painter, report: &PreflightReport) {
        let red = Color32::from_rgb(220, 45, 45);
        let amber = Color32::from_rgb(240, 150, 20);
        let clip = painter.clip_rect().expand(2.0);
        for issue in &report.out_of_bounds {
            let bounds = Rect::from_two_pos(self.to_screen(issue.bbox.min), self.to_screen(issue.bbox.max)).expand(2.0);
            if !clip.intersects(bounds) {
                continue;
            }
            painter.rect_filled(bounds.intersect(clip), 0.0, red.gamma_multiply(0.13));
            // Clip each real edge before dashing; a far-away endpoint must not generate off-screen dashes.
            for y in [bounds.min.y, bounds.max.y] {
                if (clip.min.y..=clip.max.y).contains(&y) {
                    let points = [Pos2::new(bounds.min.x.max(clip.min.x), y), Pos2::new(bounds.max.x.min(clip.max.x), y)];
                    painter.extend(Shape::dashed_line(&points, Stroke::new(1.5, red), 6.0, 4.0));
                }
            }
            for x in [bounds.min.x, bounds.max.x] {
                if (clip.min.x..=clip.max.x).contains(&x) {
                    let points = [Pos2::new(x, bounds.min.y.max(clip.min.y)), Pos2::new(x, bounds.max.y.min(clip.max.y))];
                    painter.extend(Shape::dashed_line(&points, Stroke::new(1.5, red), 6.0, 4.0));
                }
            }
        }
        for issue in &report.open_cut_paths {
            let points: Vec<_> = issue.points.iter().map(|&p| self.to_screen(p)).collect();
            let stroke = Stroke::new(2.5, amber);
            painter.circle_stroke(points[0], 4.5, stroke);
            painter.circle_stroke(points[points.len() - 1], 4.5, stroke);
            painter.add(Shape::line(points, stroke));
        }
    }

    fn preflight_hud(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, canvas: Rect) {
        let report = self.preflight.as_ref().filter(|_| self.show_preflight).map(|(_, report)| report);
        let red = Color32::from_rgb(220, 45, 45);
        let yellow = Color32::from_rgb(240, 180, 20);
        let green = Color32::from_rgb(55, 175, 85);
        let glow = report.and_then(|report| {
            if !report.out_of_bounds.is_empty() {
                Some(red)
            } else if !report.open_cut_paths.is_empty() {
                Some(yellow)
            } else {
                None
            }
        });
        let time = report.and_then(|r| r.seconds).map_or_else(|| "--".into(), |s| format!("~{}", gcode::fmt_duration(s)));
        let summary = if self.show_preflight { time.clone() } else { i18n::t("preflight.off") };
        let color = if self.show_preflight { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
        let font = egui::TextStyle::Small.resolve(ui.style());
        let galley = painter.layout_no_wrap(summary.clone(), font.clone(), color);
        let row_height = ui.spacing().interact_size.y.max(galley.size().y + 6.0);
        let anchor = canvas.right_bottom() - Vec2::splat(11.0);
        let compact = Rect::from_min_max(
            anchor - Vec2::new(galley.size().x + 37.0, row_height),
            anchor,
        );
        let id = ui.make_persistent_id("preflight_hud");
        let previous = ui.data(|data| data.get_temp::<Rect>(id)).filter(|r| r.right_bottom() == anchor);
        let hovered = ui.rect_contains_pointer(compact) || previous.is_some_and(|r| ui.rect_contains_pointer(r));
        let expanded = self.preflight_expanded || hovered;
        let hit = if expanded { compact.union(previous.unwrap_or(compact)) } else { compact };
        let header = ui.interact(hit.intersect(canvas), id, Sense::click());
        header.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), self.preflight_expanded, &summary));
        if header.clicked() {
            self.preflight_expanded = !self.preflight_expanded;
        }

        let galley = if expanded && report.is_some() {
            painter.layout_no_wrap(i18n::tf("preflight.estimate", &[("time", &time)]), font, color)
        } else {
            galley
        };
        let summary_rect = Rect::from_min_max(
            Pos2::new(compact.left().min(anchor.x - galley.size().x - 37.0), compact.top()),
            compact.max,
        );
        let bg = painter.add(Shape::Noop);
        let mut panel = summary_rect;
        let mut make_row = |id, rect| {
            let mut row = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)));
            row.set_clip_rect(painter.clip_rect());
            row
        };
        if expanded {
            let left = (canvas.left() + 8.0).min(summary_rect.left());
            let header_rect = Rect::from_min_max(Pos2::new(left, compact.top()), summary_rect.left_bottom());
            let mut row = make_row("preflight_header", header_rect);
            let toggle = row.checkbox(&mut self.show_preflight, RichText::new(i18n::t("preflight.overlay")).small());
            panel = panel.union(toggle.rect.expand2(Vec2::new(6.0, 0.0)));
            if let Some(report) = report {
                let details = Rect::from_min_max(
                    Pos2::new(left, compact.top() - row_height - 3.0),
                    Pos2::new(compact.right() - 7.0, compact.top() - 3.0),
                );
                let mut row = make_row("preflight_details", details);
                let badge = |ui: &mut egui::Ui, label: &str, count: usize, color: Color32, tooltip| {
                    let label = RichText::new(i18n::tf(label, &[("count", &count.to_string())])).small();
                    let fill = color.gamma_multiply(if ui.visuals().dark_mode { 0.3 } else { 0.2 });
                    ui.add(egui::Button::new(label).small().fill(fill).corner_radius(8))
                        .on_hover_text(i18n::t(tooltip))
                };
                if report.out_of_bounds.is_empty() && report.open_cut_paths.is_empty() {
                    row.label(RichText::new(i18n::t("preflight.ready")).small());
                }
                if !report.open_cut_paths.is_empty()
                    && badge(&mut row, "preflight.open_paths", report.open_cut_paths.len(), yellow, "preflight.select_open_paths").clicked()
                {
                    self.sel = report.open_cut_paths.iter().map(|issue| issue.object_id).collect();
                }
                if !report.out_of_bounds.is_empty()
                    && badge(&mut row, "preflight.out_of_bounds", report.out_of_bounds.len(), red, "preflight.select_out_of_bounds").clicked()
                {
                    self.sel = report.out_of_bounds.iter().map(|issue| issue.object_id).collect();
                }
                panel = panel.union(row.min_rect().expand2(Vec2::new(6.0, 3.0)));
            }
        }
        ui.data_mut(|data| data.insert_temp(id, panel));

        let visuals = ui.visuals();
        let fill = if header.contains_pointer() { visuals.widgets.hovered.weak_bg_fill } else { visuals.window_fill() };
        let border = glow.map_or(visuals.window_stroke, |color| Stroke::new(1.0, color));
        let mut background = Vec::new();
        if let Some(color) = glow {
            for (radius, opacity) in [(7.0, 0.07), (5.0, 0.12), (3.0, 0.22)] {
                background.push(Shape::rect_filled(panel.expand(radius), 12.0 + radius, color.gamma_multiply(opacity)));
            }
        }
        background.push(Shape::rect_filled(panel, 12.0, fill));
        background.push(Shape::rect_stroke(panel, 12.0, border, StrokeKind::Inside));
        painter.set(bg, Shape::Vec(background));

        if report.is_some() {
            painter.circle_filled(Pos2::new(summary_rect.left() + 9.0, compact.center().y), 3.0, glow.unwrap_or(green));
        }
        let text_pos = Pos2::new(summary_rect.left() + 17.0, compact.center().y - galley.size().y / 2.0);
        painter.galley(text_pos, galley, color);
        let arrow = Pos2::new(compact.right() - 10.0, compact.center().y);
        let dir = if expanded { 1.0 } else { -1.0 };
        painter.add(Shape::line(
            vec![arrow + Vec2::new(-3.0, -2.0 * dir), arrow + Vec2::new(0.0, dir), arrow + Vec2::new(3.0, -2.0 * dir)],
            Stroke::new(1.0, color),
        ));
    }

    fn sel_transforms(&self) -> Vec<(u64, Affine)> {
        self.project.objects.iter().filter(|o| self.sel.contains(&o.id)).map(|o| (o.id, o.transform)).collect()
    }

    fn apply_orig(&mut self, orig: &[(u64, Affine)], t: Affine) {
        let orig: HashMap<u64, &Affine> = orig.iter().map(|(id, tr)| (*id, tr)).collect();
        let updated_transform = |o: &Object| {
            orig.get(&o.id).map(|tr| t.then_after(tr)).filter(|next| *next != o.transform)
        };
        let first_edit = !self.drag_checkpointed;
        if first_edit {
            if !self.project.objects.iter().any(|o| updated_transform(o).is_some()) {
                return;
            }
            self.checkpoint();
            self.drag_checkpointed = true;
        }
        let mut changed = false;
        for o in &mut self.project.objects {
            if let Some(next) = updated_transform(o) {
                o.transform = next;
                changed = true;
            }
        }
        if changed && !first_edit {
            self.changed();
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        self.playback_shortcut(ctx);
        if self.pending_unsaved.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let cmd = Modifiers::COMMAND;
        let shift_cmd = Modifiers::COMMAND | Modifiers::SHIFT;
        if ctx.input_mut(|i| i.consume_key(shift_cmd, Key::Z)) || ctx.input_mut(|i| i.consume_key(cmd, Key::Y)) {
            self.do_redo();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::Z)) {
            self.do_undo();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::A)) {
            self.sel = self.project.objects.iter().map(|o| o.id).collect();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::D)) {
            self.duplicate_selection();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::I)) {
            self.dialog_import();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::O)) {
            self.dialog_open();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::E)) {
            self.edit_in_inkscape();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::S)) {
            self.save_project(false);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace)) {
            self.delete_selection();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::Backslash)) {
            self.toggle_minimal_chrome();
        }
        if ctx.input_mut(|i| i.consume_key(shift_cmd, Key::M)) {
            self.toggle_machine_panel();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.sel.clear();
            self.chrome.layer_popover = false;
            self.tool = Tool::Select;
        }
        let mut nudge = (0.0, 0.0);
        ctx.input_mut(|i| {
            let step = if i.modifiers.shift { 10.0 } else { 1.0 };
            for (k, d) in [(Key::ArrowLeft, (-step, 0.0)), (Key::ArrowRight, (step, 0.0)), (Key::ArrowUp, (0.0, step)), (Key::ArrowDown, (0.0, -step))] {
                if i.consume_key(Modifiers::NONE, k) || i.consume_key(Modifiers::SHIFT, k) {
                    nudge = d;
                }
            }
        });
        if nudge != (0.0, 0.0) && !self.sel.is_empty() {
            self.checkpoint();
            self.transform_selection(Affine::translate(nudge.0, nudge.1));
        }
        // drag & drop files
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        for p in dropped {
            self.open_any(p);
            if self.pending_unsaved.is_some() {
                break;
            }
        }
    }

    fn bed(&self) -> (f64, f64) {
        (self.settings.bed_width, self.settings.bed_height)
    }

    /// Build the test in a fresh project (for saving straight to a file).
    fn test_project(&mut self) -> Option<Project> {
        let mut p = Project::default();
        match testgen::generate(&mut p, &self.test, self.bed(), self.settings.curve_tolerance) {
            Ok(_) => Some(p),
            Err(e) => {
                self.error(i18n::tf("msg.test_failed", &[("error", &format!("{e:#}"))]));
                None
            }
        }
    }

    fn add_test_to_design(&mut self) {
        let before = self.project.clone();
        let bed = self.bed();
        let mut replacement = self.test_clear.then(Project::default);
        let target = replacement.as_mut().unwrap_or(&mut self.project);
        match testgen::add_test(
            target,
            &self.test,
            bed,
            self.settings.curve_tolerance,
            self.test_autoplace,
        ) {
            Ok(added) => {
                if let Some(project) = replacement {
                    self.project = project;
                    self.platform.reset_document();
                    self.layer_settings_scope += 1;
                    self.project_path = None;
                    self.link_seen = None;
                }
                self.record_edit(before);
                self.sel = added.ids.into_iter().collect();
                self.show_preview = true;
                self.preview_t = 1.0;
                let at = if added.moved { i18n::tf("msg.test_free_spot", &[("x", &format!("{:.0}", added.origin.x)), ("y", &format!("{:.0}", added.origin.y))]) } else { String::new() };
                self.info(i18n::tf("msg.test_estimating", &[("number", &added.number.to_string()), ("at", &at)]));
                self.spawn_job_gen(self.project.clone(), JobOptions::default(), JobPurpose::TestEstimate);
            }
            Err(e) => self.error(i18n::tf("msg.test_failed", &[("error", &format!("{e:#}"))])),
        }
    }

    fn save_test_file(&mut self, svg: bool) {
        let Some(p) = self.test_project() else { return };
        let kind = self.test.kind.slug();
        let (ext, filter) = if svg { ("svg", "SVG") } else { ("gcode", "G-code") };
        let Some(mut path) = self.save_file(|d| d.add_filter(filter, &[ext]).set_file_name(format!("material-test-{kind}.{ext}"))) else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(ext);
        }
        if !svg {
            self.spawn_job_gen(p, JobOptions::default(), JobPurpose::Export(path));
            return;
        }
        match std::fs::write(&path, crate::svg_export::to_svg(&p, self.bed())) {
            Ok(()) => self.info(i18n::tf("msg.wrote", &[("path", &path.display().to_string())])),
            Err(e) => self.error(i18n::tf("msg.write_failed", &[("error", &e.to_string())])),
        }
    }

    fn open_history(&mut self) {
        self.reload_history();
        self.history.open = true;
    }

    fn reload_history(&mut self) {
        let h = &mut self.history;
        h.index_key = None;
        h.filtered_idx.clear();
        match self.job_log_path.as_deref().map(joblog::read_all).transpose() {
            Ok(rows) => {
                h.rows = rows.unwrap_or_default();
                h.load_error = None;
            }
            Err(e) => {
                h.rows.clear();
                h.load_error = Some(i18n::tf("msg.history_read_failed", &[("error", &e.to_string())]));
            }
        }
    }

    fn poll_history_file(&mut self) {
        while let Ok(err) = self.history.open_error_rx.try_recv() {
            self.error(i18n::tf("history.open_error", &[("error", &i18n::core(&err))]));
        }
    }

    fn history_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        let mut open = true;
        let mut copy: Option<String> = None;
        let mut reload = false;
        let mut clear = false;
        let mut open_file = false;
        let path = self.job_log_path.clone();
        let blocked = history_file::available_path(path.as_deref()).err();
        let h = &mut self.history;
        egui::Window::new(i18n::t("dialog.job_history")).id(egui::Id::unique("job_history")).open(&mut open).default_width(760.0).default_height(280.0).constrain_to(below_menu).vscroll(true).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(i18n::t("history.filter"));
                ui.text_edit_singleline(&mut h.filter);
                if ui.button(i18n::t("history.reload")).clicked() {
                    reload = true;
                }
                let button = ui.add_enabled(blocked.is_none(), egui::Button::new(i18n::t("history.open_file")));
                open_file = match blocked {
                    Some(reason) => button.on_disabled_hover_text(i18n::t(reason)).clicked(),
                    None => button.clicked(),
                };
                if ui.add_enabled(!h.rows.is_empty(), egui::Button::new(i18n::t("history.clear"))).clicked() {
                    h.confirm_clear = true;
                }
            });
            if h.confirm_clear {
                ui.horizontal(|ui| {
                    ui.colored_label(uiutil::tone(ui.visuals(), Tone::Error), i18n::t("history.confirm_clear"));
                    if ui.button(i18n::t("history.delete")).clicked() {
                        clear = true;
                        h.confirm_clear = false;
                    }
                    if ui.button(i18n::t("dialog.cancel")).clicked() {
                        h.confirm_clear = false;
                    }
                });
            }
            if let Some(error) = &h.load_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
            h.refresh_index();
            ui.label(i18n::tf(
                "history.count",
                &[("shown", &h.filtered_idx.len().to_string()), ("total", &h.rows.len().to_string())],
            ));
            ui.separator();
            let widths = [130.0, 128.0, 95.0, 75.0, 59.0, 108.0, 97.0];
            let gap = ui.spacing().item_spacing.x;
            let width = widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
            let row_height = ui.spacing().interact_size.y.max(
                ui.text_style_height(&egui::TextStyle::Body) + 2.0 * ui.spacing().button_padding.y,
            );
            egui::ScrollArea::both().max_height(380.0)
                .show_rows(ui, row_height, h.filtered_idx.len() + 1, |ui, visible| {
                    for row in visible {
                        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, row_height), Sense::hover());
                        if row % 2 == 1 {
                            ui.painter().rect_filled(rect, 0.0, ui.visuals().grid_stripe_fill());
                        }
                        let mut x = rect.left();
                        let cells = widths.map(|w| {
                            let cell = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(w, row_height));
                            x += w + gap;
                            cell
                        });
                        let record_idx = row.checked_sub(1).map(|i| h.filtered_idx[i]);
                        let id = ui.make_persistent_id(record_idx);
                        let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(id).max_rect(rect));
                        let Some(record_idx) = record_idx else {
                            let cols = [
                                i18n::t("history.col.start"),
                                i18n::t("history.col.file"),
                                i18n::t("history.col.connection"),
                                i18n::t("history.col.estimated"),
                                i18n::t("history.col.actual"),
                                i18n::t("history.col.result"),
                            ];
                            for (i, name) in cols.iter().enumerate() {
                                let arrow = if h.sort_col == i { if h.sort_desc { " ▼" } else { " ▲" } } else { "" };
                                let button = egui::Button::new(RichText::new(format!("{name}{arrow}")).strong());
                                if ui.place(cells[i], button).clicked() {
                                    if h.sort_col == i {
                                        h.sort_desc = !h.sort_desc;
                                    } else {
                                        h.sort_col = i;
                                        h.sort_desc = i == 0;
                                    }
                                    ctx.request_repaint();
                                }
                            }
                            ui.place(cells[6], egui::Label::new(RichText::new(i18n::t("history.col.layers")).strong()));
                            continue;
                        };
                        let r = &h.rows[record_idx];
                        let start = r.start.replace('T', " ");
                        let estimate = joblog::fmt_duration(r.estimate_s);
                        let actual = joblog::fmt_duration(r.duration_s);
                        let file = i18n::core(&r.file);
                        let connection = i18n::core(&r.connection);
                        let result = i18n::core(&r.result);
                        let texts = [start.trim_end_matches('Z'), &file, &connection, &estimate, &actual, &result];
                        for (cell, text) in cells.into_iter().zip(texts) {
                            ui.place(cell, egui::Label::new(text).truncate());
                        }
                        if ui.place(cells[6], egui::Button::new(i18n::t("history.copy_settings")).small())
                            .on_hover_text(joblog::layers_text(r)).clicked()
                        {
                            copy = Some(joblog::settings_text(r));
                        }
                    }
                });
        });
        if open_file
            && let Err(err) = history_file::open_in_background(path.as_deref(), ctx.clone(), self.history.open_error_tx.clone())
        {
            self.error(i18n::tf("history.open_error", &[("error", &i18n::core(&err.to_string()))]));
            ctx.request_repaint();
        }
        if let Some(t) = copy {
            ctx.copy_text(t);
            self.info(i18n::t("history.copied"));
        }
        if clear {
            if let Some(Err(e)) = path.as_deref().map(joblog::clear) {
                self.error(i18n::tf("history.clear_error", &[("error", &e.to_string())]));
            }
            reload = true;
        }
        if reload {
            self.reload_history();
            ctx.request_repaint();
        }
        self.history.open = open;
    }

    fn test_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        let mut open = self.show_test;
        let mut action = 0;
        material_test_window(below_menu).open(&mut open).show(ctx, |ui| {
            let t = &mut self.test;
            let test_kind_label = |k: TestKind| match k {
                TestKind::Engrave => i18n::t("testgen.kind.engrave"),
                TestKind::Score => i18n::t("testgen.kind.score"),
                TestKind::Cut => i18n::t("testgen.kind.cut"),
                TestKind::Image => i18n::t("testgen.kind.image"),
                TestKind::FillText => i18n::t("testgen.kind.fill_text"),
            };
            let row_var_label = |rv: RowVar| match rv {
                RowVar::Speed => format!("{} (mm/min)", i18n::t("testgen.rowvar.speed")),
                RowVar::Passes => i18n::t("testgen.rowvar.passes"),
                RowVar::Interval => format!("{} (mm)", i18n::t("testgen.rowvar.interval")),
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(i18n::t("testgen.test"));
                for k in TestKind::ALL {
                    if ui.selectable_label(t.kind == k, test_kind_label(k)).clicked() && t.kind != k {
                        let keep = (t.origin, t.labels, t.border, t.air_assist, t.cell_shape);
                        *t = TestParams::defaults(k);
                        (t.origin, t.labels, t.border, t.air_assist, t.cell_shape) = keep;
                    }
                }
            });
            ui.weak(match t.kind {
                TestKind::Engrave => i18n::t("testgen.desc.engrave"),
                TestKind::Score => i18n::t("testgen.desc.score"),
                TestKind::Cut => i18n::t("testgen.desc.cut"),
                TestKind::Image => i18n::t("testgen.desc.image"),
                TestKind::FillText => i18n::t("testgen.desc.fill_text"),
            });
            ui.separator();
            egui::Grid::new("testgrid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(i18n::t("testgen.cols_power"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut t.cols).range(1..=10));
                    ui.label(i18n::t("testgen.from"));
                    ui.add(egui::DragValue::new(&mut t.power_min).range(0.0..=100.0).speed(0.5).suffix(" %"));
                    ui.label(i18n::t("testgen.to"));
                    ui.add(egui::DragValue::new(&mut t.power_max).range(0.0..=100.0).speed(0.5).suffix(" %"));
                });
                ui.end_row();
                ui.label(i18n::t("testgen.rows_vary"));
                egui::ComboBox::from_id_salt("rowvar").selected_text(row_var_label(t.row_var)).show_ui(ui, |ui| {
                    let before = t.row_var;
                    ui.selectable_value(&mut t.row_var, RowVar::Speed, row_var_label(RowVar::Speed));
                    ui.selectable_value(&mut t.row_var, RowVar::Passes, row_var_label(RowVar::Passes));
                    if t.kind.uses_interval() {
                        ui.selectable_value(&mut t.row_var, RowVar::Interval, row_var_label(RowVar::Interval));
                    }
                    if t.row_var != before {
                        (t.row_min, t.row_max) = match t.row_var {
                            RowVar::Speed => {
                                let d = TestParams::defaults(t.kind);
                                (d.row_min, d.row_max)
                            }
                            RowVar::Passes => (1.0, 4.0),
                            RowVar::Interval => (0.05, 0.2),
                        };
                    }
                });
                ui.end_row();
                ui.label(i18n::t("testgen.rows"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut t.rows).range(1..=10));
                    ui.label(i18n::t("testgen.from"));
                    let (sp, dec) = match t.row_var {
                        RowVar::Speed => (10.0, 0),
                        RowVar::Passes => (0.1, 0),
                        RowVar::Interval => (0.005, 3),
                    };
                    ui.add(egui::DragValue::new(&mut t.row_min).speed(sp).max_decimals(dec).range(0.0..=MAX_RATE));
                    ui.label(i18n::t("testgen.to"));
                    ui.add(egui::DragValue::new(&mut t.row_max).speed(sp).max_decimals(dec).range(0.0..=MAX_RATE));
                });
                ui.end_row();
                if t.row_var != RowVar::Speed {
                    ui.label(i18n::t("testgen.rowvar.speed"));
                    ui.add(egui::DragValue::new(&mut t.speed).range(1.0..=MAX_RATE).speed(10.0).suffix(" mm/min"));
                    ui.end_row();
                }
                if t.row_var != RowVar::Passes {
                    ui.label(i18n::t("testgen.rowvar.passes"));
                    ui.add(egui::DragValue::new(&mut t.passes).range(1..=20));
                    ui.end_row();
                }
                if t.kind.uses_interval() && t.row_var != RowVar::Interval {
                    ui.label(i18n::t("testgen.rowvar.interval"));
                    ui.add(egui::DragValue::new(&mut t.interval).range(0.02..=1.0).speed(0.005).max_decimals(3).suffix(" mm"));
                    ui.end_row();
                }
                if t.kind == TestKind::Image {
                    ui.label(i18n::t("testgen.dither"));
                    egui::ComboBox::from_id_salt("testdither").selected_text(i18n::core(t.dither.label())).show_ui(ui, |ui| {
                        for d in Dither::ALL {
                            ui.selectable_value(&mut t.dither, d, i18n::core(d.label()));
                        }
                    });
                    ui.end_row();
                }
                if t.kind == TestKind::Score {
                    ui.label(i18n::t("testgen.cell_shape"));
                    ui.horizontal(|ui| {
                        for shape in [CellShape::Square, CellShape::Spiral] {
                            let (label, help) = match shape {
                                CellShape::Square => (i18n::t("testgen.shape.square"), i18n::t("testgen.shape.square_tip")),
                                CellShape::Spiral => (i18n::t("testgen.shape.spiral"), i18n::t("testgen.shape.spiral_tip")),
                            };
                            ui.selectable_value(&mut t.cell_shape, shape, label).on_hover_text(help);
                        }
                    })
                    .response
                    .on_hover_text(i18n::t("testgen.cell_shape_tip"));
                    ui.end_row();
                }
                ui.label(match t.kind {
                    TestKind::Image => i18n::t("testgen.size_image"),
                    TestKind::FillText => i18n::t("testgen.size_fill_text"),
                    _ => i18n::t("testgen.size_cell"),
                });
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut t.cell).range(2.0..=50.0).speed(0.2).suffix(" mm"));
                    ui.add(egui::DragValue::new(&mut t.gap).range(0.5..=20.0).speed(0.2).suffix(" mm"));
                });
                ui.end_row();
                ui.label(i18n::t("testgen.position"));
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut t.origin.x).range(0.0..=3000.0).suffix(" mm"));
                    ui.add(egui::DragValue::new(&mut t.origin.y).range(0.0..=3000.0).suffix(" mm"));
                });
                ui.end_row();
                ui.label(i18n::t("testgen.air_assist"));
                ui.checkbox(&mut t.air_assist, "");
                ui.end_row();
                ui.label(i18n::t("testgen.labels"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut t.labels, "");
                    ui.add_enabled_ui(t.labels, |ui| {
                        ui.add(egui::DragValue::new(&mut t.label_speed).range(1.0..=MAX_RATE).speed(10.0).suffix(" mm/min"));
                        ui.add(egui::DragValue::new(&mut t.label_power).range(0.0..=100.0).speed(0.5).suffix(" %"));
                    });
                });
                ui.end_row();
                ui.label(i18n::t("testgen.cut_border"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut t.border, "");
                    ui.add_enabled_ui(t.border, |ui| {
                        ui.add(egui::DragValue::new(&mut t.border_speed).range(1.0..=MAX_RATE).speed(10.0).suffix(" mm/min"));
                        ui.add(egui::DragValue::new(&mut t.border_power).range(0.0..=100.0).speed(0.5).suffix(" %"));
                        ui.add(egui::DragValue::new(&mut t.border_passes).range(1..=20).prefix("x"));
                    });
                });
                ui.end_row();
            });
            let (w, h) = t.size();
            ui.label(i18n::tf(
                "testgen.piece_summary",
                &[
                    ("w", &format!("{w:.0}")),
                    ("h", &format!("{h:.0}")),
                    ("cells", &(t.rows * t.cols).to_string()),
                ],
            ));
            ui.horizontal(|ui| {
                let cell = &mut self.presets.test_cell;
                ui.label(i18n::t("testgen.best_cell_row"));
                ui.add(egui::DragValue::new(&mut cell.0).range(1..=t.rows.max(1)));
                ui.label(i18n::t("testgen.col"));
                ui.add(egui::DragValue::new(&mut cell.1).range(1..=t.cols.max(1)));
                let (r, c) = ((cell.0.clamp(1, t.rows.max(1))) - 1, (cell.1.clamp(1, t.cols.max(1))) - 1);
                let l = t.cell_layer(r, c);
                let hint = i18n::tf(
                    "testgen.save_preset_tip",
                    &[
                        ("speed", &format!("{:.0}", l.speed)),
                        ("power", &l.power.to_string()),
                        ("passes", &l.passes.to_string()),
                    ],
                );
                if ui.button(i18n::t("testgen.save_preset")).on_hover_text(hint).clicked() {
                    action = 4;
                }
            });
            ui.separator();
            let n = testgen::test_count(&self.project);
            ui.checkbox(&mut self.test_autoplace, i18n::t("testgen.autoplace"))
                .on_hover_text(i18n::t("testgen.autoplace_tip"));
            ui.checkbox(&mut self.test_clear, i18n::t("testgen.replace_design"))
                .on_hover_text(i18n::t("testgen.replace_design_tip"));
            if n > 0 && !self.test_clear {
                ui.weak(i18n::tf(
                    "testgen.existing_count",
                    &[("count", &n.to_string()), ("next", &testgen::next_group(&self.project).to_string())],
                ));
            }
            ui.horizontal(|ui| {
                if ui.button(RichText::new(i18n::t("testgen.add_to_design")).strong()).clicked() {
                    action = 1;
                }
                if ui.add_enabled(self.job_gen.is_none(), egui::Button::new(i18n::t("menu.file.save_gcode"))).clicked() {
                    action = 2;
                }
                if ui.button(i18n::t("testgen.save_svg")).on_hover_text(i18n::t("testgen.save_svg_tip")).clicked() {
                    action = 3;
                }
            });
        });
        self.show_test = open;
        match action {
            1 => self.add_test_to_design(),
            2 => self.save_test_file(false),
            3 => self.save_test_file(true),
            4 => {
                let (r, c) = self.presets.test_cell;
                let (r, c) = (r.clamp(1, self.test.rows.max(1)) - 1, c.clamp(1, self.test.cols.max(1)) - 1);
                let l = self.test.cell_layer(r, c);
                let mut name = format!("{} {:.0}mm/min {}%", i18n::t(if l.mode == LayerMode::Fill { "presets.engrave_name" } else { "presets.line_name" }), l.speed, l.power);
                if l.passes > 1 {
                    name += &format!(" x{}", l.passes);
                }
                if l.mode == LayerMode::Fill {
                    name += &format!(" {:.2}mm", l.interval);
                }
                self.presets.begin_save(Preset::from_layer(name, &l));
            }
            _ => {}
        }
    }

    fn windows(&mut self, ctx: &egui::Context, below_menu: Rect) {
        self.platform_window(ctx, below_menu);
        self.alignment_window(ctx, below_menu);
        self.wizard_window(ctx, below_menu);
        if self.setup.is_some() {
            self.setup_window(ctx, below_menu);
        }
        if self.show_test {
            self.test_window(ctx, below_menu);
        }
        self.partgen_window(ctx, below_menu);
        self.array_window(ctx, below_menu);
        self.fill_window(ctx, below_menu);
        self.auto_nest_window(ctx, below_menu);
        if self.history.open {
            self.history_window(ctx, below_menu);
        }
        match self.presets.windows(ctx, below_menu) {
            Some(Notice::Info(m)) => self.info(m),
            Some(Notice::Error(m)) => self.error(m),
            None => {}
        }
        self.resume_window(ctx);
        if self.show_settings {
            let mut open = true;
            let mut origin_changed = false;
            let mut probe = false;
            let mut save_clicked = false;
            let load_failed = self.settings_load_failed;
            let can_probe = self.connected() && self.setup.is_none() && self.wizard.is_none();
            machine_settings_window(below_menu).open(&mut open).show(ctx, |ui| {
                if load_failed {
                    ui.colored_label(uiutil::tone(ui.visuals(), Tone::Warning), i18n::t("settings.load_failed_banner"));
                    ui.separator();
                }
                let s = &mut self.settings;
                egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
                    ui.label(i18n::t("settings.bed_width"));
                    ui.add(egui::DragValue::new(&mut s.bed_width).range(10.0..=3000.0).suffix(" mm"));
                    ui.end_row();
                    ui.label(i18n::t("settings.bed_height"));
                    ui.add(egui::DragValue::new(&mut s.bed_height).range(10.0..=3000.0).suffix(" mm"));
                    ui.end_row();
                    ui.label(i18n::t("settings.machine_origin"));
                    origin_changed = origin_picker(ui, &mut s.machine_origin);
                    ui.end_row();
                    ui.label(i18n::t("settings.s_max"));
                    ui.add(egui::DragValue::new(&mut s.s_max).range(1..=100000));
                    ui.end_row();
                    ui.label(i18n::t("settings.baud_rate"));
                    baud_combo(ui, "settings_baud", &mut s.baud, None);
                    ui.end_row();
                    ui.label(i18n::t("settings.frame_speed"));
                    ui.add(egui::DragValue::new(&mut s.frame_speed).range(10.0..=MAX_RATE).suffix(" mm/min"));
                    ui.end_row();
                    ui.label(i18n::t("settings.frame_power"));
                    ui.add(egui::Slider::new(&mut s.frame_power, 0.0..=10.0).suffix(" %")).on_hover_text(i18n::t("settings.frame_power_tip"));
                    ui.end_row();
                    ui.label(i18n::t("settings.return_to_origin"));
                    ui.checkbox(&mut s.return_to_origin, "");
                    ui.end_row();
                    ui.label(i18n::t("settings.inkscape_cmd"));
                    ui.text_edit_singleline(&mut s.inkscape_cmd);
                    ui.end_row();
                    ui.label(i18n::t("settings.curve_tolerance"));
                    ui.add(egui::DragValue::new(&mut s.curve_tolerance).speed(0.001).range(0.001..=1.0).suffix(" mm"));
                    ui.end_row();
                    ui.label(i18n::t("settings.arcs"));
                    ui.checkbox(&mut s.emit_arcs, "").on_hover_text(i18n::t("settings.arcs_tip"));
                    ui.end_row();
                    ui.label(i18n::t("settings.rapid_gap_min"));
                    ui.add(egui::DragValue::new(&mut s.rapid_gap_min).speed(0.1).range(0.0..=10000.0).suffix(" mm"))
                        .on_hover_text(i18n::t("settings.rapid_gap_min_tip"));
                    ui.end_row();
                    ui.label(i18n::t("settings.snap_grid"));
                    ui.checkbox(&mut s.snap_grid, "").on_hover_text(i18n::t("settings.snap_grid_tip"));
                    ui.end_row();
                    ui.label(i18n::t("settings.snap_size"));
                    ui.add(egui::DragValue::new(&mut s.snap_size).speed(0.1).range(0.01..=100.0).max_decimals(2).suffix(" mm"));
                    ui.end_row();
                    ui.label(i18n::t("settings.smart_guides"));
                    ui.checkbox(&mut s.smart_guides, "").on_hover_text(i18n::t("settings.smart_guides_tip"));
                    ui.end_row();
                });
                ui.separator();
                let c = &mut s.checklist;
                ui.collapsing(i18n::t("settings.checklist.title"), |ui| {
                    ui.checkbox(&mut c.enabled, i18n::t("settings.checklist.require"));
                    ui.add_enabled_ui(c.enabled, |ui| {
                        ui.checkbox(&mut c.air_assist, i18n::t("settings.checklist.air_assist"));
                        ui.checkbox(&mut c.extraction, i18n::t("settings.checklist.extraction"));
                        ui.checkbox(&mut c.focus, i18n::t("settings.checklist.focus"));
                        ui.checkbox(&mut c.lid, i18n::t("settings.checklist.lid"));
                        ui.label(i18n::t("settings.checklist.custom_items"));
                        let n = c.custom.len();
                        let (mut del, mut swap) = (None, None);
                        for (i, t) in c.custom.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(t).desired_width(200.0));
                                if ui.add_enabled(i > 0, IconButton::icon(Icon::ChevronUp, i18n::t("settings.checklist.move_up"))).clicked() {
                                    swap = Some((i - 1, i));
                                }
                                if ui.add_enabled(i + 1 < n, IconButton::icon(Icon::ChevronDown, i18n::t("settings.checklist.move_down"))).clicked() {
                                    swap = Some((i, i + 1));
                                }
                                if ui.add(IconButton::icon(Icon::Trash, i18n::t("toolbar.delete"))).clicked() {
                                    del = Some(i);
                                }
                            });
                        }
                        if let Some((a, b)) = swap {
                            c.custom.swap(a, b);
                        }
                        if let Some(i) = del {
                            c.custom.remove(i);
                        }
                        if ui.button(i18n::t("settings.checklist.add_item")).clicked() {
                            c.custom.push(String::new());
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if ui.add(uiutil::primary_button(i18n::t("dialog.save"), BLUE)).clicked() {
                        save_clicked = true;
                        self.fitted = false;
                        self.invalidate_preview();
                    }
                    if ui
                        .add_enabled(can_probe, egui::Button::new(i18n::t("settings.probe_machine")))
                        .on_hover_text(i18n::t("settings.probe_machine_tip"))
                        .on_disabled_hover_text(i18n::t("settings.connect_first"))
                        .clicked()
                    {
                        probe = true;
                    }
                });
            });
            if origin_changed {
                // the G-code preview is in controller coordinates mapped to the bed: redo it
                self.invalidate_preview();
            }
            if save_clicked {
                self.save_settings_explicit();
            }
            if probe {
                self.open_setup(true);
            }
            if !open {
                self.save_settings();
                self.fitted = false;
                self.invalidate_preview();
                self.show_settings = false;
            }
        }

        if self.pending_start.is_some() {
            let mut action: Option<bool> = None;
            let can_start = self.machine.can_start_job();
            egui::Modal::new(egui::Id::unique("confirm_start")).show(ctx, |ui| {
                let p = self.pending_start.as_mut().unwrap();
                ui.heading(i18n::t("dialog.start_job.heading"));
                let dur = gcode::fmt_duration(p.stats.seconds);
                ui.label(i18n::tf("dialog.start_job.estimated_time", &[("duration", &dur)]));
                if let Some(bbox) = p.stats.motion_bbox {
                    ui.label(i18n::tf(
                        "dialog.start_job.area",
                        &[
                            ("x1", &format!("{:.1}", bbox.min.x)),
                            ("x2", &format!("{:.1}", bbox.max.x)),
                            ("y1", &format!("{:.1}", bbox.min.y)),
                            ("y2", &format!("{:.1}", bbox.max.y)),
                            ("w", &format!("{:.1}", bbox.width())),
                            ("h", &format!("{:.1}", bbox.height())),
                        ],
                    ));
                }
                let lines_s = p.stats.lines.to_string();
                ui.label(i18n::tf("dialog.start_job.gcode_lines", &[("count", &lines_s)]));
                for w in &p.warnings {
                    ui.label(RichText::new(format!("▲ {w}")).color(uiutil::tone(ui.visuals(), Tone::Warning)));
                }
                if !p.checklist.is_empty() {
                    ui.separator();
                    ui.label(RichText::new(i18n::t("dialog.start_job.before_start")).strong());
                    for (e, t) in p.checklist.iter().zip(p.ticks.iter_mut()) {
                        ui.horizontal(|ui| {
                            ui.checkbox(t, i18n::core(&e.label));
                            if let Some(h) = &e.hint {
                                ui.label(RichText::new(format!("({})", i18n::core(h))).weak());
                            }
                        });
                    }
                    ui.separator();
                }
                let ready = can_start && Checklist::can_start(&p.checklist, &p.ticks);
                ui.horizontal(|ui| {
                    let start = ui.add_enabled(ready, uiutil::primary_button(i18n::t("laser.start"), uiutil::GO_FILL));
                    let start = if can_start { start } else { start.on_disabled_hover_text(i18n::t("dialog.start_job.wait_idle")) };
                    if start.clicked() {
                        action = Some(true);
                    }
                    if ui.button(i18n::t("dialog.cancel")).clicked() {
                        action = Some(false);
                    }
                });
            });
            match action {
                Some(true) => {
                    let p = self.pending_start.take().unwrap();
                    self.start_job(p);
                }
                Some(false) => self.pending_start = None,
                None => {}
            }
        }

        if self.pending_unsaved.is_some() {
            self.unsaved_window(ctx, below_menu);
        }
        self.about.show(ctx, below_menu, self.machine.is_busy(), &self.brand_icon);
    }

    fn unsaved_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        let id = egui::Id::unique("unsaved_changes");
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.resolve_unsaved_cancel();
            return;
        }
        let offset = below_menu.center() - ctx.content_rect().center();
        let area = egui::Modal::default_area(id).anchor(Align2::CENTER_CENTER, offset);
        let mut save = false;
        let mut discard = false;
        let mut cancel = false;
        egui::Modal::new(id).area(area).show(ctx, |ui| {
            let margin = 2.0 * ui.spacing().window_margin.sum().y;
            egui::ScrollArea::vertical()
                .max_height((below_menu.height() - margin).max(0.0))
                .show(ui, |ui| {
                    ui.heading(i18n::t("dialog.unsaved.heading"));
                    ui.label(i18n::t("dialog.unsaved.prompt"));
                    ui.horizontal(|ui| {
                        save = ui.add(uiutil::primary_button(i18n::t("dialog.save"), BLUE)).clicked();
                        discard = ui.button(i18n::t("dialog.discard")).clicked();
                        cancel = ui.button(i18n::t("dialog.cancel")).clicked();
                    });
                });
        });
        if save {
            let saved = self.save_project(false);
            self.resolve_unsaved_save_with(ctx, saved);
        } else if discard {
            self.resolve_unsaved_discard(ctx);
        } else if cancel {
            self.resolve_unsaved_cancel();
        }
    }
}

/// Baud-rate picker: Auto plus the common rates (and a custom saved value, if any).
/// Pick which bed corner the controller's (0, 0) is at: four buttons laid out like the bed
/// seen from above (back row on top). True when the choice changed.
fn origin_picker(ui: &mut egui::Ui, origin: &mut MachineOrigin) -> bool {
    let before = *origin;
    let origin_label = |o: MachineOrigin| match o {
        MachineOrigin::TopLeft => i18n::t("settings.origin.top_left"),
        MachineOrigin::TopRight => i18n::t("settings.origin.top_right"),
        MachineOrigin::BottomLeft => i18n::t("settings.origin.bottom_left"),
        MachineOrigin::BottomRight => i18n::t("settings.origin.bottom_right"),
    };
    ui.vertical(|ui| {
        let (w, h) = (108.0, 22.0);
        let tip = i18n::t("settings.origin_corner_tip");
        let mut cell = |ui: &mut egui::Ui, o: MachineOrigin| {
            let text = format!("{} {}", if *origin == o { "◉" } else { "○" }, origin_label(o));
            if ui.add_sized([w, h], egui::Button::new(text).selected(*origin == o)).on_hover_text(&tip).clicked() {
                *origin = o;
            }
        };
        ui.weak(i18n::t("settings.origin_back"));
        egui::Grid::new("origin_picker").spacing(Vec2::splat(3.0)).show(ui, |ui| {
            cell(ui, MachineOrigin::TopLeft);
            cell(ui, MachineOrigin::TopRight);
            ui.end_row();
            cell(ui, MachineOrigin::BottomLeft);
            cell(ui, MachineOrigin::BottomRight);
            ui.end_row();
        });
        ui.weak(i18n::t("settings.origin_front"));
        ui.weak(i18n::t("settings.origin_hint_1"));
        ui.weak(i18n::t("settings.origin_hint_2"));
    });
    *origin != before
}

fn baud_combo(ui: &mut egui::Ui, id: &str, baud: &mut u32, detected: Option<u32>) -> egui::Response {
    let auto_lbl = i18n::t("settings.baud_auto");
    let label = |b: u32| if b == device::BAUD_AUTO { auto_lbl.clone() } else { b.to_string() };
    let shown = match (*baud, detected) {
        (device::BAUD_AUTO, Some(d)) => format!("{auto_lbl} ({d})"),
        (b, _) => label(b),
    };
    egui::ComboBox::from_id_salt(id)
        .width(90.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(baud, device::BAUD_AUTO, &auto_lbl);
            let custom = (*baud != device::BAUD_AUTO && !device::BAUD_RATES.contains(baud)).then_some(*baud);
            for b in device::BAUD_RATES.iter().copied().chain(custom) {
                ui.selectable_value(baud, b, label(b));
            }
        })
        .response
}

fn short_port(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerEditGesture {
    Drag,
    Focus,
}

/// Tracks direct layer setting edits across one frame of `App::layers_panel` so
/// continuous drags and text entries coalesce into one undo step while discrete clicks
/// record their own step immediately.
struct LayerEditTracker {
    /// `(field, edit_gesture, active_gesture)`: `edit_gesture` stays `Some` on the final
    /// `drag_stopped` / `lost_focus` frame so a value change on release still coalesces.
    continuous: Option<(&'static str, Option<LayerEditGesture>, Option<LayerEditGesture>)>,
    discrete_changed: bool,
    coalesced_active: bool,
    prev_coalesce: Option<(&'static str, LayerEditGesture)>,
}

impl LayerEditTracker {
    fn new(prev_coalesce: Option<(&'static str, LayerEditGesture)>) -> Self {
        Self { continuous: None, discrete_changed: false, coalesced_active: false, prev_coalesce }
    }

    fn track(&mut self, field: &'static str, resp: egui::Response) {
        self.track_with_changed(field, &resp, resp.changed());
    }

    /// Adds a `DragValue` that leaves pre-existing out-of-range values untouched on redraw
    /// while still clamping every user edit (including ArrowUp/ArrowDown, which egui leaves
    /// unclamped when `clamp_existing_to_range(false)` is set).
    fn track_drag<Num: egui::emath::Numeric>(
        &mut self,
        field: &'static str,
        ui: &mut egui::Ui,
        value: &mut Num,
        range: std::ops::RangeInclusive<Num>,
        configure: impl FnOnce(egui::DragValue<'_>) -> egui::DragValue<'_>,
    ) -> egui::Response {
        let before = value.to_f64();
        let resp = ui.add(configure(egui::DragValue::new(value).range(range.clone()).clamp_existing_to_range(false)));
        let changed = Self::clamp_edit(value, before, &range, resp.changed());
        self.track_with_changed(field, &resp, changed);
        resp
    }

    /// Adds a `Slider` with `SliderClamping::Edits` and clamps ArrowUp/ArrowDown edits on
    /// its embedded `DragValue` as well.
    fn track_slider<Num: egui::emath::Numeric>(
        &mut self,
        field: &'static str,
        ui: &mut egui::Ui,
        value: &mut Num,
        range: std::ops::RangeInclusive<Num>,
        configure: impl FnOnce(egui::Slider<'_>) -> egui::Slider<'_>,
    ) -> egui::Response {
        let before = value.to_f64();
        let resp = ui.add(configure(egui::Slider::new(value, range.clone()).clamping(egui::SliderClamping::Edits)));
        let changed = Self::clamp_edit(value, before, &range, resp.changed());
        self.track_with_changed(field, &resp, changed);
        resp
    }

    fn clamp_edit<Num: egui::emath::Numeric>(value: &mut Num, before: f64, range: &std::ops::RangeInclusive<Num>, resp_changed: bool) -> bool {
        if !resp_changed {
            return false;
        }
        let clamped = value.to_f64().clamp(range.start().to_f64(), range.end().to_f64());
        if clamped != value.to_f64() {
            *value = Num::from_f64(clamped);
        }
        value.to_f64() != before
    }

    fn track_with_changed(&mut self, field: &'static str, resp: &egui::Response, changed: bool) {
        let active_gesture = if resp.dragged() {
            Some(LayerEditGesture::Drag)
        } else if resp.drag_stopped() {
            None
        } else if resp.has_focus() {
            Some(LayerEditGesture::Focus)
        } else {
            None
        };
        let edit_gesture = if resp.dragged() || resp.drag_stopped() {
            Some(LayerEditGesture::Drag)
        } else if resp.has_focus() || resp.lost_focus() {
            Some(LayerEditGesture::Focus)
        } else {
            None
        };
        if let Some(g) = active_gesture && self.prev_coalesce == Some((field, g)) {
            self.coalesced_active = true;
        }
        if changed {
            self.continuous = Some((field, edit_gesture, active_gesture));
        }
    }

    fn discrete(&mut self, changed: bool) {
        self.discrete_changed |= changed;
    }
}

fn layer_selection_controls(ui: &mut egui::Ui, has_selection: bool) -> bool {
    ui.horizontal(|ui| {
        let clicked = ui.button(i18n::t("layers.select_objects")).clicked();
        if !has_selection {
            let hint = RichText::new(i18n::t("layers.palette_hint")).weak();
            ui.add(egui::Label::new(hint).truncate());
        }
        clicked
    })
    .inner
}

/// Bring a control of this scroll area into view when keyboard focus moves to it.
/// `Response::gained_focus` misses Shift+Tab, so the focused id is compared instead.
fn scroll_to_new_focus(ui: &mut egui::Ui) {
    let key = ui.scope_id().with("focus");
    let focused = ui.memory(|m| m.focused());
    if ui.data(|d| d.get_temp::<Option<egui::Id>>(key)) == Some(focused) {
        return;
    }
    ui.data_mut(|d| d.insert_temp(key, focused));
    if let Some(response) = focused.and_then(|id| ui.ctx().read_response(id))
        && response.layer_id == ui.layer_id()
        && ui.min_rect().y_range().contains(response.rect.center().y)
    {
        ui.scroll_to_rect(response.rect, None);
    }
}

fn machine_settings_window(below_menu: Rect) -> egui::Window<'static> {
    egui::Window::new(i18n::t("dialog.machine_settings"))
        .id(egui::Id::unique("machine_settings"))
        .resizable(false)
        .constrain_to(below_menu)
        .vscroll(true)
}

fn material_test_window(below_menu: Rect) -> egui::Window<'static> {
    egui::Window::new(i18n::t("dialog.material_test"))
        .id(egui::Id::unique("material_test"))
        .resizable(false)
        .default_width(380.0)
        .constrain_to(below_menu)
        .vscroll(true)
}

struct ExitJob {
    name: String,
    acked: usize,
    status: Option<device::Status>,
    ok: bool,
    message: String,
}

fn finish_job_on_exit(job: Option<JobRun>, events: &Receiver<DevEvent>, job_log_path: Option<&Path>, dev: &Sender<DevCmd>) -> Option<ExitJob> {
    let mut acked = job.as_ref().map_or(0, |j| j.done);
    let mut status = None;
    let mut completion = None;
    while let Ok(ev) = events.try_recv() {
        match ev {
            DevEvent::Progress { done, .. } => acked = acked.max(done),
            DevEvent::Status(report) => {
                acked = acked.max(report.stream_acked.unwrap_or(0));
                status = Some(report);
            }
            DevEvent::JobFinished { ok, msg } => completion = Some((ok, msg)),
            _ => {}
        }
    }
    let _ = dev.send(DevCmd::Disconnect);
    let JobRun { name, log, .. } = job?;
    let (ok, message) = completion.unwrap_or_else(|| (false, "Disconnected".into()));
    if let (Some(l), Some(path)) = (log, job_log_path) {
        let result = joblog::map_result(ok, &message);
        let _ = joblog::append(path, &l.finish(std::time::SystemTime::now(), result));
    }
    Some(ExitJob { name, acked, status, ok, message })
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.fit_window_to_monitor(ctx);
        self.poll_device();
        self.about.poll();
        if let Some(ev) = self.lang_ui.poll() {
            match ev {
                lang_ui::LanguageEvent::Applied(lang) => {
                    self.settings.language = lang.code().into();
                    self.save_settings();
                    self.info(i18n::tf("menu.help.language_applied", &[("language", lang.native_name())]));
                }
                lang_ui::LanguageEvent::Failed(lang, err) => {
                    self.error(i18n::tf(
                        "menu.help.language_download_failed",
                        &[("language", lang.native_name()), ("error", err.as_str())],
                    ));
                }
            }
        }
        self.handle_close_request(ctx, ctx.input(|i| i.viewport().close_requested()));
        self.poll_remote_open();
        self.poll_platform(ctx);
        self.about.finish_download(self.machine.is_busy());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_ports();
        self.poll_preview();
        self.poll_history_file();
        let msgs: Vec<ipc::Msg> = self.ipc.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        #[cfg(target_os = "macos")]
        let msgs = {
            let mut msgs = msgs;
            msgs.extend(crate::macos_urls::take_requests(&ctx));
            msgs
        };
        if !msgs.is_empty() {
            for m in msgs {
                self.handle_msg(m);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.watch_link(&ctx);
        self.shortcuts(&ctx);

        egui::Panel::top("menu").show(ui, |ui| {
            self.menu_bar(ui);
            if !self.settings.minimal_chrome {
                self.toolbar(ui);
            }
        });
        let below_menu = ui.available_rect_before_wrap();
        if !self.settings.minimal_chrome {
            egui::Panel::bottom("palette").show(ui, |ui| {
                self.palette(ui);
            });
        }
        self.sync_cur_layer();
        if self.chrome_sidebar_visible() {
            egui::Panel::right("side").default_size(400.0).min_size(320.0).show(ui, |ui| {
                let panel_h = ui.available_height();
                // One scroll area for the whole panel: the layer list scrolls on its own inside it, and
                // when the window is short (or the layer settings are tall) the rest stays reachable.
                egui::ScrollArea::vertical().id_salt("side_scroll").auto_shrink([false, false]).show(ui, |ui| {
                    self.layers_panel(ui, panel_h);
                    ui.separator();
                    let (state, color) = self.machine_status_summary(ui.visuals());
                    let arrow = if self.settings.show_machine_panel { "▾" } else { "▸" };
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(false, RichText::new(format!("{arrow} {}", i18n::t("chrome.machine_section"))).strong())
                            .on_hover_text(i18n::t("chrome.toggle_machine_tip"))
                            .clicked()
                        {
                            self.toggle_machine_panel();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("● {state}")).color(color).small());
                        });
                    });
                    if self.settings.show_machine_panel {
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.tab, Tab::Laser, i18n::t("tab.laser"));
                            ui.selectable_value(&mut self.tab, Tab::Move, i18n::t("tab.move"));
                            ui.selectable_value(&mut self.tab, Tab::Console, i18n::t("tab.console"));
                        });
                        ui.separator();
                        ui.scope(|ui| {
                            uiutil::fade_on_change(ui, "side_tab", self.tab);
                            match self.tab {
                                Tab::Laser => self.laser_tab(ui),
                                Tab::Move => self.move_tab(ui),
                                Tab::Console => self.console_tab(ui, (panel_h * 0.5).clamp(160.0, 420.0)),
                            }
                        });
                    }
                });
            });
        }
        let mut canvas_rect = Rect::NOTHING;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            canvas_rect = ui.available_rect_before_wrap();
            self.canvas(ui);
        });
        self.canvas_overlays(&ctx, canvas_rect);
        self.windows(&ctx, below_menu);
        crate::uiutil::set_title_if_changed(&ctx, &self.window_title());
        self.update_generation(&ctx);
        if self.machine.is_busy() || self.machine.is_connecting() || self.setup.is_some() || self.lang_ui.is_downloading() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn on_exit(&mut self) {
        self.poll_device();
        let job = self.machine.take_job();
        if let Some(exit) = finish_job_on_exit(job, &self.events, self.job_log_path.as_deref(), &self.dev) {
            self.resume.checkpoint_progress(None, exit.status.as_ref(), false);
            self.resume.finished(&exit.name, exit.ok, exit.acked, &exit.message);
            self.log_checkpoint_warning();
        }
        self.save_settings();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_hud_auto_collapses_and_can_be_pinned_or_dismissed() {
        let mut hud = StreamHud::default();
        let first = Instant::now();
        let next = first + std::time::Duration::from_secs(10);
        let later = next + std::time::Duration::from_secs(10);

        assert!(hud.is_open(first, 0.0));
        assert!(hud.is_open(first, 4.9));
        assert!(!hud.is_open(first, 5.0));
        hud.toggle(first, 6.0);
        assert!(hud.is_open(first, 8.0));
        assert!(hud.is_open(next, 8.0));
        hud.toggle(next, 1.0);
        assert!(!hud.is_open(next, 2.0));
        assert!(hud.is_open(later, 0.0));
        hud.toggle(later, 1.0);
        assert!(!hud.is_open(later, 2.0));
    }

    #[test]
    fn default_window_does_not_fit_1080p_at_125_percent() {
        // 1920x1080 pixels at 125% scaling
        let monitor = egui::vec2(1536.0, 864.0);
        assert!(window_too_big(egui::vec2(1400.0, 900.0), monitor));
        assert!(!window_too_big(egui::vec2(1200.0, 700.0), monitor));
    }

    #[test]
    fn default_window_fits_1440p() {
        assert!(!window_too_big(egui::vec2(1400.0, 900.0), egui::vec2(2560.0, 1440.0)));
    }

    #[test]
    fn unsaved_designs_go_to_a_rigelcut_folder() {
        assert!(unsaved_designs_dir().ends_with("rigelcut/designs"));
    }

    pub(super) fn headless_app() -> App {
        let (dev, _) = std::sync::mpsc::channel();
        let (_, events) = std::sync::mpsc::channel();
        App::with_device(
            egui::Context::default(),
            Settings::default(),
            MaterialStore::default(),
            dev,
            events,
        )
    }

    #[test]
    fn remote_open_reports_invalid_urls_and_extensions_without_downloading() {
        use crate::remote_open;
        let mut app = headless_app();
        for (url, key) in [
            ("", remote_open::INVALID_URL),
            ("http://example.com/job.svg", remote_open::INVALID_URL),
            ("https://example.com/job.png", remote_open::UNSUPPORTED_FILE),
        ] {
            app.handle_msg(ipc::Msg::OpenUrl(url.into()));
            let (message, is_error, _) = app.message.as_ref().unwrap();
            assert!(*is_error);
            assert_eq!(message, &i18n::t(key));
            assert!(app.remote_open.is_none());
            assert!(app.remote_open_queue.is_empty());
        }
    }

    #[test]
    fn remote_open_shows_the_redacted_download_failure() {
        let mut app = headless_app();
        let (tx, rx) = mpsc::channel();
        tx.send(Err(DownloadError::Http(404))).unwrap();
        app.remote_open = Some(rx);
        app.poll_remote_open();
        let (message, is_error, _) = app.message.as_ref().unwrap();
        assert!(*is_error);
        assert_eq!(message, &DownloadError::Http(404).message());
        assert!(message.contains("HTTP 404"));
    }

    #[test]
    fn completed_remote_downloads_open_or_report_errors_and_remove_temporary_files() {
        for (name, opens) in [
            ("circles_line_kerf.rcut", true),
            ("circles_line.svg", true),
            ("tilted_ellipse.dxf", true),
            ("malformed_link.svg", false),
        ] {
            let mut app = headless_app();
            let file = DownloadedFile::fixture(&fixture(name));
            let path = file.path().to_path_buf();
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(file)).unwrap();
            app.remote_open = Some(rx);
            app.poll_remote_open();
            assert_eq!(!app.project.objects.is_empty(), opens, "{name}");
            assert_eq!(app.is_dirty(), opens);
            assert!(app.project_path.is_none());
            assert!(app.project.linked_file.is_none());
            assert!(app.settings.recent_files.is_empty());
            assert!(app.remote_open.is_none());
            assert!(!path.exists());
            if !opens {
                assert!(app.message.as_ref().unwrap().1);
            }
        }
    }

    #[test]
    fn downloaded_project_preserves_unsaved_edits_until_confirmation() {
        let mut app = headless_app();
        app.changed();
        let file = DownloadedFile::fixture(&fixture("circles_line_kerf.rcut"));
        let path = file.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(file)).unwrap();
        app.remote_open = Some(rx);
        app.poll_remote_open();
        assert!(matches!(&app.pending_unsaved, Some(PendingUnsaved::OpenDownloaded(_))));
        assert!(app.project.objects.is_empty());
        assert!(path.exists());
        app.resolve_unsaved_discard(&app.egui_ctx.clone());
        assert!(!app.project.objects.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn copying_support_bundle_retains_the_latest_error() {
        let mut app = headless_app();
        app.error("Earlier app error");
        app.apply_machine_effect(MachineEffect::Log(LogKind::Error, "ALARM:1".into()));
        app.push_log(LogKind::Info, "Connection restored".into());
        app.log.clear();
        app.info("Ready");

        let ctx = app.egui_ctx.clone();
        for expected in ["ALARM:1", "Newer app error"] {
            if expected != "ALARM:1" {
                app.error(expected);
            }
            let mut output = ctx.run_ui(Default::default(), |ui| app.copy_support_bundle(ui.ctx()));
            output.textures_delta.clear();
            assert!(matches!(output.platform_output.commands.as_slice(),
                [egui::OutputCommand::CopyText(text)] if text.ends_with(&format!("Last error: {expected}\n"))));
            assert!(matches!(&app.message, Some((_, false, _))));
        }
    }

    #[test]
    fn dialogs_stay_below_the_menu() {
        let mut app = headless_app();
        app.arrange.show_array = true;
        app.fill.show = true;
        app.open_history();
        app.presets.open_manager();
        let ctx = egui::Context::default();
        uiutil::apply_brand_theme(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let below_menu = Rect::from_min_max(Pos2::new(0.0, 80.0), screen.max);
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.windows(ui.ctx(), below_menu));
            out.textures_delta.clear();
        }
        for id in ["arrange_array", "job_history", "material_presets"] {
            let rect = ctx.memory(|m| m.area_rect(egui::Id::unique(id))).unwrap_or_else(|| panic!("{id} not shown"));
            assert!(below_menu.expand(1.0).contains_rect(rect), "{id}: {rect:?}");
        }
    }

    #[test]
    fn machine_setup_buttons_are_reachable_on_short_windows() {
        let mut app = headless_app();
        app.open_setup(true);
        let ctx = egui::Context::default();
        uiutil::apply_brand_theme(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 300.0));
        let below_menu = Rect::from_min_max(Pos2::new(0.0, 80.0), screen.max);
        let mut frame = |events| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.setup_window(ui.ctx(), below_menu));
            out.textures_delta.clear();
            out
        };
        for _ in 0..3 {
            frame(Vec::new());
        }
        let centre = ctx.memory(|m| m.area_rect(egui::Id::unique("machine_setup"))).unwrap().center();
        frame(vec![egui::Event::PointerMoved(centre)]);
        for _ in 0..20 {
            frame(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -200.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let out = frame(Vec::new());
        let skip = out
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                Shape::Text(t) if t.galley.text() == "Skip" => Some((c.clip_rect, t.visual_bounding_rect())),
                _ => None,
            })
            .expect("Skip button drawn");
        assert!(below_menu.contains_rect(skip.1) && skip.0.contains_rect(skip.1), "{skip:?}");
    }

    #[test]
    fn toolbar_scrolls_to_its_last_button_on_narrow_windows() {
        let mut app = headless_app();
        let ctx = egui::Context::default();
        uiutil::apply_brand_theme(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 400.0));
        let mut frame = |events| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.toolbar(ui));
            out.textures_delta.clear();
            out
        };
        let about = |out: &egui::FullOutput| {
            out.shapes.iter().any(|c| matches!(&c.shape, Shape::Text(t)
                if t.galley.text() == "About" && c.clip_rect.contains_rect(t.visual_bounding_rect())))
        };
        assert!(!about(&frame(Vec::new())));
        frame(vec![egui::Event::PointerMoved(Pos2::new(250.0, 10.0))]);
        for _ in 0..20 {
            frame(vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(-200.0, 0.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert!(about(&frame(Vec::new())));
    }

    #[test]
    fn tabbing_across_a_narrow_toolbar_keeps_focus_in_view() {
        let mut app = headless_app();
        app.settings.snap_grid = true;
        let ctx = egui::Context::default();
        uiutil::apply_brand_theme(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 400.0));
        let mut time = 0.0;
        let mut frame = |events| {
            time += 1.0;
            let input = egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.toolbar(ui));
            out.textures_delta.clear();
        };
        frame(Vec::new());
        let mut furthest: f32 = 0.0;
        // forward past the wrap-around, then backward
        for step in 0..45 {
            frame(vec![egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: if step < 22 { egui::Modifiers::NONE } else { egui::Modifiers::SHIFT },
            }]);
            for _ in 0..6 {
                frame(Vec::new());
            }
            let id = ctx.memory(|m| m.focused()).expect("a focused control");
            let rect = ctx.read_response(id).expect("focused control drawn").rect;
            if rect.center().y < 22.0 {
                assert!(screen.x_range().contains(rect.left()) && screen.x_range().contains(rect.right()), "step {step}: {rect:?}");
                furthest = furthest.max(rect.right());
            }
        }
        assert!(furthest > 400.0);
    }

    #[test]
    fn weld_preserves_nonzero_svg_fill() {
        for (inner, expected) in [
            ("M10 10 H20 V20 H10 Z", 400.0),
            ("M10 10 V20 H20 V10 Z", 300.0),
        ] {
            let mut app = headless_app();
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="30mm" viewBox="0 0 30 30">
                    <path fill-rule="nonzero" d="M5 5 H25 V25 H5 Z {inner}"/>
                </svg>"#
            );
            let ids = crate::import::import_svg_str(&mut app.project, &svg, app.settings.curve_tolerance).unwrap();
            app.project.layers[0].interval = 1.0;
            app.sel.extend(ids);
            let burn_mm = |app: &App| {
                let gcode = gcode::generate(&app.project, &app.settings, &JobOptions::default());
                gcode::interpret(&gcode, &app.settings, MAX_RATE, ACCEL).1.cut_mm
            };
            assert_eq!(burn_mm(&app), expected, "before welding {inner}");
            let before = app.project.objects[0].id;
            app.weld_selection();
            assert_ne!(app.project.objects[0].id, before);
            assert_eq!(burn_mm(&app), expected, "after welding {inner}");
        }
    }

    fn history_record(i: usize) -> joblog::JobRecord {
        let start = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + i as u64);
        JobStart {
            started_at: start,
            file: format!("job-{i:05}.svg"),
            connection: "Simulator".into(),
            estimate_s: 61.0,
            layers: vec![joblog::LayerSummary {
                name: "Cut".into(),
                mode: "Cut".into(),
                speed: 600.0,
                power: 80.0,
                passes: 2,
            }],
        }
        .finish(start + std::time::Duration::from_secs(75), "completed".into())
    }

    fn history_frame(app: &mut App, ctx: &egui::Context) -> egui::FullOutput {
        history_frame_with_events(app, ctx, Vec::new())
    }

    fn history_frame_with_events(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 720.0))),
            events,
            ..Default::default()
        };
        ctx.run_pass(input, |ctx| app.history_window(ctx, ctx.content_rect()))
    }

    fn history_text(output: &egui::FullOutput) -> impl Iterator<Item = &egui::epaint::TextShape> {
        output.shapes.iter().filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) => Some(text),
            _ => None,
        })
    }

    fn history_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rigelcut-history-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn unreadable_job_history_is_shown_and_recovers_on_reload() {
        let dir = history_test_dir("read-error");
        let path = joblog::path_in(&dir);
        let mut app = headless_app();
        app.job_log_path = Some(path.clone());
        joblog::append(&path, &history_record(0)).unwrap();
        app.open_history();
        let ctx = egui::Context::default();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [0]);

        joblog::clear(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        app.reload_history();
        assert!(app.history.rows.is_empty());
        assert!(app.history.filtered_idx.is_empty());
        let error = app.history.load_error.clone().unwrap();
        assert!(error.starts_with("Could not read job history: "));
        let output = history_frame(&mut app, &ctx);
        assert!(history_text(&output).any(|text| text.galley.text() == error));
        assert!(!history_text(&output).any(|text| text.galley.text().contains("0 of 0 jobs")));
        output.drop_without_applying_deltas();

        std::fs::remove_dir(&path).unwrap();
        app.reload_history();
        assert!(app.history.load_error.is_none());
        let output = history_frame(&mut app, &ctx);
        assert!(history_text(&output).any(|text| text.galley.text().contains("0 of 0 jobs")));
        output.drop_without_applying_deltas();

        joblog::append(&path, &history_record(1)).unwrap();
        app.reload_history();
        let output = history_frame(&mut app, &ctx);
        assert!(history_text(&output).any(|text| text.galley.text() == "job-00001.svg"));
        output.drop_without_applying_deltas();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_index_is_reused_until_filter_sort_or_rows_change() {
        let dir = history_test_dir("index");
        let path = joblog::path_in(&dir);
        let mut records = [history_record(2), history_record(0), history_record(1)];
        records[0].file = "aaa.svg".into();
        records[2].result = "stopped".into();
        for record in &records {
            joblog::append(&path, record).unwrap();
        }
        let mut app = headless_app();
        app.job_log_path = Some(path.clone());
        app.open_history();
        let ctx = egui::Context::default();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [0, 2, 1]);

        app.history.filter = "COMPLETED".into();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [0, 1]);

        app.history.sort_col = 1;
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [1, 0]);
        app.history.sort_desc = false;
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [0, 1]);

        let cached = app.history.filtered_idx.as_ptr();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx.as_ptr(), cached);

        joblog::append(&path, &history_record(3)).unwrap();
        app.reload_history();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert_eq!(app.history.filtered_idx, [0, 1, 3]);

        app.history.filter = "no matching job".into();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        assert!(app.history.filtered_idx.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_window_scrolls_to_the_end_of_a_large_history() {
        let mut app = headless_app();
        app.history.rows = (0..10_000).map(history_record).collect();
        let ctx = egui::Context::default();
        history_frame(&mut app, &ctx).drop_without_applying_deltas();
        let output = history_frame(&mut app, &ctx);
        assert!(history_text(&output).any(|text| text.galley.text().contains("10000 of 10000 jobs")));
        let first = history_text(&output).find(|text| text.galley.text() == "job-09999.svg").unwrap();
        let pointer = first.pos + first.galley.size() * 0.5;
        assert!(!history_text(&output).any(|text| text.galley.text() == "job-00000.svg"));
        output.drop_without_applying_deltas();

        let scroll = vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -1_000_000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            },
        ];
        history_frame_with_events(&mut app, &ctx, scroll).drop_without_applying_deltas();
        let output = history_frame(&mut app, &ctx);
        assert!(history_text(&output).any(|text| text.galley.text() == "job-00000.svg"));
        assert!(!history_text(&output).any(|text| text.galley.text() == "job-09999.svg"));
        output.drop_without_applying_deltas();
    }

    #[test]
    #[ignore = "release-mode redraw benchmark"]
    fn bench_history_window_large_redraw() {
        let mut app = headless_app();
        app.history.rows = (0..10_000).map(history_record).collect();
        app.history.filter = "simulator".into();
        let ctx = egui::Context::default();
        for _ in 0..10 {
            history_frame(&mut app, &ctx).drop_without_applying_deltas();
        }
        let mut samples = [0.0; 50];
        for sample in &mut samples {
            let start = Instant::now();
            history_frame(&mut app, &ctx).drop_without_applying_deltas();
            *sample = start.elapsed().as_secs_f64() * 1000.0;
        }
        samples.sort_by(f64::total_cmp);
        let median = (samples[24] + samples[25]) / 2.0;
        let p95 = samples[47];
        println!("10,000 history rows, 50 frames: median {median:.3} ms/frame, p95 {p95:.3} ms/frame");
    }

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
    }

    struct CanvasFrame {
        free: Vec<egui::TextureId>,
        uploads: HashMap<egui::TextureId, egui::ImageData>,
    }

    fn draw_canvas(app: &mut App) -> CanvasFrame {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 480.0))),
            ..Default::default()
        };
        let mut delta = app.egui_ctx.clone().run_ui(input, |ui| app.canvas(ui)).textures_delta;
        CanvasFrame {
            free: delta.free.drain().collect(),
            uploads: delta.set.drain().map(|(id, uploads)| (id, uploads[0].image.clone())).collect(),
        }
    }

    fn image_texture(app: &mut App) -> egui::TextureId {
        let ObjKind::Image(image) = app.project.objects[0].kind.clone() else { panic!("expected a canvas image") };
        app.texture_for(&app.egui_ctx.clone(), &image)
    }

    #[test]
    fn canvas_texture_freed_on_delete_even_with_undo_history() {
        let mut app = headless_app();
        assert!(app.import_unlinked(&fixture("gradient_image.png"), "png"));
        let texture = image_texture(&mut app);
        draw_canvas(&mut app);

        app.duplicate_selection();
        app.delete_selection();
        assert!(!draw_canvas(&mut app).free.contains(&texture), "another object still uses the texture");

        app.sel.insert(app.project.objects[0].id);
        app.delete_selection();
        assert!(draw_canvas(&mut app).free.contains(&texture), "deleted image texture was not freed");
        assert!(app.textures.is_empty());

        app.do_undo();
        let delta = draw_canvas(&mut app);
        let restored = image_texture(&mut app);
        assert_ne!(restored, texture);
        assert!(delta.uploads.contains_key(&restored));
    }

    #[test]
    fn canvas_texture_freed_on_replacement_at_same_object_id() {
        let mut app = headless_app();
        assert!(app.import_unlinked(&fixture("gradient_image.png"), "png"));
        let old = image_texture(&mut app);
        draw_canvas(&mut app);

        let ObjKind::Image(image) = &mut app.project.objects[0].kind else { panic!("expected a canvas image") };
        *Arc::make_mut(image) = RasterImage::new(1, 1, vec![123]);
        let delta = draw_canvas(&mut app);
        assert!(delta.free.contains(&old), "replaced image texture was not freed");
        let new = image_texture(&mut app);
        assert_ne!(new, old);
        assert_eq!(app.textures.len(), 1);
        let egui::ImageData::Color(image) = &delta.uploads[&new];
        assert_eq!(image.pixels(), [Color32::from_gray(123)]);
    }

    #[test]
    fn canvas_texture_cache_stays_bounded_on_svg_reload() {
        let mut app = headless_app();
        let svg = fixture("linked_image.svg");
        app.project.linked_file = Some(svg.clone());
        app.reload_link(&svg);
        draw_canvas(&mut app);

        for _ in 0..3 {
            let old = image_texture(&mut app);
            app.reload_link(&svg);
            let delta = draw_canvas(&mut app);
            assert!(delta.free.contains(&old), "reloaded SVG image texture was not freed");
            assert_ne!(image_texture(&mut app), old);
            assert_eq!(app.textures.len(), 1);
        }
    }

    #[test]
    fn canvas_texture_freed_when_opening_another_project() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        assert!(app.import_unlinked(&fixture("gradient_image.png"), "png"));
        let texture = image_texture(&mut app);
        draw_canvas(&mut app);

        app.mark_clean();
        app.open_any(fixture("circles_line_kerf.rcut"));
        assert!(app.project_path.is_some());
        assert!(draw_canvas(&mut app).free.contains(&texture), "previous document texture was not freed");
        assert!(app.textures.is_empty());
    }

    fn linked_pair(app: &mut App, name: &str, shapes: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("rigelcut-link-{name}-{}.svg", std::process::id()));
        write_linked_pair(&path, shapes);
        app.link_file(path.clone(), path.clone());
        assert_eq!(app.project.objects.len(), 2);
        path
    }

    fn write_linked_pair(path: &Path, shapes: &str) {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="100">{shapes}</svg>"#);
        std::fs::write(path, svg).unwrap();
    }

    fn poll_settled_link(app: &mut App) {
        let ctx = egui::Context::default();
        let elapsed = std::time::Duration::from_secs(1);
        app.link_checked = Instant::now() - elapsed;
        app.watch_link(&ctx);
        if let Some((_, since)) = &mut app.link_pending {
            *since -= elapsed;
        }
        app.link_checked -= elapsed;
        app.watch_link(&ctx);
    }

    #[test]
    fn reopening_project_reloads_offline_svg_edits() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let svg = linked_pair(
            &mut app,
            "offline-edit",
            r#"<rect id="first" x="10" y="20" width="15" height="15"/><rect id="second" x="60" y="20" width="15" height="15"/>"#,
        );
        let rcut = svg.with_extension(Project::EXTENSION);
        let moved = Affine::translate(12.0, 7.0);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        app.transform_selection(moved);
        let layer = app.project.objects[1].layer;
        app.project.layer_mut(layer).unwrap().speed = 1234.0;
        assert!(app.save_project_to(rcut.clone()));
        let saved_bounds = app.project.objects[1].bbox();
        let ctx = egui::Context::default();
        app.request_transition(&ctx, PendingUnsaved::New);
        write_linked_pair(
            &svg,
            r#"<rect id="first" x="10" y="20" width="15" height="15"/><rect id="second" x="60" y="20" width="35" height="15"/><circle id="new" cx="120" cy="45" r="5"/>"#,
        );
        app.open_any(rcut.clone());
        poll_settled_link(&mut app);
        std::fs::remove_file(svg).unwrap();
        std::fs::remove_file(rcut).unwrap();

        assert_eq!(app.project.objects.len(), 3, "reopen must pick up the new SVG object");
        assert_ne!(app.project.objects[1].bbox(), saved_bounds);
        assert_eq!(app.project.objects[1].transform, moved);
        assert_eq!(app.project.layer(app.project.objects[1].layer).unwrap().speed, 1234.0);
        assert!(app.is_dirty());
    }

    #[test]
    fn reopening_project_leaves_an_unchanged_svg_clean() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let svg = linked_pair(
            &mut app,
            "unchanged",
            r#"<rect x="10" y="20" width="15" height="15"/><rect x="60" y="20" width="15" height="15"/>"#,
        );
        let rcut = svg.with_extension(Project::EXTENSION);
        assert!(app.save_project_to(rcut.clone()));
        let next_id = app.project.next_id;
        app.open_any(rcut.clone());
        poll_settled_link(&mut app);
        std::fs::remove_file(svg).unwrap();
        std::fs::remove_file(rcut).unwrap();

        assert_eq!(app.project.next_id, next_id);
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());
    }

    #[test]
    fn reopening_project_without_a_stamp_keeps_deleted_svg_objects_removed() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let svg = linked_pair(
            &mut app,
            "legacy-deleted",
            r#"<rect x="10" y="20" width="15" height="15"/><rect x="60" y="20" width="15" height="15"/>"#,
        );
        let rcut = svg.with_extension(Project::EXTENSION);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        app.delete_selection();
        app.project.linked_file_stamp = None;
        assert!(app.save_project_to(rcut.clone()));
        let next_id = app.project.next_id;
        app.open_any(rcut.clone());
        poll_settled_link(&mut app);
        std::fs::remove_file(svg).unwrap();
        std::fs::remove_file(rcut).unwrap();

        assert_eq!(app.project.objects.len(), 1);
        assert_eq!(app.project.next_id, next_id);
        assert!(app.project.linked_file_stamp.is_none());
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());
    }

    #[test]
    fn svg_import_and_reload_keep_missing_image_warning_in_status() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let path = std::env::temp_dir().join(format!("rigelcut-link-missing-image-{}.svg", std::process::id()));
        write_linked_pair(&path, r#"<rect width="30" height="40"/><image href="rigelcut-missing-linked.png" width="30" height="40"/>"#);
        app.import(path.clone());
        let (message, is_error, _) = app.message.as_ref().unwrap();
        assert!(!is_error && message.starts_with("Linked") && message.contains("rigelcut-missing-linked.png"), "{message}");
        assert_eq!(app.project.objects.len(), 1);

        app.reload_link(&path);
        let (message, is_error, _) = app.message.as_ref().unwrap();
        assert!(!is_error && message.starts_with("Reloaded") && message.contains("rigelcut-missing-linked.png"), "{message}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reload_warns_and_removes_newly_masked_svg_art() {
        let mut app = headless_app();
        let path = linked_pair(
            &mut app,
            "masked",
            r#"<rect id="first" x="10" y="20" width="15" height="15"/><rect id="second" x="60" y="20" width="15" height="15"/>"#,
        );
        write_linked_pair(
            &path,
            r#"<defs><mask id="hide"><rect width="160" height="100" fill="black"/></mask></defs>
            <rect id="first" x="10" y="20" width="15" height="15" mask="url(#hide)"/>
            <rect id="second" x="60" y="20" width="15" height="15"/>"#,
        );
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(app.project.objects.len(), 1);
        assert_eq!(app.project.linked_source_ids[0].1.as_deref(), Some("second"));
        assert!(app.message.as_ref().unwrap().0.contains("SVG masks are unsupported; masked artwork was skipped"));
    }

    #[test]
    fn reload_keeps_second_linked_object_transform_without_source_ids() {
        let mut app = headless_app();
        let path = linked_pair(
            &mut app,
            "anonymous",
            r#"<rect x="10" y="20" width="15" height="15"/><rect x="60" y="20" width="15" height="15"/>"#,
        );
        let moved = Affine::translate(12.0, 7.0);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        app.transform_selection(moved);
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();

        assert_eq!(app.project.objects.len(), 2);
        assert_eq!(app.project.objects[0].transform, Affine::IDENTITY);
        assert_eq!(app.project.objects[1].transform, moved);
    }

    #[test]
    fn reload_keeps_second_linked_object_transform_when_source_ids_reorder() {
        let mut app = headless_app();
        let path = linked_pair(
            &mut app,
            "reordered",
            r#"<rect id="first" x="10" y="20" width="15" height="15"/><rect id="second" x="60" y="20" width="15" height="15"/>"#,
        );
        let moved = Affine::translate(12.0, 7.0);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        app.transform_selection(moved);
        let first_bounds = app.project.objects[0].bbox();
        let second_bounds = app.project.objects[1].bbox();
        app.project = serde_json::from_str(&serde_json::to_string(&app.project).unwrap()).unwrap();
        write_linked_pair(
            &path,
            r#"<rect id="second" x="60" y="20" width="15" height="15"/><rect id="new" x="95" y="20" width="15" height="15"/><rect id="first" x="10" y="20" width="15" height="15"/>"#,
        );
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();

        assert_eq!(app.project.objects.len(), 3);
        assert_eq!(app.project.objects[0].transform, moved);
        assert_eq!(app.project.objects[0].bbox(), second_bounds);
        assert_eq!(app.project.objects[1].transform, Affine::IDENTITY);
        assert_eq!(app.project.objects[2].transform, Affine::IDENTITY);
        assert_eq!(app.project.objects[2].bbox(), first_bounds);
    }

    #[test]
    fn reload_keeps_placement_when_a_linked_source_id_gains_parts() {
        let mut app = headless_app();
        let path = linked_pair(
            &mut app,
            "split",
            r#"<rect x="10" y="20" width="15" height="15"/><g id="second"><rect x="60" y="20" width="15" height="15"/></g>"#,
        );
        let moved = Affine::translate(12.0, 7.0);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        app.transform_selection(moved);
        write_linked_pair(
            &path,
            r#"<rect x="10" y="20" width="15" height="15"/><g id="second"><rect x="60" y="20" width="15" height="15"/><rect x="90" y="20" width="15" height="15"/></g>"#,
        );
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();

        assert_eq!(app.project.objects.len(), 3);
        assert_eq!(app.project.objects[0].transform, Affine::IDENTITY);
        assert_eq!(app.project.objects[1].transform, moved);
        assert_eq!(app.project.objects[2].transform, moved);
    }

    #[test]
    fn reload_leaves_new_group_part_unmoved_when_placements_differ() {
        let mut app = headless_app();
        let path = linked_pair(
            &mut app,
            "mixed-group",
            r#"<g id="group"><rect x="10" y="20" width="15" height="15"/><rect x="60" y="20" width="15" height="15"/></g>"#,
        );
        let first_move = Affine::translate(12.0, 7.0);
        let second_move = Affine::translate(20.0, 10.0);
        for (index, placement) in [first_move, second_move].into_iter().enumerate() {
            app.sel = BTreeSet::from([app.project.objects[index].id]);
            app.transform_selection(placement);
        }
        write_linked_pair(
            &path,
            r#"<g id="group"><rect x="10" y="20" width="15" height="15"/><rect x="60" y="20" width="15" height="15"/><rect x="90" y="20" width="15" height="15"/></g>"#,
        );
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();

        assert_eq!(app.project.objects.len(), 3);
        assert_eq!(app.project.objects[0].transform, first_move);
        assert_eq!(app.project.objects[1].transform, second_move);
        assert_eq!(app.project.objects[2].transform, Affine::IDENTITY);
    }

    #[test]
    fn reload_applies_shared_placement_to_new_part_after_bitmap_roundoff() {
        use base64::Engine;

        let mut app = headless_app();
        let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(fixture("gradient_image.png")).unwrap());
        let group = format!(
            r#"<g id="group"><rect x="10" y="20" width="15" height="15"/><image x="57.3" y="21.7" width="31.5" height="26.7" preserveAspectRatio="none" href="data:image/png;base64,{data}"/>"#
        );
        let path = linked_pair(&mut app, "bitmap-group", &format!("{group}</g>"));
        assert!(matches!(app.project.objects[1].kind, ObjKind::Image(_)));
        let moved = Affine::translate(12.25, 7.5);
        app.transform_selection(moved);
        let bitmap_transform = app.project.objects[1].transform;
        write_linked_pair(&path, &format!(r#"{group}<rect x="95" y="20" width="15" height="15"/></g>"#));
        app.reload_link(&path);
        std::fs::remove_file(path).unwrap();

        assert_eq!(app.project.objects.len(), 3);
        assert_eq!(app.project.objects[0].transform, moved);
        let bitmap_origin = P::new(0.0, 0.0);
        assert!(app.project.objects[1].transform.apply(bitmap_origin).dist(bitmap_transform.apply(bitmap_origin)) < 1e-9);
        assert_eq!(app.project.objects[2].transform, moved);
    }

    fn unsaved_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rigelcut-unsaved-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn export_snapshot_survives_project_switch() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let dir = unsaved_test_dir("export-snapshot");
        let path = dir.join("job.gcode");
        let opts = JobOptions::default();

        app.open_any(fixture("circles_line_kerf.rcut"));
        let original = gcode::generate(&app.project, &app.settings, &opts);
        assert!(app.spawn_job_gen(app.project.clone(), opts, JobPurpose::Export(path.clone())));

        let other = fixture("nested_squares_line_kerf.rcut");
        app.open_any(other.clone());
        assert_eq!(app.project_path, Some(other));
        let replacement = gcode::generate(&app.project, &app.settings, &JobOptions::default());
        assert_ne!(original, replacement);

        let ctx = app.egui_ctx.clone();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while app.job_gen.is_some() {
            assert!(Instant::now() < deadline, "export didn't finish");
            app.poll_gen(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let written = std::fs::read_to_string(&path);
        std::fs::remove_dir_all(dir).unwrap();
        let written = written.unwrap();
        assert!(
            written != replacement,
            "export wrote the project opened after export started"
        );
        assert!(
            written == original,
            "export did not write the original project"
        );
    }

    #[test]
    fn history_sorts_by_translated_values() {
        let record = |value: &str| joblog::JobRecord {
            start: String::new(),
            end: String::new(),
            file: value.into(),
            connection: value.into(),
            estimate_s: 0.0,
            duration_s: 0.0,
            result: value.into(),
            layers: Vec::new(),
        };
        let translate = |s: &str| if s == "alpha" { "Zulu".to_string() } else { s.to_string() };
        for col in [1, 2, 5] {
            assert_eq!(compare_records(&record("alpha"), &record("mike"), col, translate), std::cmp::Ordering::Greater);
        }
    }

    #[test]
    fn project_title_tracks_edits_and_successful_saves() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        assert_eq!(app.window_title(), "RigelCut — untitled");
        app.invalidate_preview();
        assert!(!app.is_dirty(), "machine settings are not part of the project");
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        assert_eq!(app.window_title(), "RigelCut — *untitled");

        let dir = unsaved_test_dir("title");
        let path = dir.join("design.rcut");
        assert!(app.save_project_to(path.clone()));
        assert_eq!(app.window_title(), "RigelCut — design.rcut");
        assert!(app.import_unlinked(&fixture("gradient_image.png"), "png"));
        app.invalidate_preview();
        assert_eq!(app.window_title(), "RigelCut — *design.rcut");

        let bad_path = dir.join("directory.rcut");
        std::fs::create_dir(&bad_path).unwrap();
        assert!(!app.save_project_to(bad_path));
        assert!(app.is_dirty());
        assert_eq!(app.project_path.as_ref(), Some(&path));
        assert_eq!(app.window_title(), "RigelCut — *design.rcut");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unlinking_marks_a_linked_project_dirty() {
        let mut app = headless_app();
        app.unlink();
        assert!(!app.is_dirty());
        app.project.linked_file = Some(fixture("circles_line.svg"));
        app.unlink();
        assert!(app.is_dirty());
    }

    #[derive(Debug)]
    struct DroppedFile(PathBuf);

    impl egui::DroppedFile for DroppedFile {
        fn path(&self) -> &Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn destructive_open_routes_keep_the_edited_project_until_confirmed() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let ctx = app.egui_ctx.clone();
        let dir = unsaved_test_dir("open");
        let path = dir.join("other.RCUT");
        Project::default().save(&path).unwrap();
        app.handle_msg(ipc::Msg::Open(path.clone()));
        assert!(app.pending_unsaved.is_none());
        assert!(!app.is_dirty());
        app.open_any(fixture("gradient_image.png"));
        assert!(app.pending_unsaved.is_none());
        assert!(app.is_dirty());

        app.open_any(path.clone());
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path.clone())));
        assert_eq!(app.project.objects.len(), 1);
        app.resolve_unsaved_cancel();
        assert!(app.pending_unsaved.is_none());

        app.open_recent(path.clone());
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path.clone())));
        assert_eq!(app.project.objects.len(), 1);
        app.resolve_unsaved_cancel();

        ctx.run_ui(
            egui::RawInput { dropped_files: vec![Arc::new(DroppedFile(path.clone()))], ..Default::default() },
            |ui| app.shortcuts(ui.ctx()),
        ).drop_without_applying_deltas();
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path.clone())));
        assert_eq!(app.project.objects.len(), 1);
        app.resolve_unsaved_cancel();

        app.handle_msg(ipc::Msg::Open(path.clone()));
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path.clone())));
        assert_eq!(app.project.objects.len(), 1);
        let bad_path = dir.join("missing.rcut");
        app.open_any(bad_path.clone());
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path.clone())));
        app.resolve_unsaved_cancel();
        app.open_any(bad_path);
        app.resolve_unsaved_discard(&ctx);
        assert!(app.is_dirty());
        assert_eq!(app.project.objects.len(), 1);
        assert!(matches!(app.message, Some((_, true, _))));

        app.handle_msg(ipc::Msg::Open(path.clone()));
        app.resolve_unsaved_discard(&ctx);
        assert!(app.pending_unsaved.is_none());
        assert!(!app.is_dirty());
        assert!(app.project.objects.is_empty());
        assert_eq!(app.project_path, Some(path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixed_drop_stops_after_a_project_triggers_the_unsaved_gate() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        let ctx = app.egui_ctx.clone();
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        let path = PathBuf::from("other.rcut");
        let input = egui::RawInput {
            dropped_files: vec![Arc::new(DroppedFile(path.clone())), Arc::new(DroppedFile(fixture("gradient_image.png")))],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.shortcuts(ui.ctx())).drop_without_applying_deltas();
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::OpenFile(path)));
        assert_eq!(app.project.objects.len(), 1);
    }

    #[test]
    fn new_project_waits_for_a_decision_and_starts_clean() {
        let mut app = headless_app();
        let ctx = app.egui_ctx.clone();
        app.request_transition(&ctx, PendingUnsaved::New);
        assert!(app.pending_unsaved.is_none());
        assert!(!app.is_dirty());
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        app.request_transition(&ctx, PendingUnsaved::New);
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::New));
        assert_eq!(app.project.objects.len(), 1);
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.unsaved_window(ui.ctx(), ui.available_rect_before_wrap())).drop_without_applying_deltas();
        assert!(app.pending_unsaved.is_none());
        assert!(app.is_dirty());
        assert_eq!(app.project.objects.len(), 1);
        app.request_transition(&ctx, PendingUnsaved::New);
        app.resolve_unsaved_discard(&ctx);
        assert_eq!(app.window_title(), "RigelCut — untitled");
        assert!(app.project.objects.is_empty());
        assert!(app.sel.is_empty());
    }

    #[test]
    fn unsaved_modal_blocks_clicks_on_the_workspace() {
        let mut app = headless_app();
        let ctx = app.egui_ctx.clone();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 320.0));
        let button_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::new(100.0, 30.0));
        let pos = button_rect.center();
        let frame = |app: &mut App, events| {
            let mut clicked = false;
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                clicked = ui.put(button_rect, egui::Button::new("Workspace")).clicked();
                if app.pending_unsaved.is_some() {
                    app.unsaved_window(ui.ctx(), screen);
                }
            }).drop_without_applying_deltas();
            clicked
        };
        let click = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        }];
        frame(&mut app, vec![]);
        frame(&mut app, click(true));
        assert!(frame(&mut app, click(false)));

        app.pending_unsaved = Some(PendingUnsaved::New);
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        frame(&mut app, click(true));
        assert!(!frame(&mut app, click(false)));
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::New));
    }

    #[test]
    fn dirty_os_close_waits_for_save_discard_or_cancel() {
        let dir = unsaved_test_dir("close");
        let mut app = headless_app();
        app.settings_load_failed = true;
        let ctx = app.egui_ctx.clone();
        assert!(!app.handle_close_request(&ctx, true));
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        assert!(!app.handle_close_request(&ctx, false));
        let mut input = egui::RawInput::default();
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
        let output = ctx.run_logic(&input, |ctx| {
            eframe::App::logic(&mut app, ctx, &mut eframe::Frame::_new_kittest());
        });
        assert!(output.viewport_commands[&egui::ViewportId::ROOT].contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(app.pending_unsaved, Some(PendingUnsaved::Quit));
        assert!(!app.allow_close);
        app.resolve_unsaved_cancel();
        assert!(app.pending_unsaved.is_none());
        assert!(!app.allow_close);

        assert!(app.handle_close_request(&ctx, true));
        app.resolve_unsaved_save_with(&ctx, false);
        assert!(app.pending_unsaved.is_none());
        assert!(app.is_dirty());
        assert!(!app.allow_close);

        assert!(app.handle_close_request(&ctx, true));
        let saved = app.save_project_to(dir.join("saved.rcut"));
        assert!(saved);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| app.resolve_unsaved_save_with(ui.ctx(), saved));
        assert!(output.viewport_output[&egui::ViewportId::ROOT].commands.contains(&egui::ViewportCommand::Close));
        output.drop_without_applying_deltas();
        assert!(app.pending_unsaved.is_none());
        assert!(!app.is_dirty());
        assert!(app.allow_close);

        let mut app = headless_app();
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        assert!(app.handle_close_request(&ctx, true));
        app.resolve_unsaved_discard(&ctx);
        assert!(app.pending_unsaved.is_none());
        assert!(app.is_dirty());
        assert!(app.allow_close);
        assert!(!app.handle_close_request(&ctx, true));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn undo_and_redo_to_the_saved_revision_do_not_prompt_on_quit() {
        let mut app = headless_app();
        let ctx = app.egui_ctx.clone();
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        assert!(app.is_dirty());
        app.do_undo();
        assert!(!app.is_dirty());
        app.request_quit(&ctx);
        assert!(app.pending_unsaved.is_none());
        assert!(app.allow_close);

        let dir = unsaved_test_dir("undo-redo");
        let mut app = headless_app();
        app.settings_load_failed = true;
        let ctx = app.egui_ctx.clone();
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        assert!(app.save_project_to(dir.join("saved.rcut")));
        app.do_undo();
        assert!(app.is_dirty());
        app.do_redo();
        assert!(!app.is_dirty());
        assert!(!app.handle_close_request(&ctx, true));
        app.request_quit(&ctx);
        assert!(app.pending_unsaved.is_none());
        assert!(app.allow_close);

        app.do_undo();
        app.create_shape(P::new(10.0, 10.0), P::new(15.0, 17.0), false);
        assert!(app.is_dirty(), "a divergent edit must not reuse the saved revision");
        assert!(app.redo.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn undo_history_caps_repeated_bitmap_imports() {
        let mut app = headless_app();
        let png = fixture("gradient_image.png");
        for _ in 0..105 {
            assert!(app.import_unlinked(&png, "png"));
        }
        assert_eq!(app.project.objects.len(), 105);
        assert_eq!(app.undo.len(), 100, "undo snapshots after 105 bitmap imports");
        for remaining in (5..105).rev() {
            app.do_undo();
            assert_eq!(app.project.objects.len(), remaining);
        }
        app.do_undo();
        assert_eq!(app.project.objects.len(), 5);
        for _ in 0..100 {
            app.do_redo();
        }
        assert_eq!(app.project.objects.len(), 105);
        assert_eq!(app.undo.len(), 100);
    }

    #[test]
    fn undo_history_caps_repeated_inkscape_reloads() {
        let mut app = headless_app();
        let svg = fixture("circles_line.svg");
        app.project.linked_file = Some(svg.clone());
        for _ in 0..105 {
            app.reload_link(&svg);
            assert!(matches!(app.message, Some((_, false, _))));
        }
        assert!(app.project.objects.iter().all(|o| o.link_base.is_some()));
        assert_eq!(app.undo.len(), 100, "undo snapshots after 105 linked SVG loads");
        for _ in 0..100 {
            app.do_undo();
        }
        app.do_undo();
        assert!(!app.project.objects.is_empty());
    }

    #[test]
    fn undo_history_survives_failed_import_and_reload() {
        let mut app = headless_app();
        let svg = fixture("circles_line.svg");
        app.project.linked_file = Some(svg.clone());
        app.reload_link(&svg);
        for _ in 0..100 {
            app.checkpoint();
        }
        app.do_undo();
        assert!(!app.project.objects.is_empty());
        let history_state = |app: &App| {
            (serde_json::to_string(&(&app.project, &app.undo, &app.redo)).unwrap(), app.rev, app.sel.clone())
        };
        let before = history_state(&app);
        assert!(!app.import_unlinked(&svg, "png"));
        assert!(matches!(app.message, Some((_, true, _))));
        assert_eq!(history_state(&app), before);

        app.reload_link(&fixture("gradient_image.png"));
        assert!(matches!(app.message, Some((_, true, _))));
        assert_eq!(history_state(&app), before);
    }

    #[test]
    fn malformed_svg_switch_preserves_previous_live_link() {
        let mut app = headless_app();
        app.settings_load_failed = true; // Do not save recent files to disk.
        let svg = fixture("circles_line.svg");
        app.handle_msg(ipc::Msg::Link { watch: svg.clone(), from: svg.clone() });
        assert_eq!(app.project.linked_file.as_ref(), Some(&svg));
        assert!(!app.project.objects.is_empty());
        assert!(app.project.objects.iter().all(|o| o.link_base.is_some()));
        assert!(app.link_seen.is_some());
        assert!(app.is_dirty());

        app.checkpoint();
        app.do_undo();
        app.mark_clean();
        app.link_pending = app.link_seen.map(|(mtime, size)| ((mtime, size + 1), Instant::now()));
        let state = |app: &App| {
            (
                serde_json::to_string(&(&app.project, &app.undo, &app.redo)).unwrap(),
                app.link_seen,
                app.link_pending,
                app.link_checked,
                app.rev,
                app.sel.clone(),
                app.settings.recent_files.clone(),
                app.settings.last_open_dir.clone(),
            )
        };
        let before = state(&app);
        let malformed = fixture("malformed_link.svg");
        app.handle_msg(ipc::Msg::Link { watch: malformed.clone(), from: malformed });

        assert!(matches!(&app.message, Some((message, true, _)) if message.contains("parsing SVG")));
        assert_eq!(app.project.linked_file.as_ref(), Some(&svg));
        assert_eq!(state(&app), before);
        assert!(!app.is_dirty());
    }

    fn prepared_start(start_from: StartFrom) -> (App, Receiver<DevCmd>) {
        let (dev, commands) = std::sync::mpsc::channel();
        let (_, events) = std::sync::mpsc::channel();
        let settings = Settings { start_from, ..Settings::default() };
        let mut app = App::with_device(egui::Context::default(), settings, MaterialStore::default(), dev, events);
        app.machine.apply_event(DevEvent::Connecting(device::SIMULATOR.into()));
        app.machine.apply_event(DevEvent::Connected("Grbl 1.1f".into()));
        app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), mpos: [10.0, 10.0, 0.0], ..device::Status::default() }));
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        app.prepare_motion(MotionAction::Start);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        assert!(app.pending_start.is_some());
        (app, commands)
    }

    fn canvas_frame(app: &mut App, events: Vec<egui::Event>) {
        render_canvas(app, events).drop_without_applying_deltas();
    }

    fn render_canvas(app: &mut App, events: Vec<egui::Event>) -> egui::FullOutput {
        let ctx = app.egui_ctx.clone();
        ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 480.0))),
            events,
            ..Default::default()
        }, |ui| app.canvas(ui))
    }

    #[test]
    fn canvas_preflight_checks_physical_bed_after_zeroing() {
        let mut app = headless_app();
        app.settings.bed_width = 20.0;
        app.settings.start_from = StartFrom::CurrentPosition;
        app.machine.apply_event(DevEvent::Connecting(device::SIMULATOR.into()));
        app.machine.apply_event(DevEvent::Connected("Grbl 1.1f".into()));
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        setup_canvas(&mut app);

        for (mpos_x, work_offset_x, flagged) in [(15.0, 0.0, false), (18.0, 3.0, true), (18.0, 18.0, true)] {
            app.machine.apply_event(DevEvent::Status(device::Status {
                state: "Idle".into(), mpos: [mpos_x, 0.0, 0.0], wco: [work_offset_x, 0.0, 0.0],
                ..device::Status::default()
            }));
            canvas_frame(&mut app, vec![]);
            let (_, report) = app.preflight.as_ref().unwrap();
            assert_eq!(report.out_of_bounds.len(), usize::from(flagged));
        }
    }

    #[test]
    fn canvas_preflight_draws_warnings_selects_objects_and_toggles_from_toolbar() {
        let mut app = headless_app();
        app.settings.bed_width = 15.0;
        app.project.layers.push(Layer::with_mode(1, [0, 0, 0], LayerMode::Line));
        app.cur_layer = Some(1);
        app.create_shape(P::new(14.0, 5.0), P::new(17.0, 8.0), false);
        let bounds_id = app.project.objects[0].id;
        let open_id = app.project.alloc_id();
        app.project.objects.push(Object {
            id: open_id,
            layer: 1,
            transform: Affine::IDENTITY,
            kind: ObjKind::Vector(vec![PathData { pts: vec![P::new(2.0, 2.0), P::new(5.0, 5.0)], closed: false }]),
            nonzero_fill: false,
            link_base: None,
        });
        app.sel.clear();
        app.zoom = 20.0;
        app.origin = Pos2::new(100.0, 400.0);
        app.fitted = true;

        let frame = |app: &mut App, events| {
            let ctx = app.egui_ctx.clone();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 480.0))),
                events,
                ..Default::default()
            }, |ui| {
                app.toolbar(ui);
                app.canvas(ui);
            });
            output.textures_delta.clear();
            output
        };
        let text_pos = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect().center()),
                _ => None,
            })
        };
        let click = |app: &mut App, pos| {
            for pressed in [true, false] {
                frame(app, vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                ]).drop_without_applying_deltas();
            }
        };
        let bounds = i18n::tf("preflight.out_of_bounds", &[("count", "1")]);
        let open = i18n::tf("preflight.open_paths", &[("count", "1")]);
        let toggle = i18n::t("preflight.overlay");
        let off = i18n::t("preflight.off");
        let glow = |output: &egui::FullOutput, color: Color32| output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, Shape::Vec(shapes) if shapes.iter().any(|shape| {
                matches!(shape, Shape::Rect(rect) if rect.fill == color.gamma_multiply(0.12))
            }))
        });
        let red = Color32::from_rgb(220, 45, 45);
        let yellow = Color32::from_rgb(240, 180, 20);
        let away = [egui::Event::PointerMoved(Pos2::new(600.0, 300.0))];
        let shown = frame(&mut app, vec![]);
        assert!(app.show_preflight);
        assert!(!app.preflight_expanded);
        assert!(glow(&shown, red) && !glow(&shown, yellow));
        assert!(shown.shapes.iter().any(|s| matches!(&s.shape, Shape::LineSegment { stroke, .. } if stroke.color == Color32::from_rgb(220, 45, 45))));
        assert_eq!(shown.shapes.iter().filter(|s| matches!(&s.shape, Shape::Circle(circle) if circle.stroke.color == Color32::from_rgb(240, 150, 20))).count(), 2);
        assert!(text_pos(&shown, &bounds).is_none() && text_pos(&shown, &open).is_none());
        let compact_pos = shown.shapes.iter().find_map(|clipped| match &clipped.shape {
            Shape::Text(text) if text.galley.text().starts_with('~') => Some(text.visual_bounding_rect().center()),
            _ => None,
        }).expect("compact burn time is drawn");
        assert!(compact_pos.x > 1500.0 && compact_pos.y > 440.0);

        let hovered = frame(&mut app, vec![egui::Event::PointerMoved(compact_pos)]);
        let open_pos = text_pos(&hovered, &open).expect("hover expands the open-path badge");
        let held = frame(&mut app, vec![egui::Event::PointerMoved(open_pos)]);
        assert!(text_pos(&held, &bounds).is_some(), "hover stays expanded over the details");
        assert!(text_pos(&frame(&mut app, away.to_vec()), &bounds).is_none());
        frame(&mut app, vec![egui::Event::PointerMoved(compact_pos)]).drop_without_applying_deltas();
        click(&mut app, compact_pos);
        assert!(app.preflight_expanded);
        let pinned = frame(&mut app, away.to_vec());
        let bounds_pos = text_pos(&pinned, &bounds).expect("out-of-bounds badge is drawn");
        let open_pos = text_pos(&pinned, &open).expect("open-path badge is drawn");
        assert!(bounds_pos.x > 1300.0 && bounds_pos.y > 410.0);
        click(&mut app, bounds_pos);
        assert_eq!(app.sel, [bounds_id].into_iter().collect());
        click(&mut app, open_pos);
        assert_eq!(app.sel, [open_id].into_iter().collect());

        app.settings.bed_width = 20.0;
        let wider_bed = frame(&mut app, vec![]);
        assert!(text_pos(&wider_bed, &bounds).is_none());
        assert!(text_pos(&wider_bed, &open).is_some());
        assert!(glow(&wider_bed, yellow) && !glow(&wider_bed, red));
        app.settings.bed_width = 15.0;
        frame(&mut app, vec![]).drop_without_applying_deltas();

        click(&mut app, text_pos(&shown, &toggle).expect("toolbar preflight toggle is drawn"));
        assert!(!app.show_preflight);
        let hidden = frame(&mut app, vec![]);
        assert!(text_pos(&hidden, &bounds).is_none() && text_pos(&hidden, &open).is_none());
        assert!(text_pos(&hidden, &off).is_some());
        assert!(!glow(&hidden, red) && !glow(&hidden, yellow));
        assert!(!hidden.shapes.iter().any(|s| matches!(&s.shape, Shape::LineSegment { stroke, .. } if stroke.color == Color32::from_rgb(220, 45, 45))));
        assert!(!hidden.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(circle) if circle.stroke.color == Color32::from_rgb(240, 150, 20))));

        let inline_toggle = |output: &egui::FullOutput| {
            output.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.text() == toggle && text.pos.y > 440.0 => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            }).expect("inline toggle is drawn")
        };
        click(&mut app, inline_toggle(&hidden));
        assert!(app.show_preflight);
        let reenabled = frame(&mut app, vec![]);
        click(&mut app, inline_toggle(&reenabled));
        assert!(!app.show_preflight);
        let disabled = frame(&mut app, vec![]);
        click(&mut app, text_pos(&disabled, &off).unwrap());
        assert!(!app.preflight_expanded);
        let collapsed_off = frame(&mut app, away.to_vec());
        let off_pos = text_pos(&collapsed_off, &off).expect("the disabled pill remains available");
        let hover_off = frame(&mut app, vec![egui::Event::PointerMoved(off_pos)]);
        inline_toggle(&hover_off);

        app.project.layers[0].output = false;
        app.changed();
        click(&mut app, text_pos(&hidden, &toggle).unwrap());
        let ready = frame(&mut app, vec![]);
        assert!(!glow(&ready, red) && !glow(&ready, yellow));
        let ready_pos = text_pos(&ready, "--").expect("empty compact burn time is drawn");
        let ready = frame(&mut app, vec![egui::Event::PointerMoved(ready_pos)]);
        assert!(text_pos(&ready, &i18n::t("preflight.ready")).is_some());
        assert!(text_pos(&ready, &i18n::tf("preflight.estimate", &[("time", "--")])).is_some());
    }

    fn canvas_frame_with_modifiers(app: &mut App, mut events: Vec<egui::Event>, modifiers: Modifiers) {
        events.insert(0, egui::Event::ModifiersChanged(modifiers));
        canvas_frame(app, events);
    }

    fn setup_canvas(app: &mut App) {
        app.fitted = true;
        app.zoom = 20.0;
        app.origin = Pos2::new(100.0, 400.0);
        canvas_frame(app, vec![]);
    }

    fn canvas_button(app: &mut App, pos: Pos2, pressed: bool) {
        canvas_button_with_modifiers(app, pos, pressed, Modifiers::NONE);
    }

    fn playback_app() -> App {
        let mut app = headless_app();
        app.settings.bed_width = 120.0;
        app.settings.bed_height = 120.0;
        app.show_preview = true;
        app.preview_rev = app.rev;
        app.preview = Some(Preview {
            segs: vec![Seg { a: P::new(0.0, 0.0), b: P::new(30.0, 30.0), s: Some(500), rapid: false, command: 1, t_end: 100.0 }],
            stats: Stats { seconds: 100.0, ..Default::default() },
            texture: None,
        });
        app
    }

    fn canvas_text_position(output: &egui::FullOutput, label: &str) -> Pos2 {
        fn position(shape: &Shape, label: &str) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect().center()),
                Shape::Vec(shapes) => shapes.iter().find_map(|shape| position(shape, label)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|shape| position(&shape.shape, label))
            .unwrap_or_else(|| panic!("missing canvas label {label:?}"))
    }

    #[test]
    fn canvas_timeline_buttons_speed_and_scrub_control_playback() {
        let mut app = playback_app();
        canvas_frame(&mut app, vec![]);
        let click = |app: &mut App, label: &str| {
            let output = render_canvas(app, vec![]);
            let pos = canvas_text_position(&output, label);
            output.drop_without_applying_deltas();
            canvas_button(app, pos, true);
            canvas_button(app, pos, false);
        };
        click(&mut app, &i18n::t("laser.playback_play"));
        assert!(app.preview_playing);
        assert_eq!(app.preview_t, 0.0, "playing from the end restarts");
        click(&mut app, &i18n::t("laser.playback_pause"));
        assert!(!app.preview_playing);
        assert!(app.preview_t > 0.0);
        click(&mut app, "1x");
        click(&mut app, "25x");
        assert_eq!(app.preview_speed, 25);

        click(&mut app, &i18n::t("laser.playback_play"));
        let output = render_canvas(&mut app, vec![]);
        let elapsed = format!("{} / {}", gcode::fmt_duration(f64::from(app.preview_t) * 100.0), gcode::fmt_duration(100.0));
        let readout = canvas_text_position(&output, &elapsed);
        output.drop_without_applying_deltas();
        let start = Pos2::new(readout.x - 150.0, readout.y);
        canvas_button(&mut app, start, true);
        assert!(!app.preview_playing);
        let progress = app.preview_t;
        let end = start + Vec2::new(45.0, 0.0);
        canvas_frame(&mut app, vec![egui::Event::PointerMoved(end)]);
        assert!(app.preview_t > progress, "the scrubber updates during the drag");
        canvas_button(&mut app, end, false);
        assert!(matches!(app.drag, Drag::None));
        click(&mut app, &i18n::t("laser.playback_rewind"));
        assert_eq!(app.preview_t, 0.0);
        click(&mut app, &i18n::t("laser.playback_play"));
        click(&mut app, &i18n::t("laser.playback_close"));
        assert!(!app.preview_playing && !app.show_preview);
    }

    #[test]
    fn canvas_playback_shortcut_respects_focus_and_empty_or_stale_preview() {
        let mut app = playback_app();
        let ctx = app.egui_ctx.clone();
        let frame = |app: &mut App, events, focus_edit| {
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                app.playback_shortcut(ui.ctx());
                if focus_edit {
                    ui.text_edit_singleline(&mut app.console_in).request_focus();
                }
            }).drop_without_applying_deltas();
        };
        let space = |pressed| vec![egui::Event::Key {
            key: Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
        }];
        frame(&mut app, space(true), false);
        assert!(app.preview_playing && app.preview_t == 0.0);
        frame(&mut app, space(false), true);
        frame(&mut app, space(true), true);
        assert!(app.preview_playing, "Space in a focused text edit does not pause");
        app.invalidate_preview();
        assert!(!app.preview_playing);
        frame(&mut app, space(false), false);
        frame(&mut app, space(true), false);
        assert!(!app.preview_playing, "a stale preview cannot play");
        app.preview_rev = app.rev;
        app.preview.as_mut().unwrap().segs.clear();
        frame(&mut app, space(false), false);
        frame(&mut app, space(true), false);
        assert!(!app.preview_playing, "an empty preview cannot play");
    }

    #[test]
    fn canvas_playback_shortcut_leaves_space_for_focused_buttons() {
        let mut app = playback_app();
        let ctx = app.egui_ctx.clone();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.button(i18n::t("laser.playback_close")).request_focus();
        }).drop_without_applying_deltas();
        ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        }, |ui| {
            app.playback_shortcut(ui.ctx());
            if ui.button(i18n::t("laser.playback_close")).clicked() {
                app.close_playback();
            }
        }).drop_without_applying_deltas();
        assert!(!app.show_preview && !app.preview_playing);
    }

    #[test]
    fn canvas_playback_shortcut_does_not_advance_on_start_or_resume_frame() {
        let mut app = playback_app();
        app.preview_speed = 50;
        let ctx = app.egui_ctx.clone();
        let frame = |app: &mut App, time, space: Option<bool>| {
            let events = space.into_iter().map(|pressed| egui::Event::Key {
                key: Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
            }).collect();
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 480.0))),
                time: Some(time),
                events,
                ..Default::default()
            }, |ui| {
                app.playback_shortcut(ui.ctx());
                app.canvas(ui);
            }).drop_without_applying_deltas();
        };
        frame(&mut app, 1.0, None);
        frame(&mut app, 2.0, Some(true));
        assert!(app.preview_playing);
        assert_eq!(app.preview_t, 0.0, "starting at 50x must not use the idle time");
        frame(&mut app, 2.02, Some(false));
        assert!((app.preview_t - 0.01).abs() < 1e-6);
        frame(&mut app, 2.04, Some(true));
        assert!(!app.preview_playing);
        let paused_at = app.preview_t;
        frame(&mut app, 2.06, Some(false));
        frame(&mut app, 3.0, Some(true));
        assert!(app.preview_playing);
        assert_eq!(app.preview_t, paused_at, "resuming must not use the idle time");
        frame(&mut app, 3.02, Some(false));
        assert!((app.preview_t - paused_at - 0.01).abs() < 1e-6);
    }

    #[test]
    fn canvas_timeline_follows_job_progress_and_unlocks_when_stopped() {
        let mut app = playback_app();
        let ctx = app.egui_ctx.clone();
        let (segs, stats) = gcode::interpret(
            "G21\nG90\nG0 X10\nM4 S500\n; comment\nG1 X100 F60\nM5\n",
            &app.settings, MAX_RATE, ACCEL,
        );
        let total = stats.lines;
        let first_move_end = segs[0].t_end;
        let duration = stats.seconds;
        app.preview_t = 0.25;
        app.preview_playing = true;
        app.show_preview = false;
        app.machine.begin_job(JobRun::new("Job", total, duration, None));
        app.begin_live_preview(segs, stats, false);
        assert!(!app.show_preview, "opening the preview remains opt-in");
        assert!(!app.preview_playing);
        assert_eq!(app.preview_seconds(), 0.0);
        app.show_preview = true;

        let event = |app: &mut App, ev| {
            let effect = app.machine.apply_event(ev);
            app.apply_machine_effect(effect);
        };
        event(&mut app, DevEvent::Progress { done: 4, total });
        event(&mut app, DevEvent::Status(device::Status { state: "Hold:0".into(), ..Default::default() }));
        assert_eq!(app.preview_seconds(), first_move_end, "a non-motion command does not move the timeline");
        assert_eq!(app.displayed_preview().unwrap().segs.len(), 2, "use the submitted job, not the editable design");
        canvas_frame(&mut app, vec![]);
        let output = render_canvas(&mut app, vec![]);
        let play = canvas_text_position(&output, &i18n::t("laser.playback_play"));
        let readout = format!("{} / {}", gcode::fmt_duration(first_move_end), gcode::fmt_duration(duration));
        let scrub = canvas_text_position(&output, &readout) - Vec2::new(150.0, 0.0);
        canvas_text_position(&output, &i18n::t("laser.playback_live"));
        output.drop_without_applying_deltas();
        for pos in [play, scrub] {
            canvas_button(&mut app, pos, true);
            canvas_button(&mut app, pos, false);
        }
        let space = |pressed| egui::Event::Key {
            key: Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
        };
        let shortcut = |app: &mut App, pressed| {
            ctx.run_ui(egui::RawInput { events: vec![space(pressed)], ..Default::default() }, |ui| {
                app.playback_shortcut(ui.ctx());
            }).drop_without_applying_deltas();
        };
        shortcut(&mut app, true);
        assert!(!app.preview_playing);
        assert_eq!(app.preview_t, 0.25);
        assert_eq!(app.preview_seconds(), first_move_end);
        event(&mut app, DevEvent::Progress { done: 5, total });
        assert_eq!(app.preview_seconds(), duration);

        event(&mut app, DevEvent::JobFinished { ok: false, msg: "Job stopped".into() });
        assert_eq!(app.preview_seconds(), 25.0, "restore the manual preview position");
        shortcut(&mut app, false);
        shortcut(&mut app, true);
        assert!(app.preview_playing);
    }

    #[test]
    fn canvas_timeline_uses_controller_progress_for_sd_jobs() {
        let mut app = playback_app();
        let (segs, stats) = gcode::interpret("G1 X20 F60", &app.settings, MAX_RATE, ACCEL);
        let duration = stats.seconds;
        app.machine.begin_sd_job(JobRun::new("SD job", 1000, duration, None));
        app.begin_live_preview(segs, stats, true);
        assert_eq!(app.preview_seconds(), 0.0);
        app.machine.apply_event(DevEvent::Progress { done: 250, total: 1000 });
        assert_eq!(app.preview_seconds(), duration * 0.25);
        let effect = app.machine.apply_event(DevEvent::Disconnected(None));
        app.apply_machine_effect(effect);
        assert!(app.live_preview.is_none());
    }

    fn canvas_button_with_modifiers(app: &mut App, pos: Pos2, pressed: bool, modifiers: Modifiers) {
        canvas_frame_with_modifiers(app, vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            },
        ], modifiers);
    }

    fn canvas_secondary_button(app: &mut App, pos: Pos2, pressed: bool, modifiers: Modifiers) {
        canvas_frame(app, vec![
            egui::Event::ModifiersChanged(modifiers),
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers },
        ]);
    }

    fn frame_menu_item(output: &egui::FullOutput) -> Option<Pos2> {
        history_text(output).find(|text| text.galley.text() == "Frame selected")
            .map(|text| text.visual_bounding_rect().center())
    }

    #[test]
    fn canvas_right_click_frames_only_the_selected_objects() {
        for (hit, modifiers, include_first, include_second) in [
            (P::new(3.0, 3.0), Modifiers::NONE, true, false),
            (P::new(9.0, 9.0), Modifiers::NONE, false, true),
            (P::new(9.0, 9.0), Modifiers::SHIFT, true, true),
            (P::new(7.0, 7.0), Modifiers::NONE, true, false),
        ] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            let first = app.project.objects[0].id;
            app.create_shape(P::new(8.0, 8.0), P::new(11.0, 12.0), false);
            let second = app.project.objects[1].id;
            app.sel = BTreeSet::from([first]);
            setup_canvas(&mut app);

            let pos = app.to_screen(hit);
            canvas_secondary_button(&mut app, pos, true, modifiers);
            canvas_secondary_button(&mut app, pos, false, modifiers);
            assert_eq!(app.sel.contains(&first), include_first);
            assert_eq!(app.sel.contains(&second), include_second);
            let output = render_canvas(&mut app, vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
            let item = frame_menu_item(&output).expect("expected a Frame selected menu item");
            output.drop_without_applying_deltas();
            canvas_button(&mut app, item, true);
            canvas_button(&mut app, item, false);

            let Ok(DevCmd::StartJob { name, lines }) = commands.try_recv() else { panic!("expected a selection frame") };
            assert_eq!(name, "frame");
            let min = if include_first { P::new(2.0, 2.0) } else { P::new(8.0, 8.0) };
            let max = if include_second { P::new(11.0, 12.0) } else { P::new(5.0, 7.0) };
            assert_eq!(lines, gcode::frame(&BBox { min, max }, &app.settings, &JobOptions::default()).lines().collect::<Vec<_>>());
            assert!(app.busy());
            let output = render_canvas(&mut app, vec![]);
            assert!(frame_menu_item(&output).is_none());
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn canvas_right_drag_pans_without_opening_the_context_menu() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        setup_canvas(&mut app);
        let original_origin = app.origin;
        let selection = app.sel.clone();
        let start = app.to_screen(P::new(3.0, 3.0));
        let delta = Vec2::new(30.0, 20.0);
        canvas_secondary_button(&mut app, start, true, Modifiers::NONE);
        canvas_frame(&mut app, vec![egui::Event::PointerMoved(start + delta)]);
        canvas_secondary_button(&mut app, start + delta, false, Modifiers::NONE);
        assert_eq!(app.origin, original_origin + delta);
        assert_eq!(app.sel, selection);
        let output = render_canvas(&mut app, vec![]);
        assert!(frame_menu_item(&output).is_none());
        output.drop_without_applying_deltas();
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn selection_frame_rejects_an_empty_or_out_of_bounds_selection() {
        let (mut app, commands) = prepared_start(StartFrom::CurrentPosition);
        app.pending_start = None;
        let selection = std::mem::take(&mut app.sel);
        app.frame_selection();
        assert!(matches!(&app.message, Some((message, true, _)) if message == "Nothing selected to frame"));

        app.sel = selection;
        app.settings.frame_shape = FrameShape::Hull;
        app.settings.bed_width = 20.0;
        app.machine.apply_event(DevEvent::Status(device::Status {
            state: "Idle".into(), mpos: [18.0, 10.0, 0.0], wco: [5.0, 0.0, 0.0], ..device::Status::default()
        }));
        assert!(app.bed_bbox().contains_box(&app.sel_bbox()));
        app.frame_selection();
        assert!(matches!(&app.message, Some((message, true, _)) if message == "Frame outline extends outside the bed area – no frame was sent."));
        assert!(commands.try_recv().is_err());
        assert!(!app.busy());
    }

    #[test]
    fn selection_frame_uses_the_visible_clip_of_an_image_extending_outside_the_bed() {
        use base64::Engine;

        let png = RasterImage::new(1, 1, vec![0]).to_png_bytes().unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
                  <defs><clipPath id="triangle"><path d="M 2 2 H 6 L 2 6 Z"/></clipPath></defs>
                  <g transform="translate(10 20)" clip-path="url(#triangle)">
                    <image width="10" height="10" href="data:image/png;base64,{data}"/>
                  </g>
                </svg>"##
        );
        let clip_bbox = BBox { min: P::new(12.0, 74.0), max: P::new(16.0, 78.0) };
        let clip_hull = [P::new(12.0, 74.0), P::new(16.0, 78.0), P::new(12.0, 78.0), P::new(12.0, 74.0)];
        for shape in [FrameShape::Box, FrameShape::Hull] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.settings.bed_width = 19.0;
            app.settings.bed_height = 100.0;
            app.settings.frame_shape = shape;
            let selected = import::import_svg_str(&mut app.project, &svg, app.settings.curve_tolerance).unwrap();
            assert_eq!(selected.len(), 1);
            app.sel = selected.into_iter().collect();
            assert!(app.sel_bbox().max.x > app.settings.bed_width);
            assert!(app.bed_bbox().contains_box(&clip_bbox));

            app.frame_selection();
            let Ok(DevCmd::StartJob { name, lines }) = commands.try_recv() else {
                panic!("expected a {shape:?} frame of the visible clip: {:?}", app.message);
            };
            let opts = JobOptions::default();
            let expected = match shape {
                FrameShape::Box => gcode::frame(&clip_bbox, &app.settings, &opts),
                FrameShape::Hull => gcode::frame_path(&clip_hull, &app.settings, &opts),
            };
            assert_eq!(name, "frame");
            assert_eq!(lines, expected.lines().collect::<Vec<_>>(), "{shape:?}");
            assert!(app.busy());
        }
    }

    #[test]
    fn canvas_marquee_keeps_the_pending_job_and_preview_revision() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        let id = app.project.objects[0].id;
        app.sel.clear();
        app.show_preview = true;
        setup_canvas(&mut app);
        let rev = app.rev;
        let undo_len = app.undo.len();
        let start = app.to_screen(P::new(0.0, 0.0));
        let end = app.to_screen(P::new(8.0, 10.0));
        canvas_button(&mut app, start, true);
        canvas_frame(&mut app, vec![egui::Event::PointerMoved(end)]);
        assert!(matches!(app.drag, Drag::Rubber { .. }));
        canvas_button(&mut app, end, false);

        assert_eq!(app.sel, BTreeSet::from([id]));
        assert_eq!(app.undo.len(), undo_len);
        assert_eq!(app.rev, rev, "marquee selection is not a document change");
        let preview = app.preview_task.take().unwrap();
        assert_eq!(preview.rev, rev);
        assert!(matches!(preview.wait(app.rev), Poll::Done(_)));
        let pending = app.pending_start.take().unwrap();
        app.start_job(pending);
        assert!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })));
    }

    #[test]
    fn canvas_move_and_scale_invalidate_pending_jobs() {
        for (from, to, scale) in [
            (P::new(3.5, 4.5), P::new(6.5, 7.5), false),
            (P::new(5.0, 7.0), P::new(8.0, 12.0), true),
        ] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.mark_clean();
            setup_canvas(&mut app);
            let rev = app.rev;
            let undo_len = app.undo.len();
            let start = app.to_screen(from);
            let middle = app.to_screen(P::new((from.x + to.x) * 0.5, (from.y + to.y) * 0.5));
            let end = app.to_screen(to);
            canvas_button(&mut app, start, true);
            canvas_frame(&mut app, vec![egui::Event::PointerMoved(middle)]);
            if scale {
                assert!(matches!(app.drag, Drag::Scale { .. }));
            } else {
                assert!(matches!(app.drag, Drag::Move { .. }));
            }
            let intermediate = app.project.objects[0].transform;
            assert_ne!(intermediate, Affine::IDENTITY);
            assert!(app.rev > rev, "geometry edits must invalidate jobs while dragging");
            assert!(app.is_dirty());
            let drag_rev = app.rev;
            canvas_frame(&mut app, vec![egui::Event::PointerMoved(end)]);
            assert_ne!(app.project.objects[0].transform, intermediate);
            assert!(app.rev > drag_rev, "each actual geometry edit invalidates older jobs");
            let edited_rev = app.rev;
            canvas_frame(&mut app, vec![]);
            assert_eq!(app.rev, edited_rev, "a stationary pointer does not edit the transform");
            canvas_button(&mut app, end, false);
            assert_eq!(app.rev, edited_rev, "releasing the pointer does not edit the transform");
            assert_eq!(app.undo.len(), undo_len + 1);
            let pending = app.pending_start.take().unwrap();
            app.start_job(pending);
            assert!(commands.try_recv().is_err(), "sent G-code for the old geometry");
            app.do_undo();
            assert_eq!(app.project.objects[0].transform, Affine::IDENTITY);
            assert!(!app.is_dirty());
        }
    }

    #[test]
    fn canvas_snapped_move_that_keeps_the_transform_does_not_change_revision() {
        let (mut app, _) = prepared_start(StartFrom::Absolute);
        app.mark_clean();
        app.settings.snap_grid = true;
        setup_canvas(&mut app);
        let rev = app.rev;
        let undo_len = app.undo.len();
        let start = app.to_screen(P::new(3.5, 4.5));
        let end = start + Vec2::new(8.0, 0.0);
        canvas_button(&mut app, start, true);
        canvas_frame(&mut app, vec![egui::Event::PointerMoved(end)]);
        assert!(matches!(app.drag, Drag::Move { .. }));
        canvas_button(&mut app, end, false);

        assert_eq!(app.project.objects[0].transform, Affine::IDENTITY);
        assert_eq!(app.rev, rev);
        assert_eq!(app.undo.len(), undo_len);
        assert!(!app.is_dirty());
    }

    #[test]
    fn snap_grid_respects_ctrl_alt_and_grid_size() {
        let mut app = headless_app();
        assert_eq!(app.snap_grid(false, false), None);
        assert_eq!(app.snap_grid(true, false), Some(1.0));
        assert_eq!(app.snap_grid(true, true), None);
        app.settings.snap_grid = true;
        assert_eq!(app.snap_grid(false, false), Some(1.0));
        assert_eq!(app.snap_grid(false, true), None);
        app.settings.snap_size = 0.0;
        assert_eq!(app.snap_grid(true, false), None);
    }

    #[test]
    fn canvas_ctrl_snaps_both_circle_corners_even_when_pressed_mid_drag() {
        let mut app = headless_app();
        app.tool = Tool::Ellipse;
        setup_canvas(&mut app);
        let start = app.to_screen(P::new(2.25, 2.25));
        let middle = app.to_screen(P::new(5.0, 5.0));
        let end = app.to_screen(P::new(14.75, 15.25));
        canvas_button(&mut app, start, true);
        canvas_frame(&mut app, vec![egui::Event::PointerMoved(middle)]);
        assert!(matches!(app.drag, Drag::Create { .. }));
        canvas_frame_with_modifiers(&mut app, vec![egui::Event::PointerMoved(end)], Modifiers::CTRL);
        canvas_button_with_modifiers(&mut app, end, false, Modifiers::CTRL);

        assert_eq!(app.project.objects.len(), 1);
        assert_eq!(app.project.objects[0].bbox(), BBox { min: P::new(2.0, 2.0), max: P::new(15.0, 15.0) });
    }

    #[test]
    fn canvas_shift_draws_a_circle_or_square_with_or_without_snapping() {
        for (tool, modifiers, end, expected) in [
            (Tool::Ellipse, Modifiers::SHIFT, P::new(4.25, 9.75), BBox { min: P::new(4.25, 8.25), max: P::new(8.25, 12.25) }),
            (Tool::Rect, Modifiers::CTRL | Modifiers::SHIFT, P::new(12.25, 8.0), BBox { min: P::new(8.0, 4.0), max: P::new(12.0, 8.0) }),
        ] {
            let mut app = headless_app();
            app.tool = tool;
            setup_canvas(&mut app);
            let start = app.to_screen(P::new(8.25, 8.25));
            let end = app.to_screen(end);
            canvas_button_with_modifiers(&mut app, start, true, modifiers);
            canvas_frame_with_modifiers(&mut app, vec![egui::Event::PointerMoved(end)], modifiers);
            canvas_button_with_modifiers(&mut app, end, false, modifiers);

            assert_eq!(app.project.objects.len(), 1);
            assert_eq!(app.project.objects[0].bbox(), expected);
        }
    }

    #[test]
    fn canvas_ctrl_snaps_move_and_scale_without_the_snap_toggle() {
        for (start, end, scale, expected) in [
            (P::new(3.5, 4.5), P::new(6.75, 8.4), false, BBox { min: P::new(5.0, 6.0), max: P::new(8.0, 11.0) }),
            (P::new(5.0, 7.0), P::new(8.25, 11.8), true, BBox { min: P::new(2.0, 2.0), max: P::new(8.0, 12.0) }),
        ] {
            let mut app = headless_app();
            app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
            setup_canvas(&mut app);
            let start = app.to_screen(start);
            let end = app.to_screen(end);
            canvas_button_with_modifiers(&mut app, start, true, Modifiers::CTRL);
            canvas_frame_with_modifiers(&mut app, vec![egui::Event::PointerMoved(end)], Modifiers::CTRL);
            if scale {
                assert!(matches!(app.drag, Drag::Scale { .. }));
            } else {
                assert!(matches!(app.drag, Drag::Move { .. }));
            }
            canvas_button_with_modifiers(&mut app, end, false, Modifiers::CTRL);

            assert_eq!(app.project.objects[0].bbox(), expected);
        }
    }

    /// A 3 × 5 mm rectangle, selected, and a 4 × 3 mm one to align it with.
    fn two_shapes() -> App {
        let mut app = headless_app();
        app.create_shape(P::new(10.0, 10.0), P::new(14.0, 13.0), false);
        app.create_shape(P::new(2.0, 2.0), P::new(5.0, 7.0), false);
        app.sel = BTreeSet::from([app.project.objects[1].id]);
        setup_canvas(&mut app);
        app
    }

    /// Presses at `from` and drags to `to` without releasing.
    fn canvas_drag(app: &mut App, from: P, to: P, modifiers: Modifiers) {
        let (start, end) = (app.to_screen(from), app.to_screen(to));
        canvas_button_with_modifiers(app, start, true, modifiers);
        canvas_frame_with_modifiers(app, vec![egui::Event::PointerMoved(end)], modifiers);
    }

    fn assert_box(b: BBox, x0: f64, y0: f64, x1: f64, y1: f64) {
        assert!(b.min.dist(P::new(x0, y0)) < 1e-4 && b.max.dist(P::new(x1, y1)) < 1e-4, "{b:?}");
    }

    #[test]
    fn canvas_move_snaps_to_other_objects_and_shows_a_guide() {
        for (modifiers, enabled, snaps) in [(Modifiers::NONE, true, true), (Modifiers::ALT, true, false), (Modifiers::NONE, false, false)] {
            let mut app = two_shapes();
            app.settings.smart_guides = enabled;
            canvas_drag(&mut app, P::new(3.5, 4.5), P::new(8.3, 4.5), modifiers);
            let guides = app.drag_guides();
            let right = if snaps { 10.0 } else { 9.8 };
            assert_box(app.sel_bbox(), right - 3.0, 2.0, right, 7.0);
            if snaps {
                assert_eq!(guides.len(), 1);
                assert!(guides[0].vertical && (guides[0].at - 10.0).abs() < 1e-9);
                assert_eq!((guides[0].from, guides[0].to), (2.0, 13.0));
            }
        }
    }

    #[test]
    fn canvas_move_snaps_centres_to_the_bed() {
        let mut app = two_shapes();
        app.settings.bed_width = 20.0;
        canvas_drag(&mut app, P::new(3.5, 4.5), P::new(9.8, 4.5), Modifiers::NONE);
        assert_box(app.sel_bbox(), 8.5, 2.0, 11.5, 7.0);
    }

    #[test]
    fn canvas_rotate_handle_turns_about_the_centre_in_one_undo_step() {
        for (modifiers, expected) in [(Modifiers::NONE, 90.0), (Modifiers::SHIFT, 90.0)] {
            let mut app = two_shapes();
            let undo = app.undo.len();
            // the handle sits 24 px (1.2 mm) above the top edge
            let to = if modifiers.shift { P::new(0.5, 4.8) } else { P::new(0.5, 4.5) };
            canvas_drag(&mut app, P::new(3.5, 8.2), to, modifiers);
            let Drag::Rotate { turned, .. } = app.drag else { panic!("expected a rotation") };
            assert!((turned - expected).abs() < 1e-3, "{turned}");
            assert_box(app.sel_bbox(), 1.0, 3.0, 6.0, 6.0);
            let end = app.to_screen(to);
            canvas_button_with_modifiers(&mut app, end, false, modifiers);
            assert_eq!(app.undo.len(), undo + 1);
            app.do_undo();
            assert_box(app.project.objects[1].bbox(), 2.0, 2.0, 5.0, 7.0);
        }
    }

    #[test]
    fn canvas_rotation_locks_to_15_degrees_with_ctrl_and_45_with_ctrl_alt() {
        let ctrl_alt = Modifiers::CTRL | Modifiers::ALT;
        for (pointer, free, fine, coarse) in [(20.0, 20.0, 15.0, 0.0), (70.0, 70.0, 75.0, 90.0), (-130.0, -130.0, -135.0, -135.0), (170.0, 170.0, 165.0, 180.0)] {
            for (modifiers, expected) in [(Modifiers::NONE, free), (Modifiers::CTRL, fine), (ctrl_alt, coarse)] {
                let mut app = two_shapes();
                // the handle starts straight above the centre
                let (sin, cos) = f64::to_radians(90.0 + pointer).sin_cos();
                canvas_drag(&mut app, P::new(3.5, 8.2), P::new(3.5 + 4.0 * cos, 4.5 + 4.0 * sin), modifiers);
                let Drag::Rotate { turned, .. } = app.drag else { panic!("expected a rotation") };
                assert!((turned - expected).abs() < 1e-3, "{pointer}° {modifiers:?}: {turned}");
            }
        }
    }

    #[test]
    fn canvas_edge_handle_scales_one_axis_unless_the_ratio_is_locked() {
        for (lock, modifiers, expected) in [
            (false, Modifiers::NONE, [2.0, 2.0, 8.0, 7.0]),
            (true, Modifiers::NONE, [2.0, -0.5, 8.0, 9.5]),
            (true, Modifiers::SHIFT, [2.0, 2.0, 8.0, 7.0]),
        ] {
            let mut app = two_shapes();
            app.lock_ratio = lock;
            canvas_drag(&mut app, P::new(5.0, 4.5), P::new(8.0, 6.0), modifiers);
            let [x0, y0, x1, y1] = expected;
            assert_box(app.sel_bbox(), x0, y0, x1, y1);
        }
        // shrinking with the ratio locked works from an edge too
        let mut app = two_shapes();
        canvas_drag(&mut app, P::new(5.0, 4.5), P::new(3.5, 4.5), Modifiers::NONE);
        assert_box(app.sel_bbox(), 2.0, 3.25, 3.5, 5.75);
    }

    #[test]
    fn canvas_scale_handle_snaps_to_other_objects() {
        for lock in [false, true] {
            let mut app = two_shapes();
            app.lock_ratio = lock;
            canvas_drag(&mut app, P::new(5.0, 4.5), P::new(9.85, 4.5), Modifiers::NONE);
            assert!((app.sel_bbox().max.x - 10.0).abs() < 1e-9, "{:?}", app.sel_bbox());
            assert!(app.drag_guides().iter().any(|g| g.vertical && (g.at - 10.0).abs() < 1e-9));
        }
    }

    #[test]
    fn small_selections_have_no_edge_handles_and_clicking_the_rotate_handle_keeps_them() {
        let mut app = two_shapes();
        assert_eq!(app.handles().len(), 9);
        let pos = app.handles()[8].1;
        canvas_button(&mut app, pos, true);
        canvas_button(&mut app, pos, false);
        assert_eq!(app.sel.len(), 1);
        app.zoom = 5.0;
        assert_eq!(app.handles().len(), 5);
    }

    #[test]
    fn canvas_locked_corner_scale_ignores_a_guide_on_the_axis_not_driving_it() {
        let mut app = two_shapes();
        app.lock_ratio = true;
        // x asks for 6×; y, near the other rectangle's bottom edge, only for 1.64×
        canvas_drag(&mut app, P::new(5.0, 7.0), P::new(20.0, 10.2), Modifiers::NONE);
        assert_box(app.sel_bbox(), 2.0, 2.0, 20.0, 32.0);
    }

    #[test]
    fn narrow_selections_pick_the_nearest_handle() {
        let mut app = two_shapes();
        // 6 px wide: both side handles are within reach of either one
        app.project.objects[1].transform =
            Affine::scale_about(0.1, 1.0, P::new(2.0, 2.0)).then_after(&app.project.objects[1].transform);
        for (handle, pos) in app.handles() {
            if matches!(handle, handles_ui::Handle::Scale { corner, .. } if (corner.y - 4.5).abs() < 1e-6) {
                assert_eq!(app.handle_at(pos), Some(handle));
            }
        }
    }

    #[test]
    fn flat_selections_can_be_moved_by_their_midpoint() {
        for (sx, sy) in [(1.0, 0.0), (0.0, 1.0)] {
            let mut app = two_shapes();
            app.project.objects[1].transform =
                Affine::scale_about(sx, sy, P::new(2.0, 2.0)).then_after(&app.project.objects[1].transform);
            let middle = app.sel_bbox().center();
            assert_eq!(app.handle_at(app.to_screen(middle)), None);
            canvas_drag(&mut app, middle, P::new(middle.x + 20.0, middle.y), Modifiers::ALT);
            assert!(matches!(app.drag, Drag::Move { .. }));
        }
    }

    #[test]
    fn canvas_locked_scale_ignores_a_guide_that_would_drag_the_long_side_back() {
        let mut app = two_shapes();
        app.lock_ratio = true;
        // 3 × 0.5 mm with its top on the other rectangle's bottom edge
        app.project.objects[1].transform = Affine::translate(0.0, 7.5)
            .then_after(&Affine::scale_about(1.0, 0.1, P::new(2.0, 2.0)))
            .then_after(&app.project.objects[1].transform);
        // 3 px up asks for 1.3×; snapping back would undo all of it
        canvas_drag(&mut app, P::new(5.0, 10.0), P::new(5.5, 10.15), Modifiers::NONE);
        assert_box(app.sel_bbox(), 2.0, 9.5, 5.9, 10.15);
        assert!(app.drag_guides().is_empty());
    }

    #[test]
    fn canvas_shape_drag_changes_revision_only_if_it_creates_a_shape() {
        let mut app = headless_app();
        app.tool = Tool::Rect;
        setup_canvas(&mut app);
        let rev = app.rev;
        let start = app.to_screen(P::new(2.0, 2.0));
        for (width, expected_shapes) in [(0.0, 0), (4.0, 1)] {
            let end = app.to_screen(P::new(2.0 + width, 6.0));
            canvas_button(&mut app, start, true);
            canvas_frame(&mut app, vec![egui::Event::PointerMoved(end)]);
            assert!(matches!(app.drag, Drag::Create { .. }));
            canvas_button(&mut app, end, false);
            assert_eq!(app.project.objects.len(), expected_shapes);
            assert_eq!(app.rev, rev + expected_shapes as u64);
        }
    }

    #[test]
    fn start_confirmation_shows_large_cut_layer_planner_notice() {
        let (mut app, _commands) = prepared_start(StartFrom::Absolute);
        let object = &mut app.project.objects[0];
        let layer_id = object.layer;
        let ObjKind::Vector(paths) = &mut object.kind else { unreachable!() };
        let template = paths.pop().unwrap();
        paths.extend((0..4_001).map(|i| {
            let dx = (i % 64) as f64 * 5.0;
            let dy = (i / 64) as f64 * 6.0;
            PathData { pts: template.pts.iter().map(|p| P::new(p.x + dx, p.y + dy)).collect(), closed: true }
        }));
        let layer = app.project.layer_mut(layer_id).unwrap();
        layer.name = "Large cut".into();
        layer.lead_in = 0.5;
        app.changed();
        app.prepare_motion(MotionAction::Start);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);

        let pending = app.pending_start.unwrap();
        assert_eq!(pending.warnings, ["Layer \"Large cut\": skipped lead-in (4001 prepared paths; limit 4000)."]);
    }

    #[test]
    fn start_confirmation_blocks_external_jobs_until_idle() {
        for state in ["Run", "Hold:0", "Jog", "Alarm", ""] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            let pending = app.pending_start.take().unwrap();
            app.machine.apply_event(DevEvent::Status(device::Status { state: state.into(), ..device::Status::default() }));
            assert!(!app.busy(), "{state:?} should not be a RigelCut job");
            app.start_job(pending);
            assert!(commands.try_recv().is_err(), "started a job while reporting {state:?}");
            assert!(!app.busy());
        }
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        let pending = app.pending_start.take().unwrap();
        app.start_job(pending);
        assert!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })));
    }

    #[test]
    fn frame_blocks_external_jobs_until_idle() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        for state in ["Run", "Hold:0"] {
            app.machine.apply_event(DevEvent::Status(device::Status { state: state.into(), ..device::Status::default() }));
            assert!(!app.busy(), "{state} should not be a RigelCut job");
            app.prepare_motion(MotionAction::Frame);
            assert!(app.job_gen.is_none());
            assert!(commands.try_recv().is_err(), "framed while reporting {state}");
            assert!(!app.busy());
        }
        app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), ..device::Status::default() }));
        app.prepare_motion(MotionAction::Frame);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        assert!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { name, .. }) if name == "frame"));
    }

    #[test]
    fn motion_preflight_rechecks_idle_after_generation() {
        for action in [MotionAction::Start, MotionAction::Frame] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.prepare_motion(action);
            let generation = app.job_gen.take().unwrap();
            let result = generation.task.wait(app.rev);
            assert!(matches!(result, Poll::Done(_)));

            app.machine.apply_event(DevEvent::Status(device::Status { state: "Run".into(), ..device::Status::default() }));
            app.finish_job_gen(generation.purpose, result);
            assert!(app.pending_start.is_none());
            assert!(matches!(commands.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            assert!(matches!(&app.message, Some((message, true, _)) if message.contains("wait for the controller to report Idle")));
        }
    }

    #[test]
    fn start_confirmation_rejects_a_design_updated_by_ipc() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/circles_line.svg");
        app.handle_msg(ipc::Msg::Link { watch: from.with_extension("unsaved.svg"), from });
        assert!(app.project.objects.len() > 1);

        let pending = app.pending_start.take().unwrap();
        app.start_job(pending);
        assert!(commands.try_recv().is_err(), "sent stale G-code after IPC changed the design");
        assert!(!app.busy());
    }

    #[test]
    fn wizard_preflight_keeps_framing_laser_off_and_cut_behind_confirmation() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        app.settings.frame_power = 5.0;
        app.prepare_motion_for(MotionAction::Start, true);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        assert!(app.pending_start.take().is_some());
        assert!(commands.try_recv().is_err());

        app.prepare_motion_for(MotionAction::Frame, true);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        let Ok(DevCmd::StartJob { lines, .. }) = commands.try_recv() else { panic!("expected frame command") };
        assert!(lines.iter().any(|line| line == "M5"));
        assert!(!lines.iter().any(|line| line.starts_with("M3") || line.starts_with("M4")));
        assert_eq!(app.settings.frame_power, 5.0);
    }

    #[test]
    fn wizard_preflight_rejects_test_motion_outside_the_bed() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        app.settings.bed_width = 3.0;
        for action in [MotionAction::Start, MotionAction::Frame] {
            app.prepare_motion_for(action, true);
            let generation = app.job_gen.take().unwrap();
            let result = generation.task.wait(app.rev);
            app.finish_job_gen(generation.purpose, result);
            assert!(app.pending_start.is_none());
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn wizard_test_streams_over_wifi_without_changing_normal_sd_uploads() {
        for wizard in [true, false] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.settings.sd_upload = true;
            app.machine.apply_event(DevEvent::Connecting("telnet://laser.local".into()));
            app.machine.apply_event(DevEvent::Connected("Grbl 1.1h".into()));
            app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), ..device::Status::default() }));
            assert!(app.over_wifi());

            app.prepare_motion_for(MotionAction::Start, wizard);
            let generation = app.job_gen.take().unwrap();
            let result = generation.task.wait(app.rev);
            app.finish_job_gen(generation.purpose, result);
            assert!(commands.try_recv().is_err(), "must not dispatch before confirmation");
            let pending = app.pending_start.take().unwrap();
            app.start_job(pending);

            let command = commands.try_recv().unwrap();
            if wizard {
                assert!(matches!(command, DevCmd::StartJob { lines, .. } if !lines.is_empty()));
            } else {
                assert!(matches!(command, DevCmd::UploadAndRun { .. }));
            }
            assert_eq!(app.machine.job().unwrap().log.as_ref().unwrap().connection, if wizard { "WiFi" } else { "SD" });
            assert!(app.settings.sd_upload);
        }
    }

    #[test]
    fn start_confirmation_revalidates_current_position_but_not_absolute_head_position() {
        for (start_from, status, anchor, should_start) in [
            (StartFrom::CurrentPosition, Some([11.0, 10.0, 0.0]), StartAnchor::BottomLeft, false),
            (StartFrom::CurrentPosition, None, StartAnchor::BottomLeft, false),
            (StartFrom::CurrentPosition, Some([10.0, 10.0, 0.0]), StartAnchor::TopRight, false),
            (StartFrom::CurrentPosition, Some([10.0, 10.0, 0.0]), StartAnchor::BottomLeft, true),
            (StartFrom::Absolute, Some([11.0, 10.0, 0.0]), StartAnchor::BottomLeft, true),
        ] {
            let (mut app, commands) = prepared_start(start_from);
            match status {
                Some(mpos) => {
                    app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), mpos, ..device::Status::default() }));
                }
                None => {
                    app.machine.apply_event(DevEvent::Rehandshaking);
                    app.machine.apply_event(DevEvent::Connected("Grbl 1.1f".into()));
                }
            }
            app.settings.start_anchor = anchor;

            let pending = app.pending_start.take().unwrap();
            app.start_job(pending);
            assert_eq!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })), should_start, "position={status:?}, anchor={}", anchor.label());
            assert_eq!(app.busy(), should_start);
        }
    }

    #[test]
    fn start_bounds_include_kerf_and_job_offset() {
        let mut project = Project::default();
        let layer = shape_layer(&mut project, None);
        let pts = vec![P::new(0.5, 5.0), P::new(10.5, 5.0), P::new(10.5, 15.0), P::new(0.5, 15.0), P::new(0.5, 5.0)];
        project.objects.push(Object { id: 1, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts, closed: true }]), nonzero_fill: false, link_base: None });
        let bed = BBox { min: P::default(), max: P::new(20.0, 20.0) };
        for (kerf, offset, mode, output, power, within_bed) in [
            (1.0, P::default(), LayerMode::Line, true, 50.0, Some(false)),
            (1.0, P::new(1.0, 0.0), LayerMode::Line, true, 50.0, Some(true)),
            (-1.0, P::new(-1.0, 0.0), LayerMode::Line, true, 50.0, Some(true)),
            (1.0, P::default(), LayerMode::Line, true, 0.0, Some(false)),
            (1.0, P::default(), LayerMode::Mark, true, 50.0, Some(true)),
            (1.0, P::default(), LayerMode::Line, false, 50.0, None),
        ] {
            project.layers[0].kerf_offset = kerf;
            project.layers[0].mode = mode;
            project.layers[0].output = output;
            project.layers[0].power = power;
            let task = GenTask::spawn(0, project.clone(), Settings::default(), JobOptions { offset }, LIMITS, false, || {});
            let Poll::Done(out) = task.wait(0) else { panic!("expected generated G-code") };
            let placement = JobPlacement { design: project.output_bbox(), offset, work_offset: P::default(), bed: (20.0, 20.0), origin: MachineOrigin::BottomLeft };
            let in_bed = out.stats.motion_bbox.map(|_| placement.preflight(&out.stats).motion_warning(&bed).is_none());
            assert_eq!(in_bed, within_bed, "kerf={kerf}, offset={offset:?}, output={output}, power={power}");
        }
    }

    #[test]
    fn frame_warns_when_kerf_exceeds_the_bed_without_changing_the_outline() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        app.settings.bed_width = 20.0;
        app.settings.bed_height = 20.0;
        app.project.layers[0].kerf_offset = 3.0;
        let design = app.project.output_bbox();
        assert!(app.bed_bbox().contains_box(&design));

        app.prepare_motion(MotionAction::Start);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        let warning = app.pending_start.take().unwrap().warnings.remove(0);

        app.prepare_motion(MotionAction::Frame);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        app.finish_job_gen(generation.purpose, result);
        let Ok(DevCmd::StartJob { name, lines }) = commands.try_recv() else { panic!("expected safe frame") };
        assert_eq!(name, "frame");
        assert_eq!(lines, gcode::frame(&design, &app.settings, &JobOptions::default()).lines().collect::<Vec<_>>());
        assert_eq!(app.message.as_ref().map(|(s, _, _)| s), Some(&warning));
    }

    #[test]
    fn frame_rejects_an_outline_outside_the_bed_even_when_cut_motion_fits() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        app.settings.machine_origin = MachineOrigin::TopRight;
        app.settings.frame_shape = FrameShape::Hull;
        app.project.objects[0].transform = Affine::translate(-2.5, 0.0);
        app.project.layers[0].kerf_offset = -1.0;
        let placement = app.job_placement(app.project.output_bbox()).unwrap();
        assert!(placement.placed_design().max.x > app.settings.bed_width);

        app.prepare_motion(MotionAction::Frame);
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        let Poll::Done(out) = &result else { panic!("expected generated G-code") };
        assert!(app.bed_bbox().contains_box(&out.stats.motion_bbox.unwrap()));
        app.finish_job_gen(generation.purpose, result);
        assert!(commands.try_recv().is_err());
        assert!(matches!(&app.message, Some((message, true, _)) if message.contains("Frame outline extends outside")));
    }

    #[test]
    fn cancelled_frame_preflight_never_dispatches_motion() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        app.prepare_motion(MotionAction::Frame);
        app.cancel_frame_preflight();
        let generation = app.job_gen.take().unwrap();
        let result = generation.task.wait(app.rev);
        assert!(matches!(result, Poll::Cancelled));
        app.finish_job_gen(generation.purpose, result);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn motion_preflight_compares_to_the_bed_in_work_coordinates() {
        for (shift, fits) in [(-5.0, true), (12.0, false)] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.settings.bed_width = 20.0;
            app.project.objects[0].transform = Affine::translate(shift, 0.0);
            app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), wco: [5.0, 0.0, 0.0], ..device::Status::default() }));

            for action in [MotionAction::Start, MotionAction::Frame] {
                app.prepare_motion(action);
                let generation = app.job_gen.take().unwrap();
                let result = generation.task.wait(app.rev);
                app.finish_job_gen(generation.purpose, result);
            }
            assert_eq!(app.pending_start.unwrap().warnings.is_empty(), fits);
            assert_eq!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })), fits);
        }
    }

    #[test]
    fn cancel_click_wins_over_a_ready_frame() {
        let (mut app, commands) = prepared_start(StartFrom::Absolute);
        app.pending_start = None;
        let placement = app.job_placement(app.project.output_bbox()).unwrap();
        let (completed, ready) = std::sync::mpsc::channel();
        let mut task = GenTask::spawn(app.rev, app.project.clone(), app.settings.clone(), JobOptions::default(), LIMITS, false, move || {
            let _ = completed.send(());
        });
        ready.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        task.started = Instant::now() - GEN_BAR_DELAY - std::time::Duration::from_millis(1);
        app.job_gen = Some(JobGen { task, purpose: JobPurpose::Motion { action: MotionAction::Frame, placement } });

        let ctx = app.egui_ctx.clone();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 720.0))),
            events,
            ..Default::default()
        };
        ctx.run_pass(input(vec![]), |ctx| app.gen_progress_window(ctx)).drop_without_applying_deltas();
        let output = ctx.run_pass(input(vec![]), |ctx| app.gen_progress_window(ctx));
        let pos = history_text(&output).find(|text| text.galley.text() == "Cancel").unwrap().visual_bounding_rect().center();
        output.drop_without_applying_deltas();
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        ctx.run_pass(input(vec![egui::Event::PointerMoved(pos), pointer(true)]), |ctx| app.gen_progress_window(ctx))
            .drop_without_applying_deltas();
        ctx.run_pass(input(vec![pointer(false)]), |ctx| app.update_generation(ctx)).drop_without_applying_deltas();
        assert!(app.job_gen.is_none());
        assert!(commands.try_recv().is_err());
        assert!(matches!(&app.message, Some((message, false, _)) if message == "Preparing frame cancelled"));
    }

    #[test]
    fn work_origin_commands_cancel_frame_preflight_before_status_changes() {
        for (at_head, command) in [(true, "G10 L20 P1 X0 Y0"), (false, "G10 L2 P1 X0 Y0")] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.prepare_motion(MotionAction::Frame);
            app.set_work_origin(at_head);

            let generation = app.job_gen.take().unwrap();
            let result = generation.task.wait(app.rev);
            assert!(matches!(result, Poll::Cancelled));
            app.finish_job_gen(generation.purpose, result);
            assert!(matches!(commands.try_recv(), Ok(DevCmd::Line(line)) if line == command));
            assert!(matches!(commands.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        }
    }

    #[test]
    fn frame_bed_edge_uses_the_precision_of_emitted_coordinates() {
        for (shift, fits) in [(-2.0004, true), (-2.0006, false)] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.project.objects[0].transform = Affine::translate(shift, 0.0);
            assert!(app.project.output_bbox().min.x < 0.0);

            app.prepare_motion(MotionAction::Frame);
            let generation = app.job_gen.take().unwrap();
            let result = generation.task.wait(app.rev);
            app.finish_job_gen(generation.purpose, result);
            match commands.try_recv() {
                Ok(DevCmd::StartJob { lines, .. }) if fits => assert!(lines.iter().any(|line| line == "G0 X0 Y2")),
                Err(std::sync::mpsc::TryRecvError::Empty) if !fits => {}
                other => panic!("unexpected frame result for shift {shift}: {other:?}"),
            }
        }
    }

    #[test]
    fn fractional_work_offset_does_not_reject_an_emitted_bed_edge() {
        for (shift, fits) in [(15.001, true), (15.002, false)] {
            let (mut app, commands) = prepared_start(StartFrom::Absolute);
            app.pending_start = None;
            app.settings.bed_width = 20.002;
            app.project.objects[0].transform = Affine::translate(shift, 0.0);
            app.machine.apply_event(DevEvent::Status(device::Status { state: "Idle".into(), wco: [0.001, 0.0, 0.0], ..device::Status::default() }));

            for action in [MotionAction::Start, MotionAction::Frame] {
                app.prepare_motion(action);
                let generation = app.job_gen.take().unwrap();
                let result = generation.task.wait(app.rev);
                app.finish_job_gen(generation.purpose, result);
            }
            assert_eq!(app.pending_start.unwrap().warnings.is_empty(), fits);
            assert_eq!(matches!(commands.try_recv(), Ok(DevCmd::StartJob { .. })), fits);
        }
    }

    #[test]
    fn layer_selection_hint_does_not_resize_right_panel() {
        let panel_rect = |has_selection| {
            let ctx = egui::Context::default();
            let mut rect = Rect::NOTHING;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                rect = egui::Panel::right("side").default_size(320.0).min_size(320.0).show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| layer_selection_controls(ui, has_selection));
                }).response.rect;
            }).drop_without_applying_deltas();
            rect
        };

        let selected = panel_rect(true);
        assert!(selected.is_positive());
        assert_eq!(selected, panel_rect(false));
    }

    #[test]
    fn machine_settings_opens_below_top_panel() {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 320.0))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let menu = egui::Panel::top("menu").show(ui, |ui| ui.set_min_height(64.0));
                let below_menu = ui.available_rect_before_wrap();
                let settings = machine_settings_window(below_menu)
                    .show(ui.ctx(), |ui| {
                        ui.add_space(400.0);
                        ui.label("Save");
                    })
                    .unwrap();
                assert!(settings.response.rect.top() >= menu.response.rect.bottom());
                assert!(settings.response.rect.bottom() <= below_menu.bottom());
            }).drop_without_applying_deltas();
        }
    }

    #[test]
    fn oversized_material_test_replacement_preserves_saved_linked_design() {
        let mut app = headless_app();
        app.settings_load_failed = true; // Keep recent-file updates out of the user config.
        let svg = fixture("circles_line.svg");
        app.link_file(svg.clone(), svg);
        assert!(!app.project.objects.is_empty());

        let path = std::env::temp_dir().join(format!(
            "rigelcut-material-test-replace-{}.{}",
            std::process::id(),
            Project::EXTENSION
        ));
        app.project.save(&path).unwrap();
        app.mark_clean();
        app.open_any(path.clone());
        let link_seen = app.link_seen;
        assert!(link_seen.is_some());
        assert_eq!(app.project_path.as_ref(), Some(&path));
        let before = serde_json::to_vec(&app.project).unwrap();

        app.test_clear = true;
        app.test_autoplace = false;
        app.settings.bed_width = app.test.size().0 / 2.0;
        app.add_test_to_design();
        std::fs::remove_file(&path).unwrap();

        let (message, is_error, _) = app.message.as_ref().unwrap();
        assert!(*is_error && message.contains("does not fit"), "{message}");
        assert_eq!((&app.project_path, app.link_seen), (&Some(path), link_seen));
        assert_eq!(serde_json::to_vec(&app.project).unwrap(), before);
        assert!(!app.is_dirty());
    }

    #[test]
    fn material_test_opens_below_top_panel() {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 320.0))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let menu = egui::Panel::top("menu").show(ui, |ui| ui.set_min_height(64.0));
                let below_menu = ui.available_rect_before_wrap();
                let material_test = material_test_window(below_menu)
                    .show(ui.ctx(), |ui| {
                        ui.add_space(400.0);
                        ui.label("Add to design");
                    })
                    .unwrap();
                assert!(material_test.response.rect.top() >= menu.response.rect.bottom());
                assert!(material_test.response.rect.bottom() <= below_menu.bottom());
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn svg_fill_does_not_reuse_a_drawn_line_layer() {
        let mut project = Project::default();
        let line = shape_layer(&mut project, None);
        let json = serde_json::to_string(&project).unwrap();
        let mut project = serde_json::from_str::<Project>(&json).unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50">
            <rect width="10" height="10" fill="black"/>
        </svg>"#;
        import::import_svg_str(&mut project, svg, 0.01).unwrap();

        let fill = project.objects[0].layer;
        assert_ne!(fill, line);
        assert_eq!(project.layer(fill).unwrap().mode, LayerMode::Fill);
    }

    #[test]
    fn drawn_shape_uses_active_fill_layer() {
        let mut project = Project::default();
        let color = [255, 0, 0];
        project.layer_for_color(color, LayerMode::Line);
        let fill = project.layer_for_color(color, LayerMode::Fill);

        assert_eq!(shape_layer(&mut project, Some(fill)), fill);
        assert_eq!(project.layers.len(), 2);
    }

    #[test]
    fn exit_during_job_logs_disconnected_not_stopped() {
        let dir = std::env::temp_dir().join(format!("fluidfire-exit-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log_path = dir.join("jobs.jsonl");
        let (tx, rx) = std::sync::mpsc::channel();
        let (_ev_tx, ev_rx) = std::sync::mpsc::channel();
        let job = JobRun {
            name: "Job".into(),
            done: 10,
            total: 100,
            started: Instant::now(),
            estimate: 30.0,
            log: Some(JobStart::new(&Project::default(), "box.svg".into(), "USB", 30.0)),
        };

        finish_job_on_exit(Some(job), &ev_rx, Some(&log_path), &tx);

        assert!(matches!(rx.try_recv(), Ok(DevCmd::Disconnect)));
        let rows = joblog::read_all(&log_path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].result, "disconnected");

        // Exiting after a confirmed stop (no active job) writes no second record.
        finish_job_on_exit(None, &ev_rx, Some(&log_path), &tx);
        assert!(matches!(rx.try_recv(), Ok(DevCmd::Disconnect)));
        assert_eq!(joblog::read_all(&log_path).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_preserves_queued_confirmed_stop() {
        let dir = std::env::temp_dir().join(format!("fluidfire-exit-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log_path = dir.join("jobs.jsonl");
        let (tx, rx) = std::sync::mpsc::channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        ev_tx.send(DevEvent::JobFinished { ok: false, msg: "Job stopped".into() }).unwrap();
        let job = JobRun {
            name: "Job".into(),
            done: 10,
            total: 100,
            started: Instant::now(),
            estimate: 30.0,
            log: Some(JobStart::new(&Project::default(), "box.svg".into(), "USB", 30.0)),
        };

        finish_job_on_exit(Some(job), &ev_rx, Some(&log_path), &tx);

        assert!(matches!(rx.try_recv(), Ok(DevCmd::Disconnect)));
        let rows = joblog::read_all(&log_path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].result, "stopped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn layers_frame(app: &mut App, events: Vec<egui::Event>) -> Vec<(String, Rect)> {
        let ctx = app.egui_ctx.clone();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 900.0))),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    app.layers_panel(ui, 900.0);
                });
            },
        );
        let mut texts = Vec::new();
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts);
        }
        output.drop_without_applying_deltas();
        texts
    }

    fn click_layers(app: &mut App, pos: Pos2) {
        let btn = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        layers_frame(app, vec![egui::Event::PointerMoved(pos)]);
        layers_frame(app, vec![btn(true)]);
        layers_frame(app, vec![btn(false)]);
        layers_frame(app, vec![]);
    }

    fn find_text(texts: &[(String, Rect)], needle: &str) -> Rect {
        texts
            .iter()
            .find(|(t, _)| t == needle)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("text {needle:?} not found in {texts:?}"))
    }

    #[test]
    fn advanced_layer_settings_start_collapsed_and_toggle_per_layer() {
        let mut app = headless_app();
        app.egui_ctx.global_style_mut(|style| style.animation_time = 0.0);
        let has_text = |texts: &[(String, Rect)], label| texts.iter().any(|(text, _)| text == label);
        assert!(!has_text(&layers_frame(&mut app, vec![]), "Advanced"));

        let cut = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        let image = app.project.layer_for_color([255, 0, 0], LayerMode::Image);
        app.project.layer_mut(image).unwrap().dither = Dither::Grayscale;
        app.cur_layer = Some(cut);

        layers_frame(&mut app, vec![]);
        let texts = layers_frame(&mut app, vec![]);
        for label in ["Speed", "Max power", "Passes", "Advanced"] {
            assert!(has_text(&texts, label), "{label} should be visible");
        }
        for label in ["Air assist", "Kerf offset", "Lead-in"] {
            assert!(!has_text(&texts, label), "{label} should be collapsed");
        }
        click_layers(&mut app, find_text(&texts, "Advanced").center());
        let texts = layers_frame(&mut app, vec![]);
        for label in ["Air assist", "Kerf offset", "Lead-in"] {
            assert!(has_text(&texts, label), "{label} should be expanded");
        }

        app.cur_layer = Some(image);
        let texts = layers_frame(&mut app, vec![]);
        for label in ["Min power", "Overscan", "Dither"] {
            assert!(!has_text(&texts, label), "{label} should be collapsed on the image layer");
        }
        click_layers(&mut app, find_text(&texts, "Advanced").center());
        let texts = layers_frame(&mut app, vec![]);
        for label in ["Min power", "Overscan", "Dither"] {
            assert!(has_text(&texts, label), "{label} should be expanded on the image layer");
        }
        click_layers(&mut app, find_text(&texts, "Advanced").center());
        let texts = layers_frame(&mut app, vec![]);
        assert!(!has_text(&texts, "Dither"));

        app.cur_layer = Some(cut);
        assert!(has_text(&layers_frame(&mut app, vec![]), "Kerf offset"));
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());

        app.run_transition(&app.egui_ctx.clone(), PendingUnsaved::New);
        let new_cut = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        assert_eq!(new_cut, cut);
        let texts = layers_frame(&mut app, vec![]);
        assert!(has_text(&texts, "Advanced"));
        assert!(!has_text(&texts, "Kerf offset"));
    }

    #[test]
    fn layer_slider_drag_coalesces_into_single_undo_step() {
        let mut app = headless_app();
        let lid = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        app.cur_layer = Some(lid);
        app.project.layer_mut(lid).unwrap().power = 80.0;
        app.mark_clean();

        // Warm up layout so the Grid column widths settle.
        layers_frame(&mut app, vec![]);
        let texts = layers_frame(&mut app, vec![]);
        let power_label = find_text(&texts, "Max power");
        let y = power_label.center().y;
        let x0 = power_label.right() + 60.0;
        let x1 = power_label.right() + 45.0;
        let x2 = power_label.right() + 30.0;
        let x3 = power_label.right() + 20.0;
        let btn = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };

        layers_frame(&mut app, vec![egui::Event::PointerMoved(Pos2::new(x0, y))]);
        layers_frame(&mut app, vec![btn(Pos2::new(x0, y), true)]);
        let after_down = app.project.layer(lid).unwrap().power;
        layers_frame(&mut app, vec![egui::Event::PointerMoved(Pos2::new(x1, y))]);
        let after_move1 = app.project.layer(lid).unwrap().power;
        // Stationary frame mid-drag must keep coalescing active.
        layers_frame(&mut app, vec![]);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(Pos2::new(x2, y))]);
        // Move and release in the same frame so the release frame itself edits power.
        layers_frame(&mut app, vec![egui::Event::PointerMoved(Pos2::new(x3, y)), btn(Pos2::new(x3, y), false)]);
        layers_frame(&mut app, vec![]);

        let dragged = app.project.layer(lid).unwrap().power;
        assert_ne!(after_down, 80.0, "slider press should edit power");
        assert!(dragged < after_move1 && after_move1 < after_down, "drag moved power across frames: {after_down} -> {after_move1} -> {dragged}");
        assert_eq!(app.undo.len(), 1, "entire slider drag must coalesce into one undo step");
        assert!(app.is_dirty());

        // Starting a second drag after release creates a second undo step.
        layers_frame(&mut app, vec![egui::Event::PointerMoved(Pos2::new(x0, y))]);
        layers_frame(&mut app, vec![btn(Pos2::new(x0, y), true)]);
        layers_frame(&mut app, vec![btn(Pos2::new(x0, y), false)]);
        layers_frame(&mut app, vec![]);
        let second = app.project.layer(lid).unwrap().power;
        assert_ne!(second, dragged);
        assert_eq!(app.undo.len(), 2);

        app.do_undo();
        assert_eq!(app.project.layer(lid).unwrap().power, dragged);
        app.do_undo();
        assert_eq!(app.project.layer(lid).unwrap().power, 80.0);
        assert!(!app.is_dirty());

        app.do_redo();
        assert_eq!(app.project.layer(lid).unwrap().power, dragged);
    }

    #[test]
    fn direct_layer_edits_record_undo_and_coalesce_continuous_controls() {
        let mut app = headless_app();
        app.egui_ctx.global_style_mut(|style| style.animation_time = 0.0);
        let l0 = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        let l1 = app.project.layer_for_color([255, 0, 0], LayerMode::Fill);
        app.cur_layer = Some(l0);
        app.mark_clean();

        layers_frame(&mut app, vec![]);
        let texts = layers_frame(&mut app, vec![]);

        // 1. Speed DragValue multi-frame drag coalesces into 1 undo step.
        let initial_speed = app.project.layer(l0).unwrap().speed;
        let speed_rect = find_text(&texts, &format!("{initial_speed:.0}"));
        let sy = speed_rect.center().y;
        let btn = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let p0 = speed_rect.center();
        let p1 = Pos2::new(p0.x + 15.0, sy);
        let p2 = Pos2::new(p0.x + 35.0, sy);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(p0)]);
        layers_frame(&mut app, vec![btn(p0, true)]);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(p1)]);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(p2)]);
        layers_frame(&mut app, vec![btn(p2, false)]);
        layers_frame(&mut app, vec![]);
        let dragged_speed = app.project.layer(l0).unwrap().speed;
        assert!(dragged_speed > initial_speed);
        assert_eq!(app.undo.len(), 1);

        // 2. Discrete checkbox edit (Air assist) records its own undo step.
        let texts = layers_frame(&mut app, vec![]);
        click_layers(&mut app, find_text(&texts, "Advanced").center());
        let texts = layers_frame(&mut app, vec![]);
        let air_rect = find_text(&texts, "M8");
        let air_before = app.project.layer(l0).unwrap().air_assist;
        click_layers(&mut app, air_rect.center());
        assert_ne!(app.project.layer(l0).unwrap().air_assist, air_before);
        assert_eq!(app.undo.len(), 2);

        // 3. Layer list reorder (▼ on row 0) records its own undo step.
        let texts = layers_frame(&mut app, vec![]);
        let down_rect = find_text(&texts, "▼");
        click_layers(&mut app, down_rect.center());
        assert_eq!(app.project.layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![l1, l0]);
        assert_eq!(app.undo.len(), 3);

        // 4. Layer list mode ComboBox edit records its own undo step.
        let texts = layers_frame(&mut app, vec![]);
        let cut_rect = find_text(&texts, "Cut");
        click_layers(&mut app, cut_rect.center());
        let texts = layers_frame(&mut app, vec![]);
        let mark_rect = find_text(&texts, "Mark");
        click_layers(&mut app, mark_rect.center());
        assert_eq!(app.project.layer(l0).unwrap().mode, LayerMode::Mark);
        assert_eq!(app.undo.len(), 4);

        // 5. Name TextEdit typing coalesces multiple keystrokes into 1 undo step.
        let texts = layers_frame(&mut app, vec![]);
        let old_name = app.project.layer(l0).unwrap().name.clone();
        let name_label = find_text(&texts, "Name");
        click_layers(&mut app, Pos2::new(name_label.right() + 40.0, name_label.center().y));
        layers_frame(&mut app, vec![egui::Event::Text("X".into())]);
        layers_frame(&mut app, vec![egui::Event::Text("Y".into())]);
        layers_frame(&mut app, vec![egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        layers_frame(&mut app, vec![]);
        assert_ne!(app.project.layer(l0).unwrap().name, old_name);
        assert_eq!(app.undo.len(), 5);

        // Unwind every edit cleanly via Undo back to the initial clean state.
        app.do_undo();
        assert_eq!(app.project.layer(l0).unwrap().name, old_name);
        app.do_undo();
        assert_eq!(app.project.layer(l0).unwrap().mode, LayerMode::Line);
        app.do_undo();
        assert_eq!(app.project.layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![l0, l1]);
        app.do_undo();
        assert_eq!(app.project.layer(l0).unwrap().air_assist, air_before);
        app.do_undo();
        assert_eq!(app.project.layer(l0).unwrap().speed, initial_speed);
        assert!(!app.is_dirty());
    }

    #[test]
    fn out_of_range_layer_values_do_not_auto_clamp_or_trap_undo() {
        let mut app = headless_app();
        let lid = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        app.cur_layer = Some(lid);
        app.project.layer_mut(lid).unwrap().passes = 60;
        app.mark_clean();

        // Rendering a layer with passes > 50 must neither mutate it nor record an Undo entry.
        layers_frame(&mut app, vec![]);
        layers_frame(&mut app, vec![]);
        assert_eq!(app.project.layer(lid).unwrap().passes, 60);
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());
    }

    #[test]
    fn slider_rail_click_after_typing_records_separate_undo_step() {
        let mut app = headless_app();
        let lid = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        app.cur_layer = Some(lid);
        app.project.layer_mut(lid).unwrap().power = 80.0;
        app.mark_clean();

        layers_frame(&mut app, vec![]);
        let texts = layers_frame(&mut app, vec![]);
        let power_label = find_text(&texts, "Max power");
        let power_val = find_text(&texts, "80");

        // 1. Click the slider's number field and type "50" without leaving focus.
        click_layers(&mut app, power_val.center());
        layers_frame(&mut app, vec![egui::Event::Text("50".into())]);
        assert_eq!(app.project.layer(lid).unwrap().power, 50.0);
        assert_eq!(app.undo.len(), 1);

        // 2. Click directly on the slider rail while the number field is still focused,
        //    drag, and move+release in the same frame so the release frame itself edits power
        //    while the embedded DragValue still holds focus.
        let y = power_label.center().y;
        let rail0 = Pos2::new(power_label.right() + 25.0, y);
        let rail1 = Pos2::new(power_label.right() + 18.0, y);
        let rail2 = Pos2::new(power_label.right() + 12.0, y);
        let btn = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        layers_frame(&mut app, vec![egui::Event::PointerMoved(rail0)]);
        layers_frame(&mut app, vec![btn(rail0, true)]);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(rail1)]);
        layers_frame(&mut app, vec![egui::Event::PointerMoved(rail2), btn(rail2, false)]);
        layers_frame(&mut app, vec![]);

        let after_rail = app.project.layer(lid).unwrap().power;
        assert_ne!(after_rail, 50.0);
        assert_eq!(app.undo.len(), 2, "rail drag after typing must be its own Undo step");

        // Undo #1 restores the typed 50%, Undo #2 restores the original 80%.
        app.do_undo();
        assert_eq!(app.project.layer(lid).unwrap().power, 50.0);
        app.do_undo();
        assert_eq!(app.project.layer(lid).unwrap().power, 80.0);
        assert!(!app.is_dirty());
    }

    #[test]
    fn arrow_keys_at_layer_limits_respect_range_and_skip_noop_undo() {
        let mut app = headless_app();
        let lid = app.project.layer_for_color([0, 0, 0], LayerMode::Line);
        app.cur_layer = Some(lid);
        app.project.layer_mut(lid).unwrap().passes = 50;
        app.project.layer_mut(lid).unwrap().power = 100.0;
        app.mark_clean();

        layers_frame(&mut app, vec![]);
        let texts = layers_frame(&mut app, vec![]);
        let passes_val = find_text(&texts, "50");

        let key = |k| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        // Focus Passes at its upper limit (50) and press ArrowUp, then Escape.
        click_layers(&mut app, passes_val.center());
        layers_frame(&mut app, vec![key(egui::Key::ArrowUp)]);
        assert_eq!(app.project.layer(lid).unwrap().passes, 50, "ArrowUp must not exceed passes range 1..=50");
        assert!(app.undo.is_empty(), "clamped no-op ArrowUp must not push an Undo step");
        layers_frame(&mut app, vec![key(egui::Key::Escape)]);
        assert_eq!(app.project.layer(lid).unwrap().passes, 50);

        // Same check on Slider's embedded DragValue at upper limit (100%).
        let texts = layers_frame(&mut app, vec![]);
        let power_val = find_text(&texts, "100.0");
        click_layers(&mut app, power_val.center());
        layers_frame(&mut app, vec![key(egui::Key::ArrowUp)]);
        assert_eq!(app.project.layer(lid).unwrap().power, 100.0, "ArrowUp must not exceed power range 0..=100");
        assert!(app.undo.is_empty());
        assert!(!app.is_dirty());
    }

    fn workspace_frame(app: &mut App, events: Vec<egui::Event>) -> (Rect, Vec<(String, Rect)>) {
        let mut canvas_rect = Rect::NOTHING;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0))),
            events,
            ..Default::default()
        };
        let out = app.egui_ctx.clone().run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            app.shortcuts(&ctx);
            egui::Panel::top("menu").show(ui, |ui| {
                app.menu_bar(ui);
                if !app.settings.minimal_chrome {
                    app.toolbar(ui);
                }
            });
            if !app.settings.minimal_chrome {
                egui::Panel::bottom("palette").show(ui, |ui| {
                    app.palette(ui);
                });
            }
            app.sync_cur_layer();
            if app.chrome_sidebar_visible() {
                egui::Panel::right("side").default_size(400.0).min_size(320.0).show(ui, |ui| {
                    let panel_h = ui.available_height();
                    egui::ScrollArea::vertical().id_salt("side_scroll").auto_shrink([false, false]).show(ui, |ui| {
                        app.layers_panel(ui, panel_h);
                        ui.separator();
                        let (state, color) = app.machine_status_summary(ui.visuals());
                        let arrow = if app.settings.show_machine_panel { "▾" } else { "▸" };
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(false, RichText::new(format!("{arrow} {}", i18n::t("chrome.machine_section"))).strong())
                                .clicked()
                            {
                                app.toggle_machine_panel();
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format!("● {state}")).color(color).small());
                            });
                        });
                        if app.settings.show_machine_panel {
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut app.tab, Tab::Laser, i18n::t("tab.laser"));
                                ui.selectable_value(&mut app.tab, Tab::Move, i18n::t("tab.move"));
                                ui.selectable_value(&mut app.tab, Tab::Console, i18n::t("tab.console"));
                            });
                            ui.separator();
                            match app.tab {
                                Tab::Laser => app.laser_tab(ui),
                                Tab::Move => app.move_tab(ui),
                                Tab::Console => app.console_tab(ui, (panel_h * 0.5).clamp(160.0, 420.0)),
                            }
                        }
                    });
                });
            }
            egui::CentralPanel::no_frame().show(ui, |ui| {
                canvas_rect = ui.available_rect_before_wrap();
                app.canvas(ui);
            });
            app.canvas_overlays(&ctx, canvas_rect);
        });
        let mut texts = Vec::new();
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        for cs in &out.shapes {
            collect(&cs.shape, &mut texts);
        }
        out.drop_without_applying_deltas();
        (canvas_rect, texts)
    }

    fn click_workspace(app: &mut App, pos: Pos2) -> (Rect, Vec<(String, Rect)>) {
        let btn = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        workspace_frame(app, vec![egui::Event::PointerMoved(pos)]);
        workspace_frame(app, vec![btn(true)]);
        workspace_frame(app, vec![btn(false)]);
        workspace_frame(app, vec![])
    }

    #[test]
    fn chrome_settings_default_and_backward_compatible() {
        let legacy: Settings = serde_json::from_str("{}").expect("empty settings JSON should deserialize");
        assert!(!legacy.minimal_chrome);
        assert!(legacy.show_sidebar);
        assert!(legacy.show_machine_panel);

        let custom = Settings {
            minimal_chrome: true,
            show_sidebar: false,
            show_machine_panel: false,
            ..Settings::default()
        };
        let json = serde_json::to_string(&custom).expect("serialize settings");
        let back: Settings = serde_json::from_str(&json).expect("deserialize settings");
        assert!(back.minimal_chrome);
        assert!(!back.show_sidebar);
        assert!(!back.show_machine_panel);
    }

    #[test]
    fn minimal_chrome_and_collapsible_panels_expand_canvas() {
        let mut app = headless_app();
        app.settings_load_failed = true; // avoid writing settings.json during test
        workspace_frame(&mut app, vec![]);
        let (normal_rect, normal_texts) = workspace_frame(&mut app, vec![]);
        assert!(normal_texts.iter().any(|(t, _)| t.contains("Cuts / Layers")));
        assert!(normal_texts.iter().any(|(t, _)| t == "Laser"));

        // Collapsing machine controls hides the Laser/Move/Console tabs while keeping Cuts / Layers.
        app.toggle_machine_panel();
        let (_, collapsed_machine_texts) = workspace_frame(&mut app, vec![]);
        assert!(collapsed_machine_texts.iter().any(|(t, _)| t.contains("Cuts / Layers")));
        assert!(!collapsed_machine_texts.iter().any(|(t, _)| t == "Console"));

        // Sidebar divider handle sits vertically centered on the panel division bar and collapses/expands the sidebar.
        let collapse_handle = normal_texts
            .iter()
            .find(|(t, _)| t == "▸")
            .map(|(_, r)| *r)
            .expect("sidebar collapse handle should be visible on divider");
        assert!(
            (collapse_handle.center().y - normal_rect.center().y).abs() < 6.0,
            "collapse handle should be vertically centered on panel divider: {} vs {}",
            collapse_handle.center().y,
            normal_rect.center().y
        );
        assert!(
            (collapse_handle.right() - normal_rect.right()).abs() < 12.0,
            "collapse handle should sit on the right edge of the canvas divider"
        );

        click_workspace(&mut app, collapse_handle.center());
        assert!(!app.settings.show_sidebar);
        let (no_sidebar_rect, no_sidebar_texts) = workspace_frame(&mut app, vec![]);
        assert!(
            no_sidebar_rect.width() > normal_rect.width() + 300.0,
            "hiding sidebar should widen canvas: {} vs {}",
            no_sidebar_rect.width(),
            normal_rect.width()
        );
        let expand_handle = no_sidebar_texts
            .iter()
            .find(|(t, _)| t == "◂")
            .map(|(_, r)| *r)
            .expect("sidebar expand handle should be visible when collapsed");
        assert!(
            (expand_handle.center().y - no_sidebar_rect.center().y).abs() < 6.0,
            "expand handle should stay vertically centered on the divider edge"
        );

        // Clicking the expand handle restores the sidebar.
        click_workspace(&mut app, expand_handle.center());
        assert!(app.settings.show_sidebar);

        // Ctrl+\ toggles minimal chrome (Canvas focus), expanding canvas vertically too.
        workspace_frame(&mut app, vec![]);
        let ctrl_backslash = egui::Event::Key {
            key: Key::Backslash,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        workspace_frame(&mut app, vec![ctrl_backslash]);
        assert!(app.settings.minimal_chrome);
        let (focus_rect, focus_texts) = workspace_frame(&mut app, vec![]);
        assert!(focus_rect.width() > normal_rect.width() + 300.0);
        assert!(
            focus_rect.height() > normal_rect.height() + 40.0,
            "minimal chrome should reclaim toolbar & palette height: {} vs {}",
            focus_rect.height(),
            normal_rect.height()
        );
        assert!(focus_texts.iter().any(|(t, _)| t.contains("Exit focus")));
        assert!(!focus_texts.iter().any(|(t, _)| t.contains("Cuts / Layers")));
        assert!(!focus_texts.iter().any(|(t, _)| t == "W"), "contextual bar must stay hidden with nothing selected");
    }

    #[test]
    fn minimal_chrome_contextual_bar_tracks_selection_and_layer_popover() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        app.settings.minimal_chrome = true;

        // Add a rectangle on a layer and select it.
        app.create_shape(P::new(50.0, 50.0), P::new(150.0, 120.0), false);
        assert_eq!(app.sel.len(), 1);
        let obj_id = *app.sel.iter().next().unwrap();
        let layer_id = app.project.objects.iter().find(|o| o.id == obj_id).unwrap().layer;

        // Contextual selection bar should appear with layer summary and X/Y/W/H controls.
        workspace_frame(&mut app, vec![]);
        let (_, texts) = workspace_frame(&mut app, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "W"), "contextual bar should show W control");
        let layer_pill = texts
            .iter()
            .find(|(t, _)| t.contains('▾'))
            .map(|(_, r)| *r)
            .expect("layer summary pill should be visible");

        // Clicking the layer pill opens the popover without deselecting the object on the canvas.
        let (_, pop_texts) = click_workspace(&mut app, layer_pill.center());
        assert!(app.chrome.layer_popover, "layer popover should open when pill is clicked");
        assert!(app.sel.contains(&obj_id), "clicking floating bar must not deselect canvas object");
        assert!(pop_texts.iter().any(|(t, _)| t.contains("Layer & colour")));

        // Clicking "Full layer settings…" exits minimal chrome, opens sidebar, and selects that layer.
        let full_btn = find_text(&pop_texts, "Full layer settings…");
        click_workspace(&mut app, full_btn.center());
        assert!(!app.settings.minimal_chrome);
        assert!(app.settings.show_sidebar);
        assert_eq!(app.cur_layer, Some(layer_id));

        // Ctrl+Shift+M from minimal chrome restores sidebar + machine controls.
        app.toggle_minimal_chrome();
        app.settings.show_machine_panel = false;
        assert!(app.settings.minimal_chrome);
        let ctrl_shift_m = egui::Event::Key {
            key: Key::M,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        };
        workspace_frame(&mut app, vec![ctrl_shift_m]);
        assert!(!app.settings.minimal_chrome);
        assert!(app.settings.show_sidebar);
        assert!(app.settings.show_machine_panel);
    }

    #[test]
    fn start_frame_reveals_laser_stop_controls_from_focus_mode() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        app.settings.minimal_chrome = true;
        app.settings.show_sidebar = false;
        app.settings.show_machine_panel = false;
        app.tab = Tab::Console;

        app.start_frame("G0 X0 Y0\nG0 X10 Y10\n");

        assert!(!app.settings.minimal_chrome);
        assert!(app.settings.show_sidebar);
        assert!(app.settings.show_machine_panel);
        assert!(app.tab == Tab::Laser);
    }

    #[test]
    fn create_shape_with_hidden_sidebar_uses_existing_fill_layer() {
        let mut app = headless_app();
        app.settings_load_failed = true;
        app.settings.minimal_chrome = true;
        app.settings.show_sidebar = false;
        let fill_id = app.project.layer_for_color([0, 0, 255], LayerMode::Fill);
        app.cur_layer = None;

        workspace_frame(&mut app, vec![]);
        assert_eq!(app.cur_layer, Some(fill_id));

        // Even without a preceding UI frame, create_shape syncs cur_layer before drawing.
        app.cur_layer = None;
        app.create_shape(P::new(10.0, 10.0), P::new(40.0, 30.0), false);
        assert_eq!(app.project.layers.len(), 1, "should not create an extra Cut layer");
        assert_eq!(app.project.objects.last().map(|o| o.layer), Some(fill_id));
    }
}
