//! Project colour settings in the compositor: bit depth, working space, linear blending.
//!
//! * **Bit depth.** Pixels are `f32` throughout, but 8 and 16 bpc projects behave like integer
//!   pipelines: each layer's pixels are clamped to 0..1 and quantised to the depth after its
//!   source and masks and after every effect, and the comp is clamped and quantised after every
//!   layer is blended. Over-range values (Add/Screen of bright layers, Exposure…) therefore only
//!   survive in 32 bpc. 16 bpc uses After Effects' 0..32768 range.
//! * **Working space** (colour management). Footage is converted from its colour profile (its
//!   metadata, else sRGB) into the working space; the top-level comp output is converted from
//!   the working space to the sRGB display. Without a working space nothing is converted, but
//!   HLG footage for SDR (below).
//! * **HLG footage for SDR** (Interpret Footage ▸ Tone Map HDR to SDR, on for HLG imports):
//!   for an SDR output, Rec. 2100 HLG footage is converted as an SDR display shows it, with HLG
//!   100% at SDR white ([`Conversion::hlg_to_sdr`]), unless Preserve RGB passes its values through
//!   unconverted ([`Footage::tone_map_hdr_applies`]). Otherwise, without a working space it always
//!   is, into the Working Gamma's encoding (its values would otherwise be used as if they were
//!   sRGB): nothing converts to the output space then, so that has no effect. With one it is
//!   converted into the working space while the working and output spaces are SDR; an HDR one
//!   (Rec. 2100 PQ or HLG) keeps the scene-light conversion.
//! * **Linearize Working Space**: the working space is linear light, so sources (footage and
//!   the colours of solids, text and shapes, which are authored in the working space's encoding)
//!   are linearised before masks and effects, and everything runs in linear.
//! * **Blend Colors Using 1.0 Gamma**: only blending is linear. Each layer's finished pixels
//!   are linearised just before they are transformed and blended, the comp accumulates in linear
//!   and is encoded back to the working space when the comp is done (so precomps hand encoded
//!   pixels to their parent). Without a working space the Working Gamma's curve is used (sRGB
//!   at 2.2, a pure 2.4 power curve at 2.4); so is it for Interpret As Linear Light footage
//!   and for float footage (OpenEXR, float TIFF), whose linear values are encoded once
//!   ([`Pipe::float_curve`]).

use effectcraft_color::{ColorSpace, Conversion};
use effectcraft_project::{Footage, HdrMode, ProjectSettings};
use effectcraft_raster::{Image, quantize_px};
use rayon::prelude::*;

/// The colour pipeline of a project (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pipe {
    /// Quantisation levels (255, 32768) or `None` for 32 bpc float.
    pub levels: Option<f32>,
    /// Working space (`None` = unmanaged).
    pub space: Option<ColorSpace>,
    /// The working space is linear.
    pub linear: bool,
    /// Blend in linear light (and the working space is not already linear).
    pub linear_blend: bool,
    /// The top-level output's space (sRGB unless Project Settings choose another).
    pub out: ColorSpace,
    /// HDR handling for standard-dynamic-range output.
    pub hdr: HdrMode,
    /// Unmanaged with Working Gamma 2.4: the pure 2.4 power curve instead of sRGB's.
    pub gamma24: bool,
}

impl Pipe {
    pub fn of(s: &ProjectSettings) -> Pipe {
        // ACES working spaces are linear light by definition.
        let linear = s.working_space.is_some_and(|w| s.linearize || w.is_linear());
        Pipe {
            levels: s.bit_depth.levels(),
            space: s.working_space,
            linear,
            linear_blend: s.blend_linear && !linear,
            out: s.output_space.unwrap_or(ColorSpace::Srgb),
            hdr: s.hdr,
            gamma24: s.working_space.is_none() && s.working_gamma_24(),
        }
    }

    /// The space whose curve encodes working-space pixels (unmanaged: the Working Gamma's, sRGB
    /// at 2.2 and Rec. 709's pure 2.4 power curve at 2.4).
    pub(crate) fn curve(&self) -> ColorSpace {
        self.space.unwrap_or(if self.gamma24 { ColorSpace::Rec709 } else { ColorSpace::Srgb })
    }

    /// The space Interpret As Linear Light encodes footage `f` in: its colour profile, else sRGB
    /// (managed; the working space converts from there) or the Working Gamma's curve (unmanaged).
    /// Unmanaged, a linear profile read from the file (an ACES EXR) is ignored too: with no
    /// working space to convert from it, its curve would leave linear values in the
    /// gamma-encoded composition. One assigned in Interpret Footage still applies, as it did.
    pub fn linear_footage_space(&self, f: &Footage) -> ColorSpace {
        let profile = f.color_profile.filter(|_| self.space.is_some() || !f.detected_linear_profile());
        profile.unwrap_or(if self.space.is_some() { ColorSpace::Srgb } else { self.curve() })
    }

    /// How float footage `f` (OpenEXR, float TIFF; linear light) is decoded: as stored when
    /// Interpret As Linear Light encodes it afterwards (once, with
    /// [`Pipe::linear_footage_space`]), or when a managed project converts it from a linear colour
    /// profile read from the file (ACEScg, ACES2065-1: its values already are that space's); back
    /// into its HLG or PQ signal when the pipeline decodes its Rec. 2100 profile (with a working
    /// space, or HLG the tone map converts), so the light is decoded once, with float footage
    /// that has no such signal encoded as below; else with the Working Gamma's curve when
    /// unmanaged and the sRGB curve otherwise (the working space converts from there).
    pub fn float_curve(&self, f: &Footage) -> crate::FloatCurve {
        let decodes_signal = f.color_profile.is_some_and(ColorSpace::is_hdr) && ((self.space.is_some() && !f.preserve_rgb) || self.hlg_to_sdr(f).is_some());
        let linear_profile = self.space.is_some() && f.detected_linear_profile();
        if f.linear_light_applies() || linear_profile {
            crate::FloatCurve::Linear
        } else if decodes_signal {
            crate::FloatCurve::Signal { gamma24: self.float_encoding() == crate::FloatCurve::Gamma24 }
        } else {
            self.float_encoding()
        }
    }

    /// The curve float footage is encoded with when nothing interprets it afterwards: the
    /// Working Gamma's when unmanaged (sRGB at 2.2, a pure 2.4 power curve at 2.4), else sRGB.
    pub fn float_encoding(&self) -> crate::FloatCurve {
        if self.space.is_none() && self.gamma24 { crate::FloatCurve::Gamma24 } else { crate::FloatCurve::Srgb }
    }

    /// Footage `f` from its colour profile (`None` = sRGB) → working space; nothing for
    /// Preserve RGB, whose values enter the working space as the file stores them. HLG footage
    /// with Tone Map HDR to SDR converts as [`Pipe::hlg_to_sdr`] says, also without a working
    /// space: to the Working Gamma's curve then.
    pub fn media_in(&self, f: &Footage) -> Option<Conversion> {
        if let Some(c) = self.tone_map_in(f) {
            return Some(c);
        }
        let ws = self.space.filter(|_| !f.preserve_rgb)?;
        Conversion::new(f.color_profile.unwrap_or(ColorSpace::Srgb), false, ws, self.linear)
    }

    /// The conversion [`Pipe::media_in`] makes of HLG footage `f` for SDR, where
    /// [`Pipe::hlg_to_sdr`] applies.
    pub fn tone_map_in(&self, f: &Footage) -> Option<Conversion> {
        self.hlg_to_sdr(f).map(|(to, linear)| Conversion::hlg_to_sdr(to, linear))
    }

    /// How native-size analysis frames ([`crate::footage_analysis_frame`]) read footage `f`: with
    /// [`Pipe::float_curve`] where [`Pipe::hlg_to_sdr`] applies, because that conversion decodes
    /// the footage's Rec. 2100 profile and needs the signal handed over; the plain
    /// [`crate::FootageSource::frame`] curve elsewhere, so footage no conversion touches is
    /// analysed from the frames its analysis keys stand for.
    pub fn analysis_float(&self, f: &Footage) -> crate::FloatCurve {
        self.hlg_to_sdr(f).map_or(crate::FloatCurve::Srgb, |_| self.float_curve(f))
    }

    /// The space footage `f` is converted to from HLG for SDR, and whether it is linear: the
    /// working space, or without one the Working Gamma's encoding. `None` unless
    /// [`Footage::tone_map_hdr_applies`]. Without a working space nothing else counts: nothing
    /// converts to the output space then ([`Pipe::output`]). With one, also `None` when the
    /// working or output space is HDR (Rec. 2100 PQ / HLG), which takes HLG as scene light, the
    /// BT.2408 reference white at 1.0.
    pub fn hlg_to_sdr(&self, f: &Footage) -> Option<(ColorSpace, bool)> {
        if !f.tone_map_hdr_applies() {
            return None;
        }
        match self.space {
            None => Some((self.curve(), false)),
            Some(ws) => (!ws.is_hdr() && !self.out.is_hdr()).then_some((ws, self.linear)),
        }
    }

    /// Authored colours (solids, text, shapes) → working space: linearised in a linear working
    /// space.
    pub fn authored_in(&self) -> Option<Conversion> {
        self.linear.then(|| Conversion::linearize(self.curve()))
    }

    /// Working space → blending space (linear when blending with 1.0 gamma).
    pub fn to_blend(&self) -> Option<Conversion> {
        self.linear_blend.then(|| Conversion::linearize(self.curve()))
    }

    /// Blending space → working space.
    pub fn from_blend(&self) -> Option<Conversion> {
        self.linear_blend.then(|| Conversion::delinearize(self.curve()))
    }

    /// Working space → the output space (top-level comp output; sRGB by default). `None` when
    /// unmanaged or when [`Pipe::output_hdr`] applies.
    pub fn output(&self) -> Option<Conversion> {
        let ws = self.space?;
        if self.output_hdr().is_some() {
            return None;
        }
        Conversion::new(ws, self.linear, self.out, false)
    }

    /// The pipe without the HDR step (Clip), as [`crate::RenderOpts::skip_hdr_step`] renders
    /// with: [`Pipe::output`] converts to the output space as it is.
    pub fn without_hdr_step(self) -> Pipe {
        Pipe { hdr: HdrMode::Clip, ..self }
    }

    /// The top-level frame of a [`Pipe::without_hdr_step`] render (output-encoded, straight colour)
    /// → linear light in the output space's primaries: the output space's curve, or the Working
    /// Gamma's when unmanaged (sRGB at 2.2, a pure 2.4 power curve at 2.4). The identity for a
    /// linear output (ACES).
    pub fn output_linear(&self) -> Conversion {
        Conversion::linearize(self.output_linear_space())
    }

    /// The space whose primaries and white the frame of [`Pipe::output_linear`] is in: the output
    /// space, or the Working Gamma's (sRGB or Rec. 709, the same primaries) when unmanaged.
    pub fn output_linear_space(&self) -> ColorSpace {
        if self.space.is_some() { self.out } else { self.curve() }
    }

    /// Output with HDR compand / tone mapping (standard-dynamic-range outputs only): working
    /// space → linear output primaries, the HDR curve, then the output's encoding.
    pub fn output_hdr(&self) -> Option<(Option<Conversion>, HdrMode, Conversion)> {
        let ws = self.space?;
        (self.hdr != HdrMode::Clip && !self.out.is_hdr())
            .then(|| (Conversion::new(ws, self.linear, self.out, true), self.hdr, Conversion::delinearize(self.out)))
    }

    /// One pixel clamped and quantised to the bit depth.
    pub fn quantize_px(&self, mut p: [f32; 4]) -> [f32; 4] {
        if let Some(l) = self.levels {
            quantize_px(&mut p, l, 1.0 / l);
        }
        p
    }

    /// A copy of `src` converted by `c` and quantised to the bit depth, in one pass: one read and
    /// one write of the frame instead of a copy, a conversion and a quantise pass (a 1080p float
    /// frame is 33 MB, and these passes are limited by memory speed). The same pixels as
    /// [`convert`] then [`Pipe::quantize`].
    pub fn copy_converted(&self, src: &Image, c: Option<&Conversion>) -> Image {
        let levels = self.levels;
        let data = src
            .data
            .par_iter()
            .map(|&p| {
                let mut p = c.map_or(p, |c| convert_px(p, c));
                if let Some(l) = levels {
                    quantize_px(&mut p, l, 1.0 / l);
                }
                p
            })
            .collect();
        Image { width: src.width, height: src.height, data }
    }

    /// Clamp and quantise to the bit depth (no-op in 32 bpc).
    pub fn quantize(&self, img: &mut Image) {
        self.quantize_region(img, Region::Full);
    }

    /// Re-encode a composited canvas and quantise it at the project depth. In 8 bpc
    /// the canvas has already been quantised after each layer. For an opaque pixel
    /// and independent channel curves there are only 256 possible channel inputs.
    pub(crate) fn convert_and_quantize(&self, img: &mut Image, c: &Conversion) {
        if !self.convert_8bit::<true>(img, c) {
            convert(img, c);
            self.quantize(img);
        }
    }

    /// Enter the blending space at full precision. Only the input is quantised.
    pub(crate) fn convert_for_blend(&self, img: &mut Image, c: &Conversion) {
        if !self.convert_8bit::<false>(img, c) {
            convert(img, c);
        }
    }

    fn convert_8bit<const QUANTIZE: bool>(&self, img: &mut Image, c: &Conversion) -> bool {
        if self.levels != Some(255.0) || c.matrix.is_some() || c.hlg_ootf.is_some() || img.data.len() < 4096 {
            return false;
        }
        let apply = |p| {
            let out = convert_px(p, c);
            if QUANTIZE { self.quantize_px(out) } else { out }
        };
        let lut: [f32; 256] = std::array::from_fn(|i| {
            let v = i as f32 * (1.0 / 255.0);
            apply([v, v, v, 1.0])[0]
        });
        img.data.par_iter_mut().for_each(|p| {
            // Quantisation clamps all channels to the rounded alpha.
            if p[3] == 0.0 {
                if QUANTIZE {
                    *p = [0.0; 4];
                }
                return;
            }
            if p[3] == 1.0 {
                let codes = [p[0], p[1], p[2]].map(|v| (v * 255.0 + 0.5) as u8);
                // Only substitute exact expanded codes. A noncanonical float can
                // cross a rounding boundary if quantised before conversion.
                if (0..3).all(|k| p[k].to_bits() == (codes[k] as f32 * (1.0 / 255.0)).to_bits()) {
                    *p = [lut[codes[0] as usize], lut[codes[1] as usize], lut[codes[2] as usize], 1.0];
                    return;
                }
            }
            *p = apply(*p);
        });
        true
    }

    /// Clamp and quantise the pixels of `region` (no-op in 32 bpc). Pixels outside it must
    /// already be quantised (checked in debug builds).
    pub fn quantize_region(&self, img: &mut Image, region: Region) {
        let Some(l) = self.levels else { return };
        let r = match region {
            Region::Empty => None,
            Region::Full => Some(PxRect { x0: 0, y0: 0, x1: img.width, y1: img.height }),
            Region::Rect(r) => Some(r.clamp_to(img.width, img.height)),
        };
        if let Some(r) = r {
            quantize_rect(img, r, l);
        }
        #[cfg(debug_assertions)]
        if img.data.len() <= 1 << 20 {
            let inv = 1.0 / l;
            let bad = img.data.iter().position(|p| {
                let q = |v: f32, hi: f32| (v.clamp(0.0, hi) * l).round() * inv;
                let a = q(p[3], 1.0);
                (p[3] - a).abs() > 1e-5 || (0..3).any(|c| (p[c] - q(p[c], a)).abs() > 1e-5)
            });
            if let Some(i) = bad {
                debug_assert!(
                    false,
                    "pixel ({}, {}) outside the quantised region {region:?} is not quantised: {:?}",
                    i as u32 % img.width,
                    i as u32 / img.width,
                    img.data[i]
                );
            }
        }
    }

    /// Hash of everything that changes pixels (for cache keys).
    pub fn key(&self) -> u64 {
        let mut k = self.levels.map_or(0, |l| l as u64);
        k = k.wrapping_mul(31).wrapping_add(self.space.map_or(7, |s| s as u64 + 11));
        k = k.wrapping_mul(31).wrapping_add(self.linear as u64 * 2 + self.linear_blend as u64);
        k = k.wrapping_mul(31).wrapping_add(self.out as u64 * 4 + self.hdr as u64);
        k = k.wrapping_mul(31).wrapping_add(self.gamma24 as u64);
        k
    }
}

/// A pixel rectangle `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PxRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl PxRect {
    /// The pixels covering the real-valued box `[x0, x1] × [y0, y1]` grown by `margin`.
    pub fn covering(x0: f64, y0: f64, x1: f64, y1: f64, margin: f64) -> Option<PxRect> {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return None;
        }
        let c = |v: f64| v.clamp(0.0, u32::MAX as f64) as u32;
        Some(PxRect { x0: c((x0 - margin).floor()), y0: c((y0 - margin).floor()), x1: c((x1 + margin).ceil()), y1: c((y1 + margin).ceil()) })
    }
    fn clamp_to(self, w: u32, h: u32) -> PxRect {
        let (x1, y1) = (self.x1.min(w), self.y1.min(h));
        PxRect { x0: self.x0.min(x1), y0: self.y0.min(y1), x1, y1 }
    }
}

/// The part of a canvas that a drawing step may have changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Empty,
    Rect(PxRect),
    Full,
}

/// Clamp premultiplied pixels to 0..1 (colour ≤ alpha) and round to `levels` steps.
pub fn quantize(img: &mut Image, levels: f32) {
    quantize_rect(img, PxRect { x0: 0, y0: 0, x1: img.width, y1: img.height }, levels);
}

/// [`quantize`] restricted to a rectangle (already clamped to the image), row-parallel.
fn quantize_rect(img: &mut Image, r: PxRect, levels: f32) {
    if r.x0 >= r.x1 || r.y0 >= r.y1 {
        return;
    }
    let inv = 1.0 / levels;
    let w = img.width as usize;
    let (x0, x1) = (r.x0 as usize, r.x1 as usize);
    img.data[r.y0 as usize * w..r.y1 as usize * w].par_chunks_mut(w).for_each(|row| {
        // Runs of all-zero pixels (+0.0 in every channel) quantise to themselves: skip them a
        // cache line at a time (sparse shape, precomp and glow buffers are mostly empty).
        let (blocks, rest) = row[x0..x1].as_chunks_mut::<4>();
        for b in blocks {
            if b.as_flattened().iter().fold(0, |a, v| a | v.to_bits()) != 0 {
                for p in b {
                    quantize_px(p, levels, inv);
                }
            }
        }
        for p in rest {
            quantize_px(p, levels, inv);
        }
    });
}

/// Convert premultiplied pixels (on straight colour).
pub fn convert(img: &mut Image, c: &Conversion) {
    img.data.par_iter_mut().for_each(|p| *p = convert_px(*p, c));
}

/// [`convert`] of one pixel.
#[inline]
fn convert_px(p: [f32; 4], c: &Conversion) -> [f32; 4] {
    let a = p[3];
    if a <= 0.0 {
        return p;
    }
    let o = c.apply([p[0] / a, p[1] / a, p[2] / a]);
    [o[0] * a, o[1] * a, o[2] * a, a]
}

/// Compand: an exponential knee from 80%, approaching 1.0 (linear light, per channel).
pub fn compand(v: f32) -> f32 {
    const K: f32 = 0.8;
    if v <= K { v } else { K + (1.0 - K) * (1.0 - (-(v - K) / (1.0 - K)).exp()) }
}

/// Extended Reinhard tone mapping of luminance with white at `W` (linear light).
pub fn tone_map(c: [f32; 3]) -> [f32; 3] {
    const W: f32 = 4.0;
    let l = effectcraft_color::luminance(c[0], c[1], c[2]);
    if l <= 0.0 {
        return c;
    }
    let lm = l * (1.0 + l / (W * W)) / (1.0 + l);
    let k = lm / l;
    c.map(|v| v * k)
}

/// The HDR step of [`Pipe::output_hdr`] on premultiplied pixels.
pub fn output_hdr(img: &mut Image, to_linear: Option<Conversion>, mode: HdrMode, encode: Conversion) {
    img.data.par_iter_mut().for_each(|p| {
        let a = p[3];
        if a <= 0.0 {
            return;
        }
        let mut c = [p[0] / a, p[1] / a, p[2] / a];
        if let Some(t) = &to_linear {
            c = t.apply(c);
        }
        c = match mode {
            HdrMode::Clip => c,
            HdrMode::Compand => c.map(compand),
            HdrMode::ToneMap => tone_map(c),
        };
        let o = encode.apply(c);
        *p = [o[0] * a, o[1] * a, o[2] * a, a];
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Skipping all-zero runs leaves every pixel as quantising it one by one does, bit for bit
    /// (negative zeros and lone pixels in empty runs included).
    #[test]
    fn quantize_skips_only_zero_runs() {
        let mut img = Image::new(23, 7);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = match i % 11 {
                0 => [0.3, -0.2, 0.71, 0.9],
                3 => [-0.0, 0.0, 0.0, 0.0],
                5 => [0.0, 0.0, 0.0, -0.0],
                7 => [1.7, 0.4, f32::NAN, 0.5],
                _ => [0.0; 4],
            };
        }
        for levels in [255.0f32, 32_768.0] {
            let mut want = img.clone();
            for p in &mut want.data {
                quantize_px(p, levels, 1.0 / levels);
            }
            for r in [PxRect { x0: 0, y0: 0, x1: 23, y1: 7 }, PxRect { x0: 3, y0: 1, x1: 20, y1: 6 }] {
                let mut got = img.clone();
                quantize_rect(&mut got, r, levels);
                for (i, (g, p)) in got.data.iter().zip(&img.data).enumerate() {
                    let (x, y) = (i as u32 % 23, i as u32 / 23);
                    let w = if x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1 { want.data[i] } else { *p };
                    assert_eq!(g.map(f32::to_bits), w.map(f32::to_bits), "{levels} {r:?} px ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn output_lookup_matches_separate_passes_bit_for_bit() {
        use effectcraft_project::BitDepth;
        let mut canvas = Image::new(256, 32);
        for (i, p) in canvas.data.iter_mut().enumerate() {
            let v = i as u8;
            *p = match i / 256 {
                0 => [0.3, 0.71, 0.9, 1.0],
                1 => [0.1, 0.05, 0.17, 0.2],
                2 => [-0.0, f32::NAN, f32::INFINITY, 1.0],
                3 => [0.25, -0.5, 2.0, 0.0],
                4 => [v as f32 / 255.0, -0.1, 1.1, 1.0],
                _ => effectcraft_raster::expand_u8([v, 255 - v, v.rotate_left(3), 255]),
            };
        }
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
            let pipe = Pipe::of(&ProjectSettings { bit_depth: depth, ..Default::default() });
            for c in [
                Conversion::delinearize(ColorSpace::Srgb),
                Conversion::new(ColorSpace::Rec709, false, ColorSpace::Srgb, false).unwrap(),
                Conversion::new(ColorSpace::DisplayP3, false, ColorSpace::Srgb, false).unwrap(),
                Conversion::hlg_to_sdr(ColorSpace::Srgb, false),
            ] {
                let mut want = canvas.clone();
                convert(&mut want, &c);
                pipe.quantize(&mut want);
                let mut got = canvas.clone();
                pipe.convert_and_quantize(&mut got, &c);
                for (p, q) in got.data.iter().zip(&want.data) {
                    assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "{depth:?}, {c:?}");
                }
            }
        }
    }

    #[test]
    fn entering_linear_blend_keeps_unrounded_values_and_signed_zero() {
        let pipe = Pipe::of(&ProjectSettings { bit_depth: effectcraft_project::BitDepth::Bpc8, blend_linear: true, ..Default::default() });
        let c = pipe.to_blend().unwrap();
        let mut got = Image::new(256, 32);
        for (i, p) in got.data.iter_mut().enumerate() {
            *p = effectcraft_raster::expand_u8([i as u8, 15, 29, 255]);
        }
        got.data[0] = [-0.0, 0.0, 0.0, 1.0];
        got.data[1] = [0.31, 0.19, 0.42, 0.5];
        got.data[2] = [0.13, 0.04, 0.16, 1.0];
        got.data[3] = [1.0, 0.0, 0.0, 0.0];
        let mut want = got.clone();
        convert(&mut want, &c);
        pipe.convert_for_blend(&mut got, &c);
        for (p, q) in got.data.iter().zip(&want.data) {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits));
        }
    }

    /// The fused footage pass gives the pixels of a copy, a conversion and a quantise pass, bit
    /// for bit, at every depth, with and without a conversion.
    #[test]
    fn copy_converted_is_convert_then_quantize() {
        let mut img = Image::new(17, 5);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = match i % 7 {
                0 => [0.3, -0.2, 0.71, 0.9],
                1 => [-0.0, 0.0, 0.0, 0.0],
                2 => [1.7, 0.4, f32::NAN, 0.5],
                3 => [0.0; 4],
                _ => [i as f32 / 90.0, 0.5, 0.25, 1.0],
            };
        }
        for depth in [effectcraft_project::BitDepth::Bpc8, effectcraft_project::BitDepth::Bpc16, effectcraft_project::BitDepth::Bpc32] {
            let pipe = Pipe::of(&ProjectSettings { bit_depth: depth, ..Default::default() });
            for c in [None, Some(Conversion::linearize(ColorSpace::Srgb))] {
                let mut want = img.clone();
                if let Some(c) = &c {
                    convert(&mut want, c);
                }
                pipe.quantize(&mut want);
                let got = pipe.copy_converted(&img, c.as_ref());
                let bits = |i: &Image| i.data.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
                assert_eq!(bits(&got), bits(&want), "{depth:?} conversion {}", c.is_some());
            }
        }
    }

    /// Float footage in a linear colour profile (an ACES EXR) reaches a managed project as its
    /// linear values converted from that profile, Interpret As Linear Light on or off: the
    /// float decode must not sRGB-encode values the profile then reads as linear. Unmanaged
    /// projects ignore the profile and keep encoding float footage as before.
    #[test]
    fn linear_profile_float_footage_is_converted_from_its_linear_values() {
        let file = [0.8f32, 0.3, 0.1];
        let decode = |curve: crate::FloatCurve, v: f32| match curve {
            crate::FloatCurve::Srgb | crate::FloatCurve::Signal { gamma24: false } => ColorSpace::Srgb.encode(v),
            crate::FloatCurve::Gamma24 | crate::FloatCurve::Signal { gamma24: true } => v.powf(1.0 / 2.4),
            crate::FloatCurve::Linear => v,
        };
        for ws in [ColorSpace::Aces2065, ColorSpace::AcesCg, ColorSpace::Srgb] {
            let pipe = Pipe::of(&ProjectSettings { working_space: Some(ws), ..Default::default() });
            for profile in [ColorSpace::Aces2065, ColorSpace::AcesCg] {
                for linear_light in [false, true] {
                    let f = Footage { color_profile: Some(profile), color_profile_detected: true, linear_light, ..Default::default() };
                    let mut got = Image::new(1, 1);
                    let c = file.map(|v| decode(pipe.float_curve(&f), v));
                    got.data[0] = [c[0], c[1], c[2], 1.0];
                    if linear_light {
                        got = crate::frames::interpret_pixels(&got, &f, pipe.linear_footage_space(&f));
                    }
                    if let Some(m) = pipe.media_in(&f) {
                        convert(&mut got, &m);
                    }
                    let mut want = Image::new(1, 1);
                    want.data[0] = [file[0], file[1], file[2], 1.0];
                    if let Some(m) = Conversion::new(profile, true, ws, pipe.linear) {
                        convert(&mut want, &m);
                    }
                    for (g, w) in got.data[0].iter().zip(&want.data[0]) {
                        assert!((g - w).abs() < 1e-4, "{profile:?} in {ws:?}, linear light {linear_light}: {:?} vs {:?}", got.data[0], want.data[0]);
                    }
                }
            }
        }
        // No working space: an ACES profile changes nothing, Interpret As Linear Light on or off.
        let unmanaged = Pipe::of(&ProjectSettings::default());
        for linear_light in [false, true] {
            let aces = Footage { color_profile: Some(ColorSpace::Aces2065), color_profile_detected: true, linear_light, ..Default::default() };
            let plain = Footage { linear_light, ..Default::default() };
            assert_eq!(unmanaged.float_curve(&aces), unmanaged.float_curve(&plain), "linear light {linear_light}");
            assert_eq!(unmanaged.linear_footage_space(&aces), unmanaged.linear_footage_space(&plain), "linear light {linear_light}");
        }
    }

    /// A linear profile assigned in Interpret Footage, as projects saved before profiles were
    /// read from OpenEXR files have them, keeps applying as it did: a PNG assigned ACEScg with
    /// Interpret As Linear Light in a project without a working space is encoded in ACEScg, not
    /// the Working Gamma's curve, and a managed project decodes float footage assigned ACES as
    /// any other float footage. Only profiles read from the file get the new handling.
    #[test]
    fn assigned_linear_profiles_keep_their_behaviour() {
        let unmanaged = Pipe::of(&ProjectSettings::default());
        for profile in [ColorSpace::AcesCg, ColorSpace::Aces2065] {
            let assigned = Footage { path: "plate.png".into(), color_profile: Some(profile), linear_light: true, ..Default::default() };
            assert_eq!(unmanaged.linear_footage_space(&assigned), profile, "{profile:?}");
            let detected = Footage { color_profile_detected: true, ..assigned.clone() };
            assert_ne!(unmanaged.linear_footage_space(&detected), profile, "{profile:?}");
            let managed = Pipe::of(&ProjectSettings { working_space: Some(ColorSpace::AcesCg), ..Default::default() });
            let float = Footage { path: "plate.exr".into(), color_profile: Some(profile), ..Default::default() };
            assert_eq!(managed.float_curve(&float), managed.float_encoding(), "{profile:?}");
            assert_ne!(managed.float_curve(&Footage { color_profile_detected: true, ..float.clone() }), managed.float_encoding(), "{profile:?}");
        }
    }
}
