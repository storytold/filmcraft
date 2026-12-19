//! Color Grading's tone controls on instances that carry
//! [`REFERENCE_TONE`](filmcraft_project::effect::REFERENCE_TONE) (#6495): Basic Correction ▸
//! Exposure, Contrast, Highlights, Shadows, Whites and Blacks, and Creative ▸ Faded Film, shaped
//! like the reference's curves. Instances saved without the flag keep the older curves in
//! `effects::lumetri` and `gpufx::FxOp::Lumetri`; HDR grading spaces keep them too, because the
//! curves below were measured on SDR frames only.
//!
//! The curves were fitted to our own measurements (#6270 V04b/V04c): a 256-level grey ramp and 48
//! colour patches through the reference, one control changed at a time, at ±25, ±50 and ±100,
//! Exposure ±0.5, ±1, ±2, ±3 and Faded Film 25, 50 and 100. They work on the SDR grading signal
//! `v` (the sRGB-encoded value, 0…1) and on its display light `L = v^2.4` (what Exposure doubles):
//!
//! - **Exposure** `e` (stops): below 0 a gain, `L·2^e`; above 0 the roll-off `1 − (1 − L)^(2^e)`,
//!   which has the gain's slope at black and reaches white only at white, so highlights compress
//!   instead of clipping.
//! - **Contrast** `c` (−1…1): a power curve around mid grey that keeps black and white,
//!   `0.5·(2v)^k` below 0.5 and its mirror above, `k = e^(0.4155·c)` (1.5 at +100, 1 / 1.5 at −100).
//! - **Highlights** `h` and **Shadows** `s` (−1…1): `x + amp·x^p·(1 − x)^q`, which keeps black and
//!   white, on `L` for Highlights and on `v` for Shadows, with `amp`, `p` and `q` following the
//!   amount (the `HIGHLIGHTS` / `SHADOWS` tables: `amp = k0·a + k1·a³`, `p = k2 + k3·a`,
//!   `q = k4 + k5·a`).
//! - **Whites** `w` (−1…1): a gain `2^w` in display light that clips at white.
//! - **Blacks** `b` (−1…1): a display-light offset of `0.0197·|b|` that keeps white: lifting
//!   `L + o·(1 − L)`, crushing `(L − o) / (1 − o)`.
//! - **Faded Film** `f` (0…1), on the luminance `Y` of the display light (Rec. 709 weights): below
//!   mid grey its signal rises by `0.235·f·(1 − 2·Yv)^(2.4477 − 0.996·f)` (`Yv = Y^(1/2.4)`), added
//!   to every channel in display light; above mid grey it falls by
//!   `0.2395·max(0, 2f − 1)·(2·Yv − 1)^1.507`, as a scale. Amounts up to 50 keep white; the
//!   fall above 50 rests on the single measurement at 100. Above white the fall stays at its
//!   white-point value, so the excess signal passes through.
//!
//! Exposure, Contrast, Highlights and Shadows keep hues, as the reference does (a fully saturated
//! colour keeps its value under Shadows): the curve moves the largest and the smallest channel and
//! the middle one keeps its place between them in display light. Whites and Blacks work on each
//! channel. Within the tone stage the order is Exposure, Contrast, Highlights, Shadows, Whites,
//! Blacks, Faded Film (the panel's order; one control at a time can't show the reference's).
//!
//! Residuals against the measured ramp (output level, 0…255; max / mean over 256 levels), and the
//! largest patch error:
//!
//! | control | amounts | ramp max / mean | patches max |
//! |---|---|---|---|
//! | Exposure | −3 … −0.5 | 0.5 / 0.25 | 0.5 |
//! | Exposure | +0.5 … +3 | 0.6 / 0.25 | 0.5 |
//! | Contrast | ±25, ±50, ±100 | 0.8 / 0.28 | 0.6 |
//! | Highlights | ±25, ±50 / ±100 | 1.4 / 2.9, mean ≤ 1.3 | 2.7 |
//! | Shadows | ±25, ±50 / ±100 | 1.5 / 2.8, mean ≤ 1.1 | 1.2 |
//! | Whites | ±25, ±50, ±100 | 0.5 / 0.25 | 0.5 |
//! | Blacks | ±25, ±50, ±100 | 0.8 / 0.25 | 0.5 |
//! | Faded Film | 25 / 50 / 100 | 1.1 / 2.0 / 4.1, mean ≤ 1.1 | 2.2 / 10 / 30 |
//!
//! Faded Film's patch error is one colour, (0, 128, 255): the reference lifts its low channels a
//! little where the luminance model above lifts nothing.
//!
//! `fx.wgsl` (`lumetri_tone`) mirrors [`Tone::apply`] for the GPU; [`Tone::params`] is the order
//! it reads them in.

/// Display light of a signal value: `L = v^GAMMA`.
const GAMMA: f32 = 2.4;
/// `ln` of Contrast's exponent at +100.
const CONTRAST_LN: f32 = 0.4155;
/// Highlights' bump on `L`, by amount `a`: `amp = k0·a + k1·a³`, `p = k2 + k3·a`, `q = k4 + k5·a`.
const HIGHLIGHTS: [f32; 6] = [1.6497, -0.1485, 1.4513, -0.1734, 1.2757, 0.2018];
/// Shadows' bump on `v`, by amount (as [`HIGHLIGHTS`]).
const SHADOWS: [f32; 6] = [1.7309, -0.1389, 1.2007, -0.1722, 2.5851, 0.2921];
/// Blacks' display-light offset at ±100.
const BLACKS: f32 = 0.0197;
/// Faded Film by amount `f`: lift `k0·f` with exponent `k1 + k2·f`; fall `k3·max(0, 2f − 1)`
/// with exponent `k4`.
const FADED: [f32; 5] = [0.235, 2.4477, -0.996, 0.2395, 1.507];
/// Rec. 709 luminance weights.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// `x^y` for the positive exponents used here; 0 (not NaN) at and below 0.
#[inline]
fn pw(x: f32, y: f32) -> f32 {
    if x <= 0.0 { 0.0 } else { x.powf(y) }
}

#[inline]
fn light(v: f32) -> f32 {
    pw(v, GAMMA)
}

#[inline]
fn signal(l: f32) -> f32 {
    pw(l, 1.0 / GAMMA)
}

/// [`light`] continued beyond the signal range: above 1 the same power, below 0 the value itself,
/// so superwhites and negative channels (#6495) keep their order and are not clipped by the stage.
#[inline]
fn light_x(v: f32) -> f32 {
    if v < 0.0 { v } else { light(v) }
}

/// The inverse of [`light_x`].
#[inline]
fn signal_x(l: f32) -> f32 {
    if l < 0.0 { l } else { signal(l) }
}

/// `x + amp·x^p·(1 − x)^q` on 0…1.
#[inline]
fn bump(x: f32, k: [f32; 3]) -> f32 {
    x + k[0] * pw(x, k[1]) * pw(1.0 - x, k[2])
}

fn bump_params(k: [f32; 6], a: f32) -> [f32; 3] {
    let a = a.clamp(-1.0, 1.0);
    [k[0] * a + k[1] * a * a * a, k[2] + k[3] * a, k[4] + k[5] * a]
}

/// One instance's tone controls split between the two stages: Exposure in stops, then Contrast,
/// Highlights, Shadows, Whites, Blacks and Faded Film divided by 100. With `reference` (the
/// instance carries `REFERENCE_TONE` and grades SDR) they go to a [`Tone`] (None when every control
/// is at its default) and the older stage gets neutral values; without it there is no `Tone` and
/// the older stage gets `[2^Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Faded Film]`.
pub fn split(reference: bool, exposure: f32, amounts: [f32; 6]) -> (Option<Tone>, [f32; 7]) {
    let [c, h, s, w, b, f] = amounts;
    if reference {
        let tone = Tone::new(exposure, c, h, s, w, b, f);
        return ((!tone.is_identity()).then_some(tone), [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }
    (None, [2f32.powf(exposure), c, h, s, w, b, f])
}

/// The tone stage of one Color Grading instance, its curves' parameters worked out from the
/// sliders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    /// `2^Exposure`: a display-light gain below 1, the roll-off's exponent above.
    pub exposure: f32,
    /// Contrast's exponent (1 = none).
    pub contrast: f32,
    /// Highlights' bump on `L` (`amp`, `p`, `q`).
    pub highlights: [f32; 3],
    /// Shadows' bump on `v`.
    pub shadows: [f32; 3],
    /// Whites' gain on the signal (`2^(w / 2.4)`, the display-light gain `2^w`).
    pub whites: f32,
    /// Blacks' display-light offset, negative to crush.
    pub blacks: f32,
    /// Faded Film: lift, its exponent, fall, its exponent.
    pub faded: [f32; 4],
}

impl Tone {
    /// From Exposure in stops and the other sliders divided by 100 (Contrast … Blacks −1…1, Faded
    /// Film 0…1). Values beyond the sliders' ranges are held at their ends; non-finite values
    /// stay non-finite, so [`Tone::params`] shows them.
    pub fn new(exposure: f32, contrast: f32, highlights: f32, shadows: f32, whites: f32, blacks: f32, faded: f32) -> Self {
        let f = faded.clamp(0.0, 1.0);
        Tone {
            exposure: exposure.clamp(-5.0, 5.0).exp2(),
            contrast: (CONTRAST_LN * contrast.clamp(-1.0, 1.0)).exp(),
            highlights: bump_params(HIGHLIGHTS, highlights),
            shadows: bump_params(SHADOWS, shadows),
            whites: (whites.clamp(-1.0, 1.0) / GAMMA).exp2(),
            blacks: BLACKS * blacks.clamp(-1.0, 1.0),
            faded: [FADED[0] * f, FADED[1] + FADED[2] * f, FADED[3] * (2.0 * f - 1.0).max(0.0), FADED[4]],
        }
    }

    /// Every control at its default: the stage changes nothing.
    pub fn is_identity(&self) -> bool {
        self.exposure == 1.0
            && self.contrast == 1.0
            && self.highlights[0] == 0.0
            && self.shadows[0] == 0.0
            && self.whites == 1.0
            && self.blacks == 0.0
            && self.faded[0] == 0.0
            && self.faded[2] == 0.0
    }

    /// The parameters in the order `fx.wgsl` reads them.
    pub fn params(&self) -> [f32; 14] {
        let (h, s, f) = (self.highlights, self.shadows, self.faded);
        [self.exposure, self.contrast, h[0], h[1], h[2], s[0], s[1], s[2], self.whites, self.blacks, f[0], f[1], f[2], f[3]]
    }

    /// Exposure, Contrast, Highlights and Shadows on one signal value. The curves work on 0…1; what
    /// lies outside it (a superwhite, a negative channel) passes through on top of the curve's
    /// value, so no detail beyond the range is thrown away. Exposure below 0 is a gain and so also
    /// darkens the part above 1; the roll-off above 0 leaves it as it is.
    pub fn curve(&self, v: f32) -> f32 {
        let (v, excess) = if self.exposure > 1.0 {
            let c = v.clamp(0.0, 1.0);
            (signal(1.0 - pw(1.0 - light(c), self.exposure)), v - c)
        } else if v > 0.0 {
            let g = signal(light(v) * self.exposure);
            let c = g.clamp(0.0, 1.0);
            (c, g - c)
        } else {
            (0.0, v)
        };
        let k = self.contrast;
        let v = if v < 0.5 { 0.5 * pw(2.0 * v, k) } else { 1.0 - 0.5 * pw(2.0 * (1.0 - v), k) };
        let v = signal(bump(light(v), self.highlights).clamp(0.0, 1.0));
        bump(v, self.shadows).clamp(0.0, 1.0) + excess
    }

    /// The whole stage on an SDR grading signal. Values beyond 0…1 are not clipped here (see
    /// [`Tone::curve`]); Whites above 0 clip at white, as the reference's do.
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        // hue-keeping curve: the extremes move along it, the middle keeps its place between them
        let (lo, hi) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
        let (llo, lhi) = (light_x(lo), light_x(hi));
        let span = lhi - llo;
        let v = if span > 1e-9 {
            let (nlo, nhi) = (light_x(self.curve(lo)), light_x(self.curve(hi)));
            c.map(|q| signal_x(nlo + (light_x(q) - llo) / span * (nhi - nlo)))
        } else {
            c.map(|q| self.curve(q))
        };
        // whites and blacks: each channel
        let b = self.blacks;
        let l = v.map(|q| {
            // Only a positive Whites adjustment clips the excess signal above white.
            let excess = if self.whites > 1.0 { 0.0 } else { (q - 1.0).max(0.0) };
            let l = light_x((q.min(1.0) * self.whites).min(1.0));
            // crushing stops at black; a negative channel passes through
            let graded = if b >= 0.0 {
                l + b * (1.0 - l)
            } else if l < 0.0 {
                l
            } else {
                ((l + b) / (1.0 + b)).max(0.0)
            };
            if excess > 0.0 { light(signal(graded) + excess) } else { graded }
        });
        // faded film: on luminance, a lift added in display light, a fall as a scale
        let [lift, lift_p, fall, fall_p] = self.faded;
        if lift <= 0.0 && fall <= 0.0 {
            return l.map(signal_x);
        }
        let y = LUMA[0] * l[0] + LUMA[1] * l[1] + LUMA[2] * l[2];
        let yv = signal(y);
        let up = if yv < 0.5 { lift * pw(1.0 - 2.0 * yv, lift_p) } else { 0.0 };
        // Limit the fitted fall to its signal range. Keep the full luminance in the scale below.
        let down = if yv > 0.5 { fall * pw(2.0 * yv.min(1.0) - 1.0, fall_p) } else { 0.0 };
        // `k·y` is `light(yv − down)`; subtracting the same expression where nothing is lifted
        // or lowered gives exactly 0, where `light(signal(y)) − y` leaves pow's rounding noise
        // (about 1e-4 of `y` on a GPU) in a channel that should stay at 0
        let (k, base) = if yv > 1e-6 { (light((yv - down) / yv), light(yv - down)) } else { (1.0, y.max(0.0)) };
        let add = light(yv + up - down) - base;
        l.map(|q| {
            let o = q * k + add;
            signal_x(if q >= 0.0 { o.max(0.0) } else { o })
        })
    }
}

#[cfg(test)]
mod tests {
    use filmcraft_color::{hsl_to_rgb, linear_to_srgb, srgb_to_linear};
    use filmcraft_project::effect::REFERENCE_TONE;
    use filmcraft_project::{EffectInstance, ParamValue, find_effect};
    use filmcraft_time::Tick;

    use crate::Image;
    use crate::effects::{FxCtx, apply};

    fn cx() -> FxCtx<'static> {
        FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        }
    }

    /// A Color Grading with one control set; `older` takes the flag away, as on an instance saved
    /// before #6495.
    fn grade(id: &str, value: f64, older: bool) -> EffectInstance {
        let mut e = find_effect("lumetri").unwrap().instance();
        e.params.get_mut(id).unwrap().value = ParamValue::Float(value);
        if older {
            e.params.remove(REFERENCE_TONE);
        }
        e
    }

    /// The graded signal (0…1, sRGB-encoded) of each encoded colour.
    fn graded(e: &EffectInstance, colours: &[[f32; 3]]) -> Vec<[f32; 3]> {
        let mut img = Image::new(colours.len(), 1);
        for (i, c) in colours.iter().enumerate() {
            img.px[i * 4..i * 4 + 4].copy_from_slice(&[srgb_to_linear(c[0]), srgb_to_linear(c[1]), srgb_to_linear(c[2]), 1.0]);
        }
        apply(&mut img, e, &cx());
        img.px.chunks(4).map(|p| [p[0], p[1], p[2]].map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))).collect()
    }

    fn grey(v: f32) -> [f32; 3] {
        [v; 3]
    }

    /// #6495: Contrast −50, Shadows +50 and Highlights −50 keep black black and white white, as the
    /// reference's do (Blacks and Whites are what move the ends); the controls still change mid grey.
    #[test]
    fn new_grades_keep_black_and_white_under_contrast_shadows_and_highlights() {
        let level = 0.5 / 255.0;
        for (id, value) in [("contrast", -50.0), ("shadows", 50.0), ("highlights", -50.0)] {
            let out = graded(&grade(id, value, false), &[grey(0.0), grey(1.0), grey(0.4)]);
            assert!(out[0][0] < level, "{id} {value}: black became {:?}", out[0]);
            assert!(out[1][0] > 1.0 - level, "{id} {value}: white became {:?}", out[1]);
            assert!((out[2][0] - 0.4).abs() > 2.0 / 255.0, "{id} {value}: mid grey unchanged {:?}", out[2]);
        }
    }

    /// #6495: Exposure +1 rolls the highlights off towards white instead of clipping them: light
    /// grey stays below white and brighter greys stay brighter. A grade saved before keeps the
    /// older curve, which clips there.
    #[test]
    fn exposure_rolls_highlights_off_on_new_grades() {
        let greys = [grey(192.0 / 255.0), grey(224.0 / 255.0), grey(240.0 / 255.0)];
        let new = graded(&grade("exposure", 1.0, false), &greys);
        assert!(new[0][0] > 200.0 / 255.0 && new[0][0] < 250.0 / 255.0, "192 became {}", new[0][0] * 255.0);
        assert!(new[0][0] < new[1][0] && new[1][0] < new[2][0], "the roll-off keeps the order: {new:?}");
        let older = graded(&grade("exposure", 1.0, true), &greys);
        assert!(older[0][0] > 254.5 / 255.0, "the older curve clips 192: {}", older[0][0] * 255.0);
    }

    /// #6495: Shadows act on brightness without moving hues: a fully saturated colour at full value
    /// (one channel at 1, one at 0) comes out as it went in, at every hue.
    #[test]
    fn shadows_leave_saturated_full_value_colours_alone() {
        let colours: Vec<[f32; 3]> = (0..12).map(|i| hsl_to_rgb(i as f32 / 12.0, 1.0, 0.5)).collect();
        for value in [-50.0, 50.0] {
            let out = graded(&grade("shadows", value, false), &colours);
            for (c, o) in colours.iter().zip(&out) {
                assert!(c.iter().zip(o).all(|(a, b)| (a - b).abs() < 1.5 / 255.0), "Shadows {value}: {c:?} became {o:?}");
            }
        }
    }

    /// #6495: a grade saved before the change (no flag) renders with the curves it was made with:
    /// Contrast −50 still lifts black there, where a new grade keeps it.
    #[test]
    fn grades_saved_before_keep_their_curves() {
        let older = graded(&grade("contrast", -50.0, true), &[grey(0.0)]);
        let new = graded(&grade("contrast", -50.0, false), &[grey(0.0)]);
        assert!(older[0][0] > 50.0 / 255.0 && new[0][0] < 0.5 / 255.0, "older {older:?}, new {new:?}");
    }

    #[test]
    fn faded_film_does_not_add_negative_luminance_to_the_black_lift() {
        let tone = super::Tone::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5);
        let black = tone.apply(grey(0.0));
        let undershoot = tone.apply([-0.02, 0.0, 0.0]);
        assert!((undershoot[1] - black[1]).abs() < 1e-5);
        assert!(undershoot[0] < black[0]);
    }

    #[test]
    fn whites_and_blacks_keep_excess_except_when_raising_whites() {
        for (whites, blacks) in [(-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (-1.0, 1.0)] {
            let tone = super::Tone::new(0.0, 0.0, 0.0, 0.0, whites, blacks, 0.0);
            let white = tone.apply(grey(1.0))[0];
            assert!((tone.apply(grey(1.2))[0] - white - 0.2).abs() < 1e-5);
        }
        let clip = super::Tone::new(0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        assert_eq!(clip.apply(grey(1.2)), grey(1.0));
    }

    #[test]
    fn faded_film_keeps_the_excess_signal_above_white() {
        let tone = super::Tone::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
        let white = tone.apply(grey(1.0))[0];
        assert!(white < 1.0, "Faded Film must still lower white");
        for value in [1.2, 2.0, 4.0] {
            let out = tone.apply(grey(value))[0];
            assert!((out - white - (value - 1.0)).abs() < 1e-5, "white became {white}, {value} became {out}");
        }
    }

    /// #6495: the stage doesn't throw away what lies outside 0…1. With Exposure −1 two superwhites
    /// stay distinct and in order (they were both clipped to white and darkened before), and a
    /// negative channel comes out as it went in when only Highlights is set.
    #[test]
    fn values_outside_the_signal_range_are_kept() {
        use super::Tone;
        let dim = Tone::new(-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        let (a, b) = (dim.apply([1.2; 3])[0], dim.apply([1.6; 3])[0]);
        assert!(a < b && b - a > 0.1, "1.2 became {a}, 1.6 became {b}");
        assert!(b > 1.0, "the detail above white survives Exposure −1: {b}");
        let hl = Tone::new(0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0);
        for neg in [-0.05_f32, -0.3] {
            let out = hl.apply([neg, 0.4, 0.8]);
            assert!((out[0] - neg).abs() < 1e-5, "negative {neg} became {}", out[0]);
            assert!(out[1] > 0.0 && out[2] > out[1], "the other channels still grade: {out:?}");
        }
        let hi = hl.apply([1.3, 0.5, 0.2]);
        assert!(hi[0] > 1.0 && hi[0] > hi[1], "{hi:?}");
    }
}
