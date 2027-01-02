//! Color Grading ▸ Basic Correction ▸ **Auto**: a one-click starting grade for a shot, solved in
//! the effect's own Basic Correction sliders so the result is an ordinary, editable grade.
//!
//! The method is deliberately simple and documented, no ML:
//!
//! 1. The frame (as Color Grading receives it, after the Input LUT) is downsampled to ≤ 192 px wide.
//! 2. **White balance** (optional): a colour cast shifts everything alike, a coloured scene does not. The cast is the
//!    median colour of the unclipped highlights (the two stops below the brightest 1 %). It counts only when they are
//!    a tenth of the picture, agree with each other and with the midtones within ¼ stop, and red and blue are at most
//!    1½ stops apart; so a sunset, a blue sky or neon keeps its colours. Temperature goes up to ±80, Tint only to ±40,
//!    and a slight green shift stays: light sources differ in blue and yellow, green is mostly foliage or the look.
//! 3. **Exposure** only lifts, by at most 1.5 stops: half of the way to 18 % grey for the log-average luminance, or half
//!    of the way to white for the highlights if that is farther: snow and white walls belong near white, not at mid
//!    grey. At most a stop of that second way counts, so a grey wall does not turn white. The lift stops where the
//!    brightest channel of the unclipped picture reaches 98 % at its 99th percentile, so a lamp may clip, but not a
//!    sky or a face. Darkening would bring no clipped detail back.
//! 4. **Whites / Blacks** stretch the tonal range: the 0.5 % and 99.5 % luminance percentiles of the exposed frame (in
//!    the grading signal) go to 2 % and 98 %, each slider within ±50. They only *expand* a flat picture. Whites stops
//!    at the same highlight limit as the exposure, and Blacks does not make the median darker than it was. In HDR
//!    working spaces Whites is left alone and the exposure has no highlight limit (highlights above HDR White are
//!    speculars, not a range to fill).
//!
//! Contrast, Highlights and Shadows are reset to 0, as Auto is a fresh start; Saturation, the
//! other sections and the Input LUT are kept.

use filmcraft_color::{GradeSpace, WorkingSpace};
use filmcraft_project::{EffectInstance, Project};
use filmcraft_time::Tick;

use crate::Image;
use crate::color_match::shrink;

/// The solved Basic Correction values, in Color Grading's slider units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AutoTone {
    pub temperature: f32,
    pub tint: f32,
    /// Stops.
    pub exposure: f32,
    pub whites: f32,
    pub blacks: f32,
}

/// The largest Temperature Auto applies (slider units).
pub const MAX_TEMPERATURE: f32 = 80.0;
/// The largest Tint Auto applies (slider units): light sources differ along blue and yellow, hardly in green.
pub const MAX_TINT: f32 = 40.0;
/// How much of the way to 18 % grey Auto moves the exposure.
pub const EXPOSURE_STRENGTH: f32 = 0.5;
/// The largest exposure change Auto applies (stops).
pub const MAX_EXPOSURE: f32 = 1.5;
/// Highlights farther below white than this are probably not meant to be white, and count only this much (stops).
const WHITE_REACH: f32 = 1.0;
/// The largest Whites / Blacks Auto applies (slider units).
pub const MAX_RANGE: f32 = 50.0;
/// A channel at or above this (linear, SDR) is clipped: its colour and its level say nothing.
const CLIPPED: f32 = 0.95;
/// Where the bright end of the range goes, in the grading signal.
const RANGE_TOP: f32 = 0.98;
/// How far the colours of a cast may differ, within the highlights and from them to the midtones (stops).
const CAST_SPREAD: f32 = 0.25;
/// A larger shift between red and blue is coloured light, not a cast (stops).
const MAX_CAST: f32 = 1.5;
/// A green shift up to this is foliage or the look of the picture, not a cast (stops). Hardly anything is magenta all over.
const GREEN_TOLERANCE: f32 = 0.15;

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn luma(c: [f32; 3]) -> f32 {
    LUMA[0] * c[0] + LUMA[1] * c[1] + LUMA[2] * c[2]
}

fn percentile(sorted: &[f32], q: f32) -> f32 {
    let i = ((sorted.len() - 1) as f32 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn peak(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2])
}

/// The colour cast of the picture, red / green and blue / green in stops. A cast shifts everything alike, so it is read
/// from the highlights (the two stops below the brightest unclipped 1 %), and only when these agree with each other and
/// with the midtones (the next two stops). In a coloured scene (a sunset, a blue sky, a face in a park) they do not.
fn cast(px: &[[f32; 3]], hdr: bool) -> Option<[f32; 2]> {
    let clear: Vec<([f32; 3], f32)> = px.iter().filter(|c| hdr || peak(**c) < CLIPPED).map(|c| (*c, luma(*c))).collect();
    let mut ls: Vec<f32> = clear.iter().map(|c| c.1).collect();
    if ls.is_empty() {
        return None;
    }
    ls.sort_by(f32::total_cmp);
    let top = percentile(&ls, 0.99);
    // median and quartile spread of red / green and blue / green from `from` to `to`, for a tenth of the picture or more
    let shift = |from: f32, to: f32| {
        let part: Vec<[f32; 3]> = clear.iter().filter(|(c, l)| *l >= from.max(0.02) && *l < to && c.iter().all(|v| *v > 1e-4)).map(|c| c.0).collect();
        (part.len() >= 16 && part.len() * 10 >= px.len()).then(|| {
            [0, 2].map(|i| {
                let mut v: Vec<f32> = part.iter().map(|c| (c[i] / c[1]).log2()).collect();
                v.sort_by(f32::total_cmp);
                (percentile(&v, 0.5), percentile(&v, 0.75) - percentile(&v, 0.25))
            })
        })
    };
    let high = shift(top / 4.0, f32::INFINITY)?;
    let even = high.iter().all(|(_, spread)| *spread <= CAST_SPREAD);
    let alike = shift(top / 16.0, top / 4.0).is_none_or(|mid| (0..2).all(|i| (high[i].0 - mid[i].0).abs() <= CAST_SPREAD));
    let [(r, _), (b, _)] = high;
    (even && alike && (r - b).abs() <= MAX_CAST).then_some([r, b])
}

/// The effect's white-balance gains for Temperature and Tint (slider / 100).
fn balance(temperature: f32, tint: f32) -> [f32; 3] {
    [1.0 + 0.35 * temperature, 1.0 - 0.3 * tint, 1.0 - 0.35 * temperature]
}

/// Solve Auto for `img` (the clip's picture before its Color Grading, working linear light). `base`
/// is the clip's Color Grading instance: its Input LUT and its HDR White at `t`, the effect-local
/// time of `img`, are part of the picture the sliders work on, and so are its Temperature and Tint
/// without `white_balance`. `None` when there is too little picture to judge.
pub fn solve(img: &Image, base: &EffectInstance, t: Tick, working: WorkingSpace, project: Option<&Project>, white_balance: bool) -> Option<AutoTone> {
    let img = shrink(img, 192);
    let gs = GradeSpace::new(working, base.f64_at("hdr_white", t) as f32);
    let hdr = gs.is_hdr();
    let lut = crate::luts::resolve(project, crate::effects::text(base, "input_lut"));
    let px: Vec<[f32; 3]> = img
        .px
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] > 1e-3)
        .map(|p| {
            let c = [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
            match &lut {
                Some(l) => gs.decode(crate::effects::within_unit(gs.encode(c), hdr, |v| l.apply(v))),
                None => c,
            }
        })
        .collect();
    // too little picture to judge: no correction at all, rather than a "correction" of zeros
    if px.len() < 16 {
        return None;
    }
    let mut out = AutoTone::default();

    // 1. white balance: a cast shifts the highlights and the midtones alike
    let mut gains = [1.0f32; 3];
    if !white_balance {
        // the clip keeps its own Temperature and Tint, and the exposure and range are solved on top of them
        let own = |k: &str| base.f64_at(k, t) as f32 / 100.0;
        gains = balance(own("temperature"), own("tint"));
    } else if let Some([r, b]) = cast(&px, hdr) {
        let (r, b) = (r.exp2(), b.exp2());
        // solved for the gains of `balance`
        let t = ((b - r) / (0.35 * (r + b))).clamp(-MAX_TEMPERATURE / 100.0, MAX_TEMPERATURE / 100.0);
        // what is left between green and the other two
        let m = (0.5 * (r * (1.0 + 0.35 * t) + b * (1.0 - 0.35 * t))).log2();
        let m = if m < 0.0 { (m + GREEN_TOLERANCE).min(0.0) } else { m }.exp2();
        let ti = ((1.0 - m) / 0.3).clamp(-MAX_TINT / 100.0, MAX_TINT / 100.0);
        out.temperature = t * 100.0;
        out.tint = ti * 100.0;
        gains = balance(t, ti);
    }
    let px: Vec<[f32; 3]> = px.iter().map(|c| [c[0] * gains[0], c[1] * gains[1], c[2] * gains[2]]).collect();

    // 2. exposure: half of the way to 18 % grey, or to white highlights if that is farther, never past white
    let (mut lsum, mut ln) = (0f64, 0usize);
    for c in &px {
        let l = luma(*c);
        if l > 1e-4 {
            lsum += (l as f64).ln();
            ln += 1;
        }
    }
    if ln == 0 {
        return Some(out);
    }
    let to_grey = (0.18 / (lsum / ln as f64).exp() as f32).log2();
    let mut tops: Vec<f32> = px.iter().map(|c| peak(*c)).filter(|v| *v < CLIPPED).collect();
    tops.sort_by(f32::total_cmp);
    let top = if hdr || tops.len() < 16 { None } else { Some(percentile(&tops, 0.99)).filter(|v| *v > 1e-4) };
    out.exposure = match top {
        Some(top) => {
            let room = (gs.decode([RANGE_TOP; 3])[0] / top).log2().max(0.0);
            (EXPOSURE_STRENGTH * to_grey.max(room.min(WHITE_REACH))).min(room)
        }
        None => EXPOSURE_STRENGTH * to_grey,
    }
    .clamp(0.0, MAX_EXPOSURE);
    let k = out.exposure.exp2();

    // 3. whites / blacks: stretch the 0.5 % … 99.5 % range of the grading signal to 2 % … 98 %
    let signal = |k: f32| {
        let mut ls: Vec<f32> = px.iter().map(|c| luma(gs.encode(c.map(|v| v * k)))).collect();
        ls.sort_by(f32::total_cmp);
        ls
    };
    let ls = signal(k);
    let (lo, hi) = (percentile(&ls, 0.005), percentile(&ls, 0.995).min(1.0));
    if hi - lo > 0.02 {
        let r = (hi - lo) / (RANGE_TOP - 0.02);
        // the effect maps v → (v − b0) / (w0 − b0) with b0 = −blacks·0.15, w0 = 1 − whites·0.15
        let span = 0.15 * MAX_RANGE / 100.0;
        let white = |b0: f32| {
            let top = top.map_or(1.0, |top| b0 + (gs.encode([top * k; 3])[0] - b0) / RANGE_TOP);
            if hdr { 1.0 } else { (b0 + r).max(top).clamp(1.0 - span, 1.0) }
        };
        let mut b0 = (lo - 0.02 * r).clamp(0.0, span);
        // the picture's middle stays at least as bright as it was
        let (was, is) = (percentile(&signal(1.0), 0.5), percentile(&ls, 0.5));
        if was < 1.0 {
            b0 = b0.min(((is - was * white(b0)) / (1.0 - was)).max(0.0));
        }
        out.blacks = -b0 / 0.15 * 100.0;
        out.whites = (1.0 - white(b0)) / 0.15 * 100.0;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::{FxCtx, apply};
    use filmcraft_project::ParamValue;

    fn lumetri() -> EffectInstance {
        filmcraft_project::find_effect("lumetri").expect("lumetri").instance()
    }

    fn graded(img: &Image, a: &AutoTone) -> Image {
        let mut e = lumetri();
        for (k, v) in [("temperature", a.temperature), ("tint", a.tint), ("exposure", a.exposure), ("whites", a.whites), ("blacks", a.blacks)] {
            e.params.get_mut(k).expect(k).value = ParamValue::Float(v as f64);
        }
        let mut g = img.clone();
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: WorkingSpace::Rec709,
        };
        apply(&mut g, &e, &cx);
        g
    }

    /// A dim, flat, blue-cast horizontal ramp (working linear light).
    fn dull_blue_ramp() -> Image {
        let (w, h) = (128, 32);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                // sRGB 0.25 … 0.55, then darkened and tinted blue
                let v = filmcraft_color::srgb_to_linear(0.25 + 0.3 * x as f32 / (w - 1) as f32) * 0.5;
                let i = (y * w + x) * 4;
                img.px[i..i + 4].copy_from_slice(&[v * 0.9, v, v * 1.15, 1.0]);
            }
        }
        img
    }

    fn means(img: &Image) -> [f32; 3] {
        let mut s = [0f64; 3];
        for p in img.px.as_chunks::<4>().0 {
            for k in 0..3 {
                s[k] += p[k] as f64;
            }
        }
        s.map(|v| (v / (img.w * img.h) as f64) as f32)
    }

    fn log_avg(img: &Image) -> f32 {
        let mut s = 0f64;
        for p in img.px.as_chunks::<4>().0 {
            s += (luma([p[0], p[1], p[2]]).max(1e-4) as f64).ln();
        }
        (s / (img.w * img.h) as f64).exp() as f32
    }

    fn signal_range(img: &Image) -> (f32, f32) {
        let mut ls: Vec<f32> = img.px.as_chunks::<4>().0.iter().map(|p| filmcraft_color::linear_to_srgb(luma([p[0], p[1], p[2]]))).collect();
        ls.sort_by(f32::total_cmp);
        (percentile(&ls, 0.005), percentile(&ls, 0.995))
    }

    #[test]
    fn auto_neutralises_the_cast_lifts_the_exposure_and_stretches_the_range() {
        let img = dull_blue_ramp();
        let a = solve(&img, &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, true).unwrap();
        assert!(a.temperature > 5.0, "a blue cast is warmed: {a:?}");
        assert!(a.exposure > 0.3, "a dim shot is brightened: {a:?}");
        assert!(a.blacks < 0.0 && a.whites > 0.0, "a flat shot is stretched: {a:?}");
        let g = graded(&img, &a);
        let [r0, _, b0] = means(&img);
        let [r1, _, b1] = means(&g);
        assert!((b1 / r1 - 1.0).abs() < (b0 / r0 - 1.0).abs() * 0.5, "blue/red {} → {}", b0 / r0, b1 / r1);
        assert!((log_avg(&g) / 0.18).log2().abs() < (log_avg(&img) / 0.18).log2().abs(), "closer to 18 % grey");
        let (lo0, hi0) = signal_range(&img);
        let (lo1, hi1) = signal_range(&g);
        assert!(hi1 - lo1 > (hi0 - lo0) * 1.2, "range {lo0}..{hi0} → {lo1}..{hi1}");
    }

    #[test]
    fn white_balance_can_be_left_alone() {
        let a = solve(&dull_blue_ramp(), &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, false).unwrap();
        assert_eq!((a.temperature, a.tint), (0.0, 0.0));
        assert!(a.exposure > 0.3);
    }

    /// #2378 review: a balance the clip keeps changes how bright the graded picture is.
    #[test]
    fn a_kept_balance_counts_for_the_exposure() {
        let mut grey = Image::new(16, 16);
        grey.px.as_chunks_mut::<4>().0.fill([0.045, 0.045, 0.045, 1.0]);
        let mut e = lumetri();
        let exposure = |e: &EffectInstance| solve(&grey, e, Tick::ZERO, WorkingSpace::Rec709, None, false).unwrap().exposure;
        assert!((exposure(&e) - 1.0).abs() < 1e-3, "two stops below 18 % grey, at half strength");
        // Tint 100 takes 30 % of the green, so the grey is graded to a luminance 0.35 stops lower
        e.params.get_mut("tint").unwrap().value = ParamValue::Float(100.0);
        assert!((exposure(&e) - 1.174).abs() < 0.01, "{}", exposure(&e));
    }

    /// 100 x 10 pixels: column `x` has the colour `f(x)`, given as the signal and turned to linear light.
    fn columns(f: impl Fn(usize) -> [f32; 3]) -> Image {
        let mut img = Image::new(100, 10);
        for (i, p) in img.px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = f(i % 100).map(filmcraft_color::srgb_to_linear);
            *p = [c[0], c[1], c[2], 1.0];
        }
        img
    }

    fn auto(img: &Image) -> AutoTone {
        solve(img, &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, true).unwrap()
    }

    /// The signal of the brightest channel at the 99th percentile, and the median luminance signal.
    fn top_and_middle(img: &Image) -> (f32, f32) {
        let sorted = |f: fn([f32; 3]) -> f32| {
            let mut v: Vec<f32> = img.px.as_chunks::<4>().0.iter().map(|p| filmcraft_color::linear_to_srgb(f([p[0], p[1], p[2]]))).collect();
            v.sort_by(f32::total_cmp);
            v
        };
        (percentile(&sorted(peak), 0.99), percentile(&sorted(luma), 0.5))
    }

    /// Grey snow, brighter than mid grey: it goes towards white, not down to mid grey.
    #[test]
    fn a_bright_scene_goes_to_white_and_not_to_mid_grey() {
        let snow = columns(|x| [0.45 + 0.003 * x as f32; 3]);
        assert!(log_avg(&snow) > 0.18, "brighter than mid grey");
        let a = auto(&snow);
        assert!(a.exposure > 0.2, "{a:?}");
        let ((top0, mid0), (top1, mid1)) = (top_and_middle(&snow), top_and_middle(&graded(&snow, &a)));
        assert!(mid1 > mid0 + 0.05 && top1 > top0 + 0.1 && top1 <= 0.985, "{mid0}, {top0} → {mid1}, {top1}");
    }

    /// An even grey wall is not turned into a white one.
    #[test]
    fn a_picture_without_white_is_lifted_half_a_stop_at_most() {
        let a = auto(&columns(|x| [0.46 + 0.0001 * x as f32; 3]));
        assert!((0.3..=0.501).contains(&a.exposure), "{a:?}");
    }

    /// White on white with nothing left to gain stays as it is.
    #[test]
    fn a_finished_high_key_picture_is_not_darkened() {
        let a = auto(&columns(|x| [if x < 20 { 0.3 } else { 0.97 }; 3]));
        assert!((0.0..0.05).contains(&a.exposure) && a.whites < 5.0, "{a:?}");
    }

    /// A dark subject before a bright sky: the lift stops before the sky clips, and Blacks does not take it back.
    #[test]
    fn a_lift_neither_clips_the_highlights_nor_darkens_the_middle() {
        let img = columns(|x| if x < 70 { [0.12 + 0.003 * x as f32; 3] } else { [0.9, 0.92, 0.9] });
        let a = auto(&img);
        assert!(a.exposure > 0.05 && a.exposure < 0.3, "half way to mid grey would be about a stop: {a:?}");
        let ((_, mid0), (top1, mid1)) = (top_and_middle(&img), top_and_middle(&graded(&img, &a)));
        assert!(top1 <= 0.985 && mid1 >= mid0 - 0.005, "{mid0} → {mid1}, top {top1}");
    }

    /// Blue snow: no pixel is near grey, but all of them are shifted alike.
    #[test]
    fn a_cast_over_everything_is_corrected() {
        let img = columns(|x| {
            let v = 0.3 + 0.004 * x as f32;
            [v * 0.9, v * 0.98, v * 1.2]
        });
        let a = auto(&img);
        assert!(a.temperature > 40.0 && a.temperature <= MAX_TEMPERATURE && a.tint.abs() <= MAX_TINT, "{a:?}");
        let (before, g) = (means(&img), graded(&img, &a));
        let after = means(&g);
        assert!((after[2] / after[0]).log2() < (before[2] / before[0]).log2() * 0.4, "{before:?} → {after:?}");
        assert!(top_and_middle(&g).0 <= 0.985, "no channel is pushed into clipping");
    }

    /// Blue sky over a grey wall: the wall says there is no cast, the sky must not count as one.
    #[test]
    fn highlights_and_midtones_that_disagree_are_no_cast() {
        let a = auto(&columns(|x| if x < 40 { [0.75 + 0.001 * x as f32; 3] } else { [0.15, 0.3, 0.55] }));
        assert_eq!((a.temperature, a.tint), (0.0, 0.0), "{a:?}");
        // nor highlights of many colours
        let a = auto(&columns(|x| [[0.8, 0.7, 0.5], [0.5, 0.7, 0.8], [0.7, 0.8, 0.5], [0.8, 0.5, 0.7]][x % 4]));
        assert_eq!((a.temperature, a.tint), (0.0, 0.0), "{a:?}");
    }

    #[test]
    fn a_slight_green_shift_stays_and_a_magenta_one_goes() {
        let ramp = |green: f32| {
            auto(&columns(|x| {
                let v = 0.4 + 0.004 * x as f32;
                [v, v * green, v]
            }))
        };
        assert!(ramp(1.03).tint.abs() < 0.1, "{:?}", ramp(1.03));
        assert!(ramp(1.15).tint > 5.0, "a strong green cast is still reduced: {:?}", ramp(1.15));
        assert!(ramp(0.97).tint < -5.0, "{:?}", ramp(0.97));
    }

    /// A night sky is too dark to tell its colour.
    #[test]
    fn a_dark_picture_keeps_its_balance() {
        let a = auto(&columns(|x| if x < 3 { [0.7; 3] } else { [0.1, 0.14, 0.12] }));
        assert_eq!((a.temperature, a.tint), (0.0, 0.0), "{a:?}");
        assert!(a.exposure > 0.3, "{a:?}");
    }

    #[test]
    fn a_shift_too_large_for_a_cast_is_coloured_light() {
        let mut img = dull_blue_ramp();
        for p in img.px.as_chunks_mut::<4>().0 {
            p[0] *= 0.2;
        }
        assert_eq!((auto(&img).temperature, auto(&img).tint), (0.0, 0.0));
        // a strong cast below that limit is corrected as far as the slider limit allows
        for p in img.px.as_chunks_mut::<4>().0 {
            p[0] *= 2.4;
        }
        assert!((auto(&img).temperature - MAX_TEMPERATURE).abs() < 0.1, "{:?}", auto(&img));
    }

    /// In HDR the highlight limit does not apply, and a bright picture is not darkened either.
    #[test]
    fn hdr_lifts_without_the_highlight_limit_and_never_darkens() {
        let solve = |v: f32| solve(&columns(|x| [if x < 90 { v } else { 0.95 }; 3]), &lumetri(), Tick::ZERO, WorkingSpace::Rec2100Pq, None, true).unwrap();
        assert!(solve(0.2).exposure > 0.5, "{:?}", solve(0.2));
        assert_eq!((solve(0.9).exposure, solve(0.9).whites), (0.0, 0.0));
    }

    #[test]
    fn a_coloured_scene_keeps_its_balance() {
        // a saturated orange sunset gradient: nothing in it is meant to be grey
        let (w, h) = (128, 16);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = 0.05 + 0.6 * x as f32 / (w - 1) as f32;
                let i = (y * w + x) * 4;
                img.px[i..i + 4].copy_from_slice(&[v, v * 0.35, v * 0.08, 1.0]);
            }
        }
        let a = solve(&img, &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, true).unwrap();
        assert_eq!((a.temperature, a.tint), (0.0, 0.0), "{a:?}");
    }

    #[test]
    fn a_full_range_neutral_frame_is_not_compressed() {
        let (w, h) = (128, 8);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = filmcraft_color::srgb_to_linear(x as f32 / (w - 1) as f32);
                let i = (y * w + x) * 4;
                img.px[i..i + 4].copy_from_slice(&[v, v, v, 1.0]);
            }
        }
        let a = solve(&img, &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, true).unwrap();
        assert!(a.blacks <= 0.0 && a.whites >= 0.0, "never compresses: {a:?}");
        assert!(a.temperature.abs() < 1.0 && a.tint.abs() < 1.0, "a neutral frame keeps its balance: {a:?}");
    }

    /// #2378 review: too few pixels to judge give no correction, not a "correction" of zeros.
    #[test]
    fn too_little_picture_solves_nothing() {
        let img = Image::new(3, 3);
        assert!(solve(&img, &lumetri(), Tick::ZERO, WorkingSpace::Rec709, None, true).is_none());
    }
}
