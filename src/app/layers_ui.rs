//! The scrollable layer list at the top of the right-hand panel.
//!
//! The list lives in its own bounded [ScrollArea] so a project with dozens of layers (a
//! material test, a multi-colour SVG) never pushes the selected layer's settings off screen.
//! Every row is one click target: clicking anywhere on it selects the layer, while the
//! controls on the row (mode picker, output / show toggles, reorder arrows) keep working.

use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Shape, Stroke, StrokeKind, UiBuilder, Vec2};

use super::{c32, App};
use crate::model::{Layer, LayerMode};

/// The list never gets less than this much height (about three rows), so it stays usable in a
/// very short window. The panel itself scrolls when the window is even shorter.
const MIN_LIST_HEIGHT: f32 = 90.0;
/// ...and never more than this (about six rows), however tall the window is, so the selected
/// layer's settings and the Laser / Move / Console controls below stay on screen.
const MAX_LIST_HEIGHT: f32 = 170.0;
/// Share of the panel height the list may use before it starts to scroll.
const LIST_SHARE: f32 = 0.22;
/// Gap between the cells of a row.
const COL_GAP: f32 = 4.0;
/// Room kept on the right for the (solid) scroll bar.
const SCROLLBAR_ROOM: f32 = 18.0;

/// Height the layer list may occupy: its full content height while that fits in
/// [LIST_SHARE] of the panel (clamped to [MIN_LIST_HEIGHT]..=[MAX_LIST_HEIGHT]), otherwise
/// that cap, beyond which the list scrolls on its own.
pub(super) fn list_height(panel_height: f32, layers: usize, row_height: f32) -> f32 {
    let cap = if panel_height.is_finite() {
        (panel_height * LIST_SHARE).clamp(MIN_LIST_HEIGHT, MAX_LIST_HEIGHT)
    } else {
        MAX_LIST_HEIGHT
    };
    (layers as f32 * row_height).min(cap)
}

/// Column widths of a layer row; [name] takes whatever the fixed columns leave over.
struct Cols {
    name: f32,
}

impl Cols {
    const MODE: f32 = 66.0;
    const SPEED: f32 = 74.0;
    const TOGGLE: f32 = 32.0;
    const ARROWS: f32 = 58.0;
    const MIN_NAME: f32 = 60.0;

    fn new(width: f32) -> Self {
        let fixed = Self::MODE + Self::SPEED + 2.0 * Self::TOGGLE + Self::ARROWS + 5.0 * COL_GAP;
        Self { name: (width - fixed).max(Self::MIN_NAME) }
    }
}

/// One fixed-width cell of a row. The row always advances by exactly [width], whatever the
/// content wants: a checkbox or button that is a few pixels too wide may overlap the next gap, but
/// it can never widen the row (which would widen the whole side panel frame after frame).
fn cell<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let height = ui.spacing().interact_size.y;
    let (_, rect) = ui.allocate_space(Vec2::new(width, height));
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    child.set_clip_rect(rect.expand2(Vec2::new(COL_GAP / 2.0, 0.0)).intersect(ui.clip_rect()));
    add(&mut child)
}

fn header(ui: &mut egui::Ui, cols: &Cols) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        cell(ui, cols.name, |ui| ui.strong("Layer"));
        cell(ui, Cols::MODE, |ui| ui.strong("Mode"));
        cell(ui, Cols::SPEED, |ui| ui.strong("Spd / Pwr"));
        cell(ui, Cols::TOGGLE, |ui| ui.strong("Out"));
        cell(ui, Cols::TOGGLE, |ui| ui.strong("Show"));
    });
}

impl App {
    /// Draws the layer table inside its own scroll area. Returns true when a layer was edited.
    pub(super) fn layer_list(&mut self, ui: &mut egui::Ui, panel_height: f32) -> bool {
        layer_table(ui, &mut self.project.layers, &mut self.cur_layer, panel_height)
    }
}

/// The header plus the scrolling rows. Clicking a row sets cur; mode, output / show and reorder
/// edits are applied in place. Returns true when a layer was edited.
fn layer_table(ui: &mut egui::Ui, layers: &mut [Layer], cur: &mut Option<u32>, panel_height: f32) -> bool {
    let row_h = ui.spacing().interact_size.y;
    let n = layers.len();
    let cols = Cols::new(ui.available_width() - SCROLLBAR_ROOM);
    header(ui, &cols);
    let max_h = list_height(panel_height, n, row_h + ui.spacing().item_spacing.y);
    let mut swap: Option<(usize, usize)> = None;
    let mut changed = false;
    // Own id (and no auto-shrink horizontally) so the list neither collides with the panel's
    // scroll area nor jitters in width; vertically it shrinks to fit a handful of layers.
    // A solid (always visible, space-reserving) bar: the floating one is easy to miss and sits
    // right under the side panel's own scroll bar.
    ui.scope(|ui| {
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        egui::ScrollArea::vertical()
            .id_salt("layers_list_scroll")
            .max_height(max_h)
            .auto_shrink([false, true])
            .show_rows(ui, row_h, n, |ui, range| {
                for i in range {
                    let selected = *cur == Some(layers[i].id);
                    let out = layer_row(ui, &mut layers[i], RowCtx { i, n, selected, row_h }, &cols, &mut swap);
                    changed |= out.changed;
                    if out.clicked {
                        *cur = Some(layers[i].id);
                    }
                }
            });
    });
    if let Some((a, b)) = swap {
        layers.swap(a, b);
        changed = true;
    }
    changed
}

/// Position of a row in the list and whether it is the selected layer.
#[derive(Clone, Copy)]
struct RowCtx {
    i: usize,
    n: usize,
    selected: bool,
    row_h: f32,
}

#[derive(Default)]
struct RowOut {
    /// A setting on the row was edited.
    changed: bool,
    /// The row (outside its own controls) was clicked: select this layer.
    clicked: bool,
}

/// One row. The whole row is a click target (selects the layer); the child widgets are
/// registered after it, so they win hit-testing and keep their own behaviour.
fn layer_row(ui: &mut egui::Ui, l: &mut Layer, rc: RowCtx, cols: &Cols, swap: &mut Option<(usize, usize)>) -> RowOut {
    let RowCtx { i, n, selected, row_h } = rc;
    let mut changed = false;
    let bg = ui.painter().add(Shape::Noop);
    let full_width = cols.name + Cols::MODE + Cols::SPEED + 2.0 * Cols::TOGGLE + Cols::ARROWS + 5.0 * COL_GAP;
    let row = ui.scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        ui.set_min_size(Vec2::new(full_width, row_h));
        ui.horizontal(|ui| {
            cell(ui, cols.name, |ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                ui.painter().rect_filled(r, 2.0, c32(l.color));
                ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, Color32::GRAY), StrokeKind::Inside);
                let name = if selected { RichText::new(&l.name).strong() } else { RichText::new(&l.name) };
                ui.add(egui::Label::new(name).truncate().selectable(false)).on_hover_text(&l.name);
            });
            cell(ui, Cols::MODE, |ui| {
                egui::ComboBox::from_id_salt(("mode", l.id))
                    .width(Cols::MODE - 2.0)
                    .selected_text(l.mode.label())
                    .show_ui(ui, |ui| {
                        for m in LayerMode::ALL {
                            changed |= ui.selectable_value(&mut l.mode, m, m.label()).changed();
                        }
                    })
                    .response
                    .on_hover_text(
                        "Cut: follow outlines with constant power (M3) to cut through.\n\
                         Mark: follow outlines with dynamic power (M4) to score the surface.\n\
                         Fill: engrave the inside of closed shapes (M4).\n\
                         Image: engrave bitmaps (M4).",
                    );
            });
            cell(ui, Cols::SPEED, |ui| {
                ui.add(egui::Label::new(format!("{:.0} / {:.0}%", l.speed, l.power)).truncate().selectable(false));
            });
            cell(ui, Cols::TOGGLE, |ui| changed |= ui.checkbox(&mut l.output, "").changed());
            cell(ui, Cols::TOGGLE, |ui| changed |= ui.checkbox(&mut l.visible, "").changed());
            cell(ui, Cols::ARROWS, |ui| {
                if ui.small_button("▲").clicked() && i > 0 {
                    *swap = Some((i, i - 1));
                }
                if ui.small_button("▼").clicked() && i + 1 < n {
                    *swap = Some((i, i + 1));
                }
            });
        });
    });
    // Background painted behind the row's widgets: selection > hover > zebra stripe.
    let v = ui.visuals();
    let fill = if selected {
        Some(v.selection.bg_fill.gamma_multiply(0.55))
    } else if row.response.contains_pointer() {
        Some(v.widgets.hovered.weak_bg_fill)
    } else if i % 2 == 1 {
        Some(v.faint_bg_color)
    } else {
        None
    };
    let rect = row.response.rect.expand2(Vec2::new(2.0, 0.0));
    if let Some(fill) = fill {
        ui.painter().set(bg, Shape::rect_filled(rect, 3.0, fill));
    }
    if selected {
        ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, ui.visuals().selection.bg_fill), StrokeKind::Inside);
    }
    RowOut { changed, clicked: row.response.clicked() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 28.0;

    #[test]
    fn no_layers_takes_no_space() {
        assert_eq!(list_height(800.0, 0, ROW), 0.0);
    }

    #[test]
    fn few_layers_are_shown_in_full() {
        assert_eq!(list_height(800.0, 1, ROW), ROW);
        assert_eq!(list_height(800.0, 3, ROW), 3.0 * ROW);
    }

    #[test]
    fn many_layers_are_capped_so_settings_stay_visible() {
        // Medium panel: 22% of it.
        assert_eq!(list_height(600.0, 100, ROW), 132.0);
        // Typical 800 px tall panel: already at the cap (about six rows).
        assert_eq!(list_height(800.0, 100, ROW), MAX_LIST_HEIGHT);
        // 100 layers never exceed the cap, even on a very tall panel.
        assert_eq!(list_height(4000.0, 100, ROW), MAX_LIST_HEIGHT);
        // Content shorter than the cap is not padded.
        assert_eq!(list_height(4000.0, 5, ROW), 5.0 * ROW);
    }

    #[test]
    fn tiny_panel_still_gets_a_usable_list() {
        assert_eq!(list_height(100.0, 100, ROW), MIN_LIST_HEIGHT);
        assert_eq!(list_height(0.0, 100, ROW), MIN_LIST_HEIGHT);
        assert_eq!(list_height(100.0, 2, ROW), 2.0 * ROW);
    }

    #[test]
    fn unbounded_panel_height_falls_back_to_the_cap() {
        assert_eq!(list_height(f32::INFINITY, 100, ROW), MAX_LIST_HEIGHT);
        assert_eq!(list_height(f32::NAN, 100, ROW), MAX_LIST_HEIGHT);
    }

    #[test]
    fn height_never_decreases_with_more_layers_or_taller_panels() {
        let mut last = 0.0;
        for n in 0..=100 {
            let h = list_height(700.0, n, ROW);
            assert!(h >= last);
            last = h;
        }
        let mut last = 0.0;
        for p in (0..=3000).step_by(50) {
            let h = list_height(p as f32, 100, ROW);
            assert!(h >= last && (MIN_LIST_HEIGHT..=MAX_LIST_HEIGHT).contains(&h));
            last = h;
        }
    }

    #[test]
    fn name_column_never_collapses() {
        assert_eq!(Cols::new(0.0).name, Cols::MIN_NAME);
        assert!(Cols::new(400.0).name > Cols::MIN_NAME);
    }

    use eframe::egui::{Event, PointerButton, Pos2, RawInput, Rect};

    fn project_with(n: usize) -> crate::model::Project {
        let mut p = crate::model::Project::default();
        for i in 0..n {
            p.layer_for_color([i as u8, (i / 256) as u8, 7], LayerMode::Line);
        }
        assert_eq!(p.layers.len(), n);
        p
    }

    /// Runs frames of the layer table at the screen origin, clicking at pos on the last two.
    struct Harness {
        ctx: egui::Context,
        project: crate::model::Project,
        cur: Option<u32>,
        panel_h: f32,
        list_rect: Rect,
        changed: bool,
    }

    impl Harness {
        fn new(n: usize, panel_h: f32) -> Self {
            let mut h = Self { ctx: egui::Context::default(), project: project_with(n), cur: None, panel_h, list_rect: Rect::NOTHING, changed: false };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 900.0))),
                events,
                ..Default::default()
            };
            let (project, cur, panel_h) = (&mut self.project, &mut self.cur, self.panel_h);
            let (mut rect, mut changed) = (Rect::NOTHING, false);
            self.ctx
                .run_ui(input, |ui| {
                    egui::CentralPanel::no_frame().show(ui, |ui| {
                        let top = ui.cursor().top();
                        changed = layer_table(ui, &mut project.layers, cur, panel_h);
                        rect = Rect::from_min_max(Pos2::new(0.0, top), Pos2::new(400.0, ui.cursor().top()));
                    });
                })
                .drop_without_applying_deltas();
            self.list_rect = rect;
            self.changed |= changed;
        }

        fn click(&mut self, pos: Pos2) {
            let btn = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![btn(true)]);
            self.frame(vec![btn(false)]);
            self.frame(vec![]);
        }

        /// Centre of the cell [skip] fixed widths in (name = 0) from the row's left edge.
        fn row_pos(&self, row: usize, x: f32) -> Pos2 {
            let sp = egui::Style::default().spacing;
            let h = sp.interact_size.y;
            let top = self.list_rect.top() + h + sp.item_spacing.y; // header, then the rows
            Pos2::new(x, top + row as f32 * (h + sp.item_spacing.y) + h / 2.0)
        }
    }

    fn col_x(h: &Harness) -> (f32, f32) {
        let cols = Cols::new(400.0 - SCROLLBAR_ROOM);
        let _ = h;
        let name = cols.name;
        (name, name + Cols::MODE + Cols::SPEED + 5.0 * COL_GAP + 2.0 * Cols::TOGGLE)
    }

    #[test]
    fn clicking_anywhere_on_a_row_selects_it() {
        // The harness has no margin, so cell offsets are exact: name, mode, speed text, ...
        let mut h = Harness::new(3, 900.0);
        let (name_w, arrows_x) = col_x(&h);
        let _ = arrows_x;
        let speed_x = name_w + Cols::MODE + 2.0 * COL_GAP + 10.0;
        for (row, x) in [(1usize, 40.0f32), (2, speed_x), (0, 5.0)] {
            let pos = h.row_pos(row, x);
            h.click(pos);
            assert_eq!(h.cur, Some(h.project.layers[row].id), "row {row} x {x}");
        }
        assert!(!h.changed);
    }

    #[test]
    fn row_controls_do_not_select_the_row() {
        let mut h = Harness::new(3, 900.0);
        let (name_w, arrows_x) = col_x(&h);
        let out_x = name_w + Cols::MODE + Cols::SPEED + 3.0 * COL_GAP + 8.0;
        let pos = h.row_pos(1, out_x);
        let was = h.project.layers[1].output;
        h.click(pos);
        assert_ne!(h.project.layers[1].output, was, "output checkbox toggles");
        assert_eq!(h.cur, None, "and does not select");

        let show_x = out_x + Cols::TOGGLE + COL_GAP;
        let pos = h.row_pos(1, show_x);
        let was = h.project.layers[1].visible;
        h.click(pos);
        assert_ne!(h.project.layers[1].visible, was);
        assert_eq!(h.cur, None);

        // ▼ moves the middle layer down without selecting anything.
        let ids: Vec<u32> = h.project.layers.iter().map(|l| l.id).collect();
        let down = h.row_pos(1, arrows_x + 40.0);
        h.click(down);
        assert_eq!(h.project.layers[2].id, ids[1]);
        assert_eq!(h.cur, None);
        assert!(h.changed);
    }

    /// Regression: row cells that were a few pixels wider than their column used to widen the row,
    /// which widened the resizable side panel by a few pixels every frame until it filled the window.
    #[test]
    fn rows_never_widen_the_side_panel() {
        let ctx = egui::Context::default();
        let mut project = project_with(60);
        let mut cur = None;
        let mut widths = Vec::new();
        for _ in 0..15 {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0))), ..Default::default() };
            ctx.run_ui(input, |ui| {
                let side = egui::Panel::right("side").default_size(400.0).min_size(320.0).show(ui, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        layer_table(ui, &mut project.layers, &mut cur, 900.0);
                    });
                });
                widths.push(side.response.rect.width());
            })
            .drop_without_applying_deltas();
        }
        assert!(widths.iter().all(|w| (w - widths[0]).abs() < 0.5), "side panel width changed across frames: {widths:?}");
        assert!(widths[0] < 500.0, "{widths:?}");
    }

    #[test]
    fn list_scrolls_instead_of_growing_with_many_layers() {
        let few = Harness::new(2, 900.0);
        let many = Harness::new(100, 900.0);
        let sp = egui::Style::default().spacing;
        let header_and_rows = |n: f32| (n + 1.0) * (sp.interact_size.y + sp.item_spacing.y);
        assert!((few.list_rect.height() - header_and_rows(2.0)).abs() < 8.0, "{}", few.list_rect.height());
        assert!(many.list_rect.height() <= header_and_rows(0.0) + MAX_LIST_HEIGHT + 8.0, "{}", many.list_rect.height());
        assert!(many.list_rect.height() > few.list_rect.height());
        let short = Harness::new(100, 200.0);
        assert!(short.list_rect.height() < many.list_rect.height());
    }
}
