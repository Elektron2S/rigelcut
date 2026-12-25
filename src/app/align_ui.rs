use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, pos2, vec2};

use super::App;
use crate::pulse;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Preparation,
    SideNear,
    SideFar,
    CentralPulse,
    CentralAdjust,
}

impl Step {
    const ALL: [Self; 5] = [
        Self::Preparation,
        Self::SideNear,
        Self::SideFar,
        Self::CentralPulse,
        Self::CentralAdjust,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Preparation => "Preparation",
            Self::SideNear => "Side mirror — Near pulse (left)",
            Self::SideFar => "Side mirror — Far pulse (right) and adjust",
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
            Self::SideNear | Self::SideFar => BeamFocus::Side,
            Self::CentralPulse | Self::CentralAdjust => BeamFocus::Central,
        }
    }

    fn window_height(self) -> f32 {
        match self {
            Self::Preparation => 330.0,
            Self::SideNear | Self::CentralPulse => 380.0,
            Self::SideFar => 800.0,
            Self::CentralAdjust => 710.0,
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
    const ALL: [Self; 4] = [Self::Tube, Self::Return, Self::Gantry, Self::Nozzle];
}

impl BeamFocus {
    fn highlights(self, mirror: Mirror) -> bool {
        matches!(
            (self, mirror),
            (Self::Both, _) | (Self::Side, Mirror::Side) | (Self::Central, Mirror::Central)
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
}

#[derive(Default)]
pub(super) struct AlignState {
    step: Step,
    side_offset: Option<usize>,
    central_offset: Option<usize>,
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
                        self.guided_pulse_ui(ui);
                        ui.weak("Note which mark is the first (left / near) pulse.");
                    }
                    Step::SideFar => {
                        ui.label("Keep the same tape. Move the head right, farthest from the side mirror, and fire a second pulse.");
                        self.guided_pulse_ui(ui);
                        ui.separator();
                        ui.label("Where did the second mark land relative to the first?");
                        adjustment_ui(ui, Mirror::Side, &mut align.side_offset);
                    }
                    Step::CentralPulse => {
                        ui.label("Confirm the side mirror is aligned first. Place masking tape over the laser head exit (nozzle), then fire a test pulse.");
                        self.guided_pulse_ui(ui);
                        ui.weak("Keep the tape oriented as it was on the nozzle so you can identify which side the mark is offset toward.");
                    }
                    Step::CentralAdjust => {
                        ui.label("Where did the mark land relative to the center of the nozzle?");
                        adjustment_ui(ui, Mirror::Central, &mut align.central_offset);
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
                    if step == Step::SideFar && ui.button("Retest (fresh tape)").clicked() {
                        align.retest_side();
                    }
                    if let Some(next) = step.next() {
                        let label = match step {
                            Step::Preparation => "Start: Side mirror →",
                            Step::SideFar => "Next: Central mirror →",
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

fn beam_path_ui(ui: &mut egui::Ui, focus: BeamFocus) {
    let (response, painter) = ui.allocate_painter(vec2(ui.available_width(), 116.0), Sense::hover());
    let r = response.rect;
    let v = ui.visuals();
    let laser = laser_color(v.dark_mode);
    let outline = v.widgets.noninteractive.bg_stroke;
    painter.rect(r, 8.0, v.extreme_bg_color, outline, StrokeKind::Inside);

    let x = |fraction| r.left() + r.width() * fraction;
    let y = |offset| r.top() + offset;
    let tube = Rect::from_center_size(pos2(x(0.17), y(34.0)), vec2((r.width() * 0.22).min(112.0), 13.0));
    let nodes = [
        tube.right_center(),
        pos2(x(0.40), y(34.0)),
        pos2(x(0.40), y(70.0)),
        pos2(x(0.72), y(70.0)),
        pos2(x(0.72), y(99.0)),
    ];

    for (points, segment) in nodes.windows(2).zip(BeamSegment::ALL) {
        let active = focus.highlights_segment(segment);
        let color = if active { laser } else { laser.gamma_multiply(0.68) };
        if active {
            painter.line_segment([points[0], points[1]], Stroke::new(8.0, laser.gamma_multiply(0.20)));
        }
        let stroke = Stroke::new(if active { 2.5 } else { 1.5 }, color);
        painter.line_segment([points[0], points[1]], stroke);
        let tip = points[0].lerp(points[1], 0.70);
        let direction = (points[1] - points[0]).normalized();
        let tail = tip - direction * 6.0;
        let wing = direction.rot90() * 3.0;
        painter.line(vec![tail - wing, tip, tail + wing], stroke);
    }

    painter.rect(
        tube,
        6.0,
        v.widgets.inactive.bg_fill,
        v.widgets.inactive.fg_stroke,
        StrokeKind::Inside,
    );
    painter.line_segment([tube.left_center() + vec2(5.0, 0.0), tube.right_center()], Stroke::new(1.5, laser));
    let font = FontId::proportional(12.0);
    painter.text(
        pos2(tube.center().x, y(16.0)),
        Align2::CENTER_CENTER,
        "Laser tube",
        font.clone(),
        v.text_color(),
    );
    for (i, (node, label, mirror)) in [
        (nodes[1], "Mirror 1", None),
        (nodes[2], "Mirror 2 · Side", Some(Mirror::Side)),
        (nodes[3], "Mirror 3 · Central", Some(Mirror::Central)),
    ]
    .into_iter()
    .enumerate()
    {
        let active = mirror.is_some_and(|mirror| focus.highlights(mirror));
        let color = if active { laser } else { v.weak_text_color() };
        if active {
            painter.circle_filled(node, 12.0, laser.gamma_multiply(0.24));
        }
        painter.circle_filled(node, 7.0, v.extreme_bg_color);
        let tilt = if i == 1 { 4.0 } else { -4.0 };
        painter.line_segment([node + vec2(-5.0, -tilt), node + vec2(5.0, tilt)], Stroke::new(3.0, color));
        let (dx, anchor) = if i == 1 {
            (-14.0, Align2::RIGHT_CENTER)
        } else {
            (14.0, Align2::LEFT_CENTER)
        };
        painter.text(
            node + vec2(dx, 0.0),
            anchor,
            label,
            font.clone(),
            if active { laser } else { v.text_color() },
        );
    }
    painter.rect_filled(Rect::from_center_size(nodes[4], vec2(17.0, 5.0)), 2.0, v.weak_text_color());
    painter.text(
        nodes[4] - vec2(15.0, 0.0),
        Align2::RIGHT_CENTER,
        "Lens / nozzle",
        font,
        v.text_color(),
    );
}

fn adjustment_ui(ui: &mut egui::Ui, mirror: Mirror, selection: &mut Option<usize>) {
    let offsets = mirror.offsets();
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
    screw_diagram(ui, mirror.screws(), selected.and_then(|offset| offset.adjustment));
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
        painter.circle_stroke(mark, 4.0, Stroke::new(2.0, laser));
    } else {
        painter.circle_filled(mark, 6.0, laser.gamma_multiply(0.22));
        painter.circle_filled(mark, 3.4, laser);
    }
}

fn screw_diagram(ui: &mut egui::Ui, screws: &[&str; 3], adjustment: Option<(Turn, &[usize])>) {
    let (response, painter) = ui.allocate_painter(vec2(ui.available_width(), 132.0), Sense::hover());
    let bounds = response.rect;
    let r = Rect::from_center_size(bounds.center(), vec2(bounds.width().min(420.0), bounds.height()));
    let v = ui.visuals();
    let metal = v.widgets.inactive.bg_fill;
    let edge = v.window_stroke;
    painter.rect(r, 12.0, metal, edge, StrokeKind::Inside);
    painter.rect_stroke(r.shrink(4.0), 9.0, edge, StrokeKind::Inside);

    let aperture = pos2(r.center().x, r.top() + 55.0);
    painter.circle(aperture, 25.0, v.extreme_bg_color, Stroke::new(2.0, v.weak_text_color()));
    painter.circle_stroke(aperture, 19.0, edge);
    crosshairs(&painter, aperture, 17.0, edge);

    for (i, (&label, (x, y))) in screws.iter().zip([(0.26, 38.0), (0.74, 38.0), (0.50, 96.0)]).enumerate() {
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
            let badge = center + vec2(17.0, 5.0);
            painter.circle_filled(badge, 7.0, v.extreme_bg_color);
            painter.text(badge, Align2::CENTER_CENTER, turn.symbol(), FontId::proportional(13.0), color);
        }
        let (dy, anchor) = if i == 2 {
            (16.0, Align2::CENTER_TOP)
        } else {
            (-16.0, Align2::CENTER_BOTTOM)
        };
        painter.text(center + vec2(0.0, dy), anchor, label, FontId::proportional(13.0), v.text_color());
    }
    painter.text(
        r.left_center() + vec2(15.0, 6.0),
        Align2::LEFT_CENTER,
        "Rear",
        FontId::proportional(11.0),
        v.weak_text_color(),
    );
    painter.text(
        r.right_center() + vec2(-15.0, 6.0),
        Align2::RIGHT_CENTER,
        "Front",
        FontId::proportional(11.0),
        v.weak_text_color(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beam_path_focus_follows_the_alignment_step() {
        use BeamSegment::{Gantry, Nozzle};
        for (step, side, central, active_segment) in [
            (Step::Preparation, true, true, None),
            (Step::SideNear, true, false, Some(Gantry)),
            (Step::SideFar, true, false, Some(Gantry)),
            (Step::CentralPulse, false, true, Some(Nozzle)),
            (Step::CentralAdjust, false, true, Some(Nozzle)),
        ] {
            let focus = step.beam_focus();
            assert_eq!(focus.highlights(Mirror::Side), side);
            assert_eq!(focus.highlights(Mirror::Central), central);
            for segment in BeamSegment::ALL {
                assert_eq!(focus.highlights_segment(segment), active_segment == Some(segment));
            }
        }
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
    fn alignment_steps_have_back_and_next_boundaries() {
        let mut state = AlignState::default();
        assert_eq!(state.step, Step::Preparation);
        assert_eq!(state.step.back(), None);
        for next in [Step::SideNear, Step::SideFar, Step::CentralPulse, Step::CentralAdjust] {
            assert_eq!(state.step.next(), Some(next));
            assert_eq!(next.back(), Some(state.step));
            state.step = next;
        }
        assert_eq!(state.step.next(), None);
    }

    #[test]
    fn side_retest_clears_only_the_side_mark() {
        let mut state = AlignState {
            step: Step::SideFar,
            side_offset: Some(0),
            central_offset: Some(1),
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
