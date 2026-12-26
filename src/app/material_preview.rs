use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureId};

use crate::model::PreviewMaterial;

pub(super) const MATERIALS: [PreviewMaterial; 7] = [
    PreviewMaterial::Birch,
    PreviewMaterial::Walnut,
    PreviewMaterial::ClearAcrylic,
    PreviewMaterial::BlackAcrylic,
    PreviewMaterial::Slate,
    PreviewMaterial::AnodizedAluminum,
    PreviewMaterial::Flat,
];

pub(super) fn label_key(material: PreviewMaterial) -> &'static str {
    match material {
        PreviewMaterial::Birch => "preview.material.birch",
        PreviewMaterial::Walnut => "preview.material.walnut",
        PreviewMaterial::ClearAcrylic => "preview.material.clear_acrylic",
        PreviewMaterial::BlackAcrylic => "preview.material.black_acrylic",
        PreviewMaterial::Slate => "preview.material.slate",
        PreviewMaterial::AnodizedAluminum => "preview.material.anodized_aluminum",
        PreviewMaterial::Flat => "preview.material.flat",
    }
}

pub(super) fn is_wood(material: PreviewMaterial) -> bool {
    matches!(material, PreviewMaterial::Birch | PreviewMaterial::Walnut)
}

#[derive(Clone, Copy, PartialEq)]
struct SurfaceKey {
    material: PreviewMaterial,
    bed: (f64, f64),
}

#[derive(Default)]
pub(super) struct SurfaceCache(Option<(SurfaceKey, TextureHandle)>);

impl SurfaceCache {
    pub(super) fn texture(
        &mut self,
        ctx: &egui::Context,
        material: PreviewMaterial,
        bed: (f64, f64),
    ) -> Option<TextureId> {
        let key = SurfaceKey { material, bed };
        if let Some((old, handle)) = &self.0
            && *old == key
        {
            return Some(handle.id());
        }
        self.0 = surface(key).map(|image| {
            (
                key,
                ctx.load_texture("preview material", image, egui::TextureOptions::LINEAR),
            )
        });
        self.0.as_ref().map(|(_, handle)| handle.id())
    }
}

fn surface(key: SurfaceKey) -> Option<ColorImage> {
    let (bw, bh) = key.bed;
    if key.material == PreviewMaterial::Flat
        || ![bw, bh].into_iter().all(|v| v.is_finite() && v > 0.0)
    {
        return None;
    }
    let scale = (1024.0 / bw.max(bh)).min(4.0);
    let [w, h] = [bw, bh].map(|mm| (mm * scale).round().max(1.0) as usize);
    let mut pixels = Vec::with_capacity(w * h);
    for row in 0..h {
        let v = (row as f32 + 0.5) / h as f32;
        for col in 0..w {
            let u = (col as f32 + 0.5) / w as f32;
            pixels.push(surface_color(
                key.material,
                u,
                v,
                u * bw as f32,
                v * bh as f32,
            ));
        }
    }
    Some(ColorImage::new([w, h], pixels))
}

fn surface_color(material: PreviewMaterial, u: f32, v: f32, x: f32, y: f32) -> Color32 {
    use PreviewMaterial::{
        AnodizedAluminum, Birch, BlackAcrylic, ClearAcrylic, Flat, Slate, Walnut,
    };

    let light = 5.0 * (0.8 - 0.6 * u - v);
    match material {
        Birch | Walnut => {
            let (base, contrast, phase) = if material == Birch {
                ([223.0, 188.0, 139.0], 1.0, 0.0)
            } else {
                ([115.0, 75.0, 53.0], 1.15, 31.0)
            };
            let bend = x - 140.0;
            let grain = y
                + 0.00045 * bend * bend
                + 6.0 * noise(x * 0.019, y * 0.017 + phase)
                + 2.3 * noise(x * 0.042, y * 0.052 + phase);
            let ring =
                (0.5 + 0.5 * (grain * 1.47 + 3.5 * noise(x * 0.008, y * 0.035)).cos()).powi(5);
            let fibers = noise(x * 0.075 + phase, grain * 1.22) - 0.5;
            let bands = noise(x * 0.014, grain * 0.13 + phase) - 0.5;
            let tone = light + contrast * (23.0 * bands + 14.0 * fibers - 13.0 * ring);
            tint(base, tone, 255)
        }
        ClearAcrylic | BlackAcrylic => {
            let diagonal = u + 0.63 * v;
            let sheen = (1.0 - (diagonal - 0.65).abs() / 0.31).max(0.0).powi(2);
            let reflection = (1.0 - (diagonal - 0.96).abs() / 0.13).max(0.0).powi(2);
            if material == ClearAcrylic {
                tint(
                    [135.0, 184.0, 204.0],
                    46.0 * sheen + 19.0 * reflection + light,
                    126,
                )
            } else {
                tint(
                    [22.0, 24.0, 31.0],
                    36.0 * sheen + 16.0 * reflection + light,
                    255,
                )
            }
        }
        Slate => {
            let mineral = noise(x * 0.18 + y * 0.12, y * 0.36);
            let flecks = noise(x * 2.3, y * 2.3);
            let mottling = noise(x * 0.049, y * 0.041);
            tint(
                [52.0, 60.0, 72.0],
                light + 13.0 * (mineral - 0.5) + 10.0 * (flecks - 0.5) + 18.0 * (mottling - 0.5),
                255,
            )
        }
        AnodizedAluminum => {
            let brush = noise(x * 0.018, y * 2.3);
            let sheen = (1.0 - (u - 0.32 - 0.21 * v).abs()).max(0.0).powi(4);
            tint(
                [104.0, 121.0, 139.0],
                32.0 * sheen + 15.0 * (brush - 0.5) + light,
                255,
            )
        }
        Flat => unreachable!(),
    }
}

fn tint(base: [f32; 3], amount: f32, alpha: u8) -> Color32 {
    let [r, g, b] = base.map(|v| (v + amount).round() as u8);
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

fn noise(x: f32, y: f32) -> f32 {
    let [ix, iy] = [x.floor() as u32, y.floor() as u32];
    let smooth = |v: f32| v * v * (3.0 - 2.0 * v);
    let sx = smooth(x.fract());
    let sy = smooth(y.fract());
    let hash = |x: u32, y: u32| {
        let mut n = x.wrapping_mul(0x1f12_3bb5) ^ y.wrapping_mul(0x5f35_6495);
        n = (n ^ (n >> 16)).wrapping_mul(0x7feb_352d);
        n = (n ^ (n >> 15)).wrapping_mul(0x846c_a68b);
        (n >> 8) as f32 / 16_777_216.0
    };
    let mix = |a, b, t| a + (b - a) * t;
    let [right, bottom] = [ix.wrapping_add(1), iy.wrapping_add(1)];
    mix(
        mix(hash(ix, iy), hash(right, iy), sx),
        mix(hash(ix, bottom), hash(right, bottom), sx),
        sy,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_textures_are_distinct_deterministic_and_bounded() {
        let mut swatches = Vec::new();
        for material in MATERIALS {
            let key = SurfaceKey {
                material,
                bed: (60.0, 30.0),
            };
            if material == PreviewMaterial::Flat {
                assert!(surface(key).is_none());
                continue;
            }
            let img = surface(key).unwrap();
            assert_eq!(img.resolution(), [240, 120]);
            assert_eq!(img.pixels(), surface(key).unwrap().pixels());
            let first = img.pixels()[0];
            assert!(img.pixels().iter().any(|&p| p != first));
            assert!(!swatches.contains(&first));
            swatches.push(first);
            assert_eq!(first.a() < 255, material == PreviewMaterial::ClearAcrylic);
        }
        let key = SurfaceKey {
            material: PreviewMaterial::Birch,
            bed: (2000.0, 20.0),
        };
        assert_eq!(surface(key).unwrap().resolution(), [1024, 10]);
    }

    #[test]
    fn texture_cache_reuses_only_the_same_material_and_bed() {
        let ctx = egui::Context::default();
        let mut cache = SurfaceCache::default();
        let birch = cache
            .texture(&ctx, PreviewMaterial::Birch, (32.0, 16.0))
            .unwrap();
        assert_eq!(
            cache.texture(&ctx, PreviewMaterial::Birch, (32.0, 16.0)),
            Some(birch)
        );
        let walnut = cache
            .texture(&ctx, PreviewMaterial::Walnut, (32.0, 16.0))
            .unwrap();
        assert_ne!(birch, walnut);
        assert_ne!(
            cache.texture(&ctx, PreviewMaterial::Walnut, (32.0, 20.0)),
            Some(walnut)
        );
        assert_eq!(
            cache.texture(&ctx, PreviewMaterial::Flat, (32.0, 20.0)),
            None
        );
        for width in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                cache.texture(&ctx, PreviewMaterial::Birch, (width, 20.0)),
                None
            );
        }
    }
}
