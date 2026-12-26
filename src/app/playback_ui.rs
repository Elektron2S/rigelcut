use eframe::egui::{self, Align2, Color32, Key, Modifiers, Pos2, Rect, Stroke, Vec2};

use crate::gcode::{self, Seg, Stats};
use crate::geom::P;
use crate::i18n;

use super::{App, LivePreview, Preview};

const SPEEDS: [u32; 6] = [1, 2, 5, 10, 25, 50];

#[derive(Debug, PartialEq)]
pub(super) struct PlaybackHead {
    pub pos: P,
    pub burning: bool,
    pub power: Option<u32>,
    pub seg_idx: usize,
}

pub(super) fn sample_playback_head(segs: &[Seg], t: f64) -> Option<PlaybackHead> {
    let last = segs.last()?;
    if t.is_nan() {
        return None;
    }
    let (seg_idx, pos) = if t <= 0.0 {
        (0, segs[0].a)
    } else if t >= last.t_end {
        (segs.len() - 1, last.b)
    } else {
        let i = segs.partition_point(|seg| seg.t_end <= t);
        let seg = segs[i];
        let start = i.checked_sub(1).map_or(0.0, |prev| segs[prev].t_end);
        let f = (t - start) / (seg.t_end - start);
        (
            i,
            P::new(
                seg.a.x + (seg.b.x - seg.a.x) * f,
                seg.a.y + (seg.b.y - seg.a.y) * f,
            ),
        )
    };
    let power = segs[seg_idx].s;
    Some(PlaybackHead {
        pos,
        burning: power.is_some(),
        power,
        seg_idx,
    })
}

pub(super) fn advance_playback(
    preview_t: f32,
    dt_secs: f32,
    speed: f32,
    total_secs: f64,
) -> (f32, bool) {
    if !total_secs.is_finite() || total_secs <= 0.0 {
        return (preview_t, false);
    }
    let t = (f64::from(preview_t) + f64::from(dt_secs.max(0.0)) * f64::from(speed) / total_secs)
        .clamp(0.0, 1.0) as f32;
    (t, t < 1.0)
}

impl App {
    pub(super) fn begin_live_preview(&mut self, segs: Vec<Seg>, stats: Stats, sd: bool) {
        self.preview_playing = false;
        self.preview_task = None;
        self.live_preview = Some(LivePreview {
            path: Preview {
                segs,
                stats,
                texture: None,
            },
            sd,
        });
    }

    pub(super) fn displayed_preview(&self) -> Option<&Preview> {
        self.live_preview
            .as_ref()
            .map(|live| &live.path)
            .or(self.preview.as_ref())
    }

    pub(super) fn preview_seconds(&self) -> f64 {
        if let Some(live) = &self.live_preview {
            let Some(job) = self.machine.job() else {
                return 0.0;
            };
            if live.sd {
                return live.path.stats.seconds * f64::from(job.fraction().clamp(0.0, 1.0));
            }
            let segs = &live.path.segs;
            let completed = segs.partition_point(|seg| seg.command <= job.done);
            return segs[..completed].last().map_or(0.0, |seg| seg.t_end);
        }
        self.preview
            .as_ref()
            .map_or(0.0, |p| p.stats.seconds * f64::from(self.preview_t))
    }

    fn ready_playback(&self) -> Option<&Preview> {
        self.preview.as_ref().filter(|p| {
            self.preview_rev == self.rev
                && !p.segs.is_empty()
                && p.stats.seconds.is_finite()
                && p.stats.seconds > 0.0
        })
    }

    pub(super) fn close_playback(&mut self) {
        self.show_preview = false;
        self.preview_playing = false;
    }

    fn toggle_playback(&mut self) {
        if self.preview_playing {
            self.preview_playing = false;
        } else if self.ready_playback().is_some() {
            if self.preview_t >= 1.0 {
                self.preview_t = 0.0;
            }
            self.preview_playing = true;
        }
    }

    pub(super) fn playback_shortcut(&mut self, ctx: &egui::Context) {
        if !self.show_preview
            || self.live_preview.is_some()
            || self.ready_playback().is_none()
            || self.pending_unsaved.is_some()
            || ctx.egui_wants_keyboard_input()
        {
            return;
        }
        let pressed = ctx.input_mut(|input| {
            let mut pressed = false;
            input.events.retain(|event| {
                if let egui::Event::Key {
                    key: Key::Space,
                    pressed: true,
                    repeat,
                    modifiers: Modifiers::NONE,
                    ..
                } = event
                {
                    pressed |= !repeat;
                    false
                } else {
                    true
                }
            });
            pressed
        });
        if pressed {
            self.toggle_playback();
            if self.preview_playing {
                self.preview_started_frame = Some(ctx.cumulative_frame_nr());
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn playback_timeline(&mut self, ctx: &egui::Context, canvas: Rect) {
        if !self.show_preview {
            self.preview_playing = false;
            return;
        }
        let live = self.live_preview.is_some();
        let manual_duration = self.ready_playback().map(|p| p.stats.seconds);
        let duration = if live {
            self.displayed_preview().map(|p| p.stats.seconds)
        } else {
            manual_duration
        };
        if live {
            self.preview_playing = false;
        } else if self.preview_playing
            && self.preview_started_frame != Some(ctx.cumulative_frame_nr())
        {
            let dt = ctx.input(|input| input.unstable_dt.min(0.1));
            (self.preview_t, self.preview_playing) = advance_playback(
                self.preview_t,
                dt,
                self.preview_speed as f32,
                duration.unwrap_or_default(),
            );
        }
        let inset = canvas.shrink(8.0);
        if !inset.is_positive() {
            return;
        }
        let width = (inset.width() - 20.0).clamp(1.0, 460.0);
        egui::Area::new(egui::Id::unique("burn_playback"))
            .order(egui::Order::Foreground)
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(inset.center_bottom())
            .constrain_to(inset)
            .show(ctx, |ui| {
                ui.set_clip_rect(canvas);
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .corner_radius(8)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !live && manual_duration.is_some(),
                                    egui::Button::new(i18n::t("laser.playback_rewind")),
                                )
                                .clicked()
                            {
                                self.preview_t = 0.0;
                                self.preview_playing = false;
                            }
                            let label = if self.preview_playing {
                                i18n::t("laser.playback_pause")
                            } else {
                                i18n::t("laser.playback_play")
                            };
                            if ui
                                .add_enabled(
                                    !live && manual_duration.is_some(),
                                    egui::Button::new(label),
                                )
                                .clicked()
                            {
                                self.toggle_playback();
                            }
                            ui.add_enabled_ui(!live, |ui| {
                                egui::ComboBox::from_id_salt("speed")
                                    .width(48.0)
                                    .selected_text(format!("{}x", self.preview_speed))
                                    .show_ui(ui, |ui| {
                                        for speed in SPEEDS {
                                            ui.selectable_value(
                                                &mut self.preview_speed,
                                                speed,
                                                format!("{speed}x"),
                                            );
                                        }
                                    })
                                    .response
                                    .on_hover_text(i18n::t("laser.playback_speed"))
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button(i18n::t("laser.playback_close")).clicked() {
                                        self.close_playback();
                                    }
                                },
                            );
                        });
                        ui.add_space(3.0);
                        let live_elapsed = self.preview_seconds();
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().slider_width = (width - 145.0).max(24.0);
                            let mut live_t = duration
                                .filter(|total| *total > 0.0)
                                .map_or(0.0, |total| (live_elapsed / total).clamp(0.0, 1.0) as f32);
                            let progress = if live {
                                &mut live_t
                            } else {
                                &mut self.preview_t
                            };
                            let scrub = ui
                                .add_enabled(
                                    !live && manual_duration.is_some(),
                                    egui::Slider::new(progress, 0.0..=1.0)
                                        .trailing_fill(true)
                                        .show_value(false),
                                )
                                .on_hover_text(i18n::t("laser.preview_progress"));
                            if scrub.changed() || scrub.is_pointer_button_down_on() {
                                self.preview_playing = false;
                            }
                            if let Some(total) = duration {
                                let elapsed = if live {
                                    live_elapsed
                                } else {
                                    total * f64::from(self.preview_t)
                                };
                                ui.label(format!(
                                    "{} / {}",
                                    gcode::fmt_duration(elapsed),
                                    gcode::fmt_duration(total)
                                ));
                            } else if self.preview_rev != self.rev || self.preview.is_none() {
                                ui.weak(i18n::t("laser.playback_loading"));
                            } else {
                                ui.weak(i18n::t("laser.playback_empty"));
                            }
                        });
                        if live {
                            ui.label(egui::RichText::new(i18n::t("laser.playback_live")).strong());
                        } else if let Some(head) = duration.and_then(|total| {
                            self.ready_playback().and_then(|p| {
                                sample_playback_head(&p.segs, total * f64::from(self.preview_t))
                            })
                        }) {
                            ui.colored_label(
                                head_color(head.burning, ui.visuals().dark_mode),
                                if head.burning {
                                    i18n::t("laser.playback_burning")
                                } else {
                                    i18n::t("laser.playback_travel")
                                },
                            );
                        }
                    });
            });
        if self.preview_playing {
            ctx.request_repaint();
        }
    }
}

fn head_color(burning: bool, dark: bool) -> Color32 {
    match (burning, dark) {
        (true, true) => Color32::from_rgb(255, 166, 88),
        (true, false) => Color32::from_rgb(171, 64, 11),
        (false, true) => Color32::from_rgb(114, 226, 242),
        (false, false) => Color32::from_rgb(0, 108, 126),
    }
}

pub(super) fn draw_playback_head(
    painter: &egui::Painter,
    from: Pos2,
    pos: Pos2,
    head: &PlaybackHead,
    max_power: u32,
    dark: bool,
) {
    let color = head_color(head.burning, dark);
    if from != pos {
        painter.line_segment(
            [from, pos],
            Stroke::new(
                if head.burning { 2.0 } else { 1.0 },
                color.gamma_multiply(0.7),
            ),
        );
    }
    if let Some(power) = head.power {
        let intensity = (power as f32 / max_power.max(1) as f32).min(1.0);
        painter.circle_filled(pos, 11.0, color.gamma_multiply(0.12 + 0.20 * intensity));
        painter.circle_stroke(pos, 6.0, Stroke::new(1.5, color));
        painter.circle_filled(pos, 2.5, color);
    } else {
        painter.circle_stroke(pos, 5.0, Stroke::new(1.25, color));
        for dir in [Vec2::X, -Vec2::X, Vec2::Y, -Vec2::Y] {
            painter.line_segment([pos + dir * 5.0, pos + dir * 9.0], Stroke::new(1.25, color));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(a: f64, b: f64, t_end: f64, s: Option<u32>) -> Seg {
        Seg {
            a: P::new(a, 2.0 * a),
            b: P::new(b, 2.0 * b),
            t_end,
            s,
            rapid: false,
            command: 1,
        }
    }

    #[test]
    fn playback_interpolates_burning_and_laser_off_feed_moves() {
        let segs = [seg(0.0, 8.0, 4.0, Some(350)), seg(8.0, 4.0, 5.0, None)];
        assert_eq!(
            sample_playback_head(&segs, 1.0),
            Some(PlaybackHead {
                pos: P::new(2.0, 4.0),
                burning: true,
                power: Some(350),
                seg_idx: 0,
            })
        );
        assert_eq!(
            sample_playback_head(&segs, 4.5),
            Some(PlaybackHead {
                pos: P::new(6.0, 12.0),
                burning: false,
                power: None,
                seg_idx: 1,
            })
        );
    }

    #[test]
    fn playback_clamps_and_skips_zero_duration_at_interior_boundaries() {
        let segs = [
            seg(0.0, 1.0, 0.0, None),
            seg(1.0, 2.0, 2.0, None),
            seg(2.0, 3.0, 2.0, Some(100)),
            seg(3.0, 4.0, 4.0, None),
            seg(4.0, 5.0, 4.0, None),
        ];
        for t in [-1.0, 0.0] {
            assert_eq!(sample_playback_head(&segs, t).unwrap().pos, segs[0].a);
        }
        assert_eq!(sample_playback_head(&segs, 2.0).unwrap().seg_idx, 3);
        for t in [4.0, 5.0] {
            assert_eq!(sample_playback_head(&segs, t).unwrap().pos, segs[4].b);
        }
        assert_eq!(sample_playback_head(&[], 1.0), None);
        assert_eq!(sample_playback_head(&segs, f64::NAN), None);
    }

    #[test]
    fn playback_advances_by_speed_and_stops_at_end_or_without_duration() {
        assert_eq!(advance_playback(0.25, 0.25, 1.0, 2.0), (0.375, true));
        assert_eq!(advance_playback(0.25, 0.25, 2.0, 2.0), (0.5, true));
        assert_eq!(advance_playback(0.75, 0.5, 2.0, 4.0), (1.0, false));
        assert_eq!(advance_playback(0.75, 0.5, 50.0, 4.0), (1.0, false));
        assert_eq!(advance_playback(0.25, 0.5, 1.0, 0.0), (0.25, false));
        assert_eq!(advance_playback(0.25, 0.5, 1.0, f64::NAN), (0.25, false));
    }
}
