use eframe::egui::{Color32, ColorImage, Pos2, Rect};

use super::material_preview::is_wood;
use crate::gcode::Seg;
use crate::model::PreviewMaterial;

pub(super) const FULL_UV: Rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
const REFERENCE_SPEED_MM_S: f64 = 60.0;
const REFERENCE_PPM: f64 = 6.0;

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
    progress: f32,
    s_max: u32,
}

impl CacheKey {
    pub(super) fn padded(
        bw: f64,
        bh: f64,
        visible_uv: Rect,
        zoom: f32,
        progress: f32,
        s_max: u32,
        material: PreviewMaterial,
    ) -> Self {
        let padded_uv = visible_uv
            .expand2(visible_uv.size() / 8.0)
            .intersect(FULL_UV);
        Self {
            raster: Raster::new(bw, bh, padded_uv, material, zoom),
            zoom,
            progress,
            s_max,
        }
    }

    pub(super) fn covers(&self, visible: &Raster, zoom: f32, progress: f32, s_max: u32) -> bool {
        self.zoom == zoom
            && (self.progress - progress).abs() <= 1e-4
            && self.s_max == s_max
            && self.raster.material == visible.material
            && self.raster.ppm == visible.ppm
            && self.raster.bh == visible.bh
            && self.raster.window.contains(visible.window)
    }
}

pub(super) struct Raster {
    ppm: f64,
    bh: f64,
    material: PreviewMaterial,
    pub(super) window: PixelWindow,
}

impl Raster {
    pub(super) fn new(
        bw: f64,
        bh: f64,
        visible_uv: Rect,
        material: PreviewMaterial,
        zoom: f32,
    ) -> Self {
        let ppm = (2400.0 / bw.max(bh)).min(8.0);
        let ppm = if material == PreviewMaterial::Flat {
            ppm
        } else {
            ppm.min(zoom as f64)
        };
        let full = [(bw * ppm).ceil() as usize, (bh * ppm).ceil() as usize];
        // Leave room for texture sampling and the physical burn's edge shading.
        let guard = if material == PreviewMaterial::Flat {
            1
        } else {
            2
        };
        let limits = |lo: f32, hi: f32, count: usize| {
            let lo = (lo as f64 * count as f64).floor() as usize;
            let hi = (hi as f64 * count as f64).ceil() as usize;
            (
                lo.saturating_sub(guard).min(count),
                hi.saturating_add(guard).min(count),
            )
        };
        let (x0, x1) = limits(visible_uv.min.x, visible_uv.max.x, full[0]);
        let (y0, y1) = limits(visible_uv.min.y, visible_uv.max.y, full[1]);
        let window = PixelWindow {
            full,
            first: [x0, y0],
            end: [x1, y1],
        };
        Self {
            ppm,
            bh,
            material,
            window,
        }
    }

    pub(super) fn burn(&self, segments: &[Seg], t_end: f64, s_max: u32) -> Vec<f32> {
        let [w, h] = self.window.size();
        let [left, top] = self.window.first.map(|v| v as isize);
        let mut dark = vec![0f32; w * h];
        let classic = self.material == PreviewMaterial::Flat;
        let bleed = isize::from(!classic);
        let x_bounds = [left - bleed, left + w as isize + bleed];
        let y_bounds = [top - bleed, top + h as isize + bleed];
        let mut previous_end = 0.0;
        for s in segments {
            if s.t_end > t_end + 1e-9 {
                break;
            }
            let duration = (s.t_end - std::mem::replace(&mut previous_end, s.t_end)).max(0.0);
            let Some(pw) = s.s.filter(|&pw| pw > 0) else {
                continue;
            };
            let (x0, y0) = (s.a.x * self.ppm, (self.bh - s.a.y) * self.ppm);
            let (x1, y1) = (s.b.x * self.ppm, (self.bh - s.b.y) * self.ppm);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let n = (dx.abs().max(dy.abs()).ceil() as usize).max(1);
            let Some((first, last)) = clip_samples([x0, y0], [x1, y1], [x_bounds, y_bounds], n)
            else {
                continue;
            };
            let a = (pw as f32 / s_max.max(1) as f32).clamp(0.0, 1.0);
            let dose = if classic {
                a
            } else {
                // The raster sums time in each texel; scale by inverse pixel area to get a dose.
                let exposure =
                    duration * REFERENCE_SPEED_MM_S * self.ppm.powi(2) / (n as f64 * REFERENCE_PPM);
                a * exposure as f32
            };
            for i in first..=last {
                let f = i as f64 / n as f64;
                let x = x0 + dx * f;
                let y = y0 + dy * f;
                if classic {
                    let x = (x as isize).wrapping_sub(left) as usize;
                    let y = (y as isize).wrapping_sub(top) as usize;
                    if x < w && y < h {
                        let pixel = y * w + x;
                        dark[pixel] = dark[pixel].max(a);
                    }
                } else {
                    let x = x - 0.5;
                    let y = y - 0.5;
                    let ix = x.floor();
                    let iy = y.floor();
                    let fx = (x - ix) as f32;
                    let fy = (y - iy) as f32;
                    let x = (ix as isize).wrapping_sub(left) as usize;
                    let y = (iy as isize).wrapping_sub(top) as usize;
                    let dose = if i == 0 || i == n { dose * 0.5 } else { dose };
                    for (y, wy) in [(y, 1.0 - fy), (y.wrapping_add(1), fy)] {
                        if y < h {
                            for (x, wx) in [(x, 1.0 - fx), (x.wrapping_add(1), fx)] {
                                if x < w {
                                    let pixel = y * w + x;
                                    dark[pixel] = (dark[pixel] + dose * wx * wy).min(3.0);
                                }
                            }
                        }
                    }
                }
            }
        }
        dark
    }

    pub(super) fn image(&self, dark: &[f32]) -> ColorImage {
        let [w, h] = self.window.size();
        let material = self.material;
        if material == PreviewMaterial::Flat {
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
            return ColorImage::new([w, h], pixels);
        }
        let wood = is_wood(material);
        let mut pixels = Vec::with_capacity(dark.len());
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let d = dark[i];
                let above = if y == 0 { 0.0 } else { dark[i - w] };
                let below = if y + 1 == h { 0.0 } else { dark[i + w] };
                let pixel = if d > 0.0 {
                    mark(material, d)
                } else if wood {
                    let left = if x == 0 { 0.0 } else { dark[i - 1] };
                    let right = if x + 1 == w { 0.0 } else { dark[i + 1] };
                    let heat = above.max(below).max(left).max(right);
                    let char = ((heat - 0.64) * 0.76).clamp(0.0, 1.0);
                    Color32::from_rgba_unmultiplied(100, 49, 24, (char * 132.0) as u8)
                } else if matches!(
                    material,
                    PreviewMaterial::ClearAcrylic | PreviewMaterial::BlackAcrylic
                ) {
                    if above > 0.0 {
                        Color32::from_rgba_unmultiplied(17, 31, 45, (above.min(1.0) * 96.0) as u8)
                    } else {
                        Color32::from_rgba_unmultiplied(
                            215,
                            239,
                            249,
                            (below.min(1.0) * 65.0) as u8,
                        )
                    }
                } else {
                    Color32::TRANSPARENT
                };
                pixels.push(pixel);
            }
        }
        ColorImage::new([w, h], pixels)
    }
}

fn mark(material: PreviewMaterial, energy: f32) -> Color32 {
    let alpha = (energy * 1.65).sqrt().min(1.0);
    if is_wood(material) {
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let toast = (energy * 1.30).min(1.0);
        let char = ((energy - 0.56) * 0.67).clamp(0.0, 1.0);
        let wood = if material == PreviewMaterial::Birch {
            [176.0, 108.0, 57.0]
        } else {
            [145.0, 83.0, 49.0]
        };
        let [r, g, b] = std::array::from_fn(|i| {
            mix(
                mix(wood[i], [69.0, 34.0, 18.0][i], toast),
                [24.0, 17.0, 13.0][i],
                char,
            ) as u8
        });
        Color32::from_rgba_unmultiplied(r, g, b, (alpha * 247.0) as u8)
    } else {
        let [r, g, b] = match material {
            PreviewMaterial::ClearAcrylic => [234, 249, 255],
            PreviewMaterial::BlackAcrylic => [222, 236, 246],
            PreviewMaterial::Slate => [214, 221, 227],
            PreviewMaterial::AnodizedAluminum => [244, 248, 251],
            _ => unreachable!(),
        };
        Color32::from_rgba_unmultiplied(r, g, b, (alpha * 239.0) as u8)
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

    use super::{CacheKey, FULL_UV, REFERENCE_SPEED_MM_S, Raster, clip_samples};
    use crate::app::material_preview::{MATERIALS, is_wood};
    use crate::gcode::{self, JobOptions, Seg};
    use crate::geom::{Affine, P};
    use crate::model::{
        Dither, Layer, LayerMode, ObjKind, Object, PreviewMaterial, Project, RasterImage, Settings,
    };

    #[test]
    fn padded_cache_reuses_texture_only_while_it_covers_the_view() {
        let uv = Rect::from_min_max(Pos2::new(0.5, 0.5), Pos2::new(0.75, 0.75));
        let cache = CacheKey::padded(400.0, 400.0, uv, 4.0, 0.5, 1000, PreviewMaterial::Flat);
        let near = Raster::new(
            400.0,
            400.0,
            uv.translate(Vec2::new(0.02, -0.02)),
            PreviewMaterial::Flat,
            4.0,
        );
        let far = Raster::new(
            400.0,
            400.0,
            uv.translate(Vec2::new(0.04, 0.0)),
            PreviewMaterial::Flat,
            4.0,
        );
        assert!(cache.covers(&near, 4.0, 0.5, 1000));
        assert!(!cache.covers(&far, 4.0, 0.5, 1000));
        assert!(!cache.covers(&near, 4.1, 0.5, 1000));
        assert!(!cache.covers(&near, 4.0, 0.6, 1000));
        assert!(!cache.covers(&near, 4.0, 0.5, 500));
        let resized = Raster::new(500.0, 500.0, uv, PreviewMaterial::Flat, 4.0);
        assert!(!cache.covers(&resized, 4.0, 0.5, 1000));
    }

    #[test]
    fn changing_material_invalidates_the_burn_texture() {
        let cache = CacheKey::padded(40.0, 40.0, FULL_UV, 1.0, 1.0, 1000, PreviewMaterial::Birch);
        let same = Raster::new(40.0, 40.0, FULL_UV, PreviewMaterial::Birch, 1.0);
        let other = Raster::new(40.0, 40.0, FULL_UV, PreviewMaterial::ClearAcrylic, 1.0);
        assert!(cache.covers(&same, 1.0, 1.0, 1000));
        assert!(!cache.covers(&other, 1.0, 1.0, 1000));
    }

    #[test]
    fn passes_accumulate_char_and_frost_but_classic_retains_max_power() {
        let line = |s, t_end| Seg {
            a: P::new(0.1875, 0.4375),
            b: P::new(0.8125, 0.4375),
            s,
            rapid: s.is_none(),
            t_end,
        };
        let segments = [
            line(None, 0.1),
            line(Some(0), 0.2),
            line(Some(600), 0.2 + 0.625 / REFERENCE_SPEED_MM_S),
            line(Some(600), 0.2 + 1.25 / REFERENCE_SPEED_MM_S),
        ];
        let center = 4 * 8 + 4;
        let above = center - 8;
        let below = center + 8;
        for material in MATERIALS {
            let raster = Raster::new(1.0, 1.0, FULL_UV, material, 8.0);
            let empty = raster.image(&raster.burn(&segments, 0.2, 1000));
            assert!(empty.pixels().iter().all(|p| p.a() == 0));
            let first = raster.burn(&segments, segments[2].t_end, 1000);
            let second = raster.burn(&segments, segments[3].t_end, 1000);
            let first_mark = raster.image(&first).pixels()[center];
            let image = raster.image(&second);
            let second_mark = image.pixels()[center];
            if material == PreviewMaterial::Flat {
                assert_eq!(first[center], 0.6);
                assert_eq!(first, second);
                assert_eq!(first_mark, second_mark);
                assert_eq!(image.pixels()[above].a(), 0);
                continue;
            }
            assert!((first[center] - 0.8).abs() < 1e-5);
            assert!((second[center] - 1.6).abs() < 1e-5);
            if is_wood(material) {
                assert!(second_mark.r() < first_mark.r());
                assert!(second_mark.r() > second_mark.b());
                assert!(image.pixels()[above].a() > 0);
            } else {
                assert!(second_mark.b() >= second_mark.r());
                if material == PreviewMaterial::ClearAcrylic {
                    assert!(image.pixels()[above].b() > image.pixels()[below].b());
                    assert!(image.pixels()[below].a() > 0);
                }
            }
        }
    }

    #[test]
    fn nearby_scan_rows_blend_without_banding_at_bed_fit() {
        let raster = Raster::new(10.0, 5.0, FULL_UV, PreviewMaterial::Birch, 2.0);
        assert_eq!(raster.window.size(), [20, 10]);
        let segments: Vec<_> = (0..50)
            .map(|row| {
                let y = (row as f64 + 0.3) * 0.1;
                Seg {
                    a: P::new(1.0, y),
                    b: P::new(9.0, y),
                    s: Some(420),
                    rapid: false,
                    t_end: (row + 1) as f64 * (8.0 / REFERENCE_SPEED_MM_S),
                }
            })
            .collect();
        let dose = raster.burn(&segments, 50.0, 1000);
        let interior: Vec<_> = (1..9).map(|y| dose[y * 20 + 10]).collect();
        assert!(interior.iter().all(|&d| (d - 0.7).abs() < 0.01));
    }

    #[test]
    fn longer_exposure_darkens_the_same_constant_power_cut() {
        let raster = Raster::new(10.0, 10.0, FULL_UV, PreviewMaterial::Birch, 6.0);
        let a = P::new(1.0, 5.0);
        let b = P::new(9.0, 5.0);
        let travel = Seg {
            a: P::new(0.0, 0.0),
            b: a,
            s: None,
            rapid: true,
            t_end: 2.0,
        };
        let burn = |speed| {
            let cut = Seg {
                a,
                b,
                s: Some(500),
                rapid: false,
                t_end: 2.0 + a.dist(b) / speed,
            };
            raster.burn(&[travel, cut], cut.t_end, 1000)
        };
        let fast = burn(60.0);
        let slow = burn(30.0);
        let center = 30 * 60 + 30;
        assert!((fast[center] - 0.25).abs() < 1e-5);
        assert!((slow[center] - 0.50).abs() < 1e-5);
        assert!(
            raster.image(&slow).pixels()[center].to_srgba_unmultiplied()[0]
                < raster.image(&fast).pixels()[center].to_srgba_unmultiplied()[0]
        );
    }

    #[test]
    fn dense_fill_keeps_the_same_dose_when_zoomed_out() {
        let segments: Vec<_> = (0..200)
            .map(|row| {
                let y = (row as f64 + 0.5) * 0.1;
                Seg {
                    a: P::new(1.0, y),
                    b: P::new(19.0, y),
                    s: Some(420),
                    rapid: false,
                    t_end: (row + 1) as f64 * 18.0 / REFERENCE_SPEED_MM_S,
                }
            })
            .collect();
        for zoom in [0.5, 2.0, 5.0, 8.0] {
            let raster = Raster::new(20.0, 20.0, FULL_UV, PreviewMaterial::Birch, zoom);
            let pixels = raster.burn(&segments, 60.0, 1000);
            let [w, h] = raster.window.size();
            let interior = h / 4..3 * h / 4;
            let average = interior
                .clone()
                .map(|row| pixels[row * w + w / 2])
                .sum::<f32>()
                / interior.len() as f32;
            assert!((average - 0.7).abs() < 0.01, "zoom {zoom}: dose {average}");
        }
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
            .map(|&(a, b, s, t_end)| {
                let bed = |[x, y]: [f64; 2]| P::new(x / 8.0, 5.0 - y / 8.0);
                Seg {
                    a: bed(a),
                    b: bed(b),
                    s,
                    rapid: s.is_none(),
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
            let raster = Raster::new(10.0, 5.0, uv, PreviewMaterial::Flat, 1.0);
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
                1.0,
                settings.s_max,
                PreviewMaterial::Flat,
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
            let mut previous = Raster::new(400.0, 400.0, uv, PreviewMaterial::Flat, 4.0).window;
            let mut cache =
                CacheKey::padded(400.0, 400.0, uv, 4.0, 0.6, 1000, PreviewMaterial::Flat);
            let (mut exact, mut padded) = (0, 0);
            for step in 1..=120 {
                let visible_uv = uv
                    .translate(Vec2::new(step as f32 / 1200.0, 0.0))
                    .intersect(FULL_UV);
                let raster = Raster::new(400.0, 400.0, visible_uv, PreviewMaterial::Flat, 4.0);
                if previous != raster.window {
                    exact += 1;
                    previous = raster.window;
                }
                if !cache.covers(&raster, 4.0, 0.6, 1000) {
                    padded += 1;
                    cache = CacheKey::padded(
                        400.0,
                        400.0,
                        visible_uv,
                        4.0,
                        0.6,
                        1000,
                        PreviewMaterial::Flat,
                    );
                }
            }
            println!(
                "pan {view}: {exact} → {padded} rebuilds in 120 steps (excluding initial render)"
            );
        }
    }
}
