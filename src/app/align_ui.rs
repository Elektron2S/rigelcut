use eframe::egui::{self, Align2, FontId, Rect, RichText, Stroke};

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

#[derive(Clone, Copy)]
struct Offset {
    label: &'static str,
    instruction: &'static str,
    adjustment: Option<(Turn, &'static [usize])>,
}

impl Offset {
    const fn adjust(label: &'static str, instruction: &'static str, turn: Turn, screws: &'static [usize]) -> Self {
        Self {
            label,
            instruction,
            adjustment: Some((turn, screws)),
        }
    }

    const fn aligned(label: &'static str, instruction: &'static str) -> Self {
        Self {
            label,
            instruction,
            adjustment: None,
        }
    }
}

const SIDE_SCREWS: [&str; 3] = ["A", "B", "C"];
const SIDE_OFFSETS: [Offset; 9] = [
    Offset::adjust("Below", "Loosen screw C slightly", Turn::Loosen, &[2]),
    Offset::adjust("Above", "Tighten screw C slightly", Turn::Tighten, &[2]),
    Offset::adjust("Upper-rear diagonal", "Loosen screw A slightly", Turn::Loosen, &[0]),
    Offset::adjust("Upper-front diagonal", "Loosen screw B slightly", Turn::Loosen, &[1]),
    Offset::adjust("Lower-front diagonal", "Tighten screw A slightly", Turn::Tighten, &[0]),
    Offset::adjust("Lower-rear diagonal", "Tighten screw B slightly", Turn::Tighten, &[1]),
    Offset::adjust("Toward the rear", "Tighten screws B and C equally", Turn::Tighten, &[1, 2]),
    Offset::adjust("Toward the front", "Tighten screws A and C equally", Turn::Tighten, &[0, 2]),
    Offset::aligned("Overlapping (aligned)", "Ready for central mirror"),
];

const CENTRAL_SCREWS: [&str; 3] = ["Upper-rear", "Upper-front", "Bottom"];
const CENTRAL_OFFSETS: [Offset; 5] = [
    Offset::adjust("Near the right wall", "Tighten both top screws equally", Turn::Tighten, &[0, 1]),
    Offset::adjust("Near the left wall", "Tighten the bottom screw", Turn::Tighten, &[2]),
    Offset::adjust(
        "Near the rear wall",
        "Tighten the bottom and upper-front screws equally",
        Turn::Tighten,
        &[1, 2],
    ),
    Offset::adjust(
        "Near the front wall",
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
        egui::Window::new("Laser mirror alignment")
            .resizable(false)
            .default_width(520.0)
            .constrain_to(below_menu)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                let step = align.step;
                ui.weak(format!("Step {} of {}", step as usize + 1, Step::ALL.len()));
                ui.heading(step.title());

                match step {
                    Step::Preparation => {
                        ui.label("Beam path: Laser tube → Mirror 1 → Side mirror → Central mirror → Lens → Material");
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
                        adjustment_ui(ui, "side_offset", &mut align.side_offset, &SIDE_OFFSETS, &SIDE_SCREWS);
                    }
                    Step::CentralPulse => {
                        ui.label("Confirm the side mirror is aligned first. Place masking tape over the laser head exit (nozzle), then fire a test pulse.");
                        self.guided_pulse_ui(ui);
                        ui.weak("Keep the tape oriented as it was on the nozzle so you can identify which side the mark is offset toward.");
                    }
                    Step::CentralAdjust => {
                        ui.label("Where did the mark land relative to the center of the nozzle?");
                        adjustment_ui(ui, "central_offset", &mut align.central_offset, &CENTRAL_OFFSETS, &CENTRAL_SCREWS);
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

fn adjustment_ui(ui: &mut egui::Ui, id: &str, selection: &mut Option<usize>, offsets: &[Offset], screws: &[&str; 3]) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected_offset(*selection, offsets).map_or("Select the mark position", |offset| offset.label))
        .show_ui(ui, |ui| {
            for (i, offset) in offsets.iter().enumerate() {
                ui.selectable_value(selection, Some(i), offset.label);
            }
        });
    let selected = selected_offset(*selection, offsets);
    if let Some(offset) = selected {
        ui.label(RichText::new(offset.instruction).strong());
    }
    ui.weak("Screw layout (schematic)");
    screw_diagram(ui, screws, selected.and_then(|offset| offset.adjustment));
    ui.weak("+ Tighten (clockwise)   ·   − Loosen (counter-clockwise)");
}

fn screw_diagram(ui: &mut egui::Ui, screws: &[&str; 3], adjustment: Option<(Turn, &[usize])>) {
    let (response, painter) = ui.allocate_painter(egui::vec2(ui.available_width().min(260.0), 116.0), egui::Sense::hover());
    let r = response.rect;
    let visuals = ui.visuals();
    let (turn, active) = adjustment.unwrap_or((Turn::Tighten, &[]));
    painter.circle_stroke(r.center(), 25.0, visuals.widgets.noninteractive.fg_stroke);
    for (i, (label, (x, y))) in screws.iter().zip([(0.24, 0.34), (0.76, 0.34), (0.50, 0.76)]).enumerate() {
        let center = egui::pos2(r.left() + x * r.width(), r.top() + y * r.height());
        let highlighted = active.contains(&i);
        let (fill, stroke) = if highlighted {
            (visuals.selection.bg_fill, visuals.selection.stroke)
        } else {
            (visuals.widgets.inactive.bg_fill, visuals.widgets.inactive.fg_stroke)
        };
        painter.circle(center, 11.0, fill, Stroke::new(if highlighted { 2.0 } else { 1.0 }, stroke.color));
        if highlighted {
            painter.text(
                center,
                Align2::CENTER_CENTER,
                if turn == Turn::Tighten { "+" } else { "−" },
                FontId::proportional(15.0),
                stroke.color,
            );
        }
        let (dy, anchor) = if i == 2 {
            (14.0, Align2::CENTER_TOP)
        } else {
            (-14.0, Align2::CENTER_BOTTOM)
        };
        painter.text(
            center + egui::vec2(0.0, dy),
            anchor,
            label,
            FontId::proportional(13.0),
            visuals.text_color(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
