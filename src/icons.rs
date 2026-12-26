//! Line icons drawn with one stroke weight, so every button looks the same whatever
//! emoji fonts the system has.

use std::f32::consts::TAU;

use eframe::egui::{self, vec2, Atom, Button, Color32, Painter, Pos2, Rect, Response, Shape, Stroke, Ui, Vec2};

pub const SIZE: f32 = 14.0;
pub const WEIGHT: f32 = 1.4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Select,
    Rect,
    Ellipse,
    Import,
    Save,
    TestGrid,
    Edit,
    MirrorH,
    MirrorV,
    RotateCcw,
    RotateCw,
    Center,
    Trash,
    Array,
    Fill,
    Magnet,
    Lock,
    Preview,
    Fit,
    Info,
    Wifi,
    Home,
    Unlock,
    Frame,
    Play,
    Pause,
    Stop,
    Pulse,
    Link,
    ChevronUp,
    ChevronDown,
    /// Jog arrow; the angle is in degrees counter-clockwise from "right".
    Arrow(i16),
}

impl Icon {
    #[cfg(test)]
    const ALL: [Icon; 32] = [
        Icon::Select, Icon::Rect, Icon::Ellipse, Icon::Import, Icon::Save, Icon::TestGrid, Icon::Edit,
        Icon::MirrorH, Icon::MirrorV, Icon::RotateCcw, Icon::RotateCw, Icon::Center, Icon::Trash,
        Icon::Array, Icon::Fill, Icon::Magnet, Icon::Lock, Icon::Preview, Icon::Fit, Icon::Info, Icon::Wifi,
        Icon::Home, Icon::Unlock, Icon::Frame, Icon::Play, Icon::Pause, Icon::Stop, Icon::Pulse, Icon::Link,
        Icon::ChevronUp, Icon::ChevronDown, Icon::Arrow(45),
    ];
}

/// Draw `icon` inside the square `rect`.
pub fn paint(painter: &Painter, rect: Rect, color: Color32, icon: Icon) {
    let unit = rect.width().min(rect.height()) / 16.0;
    let origin = rect.center() - Vec2::splat(8.0 * unit);
    let at = |x: f32, y: f32| origin + vec2(x, y) * unit;
    let stroke = Stroke::new(WEIGHT, color);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let closed = |points: &[(f32, f32)]| {
        painter.add(Shape::closed_line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let solid = |points: &[(f32, f32)]| {
        painter.add(Shape::convex_polygon(points.iter().map(|&(x, y)| at(x, y)).collect(), color, Stroke::NONE));
    };
    let boxed = |x: f32, y: f32, w: f32, h: f32| closed(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)]);
    // angles in degrees, counter-clockwise on screen from "right"
    let arc_points = |cx: f32, cy: f32, r: f32, from: f32, to: f32| -> Vec<Pos2> {
        (0..=24)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / 24.0) / 360.0 * TAU;
                at(cx + r * a.cos(), cy - r * a.sin())
            })
            .collect()
    };
    let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| {
        painter.add(Shape::line(arc_points(cx, cy, r, from, to), stroke));
    };
    let circle = |cx: f32, cy: f32, r: f32| {
        painter.circle_stroke(at(cx, cy), r * unit, stroke);
    };
    let dot = |cx: f32, cy: f32, r: f32| {
        painter.circle_filled(at(cx, cy), r * unit, color);
    };

    match icon {
        Icon::Select => closed(&[(3.5, 2.0), (12.5, 9.0), (8.5, 9.5), (10.5, 14.0), (8.5, 14.5), (6.5, 10.5), (3.5, 13.0)]),
        Icon::Rect => boxed(2.0, 3.5, 12.0, 9.0),
        Icon::Ellipse => circle(8.0, 8.0, 6.0),
        Icon::Import => {
            closed(&[(2.0, 3.0), (6.0, 3.0), (7.5, 5.0), (14.0, 5.0), (14.0, 13.0), (2.0, 13.0)]);
            line(&[(8.0, 7.0), (8.0, 11.0)]);
            line(&[(6.0, 9.0), (8.0, 11.0), (10.0, 9.0)]);
        }
        Icon::Save => {
            closed(&[(2.5, 2.5), (11.0, 2.5), (13.5, 5.0), (13.5, 13.5), (2.5, 13.5)]);
            line(&[(5.0, 2.5), (5.0, 6.0), (10.0, 6.0), (10.0, 2.5)]);
            line(&[(4.5, 13.5), (4.5, 9.5), (11.5, 9.5), (11.5, 13.5)]);
        }
        Icon::TestGrid | Icon::Array => {
            let filled = icon == Icon::TestGrid;
            for (i, (x, y)) in [(2.0, 2.0), (9.5, 2.0), (2.0, 9.5), (9.5, 9.5)].into_iter().enumerate() {
                if filled && i == 3 {
                    solid(&[(x, y), (x + 4.5, y), (x + 4.5, y + 4.5), (x, y + 4.5)]);
                } else {
                    boxed(x, y, 4.5, 4.5);
                }
            }
        }
        Icon::Edit => {
            closed(&[(11.0, 2.0), (14.0, 5.0), (5.5, 13.5), (2.0, 14.0), (2.5, 10.5)]);
            line(&[(9.0, 4.0), (12.0, 7.0)]);
        }
        Icon::MirrorH => {
            line(&[(8.0, 1.5), (8.0, 14.5)]);
            closed(&[(5.5, 4.0), (5.5, 12.0), (1.5, 12.0)]);
            closed(&[(10.5, 4.0), (10.5, 12.0), (14.5, 12.0)]);
        }
        Icon::MirrorV => {
            line(&[(1.5, 8.0), (14.5, 8.0)]);
            closed(&[(4.0, 5.5), (12.0, 5.5), (12.0, 1.5)]);
            closed(&[(4.0, 10.5), (12.0, 10.5), (12.0, 14.5)]);
        }
        Icon::RotateCcw => {
            arc(8.0, 8.5, 5.0, 150.0, -150.0);
            line(&[(2.0, 2.5), (3.7, 6.0), (7.0, 5.0)]);
        }
        Icon::RotateCw => {
            arc(8.0, 8.5, 5.0, 30.0, 330.0);
            line(&[(14.0, 2.5), (12.3, 6.0), (9.0, 5.0)]);
        }
        Icon::Center => {
            circle(8.0, 8.0, 4.0);
            dot(8.0, 8.0, 1.3);
            line(&[(8.0, 1.0), (8.0, 4.0)]);
            line(&[(8.0, 12.0), (8.0, 15.0)]);
            line(&[(1.0, 8.0), (4.0, 8.0)]);
            line(&[(12.0, 8.0), (15.0, 8.0)]);
        }
        Icon::Trash => {
            line(&[(2.0, 4.0), (14.0, 4.0)]);
            line(&[(5.5, 4.0), (6.0, 2.0), (10.0, 2.0), (10.5, 4.0)]);
            line(&[(3.5, 4.0), (4.5, 14.0), (11.5, 14.0), (12.5, 4.0)]);
            line(&[(6.5, 7.0), (6.8, 11.0)]);
            line(&[(9.5, 7.0), (9.2, 11.0)]);
        }
        Icon::Fill => {
            boxed(2.0, 2.0, 12.0, 12.0);
            for (x, y) in [(5.5, 5.5), (10.5, 5.5), (5.5, 10.5), (10.5, 10.5)] {
                dot(x, y, 1.5);
            }
        }
        Icon::Magnet => {
            let mut outer = vec![at(3.0, 2.0)];
            outer.extend(arc_points(8.0, 8.5, 5.0, 180.0, 360.0));
            outer.push(at(13.0, 2.0));
            painter.add(Shape::line(outer, stroke));
            let mut inner = vec![at(6.0, 2.0)];
            inner.extend(arc_points(8.0, 8.5, 2.0, 180.0, 360.0));
            inner.push(at(10.0, 2.0));
            painter.add(Shape::line(inner, stroke));
            line(&[(3.0, 2.0), (6.0, 2.0)]);
            line(&[(10.0, 2.0), (13.0, 2.0)]);
            line(&[(3.0, 5.0), (6.0, 5.0)]);
            line(&[(10.0, 5.0), (13.0, 5.0)]);
        }
        Icon::Lock => {
            boxed(3.0, 7.0, 10.0, 7.0);
            line(&[(5.0, 7.0), (5.0, 5.0)]);
            arc(8.0, 5.0, 3.0, 180.0, 0.0);
            line(&[(11.0, 5.0), (11.0, 7.0)]);
        }
        Icon::Unlock => {
            boxed(3.0, 7.0, 10.0, 7.0);
            line(&[(5.0, 7.0), (5.0, 4.5)]);
            arc(8.0, 4.5, 3.0, 180.0, 0.0);
        }
        Icon::Preview => {
            let mut eye = arc_points(8.0, 13.0, 8.6, 143.0, 37.0);
            eye.extend(arc_points(8.0, 3.0, 8.6, -37.0, -143.0));
            painter.add(Shape::closed_line(eye, stroke));
            circle(8.0, 8.0, 2.2);
        }
        Icon::Fit => {
            line(&[(2.0, 5.5), (2.0, 2.0), (5.5, 2.0)]);
            line(&[(10.5, 2.0), (14.0, 2.0), (14.0, 5.5)]);
            line(&[(14.0, 10.5), (14.0, 14.0), (10.5, 14.0)]);
            line(&[(5.5, 14.0), (2.0, 14.0), (2.0, 10.5)]);
        }
        Icon::Info => {
            circle(8.0, 8.0, 6.5);
            line(&[(8.0, 7.0), (8.0, 11.5)]);
            dot(8.0, 4.7, 1.0);
        }
        Icon::Wifi => {
            for r in [4.0, 7.5] {
                arc(8.0, 12.5, r, 135.0, 45.0);
            }
            dot(8.0, 12.5, 1.4);
        }
        Icon::Home => {
            line(&[(1.5, 8.0), (8.0, 2.0), (14.5, 8.0)]);
            line(&[(3.5, 6.5), (3.5, 14.0), (12.5, 14.0), (12.5, 6.5)]);
            line(&[(6.5, 14.0), (6.5, 10.0), (9.5, 10.0), (9.5, 14.0)]);
        }
        Icon::Frame => {
            for (a, b) in [(2.0, 5.0), (6.5, 9.5), (11.0, 14.0)] {
                line(&[(a, 2.0), (b, 2.0)]);
                line(&[(a, 14.0), (b, 14.0)]);
                line(&[(2.0, a), (2.0, b)]);
                line(&[(14.0, a), (14.0, b)]);
            }
        }
        Icon::Play => solid(&[(4.0, 2.5), (13.5, 8.0), (4.0, 13.5)]),
        Icon::Pause => {
            solid(&[(3.5, 3.0), (6.5, 3.0), (6.5, 13.0), (3.5, 13.0)]);
            solid(&[(9.5, 3.0), (12.5, 3.0), (12.5, 13.0), (9.5, 13.0)]);
        }
        Icon::Stop => solid(&[(3.5, 3.5), (12.5, 3.5), (12.5, 12.5), (3.5, 12.5)]),
        Icon::Pulse => {
            dot(8.0, 8.0, 2.5);
            for i in 0..8 {
                let (s, c) = (i as f32 / 8.0 * TAU).sin_cos();
                line(&[(8.0 + 4.5 * c, 8.0 + 4.5 * s), (8.0 + 6.8 * c, 8.0 + 6.8 * s)]);
            }
        }
        Icon::Link => {
            line(&[(7.0, 4.5), (9.5, 2.0), (14.0, 6.5), (10.5, 10.0), (8.5, 8.0)]);
            line(&[(9.0, 11.5), (6.5, 14.0), (2.0, 9.5), (5.5, 6.0), (7.5, 8.0)]);
        }
        Icon::ChevronUp => line(&[(3.5, 10.5), (8.0, 5.5), (12.5, 10.5)]),
        Icon::ChevronDown => line(&[(3.5, 5.5), (8.0, 10.5), (12.5, 5.5)]),
        Icon::Arrow(degrees) => {
            let (s, c) = (f32::from(degrees) / 360.0 * TAU).sin_cos();
            // rotate a right-pointing arrow about the centre (screen y is down)
            let turn = |x: f32, y: f32| (8.0 + x * c + y * s, 8.0 - x * s + y * c);
            line(&[turn(-6.0, 0.0), turn(6.0, 0.0)]);
            line(&[turn(1.5, -4.5), turn(6.0, 0.0), turn(1.5, 4.5)]);
        }
    }
}

/// A button showing an [`Icon`], optionally followed by a label.
pub struct IconButton {
    icon: Icon,
    label: String,
    /// What screen readers call a button that has no visible label.
    name: String,
    selected: Option<bool>,
    fill: Option<Color32>,
    color: Option<Color32>,
}

impl IconButton {
    pub fn new(icon: Icon, label: impl Into<String>) -> Self {
        Self { icon, label: label.into(), name: String::new(), selected: None, fill: None, color: None }
    }

    /// An icon-only button, announced as `name`.
    pub fn icon(icon: Icon, name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Self::new(icon, String::new()) }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Solid button with `color` for both the icon and the label.
    pub fn solid(mut self, fill: Color32, color: Color32) -> Self {
        self.fill = Some(fill);
        self.color = Some(color);
        self
    }
}

impl egui::Widget for IconButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let slot = egui::IdSalt::new("rigelcut_icon");
        let atom = Atom::custom(slot, Vec2::splat(SIZE));
        let mut button = if self.label.is_empty() {
            Button::new(atom)
        } else {
            let mut text = egui::RichText::new(self.label);
            if let Some(color) = self.color {
                text = text.color(color).strong();
            }
            Button::new((atom, text))
        };
        if let Some(selected) = self.selected {
            button = button.selected(selected);
        }
        if let Some(fill) = self.fill {
            button = button.fill(fill);
        }
        let shown = button.atom_ui(ui);
        if let Some(rect) = shown.rect(slot)
            && ui.is_rect_visible(rect)
        {
            let visuals = ui.style().interact_selectable(&shown.response, self.selected.unwrap_or(false));
            let color = self.color.unwrap_or(visuals.fg_stroke.color);
            paint(ui.painter(), rect, color, self.icon);
        }
        if !self.name.is_empty() {
            let enabled = ui.is_enabled();
            shown.response.widget_info(|| match self.selected {
                Some(selected) => egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, &self.name),
                None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, &self.name),
            });
        }
        shown.response
    }
}

/// Add `button` as a toggle that flips `on` when clicked.
pub fn toggle(ui: &mut Ui, on: &mut bool, button: IconButton) -> Response {
    let mut response = ui.add(button.selected(*on));
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
}

/// A stand-alone icon in the current text colour.
pub fn show(ui: &mut Ui, icon: Icon) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(SIZE), egui::Sense::hover());
    paint(ui.painter(), rect, ui.visuals().text_color(), icon);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_draws_inside_its_square() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(egui::pos2(20.0, 20.0), Vec2::splat(SIZE));
        for icon in Icon::ALL {
            let mut out = ctx.run_ui(Default::default(), |ui| paint(ui.painter(), rect, Color32::WHITE, icon));
            out.textures_delta.clear();
            let drawn = out.shapes.iter().map(|s| s.shape.visual_bounding_rect()).fold(Rect::NOTHING, Rect::union);
            assert!(drawn.is_positive(), "{icon:?} draws nothing");
            assert!(rect.expand(WEIGHT + 1.0).contains_rect(drawn), "{icon:?} spills out: {drawn:?}");
        }
    }

    #[test]
    fn icon_only_buttons_are_named_for_screen_readers() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut on = true;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            ui.add(IconButton::icon(Icon::Trash, "Delete"));
            toggle(ui, &mut on, IconButton::icon(Icon::Lock, "Lock aspect ratio"));
        });
        out.textures_delta.clear();
        let nodes = out.platform_output.accesskit_update.expect("accessibility tree").nodes;
        for name in ["Delete", "Lock aspect ratio"] {
            assert!(nodes.iter().any(|(_, node)| node.label() == Some(name)), "{name} is not announced");
        }
    }

    #[test]
    fn toggle_flips_on_click() {
        let ctx = egui::Context::default();
        let mut on = false;
        let mut frame = |events: Vec<egui::Event>| {
            let mut centre = Pos2::ZERO;
            let input = egui::RawInput { events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| centre = toggle(ui, &mut on, IconButton::icon(Icon::Lock, "Lock")).rect.center());
            out.textures_delta.clear();
            centre
        };
        let pos = frame(Vec::new());
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(vec![button(false)]);
        assert!(on);
    }
}
