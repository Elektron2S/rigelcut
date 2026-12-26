//! Direct manipulation on the canvas: the selection's scale and rotation
//! handles, smart alignment guides and the live size readout.

use super::*;
use crate::arrange;

/// Screen distance within which edges and centres snap together.
const SNAP_PX: f64 = 6.0;
const HANDLE_HIT_PX: f32 = 8.0;
const ROTATE_STEM_PX: f32 = 24.0;
/// Shortest side that still gets a handle in its middle.
const EDGE_HANDLE_MIN_PX: f32 = 40.0;
const ROTATE_STEP_DEG: f64 = 15.0;
const ROTATE_COARSE_STEP_DEG: f64 = 45.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Handle {
    Rotate,
    /// Drags the point `corner` of the selection box (a corner or the middle of
    /// an edge) while `anchor`, on the opposite side, stays put.
    Scale { corner: P, anchor: P },
}

impl App {
    /// The selection's handles with their screen positions, in hit-test order.
    pub(super) fn handles(&self) -> Vec<(Handle, Pos2)> {
        let bb = self.sel_bbox();
        if bb.is_empty() {
            return Vec::new();
        }
        let scale = |fx: f64, fy: f64| {
            let corner = bb.at(fx, fy);
            (Handle::Scale { corner, anchor: bb.at(1.0 - fx, 1.0 - fy) }, self.to_screen(corner))
        };
        let mut out = vec![scale(0.0, 0.0), scale(1.0, 0.0), scale(1.0, 1.0), scale(0.0, 1.0)];
        // A flat selection has nothing to stretch across its missing side.
        if bb.width() as f32 * self.zoom >= EDGE_HANDLE_MIN_PX && bb.height() > 1e-9 {
            out.extend([scale(0.5, 0.0), scale(0.5, 1.0)]);
        }
        if bb.height() as f32 * self.zoom >= EDGE_HANDLE_MIN_PX && bb.width() > 1e-9 {
            out.extend([scale(0.0, 0.5), scale(1.0, 0.5)]);
        }
        out.push((Handle::Rotate, self.to_screen(bb.at(0.5, 1.0)) - Vec2::new(0.0, ROTATE_STEM_PX)));
        out
    }

    pub(super) fn handle_at(&self, s: Pos2) -> Option<Handle> {
        let near = self.handles().into_iter().map(|(h, p)| (h, p.distance(s))).filter(|(_, d)| *d < HANDLE_HIT_PX);
        near.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(h, _)| h)
    }

    /// Boxes a dragged selection can align with: the other visible objects and the bed.
    pub(super) fn snap_targets(&self) -> Vec<BBox> {
        self.project
            .objects
            .iter()
            .filter(|o| !self.sel.contains(&o.id) && self.project.layer(o.layer).is_some_and(|l| l.visible))
            .map(|o| o.bbox())
            .filter(|b| !b.is_empty())
            .chain([self.bed_bbox()])
            .collect()
    }

    /// The drag that starts on `handle` with the pointer at `w`.
    pub(super) fn handle_drag(&self, handle: Handle, w: P) -> Drag {
        let orig = self.sel_transforms();
        match handle {
            Handle::Scale { corner, anchor } => {
                let bb = self.sel_bbox();
                Drag::Scale { anchor, corner, size: (bb.width(), bb.height()), orig, targets: self.snap_targets(), snapped: [None; 2] }
            }
            Handle::Rotate => {
                let center = self.sel_bbox().center();
                Drag::Rotate { center, from: angle_deg(center, w), turned: 0.0, orig }
            }
        }
    }

    /// Applies the current move / scale / rotate drag for a pointer at `w`.
    /// Alignment with other objects wins over the grid; Alt turns both off.
    pub(super) fn drag_to(&mut self, w: P, grid: Option<f64>, modifiers: Modifiers) {
        let smart = self.settings.smart_guides && !modifiers.alt;
        let threshold = SNAP_PX / self.zoom as f64;
        let (t, orig) = match &mut self.drag {
            Drag::Move { start, start_bb, orig, targets } => {
                let raw = (w.x - start.x, w.y - start.y);
                let mut d = match grid {
                    Some(g) if !start_bb.is_empty() => arrange::snap_move(start_bb.min, raw, g),
                    _ => raw,
                };
                if smart && !start_bb.is_empty() {
                    let (x, y) = arrange::smart_snap(&start_bb.translated(P::new(raw.0, raw.1)), targets, threshold);
                    d = (x.map_or(d.0, |x| raw.0 + x), y.map_or(d.1, |y| raw.1 + y));
                }
                (Affine::translate(d.0, d.1), orig.clone())
            }
            Drag::Scale { anchor, corner, size, orig, targets, snapped } => {
                let mut p = grid.map_or(w, |g| arrange::snap_point(w, g));
                let span = (corner.x - anchor.x, corner.y - anchor.y);
                let active = [span.0.abs() > 1e-9, span.1.abs() > 1e-9];
                let shift_to = |v: f64, axis: usize| {
                    (smart && active[axis]).then(|| arrange::snap_shift(&[v], targets, axis == 0, threshold)).flatten()
                };
                let (mut dx, mut dy) = (shift_to(w.x, 0), shift_to(w.y, 1));
                let locked = self.lock_ratio != modifiers.shift;
                if locked {
                    // The common factor moves every side, and a snap may move none of
                    // them further than the threshold from where the pointer put it.
                    let factor = |v: f64, a: f64, s: f64, on: bool| if on { ((v - a) / s).abs() } else { 0.0 };
                    let asked = factor(w.x, anchor.x, span.0, active[0]).max(factor(w.y, anchor.y, span.1, active[1]));
                    let long = size.0.max(size.1);
                    let fits = |f: f64| (f - asked).abs() * long <= threshold;
                    dx = dx.filter(|d| fits(factor(w.x + d, anchor.x, span.0, true)));
                    dy = dy.filter(|d| fits(factor(w.y + d, anchor.y, span.1, true)));
                }
                if let Some(d) = dx {
                    p.x = w.x + d;
                }
                if let Some(d) = dy {
                    p.y = w.y + d;
                }
                *snapped = [dx.map(|_| p.x), dy.map(|_| p.y)];
                let fx = active[0].then_some((p.x - anchor.x) / span.0);
                let fy = active[1].then_some((p.y - anchor.y) / span.1);
                let (sx, sy) = if locked {
                    // A snapped axis decides the common factor, so it stays on its guide.
                    let lead = match (dx, dy) {
                        (Some(a), Some(b)) => if a.abs() <= b.abs() { fx } else { fy },
                        (Some(_), None) => fx,
                        (None, Some(_)) => fy,
                        (None, None) => None,
                    };
                    let s = lead.map(f64::abs).or_else(|| [fx, fy].into_iter().flatten().map(f64::abs).reduce(f64::max)).unwrap_or(1.0);
                    (s, s)
                } else {
                    (fx.unwrap_or(1.0), fy.unwrap_or(1.0))
                };
                (Affine::scale_about(sx.max(0.001), sy.max(0.001), *anchor), orig.clone())
            }
            Drag::Rotate { center, from, turned, orig } => {
                // shortest way round, in (-180, 180]
                let mut deg = 180.0 - (180.0 - (angle_deg(*center, w) - *from)).rem_euclid(360.0);
                let step = if modifiers.ctrl && modifiers.alt {
                    Some(ROTATE_COARSE_STEP_DEG)
                } else {
                    (modifiers.ctrl || modifiers.shift).then_some(ROTATE_STEP_DEG)
                };
                if let Some(step) = step {
                    deg = (deg / step).round() * step;
                }
                *turned = deg;
                (Affine::rotate_about(deg, *center), orig.clone())
            }
            _ => return,
        };
        self.apply_orig(&orig, t);
    }

    /// Guides to show for the current drag.
    pub(super) fn drag_guides(&self) -> Vec<arrange::Guide> {
        match &self.drag {
            Drag::Move { targets, .. } => arrange::alignment_guides(&self.sel_bbox(), targets),
            Drag::Scale { targets, snapped, .. } => {
                let mut guides = arrange::alignment_guides(&self.sel_bbox(), targets);
                guides.retain(|g| snapped[usize::from(!g.vertical)].is_some_and(|at| (at - g.at).abs() < 1e-6));
                guides
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn draw_selection(&self, painter: &egui::Painter, accent: Color32, alt: bool) {
        let sb = self.sel_bbox();
        if sb.is_empty() {
            return;
        }
        if self.settings.smart_guides && !alt {
            let stroke = Stroke::new(1.0, Color32::from_rgb(236, 72, 153));
            for g in self.drag_guides() {
                let (a, b) = if g.vertical {
                    (P::new(g.at, g.from), P::new(g.at, g.to))
                } else {
                    (P::new(g.from, g.at), P::new(g.to, g.at))
                };
                let (a, b) = (self.to_screen(a), self.to_screen(b));
                painter.line_segment([a, b], stroke);
                for p in [a, b] {
                    painter.line_segment([p + Vec2::splat(-3.0), p + Vec2::splat(3.0)], stroke);
                    painter.line_segment([p + Vec2::new(-3.0, 3.0), p + Vec2::new(3.0, -3.0)], stroke);
                }
            }
        }

        let r = Rect::from_two_pos(self.to_screen(sb.min), self.to_screen(sb.max)).expand(3.0);
        let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        painter.extend(Shape::dashed_line(&pts, Stroke::new(1.0, accent), 5.0, 4.0));
        // Handles get out of the way while the selection is being moved.
        if self.tool == Tool::Select && !matches!(self.drag, Drag::Move { .. }) {
            let outline = Stroke::new(1.5, accent);
            for (handle, s) in self.handles() {
                match handle {
                    Handle::Rotate => {
                        painter.line_segment([Pos2::new(s.x, r.top()), s], Stroke::new(1.0, accent));
                        painter.circle(s, 5.5, Color32::WHITE, outline);
                        painter.circle_filled(s, 1.5, accent);
                    }
                    Handle::Scale { .. } => {
                        painter.rect(Rect::from_center_size(s, Vec2::splat(8.0)), 2.0, Color32::WHITE, outline, StrokeKind::Middle);
                    }
                }
            }
        }

        let mut text = format!("{:.2} × {:.2} mm", sb.width(), sb.height());
        if let Drag::Rotate { turned, .. } = self.drag {
            text = format!("{turned:.1}°  ·  {text}");
        }
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
        let badge = Align2::CENTER_TOP.anchor_size(r.center_bottom() + Vec2::new(0.0, 9.0), galley.size() + Vec2::new(12.0, 6.0));
        painter.rect_filled(badge, 4.0, BLUE);
        painter.galley(badge.min + Vec2::new(6.0, 3.0), galley, Color32::WHITE);
    }

    /// Cursor shape and hint for the handle under the pointer or being dragged.
    pub(super) fn handle_feedback(&self, ctx: &egui::Context, resp: egui::Response) {
        if self.tool != Tool::Select {
            return;
        }
        let resize = |corner: P, anchor: P| {
            let (dx, dy) = (corner.x - anchor.x, corner.y - anchor.y);
            if dy == 0.0 {
                egui::CursorIcon::ResizeHorizontal
            } else if dx == 0.0 {
                egui::CursorIcon::ResizeVertical
            } else if (dx > 0.0) == (dy > 0.0) {
                egui::CursorIcon::ResizeNeSw
            } else {
                egui::CursorIcon::ResizeNwSe
            }
        };
        match &self.drag {
            Drag::Rotate { .. } => ctx.set_cursor_icon(egui::CursorIcon::Grabbing),
            Drag::Scale { corner, anchor, .. } => ctx.set_cursor_icon(resize(*corner, *anchor)),
            Drag::None => match resp.hover_pos().and_then(|p| self.handle_at(p)) {
                Some(Handle::Rotate) => {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    resp.on_hover_text_at_pointer(i18n::t("canvas.rotate_tip"));
                }
                Some(Handle::Scale { corner, anchor }) => {
                    ctx.set_cursor_icon(resize(corner, anchor));
                    resp.on_hover_text_at_pointer(i18n::t("canvas.scale_tip"));
                }
                None => {}
            },
            _ => {}
        }
    }
}

/// Direction from `center` to `p`, degrees counter-clockwise from +X.
fn angle_deg(center: P, p: P) -> f64 {
    (p.y - center.y).atan2(p.x - center.x).to_degrees()
}
