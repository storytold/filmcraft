//! Colour, keying and matte effects.

use filmcraft_color::{Matrix, hsl_to_rgb, rgb_to_hsl, rgb_to_ycbcr};
use filmcraft_project::EffectInstance;
use filmcraft_project::effect::LIGHT_IDS;
use rayon::prelude::*;

use super::{Affine, FxCtx, Image, Vec2, blur_plane, bv, chv, cv, dec, enc, fv, lin, luma, pv, smoothstep};

/// Lighting Effects: up to five directional / omni / spot lights, ambience, gloss and a bump map
/// from the layer's own luminance.
pub fn lighting(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    struct L {
        kind: u32,
        color: [f32; 3],
        c: Vec2,
        major: f64,
        minor: f64,
        rot: (f64, f64),
        intensity: f32,
        focus: f32,
    }
    let diag = (img.w as f64).hypot(img.h as f64);
    let lights: Vec<L> = LIGHT_IDS
        .iter()
        .map(|ids| L {
            kind: chv(e, ids[0]),
            color: lin(cv(e, ids[1], cx)),
            c: pv(e, ids[2], cx, img),
            major: (fv(e, ids[3], cx) as f64 / 100.0 * diag).max(1.0),
            minor: (fv(e, ids[4], cx) as f64 / 100.0 * diag).max(1.0),
            rot: (fv(e, ids[5], cx) as f64).to_radians().sin_cos(),
            intensity: fv(e, ids[6], cx) / 20.0,
            focus: fv(e, ids[7], cx) / 100.0,
        })
        .filter(|l| l.kind != 0)
        .collect();
    let amb = lin(cv(e, "ambient_color", cx)).map(|v| v * fv(e, "ambient", cx) / 100.0);
    let gloss = fv(e, "gloss", cx) / 100.0;
    let material = (fv(e, "material", cx) / 100.0 + 1.0) / 2.0;
    let exposure = 2f32.powf(fv(e, "exposure", cx) / 100.0 * 2.0);
    let bump = fv(e, "bump_height", cx) / 100.0 * 4.0;
    let white_high = bv(e, "white_high");
    let src = img.clone();
    let lum = |x: isize, y: isize| {
        let p = src.get_clamped(x, y);
        let l = luma(Image::unpremul(p));
        if white_high { l } else { 1.0 - l }
    };
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let p = &mut row[x * 4..x * 4 + 4];
            if p[3] <= 1e-6 {
                continue;
            }
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            let (gx, gy) = if bump != 0.0 {
                (
                    (lum(x as isize + 1, y as isize) - lum(x as isize - 1, y as isize)) * bump,
                    (lum(x as isize, y as isize + 1) - lum(x as isize, y as isize - 1)) * bump,
                )
            } else {
                (0.0, 0.0)
            };
            let mut light = amb;
            let mut spec = [0.0f32; 3];
            for l in &lights {
                let (dx, dy) = (px - l.c.x, py - l.c.y);
                let (s, c) = l.rot;
                let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
                let fall = match l.kind {
                    1 => 1.0,
                    2 => {
                        let d = ((dx * dx + dy * dy).sqrt() / l.major) as f32;
                        (1.0 - d).max(0.0).powi(2)
                    }
                    _ => {
                        let d = ((u / l.major).powi(2) + (v / l.minor).powi(2)).sqrt() as f32;
                        1.0 - smoothstep(l.focus * 0.95, 1.0, d)
                    }
                };
                // bump shading: light direction in the image plane (towards the light), tilted 45°
                let (lx, ly) = if l.kind == 1 { (l.rot.1 as f32, l.rot.0 as f32) } else { (-dx as f32, -dy as f32) };
                let ln = (lx * lx + ly * ly).sqrt().max(1e-6);
                let shade = (1.0 - (gx * lx + gy * ly) / ln).max(0.0);
                for k in 0..3 {
                    light[k] += l.color[k] * l.intensity * fall * shade;
                    spec[k] += l.color[k] * gloss.max(0.0) * fall.powi(8) * l.intensity.max(0.0);
                }
            }
            let c = Image::unpremul([p[0], p[1], p[2], p[3]]);
            for k in 0..3 {
                let s = spec[k] * (1.0 - material) + spec[k] * c[k] * material;
                let v = ((c[k] * light[k] + s) * exposure).max(0.0);
                p[k] = v * p[3];
            }
        }
    });
}

/// ASC CDL (v1.2): clamp(in × slope + offset)^power per channel, then saturation (Rec. 709 luma),
/// on display-encoded values (`gpufx::FxOp::AscCdl`).
pub(crate) fn cdl(c: [f32; 3], s: [f32; 3], o: [f32; 3], p: [f32; 3], sat: f32) -> [f32; 3] {
    let mut v = [0.0; 3];
    for k in 0..3 {
        v[k] = (c[k] * s[k] + o[k]).clamp(0.0, 1.0).powf(p[k].max(0.0));
    }
    let l = luma(v);
    v.map(|q| (l + sat * (q - l)).clamp(0.0, 1.0))
}

#[allow(unused_imports)]
pub(crate) use crate::gpufx::limit;

/// Logo Cutout: removes a flat white/black/custom background by un-multiplying it — the alpha of
/// a pixel is how far it is from the background towards the gamut edge, and the colour is
/// recovered as if it had been composited over that background.
pub fn logo_cutout(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let bg = match chv(e, "background") {
        0 => [1.0; 3],
        1 => [0.0; 3],
        _ => {
            let c = cv(e, "color", cx);
            [c[0], c[1], c[2]]
        }
    };
    let th = fv(e, "threshold", cx) / 100.0;
    let soft = (fv(e, "softness", cx) / 100.0).max(1e-3);
    let unmult = bv(e, "unmultiply");
    let invert = bv(e, "invert");
    img.px.par_chunks_mut(4).for_each(|p| {
        if p[3] <= 1e-6 {
            return;
        }
        let v = enc(Image::unpremul([p[0], p[1], p[2], p[3]]));
        let mut a0 = 0.0f32;
        for k in 0..3 {
            let d = v[k] - bg[k];
            let room = if d >= 0.0 { 1.0 - bg[k] } else { bg[k] };
            if room > 1e-6 {
                a0 = a0.max(d.abs() / room);
            }
        }
        let a0 = a0.clamp(0.0, 1.0);
        let mut a = ((a0 - th) / ((1.0 - th).max(1e-3) * soft)).clamp(0.0, 1.0);
        if invert {
            a = 1.0 - a;
        }
        let col = if unmult && a0 > 1e-4 && !invert { [0, 1, 2].map(|k| (bg[k] + (v[k] - bg[k]) / a0).clamp(0.0, 1.0)) } else { v };
        let l = dec(col);
        let na = a * p[3];
        p.copy_from_slice(&[l[0] * na, l[1] * na, l[2] * na, na]);
    });
}

/// Ultra Key's matte on an instance with `REFERENCE_KEY` (#6388), fitted to the reference's
/// mattes (recorded privately; none is stored here). On the display colour, in Rec.601 chroma with
/// Cb widened by [`ReferenceMatte::CB_WEIGHT`]: `x` is the sine of the angle between the pixel's
/// chroma and the key's, 1 past a right angle and for grey (chroma below [`ReferenceMatte::GREY`]
/// of the key's), times Transparency's gain. Shadow and Highlight each open a share of what is
/// left for colours darker or brighter than the key, `m = 1 - (1 - x)(1 - shadow)(1 - highlight)`,
/// and Pedestal is applied last as `(1 + p) m - p`. Tolerance widens the core around the key that
/// is fully keyed.
struct ReferenceMatte {
    key: [f32; 3],
    kn: f32,
    /// the key's Cb-weighted chroma and its length
    k: (f32, f32, f32),
    gain: f32,
    highlight: f32,
    shadow: f32,
    core: f32,
    pedestal: f32,
}

impl ReferenceMatte {
    const CB_WEIGHT: f32 = 1.2612;
    const GREY: f32 = 0.3963;
    const BEYOND: f32 = 0.5;
    /// Log-gain of Transparency about its default 45, with `t = T - 45`: `0.0315 (-t)` below it,
    /// flat up to `t = 5`, then `-0.029 (t - 5)`.
    const GAIN_BELOW: f32 = 0.0315;
    const GAIN_ABOVE: f32 = 0.029;
    const GAIN_FLAT: f32 = 5.0;
    /// Shadow: `kS · D^qS` for a colour `D` darker (relative luma) than the key.
    const SHADOW: (f32, f32) = (2.2082, 0.4319);
    /// Highlight: `kH · B^qH` for a colour `B` brighter than the key.
    const HIGHLIGHT: (f32, f32) = (2.7252, 2.1425);

    fn new(kc: [f32; 3], transparency: f32, highlight: f32, shadow: f32, tolerance: f32, pedestal: f32) -> Self {
        let key = Self::ycc601(kc);
        Self {
            key,
            kn: key[1].hypot(key[2]),
            k: (Self::CB_WEIGHT * key[1], key[2], (Self::CB_WEIGHT * key[1]).hypot(key[2])),
            gain: {
                let t = transparency - 45.0;
                (if t < 0.0 { -Self::GAIN_BELOW * t } else { -Self::GAIN_ABOVE * (t - Self::GAIN_FLAT).max(0.0) }).exp()
            },
            highlight: highlight / 100.0,
            shadow: shadow / 100.0,
            core: tolerance.max(0.0) / 50.0 * 0.1,
            pedestal: (pedestal / 100.0).clamp(0.0, 1.0),
        }
    }

    fn ycc601(c: [f32; 3]) -> [f32; 3] {
        let y = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
        [y, (c[2] - y) * 0.564, (c[0] - y) * 0.713]
    }

    /// The matte (0 keyed, 1 kept) of a display colour.
    fn alpha(&self, v: [f32; 3]) -> f32 {
        let q = Self::ycc601(v);
        let (k1, k2, kk) = self.k;
        let (c1, c2) = (Self::CB_WEIGHT * q[1], q[2]);
        let cn = c1.hypot(c2);
        let dot = c1 * k1 + c2 * k2;
        // past a right angle the colour is opaque and above 1, by up to Self::BEYOND at the
        // opposite chroma, so a Transparency gain below 1 still shows in far colours
        let sin = if dot > 0.0 { (c1 * k2 - c2 * k1).abs() / (cn * kk).max(1e-9) } else { 1.0 + Self::BEYOND * (-dot / (cn * kk).max(1e-9)).min(1.0) };
        let sat = smoothstep(0.0, 1.0, cn / self.kn.max(1e-6) / Self::GREY);
        let m0 = sin * sat + (1.0 - sat);
        let mut x = (self.gain * m0).clamp(0.0, 1.0);
        if self.core > 0.0 {
            let u = (q[1] - self.key[1]).hypot(q[2] - self.key[2]) / self.kn.max(1e-6);
            let t = (u / self.core).min(1.0);
            x *= t * t;
        }
        let d = ((self.key[0] - q[0]) / self.key[0].max(1e-6)).max(0.0);
        let b = ((q[0] - self.key[0]) / self.key[0].max(1e-6)).max(0.0);
        let s = (self.shadow * Self::SHADOW.0 * d.powf(Self::SHADOW.1)).clamp(0.0, 1.0);
        let h = (self.highlight * Self::HIGHLIGHT.0 * b.powf(Self::HIGHLIGHT.1)).clamp(0.0, 1.0);
        let m = 1.0 - (1.0 - x) * (1.0 - s) * (1.0 - h);
        ((1.0 + self.pedestal) * m - self.pedestal).clamp(0.0, 1.0)
    }
}

/// Ultra Key: a colour-difference keyer working in Y′CbCr against the key colour's chroma, with
/// Premiere's matte generation, cleanup, spill suppression and colour correction stages.
pub fn ultra_key(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let kc = cv(e, "key_color", cx);
    let k = rgb_to_ycbcr(kc[0], kc[1], kc[2], Matrix::Bt709);
    let kmag2 = (k[1] * k[1] + k[2] * k[2]).max(1e-6);
    let setting = chv(e, "setting");
    let reference = filmcraft_project::effect::uses_reference_key(e);
    // new instances: Setting Default leaves the sliders alone, so Pedestal acts there (#6388)
    let preset =
        if reference { filmcraft_project::effect::reference_ultra_key_setting(setting) } else { filmcraft_project::effect::ultra_key_setting(setting) };
    let pf = |id: &str, fallback: f32| preset.and_then(|rows| rows.iter().find(|(k, _)| *k == id).map(|(_, v)| *v as f32)).unwrap_or(fallback);
    let transparency = pf("transparency", fv(e, "transparency", cx)) / 100.0;
    let highlight = pf("highlight", fv(e, "highlight", cx)) / 100.0;
    let shadow = pf("shadow", fv(e, "shadow", cx)) / 100.0;
    let tol = 0.08 + pf("tolerance", fv(e, "tolerance", cx)) / 100.0 * 0.5;
    let pedestal = (pf("pedestal", fv(e, "pedestal", cx)) / 100.0 * 0.3).min(0.9);
    let gain = 1.0 + 2.0 * transparency;
    let output = chv(e, "output");
    let dom = if kc[1] >= kc[0] && kc[1] >= kc[2] {
        1
    } else if kc[2] >= kc[0] {
        2
    } else {
        0
    };
    // matte
    let n = img.w * img.h;
    let mut alpha = vec![1.0f32; n];
    let reference_matte = ReferenceMatte::new(
        [kc[0], kc[1], kc[2]],
        pf("transparency", fv(e, "transparency", cx)),
        pf("highlight", fv(e, "highlight", cx)),
        pf("shadow", fv(e, "shadow", cx)),
        pf("tolerance", fv(e, "tolerance", cx)),
        pf("pedestal", fv(e, "pedestal", cx)),
    );
    alpha.par_iter_mut().zip(img.px.par_chunks(4)).for_each(|(a, p)| {
        if p[3] <= 1e-6 {
            *a = 0.0;
            return;
        }
        if reference {
            *a = reference_matte.alpha(enc(Image::unpremul([p[0], p[1], p[2], p[3]])));
            return;
        }
        let v = enc(Image::unpremul([p[0], p[1], p[2], p[3]]));
        let y = rgb_to_ycbcr(v[0], v[1], v[2], Matrix::Bt709);
        let proj = (y[1] * k[1] + y[2] * k[2]) / kmag2;
        let perp = ((y[1] - proj * k[1]).powi(2) + (y[2] - proj * k[2]).powi(2)).sqrt() / kmag2.sqrt();
        let keyness = proj.clamp(0.0, 1.5) * (1.0 - smoothstep(0.0, tol, perp));
        let mut m = (1.0 - keyness * gain).clamp(0.0, 1.0);
        m += (y[0] - k[0]).max(0.0) * highlight * 2.0 * keyness.min(1.0);
        m += (k[0] - y[0]).max(0.0) * shadow * 2.0 * keyness.min(1.0);
        *a = ((m.clamp(0.0, 1.0) - pedestal) / (1.0 - pedestal)).clamp(0.0, 1.0);
    });
    // cleanup
    let choke = pf("choke", fv(e, "choke", cx)) / 100.0;
    let soften = pf("soften", fv(e, "soften", cx)) / 100.0;
    let contrast = pf("contrast", fv(e, "contrast", cx)) / 100.0;
    let mid = pf("mid_point", fv(e, "mid_point", cx)) / 100.0;
    if choke > 0.0 {
        let r = (choke * 4.0 * cx.px_scale).max(0.5);
        let b = blur_plane(&alpha, img.w, img.h, r);
        let c = choke * 0.5;
        alpha.par_iter_mut().zip(b.par_iter()).for_each(|(a, &bb)| *a = a.min(((bb - c) / (1.0 - c)).clamp(0.0, 1.0)));
    }
    if soften > 0.0 {
        alpha = blur_plane(&alpha, img.w, img.h, soften * 10.0 * cx.px_scale);
    }
    if contrast > 0.0 {
        let g = 1.0 + contrast * 4.0;
        alpha.par_iter_mut().for_each(|a| *a = ((*a - mid) * g + mid).clamp(0.0, 1.0));
    }
    // spill suppression + colour correction on the foreground
    let spill = pf("spill", fv(e, "spill", cx)) / 100.0;
    let desat = pf("desaturate", fv(e, "desaturate", cx)) / 100.0;
    let range = pf("range", fv(e, "range", cx)) / 100.0;
    let sluma = pf("spill_luma", fv(e, "spill_luma", cx)) / 100.0;
    let (cc_s, cc_h, cc_l) = (fv(e, "cc_saturation", cx) / 100.0, fv(e, "cc_hue", cx) / 360.0, fv(e, "cc_luminance", cx) / 100.0);
    let cc = (cc_s - 1.0).abs() > 1e-4 || cc_h.abs() > 1e-6 || (cc_l - 1.0).abs() > 1e-4;
    img.px.par_chunks_mut(4).zip(alpha.par_iter()).for_each(|(p, &a)| {
        let src_a = p[3];
        let mut v = enc(Image::unpremul([p[0], p[1], p[2], p[3]]));
        let (o1, o2) = (v[(dom + 1) % 3], v[(dom + 2) % 3]);
        let limit = o1.max(o2) * (1.0 - range) + (o1 + o2) * 0.5 * range;
        let excess = (v[dom] - limit).max(0.0);
        if excess > 0.0 && spill > 0.0 {
            let l0 = luma(v);
            v[dom] -= excess * spill;
            let l1 = luma(v);
            let lm = luma(v);
            v = v.map(|q| lm + (q - lm) * (1.0 - desat * (excess * 4.0).min(1.0)));
            let comp = (l0 - l1) * sluma;
            v = v.map(|q| q + comp);
        }
        if cc {
            let mut h = rgb_to_hsl(v[0].clamp(0.0, 1.0), v[1].clamp(0.0, 1.0), v[2].clamp(0.0, 1.0));
            h[0] = (h[0] + cc_h).rem_euclid(1.0);
            h[1] = (h[1] * cc_s).clamp(0.0, 1.0);
            h[2] = (h[2] * cc_l).clamp(0.0, 1.0);
            v = hsl_to_rgb(h[0], h[1], h[2]);
        }
        let l = dec(v);
        match output {
            1 => {
                let g = filmcraft_color::srgb_to_linear(a);
                p.copy_from_slice(&[g * src_a, g * src_a, g * src_a, src_a]);
            }
            2 => p.copy_from_slice(&[l[0] * src_a, l[1] * src_a, l[2] * src_a, src_a]),
            _ => {
                let na = a * src_a;
                p.copy_from_slice(&[l[0] * na, l[1] * na, l[2] * na, na]);
            }
        }
    });
}

/// Track Matte Key: multiplies the layer by another video track's alpha or luma (sampled where
/// the layer lands in the frame).
pub fn track_matte(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let idx = chv(e, "matte") as usize;
    if idx == 0 {
        return;
    }
    let Some(env) = cx.env else { return };
    let Some(matte) = env.track(idx - 1) else { return };
    apply_matte(img, &matte, &env.layer_to_output(), chv(e, "composite") == 1, bv(e, "reverse"));
}

/// Multiply `img` (layer pixels) by `matte` (output pixels) mapped through `m`.
pub(crate) fn apply_matte(img: &mut Image, matte: &Image, m: &Affine, use_luma: bool, reverse: bool) {
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let o = m.apply(Vec2::new(x as f64 + 0.5, y as f64 + 0.5));
            let s = matte.sample_bilinear(o.x as f32, o.y as f32);
            let mut v = if use_luma { filmcraft_color::linear_to_srgb(luma([s[0], s[1], s[2]]).clamp(0.0, 1.0)) } else { s[3] };
            if reverse {
                v = 1.0 - v;
            }
            for c in &mut row[x * 4..x * 4 + 4] {
                *c *= v.clamp(0.0, 1.0);
            }
        }
    });
}

/// Cineon Converter (Kodak Cineon printing-density model, film gamma 0.6, 0.002 density / code).
pub fn cineon(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let mode = chv(e, "conversion");
    let black = fv(e, "black10", cx);
    let white = fv(e, "white10", cx).max(black + 1.0);
    let ib = fv(e, "black_internal", cx) / 255.0;
    let iw = fv(e, "white_internal", cx) / 255.0;
    let gamma = fv(e, "gamma", cx).max(0.1);
    let roll = fv(e, "rolloff", cx) / 255.0;
    let cin = CineonParams { mode, black, white, ib, iw, gamma, roll };
    img.map_rgb(|c, _, _| dec(enc(c).map(|v| cineon_value(v, &cin))));
}

/// Cineon conversion settings: direction (`mode`), 10-bit black and white points, the internal
/// black and white, film gamma and highlight rolloff.
#[derive(Clone, Copy)]
pub(crate) struct CineonParams {
    pub mode: u32,
    pub black: f32,
    pub white: f32,
    pub ib: f32,
    pub iw: f32,
    pub gamma: f32,
    pub roll: f32,
}

pub(crate) fn cineon_value(v: f32, p: &CineonParams) -> f32 {
    let CineonParams { mode, black, white, ib, iw, gamma, roll } = *p;
    let k = 0.002 / 0.6;
    let offset = 10f32.powf((black - white) * k);
    match mode {
        0 => {
            let code = v * 1023.0;
            let linv = ((10f32.powf((code - white) * k) - offset) / (1.0 - offset)).max(0.0);
            let mut o = linv.powf(1.0 / gamma);
            o = ib + o * (iw - ib);
            let r0 = 1.0 - roll;
            if roll > 1e-4 && o > r0 {
                o = r0 + roll * (1.0 - (-(o - r0) / roll).exp());
            }
            o.clamp(0.0, 1.0)
        }
        1 => {
            let d = ((v - ib) / (iw - ib).max(1e-4)).clamp(0.0, 1.0);
            let linv = d.powf(gamma);
            let code = white + (linv * (1.0 - offset) + offset).max(1e-6).log10() / k;
            (code / 1023.0).clamp(0.0, 1.0)
        }
        _ => {
            let code = v * 1023.0;
            (((code - black) / (white - black)) * (685.0 - 95.0) + 95.0) / 1023.0
        }
    }
}

/// Noise (and Noise (Legacy)): per-frame random noise added in display space, with grain size.
pub fn noise(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let amt = fv(e, "amount", cx) / 100.0;
    if amt <= 0.0 {
        return;
    }
    let colored = bv(e, "color");
    let clip = bv(e, "clip");
    let grain = (fv(e, "grain_size", cx).max(1.0) * cx.px_scale).max(1.0);
    let frame = crate::effects::noise_frame_seed(cx);
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let p = &mut row[x * 4..x * 4 + 4];
            let a = p[3];
            if a <= 0.0 {
                continue;
            }
            let (gx, gy) = ((x as f32 / grain) as usize, (y as f32 / grain) as usize);
            let h = |z: u64| crate::effects::hash3(gx, gy, z) - 0.5;
            let n0 = h(frame);
            let ns = if colored { [n0, h(frame + 7777), h(frame + 99_991)] } else { [n0; 3] };
            let c = enc([p[0] / a, p[1] / a, p[2] / a]);
            let mut o = [c[0] + ns[0] * amt, c[1] + ns[1] * amt, c[2] + ns[2] * amt];
            if clip {
                o = o.map(|v| v.clamp(0.0, 1.0));
            }
            let o = dec(o);
            p[0] = o[0] * a;
            p[1] = o[1] * a;
            p[2] = o[2] * a;
        }
    });
}
