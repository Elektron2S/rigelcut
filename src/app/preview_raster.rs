use eframe::egui::{Color32, ColorImage, Pos2, Rect};

use crate::gcode::Seg;

pub(super) const FULL_UV: Rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PixelWindow {
    full: [usize; 2],
    first: [usize; 2],
    end: [usize; 2],
}

impl PixelWindow {
    fn size(self) -> [usize; 2] {
        [self.end[0] - self.first[0], self.end[1] - self.first[1]]
    }

    fn contains(self, other: Self) -> bool {
        self.full == other.full
            && (0..2).all(|axis| {
                self.first[axis] <= other.first[axis] && other.end[axis] <= self.end[axis]
            })
    }

    pub(super) fn uv(self) -> Rect {
        let normalized = |[x, y]: [usize; 2]| {
            Pos2::new(
                x as f32 / self.full[0] as f32,
                y as f32 / self.full[1] as f32,
            )
        };
        Rect::from_min_max(normalized(self.first), normalized(self.end))
    }
}

pub(super) struct CacheKey {
    pub(super) raster: Raster,
    zoom: f32,
    completed: usize,
    s_max: u32,
}

impl CacheKey {
    pub(super) fn padded(
        bw: f64,
        bh: f64,
        visible_uv: Rect,
        zoom: f32,
        completed: usize,
        s_max: u32,
    ) -> Self {
        let padded_uv = visible_uv
            .expand2(visible_uv.size() / 8.0)
            .intersect(FULL_UV);
        Self {
            raster: Raster::new(bw, bh, padded_uv),
            zoom,
            completed,
            s_max,
        }
    }

    pub(super) fn covers(&self, visible: &Raster, zoom: f32, completed: usize, s_max: u32) -> bool {
        self.zoom == zoom
            && self.completed == completed
            && self.s_max == s_max
            && self.raster.ppm == visible.ppm
            && self.raster.bh == visible.bh
            && self.raster.window.contains(visible.window)
    }
}

pub(super) struct Raster {
    ppm: f64,
    bh: f64,
    pub(super) window: PixelWindow,
}

impl Raster {
    pub(super) fn new(bw: f64, bh: f64, visible_uv: Rect) -> Self {
        let ppm = (2400.0 / bw.max(bh)).min(8.0);
        let full = [(bw * ppm).ceil() as usize, (bh * ppm).ceil() as usize];
        // Round outward on the original texture grid, with one guard texel for sampling at the seam.
        let limits = |lo: f32, hi: f32, count: usize| {
            let lo = (lo as f64 * count as f64).floor() as usize;
            let hi = (hi as f64 * count as f64).ceil() as usize;
            (
                lo.saturating_sub(1).min(count),
                hi.saturating_add(1).min(count),
            )
        };
        let (x0, x1) = limits(visible_uv.min.x, visible_uv.max.x, full[0]);
        let (y0, y1) = limits(visible_uv.min.y, visible_uv.max.y, full[1]);
        let window = PixelWindow {
            full,
            first: [x0, y0],
            end: [x1, y1],
        };
        Self { ppm, bh, window }
    }

    pub(super) fn burn(&self, segments: &[Seg], t_end: f64, s_max: u32) -> Vec<f32> {
        let [w, h] = self.window.size();
        let [left, top] = self.window.first.map(|v| v as isize);
        let mut dark = vec![0f32; w * h];
        let x_bounds = [left, left + w as isize];
        let y_bounds = [top, top + h as isize];
        for s in segments {
            if s.t_end > t_end {
                break;
            }
            let Some(pw) = s.s else { continue };
            let (x0, y0) = (s.a.x * self.ppm, (self.bh - s.a.y) * self.ppm);
            let (x1, y1) = (s.b.x * self.ppm, (self.bh - s.b.y) * self.ppm);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let n = (dx.abs().max(dy.abs()).ceil() as usize).max(1);
            let Some((first, last)) = clip_samples([x0, y0], [x1, y1], [x_bounds, y_bounds], n)
            else {
                continue;
            };
            let a = (pw as f32 / s_max as f32).clamp(0.0, 1.0);
            for i in first..=last {
                let f = i as f64 / n as f64;
                let x = ((x0 + dx * f) as isize).wrapping_sub(left) as usize;
                let y = ((y0 + dy * f) as isize).wrapping_sub(top) as usize;
                if x < w && y < h {
                    let d = &mut dark[y * w + x];
                    *d = d.max(a);
                }
            }
        }
        dark
    }

    pub(super) fn image(&self, dark: &[f32]) -> ColorImage {
        let pixels = dark
            .iter()
            .map(|&d| {
                if d == 0.0 {
                    return Color32::TRANSPARENT;
                }
                let v = (60.0 + 80.0 * (1.0 - d)) as u8;
                Color32::from_rgba_unmultiplied(v / 2, v / 3, 0, (90.0 + 165.0 * d) as u8)
            })
            .collect();
        ColorImage::new(self.window.size(), pixels)
    }
}

fn clip_samples(
    a: [f64; 2],
    b: [f64; 2],
    bounds: [[isize; 2]; 2],
    steps: usize,
) -> Option<(usize, usize)> {
    let (mut enter, mut exit) = (0.0_f64, 1.0_f64);
    for ((a, b), [lo, hi]) in a.into_iter().zip(b).zip(bounds) {
        // Casting to a pixel index truncates toward zero: (-1, 0) can hit pixel 0.
        let lo = if lo == 0 { -1.0 } else { lo as f64 };
        let hi = hi as f64;
        if a.max(b) < lo || a.min(b) > hi {
            return None;
        }
        if a.min(b) >= lo && a.max(b) <= hi {
            continue;
        }
        let t0 = (lo - a) / (b - a);
        let t1 = (hi - a) / (b - a);
        enter = enter.max(t0.min(t1));
        exit = exit.min(t0.max(t1));
    }
    if enter > exit {
        return None;
    }
    // Keep the original sample spacing and phase; the raster bounds check handles the edges.
    Some((
        (enter * steps as f64).floor() as usize,
        (exit * steps as f64).ceil() as usize,
    ))
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;
    use std::sync::Arc;
    use std::time::Instant;

    use eframe::egui::{Pos2, Rect, Vec2};

    use super::{CacheKey, FULL_UV, Raster, clip_samples};
    use crate::gcode::{self, JobOptions, Seg};
    use crate::geom::{Affine, P};
    use crate::model::{Dither, Layer, LayerMode, ObjKind, Object, Project, RasterImage, Settings};

    #[test]
    fn padded_cache_reuses_texture_only_while_it_covers_the_view() {
        let uv = Rect::from_min_max(Pos2::new(0.5, 0.5), Pos2::new(0.75, 0.75));
        let cache = CacheKey::padded(400.0, 400.0, uv, 4.0, 500, 1000);
        let near = Raster::new(400.0, 400.0, uv.translate(Vec2::new(0.02, -0.02)));
        let far = Raster::new(400.0, 400.0, uv.translate(Vec2::new(0.04, 0.0)));
        assert!(cache.covers(&near, 4.0, 500, 1000));
        assert!(!cache.covers(&far, 4.0, 500, 1000));
        assert!(!cache.covers(&near, 4.1, 500, 1000));
        assert!(!cache.covers(&near, 4.0, 501, 1000));
        assert!(!cache.covers(&near, 4.0, 500, 500));
        let resized = Raster::new(500.0, 500.0, uv);
        assert!(!cache.covers(&resized, 4.0, 500, 1000));
    }

    #[test]
    fn clip_skips_offscreen_samples() {
        let bounds = [[10, 20], [10, 20]];
        assert_eq!(
            clip_samples([-1000.0, 15.0], [1000.0, 15.0], bounds, 2000),
            Some((1010, 1020))
        );
        assert_eq!(
            clip_samples([1000.0, 15.0], [-1000.0, 15.0], bounds, 2000),
            Some((980, 990))
        );
        assert_eq!(clip_samples([5.0, 5.0], [30.0, 5.0], bounds, 25), None);
        assert_eq!(clip_samples([0.0, 18.0], [18.0, 0.0], bounds, 18), None);
    }

    #[test]
    fn clipped_pixels_match_unclipped_sampling() {
        let lines = [
            ([-31.6, -9.4], [71.4, 29.8], Some(800), 1.0),
            ([27.3, 39.7], [15.9, -12.6], Some(400), 1.0),
            ([59.6, 21.1], [-61.2, 21.1], Some(900), 1.0),
            ([10.0, 34.8], [10.0, 34.8], Some(750), 1.0),
            ([-0.5, -1.5], [-0.5, 7.3], Some(1000), 1.0),
            ([0.0, 12.0], [40.0, 12.0], None, 1.0),
            ([0.0, 13.0], [40.0, 13.0], Some(1000), 2.0),
        ];
        let segments: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(i, &(a, b, s, t_end))| {
                let bed = |[x, y]: [f64; 2]| P::new(x / 8.0, 5.0 - y / 8.0);
                Seg {
                    a: bed(a),
                    b: bed(b),
                    s,
                    rapid: s.is_none(),
                    command: i + 1,
                    t_end,
                }
            })
            .collect();
        let mut expected = [[0.0_f32; 80]; 40];
        for (a, b, s, t_end) in lines {
            let Some(s) = s.filter(|_| t_end <= 1.0) else {
                continue;
            };
            let [dx, dy]: [f64; 2] = [b[0] - a[0], b[1] - a[1]];
            let steps = (dx.abs().max(dy.abs()).ceil() as usize).max(1);
            for i in 0..=steps {
                let t = i as f64 / steps as f64;
                let [x, y] = [(a[0] + dx * t) as usize, (a[1] + dy * t) as usize];
                if (a[0] + dx * t) > -1.0 && (a[1] + dy * t) > -1.0 && x < 80 && y < 40 {
                    expected[y][x] = expected[y][x].max(s as f32 / 1000.0);
                }
            }
        }
        for uv in [
            FULL_UV,
            Rect::from_min_max(Pos2::new(0.125, 0.25), Pos2::new(0.5, 0.75)),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(0.25, 0.25)),
            Rect::from_min_max(Pos2::new(0.85, 0.85), Pos2::new(1.0, 1.0)),
        ] {
            let raster = Raster::new(10.0, 5.0, uv);
            let [x0, y0] = raster.window.first;
            let [x1, y1] = raster.window.end;
            let pixels: Vec<_> = expected[y0..y1]
                .iter()
                .flat_map(|row| &row[x0..x1])
                .copied()
                .collect();
            assert_eq!(raster.burn(&segments, 1.0, 1000), pixels, "{uv:?}");
        }
    }

    #[test]
    #[ignore = "release CPU benchmark"]
    fn dense_raster_scrub() {
        let settings = Settings::default();
        let mut project = Project::default();
        let mut layer = Layer::with_mode(0, [0, 0, 0], LayerMode::Image);
        layer.dither = Dither::Grayscale;
        layer.interval = 0.2;
        project.layers.push(layer);
        let side = 800;
        let luma = (0..side * side)
            .map(|i| ((i % side) / 4) as u8 ^ ((i / side) as u8 & 0x1f))
            .collect();
        project.objects.push(Object {
            id: 1,
            layer: 0,
            transform: Affine::translate(40.0, 40.0).then_after(&Affine::scale(320.0, 320.0)),
            kind: ObjKind::Image(Arc::new(RasterImage::new(side, side, luma))),
            nonzero_fill: false,
            link_base: None,
        });
        let job = gcode::generate(&project, &settings, &JobOptions::default());
        let (segments, stats) =
            gcode::interpret(&job, &settings, gcode::EST_MAX_RATE, gcode::EST_ACCEL);
        println!(
            "{} interpreted segments; CPU only, no texture upload",
            segments.len()
        );
        let positions = [0.10, 0.35, 0.60, 0.85, 1.0];
        for (view, uv) in [
            ("full", FULL_UV),
            (
                "zoom",
                Rect::from_min_max(Pos2::new(0.375, 0.375), Pos2::new(0.625, 0.625)),
            ),
        ] {
            let raster = CacheKey::padded(
                settings.bed_width,
                settings.bed_height,
                uv,
                1.0,
                segments.len(),
                settings.s_max,
            )
            .raster;
            for progress in positions {
                let (mut totals, mut burns) = (Vec::new(), Vec::new());
                for sample in 0..45 {
                    let start = Instant::now();
                    let dark = raster.burn(
                        black_box(&segments),
                        stats.seconds * progress,
                        settings.s_max,
                    );
                    let burn = start.elapsed();
                    black_box(raster.image(black_box(&dark)));
                    let total = start.elapsed();
                    if sample >= 5 {
                        totals.push(total);
                        burns.push(burn);
                    }
                }
                totals.sort_unstable();
                burns.sort_unstable();
                let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
                println!(
                    "{view} {:>3.0}%: total median {:>6.2} ms p95 {:>6.2} ms, burn median {:>6.2} ms",
                    progress * 100.0,
                    ms((totals[19] + totals[20]) / 2),
                    ms(totals[37]),
                    ms((burns[19] + burns[20]) / 2)
                );
            }
        }
        for (view, uv) in [
            (
                "near fit",
                Rect::from_min_max(Pos2::new(0.025, 0.025), Pos2::new(0.975, 0.975)),
            ),
            (
                "zoom",
                Rect::from_min_max(Pos2::new(0.375, 0.375), Pos2::new(0.625, 0.625)),
            ),
        ] {
            let mut previous = Raster::new(400.0, 400.0, uv).window;
            let mut cache = CacheKey::padded(400.0, 400.0, uv, 4.0, 600, 1000);
            let (mut exact, mut padded) = (0, 0);
            for step in 1..=120 {
                let visible_uv = uv
                    .translate(Vec2::new(step as f32 / 1200.0, 0.0))
                    .intersect(FULL_UV);
                let raster = Raster::new(400.0, 400.0, visible_uv);
                if previous != raster.window {
                    exact += 1;
                    previous = raster.window;
                }
                if !cache.covers(&raster, 4.0, 600, 1000) {
                    padded += 1;
                    cache = CacheKey::padded(400.0, 400.0, visible_uv, 4.0, 600, 1000);
                }
            }
            println!(
                "pan {view}: {exact} → {padded} rebuilds in 120 steps (excluding initial render)"
            );
        }
    }
}
