//! Controls the grain effects (Add Grain, Match Grain, Remove Grain) share beyond their look
//! (`noise::GrainLook`): Application ▸ Channel Balance, the Sampling group (Source Frame, the
//! manual Noise Sample Points and Match Grain's per-point Intensity) and the Blend with
//! Original group (Amount, the colour-matching and mask-layer matte that says where the
//! original comes back).

use effectcraft_color::{luminance, rgb_to_hsl};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::util::{Plane, fit_buffer, fit_layer, gauss_plane, lerp4, smoothstep, unpremul};
use crate::{Buf, EffectCtx, ParamSpec, num, p, pct, popup, slider};

/// Application ▸ Channel Balance: per channel (red, green, blue) multipliers of the Shadows,
/// Midtones and Highlights grain weights, `[channel][tone]`.
pub(crate) const CHANNEL_BALANCE_IDS: [[&str; 3]; 3] = [
    ["application/channelBalance/redShadows", "application/channelBalance/redMidtones", "application/channelBalance/redHighlights"],
    ["application/channelBalance/greenShadows", "application/channelBalance/greenMidtones", "application/channelBalance/greenHighlights"],
    ["application/channelBalance/blueShadows", "application/channelBalance/blueMidtones", "application/channelBalance/blueHighlights"],
];
const CHANNEL_BALANCE_NAMES: [[&str; 3]; 3] = [
    ["Red Shadows", "Red Midtones", "Red Highlights"],
    ["Green Shadows", "Green Midtones", "Green Highlights"],
    ["Blue Shadows", "Blue Midtones", "Blue Highlights"],
];

pub(crate) fn channel_balance_params() -> Vec<ParamSpec> {
    CHANNEL_BALANCE_IDS
        .iter()
        .zip(CHANNEL_BALANCE_NAMES.iter())
        .flat_map(|(ids, names)| ids.iter().zip(names.iter()).map(|(id, name)| p(id, name, num(1.0), slider(0.0, 10.0, 0.0, 2.0, 2))))
        .collect()
}

/// The Channel Balance multipliers of an instance (1 for projects saved before they existed).
pub(crate) fn channel_balance(ctx: &EffectCtx) -> [[f32; 3]; 3] {
    CHANNEL_BALANCE_IDS.map(|ids| ids.map(|id| ctx.params.get(id).map(Value::as_f64).unwrap_or(1.0).max(0.0) as f32))
}

// Sampling

const POINT_IDS: [&str; 10] = [
    "sampling/noiseSamplePoints/point1",
    "sampling/noiseSamplePoints/point2",
    "sampling/noiseSamplePoints/point3",
    "sampling/noiseSamplePoints/point4",
    "sampling/noiseSamplePoints/point5",
    "sampling/noiseSamplePoints/point6",
    "sampling/noiseSamplePoints/point7",
    "sampling/noiseSamplePoints/point8",
    "sampling/noiseSamplePoints/point9",
    "sampling/noiseSamplePoints/point10",
];
const INTENSITY_IDS: [&str; 10] = [
    "sampling/intensity/intensity1",
    "sampling/intensity/intensity2",
    "sampling/intensity/intensity3",
    "sampling/intensity/intensity4",
    "sampling/intensity/intensity5",
    "sampling/intensity/intensity6",
    "sampling/intensity/intensity7",
    "sampling/intensity/intensity8",
    "sampling/intensity/intensity9",
    "sampling/intensity/intensity10",
];
const NUMBERS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"];

/// Sample Selection (`sampling/samplingProcess`) options: the flattest boxes found
/// automatically, or boxes centred on the Noise Sample Points.
pub(crate) const SAMPLE_SELECTION: [&str; 2] = ["Automatic", "Manual"];
const MANUAL: u32 = 1;

/// The Sampling group of Match Grain (`intensity`: with its per-point Intensity) and Remove
/// Grain, in Effect Controls order.
pub(crate) fn sampling_params(intensity: bool, max_sample_size: f64) -> Vec<ParamSpec> {
    let mut v = vec![
        // −1 (projects saved before Source Frame existed) samples the frame being rendered.
        p("sampling/sourceFrame", "Source Frame", num(0.0), slider(-1.0, 100000.0, 0.0, 300.0, 0)),
        p("sampling/numberOfSamples", "Number of Samples", num(80.0), slider(1.0, 500.0, 1.0, 200.0, 0)),
        p("sampling/sampleSize", "Sample Size", num(9.0), slider(3.0, max_sample_size, 3.0, 32.0, 0)),
        p("sampling/sampleBoxColor", "Sample Box Color", crate::col(1.0, 1.0, 0.0), ParamUi::Color),
        p("sampling/samplingProcess", "Sampling Process", Value::Enum(0), popup(&SAMPLE_SELECTION)),
    ];
    // Ten points spread over the layer (two rows of five).
    for (k, (id, name)) in POINT_IDS.iter().zip(NUMBERS.iter()).enumerate() {
        let (col, row) = ((k % 5) as f64, (k / 5) as f64);
        v.push(p(id, name, Value::Vec2([0.15 + col * 0.175, 0.3 + row * 0.4]), ParamUi::Point));
    }
    if intensity {
        for (id, name) in INTENSITY_IDS.iter().zip(NUMBERS.iter()) {
            v.push(p(id, name, num(1.0), slider(0.0, 10.0, 0.0, 2.0, 2)));
        }
    }
    v
}

/// Sample box size in buffer pixels.
fn sample_size(ctx: &EffectCtx, scale: f64) -> usize {
    let s = ctx.params.get("sampling/sampleSize").map(Value::as_f64).unwrap_or(9.0) * scale;
    if s.is_finite() { s.round().clamp(3.0, 4096.0) as usize } else { 9 }
}

fn number_of_samples(ctx: &EffectCtx) -> usize {
    let n = ctx.params.get("sampling/numberOfSamples").map(Value::as_f64).unwrap_or(80.0);
    if n.is_finite() { n.clamp(1.0, 500.0) as usize } else { 80 }
}

fn manual(ctx: &EffectCtx) -> bool {
    ctx.params.get("sampling/samplingProcess").map(Value::as_enum) == Some(MANUAL)
}

/// The sample boxes (x, y, size in buffer px) of the effect's Sampling settings in `img`, a
/// buffer at `scale` and `offset`: see [`sampling`].
pub(crate) fn sampling_boxes(ctx: &EffectCtx, img: &Image, scale: f64, offset: [f64; 2]) -> Vec<(usize, usize, usize)> {
    sampling(ctx, img, scale, offset).into_iter().map(|(b, _)| b).collect()
}

/// Whether box `(x, y, s)` and the `SAMPLE_REACH` px around it are opaque in `img` (the rule
/// automatic sampling applies: a transparent pixel there is black once unpremultiplied, and
/// the grain statistics' high-pass would measure that edge as grain).
fn opaque_surround(img: &Image, (x, y, s): (usize, usize, usize)) -> bool {
    let reach = crate::noise::SAMPLE_REACH;
    let (w, h) = (img.width as usize, img.height as usize);
    let (x1, y1) = (x.saturating_add(s).saturating_add(reach).min(w), y.saturating_add(s).saturating_add(reach).min(h));
    (y.saturating_sub(reach)..y1).all(|yy| (x.saturating_sub(reach)..x1).all(|xx| img.data.get(yy * w + xx).is_some_and(|p| p[3] > 0.5)))
}

/// The sample boxes with the index of the Noise Sample Point each came from: the flattest boxes
/// (Automatic; indexed in order), or boxes centred on the first Number of Samples (at most 10)
/// Noise Sample Points, kept inside the image, without those whose surround reaches transparent
/// pixels (Manual).
pub(crate) fn sampling(ctx: &EffectCtx, img: &Image, scale: f64, offset: [f64; 2]) -> Vec<((usize, usize, usize), usize)> {
    let s = sample_size(ctx, scale);
    if !manual(ctx) {
        return crate::noise::sample_boxes(img, number_of_samples(ctx), s).into_iter().enumerate().map(|(i, b)| (b, i)).collect();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let s = s.min(w).min(h);
    if s < 3 {
        return vec![];
    }
    POINT_IDS
        .iter()
        .take(number_of_samples(ctx).min(POINT_IDS.len()))
        .enumerate()
        .map(|(i, id)| {
            let pt = ctx.params.get(id).map(Value::as_vec2).unwrap_or([0.0, 0.0]);
            let c = [pt[0] * scale + offset[0], pt[1] * scale + offset[1]];
            let corner = |v: f64, n: usize| {
                let v = v - s as f64 * 0.5;
                if v.is_finite() { v.round().clamp(0.0, n.saturating_sub(s) as f64) as usize } else { 0 }
            };
            ((corner(c[0], w), corner(c[1], h), s), i)
        })
        .filter(|(b, _)| opaque_surround(img, *b))
        .collect()
}

/// Match Grain's per-point Intensity weights of manual sample boxes from Noise Sample Points
/// `points` (`None` in Automatic sampling or without the controls).
pub(crate) fn sample_intensities(ctx: &EffectCtx, points: &[usize]) -> Option<Vec<f32>> {
    if !manual(ctx) || ctx.params.get(INTENSITY_IDS[0]).is_none() {
        return None;
    }
    Some(points.iter().map(|&i| INTENSITY_IDS.get(i).and_then(|id| ctx.params.get(id)).map(Value::as_f64).unwrap_or(1.0).max(0.0) as f32).collect())
}

/// The layer uses a fixed Source Frame (not −1, "the frame being rendered").
pub(crate) fn fixed_source_frame(ctx: &EffectCtx) -> bool {
    ctx.params.get("sampling/sourceFrame").is_some_and(|v| v.as_f64() >= 0.0)
}

/// The layer time of Sampling ▸ Source Frame (frames at the comp rate from the layer's start),
/// or `None` when it is the frame being rendered (or −1, "the current frame").
pub(crate) fn source_frame_time(ctx: &EffectCtx) -> Option<f64> {
    let f = ctx.params.get("sampling/sourceFrame")?.as_f64();
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    let fps = ctx.fps();
    let t = f.round() / fps;
    ((t - ctx.time).abs() >= 0.5 / fps).then_some(t)
}

/// The effect's own input at the Source Frame, in `b`'s pixel grid (`None` when that is the
/// current frame or the host can't render it: then the current input is sampled).
pub(crate) fn own_sample_frame(ctx: &EffectCtx, b: &Buf) -> Option<Image> {
    let t = source_frame_time(ctx)?;
    let other = ctx.env.host?.self_at(t, ctx.env.effect_index)?;
    Some(fit_buffer(&other, b.img.width, b.img.height, b.offset, b.scale))
}

/// Layer parameter `id` (with its source companion) at the Source Frame, fitted to `b`
/// (`None` when that is the current frame, no layer is chosen or the host can't render it).
pub(crate) fn layer_sample_frame(ctx: &EffectCtx, b: &Buf, id: &str) -> Option<Image> {
    let t = source_frame_time(ctx)?;
    let lid = ctx.params.get(id)?.as_layer()?;
    let comp_t = ctx.env.comp_time + (t - ctx.time);
    let host = ctx.env.host?;
    // Source / Masks / Effects & Masks, at the Source Frame.
    let other = match ctx.params.get(&crate::layer_source_id(id)).map(Value::as_enum) {
        Some(1) => host.layer_masks_at(lid, comp_t)?,
        Some(e) => host.layer_at(lid, comp_t, e >= 2)?,
        None => host.layer_at(lid, comp_t, false)?,
    };
    Some(fit_layer(ctx, b, &other, false))
}

// Blend with Original

/// Combine Match and Mask Using options.
pub(crate) const COMBINE: [&str; 2] = ["Add", "Multiply"];
/// Match Color Using options.
pub(crate) const MATCH_COLOR_USING: [&str; 3] = ["RGB", "Hue", "Chroma"];
/// Masking Mode options (which channel of the Mask Layer brings the original back).
pub(crate) const MASKING_MODES: [&str; 4] = ["Luminance", "Inverted Luminance", "Alpha", "Inverted Alpha"];
/// If Mask Size Differs options.
pub(crate) const MASK_SIZE: [&str; 2] = ["Center", "Stretch to Fit"];

const MASK_LAYER: &str = "blendWithOriginal/maskingLayer/maskLayer";

/// The Blend with Original group, in Effect Controls order.
pub(crate) fn blend_params() -> Vec<ParamSpec> {
    vec![
        p("blendWithOriginal/amount", "Amount", num(0.0), pct()),
        p("blendWithOriginal/combineMatchAndMaskUsing", "Combine Match and Mask Using", Value::Enum(0), popup(&COMBINE)),
        p("blendWithOriginal/blurMatte", "Blur Matte", num(0.0), slider(0.0, 1000.0, 0.0, 100.0, 1)),
        p("blendWithOriginal/colorMatching/matchColorUsing", "Match Color Using", Value::Enum(0), popup(&MATCH_COLOR_USING)),
        p("blendWithOriginal/colorMatching/matchingColor", "Matching Color", crate::col(1.0, 1.0, 1.0), ParamUi::Color),
        p("blendWithOriginal/colorMatching/matchingTolerance", "Matching Tolerance", num(0.0), pct()),
        p("blendWithOriginal/colorMatching/matchingSoftness", "Matching Softness", num(0.0), pct()),
        p("blendWithOriginal/colorMatching/invertMatch", "Invert Match", Value::Bool(false), ParamUi::Checkbox),
        p(MASK_LAYER, "Mask Layer", Value::Layer(None), ParamUi::Layer),
        p("blendWithOriginal/maskingLayer/maskingMode", "Masking Mode", Value::Enum(0), popup(&MASKING_MODES)),
        p("blendWithOriginal/maskingLayer/ifMaskSizeDiffers", "If Mask Size Differs", Value::Enum(0), popup(&MASK_SIZE)),
    ]
}

/// Distance 0..1 between straight colours `c` and `m` in Match Color Using's space.
fn color_distance(using: u32, c: [f32; 3], m: [f32; 3]) -> f32 {
    match using {
        // Hue: around the colour wheel.
        1 => {
            let (h1, _, _) = rgb_to_hsl(c[0], c[1], c[2]);
            let (h2, _, _) = rgb_to_hsl(m[0], m[1], m[2]);
            let d = (h1 - h2).abs().rem_euclid(1.0);
            d.min(1.0 - d) * 2.0
        }
        // Chroma: the colour difference planes, ignoring lightness.
        2 => {
            let (y1, y2) = (luminance(c[0], c[1], c[2]), luminance(m[0], m[1], m[2]));
            let (b, r) = ((c[2] - y1) - (m[2] - y2), (c[0] - y1) - (m[0] - y2));
            (b * b + r * r).sqrt()
        }
        _ => {
            let d = [0, 1, 2].map(|k| c[k] - m[k]);
            ((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) / 3.0).sqrt()
        }
    }
    .clamp(0.0, 1.0)
}

/// How much of the original each pixel of `b` takes back (Amount × the matte, 0..1), or
/// `None` when Amount is 0. The matte is the Color Matching selection of `orig`'s colours
/// (active once Matching Tolerance or Softness is above 0, or Invert Match is on) and the Mask
/// Layer (when one is chosen), combined by Combine Match and Mask Using and blurred by Blur
/// Matte; with neither, the original is blended uniformly.
pub(crate) fn original_weight(ctx: &EffectCtx, b: &Buf, orig: &Image) -> Option<Plane> {
    let pr = ctx.params;
    let val = |id: &str, d: f64| pr.get(id).map(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(d);
    let amount = (val("blendWithOriginal/amount", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    if amount <= 0.0 || orig.data.len() != b.img.data.len() {
        return None;
    }
    let (w, h) = (b.img.width as usize, b.img.height as usize);
    let tol = (val("blendWithOriginal/colorMatching/matchingTolerance", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    let soft = (val("blendWithOriginal/colorMatching/matchingSoftness", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    let invert = pr.get("blendWithOriginal/colorMatching/invertMatch").is_some_and(Value::as_bool);
    let color = (tol > 0.0 || soft > 0.0 || invert).then(|| {
        let using = pr.get("blendWithOriginal/colorMatching/matchColorUsing").map(Value::as_enum).unwrap_or(0);
        let m = pr.get("blendWithOriginal/colorMatching/matchingColor").map(Value::as_color).unwrap_or([1.0; 4]);
        let m = [m[0], m[1], m[2]];
        Plane::from_image(orig, |px| {
            let (c, _) = unpremul(px);
            let d = color_distance(using, c, m);
            let hit = if soft > 0.0 {
                1.0 - smoothstep(tol, tol + soft, d)
            } else if d <= tol {
                1.0
            } else {
                0.0
            };
            if invert { 1.0 - hit } else { hit }
        })
    });
    let mask = ctx.layer_param(MASK_LAYER, true).map(|o| {
        let stretch = pr.get("blendWithOriginal/maskingLayer/ifMaskSizeDiffers").map(Value::as_enum) == Some(1);
        let img = fit_layer(ctx, b, &o, stretch);
        let mode = pr.get("blendWithOriginal/maskingLayer/maskingMode").map(Value::as_enum).unwrap_or(0);
        Plane::from_image(&img, move |px| {
            // Premultiplied luminance: transparent mask pixels are black.
            let v = match mode {
                0 | 1 => luminance(px[0], px[1], px[2]),
                _ => px[3],
            }
            .clamp(0.0, 1.0);
            if mode % 2 == 1 { 1.0 - v } else { v }
        })
    });
    let matte = match (color, mask) {
        (Some(c), Some(m)) => {
            let multiply = pr.get("blendWithOriginal/combineMatchAndMaskUsing").map(Value::as_enum) == Some(1);
            Some(c.zip_map(&m, |a, b| if multiply { a * b } else { (a + b).min(1.0) }))
        }
        (c, m) => c.or(m),
    };
    let Some(mut matte) = matte else {
        return Some(Plane { w, h, data: vec![amount; w * h] });
    };
    let blur = val("blendWithOriginal/blurMatte", 0.0).max(0.0) * b.scale;
    if blur > 0.05 {
        matte = gauss_plane(&matte, blur, blur);
    }
    Some(matte.map(|v| v.clamp(0.0, 1.0) * amount))
}

/// Blend `orig` back into `b` by the [`original_weight`] `k` (nothing when `None`).
pub(crate) fn blend_back(b: &mut Buf, orig: &Image, k: Option<&Plane>) {
    let Some(k) = k else { return };
    if orig.data.len() != b.img.data.len() || k.data.len() != b.img.data.len() {
        return;
    }
    b.img.data.par_iter_mut().zip(orig.data.par_iter()).zip(k.data.par_iter()).for_each(|((px, o), &t)| {
        *px = if t >= 1.0 { *o } else { lerp4(*px, *o, t) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::upgrade_instance;
    use crate::{EffectEnv, EffectHost, LayerPixels, Params, find, flatten_params, instantiate};
    use effectcraft_project::build::Ids;
    use effectcraft_project::{Node, PropGroup};

    /// Effect Controls outline of an instance: shown properties and groups (`name/`), two spaces
    /// per nesting level.
    fn outline(g: &PropGroup) -> Vec<String> {
        fn walk(g: &PropGroup, depth: usize, out: &mut Vec<String>) {
            for c in &g.children {
                match c {
                    Node::Prop(p) if !matches!(p.ui, ParamUi::Hidden) => out.push(format!("{}{}", "  ".repeat(depth), p.name)),
                    Node::Prop(_) => {}
                    Node::Group(sg) => {
                        out.push(format!("{}{}/", "  ".repeat(depth), sg.name));
                        walk(sg, depth + 1, out);
                    }
                }
            }
        }
        let mut out = vec![];
        walk(g, 0, &mut out);
        out
    }

    /// Expected outline lines: `>` per nesting level, a trailing `/` for a group.
    fn expect(lines: &[&str]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                let depth = l.chars().take_while(|c| *c == '>').count();
                format!("{}{}", "  ".repeat(depth), &l[depth..])
            })
            .collect()
    }

    fn new_instance(id: &str) -> (&'static crate::EffectSpec, PropGroup) {
        let spec = find(id).unwrap();
        let mut next = 1;
        (spec, instantiate(spec, &mut Ids(&mut next), spec.name, [64.0, 48.0]))
    }

    const PREVIEW: &[&str] = &["Preview Region/", ">Center", ">Width", ">Height", ">Show Box", ">Box Color"];
    const LOOK: &[&str] = &[
        "Tweaking/",
        ">Intensity",
        ">Size",
        ">Softness",
        ">Aspect Ratio",
        ">Channel Intensities/",
        ">>Red Intensity",
        ">>Green Intensity",
        ">>Blue Intensity",
        ">Channel Size/",
        ">>Red Size",
        ">>Green Size",
        ">>Blue Size",
        "Color/",
        ">Monochromatic",
        ">Saturation",
        ">Tint Amount",
        ">Tint Color",
        // (ours: per-channel grain multipliers After Effects doesn't show)
        ">Red Balance",
        ">Green Balance",
        ">Blue Balance",
        "Application/",
        ">Blending Mode",
        ">Shadows",
        ">Midtones",
        ">Highlights",
        ">Midpoint",
        ">Channel Balance/",
        ">>Red Shadows",
        ">>Red Midtones",
        ">>Red Highlights",
        ">>Green Shadows",
        ">>Green Midtones",
        ">>Green Highlights",
        ">>Blue Shadows",
        ">>Blue Midtones",
        ">>Blue Highlights",
    ];
    const ANIMATION: &[&str] = &["Animation/", ">Animation Speed", ">Animate Smoothly", ">Random Seed"];
    const SAMPLING: &[&str] = &[
        "Sampling/",
        ">Source Frame",
        ">Number of Samples",
        ">Sample Size",
        ">Sample Box Color",
        ">Sampling Process",
        ">Noise Sample Points/",
        ">>1",
        ">>2",
        ">>3",
        ">>4",
        ">>5",
        ">>6",
        ">>7",
        ">>8",
        ">>9",
        ">>10",
    ];
    const SAMPLE_INTENSITY: &[&str] = &[">Intensity/", ">>1", ">>2", ">>3", ">>4", ">>5", ">>6", ">>7", ">>8", ">>9", ">>10"];
    const BLEND: &[&str] = &[
        "Blend with Original/",
        ">Amount",
        ">Combine Match and Mask Using",
        ">Blur Matte",
        ">Color Matching/",
        ">>Match Color Using",
        ">>Matching Color",
        ">>Matching Tolerance",
        ">>Matching Softness",
        ">>Invert Match",
        ">Masking Layer/",
        ">>Mask Layer",
        ">>Masking Mode",
        ">>If Mask Size Differs",
    ];

    /// #4368: the grain effects' controls, in After Effects' Effect Controls order.
    #[test]
    fn grain_effects_have_after_effects_controls_in_order() {
        let add = [&["Viewing Mode", "Preset"][..], PREVIEW, LOOK, ANIMATION, BLEND].concat();
        assert_eq!(outline(&new_instance("ec.noise.addgrain").1), expect(&add));
        let matching =
            [&["Viewing Mode", "Noise Source Layer"][..], PREVIEW, &["Compensate for Existing Noise"], LOOK, SAMPLING, SAMPLE_INTENSITY, ANIMATION, BLEND]
                .concat();
        assert_eq!(outline(&new_instance("ec.noise.matchgrain").1), expect(&matching));
        let remove = [
            &["Viewing Mode"][..],
            PREVIEW,
            &[
                "Noise Reduction Settings/",
                ">Noise Reduction",
                ">Passes",
                ">Mode",
                ">Channel Noise Reduction/",
                ">>Red Noise Reduction",
                ">>Green Noise Reduction",
                ">>Blue Noise Reduction",
                "Fine Tuning/",
                ">Chroma Suppression",
                ">Texture",
                ">Noise Size Bias",
                ">Clean Solid Areas",
                "Temporal Filtering/",
                ">Enabled",
                ">Amount",
                ">Motion Sensitivity",
                "Unsharp Mask/",
                ">Amount",
                ">Radius",
                ">Threshold",
            ],
            SAMPLING,
            BLEND,
        ]
        .concat();
        assert_eq!(outline(&new_instance("ec.noise.removegrain").1), expect(&remove));
    }

    fn noisy(w: u32, h: u32, amp: f32, seed: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let n = (crate::util::hash1(x, y, seed) - 0.5) * 2.0 * amp;
                let m = (crate::util::hash1(x, y, seed ^ 0x55) - 0.5) * 2.0 * amp;
                img.set(x, y, [0.5 + n, 0.5 + m, 0.5 - n, 1.0]);
            }
        }
        img
    }

    fn var(img: &Image, k: usize) -> f32 {
        let n = img.data.len() as f32;
        let mean = img.data.iter().map(|p| p[k]).sum::<f32>() / n;
        img.data.iter().map(|p| (p[k] - mean).powi(2)).sum::<f32>() / n
    }

    fn max_diff(a: &Image, b: &Image) -> f32 {
        a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..4).map(move |k| (p[k] - q[k]).abs())).fold(0.0, f32::max)
    }

    fn diff(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
        a.iter().zip(b).flat_map(|(p, q)| (0..4).map(move |k| (p[k] - q[k]).abs())).fold(0.0f32, f32::max)
    }

    fn run(id: &str, vals: &[(&str, Value)], img: Image, time: f64, env: EffectEnv) -> Image {
        crate::run_fx(id, vals, img, time, env).img
    }

    /// A host with layer 7 (`layer`), the layer's own input at other times (`own`) and layer 7
    /// at other times (`other`).
    struct Host {
        layer: Image,
        own: Option<Image>,
        other: Option<Image>,
    }
    impl EffectHost for Host {
        fn layer(&self, id: u64, _: bool) -> Option<LayerPixels> {
            (id == 7).then(|| LayerPixels {
                buf: Buf { img: self.layer.clone(), offset: [0.0; 2], scale: 1.0 },
                size: [self.layer.width as f64, self.layer.height as f64],
            })
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn self_at(&self, _: f64, _: usize) -> Option<Buf> {
            self.own.clone().map(|img| Buf { img, offset: [0.0; 2], scale: 1.0 })
        }
        fn layer_at(&self, id: u64, _: f64, _: bool) -> Option<LayerPixels> {
            let img = self.other.clone().filter(|_| id == 7)?;
            Some(LayerPixels { size: [img.width as f64, img.height as f64], buf: Buf { img, offset: [0.0; 2], scale: 1.0 } })
        }
    }

    fn host(layer: Image) -> Host {
        Host { layer, own: None, other: None }
    }

    #[derive(Default)]
    struct MatteReads(std::sync::Mutex<Vec<&'static str>>);

    impl EffectHost for MatteReads {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            self.0.lock().unwrap().push("mask");
            host(Image::filled(4, 4, [1.0; 4])).layer(7, false)
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn layer_masks_at(&self, _: u64, _: f64) -> Option<LayerPixels> {
            self.0.lock().unwrap().push("source");
            host(Image::new(2, 2)).layer(7, false)
        }
        fn self_at(&self, _: f64, _: usize) -> Option<Buf> {
            self.0.lock().unwrap().push("own");
            None
        }
    }

    #[test]
    fn remove_grain_matte_reads_source_before_mask() {
        let reads = MatteReads::default();
        let env = EffectEnv { host: Some(&reads), comp_time: 1.0, ..Default::default() };
        let vals = [("viewingMode", Value::Enum(2)), ("blendWithOriginal/amount", num(50.0)), (MASK_LAYER, Value::Layer(Some(7)))];
        let matte = run("ec.noise.removegrain", &vals, Image::new(4, 4), 1.0, env);
        assert_eq!(*reads.0.lock().unwrap(), ["own", "mask"]);
        assert_eq!(matte.get(1, 1), [0.5, 0.5, 0.5, 1.0]);
    }

    #[test]
    fn match_grain_matte_keeps_historical_reads_and_mask() {
        let reads = MatteReads::default();
        let env = EffectEnv { host: Some(&reads), comp_time: 1.0, ..Default::default() };
        let mut vals = vec![
            ("viewingMode", Value::Enum(3)),
            ("compensateForExistingNoise", num(50.0)),
            ("noiseSourceLayerSource", Value::Enum(1)),
            ("blendWithOriginal/amount", num(50.0)),
            (MASK_LAYER, Value::Layer(Some(7))),
            ("application/shadows", num(0.5)),
        ];
        let img = Image::new(4, 4);
        assert_eq!(run("ec.noise.matchgrain", &vals, img.clone(), 1.0, env), img);
        assert!(reads.0.lock().unwrap().is_empty());
        vals.push(("noiseSourceLayer", Value::Layer(Some(7))));
        let matte = run("ec.noise.matchgrain", &vals, img, 1.0, env);
        assert_eq!(*reads.0.lock().unwrap(), ["source", "own", "mask"]);
        assert_eq!(matte.get(1, 1), [0.25, 0.25, 0.25, 1.0]);
    }

    #[test]
    fn channel_balance_scales_each_channels_tones() {
        let base = Image::filled(48, 48, [0.4, 0.4, 0.4, 1.0]);
        let grain = ("tweaking/intensity", num(3.0));
        let env = EffectEnv::default();
        // No red grain in any tone leaves red alone; green keeps its grain.
        let nored: Vec<(&str, Value)> = CHANNEL_BALANCE_IDS[0].iter().map(|id| (*id, num(0.0))).chain([grain.clone()]).collect();
        let out = run("ec.noise.addgrain", &nored, base.clone(), 0.0, env);
        assert!(out.data.iter().all(|p| (p[0] - 0.4).abs() < 1e-6));
        assert!(out.data.iter().any(|p| (p[1] - 0.4).abs() > 1e-3));
        // Only the tone the pixel is in matters: a dark image ignores Red Highlights.
        let dark = Image::filled(48, 48, [0.02, 0.02, 0.02, 1.0]);
        let a = run("ec.noise.addgrain", std::slice::from_ref(&grain), dark.clone(), 0.0, env);
        let b = run("ec.noise.addgrain", &[grain.clone(), (CHANNEL_BALANCE_IDS[0][2], num(0.0))], dark.clone(), 0.0, env);
        assert!(max_diff(&a, &b) < 1e-3);
        let c = run("ec.noise.addgrain", &[grain, (CHANNEL_BALANCE_IDS[0][0], num(0.0))], dark, 0.0, env);
        assert!(max_diff(&a, &c) > 1e-3);
    }

    #[test]
    fn blend_with_original_amount_color_matching_and_mask_layer() {
        // Left half red, right half blue.
        let mut base = Image::new(48, 32);
        for y in 0..32 {
            for x in 0..48 {
                base.set(x, y, if x < 24 { [0.8, 0.1, 0.1, 1.0] } else { [0.1, 0.1, 0.8, 1.0] });
            }
        }
        let grain = ("tweaking/intensity", num(4.0));
        let env = EffectEnv::default();
        let full = run("ec.noise.addgrain", std::slice::from_ref(&grain), base.clone(), 0.0, env);
        assert!(max_diff(&full, &base) > 0.01);
        let amount = |v: f64| ("blendWithOriginal/amount", num(v));
        // Amount 100 with no matte: the original.
        assert!(max_diff(&run("ec.noise.addgrain", &[grain.clone(), amount(100.0)], base.clone(), 0.0, env), &base) < 1e-6);
        // Color matching on red: the red half gets the original back, the blue half keeps the grain.
        let red = ("blendWithOriginal/colorMatching/matchingColor", crate::col(0.8, 0.1, 0.1));
        let tol = ("blendWithOriginal/colorMatching/matchingTolerance", num(10.0));
        let matched = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), red.clone(), tol.clone()], base.clone(), 0.0, env);
        let side = |img: &Image, left: bool| {
            let w = img.width as usize;
            img.data.iter().enumerate().filter(|(i, _)| (i % w < 24) == left).map(|(_, p)| *p).collect::<Vec<_>>()
        };
        assert!(diff(&side(&matched, true), &side(&base, true)) < 1e-6);
        assert!(diff(&side(&matched, false), &side(&full, false)) < 1e-6);
        // Invert Match swaps the sides.
        let invert = ("blendWithOriginal/colorMatching/invertMatch", Value::Bool(true));
        let inverted = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), red.clone(), tol.clone(), invert], base.clone(), 0.0, env);
        assert!(diff(&side(&inverted, false), &side(&base, false)) < 1e-6);
        assert!(diff(&side(&inverted, true), &side(&full, true)) < 1e-6);
        // Hue matching ignores lightness: a darker red still matches.
        let dark_red = ("blendWithOriginal/colorMatching/matchingColor", crate::col(0.4, 0.05, 0.05));
        let by_hue = ("blendWithOriginal/colorMatching/matchColorUsing", Value::Enum(1));
        let hue = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), dark_red, tol.clone(), by_hue], base.clone(), 0.0, env);
        assert!(diff(&side(&hue, true), &side(&base, true)) < 1e-6);
        // Mask layer: white over the top half brings the original back there.
        let mut mask = Image::new(48, 32);
        for y in 0..16 {
            for x in 0..48 {
                mask.set(x, y, [1.0, 1.0, 1.0, 1.0]);
            }
        }
        let h = host(mask);
        let env = EffectEnv { host: Some(&h), ..Default::default() };
        let layer = (MASK_LAYER, Value::Layer(Some(7)));
        let masked = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), layer.clone()], base.clone(), 0.0, env);
        let top = |img: &Image| img.data[..48 * 16].to_vec();
        let bottom = |img: &Image| img.data[48 * 16..].to_vec();
        assert!(diff(&top(&masked), &top(&base)) < 1e-6);
        assert!(diff(&bottom(&masked), &bottom(&full)) < 1e-6);
        // Inverted Luminance swaps them.
        let inv_mode = ("blendWithOriginal/maskingLayer/maskingMode", Value::Enum(1));
        let inv = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), layer.clone(), inv_mode], base.clone(), 0.0, env);
        assert!(diff(&bottom(&inv), &bottom(&base)) < 1e-6);
        // Mask and colour match combined: Multiply keeps only the top-left quarter original,
        // Add the union.
        let both = |combine: u32| {
            let using = ("blendWithOriginal/combineMatchAndMaskUsing", Value::Enum(combine));
            run("ec.noise.addgrain", &[grain.clone(), amount(100.0), layer.clone(), red.clone(), tol.clone(), using], base.clone(), 0.0, env)
        };
        let (add, mul) = (both(0), both(1));
        let px = |img: &Image, x: i64, y: i64| img.get(x, y);
        assert_eq!(px(&mul, 5, 5), px(&base, 5, 5));
        assert_ne!(px(&mul, 40, 5), px(&base, 40, 5));
        assert_eq!(px(&add, 40, 5), px(&base, 40, 5));
        assert_eq!(px(&add, 5, 28), px(&base, 5, 28));
        assert_ne!(px(&add, 40, 28), px(&base, 40, 28));
        // Blur Matte softens the mask edge.
        let blurred = run("ec.noise.addgrain", &[grain.clone(), amount(100.0), layer, ("blendWithOriginal/blurMatte", num(4.0))], base.clone(), 0.0, env);
        assert_ne!(px(&blurred, 40, 15), px(&base, 40, 15));
        // The Blending Matte view shows where the grain still applies.
        let matte = run("ec.noise.addgrain", &[grain, amount(50.0), ("viewingMode", Value::Enum(1))], base.clone(), 0.0, EffectEnv::default());
        assert!(matte.data.iter().all(|p| (p[0] - 0.5).abs() < 1e-5 && p[3] == 1.0));
    }

    #[test]
    fn remove_grain_channel_and_fine_tuning_controls() {
        let img = noisy(48, 48, 0.12, 11);
        let env = EffectEnv::default();
        let nr = ("noiseReductionSettings/noiseReduction", num(3.0));
        let base = run("ec.noise.removegrain", std::slice::from_ref(&nr), img.clone(), 0.0, env);
        // No red noise reduction leaves red as it was; green is still smoothed.
        let red_off = ("noiseReductionSettings/channelNoiseReduction/redNoiseReduction", num(0.0));
        let red_off = run("ec.noise.removegrain", &[nr.clone(), red_off], img.clone(), 0.0, env);
        assert!(red_off.data.iter().zip(&img.data).all(|(p, q)| (p[0] - q[0]).abs() < 1e-6));
        assert!(var(&red_off, 1) < var(&img, 1) * 0.5);
        // Chroma Suppression takes colour noise out but keeps the luminance.
        let chroma = run("ec.noise.removegrain", &[nr.clone(), ("fineTuning/chromaSuppression", num(1.0))], img.clone(), 0.0, env);
        let chroma_var = |im: &Image| {
            let n = im.data.len() as f32;
            im.data.iter().map(|p| (p[0] - effectcraft_color::luminance(p[0], p[1], p[2])).powi(2)).sum::<f32>() / n
        };
        assert!(chroma_var(&chroma) < chroma_var(&base) * 0.8, "{} vs {}", chroma_var(&chroma), chroma_var(&base));
        // Noise Size Bias widens (or narrows) the filter.
        let wide = run("ec.noise.removegrain", &[nr.clone(), ("fineTuning/noiseSizeBias", num(1.0))], img.clone(), 0.0, env);
        let narrow = run("ec.noise.removegrain", &[nr.clone(), ("fineTuning/noiseSizeBias", num(-1.0))], img.clone(), 0.0, env);
        assert!(var(&wide, 1) < var(&base, 1) && var(&base, 1) < var(&narrow, 1));
        // Clean Solid Areas flattens the (flat, noisy) picture further.
        let clean = run("ec.noise.removegrain", &[nr, ("fineTuning/cleanSolidAreas", num(1.0))], img.clone(), 0.0, env);
        assert!(var(&clean, 1) < var(&base, 1));
        for out in [&red_off, &chroma, &wide, &narrow, &clean] {
            assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite()) && p[3] == 1.0));
        }
    }

    #[test]
    fn manual_sampling_uses_the_noise_sample_points() {
        let img = noisy(64, 48, 0.1, 2);
        let mut params = Params { values: sampling_params(true, 64.0).iter().map(|p| (p.id.to_string(), crate::default_value(p, [64.0, 48.0]))).collect() };
        params.values.insert("sampling/samplingProcess".into(), Value::Enum(1));
        params.values.insert("sampling/numberOfSamples".into(), num(3.0));
        params.values.insert(POINT_IDS[0].into(), Value::Vec2([10.0, 10.0]));
        // A point near the corner keeps its box inside the image.
        params.values.insert(POINT_IDS[2].into(), Value::Vec2([63.0, 47.0]));
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [64.0, 48.0], seed: 0, adjustment: false, env: Default::default() };
        let boxes = sampling_boxes(&ctx, &img, 1.0, [0.0, 0.0]);
        assert_eq!(boxes.len(), 3);
        assert_eq!(boxes[0], (6, 6, 9));
        assert_eq!(boxes[2], (55, 39, 9));
        // The buffer offset and scale place them in buffer pixels.
        assert_eq!(sampling_boxes(&ctx, &Image::filled(160, 120, [0.5, 0.5, 0.5, 1.0]), 2.0, [10.0, 4.0])[0], (21, 15, 18));
        // Transparent everywhere: no clean sample.
        assert!(sampling_boxes(&ctx, &Image::new(160, 120), 2.0, [10.0, 4.0]).is_empty());
        assert!(sample_intensities(&ctx, &[0, 1, 2]).is_some());
        // A box whose surround reaches transparent pixels is left out; the others keep their
        // points (and so their Intensity).
        let mut holed = img.clone();
        holed.set(12, 3, [0.0; 4]);
        let kept: Vec<usize> = sampling(&ctx, &holed, 1.0, [0.0, 0.0]).into_iter().map(|(_, i)| i).collect();
        assert_eq!(kept, [1, 2]);
        // Automatic sampling ignores them.
        params.values.insert("sampling/samplingProcess".into(), Value::Enum(0));
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [64.0, 48.0], seed: 0, adjustment: false, env: Default::default() };
        assert_eq!(sampling_boxes(&ctx, &img, 1.0, [0.0, 0.0]), crate::noise::sample_boxes(&img, 3, 9));
        assert_eq!(sample_intensities(&ctx, &[0, 1, 2]), None);
        // Match Grain's per-point Intensity scales each sample's grain: all 0, no grain.
        let h = host(noisy(64, 48, 0.1, 3));
        let env = EffectEnv { host: Some(&h), ..Default::default() };
        let flat = Image::filled(64, 48, [0.5, 0.5, 0.5, 1.0]);
        let manual = [("noiseSourceLayer", Value::Layer(Some(7))), ("sampling/samplingProcess", Value::Enum(1))];
        let on = run("ec.noise.matchgrain", &manual, flat.clone(), 0.0, env);
        assert!(max_diff(&on, &flat) > 0.01);
        let zeros: Vec<(&str, Value)> = INTENSITY_IDS.iter().map(|id| (*id, num(0.0))).chain(manual.iter().cloned()).collect();
        assert!(max_diff(&run("ec.noise.matchgrain", &zeros, flat.clone(), 0.0, env), &flat) < 1e-6);
        // Remove Grain's Noise Samples view shows where it samples.
        let rg = |process: u32| {
            let vals = [("sampling/samplingProcess", Value::Enum(process)), ("viewingMode", Value::Enum(1))];
            run("ec.noise.removegrain", &vals, flat.clone(), 0.0, EffectEnv::default())
        };
        assert_ne!(rg(1).data, rg(0).data);
    }

    #[test]
    fn source_frame_samples_another_frame() {
        let flat = Image::filled(48, 48, [0.5, 0.5, 0.5, 1.0]);
        let grainy = noisy(48, 48, 0.1, 4);
        // Match Grain on a source flat now and grainy at frame 0: sampling frame 0 at 1 s adds
        // grain; Source Frame −1 (the current frame) doesn't.
        let h = Host { layer: flat.clone(), own: None, other: Some(grainy.clone()) };
        let env = EffectEnv { host: Some(&h), frame_rate: 24.0, comp_time: 1.0, ..Default::default() };
        let src = ("noiseSourceLayer", Value::Layer(Some(7)));
        let at0 = run("ec.noise.matchgrain", std::slice::from_ref(&src), flat.clone(), 1.0, env);
        assert!(max_diff(&at0, &flat) > 0.01);
        let now = run("ec.noise.matchgrain", &[src.clone(), ("sampling/sourceFrame", num(-1.0))], flat.clone(), 1.0, env);
        assert!(max_diff(&now, &flat) < 1e-6);
        // At frame 0 itself, Source Frame 0 is the current frame.
        let same = run("ec.noise.matchgrain", &[src], flat.clone(), 0.0, env);
        assert!(max_diff(&same, &flat) < 1e-6);
        // Remove Grain measures the grain level of its own input at the Source Frame.
        let h = Host { layer: flat.clone(), own: Some(grainy), other: None };
        let level = |sf: f64| {
            let s = find("ec.noise.removegrain").unwrap();
            let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, [48.0, 48.0]))).collect() };
            params.values.insert("sampling/sourceFrame".into(), num(sf));
            let env = EffectEnv { host: Some(&h), frame_rate: 24.0, ..Default::default() };
            let ctx = EffectCtx { params: &params, time: 1.0, layer_size: [48.0, 48.0], seed: 0, adjustment: false, env };
            crate::noise::remove_grain_level(&ctx, &Buf { img: flat.clone(), offset: [0.0; 2], scale: 1.0 })
        };
        assert!(level(0.0) > level(-1.0), "{} vs {}", level(0.0), level(-1.0));
        assert_eq!(level(24.0), level(-1.0), "frame 24 at 1 s is the current frame");
    }

    /// Layer 7's Source is grainy at every time. Its masks hide all of it except at frame 0
    /// (comp time 0), where they reveal it: only when `masks_at` is set, else the host can't
    /// read masks at another time.
    struct MaskedHost {
        grainy: Image,
        hidden: Image,
        masks_at: bool,
    }
    impl MaskedHost {
        fn px(&self, img: &Image) -> LayerPixels {
            LayerPixels { buf: Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }, size: [48.0, 48.0] }
        }
    }
    impl EffectHost for MaskedHost {
        fn layer(&self, id: u64, _: bool) -> Option<LayerPixels> {
            (id == 7).then(|| self.px(&self.grainy))
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn layer_masks(&self, id: u64) -> Option<LayerPixels> {
            (id == 7).then(|| self.px(&self.hidden))
        }
        fn layer_at(&self, id: u64, _: f64, _: bool) -> Option<LayerPixels> {
            self.layer(id, false)
        }
        fn layer_masks_at(&self, id: u64, comp_time: f64) -> Option<LayerPixels> {
            (self.masks_at && id == 7).then(|| self.px(if comp_time.abs() < 1e-9 { &self.grainy } else { &self.hidden }))
        }
    }

    /// With the Masks choice, a historical Source Frame reads the layer with its masks at that
    /// frame: grain the masks reveal only at frame 0 is matched when sampling frame 0, and
    /// neither the unmasked Source nor the current frame's masks are read instead.
    #[test]
    fn historical_masks_choice_samples_the_masked_layer_at_the_source_frame() {
        let flat = Image::filled(48, 48, [0.5, 0.5, 0.5, 1.0]);
        let src = ("noiseSourceLayer", Value::Layer(Some(7)));
        let run_at = |h: &MaskedHost, t: f64, choice: u32, frame: f64| {
            let env = EffectEnv { host: Some(h), frame_rate: 24.0, comp_time: t, ..Default::default() };
            let vals = [src.clone(), ("noiseSourceLayerSource", Value::Enum(choice)), ("sampling/sourceFrame", num(frame))];
            run("ec.noise.matchgrain", &vals, flat.clone(), t, env)
        };
        let h = MaskedHost { grainy: noisy(48, 48, 0.1, 4), hidden: Image::new(48, 48), masks_at: true };
        let t = 1.0;
        // Frame 0's masks reveal the grain: it is matched.
        assert!(max_diff(&run_at(&h, t, 1, 0.0), &flat) > 0.01, "Masks at frame 0 from {t}s");
        // Frame 12's masks (comp time 0.5) hide it all: no grain, though the Source is grainy.
        assert!(max_diff(&run_at(&h, t, 1, 12.0), &flat) < 1e-6, "Masks at frame 12 from {t}s");
        // The current frame (−1) reads today's masks, which hide it.
        assert!(max_diff(&run_at(&h, t, 1, -1.0), &flat) < 1e-6, "Masks now at {t}s");
        // Source still reads the historical frame without masks.
        assert!(max_diff(&run_at(&h, t, 0, 12.0), &flat) > 0.01, "Source at {t}s");
        // A host that can't render the masked layer at another time: the current frame's
        // masked read, as for every choice the host can't render.
        let h = MaskedHost { masks_at: false, ..h };
        assert!(max_diff(&run_at(&h, 1.0, 1, 0.0), &flat) < 1e-6);
    }

    fn strip_new_controls(g: &mut PropGroup) {
        const GROUPS: [&str; 5] = ["blendWithOriginal", "channelBalance", "noiseSamplePoints", "intensity", "channelNoiseReduction"];
        const PROPS: [&str; 4] = ["sourceFrame", "chromaSuppression", "noiseSizeBias", "cleanSolidAreas"];
        g.children.retain(|c| match c {
            Node::Group(sg) => !GROUPS.contains(&sg.match_id.as_str()),
            Node::Prop(p) => !PROPS.contains(&p.match_id.as_str()),
        });
        for c in &mut g.children {
            if let Node::Group(sg) = c {
                strip_new_controls(sg);
            }
        }
    }

    fn set_leaf(g: &mut PropGroup, leaf: &str, v: &Value) {
        for c in &mut g.children {
            match c {
                Node::Prop(p) if p.match_id == leaf => p.value = v.clone(),
                Node::Group(sg) => set_leaf(sg, leaf, v),
                _ => {}
            }
        }
    }

    /// Old projects: an instance saved before #4368's controls gets them with defaults that
    /// render exactly as it did (Source Frame −1: the frame being rendered), and keeps its
    /// controls where they were.
    #[test]
    fn instances_saved_before_the_new_controls_render_unchanged() {
        let flat = Image::filled(40, 40, [0.45, 0.5, 0.55, 1.0]);
        let grainy = noisy(40, 40, 0.1, 6);
        // Layer 7 and the layer itself look different at other times: a Source Frame that
        // defaulted to 0 would change the render.
        let h = Host { layer: noisy(40, 40, 0.05, 8), own: Some(flat.clone()), other: Some(flat.clone()) };
        let env = EffectEnv { host: Some(&h), frame_rate: 24.0, comp_time: 1.0, ..Default::default() };
        for (id, leaf, v, img) in [
            ("ec.noise.addgrain", "intensity", num(2.0), flat.clone()),
            ("ec.noise.matchgrain", "noiseSourceLayer", Value::Layer(Some(7)), flat.clone()),
            ("ec.noise.removegrain", "noiseReduction", num(3.0), grainy.clone()),
        ] {
            let (spec, mut old) = new_instance(id);
            strip_new_controls(&mut old);
            set_leaf(&mut old, leaf, &v);
            let before = outline(&old);
            let mut upgraded = old.clone();
            let mut next = 10_000;
            assert!(upgrade_instance(spec, &mut upgraded, &mut Ids(&mut next), [40.0, 40.0]), "{id}");
            // Every control is there now, the old ones in their old order.
            let have = outline(&upgraded);
            assert_eq!(have.len(), outline(&new_instance(id).1).len(), "{id}");
            let mut rest = have.iter();
            assert!(before.iter().all(|l| rest.any(|h| h == l)), "{id}: old controls moved");
            let render = |g: &PropGroup| {
                let params = flatten_params(g, &mut |p| p.value.clone());
                let ctx = EffectCtx { params: &params, time: 1.0, layer_size: [40.0, 40.0], seed: 1, adjustment: false, env };
                crate::apply(spec, &ctx, Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }).img
            };
            let (a, b) = (render(&old), render(&upgraded));
            assert!(max_diff(&a, &img) > 1e-3, "{id} did something");
            assert_eq!(a.data, b.data, "{id}");
            if spec.params.iter().any(|p| p.id == "sampling/sourceFrame") {
                let params = flatten_params(&upgraded, &mut |p| p.value.clone());
                assert_eq!(params.get("sampling/sourceFrame"), Some(&num(-1.0)), "{id}");
            }
        }
    }
}
