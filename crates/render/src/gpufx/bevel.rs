//! Directional relief on covered luminance. Keep the same bounded taps in fx.wgsl.
use super::{EffectInstance, FxCtx, Image, b, choice, color, dec, enc, f, luma709};
use crate::blend::{Blend, blend_rgb};
use rayon::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub struct BevelEmboss {
    pub blend: u32,
    pub composite: bool,
    offset: [f32; 2],
    gain: f32,
    face: f32,
    soften: f32,
    roughness: f32,
    frequency: f32,
    refraction: f32,
    tint: [f32; 3],
    colorize: f32,
    contrast: f32,
    exposure: f32,
}

impl BevelEmboss {
    pub(super) fn eval(e: &EffectInstance, cx: &FxCtx, w: usize, h: usize) -> Self {
        let pct = |id| f(e, id, cx).clamp(0., 100.) * 0.01;
        let amount = pct("amount");
        let angle = e.f64_at("angle", cx.t).rem_euclid(360.0).to_radians();
        // The shorter side follows preview decimation. Keep relief usable on small graphics.
        let radius = 0.15 * amount * (w.min(h) as f32).max(100. * cx.px_scale);
        let signed = if b(e, "reverse") { -radius } else { radius };
        let [r, g, blue, _] = color(e, "color", cx);
        let composite = b(e, "composite");
        let blend = choice(e, "blend_mode");
        Self {
            blend,
            composite,
            offset: [-signed * angle.sin() as f32, signed * angle.cos() as f32],
            gain: amount / (0.05 + amount),
            // Matte darkens the fill itself. With a picture blend, lift the flat
            // plate towards HardLight's neutral grey instead.
            face: if composite {
                0.5
            } else if blend == 0 {
                0.5 * (1. - pct("edge_lighting"))
            } else {
                0.42 + 0.08 * pct("edge_lighting")
            },
            soften: pct("softness"),
            roughness: pct("distortion"),
            frequency: (0.02 + pct("detail").max(0.01) * 0.35) / cx.px_scale.max(0.01),
            refraction: pct("refraction"),
            tint: [r, g, blue],
            colorize: pct("colorize"),
            contrast: 1. + f(e, "contrast", cx).clamp(-100., 100.) * 0.01,
            exposure: (f(e, "exposure", cx).clamp(-100., 100.) * 0.02).exp2(),
        }
    }

    /// Uniform layout in fx.wgsl, four floats per vector.
    pub fn params(&self) -> [f32; 14] {
        [
            self.offset[0],
            self.offset[1],
            self.gain,
            self.face,
            self.soften,
            self.roughness,
            self.frequency,
            self.refraction,
            self.tint[0],
            self.tint[1],
            self.tint[2],
            self.colorize,
            self.contrast,
            self.exposure,
        ]
    }

    pub(super) fn apply(&self, img: &mut Image) {
        use Blend::{Darken, HardLight, Lighten, LinearDodge, Multiply, Normal, Overlay, Screen, SoftLight, VividLight};
        let mode = [Normal, Darken, Multiply, Lighten, Screen, LinearDodge, Overlay, SoftLight, HardLight, VividLight]
            .get(self.blend as usize)
            .copied()
            .unwrap_or(HardLight);
        let src = img.clone();
        let [dx, dy] = self.offset;
        img.px.par_chunks_exact_mut(4).enumerate().for_each(|(i, pixel)| {
            let alpha = pixel[3];
            if alpha <= 1e-6 {
                return;
            }
            let c = [pixel[0] / alpha, pixel[1] / alpha, pixel[2] / alpha];
            let (x, y) = ((i % src.w) as f32 + 0.5, (i / src.w) as f32 + 0.5);
            // Two continuous triangular waves jitter the sample pair together. No frame seed.
            let wave = |p: f32| ((p * self.frequency).rem_euclid(2.) - 1.).abs() - 0.5;
            let shift = self.roughness * (wave(x + y * 0.5) + wave(y - x * 0.25));
            let height = |t: f32| {
                let [r, g, b, _] = src.sample_bilinear_clamped(x + (t + shift) * dx, y + (t + shift) * dy);
                // Covered light, not alpha alone: a black cutout stays flat.
                luma709(r, g, b)
            };
            let slope = |t: f32| height(-t) - height(t);
            let s = self.soften;
            let relief = (0.5 * slope(1.) + 0.25 * (slope(1. - s) + slope(1. + s))) * self.gain / (1. + s);
            let mut face = c;
            if self.refraction > 0. {
                let d = relief * self.refraction;
                let [r, g, b, a] = src.sample_bilinear_clamped(x + d * dx, y + d * dy);
                if a > 1e-6 {
                    face = [r / a, g / a, b / a];
                }
            }
            // Keep a dark base for blending the extracted rim. The selected
            // blend still controls its colour, independently of its coverage.
            let base = if self.composite { 0.05 } else { 1. };
            let face = enc(face).map(|v| v.min(1.) * base);
            let level = (self.face + relief * self.contrast) * self.exposure;
            let plate = self.tint.map(|v| (level * (1. + self.colorize * (2. * v - 1.))).clamp(0., 1.));
            let out = if self.blend == 0 {
                plate
            } else if self.blend == 10 {
                let y = luma709(face[0], face[1], face[2]);
                plate.map(|v| y * 2. * v)
            } else {
                blend_rgb(mode, face, plate)
            };
            // Composite the rim separately, leaving both the exterior and flat faces clear.
            let a = if self.composite { alpha * (2. * relief.abs()).min(1.) } else { alpha };
            let [r, g, b] = dec(out);
            pixel.copy_from_slice(&[r * a, g * a, b * a, a]);
        });
    }
}
