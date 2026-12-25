use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::App;
use crate::pulse;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Preparation,
    SideNear,
    SideFarPulse,
    SideAdjust,
    CentralPulse,
    CentralAdjust,
}

impl Step {
    const ALL: [Self; 6] = [
        Self::Preparation,
        Self::SideNear,
        Self::SideFarPulse,
        Self::SideAdjust,
        Self::CentralPulse,
        Self::CentralAdjust,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Preparation => "Preparation",
            Self::SideNear => "Side mirror — Near pulse (left)",
            Self::SideFarPulse => "Side mirror — Far pulse (right)",
            Self::SideAdjust => "Side mirror — Adjust screws",
            Self::CentralPulse => "Central mirror — Place tape and pulse",
            Self::CentralAdjust => "Central mirror — Adjust and verify",
        }
    }

    fn back(self) -> Option<Self> {
        (self as usize).checked_sub(1).map(|i| Self::ALL[i])
    }

    fn next(self) -> Option<Self> {
        Self::ALL.get(self as usize + 1).copied()
    }

    fn beam_focus(self) -> BeamFocus {
        match self {
            Self::Preparation => BeamFocus::Both,
            Self::SideNear | Self::SideFarPulse | Self::SideAdjust => BeamFocus::Side,
            Self::CentralPulse | Self::CentralAdjust => BeamFocus::Central,
        }
    }

    fn window_height(self) -> f32 {
        match self {
            Self::Preparation => 380.0,
            Self::CentralPulse => 430.0,
            Self::SideNear | Self::SideFarPulse => 570.0,
            Self::SideAdjust => 790.0,
            Self::CentralAdjust => 760.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BeamFocus {
    Both,
    Side,
    Central,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BeamSegment {
    Tube,
    Return,
    Gantry,
    Nozzle,
}

impl BeamSegment {
    const PATH: [Self; 5] = [Self::Tube, Self::Return, Self::Gantry, Self::Nozzle, Self::Nozzle];
}

const BEAM_PATH: [[f32; 3]; 6] = [
    [7.65, 0.0, 1.85],
    [0.0, 0.0, 1.85],
    [0.0, 3.0, 1.85],
    [4.85, 3.0, 1.85],
    [4.85, 3.0, 0.85],
    [4.85, 3.0, 0.0],
];

impl BeamFocus {
    fn highlights(self, mirror: Mirror) -> bool {
        self == Self::Both || self.pulses(mirror)
    }

    fn pulses(self, mirror: Mirror) -> bool {
        matches!(
            (self, mirror),
            (Self::Side, Mirror::Side) | (Self::Central, Mirror::Central)
        )
    }

    fn highlights_segment(self, segment: BeamSegment) -> bool {
        matches!(
            (self, segment),
            (Self::Side, BeamSegment::Gantry) | (Self::Central, BeamSegment::Nozzle)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mirror {
    Side,
    Central,
}

impl Mirror {
    fn offsets(self) -> &'static [Offset] {
        match self {
            Self::Side => &SIDE_OFFSETS,
            Self::Central => &CENTRAL_OFFSETS,
        }
    }

    fn screws(self) -> &'static [&'static str; 3] {
        match self {
            Self::Side => &SIDE_SCREWS,
            Self::Central => &CENTRAL_SCREWS,
        }
    }

    fn screw_positions(self) -> [(f32, f32); 3] {
        match self {
            Self::Side => [(0.26, 38.0), (0.74, 38.0), (0.50, 96.0)],
            Self::Central => [(0.26, 37.0), (0.26, 95.0), (0.74, 66.0)],
        }
    }
}

#[derive(Default)]
pub(super) struct AlignState {
    step: Step,
    side_offset: Option<usize>,
    central_offset: Option<usize>,
    correction_started_at: f64,
}

impl AlignState {
    fn retest_side(&mut self) {
        self.side_offset = None;
        self.step = Step::SideNear;
    }

    fn record_central_verification(&mut self, fired: bool) {
        if fired {
            self.central_offset = None;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Tighten,
    Loosen,
}

impl Turn {
    fn color(self, dark_mode: bool) -> Color32 {
        match (self, dark_mode) {
            (Self::Tighten, true) => Color32::from_rgb(101, 223, 171),
            (Self::Tighten, false) => Color32::from_rgb(15, 115, 79),
            (Self::Loosen, true) => Color32::from_rgb(255, 186, 94),
            (Self::Loosen, false) => Color32::from_rgb(153, 84, 14),
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Tighten => "+",
            Self::Loosen => "−",
        }
    }

    fn direction(self) -> f32 {
        match self {
            Self::Tighten => 1.0,
            Self::Loosen => -1.0,
        }
    }
}

#[derive(Clone, Copy)]
struct CorrectionFrame {
    progress: f32,
}

impl CorrectionFrame {
    const MOTION_SECS: f64 = 1.6;
    const CYCLE_SECS: f64 = 2.55;
    const ALIGNED: Self = Self { progress: 1.0 };

    fn at(elapsed: f64) -> Self {
        let t = (elapsed.max(0.0).rem_euclid(Self::CYCLE_SECS) / Self::MOTION_SECS).min(1.0) as f32;
        Self {
            progress: t * t * (3.0 - 2.0 * t),
        }
    }

    fn dot(self, start: Vec2) -> Vec2 {
        start * (1.0 - self.progress)
    }

    fn aligned(self) -> bool {
        self.progress == 1.0
    }
}

#[derive(Clone, Copy)]
struct Offset {
    label: &'static str,
    direction: [i8; 2],
    instruction: &'static str,
    adjustment: Option<(Turn, &'static [usize])>,
}

impl Offset {
    const fn adjust(label: &'static str, direction: [i8; 2], instruction: &'static str, turn: Turn, screws: &'static [usize]) -> Self {
        Self {
            label,
            direction,
            instruction,
            adjustment: Some((turn, screws)),
        }
    }

    const fn aligned(label: &'static str, instruction: &'static str) -> Self {
        Self {
            label,
            direction: [0, 0],
            instruction,
            adjustment: None,
        }
    }

    fn mark_position(self, center: Pos2, radius: f32) -> Pos2 {
        let [x, y] = self.direction;
        center + vec2(f32::from(x), f32::from(y)).normalized() * (radius * 0.68)
    }
}

const SIDE_SCREWS: [&str; 3] = ["A", "B", "C"];
const SIDE_OFFSETS: [Offset; 9] = [
    Offset::adjust("Below", [0, 1], "Loosen screw C slightly", Turn::Loosen, &[2]),
    Offset::adjust("Above", [0, -1], "Tighten screw C slightly", Turn::Tighten, &[2]),
    Offset::adjust("Upper-rear diagonal", [-1, -1], "Loosen screw A slightly", Turn::Loosen, &[0]),
    Offset::adjust("Upper-front diagonal", [1, -1], "Loosen screw B slightly", Turn::Loosen, &[1]),
    Offset::adjust("Lower-front diagonal", [1, 1], "Tighten screw A slightly", Turn::Tighten, &[0]),
    Offset::adjust("Lower-rear diagonal", [-1, 1], "Tighten screw B slightly", Turn::Tighten, &[1]),
    Offset::adjust("Toward the rear", [-1, 0], "Tighten screws B and C equally", Turn::Tighten, &[1, 2]),
    Offset::adjust("Toward the front", [1, 0], "Tighten screws A and C equally", Turn::Tighten, &[0, 2]),
    Offset::aligned("Overlapping (aligned)", "Ready for central mirror"),
];

const CENTRAL_SCREWS: [&str; 3] = ["Upper-rear", "Upper-front", "Bottom"];
const CENTRAL_OFFSETS: [Offset; 5] = [
    Offset::adjust(
        "Near the right wall",
        [1, 0],
        "Tighten both top screws equally",
        Turn::Tighten,
        &[0, 1],
    ),
    Offset::adjust("Near the left wall", [-1, 0], "Tighten the bottom screw", Turn::Tighten, &[2]),
    Offset::adjust(
        "Near the rear wall",
        [0, -1],
        "Tighten the bottom and upper-front screws equally",
        Turn::Tighten,
        &[1, 2],
    ),
    Offset::adjust(
        "Near the front wall",
        [0, 1],
        "Tighten the bottom and upper-rear screws equally",
        Turn::Tighten,
        &[0, 2],
    ),
    Offset::aligned("Centered", "Alignment complete!"),
];

fn selected_offset(selection: Option<usize>, offsets: &[Offset]) -> Option<&Offset> {
    selection.and_then(|i| offsets.get(i))
}

impl App {
    pub(super) fn open_alignment(&mut self) {
        self.align.get_or_insert_with(AlignState::default);
    }

    pub(super) fn alignment_window(&mut self, ctx: &egui::Context, below_menu: Rect) {
        let Some(mut align) = self.align.take() else { return };
        let mut open = true;
        let mut finished = false;
        let height = align.step.window_height().min(below_menu.height());
        egui::Window::new("Laser mirror alignment")
            .resizable(false)
            .default_width(580.0)
            .min_height(height)
            .max_height(height)
            .constrain_to(below_menu)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                let step = align.step;
                let progress = ui.weak(format!("Step {} of {}", step as usize + 1, Step::ALL.len()));
                ui.heading(step.title());
                beam_path_ui(ui, step.beam_focus());

                match step {
                    Step::Preparation => {
                        ui.label("Gather masking tape (or paper labels), a 2 mm / 2.5 mm Allen key, and laser safety glasses rated for your laser.");
                        ui.label("Make small adjustments (¼ turn is often enough). Turn clockwise to tighten, or counter-clockwise to loosen.");
                    }
                    Step::SideNear => {
                        ui.label("Place fresh masking tape over the target at the laser head entrance. Move the head left, closest to the side mirror, and fire the first pulse.");
                        head_position_ui(ui, HeadPosition::Near);
                        self.guided_pulse_ui(ui);
                        ui.weak("Note which mark is the first (left / near) pulse.");
                    }
                    Step::SideFarPulse => {
                        ui.label("Keep the same tape. Move the head all the way to the right, farthest from the side mirror, and fire the second pulse.");
                        head_position_ui(ui, HeadPosition::Far);
                        self.guided_pulse_ui(ui);
                    }
                    Step::SideAdjust => {
                        ui.label("Where did the second mark land relative to the first?");
                        adjustment_ui(ui, Mirror::Side, &mut align.side_offset, &mut align.correction_started_at);
                    }
                    Step::CentralPulse => {
                        ui.label("Confirm the side mirror is aligned first. Place masking tape over the laser head exit (nozzle), then fire a test pulse.");
                        self.guided_pulse_ui(ui);
                        ui.weak("Keep the tape oriented as it was on the nozzle so you can identify which side the mark is offset toward.");
                    }
                    Step::CentralAdjust => {
                        ui.label("Where did the mark land relative to the center of the nozzle?");
                        adjustment_ui(ui, Mirror::Central, &mut align.central_offset, &mut align.correction_started_at);
                        ui.label("After adjusting, place fresh tape over the nozzle and fire again to verify. Remove the tape when you're done.");
                        align.record_central_verification(self.guided_pulse_ui(ui));
                    }
                }

                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if let Some(back) = step.back()
                        && ui.button("Back").clicked()
                    {
                        align.step = back;
                    }
                    if step == Step::SideAdjust && ui.button("Retest (fresh tape)").clicked() {
                        align.retest_side();
                    }
                    if let Some(next) = step.next() {
                        let label = match step {
                            Step::Preparation => "Start: Side mirror →",
                            Step::SideNear => "Next: Far pulse →",
                            Step::SideFarPulse => "Next: Adjust screws →",
                            Step::SideAdjust => "Next: Central mirror →",
                            _ => "Next →",
                        };
                        if ui.button(label).clicked() {
                            align.step = next;
                        }
                    }
                    if step == Step::CentralAdjust && ui.button("Finish").clicked() {
                        finished = true;
                    }
                    match step {
                        Step::Preparation if ui.button("Skip to central mirror →").clicked() => align.step = Step::CentralPulse,
                        Step::SideNear if ui.button("Jump to central mirror →").clicked() => align.step = Step::CentralPulse,
                        Step::CentralPulse | Step::CentralAdjust if ui.button("Jump to side mirror →").clicked() => align.step = Step::SideNear,
                        _ => {}
                    }
                });
                if align.step != step {
                    progress.scroll_to_me_animation(Some(egui::Align::Min), egui::style::ScrollAnimation::none());
                }
            });
        if open && !finished {
            self.align = Some(align);
        }
    }

    fn guided_pulse_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let blocked = self.pulse_button_blocked_reason(ui.ctx());
        let fired = ui
            .horizontal_wrapped(|ui| {
                let power = pulse::clamp_power(self.settings.pulse_power);
                let time = pulse::clamp_ms(self.settings.pulse_ms);
                let s = pulse::power_s(power, self.settings.s_max);
                let fired = ui.add_enabled(blocked.is_none(), egui::Button::new("Fire pulse")).clicked() && self.fire_pulse();
                ui.label(format!("Power {power:.1}%  ·  Time {time} ms  ·  S{s}"));
                fired
            })
            .inner;
        if let Some(why) = blocked {
            ui.weak(why);
        }
        if fired {
            ui.ctx().request_repaint();
        }
        ui.weak("Wear laser safety glasses and keep the beam path clear before firing.");
        fired
    }
}

fn laser_color(dark_mode: bool) -> Color32 {
    if dark_mode {
        Color32::from_rgb(255, 113, 100)
    } else {
        Color32::from_rgb(192, 42, 35)
    }
}

#[derive(Clone, Copy)]
enum HeadPosition {
    Near,
    Far,
}

impl HeadPosition {
    fn head_center(self, rail: Rect) -> Pos2 {
        rail.left_center().lerp(
            rail.right_center(),
            match self {
                Self::Near => 0.25,
                Self::Far => 0.94,
            },
        )
    }

    fn travel(self, rail: Rect) -> Option<[Pos2; 2]> {
        match self {
            Self::Near => None,
            Self::Far => Some([Self::Near.head_center(rail), self.head_center(rail)]),
        }
    }
}

fn head_position_ui(ui: &mut egui::Ui, position: HeadPosition) {
    let (response, painter) = ui.allocate_painter(vec2(ui.available_width(), 134.0), Sense::hover());
    let r = response.rect;
    let v = ui.visuals();
    let edge = v.widgets.noninteractive.bg_stroke;
    let metal = v.widgets.inactive.bg_fill;
    let laser = laser_color(v.dark_mode);
    let font = FontId::proportional(12.0);
    painter.rect(r, 8.0, v.extreme_bg_color, edge, StrokeKind::Inside);

    let rail = Rect::from_min_max(
        r.left_top() + vec2(18.0, 46.0),
        r.right_top() + vec2(-29.0, 64.0),
    );
    painter.rect(rail, 3.0, metal, edge, StrokeKind::Inside);
    painter.line_segment([rail.left_center(), rail.right_center()], edge);
    let mirror = rail.left_center() + vec2(21.0, 0.0);
    let head = position.head_center(rail);
    let body = Rect::from_center_size(head, vec2(32.0, 36.0));
    let tape = body.left_center();
    painter.line_segment([mirror, tape], Stroke::new(6.0, laser.gamma_multiply(0.25)));
    painter.line_segment([mirror, tape], Stroke::new(2.0, laser));
    painter.circle(mirror, 8.0, v.extreme_bg_color, Stroke::new(1.5, laser));
    painter.line_segment([mirror + vec2(-5.0, -4.0), mirror + vec2(5.0, 4.0)], Stroke::new(2.0, laser));
    painter.rect(body, 4.0, metal, Stroke::new(1.0, v.weak_text_color()), StrokeKind::Inside);
    painter.rect_filled(Rect::from_center_size(head + vec2(0.0, 20.0), vec2(12.0, 6.0)), 2.0, v.weak_text_color());
    let tape_color = Color32::from_rgb(245, 204, 122);
    painter.rect_filled(Rect::from_center_size(tape, vec2(5.0, 16.0)), 1.0, tape_color);
    painter.circle_filled(tape, 2.5, laser);
    painter.line_segment([tape + vec2(0.0, 9.0), tape + vec2(-9.0, 26.0)], Stroke::new(1.0, v.weak_text_color()));

    for (point, label) in [
        (mirror - vec2(0.0, 22.0), "Mirror 2 · Side"),
        (head - vec2(0.0, 22.0), "Laser head"),
        (rail.center() - vec2(0.0, 22.0), "Gantry rail"),
    ] {
        painter.text(point, Align2::CENTER_BOTTOM, label, font.clone(), v.text_color());
    }
    painter.text(tape + vec2(-12.0, 28.0), Align2::RIGHT_TOP, "Masking tape", font.clone(), v.text_color());
    if let Some([from, to]) = position.travel(rail) {
        let offset = vec2(0.0, 51.0);
        let stroke = Stroke::new(1.5, v.text_color());
        let tip = to + offset;
        painter.line_segment([from + offset, tip], stroke);
        for dy in [-5.0, 5.0] {
            painter.line_segment([tip + vec2(-9.0, dy), tip], stroke);
        }
        painter.text(
            from.lerp(to, 0.5) + offset + vec2(0.0, 4.0),
            Align2::CENTER_TOP,
            "Move head to the right",
            font,
            v.text_color(),
        );
    }
}

fn beam_path_ui(ui: &mut egui::Ui, focus: BeamFocus) {
    let (response, painter) = ui.allocate_painter(vec2(ui.available_width(), 166.0), Sense::hover());
    let r = response.rect;
    if !ui.is_rect_visible(r) {
        return;
    }
    let v = ui.visuals();
    let laser = laser_color(v.dark_mode);
    let edge = v.widgets.noninteractive.bg_stroke;
    let hardware = v.widgets.inactive.bg_fill;
    let time = ui.ctx().input(|i| i.time);
    painter.rect(r, 8.0, v.extreme_bg_color, edge, StrokeKind::Inside);

    let project = |world| beam_projection(r, world);
    let bed = [[-0.55, -0.45, 0.0], [7.9, -0.45, 0.0], [7.9, 3.9, 0.0], [-0.55, 3.9, 0.0]].map(project);
    painter.add(Shape::convex_polygon(bed.map(|p| p + vec2(0.0, 5.0)).to_vec(), hardware, edge));
    painter.add(Shape::convex_polygon(bed.to_vec(), v.window_fill, edge));
    for x in 0..8 {
        let x = x as f32;
        painter.line_segment([project([x, -0.45, 0.0]), project([x, 3.9, 0.0])], edge);
    }
    for y in 0..4 {
        let y = y as f32;
        painter.line_segment([project([-0.55, y, 0.0]), project([7.9, y, 0.0])], edge);
    }

    let [mx, my, mz] = BEAM_PATH[5];
    let material = [
        [mx - 0.8, my - 0.42, mz],
        [mx + 0.8, my - 0.42, mz],
        [mx + 0.8, my + 0.42, mz],
        [mx - 0.8, my + 0.42, mz],
    ]
    .map(project);
    painter.add(Shape::convex_polygon(
        material.to_vec(),
        hardware,
        Stroke::new(1.0, v.weak_text_color()),
    ));

    let nodes = BEAM_PATH.map(project);
    let tube = [project([5.35, 0.0, 1.85]), project([7.82, 0.0, 1.85])];
    let gantry_end = project([7.9, 3.0, 1.85]);
    painter.line_segment([nodes[2], gantry_end], Stroke::new(8.0, hardware));
    painter.line_segment([nodes[2], gantry_end], Stroke::new(1.0, edge.color));
    painter.line_segment(tube, Stroke::new(15.0, v.weak_text_color()));
    painter.line_segment(tube, Stroke::new(12.0, hardware));
    for end in tube {
        painter.circle(end, 6.5, hardware, Stroke::new(1.0, v.weak_text_color()));
    }
    painter.rect(
        Rect::from_center_size(nodes[3] + vec2(0.0, 5.0), vec2(19.0, 24.0)),
        3.0,
        hardware,
        edge,
        StrokeKind::Inside,
    );
    painter.circle_filled(nodes[5], 5.5, laser.gamma_multiply(0.26));

    for (points, segment) in nodes.windows(2).zip(BeamSegment::PATH) {
        let active = focus.highlights_segment(segment);
        let color = if active { laser } else { laser.gamma_multiply(0.68) };
        if active {
            painter.line_segment([points[0], points[1]], Stroke::new(8.0, laser.gamma_multiply(0.20)));
        }
        painter.line_segment([points[0], points[1]], Stroke::new(if active { 2.5 } else { 1.5 }, color));
    }

    let font = FontId::proportional(12.0);
    painter.text(
        tube[0].lerp(tube[1], 0.5) - vec2(0.0, 12.0),
        Align2::CENTER_BOTTOM,
        "Laser tube",
        font.clone(),
        v.text_color(),
    );
    for (node, label, mirror, label_offset, anchor, tilt) in [
        (nodes[1], "Mirror 1", None, vec2(0.0, -11.0), Align2::CENTER_BOTTOM, -4.0),
        (
            nodes[2],
            "Mirror 2 · Side",
            Some(Mirror::Side),
            vec2(0.0, 11.0),
            Align2::CENTER_TOP,
            4.0,
        ),
        (
            nodes[3],
            "Mirror 3 · Central",
            Some(Mirror::Central),
            vec2(6.0, -13.0),
            Align2::LEFT_BOTTOM,
            -4.0,
        ),
    ] {
        let active = mirror.is_some_and(|mirror| focus.highlights(mirror));
        let color = if active { laser } else { v.weak_text_color() };
        if mirror.is_some_and(|mirror| focus.pulses(mirror)) {
            let pulse = mirror_glow_phase(time);
            painter.circle_filled(node, 15.0 + 8.0 * pulse, laser.gamma_multiply(0.08 + 0.12 * pulse));
            painter.circle_stroke(
                node,
                13.0 + 7.0 * pulse,
                Stroke::new(1.5, laser.gamma_multiply(0.30 + 0.30 * pulse)),
            );
        }
        if active {
            painter.circle_filled(node, 12.0, laser.gamma_multiply(0.24));
        }
        painter.circle(node, 7.0, v.extreme_bg_color, Stroke::new(1.0, color));
        painter.line_segment([node + vec2(-5.0, -tilt), node + vec2(5.0, tilt)], Stroke::new(3.0, color));
        painter.text(
            node + label_offset,
            anchor,
            label,
            font.clone(),
            if active { laser } else { v.text_color() },
        );
    }
    painter.rect_filled(Rect::from_center_size(nodes[4], vec2(16.0, 5.0)), 2.0, v.weak_text_color());
    for (node, label, offset) in [(nodes[4], "Lens", vec2(13.0, -1.0)), (nodes[5], "Material", vec2(14.0, 7.0))] {
        painter.text(node + offset, Align2::LEFT_CENTER, label, font.clone(), v.text_color());
    }

    let phase = (time * 0.42).rem_euclid(1.0) as f32;
    for i in 0..6 {
        let dot = path_point(&nodes, phase + i as f32 / 6.0);
        painter.circle_filled(dot, 8.0, laser.gamma_multiply(0.15));
        painter.circle_filled(dot, 5.0, laser.gamma_multiply(0.38));
        painter.circle_filled(dot, 2.4, laser);
        painter.circle_filled(dot, 1.15, Color32::from_rgb(255, 237, 213));
    }
    ui.ctx().request_repaint();
}

fn mirror_glow_phase(time: f64) -> f32 {
    let angle = std::f64::consts::TAU * time.rem_euclid(1.8) / 1.8;
    ((1.0 - angle.cos()) * 0.5) as f32
}

fn beam_projection(r: Rect, [x, y, z]: [f32; 3]) -> Pos2 {
    pos2(
        r.left() + r.width() * (0.30 + x * 0.070 - y * 0.048),
        r.top() + 78.0 + x * 4.4 + y * 10.0 - z * 24.0,
    )
}

fn path_point(nodes: &[Pos2; 6], phase: f32) -> Pos2 {
    let lengths: [f32; 5] = std::array::from_fn(|i| nodes[i].distance(nodes[i + 1]));
    let mut distance = phase.rem_euclid(1.0) * lengths.iter().sum::<f32>();
    for (i, length) in lengths.into_iter().enumerate() {
        if distance < length {
            return nodes[i].lerp(nodes[i + 1], distance / length);
        }
        distance -= length;
    }
    nodes[5]
}

fn adjustment_ui(ui: &mut egui::Ui, mirror: Mirror, selection: &mut Option<usize>, started_at: &mut f64) {
    let offsets = mirror.offsets();
    let time = ui.ctx().input(|i| i.time);
    let available = ui.available_width();
    let spacing = ui.spacing().item_spacing.x;
    let columns = ((available + spacing) / (126.0 + spacing)).floor().clamp(1.0, 3.0) as usize;
    let width = (available - spacing * (columns - 1) as f32) / columns as f32;
    if mirror == Mirror::Side {
        ui.weak("● 1st (left / near)    ○ 2nd (right / far)");
    }
    for (row, offsets) in offsets.chunks(columns).enumerate() {
        ui.horizontal(|ui| {
            for (col, offset) in offsets.iter().enumerate() {
                let index = row * columns + col;
                if offset_card(ui, width, *offset, mirror, *selection == Some(index)) {
                    *selection = Some(index);
                    *started_at = time;
                }
            }
        });
    }
    let selected = selected_offset(*selection, offsets);
    if let Some(offset) = selected {
        ui.label(RichText::new(offset.instruction).strong());
    } else {
        ui.weak("Select the tile that matches your tape.");
    }
    ui.weak("Screw layout (schematic)");
    adjustment_diagrams(ui, mirror, selected, time - *started_at);
    ui.horizontal_wrapped(|ui| {
        let dark = ui.visuals().dark_mode;
        ui.colored_label(Turn::Tighten.color(dark), "+ Tighten (clockwise)");
        ui.colored_label(Turn::Loosen.color(dark), "− Loosen (counter-clockwise)");
    });
}

fn offset_card(ui: &mut egui::Ui, width: f32, offset: Offset, mirror: Mirror, selected: bool) -> bool {
    let (r, response) = ui.allocate_exact_size(vec2(width, 76.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, offset.label));
    let painter = ui.painter_at(r);
    let v = ui.visuals();
    let widget = v.widgets.style(&response);
    let (fill, border) = if selected {
        (v.selection.bg_fill, v.selection.stroke)
    } else {
        (widget.weak_bg_fill, widget.bg_stroke)
    };
    painter.rect(r, 7.0, fill, border, StrokeKind::Inside);
    let radio = r.left_top() + vec2(13.0, 13.0);
    let indicator = if selected {
        v.selection.stroke
    } else {
        Stroke::new(1.0, v.weak_text_color())
    };
    painter.circle_stroke(radio, 5.0, indicator);
    if selected {
        painter.circle_filled(radio, 2.5, indicator.color);
    }
    tape_target(&painter, v, pos2(r.center().x, r.top() + 25.0), offset, mirror);
    let label = painter.layout(
        offset.label.into(),
        FontId::proportional(12.0),
        v.text_color(),
        (r.width() - 10.0).max(0.0),
    );
    let position = pos2(r.center().x - label.size().x * 0.5, r.top() + 49.0);
    painter.galley(position, label, v.text_color());
    response.clicked()
}

fn crosshairs(painter: &Painter, center: Pos2, radius: f32, stroke: Stroke) {
    for axis in [vec2(radius, 0.0), vec2(0.0, radius)] {
        painter.line_segment([center - axis, center + axis], stroke);
    }
}

fn tape_target(painter: &Painter, visuals: &egui::Visuals, center: Pos2, offset: Offset, mirror: Mirror) {
    let radius = 19.0;
    let mark = offset.mark_position(center, radius);
    let laser = laser_color(visuals.dark_mode);
    target_face(painter, visuals, center, radius, mirror);
    target_mark(painter, laser, mark, mirror);
}

fn target_face(painter: &Painter, visuals: &egui::Visuals, center: Pos2, radius: f32, mirror: Mirror) {
    painter.circle(
        center,
        radius,
        visuals.extreme_bg_color,
        Stroke::new(1.0, visuals.weak_text_color()),
    );
    crosshairs(
        painter,
        center,
        radius - 2.0,
        Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.4)),
    );
    if mirror == Mirror::Side {
        let near = if visuals.dark_mode {
            Color32::from_rgb(143, 154, 173)
        } else {
            Color32::from_rgb(50, 58, 76)
        };
        painter.circle_filled(center, 2.5, near);
    }
}

fn target_mark(painter: &Painter, laser: Color32, mark: Pos2, mirror: Mirror) {
    if mirror == Mirror::Side {
        painter.circle_stroke(mark, 4.0, Stroke::new(2.0, laser));
    } else {
        painter.circle_filled(mark, 6.0, laser.gamma_multiply(0.22));
        painter.circle_filled(mark, 3.4, laser);
    }
}

fn adjustment_diagrams(ui: &mut egui::Ui, mirror: Mirror, offset: Option<&Offset>, elapsed: f64) {
    let width = ui.available_width();
    let stacked = offset.is_some() && width < 456.0;
    let height = if stacked { 272.0 } else { 132.0 };
    let (response, painter) = ui.allocate_painter(vec2(width, height), Sense::hover());
    let bounds = response.rect;
    if !ui.is_rect_visible(bounds) {
        return;
    }
    let adjustment = offset.and_then(|offset| offset.adjustment);
    let frame = if adjustment.is_some() {
        ui.ctx().request_repaint();
        CorrectionFrame::at(elapsed)
    } else {
        CorrectionFrame::ALIGNED
    };

    let mount_width = if offset.is_some() && !stacked { width - 146.0 } else { width }.min(420.0);
    let mount_origin = if offset.is_some() && !stacked {
        bounds.left_top() + vec2((width - mount_width - 146.0) * 0.5, 0.0)
    } else {
        pos2(bounds.center().x - mount_width * 0.5, bounds.top())
    };
    let mount = Rect::from_min_size(mount_origin, vec2(mount_width, 132.0));
    let v = ui.visuals();
    screw_diagram(&painter, v, mount, mirror, adjustment, frame);
    if let Some(offset) = offset {
        let preview_width = width.min(138.0);
        let preview_origin = if stacked {
            pos2(bounds.center().x - preview_width * 0.5, mount.bottom() + 8.0)
        } else {
            mount.right_top() + vec2(8.0, 0.0)
        };
        let preview = Rect::from_min_size(preview_origin, vec2(preview_width, 132.0));
        result_preview(&painter, v, preview, mirror, offset, frame);
    }
}

fn result_preview(painter: &Painter, v: &egui::Visuals, rect: Rect, mirror: Mirror, offset: &Offset, frame: CorrectionFrame) {
    let font = FontId::proportional(12.0);
    let laser = laser_color(v.dark_mode);
    let aligned = Turn::Tighten.color(v.dark_mode);
    painter.rect(rect, 9.0, v.extreme_bg_color, v.window_stroke, StrokeKind::Inside);
    painter.text(
        rect.center_top() + vec2(0.0, 10.0),
        Align2::CENTER_TOP,
        "Result preview",
        font.clone(),
        v.text_color(),
    );

    let center = rect.center() - vec2(0.0, 2.0);
    let radius = (rect.width() * 0.24).min(30.0);
    target_face(painter, v, center, radius, mirror);
    let start = offset.mark_position(center, radius);
    let displacement = start - center;
    if displacement != Vec2::ZERO {
        let inward = -displacement.normalized();
        painter.circle_stroke(start, 4.0, Stroke::new(1.0, laser.gamma_multiply(0.40)));
        painter.arrow(
            start + inward * 5.0,
            inward * (displacement.length() - 9.0).max(0.0),
            Stroke::new(1.0, v.weak_text_color().gamma_multiply(0.55)),
        );
    }
    if frame.aligned() {
        painter.circle_stroke(center, radius, Stroke::new(1.5, aligned));
        painter.circle_filled(center, 8.0, aligned.gamma_multiply(0.16));
    }
    let dot = center + frame.dot(displacement);
    painter.circle_filled(dot, 7.0, laser.gamma_multiply(0.23));
    target_mark(painter, laser, dot, mirror);

    let (label, color) = if frame.aligned() {
        (if mirror == Mirror::Side { "Marks overlap" } else { "Dot centered" }, aligned)
    } else {
        ("Toward center", v.weak_text_color())
    };
    painter.text(rect.center_bottom() - vec2(0.0, 20.0), Align2::CENTER_BOTTOM, label, font, color);
    painter.text(
        rect.center_bottom() - vec2(0.0, 7.0),
        Align2::CENTER_BOTTOM,
        "Illustration only",
        FontId::proportional(10.0),
        v.weak_text_color(),
    );
}

fn screw_diagram(
    painter: &Painter,
    v: &egui::Visuals,
    r: Rect,
    mirror: Mirror,
    adjustment: Option<(Turn, &[usize])>,
    frame: CorrectionFrame,
) {
    let metal = v.widgets.inactive.bg_fill;
    let edge = v.window_stroke;
    painter.rect(r, 12.0, metal, edge, StrokeKind::Inside);
    painter.rect_stroke(r.shrink(4.0), 9.0, edge, StrokeKind::Inside);

    let aperture = pos2(r.center().x, r.top() + if mirror == Mirror::Side { 55.0 } else { 66.0 });
    painter.circle(aperture, 25.0, v.extreme_bg_color, Stroke::new(2.0, v.weak_text_color()));
    painter.circle_stroke(aperture, 19.0, edge);
    crosshairs(painter, aperture, 17.0, edge);

    for (i, (&label, (x, y))) in mirror.screws().iter().zip(mirror.screw_positions()).enumerate() {
        let center = pos2(r.left() + x * r.width(), r.top() + y);
        let turn = adjustment.and_then(|(turn, screws)| screws.contains(&i).then_some(turn));
        let color = turn.map_or(v.weak_text_color(), |turn| turn.color(v.dark_mode));
        let width = if turn.is_some() { 2.5 } else { 1.5 };
        painter.circle(center, 13.0, metal, Stroke::new(width, color));
        painter.circle_stroke(center, 9.5, edge);
        let socket = (0..6)
            .map(|point| {
                let angle = point as f32 * std::f32::consts::FRAC_PI_3;
                center + vec2(angle.cos(), angle.sin()) * 6.5
            })
            .collect();
        painter.add(Shape::convex_polygon(socket, v.extreme_bg_color, Stroke::new(1.1, color)));
        if let Some(turn) = turn {
            screw_rotation_arrow(painter, center, turn, color, frame.progress, i);
            painter.text(center, Align2::CENTER_CENTER, turn.symbol(), FontId::proportional(10.0), color);
        }
        let label_below = match mirror {
            Mirror::Side => i == 2,
            Mirror::Central => i != 0,
        };
        let (dy, anchor) = if label_below {
            (21.0, Align2::CENTER_TOP)
        } else {
            (-21.0, Align2::CENTER_BOTTOM)
        };
        painter.text(center + vec2(0.0, dy), anchor, label, FontId::proportional(12.0), v.text_color());
    }
    let (rear, front, front_anchor) = match mirror {
        Mirror::Side => (
            r.left_center() + vec2(15.0, 6.0),
            r.right_center() + vec2(-15.0, 6.0),
            Align2::RIGHT_CENTER,
        ),
        Mirror::Central => (
            r.left_top() + vec2(15.0, 37.0),
            r.left_top() + vec2(15.0, 95.0),
            Align2::LEFT_CENTER,
        ),
    };
    painter.text(rear, Align2::LEFT_CENTER, "Rear", FontId::proportional(11.0), v.weak_text_color());
    painter.text(front, front_anchor, "Front", FontId::proportional(11.0), v.weak_text_color());
}

fn screw_rotation_arrow(painter: &Painter, center: Pos2, turn: Turn, color: Color32, progress: f32, index: usize) {
    let direction = turn.direction();
    let tip_angle = -1.2 + (progress * std::f32::consts::FRAC_PI_2 + index as f32 * 0.32) * direction;
    let arc = (0..=16)
        .map(|i| {
            let angle = tip_angle - direction * (16 - i) as f32 / 16.0 * 2.0;
            center + vec2(angle.cos(), angle.sin()) * 18.5
        })
        .collect();
    painter.line(arc, Stroke::new(1.7, color));
    let radial = vec2(tip_angle.cos(), tip_angle.sin());
    let tip = center + radial * 18.5;
    let base = tip - radial.rot90() * direction * 5.5;
    painter.add(Shape::convex_polygon(
        vec![tip, base + radial * 3.0, base - radial * 3.0],
        color,
        Stroke::NONE,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correction_dot_reaches_center_then_holds_before_the_next_cycle() {
        let offset = vec2(-16.0, 12.0);
        let start = CorrectionFrame::at(0.0);
        assert_eq!(start.dot(offset), offset);
        assert!(!start.aligned());

        let halfway = CorrectionFrame::at(CorrectionFrame::MOTION_SECS * 0.5);
        assert_eq!(halfway.dot(offset), offset * 0.5);
        assert!(!halfway.aligned());
        for elapsed in [CorrectionFrame::MOTION_SECS, 2.0] {
            let frame = CorrectionFrame::at(elapsed);
            assert_eq!(frame.dot(offset), Vec2::ZERO);
            assert!(frame.aligned());
        }

        assert_eq!(CorrectionFrame::at(CorrectionFrame::CYCLE_SECS).dot(offset), offset);
        assert_eq!(CorrectionFrame::ALIGNED.dot(Vec2::ZERO), Vec2::ZERO);
        assert!(CorrectionFrame::ALIGNED.aligned());
    }

    #[test]
    fn beam_path_focus_follows_the_alignment_step() {
        use BeamSegment::{Gantry, Nozzle};
        for (step, side, central, active_segment) in [
            (Step::Preparation, true, true, None),
            (Step::SideNear, true, false, Some(Gantry)),
            (Step::SideFarPulse, true, false, Some(Gantry)),
            (Step::SideAdjust, true, false, Some(Gantry)),
            (Step::CentralPulse, false, true, Some(Nozzle)),
            (Step::CentralAdjust, false, true, Some(Nozzle)),
        ] {
            let focus = step.beam_focus();
            assert_eq!(focus.highlights(Mirror::Side), side);
            assert_eq!(focus.highlights(Mirror::Central), central);
            assert_eq!(focus.pulses(Mirror::Side), active_segment == Some(Gantry));
            assert_eq!(focus.pulses(Mirror::Central), active_segment == Some(Nozzle));
            for segment in BeamSegment::PATH {
                assert_eq!(focus.highlights_segment(segment), active_segment == Some(segment));
            }
        }
    }

    #[test]
    fn mirror_glow_expands_and_contracts_each_cycle() {
        for (time, expected) in [(0.0, 0.0), (0.45, 0.5), (0.9, 1.0), (1.35, 0.5), (1.8, 0.0)] {
            assert!((mirror_glow_phase(time) - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn beam_geometry_runs_from_rear_right_through_the_lens_to_the_material() {
        let [tube, first, side, central, lens, material] = BEAM_PATH;
        assert!(tube[0] > first[0]);
        assert_eq!(tube[1..], first[1..]);
        assert!(side[1] > first[1]);
        assert_eq!((side[0], side[2]), (first[0], first[2]));
        assert!(central[0] > side[0]);
        assert_eq!(central[1..], side[1..]);
        assert_eq!(central[..2], lens[..2]);
        assert_eq!(lens[..2], material[..2]);
        assert!(central[2] > lens[2] && lens[2] > material[2]);
        assert_eq!(material[2], 0.0);

        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(566.0, 166.0));
        let projected = BEAM_PATH.map(|point| beam_projection(viewport, point));
        assert!(projected.iter().all(|p| viewport.contains(*p)));
        assert!(projected[0].x > projected[1].x && projected[2].y > projected[1].y);
        assert!(projected[3].x < projected[0].x && projected[3].x > projected[2].x);
        assert_eq!(projected[3].x, projected[5].x);
        assert!(projected[3].y < projected[4].y && projected[4].y < projected[5].y);
    }

    #[test]
    fn glowing_dots_follow_polyline_distance_and_loop_at_the_material() {
        let nodes = [
            pos2(1.0, 1.0),
            pos2(5.0, 1.0),
            pos2(5.0, 2.0),
            pos2(9.0, 2.0),
            pos2(9.0, 3.0),
            pos2(9.0, 7.0),
        ];
        assert_eq!(path_point(&nodes, 0.0), nodes[0]);
        assert_eq!(path_point(&nodes, 0.5), pos2(7.0, 2.0));
        assert_eq!(path_point(&nodes, 0.75), pos2(9.0, 3.5));
        assert_eq!(path_point(&nodes, 1.0), nodes[0]);
        assert_eq!(path_point(&[nodes[0]; 6], 0.5), nodes[0]);
    }

    #[test]
    fn central_mount_stacks_upper_screws_left_and_places_bottom_screw_right() {
        let [(rear_x, rear_y), (front_x, front_y), (bottom_x, bottom_y)] = Mirror::Central.screw_positions();
        assert_eq!(Mirror::Central.screws(), &["Upper-rear", "Upper-front", "Bottom"]);
        assert!(rear_x < 0.5 && front_x < 0.5 && bottom_x > 0.5);
        assert!(rear_y < bottom_y && bottom_y < front_y);
        assert_ne!(Mirror::Side.screw_positions(), Mirror::Central.screw_positions());
        assert!(Turn::Tighten.direction().is_sign_positive());
        assert!(Turn::Loosen.direction().is_sign_negative());
    }

    #[test]
    fn dot_positions_match_every_offset_in_the_target_view() {
        let center = pos2(27.0, 32.0);
        let radius = 20.0;
        for (mirror, expected) in [
            (
                Mirror::Side,
                &[(0, 1), (0, -1), (-1, -1), (1, -1), (1, 1), (-1, 1), (-1, 0), (1, 0), (0, 0)][..],
            ),
            (Mirror::Central, &[(1, 0), (-1, 0), (0, -1), (0, 1), (0, 0)][..]),
        ] {
            assert_eq!(mirror.offsets().len(), expected.len());
            for (offset, &(x, y)) in mirror.offsets().iter().zip(expected) {
                let delta = offset.mark_position(center, radius) - center;
                assert_eq!(
                    (delta.x.total_cmp(&0.0), delta.y.total_cmp(&0.0)),
                    (x.cmp(&0), y.cmp(&0)),
                    "{}",
                    offset.label
                );
                if (x, y) == (0, 0) {
                    assert_eq!(delta.length(), 0.0);
                } else {
                    assert!((delta.length() - radius * 0.68).abs() < 0.001, "{}", offset.label);
                }
            }
        }
    }

    #[test]
    fn head_positions_show_left_then_right_and_only_the_far_step_has_a_travel_arrow() {
        let rail = Rect::from_min_size(pos2(12.0, 30.0), vec2(360.0, 20.0));
        let near = HeadPosition::Near.head_center(rail);
        let far = HeadPosition::Far.head_center(rail);
        assert!(rail.left() < near.x && near.x < rail.center().x);
        assert!(rail.center().x < far.x && far.x < rail.right());
        assert_eq!(near.y, rail.center().y);
        assert_eq!(far.y, near.y);
        assert_eq!(HeadPosition::Near.travel(rail), None);
        assert_eq!(HeadPosition::Far.travel(rail), Some([near, far]));
    }

    #[test]
    fn alignment_steps_have_back_and_next_boundaries() {
        let mut state = AlignState::default();
        assert_eq!(state.step, Step::Preparation);
        assert_eq!(state.step.back(), None);
        for next in [Step::SideNear, Step::SideFarPulse, Step::SideAdjust, Step::CentralPulse, Step::CentralAdjust] {
            assert_eq!(state.step.next(), Some(next));
            assert_eq!(next.back(), Some(state.step));
            state.step = next;
        }
        assert_eq!(state.step.next(), None);
    }

    #[test]
    fn side_retest_clears_only_the_side_mark() {
        let mut state = AlignState {
            step: Step::SideAdjust,
            side_offset: Some(0),
            central_offset: Some(1),
            ..AlignState::default()
        };
        state.retest_side();
        assert_eq!(state.step, Step::SideNear);
        assert_eq!(state.side_offset, None);
        assert_eq!(state.central_offset, Some(1));
    }

    #[test]
    fn central_verification_clears_the_previous_recommendation_only_when_fired() {
        let mut state = AlignState {
            step: Step::CentralAdjust,
            side_offset: Some(0),
            central_offset: Some(1),
            ..AlignState::default()
        };
        state.record_central_verification(false);
        let offset = selected_offset(state.central_offset, &CENTRAL_OFFSETS).unwrap();
        assert_eq!(offset.instruction, "Tighten the bottom screw");

        state.record_central_verification(true);
        assert!(selected_offset(state.central_offset, &CENTRAL_OFFSETS).is_none());
        assert_eq!(state.side_offset, Some(0));
    }

    #[test]
    fn side_offsets_recommend_the_right_screws() {
        use Turn::{Loosen, Tighten};
        assert_offsets(
            &SIDE_OFFSETS,
            &SIDE_SCREWS,
            &[
                ("Below", "Loosen screw C slightly", Some((Loosen, &["C"]))),
                ("Above", "Tighten screw C slightly", Some((Tighten, &["C"]))),
                ("Upper-rear diagonal", "Loosen screw A slightly", Some((Loosen, &["A"]))),
                ("Upper-front diagonal", "Loosen screw B slightly", Some((Loosen, &["B"]))),
                ("Lower-front diagonal", "Tighten screw A slightly", Some((Tighten, &["A"]))),
                ("Lower-rear diagonal", "Tighten screw B slightly", Some((Tighten, &["B"]))),
                ("Toward the rear", "Tighten screws B and C equally", Some((Tighten, &["B", "C"]))),
                ("Toward the front", "Tighten screws A and C equally", Some((Tighten, &["A", "C"]))),
                ("Overlapping (aligned)", "Ready for central mirror", None),
            ],
        );
    }

    #[test]
    fn central_offsets_recommend_the_right_screws() {
        use Turn::Tighten;
        assert_offsets(
            &CENTRAL_OFFSETS,
            &CENTRAL_SCREWS,
            &[
                (
                    "Near the right wall",
                    "Tighten both top screws equally",
                    Some((Tighten, &["Upper-rear", "Upper-front"])),
                ),
                ("Near the left wall", "Tighten the bottom screw", Some((Tighten, &["Bottom"]))),
                (
                    "Near the rear wall",
                    "Tighten the bottom and upper-front screws equally",
                    Some((Tighten, &["Upper-front", "Bottom"])),
                ),
                (
                    "Near the front wall",
                    "Tighten the bottom and upper-rear screws equally",
                    Some((Tighten, &["Upper-rear", "Bottom"])),
                ),
                ("Centered", "Alignment complete!", None),
            ],
        );
    }

    type ExpectedOffset<'a> = (&'a str, &'a str, Option<(Turn, &'a [&'a str])>);

    fn assert_offsets(offsets: &[Offset], screws: &[&str; 3], expected: &[ExpectedOffset<'_>]) {
        assert_eq!(offsets.len(), expected.len());
        assert!(selected_offset(None, offsets).is_none());
        assert!(selected_offset(Some(expected.len()), offsets).is_none());
        for (i, &(label, instruction, adjustment)) in expected.iter().enumerate() {
            let offset = selected_offset(Some(i), offsets).unwrap();
            assert_eq!(offset.label, label);
            assert_eq!(offset.instruction, instruction);
            assert_eq!(
                offset
                    .adjustment
                    .map(|(turn, indexes)| (turn, indexes.iter().map(|&i| screws[i]).collect::<Vec<_>>())),
                adjustment.map(|(turn, labels)| (turn, labels.to_vec()))
            );
        }
    }
}
