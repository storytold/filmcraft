//! Lights & Blurs: light effects that peak at the midpoint while the clips swap underneath, and
//! blur-through transitions.

use std::f32::consts::PI;

use rayon::prelude::*;

use super::dissolve::perceptual_luma;
use super::wipe::angle_dir;
use super::{
    Tx, add_light, bell, disc_blur_with, disc_offsets, ease_in, ease_out, hash, line_frame, luma, mid_mix, mix, mix_frames, paint, smoothstep, spin_frame,
    taps, zoom_blur, zoom_frame,
};
use crate::image::Image;

/// Soft round light blob.
#[inline]
fn blob(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    let d2 = ((x - cx).powi(2) + (y - cy).powi(2)) / (r * r).max(1e-6);
    (-d2).exp()
}

/// The midpoint mix of A and B (unwarped).
fn base(t: &Tx, x: f32, y: f32, k: f32) -> [f32; 4] {
    if k <= 0.0 {
        t.pa(x, y)
    } else if k >= 1.0 {
        t.pb(x, y)
    } else {
        mix(t.pa(x, y), t.pb(x, y), k)
    }
}

fn dissolve(t: &Tx, p: f32) -> f32 {
    let half = t.frac("dissolve_duration").clamp(0.0, 1.0) * 0.5;
    smoothstep(0.5 - half, 0.5 + half, p)
}

/// Sample the projected shot with the selected boundary treatment. Repeat wraps
/// both neighbours at a seam, including where the four corners meet.
fn zoom_sample(image: &Image, x: f32, y: f32, edge: u32) -> [f32; 4] {
    match edge {
        1 => {
            let wrap = |p: f32, size: usize| {
                let u = (p - 0.5).rem_euclid(size as f32);
                let i = u as usize % size;
                (i, (i + 1) % size, u.fract())
            };
            let (x0, x1, fx) = wrap(x, image.w);
            let (y0, y1, fy) = wrap(y, image.h);
            let row = |v| mix(image.get(x0, v), image.get(x1, v), fx);
            mix(row(y0), row(y1), fy)
        }
        2 => image.sample_bilinear_clamped(x, y),
        3 => image.sample_bilinear(x, y),
        _ => {
            let reflect = |p: f32, size: f32| size - (p.rem_euclid(2. * size) - size).abs();
            image.sample_bilinear_clamped(reflect(x, image.w as f32), reflect(y, image.h as f32))
        }
    }
}

/// Separate the outer colour channels along a streak. Keep the centre sample’s
/// coverage so a transparent border can still reveal the track underneath.
fn zoom_fringe(image: &Image, cx: f32, cy: f32, spread: f32) -> Image {
    paint(image.w, image.h, |x, y| {
        let mut out = image.get(x as usize, y as usize);
        for (channel, offset) in [(0, spread), (2, -spread)] {
            let c = image.sample_bilinear_clamped(x + (x - cx) * offset, y + (y - cy) * offset);
            if c[3] > 0. {
                out[channel] = c[channel] * (out[3] / c[3]);
            }
        }
        out
    })
}

fn zoom_motion(t: &Tx, env: f32, k: f32) -> Image {
    let (cx, cy) = t.center();
    let (cx, cy) = (cx.clamp(0., t.wf), cy.clamp(0., t.hf));
    let edge = t.choice("edge_behavior");
    // Reciprocal scales make reversing direction exchange the two magnifications.
    // Keep the radial projection monotone out to the farthest corner.
    let zoom = (env * t.frac("zoom_amount").clamp(0., 1.) * t.frac("zoom_direction").clamp(-1., 1.)).exp2();
    let far = super::farthest_corner(t.a, cx, cy).max(1.);
    let bend = 0.5 * env * t.frac("vertigo").clamp(0., 1.) / (far * far);
    let picture = paint(t.w, t.h, |x, y| {
        let (dx, dy) = (x - cx, y - cy);
        let radial = 1. / (1. + bend * (dx * dx + dy * dy));
        let sample = |image: &Image, factor: f32| zoom_sample(image, cx + dx * factor, cy + dy * factor, edge);
        if k <= 0. {
            sample(t.a, radial / zoom)
        } else if k >= 1. {
            sample(t.b, radial * zoom)
        } else {
            mix(sample(t.a, radial / zoom), sample(t.b, radial * zoom), k)
        }
    });
    // Apply the shared long-streak sampler after projection. Its two-pass
    // decomposition assumes a linear map around the centre, unlike Vertigo.
    let blur = 0.6 * env * t.frac("blur_amount").clamp(0., 1.);
    if blur == 0. {
        return picture;
    }
    let streak = zoom_frame(&picture, cx, cy, blur, taps(blur * far), |x, y| (x, y));
    let spread = 0.1 * blur * t.frac("aberration").clamp(0., 1.);
    if spread > 0. { zoom_fringe(&streak, cx, cy, spread) } else { streak }
}

/// Motion uses the shared spin sampler, with independent orientations for the two shots.
/// Turns are constant within a ring. Precompute them once instead of taking a sine and
/// cosine per pixel, and vary only the orientation so the blur stays continuous.
fn radial_motion(t: &Tx, env: f32) -> Image {
    let k = dissolve(t, t.p);
    let strength = t.frac("blur_amount").clamp(0., 1.);
    if strength == 0. {
        return paint(t.w, t.h, |x, y| base(t, x, y, k));
    }
    let (cx, cy) = t.center();
    let arc = strength * env * PI * 0.5;
    let n = taps(arc * t.wf.max(t.hf) * 0.5);
    let direction = t.frac("turn_direction").clamp(-1., 1.);
    let turn = direction * strength * PI * 0.5;
    let slices = t.num("slices").round().clamp(0., 32.) as usize;
    let variation = if slices == 0 { 0. } else { t.frac("variation").clamp(0., 1.) };
    let step = slices as f32 / super::farthest_corner(t.a, cx, cy).max(1.);
    let spun = |img: &Image, rotation: f32| {
        let mut turns = [(0., 1.); 32];
        for (i, sc) in turns.iter_mut().enumerate().take(slices.max(1)) {
            let speed = 1. + variation * (2. * hash(i as i32, 0, 0) - 1.);
            *sc = (-rotation * speed).sin_cos();
        }
        spin_frame(img, cx, cy, arc, n, |x, y| {
            let (dx, dy) = (x - cx, y - cy);
            let index = if variation == 0. { 0 } else { ((dx.hypot(dy) * step) as usize).min(slices - 1) };
            let (s, c) = turns[index];
            (cx + dx * c - dy * s, cy + dx * s + dy * c)
        })
    };
    let a = (k < 1.).then(|| spun(t.a, turn * t.p));
    let incoming = if t.flag("cross_motion") { turn } else { -turn };
    let b = (k > 0.).then(|| spun(t.b, incoming * (1. - t.p)));
    mix_frames(t.w, t.h, a, b, k)
}

/// Sweep a threshold through the chosen brightness field. Blur the mask, never the shots.
fn phosphor(t: &Tx) -> Image {
    let source = t.choice("source");
    let mut mask = paint(t.w, t.h, |x, y| {
        let l = match source {
            1 => perceptual_luma(t.pb(x, y)),
            2 => perceptual_luma(t.pa(x, y)).max(perceptual_luma(t.pb(x, y))),
            _ => perceptual_luma(t.pa(x, y)),
        };
        [l; 4]
    });
    let side = t.wf.min(t.hf);
    let sigma = t.frac("softness").clamp(0.0, 1.0) * side * 0.03;
    crate::effects::gaussian(&mut mask, sigma, sigma, true);
    let reverse = t.flag("reverse_direction");
    let edge = t.frac("feather").clamp(0.0, 1.0) * 0.35;
    let threshold = t.p * (1.0 + 2.0 * edge) - edge;
    let tint = t.color("tint");
    let strength = t.frac("colorize").clamp(0.0, 1.0);
    // Reuse the mask buffer for the result. Keep the texture stationary and tied to
    // the frame size so a change in preview resolution does not change the pattern.
    let frequency = 32.0 / side;
    mask.px.par_chunks_mut(t.w * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            let l = px[0].clamp(0.0, 1.0);
            let noise = super::vnoise(x * frequency, y * frequency, 0) - 0.5;
            let level = (l + noise * l * (1.0 - l) * 0.55).clamp(0.0, 1.0);
            let k = smoothstep(-edge, edge, threshold - if reverse { 1.0 - level } else { level });
            let mut c = base(t, x, y, k);
            let rim = strength * 4.0 * k * (1.0 - k) * c[3];
            for i in 0..3 {
                c[i] += rim * tint[i];
            }
            *px = c;
        }
    });
    mask
}

/// A directional reveal with optional light. Keep the mask in picture coordinates:
/// reversing the wipe changes which side is incoming, never the underlying shots.
fn ray_wipe(t: &Tx, env: f32) -> Image {
    let (dx, dy) = angle_dir(t.num("angle"));
    let sign = if t.flag("reverse_direction") { -1. } else { 1. };
    let short = t.wf.min(t.hf);
    let feather = short * 0.5 * t.frac("wipe_feather").clamp(0., 1.);
    let travel = t.wf * dx.abs() + t.hf * dy.abs() + 2. * feather;
    let distance = |x: f32, y: f32| sign * ((x - 0.5 * t.wf) * dx + (y - 0.5 * t.hf) * dy) - (t.p - 0.5) * travel;
    let picture = paint(t.w, t.h, |x, y| base(t, x, y, 1. - smoothstep(-feather, feather, distance(x, y))));
    let length = t.frac("ray_length").clamp(0., 1.);
    if length == 0. {
        return picture;
    }

    // Sun Rays spread local highlights outwards. Edge Rays confine the source
    // of the light to the moving seam, even on a uniform image.
    let sun = t.choice("ray_type") == 0;
    let radius = (short * (0.01 + t.frac("softness").clamp(0., 1.) * 0.25)).max(1.);
    let tint = t.frac("colorize").clamp(0., 1.);
    let bright = paint(t.w, t.h, |x, y| {
        let c = picture.get(x as usize, y as usize);
        let seam = 1. - smoothstep(0., radius, distance(x, y).abs());
        let highlight = if sun { (perceptual_luma(c) - 0.55).max(0.) } else { 0. };
        let source = (seam + highlight).min(1.) * c[3];
        // Let the dominant picture colour the light, with a warm core.
        let rgb = mix(c, [1., 0.72, 0.38, 1.], tint);
        [rgb[0] * source, rgb[1] * source, rgb[2] * source, source]
    });
    let (cx, cy) = t.center();
    let gain = length * env * (2. * t.frac("exposure").clamp(0., 1.)).exp2();
    let blend = t.choice("blend_mode");
    paint(t.w, t.h, |x, y| {
        let mut c = picture.get(x as usize, y as usize);
        let light = zoom_blur(&bright, x, y, cx, cy, length, 24);
        for i in 0..3 {
            let v = light[i] * gain;
            c[i] = match blend {
                1 => c[i] + v,
                2 => c[i].max(v),
                // Screen above black, preserving HDR highlights.
                _ => c[i] + (1. - c[i]).max(0.) * v.min(1.),
            };
        }
        c[3] = c[3].max((light[3] * gain).min(1.));
        c
    })
}

fn light_sweep(t: &Tx) -> Image {
    let (dx, dy) = angle_dir(t.num("angle"));
    let sign = if t.flag("reverse_direction") { -1.0 } else { 1.0 };
    // Size the beam against the shorter side so preview and export use the same proportions.
    // Feather selects the fraction of the beam occupied by the underlying blend.
    let radius = t.wf.min(t.hf) * 0.5 * t.frac("sweep_width").clamp(0.0, 1.0);
    let feather = radius * t.frac("wipe_feather").clamp(0.0, 1.0);
    let travel = t.wf * dx.abs() + t.hf * dy.abs() + 2.0 * radius;
    let offset = (t.p - 0.5) * travel;
    let intensity = t.frac("intensity");
    let color = t.color("color");
    paint(t.w, t.h, |x, y| {
        let d = sign * ((x - t.wf * 0.5) * dx + (y - t.hf * 0.5) * dy) - offset;
        if radius == 0.0 {
            return if d < 0.0 { t.pb(x, y) } else { t.pa(x, y) };
        }
        let picture = mix(t.pa(x, y), t.pb(x, y), 1.0 - smoothstep(-feather, feather, d));
        let beam = 1.0 - smoothstep(0.0, radius, d.abs());
        add_light(picture, color, beam * intensity)
    })
}

/// Reverse both mask axes without moving either source. At equal widths an
/// even set of alternating lanes is symmetric when there is no timing offset.
fn stripe_lanes(t: &Tx) -> Image {
    let radial = t.num("style") == 2.;
    let n = t.num("lanes").round().clamp(1., 128.) as usize;
    let cross = t.flag("cross_motion");
    let reverse = t.flag("reverse_direction");
    let offset = t.frac("timing_offset").clamp(-1., 1.);
    let stagger = offset.abs() * 0.7;
    let (cx, cy) = t.center();
    let (dx, dy) = angle_dir(t.num("lane_angle"));
    let along = (dx.abs() * t.wf + dy.abs() * t.hf).max(1.);
    let across = (dy.abs() * t.wf + dx.abs() * t.hf).max(1.);
    let radius = cx.max(t.wf - cx).hypot(cy.max(t.hf - cy)).max(1.);
    let tint = t.color("color");
    let colorize = t.frac("colorize").clamp(0., 1.);
    let feather = t.frac("edge_feather").clamp(0., 1.) * 0.1;
    let length = t.frac("length").clamp(0., 1.) * 0.35;
    // Shift the shared edge of each pair, keeping both lanes visible.
    let bias = t.frac("thickness").clamp(-0.5, 0.5) * 1.6;
    // A change to the tint must not change how far the mask has travelled.
    paint(t.w, t.h, |x, y| {
        let (lane, position) = if radial {
            let (u, v) = (x - cx, y - cy);
            (v.atan2(u) / (2. * PI) + 0.5, u.hypot(v) / radius)
        } else {
            let (u, v) = (x - t.wf * 0.5, y - t.hf * 0.5);
            (0.5 + (v * dx - u * dy) / across, 0.5 + (u * dx + v * dy) / along)
        };
        let coordinate = (if reverse { 1. - lane } else { lane }) * n as f32;
        let pair = (coordinate as usize / 2) * 2;
        let index = (pair + usize::from(coordinate - pair as f32 >= 1. - bias)).min(n - 1);
        let first = index.is_multiple_of(2);
        let position = if reverse ^ (cross && first) { 1. - position } else { position };
        let delay = if first == (offset > 0.) { stagger } else { 0. };
        let phase = ((t.p - delay) / (1. - stagger)).clamp(0., 1.);
        if phase <= 0. {
            return t.pa(x, y);
        }
        if phase >= 1. {
            return t.pb(x, y);
        }
        let d = phase * (1. + 2. * feather) - feather - position;
        let c = base(t, x, y, smoothstep(-feather, feather, d));
        // The wash travels ahead of the incoming picture.
        let strength = if d < 0. { colorize * bell(phase) * (1. - smoothstep(0., length, -d)) } else { 0. };
        mix(c, tint.map(|v| v * c[3]), strength)
    })
}

/// Fold highlights back towards black in straight colour. Gain and contrast
/// belong to the tone curve, so turning off the streak leaves the grade intact.
fn solarize(t: &Tx, env: f32) -> Image {
    let k = dissolve(t, t.p);
    let gains = ["red_gain", "green_gain", "blue_gain"].map(|id| 1. + t.frac(id).clamp(-1., 1.));
    let contrast = 1. + t.frac("contrast").clamp(0., 1.);
    let gray = t.frac("desaturation").clamp(0., 1.);
    let mut toned = paint(t.w, t.h, |x, y| {
        let c = base(t, x, y, k);
        let mut graded = c;
        for i in 0..3 {
            let v = (c[i] / c[3].max(1e-6)).clamp(0., 1.).sqrt();
            let folded = 2. * v.min(1. - v);
            graded[i] = ((folded - 0.5) * contrast + 0.5).clamp(0., 1.).powi(2) * gains[i] * c[3];
        }
        let y = luma(graded);
        let neutral = [y, y, y, c[3]];
        mix(c, mix(graded, neutral, gray), env)
    });
    let glow = env * t.frac("glow_amount").clamp(0., 1.);
    if glow > 0. {
        let (dx, dy) = angle_dir(t.num("angle"));
        let len = t.frac("length").clamp(0., 1.) * t.hf * 0.15;
        let sigma = t.frac("thickness").clamp(0., 1.) * t.hf * 0.05;
        let mut light = line_frame(&toned, dx * len, dy * len, taps(len), |x, y| (x - dx * len, y - dy * len));
        if sigma > 0. {
            crate::effects::gaussian(&mut light, sigma, sigma, true);
        }
        crate::blend::composite(&mut toned, &light, glow, crate::blend::Blend::Screen);
    }
    toned
}

fn glow(t: &Tx, k: f32) -> Image {
    // Read through missing_value so absent Style selects the original additive treatment.
    let screen = t.num("glow_style") == 1.0;
    let mut base = if screen && k == 1.0 { t.b.clone() } else { t.a.clone().lerp(t.b, k) };
    // Screen peaks around the cut. Changing the dissolve only moves the underlying mix.
    let envelope = if screen { bell(((t.p - 0.3) / 0.4).clamp(0.0, 1.0)) } else { bell(t.p) };
    let gain = t.frac("intensity") * envelope;
    if gain == 0.0 {
        return base;
    }
    let mut light = base.clone();
    let threshold = t.frac("highlights").clamp(0.0, 1.0);
    if threshold > 0.0 {
        // Select by straight colour before diffusion, keeping the halo premultiplied.
        light.px.par_chunks_mut(4096).for_each(|chunk| {
            for c in chunk.as_chunks_mut::<4>().0 {
                let brightness = luma(*c) / c[3].max(1e-6);
                let weight = smoothstep(0.8 * threshold, threshold, brightness);
                for v in c {
                    *v *= weight;
                }
            }
        });
    }
    let sigma = t.px("radius").max(1.0) * 0.5;
    crate::effects::gaussian(&mut light, sigma, sigma, true);
    if screen {
        crate::blend::composite(&mut base, &light, gain, crate::blend::Blend::Screen);
        // Screen blends in display space and clamps its mixed channels. Glow must
        // only add light, even above white. Rebuild the floor from the two inputs
        // rather than keeping another full-resolution copy of the unlit image.
        base.px.par_chunks_mut(4096).zip(t.a.px.par_chunks(4096)).zip(t.b.px.par_chunks(4096)).for_each(|((out, a), b)| {
            for ((value, &a), &b) in out.iter_mut().zip(a).zip(b) {
                let unlit = if k == 1.0 { b } else { a + (b - a) * k };
                *value = value.max(unlit);
            }
        });
        return base;
    }
    let gain = gain * 2.0;
    paint(t.w, t.h, |x, y| {
        let c = base.get(x as usize, y as usize);
        let gl = light.get(x as usize, y as usize);
        [c[0] + gl[0] * gain, c[1] + gl[1] * gain, c[2] + gl[2] * gain, c[3].max(gl[3] * gain.min(1.0))]
    })
}

/// Map each disc sector onto one blade. Prepare both apertures once per frame,
/// retaining the original sample count and the exact circular path for old edits.
fn iris(t: &Tx, radius: f32, samples: usize) -> Vec<(f32, f32)> {
    let mut offsets = disc_offsets(radius, samples);
    let roundness = t.frac("roundness").clamp(0.0, 1.0);
    let fringe = t.frac("fringe").clamp(0.0, 1.0);
    if offsets.is_empty() || (roundness == 1.0 && fringe == 0.0) {
        return offsets;
    }
    let step = 2.0 * PI / t.num("edges").round().clamp(3.0, 10.0);
    let rotation = t.num("rotation").to_radians();
    for (dx, dy) in &mut offsets {
        let r = dx.hypot(*dy);
        // Rays close to the optical axis move towards the rim as fringe increases.
        let extent = r + fringe * ((radius * r).sqrt() - r);
        let angle = dy.atan2(*dx);
        let blade = (angle - rotation) / step;
        let start = rotation + blade.floor() * step;
        let u = blade - blade.floor();
        let (y0, x0) = start.sin_cos();
        let (y1, x1) = (start + step).sin_cos();
        let axis = |a: f32, b: f32, circle: f32| extent * ((a + u * (b - a)) * (1.0 - roundness) + roundness * circle / r);
        *dx = axis(x0, x1, *dx);
        *dy = axis(y0, y1, *dy);
    }
    offsets
}

fn lens_sample(image: &Image, x: f32, y: f32, offsets: &[(f32, f32)], gain: f32) -> [f32; 4] {
    if offsets.is_empty() || gain <= 0.0 {
        return disc_blur_with(image, x, y, offsets);
    }
    let mut total = [0.0; 4];
    let mut highlights = 0.0;
    let bright = |c: [f32; 4]| (luma(c) - 0.5 * c[3]).max(0.0);
    for &(dx, dy) in offsets {
        let sample = image.sample_bilinear_clamped(x + dx, y + dy);
        highlights += bright(sample);
        for i in 0..4 {
            total[i] += sample[i];
        }
    }
    // Boost only highlight contrast lost in the blur. Even fields, including
    // bright ones, contribute nothing. Scale premultiplied RGB without adding opacity.
    let boost = 1.0 + 2.0 * gain * (highlights - bright(total)).max(0.0) / luma(total).max(1e-6);
    for value in &mut total[..3] {
        *value *= boost;
    }
    super::scale4(total, 1.0 / offsets.len() as f32)
}

pub(super) fn apply(id: &str, t: &Tx) -> Option<Image> {
    let p = t.p;
    let (w, h) = (t.wf, t.hf);
    // Only the underlying pictures change timing. The burn and leak still follow the full envelope.
    let k = if matches!(id, "burn_chroma" | "chroma_leak" | "flare" | "glow" | "light_leak") { dissolve(t, p) } else { mid_mix(p) };
    let env = bell(p);
    let mut image = match id {
        "burn_chroma" => {
            let amt = t.frac("amount");
            let hue = p * PI * 2.0;
            let tint = [1.0 + 0.5 * hue.cos(), 1.0 + 0.5 * (hue + 2.1).cos(), 1.0 + 0.5 * (hue + 4.2).cos(), 1.0];
            paint(t.w, t.h, |x, y| {
                let c = base(t, x, y, k);
                let g = amt * env * 1.8;
                let l = luma(c);
                [c[0] * (1.0 + g * tint[0]) + l * g * 0.3, c[1] * (1.0 + g * tint[1]) + l * g * 0.2, c[2] * (1.0 + g * tint[2]) + l * g * 0.1, c[3]]
            })
        }
        "chroma_leak" | "light_leak" => {
            let amt = t.frac("amount");
            let s = t.seed();
            let leak = id == "light_leak";
            // The wash and the shot change have independent clocks. Keep the original
            // full-length curve for older projects and for Chroma Leak.
            let duration = if leak { t.frac("light_duration") } else { 1.0 };
            let light = if duration >= 1.0 {
                env
            } else if duration > 0.0 {
                bell((0.5 + (p - 0.5) / duration).clamp(0.0, 1.0))
            } else {
                0.0
            };
            // Amount controls the coloured light. The spot can separately darken the image.
            let spot = if leak { t.frac("spot_amount").clamp(0.0, 1.0) * light } else { 0.0 };
            let radius = if spot > 0.0 { t.frac("spot_feather") * w.min(h) } else { 0.0 };
            let center = if radius > 0.0 { t.center() } else { (0.0, 0.0) };
            let user = t.color("color");
            let cols: [[f32; 4]; 3] = if leak {
                [user, [user[0], user[1] * 0.8, user[2] * 0.5, 1.0], [1.0, 0.9, 0.7, 1.0]]
            } else {
                [[1.0, 0.15, 0.6, 1.0], [0.1, 0.8, 1.0, 1.0], [1.0, 0.85, 0.1, 1.0]]
            };
            let blobs: Vec<(f32, f32, f32, [f32; 4])> = (0..3)
                .map(|i| {
                    let r0 = hash(i, 1, s);
                    let r1 = hash(i, 2, s);
                    let side = if leak { 0.0 } else { r0 };
                    let cx = w * (side + (r1 - 0.5) * 0.4 + (p - 0.5) * (0.8 + r0));
                    let cy = h * (0.2 + 0.6 * hash(i, 3, s) + (p - 0.5) * (r1 - 0.5));
                    (cx, cy, w.max(h) * (0.25 + 0.25 * hash(i, 4, s)), cols[i as usize])
                })
                .collect();
            paint(t.w, t.h, |x, y| {
                let mut c = base(t, x, y, k);
                for &(cx, cy, r, col) in &blobs {
                    c = add_light(c, col, blob(x, y, cx, cy, r) * amt * light * 0.7);
                }
                if radius > 0.0 {
                    let shade = 1.0 - spot * blob(x, y, center.0, center.1, radius);
                    for component in &mut c[..3] {
                        *component *= shade;
                    }
                }
                c
            })
        }
        "zoom_blur" if t.num("style") == 1. => zoom_motion(t, env, k),
        "cross_zoom" | "zoom_blur" => {
            let (cx, cy) = t.center();
            let st = t.frac("strength");
            let zooms = id == "cross_zoom";
            let za = if zooms { 1.0 + 3.0 * st * ease_in((p / 0.5).min(1.0)) } else { 1.0 + 0.1 * st * ease_in(p) };
            let zb = if zooms { 1.0 + 3.0 * st * (1.0 - ease_out(((p - 0.5) / 0.5).clamp(0.0, 1.0))) } else { 1.0 + 0.1 * st * (1.0 - ease_out(p)) };
            let blur = st * env * 0.6;
            let n = taps(blur * w.max(h) * 0.5);
            let s = |img: &Image, z: f32| zoom_frame(img, cx, cy, blur, n, |x, y| ((x - cx) / z + cx, (y - cy) / z + cy));
            let a = (k < 1.0).then(|| s(t.a, za));
            let b = (k > 0.0).then(|| s(t.b, zb));
            mix_frames(t.w, t.h, a, b, k)
        }
        "directional_blur_transition" => {
            let (dx, dy) = angle_dir(t.num("angle"));
            let len = t.px("blur") * env;
            let n = taps(len * 2.0);
            let shift = len * 0.5;
            let a = (k < 1.0).then(|| line_frame(t.a, dx * len, dy * len, n, |x, y| (x - dx * shift * p, y - dy * shift * p)));
            let b = (k > 0.0).then(|| line_frame(t.b, dx * len, dy * len, n, |x, y| (x + dx * shift * (1.0 - p), y + dy * shift * (1.0 - p))));
            mix_frames(t.w, t.h, a, b, k)
        }
        "flare" => {
            let col = t.color("color");
            let amt = t.frac("amount");
            let flash = t.frac("flash") * amt * env.powi(4);
            let flare = t.frac("flare");
            let halo = t.frac("halo");
            let reflections = t.frac("reflections");
            let fog = t.frac("fog");
            let (dx, dy) = angle_dir(t.num("angle") + 90.0);
            let diag = (w * w + h * h).sqrt();
            let (fx, fy) = (w / 2.0 + dx * diag * (p - 0.5) * 0.9, h / 2.0 + dy * diag * (p - 0.5) * 0.9);
            let unit = h.max(1.0);
            paint(t.w, t.h, |x, y| {
                let c = base(t, x, y, k);
                let (rx, ry) = (x - fx, y - fy);
                // core, wide halo, anamorphic streak along the flare's axis, two ghosts mirrored through the centre
                let along = rx * dx + ry * dy;
                let across = -rx * dy + ry * dx;
                let core = blob(x, y, fx, fy, unit * 0.06) * 3.0 * flare + blob(x, y, fx, fy, unit * 0.35) * 0.6 * halo;
                let streak = (-(across.abs() / (unit * 0.01))).exp() * (-(along.abs() / (diag * 0.35))).exp() * 1.5;
                let (gx, gy) = (w - fx, h - fy);
                let ghost = blob(x, y, gx, gy, unit * 0.08) * 0.4 + blob(x, y, (gx + fx) / 2.0, (gy + fy) / 2.0, unit * 0.05) * 0.3;
                // A broad tinted veil follows the moving light. The brief white wash covers the frame.
                let veil = if fog > 0.0 { fog * blob(x, y, fx, fy, diag * 0.7) } else { 0.0 };
                let lit = add_light(c, col, (core + streak * flare + ghost * reflections + veil) * amt * env);
                if flash > 0.0 { add_light(lit, [1.0; 4], flash) } else { lit }
            })
        }
        "flash" => {
            let col = t.color("color");
            let inten = t.frac("intensity").clamp(0.0, 1.0);
            // Ease the pulse and source change together. Leave the linear case bit-exact for old projects.
            let start = t.frac("ease_in").clamp(0.0, 1.0);
            let end = t.frac("ease_out").clamp(0.0, 1.0);
            let q = if start == 0.0 && end == 0.0 {
                p
            } else {
                filmcraft_project::keyframe::cubic_bezier_y_for_x(start as f64, 0.0, 1.0 - end as f64, 1.0, p as f64) as f32
            };
            let cut = dissolve(t, q);
            let f = inten * (-((q - 0.5) / 0.12).powi(2)).exp() * smoothstep(0.0, 0.2, bell(q));
            paint(t.w, t.h, |x, y| mix(base(t, x, y, cut), col, f))
        }
        "glow" => glow(t, k),
        "lens_blur" => {
            let r = t.px("radius");
            let ra = r * smoothstep(0.0, 0.55, p);
            let rb = r * (1.0 - smoothstep(0.45, 1.0, p));
            let n = ((r * 0.8) as usize).clamp(8, 48);
            let (oa, ob) = (iris(t, ra, n), iris(t, rb, n));
            let gain = t.frac("gain");
            paint(t.w, t.h, |x, y| {
                let a = if k < 1.0 { lens_sample(t.a, x, y, &oa, gain) } else { [0.0; 4] };
                let b = if k > 0.0 { lens_sample(t.b, x, y, &ob, gain) } else { [0.0; 4] };
                mix(a, b, k)
            })
        }
        "light_sweep" if t.num("style") == 1.0 => light_sweep(t),
        "light_sweep" => {
            let (dx, dy) = angle_dir(t.num("angle"));
            let bw = t.px("width").max(2.0);
            let col = t.color("color");
            let amt = t.frac("amount");
            let ends = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(cx, cy): (f32, f32)| cx * dx + cy * dy);
            let lo = ends.iter().copied().fold(f32::INFINITY, f32::min);
            let hi = ends.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let e = lo - bw + p * (hi - lo + 2.0 * bw);
            paint(t.w, t.h, |x, y| {
                let d = x * dx + y * dy - e;
                let c = mix(t.pa(x, y), t.pb(x, y), 1.0 - smoothstep(-bw * 0.3, bw * 0.3, d));
                add_light(c, col, (-(d / (bw * 0.35)).powi(2)).exp() * amt * 2.0)
            })
        }
        "phosphor" if t.num("style") == 1.0 => phosphor(t),
        "phosphor" => {
            let col = t.color("color");
            let decay = t.frac("decay").clamp(0.0, 1.0);
            let kk = smoothstep(0.15, 0.85, p);
            let persist = (1.0 - p).powf(0.5 + 3.0 * decay) * smoothstep(0.0, 0.15, p);
            paint(t.w, t.h, |x, y| {
                let a = t.pa(x, y);
                let c = mix(a, t.pb(x, y), kk);
                let l = perceptual_luma(a).powi(2);
                add_light(c, col, l * persist * 1.5)
            })
        }
        "radial_blur" if t.num("style") == 1.0 => radial_motion(t, env),
        "radial_blur" => {
            let (cx, cy) = t.center();
            let max = t.num("angle").to_radians();
            let ang = max * env;
            let n = taps(ang * w.max(h) * 0.5);
            let (ra, rb) = (max * 0.25 * ease_in(p), -max * 0.25 * (1.0 - ease_out(p)));
            let spun = |img: &Image, r: f32| {
                let (s, c) = (-r).sin_cos();
                spin_frame(img, cx, cy, ang, n, |x, y| {
                    let (ux, uy) = (x - cx, y - cy);
                    (cx + ux * c - uy * s, cy + ux * s + uy * c)
                })
            };
            let a = (k < 1.0).then(|| spun(t.a, ra));
            let b = (k > 0.0).then(|| spun(t.b, rb));
            mix_frames(t.w, t.h, a, b, k)
        }
        "ray" if t.num("style") == 1.0 => ray_wipe(t, env),
        "ray" => {
            let (cx, cy) = t.center();
            let amt = t.frac("amount");
            let len = t.frac("length").clamp(0.0, 1.0);
            let b0 = t.a.clone().lerp(t.b, k);
            let bright = {
                let src = &b0;
                paint(t.w, t.h, |x, y| {
                    let c = src.get(x as usize, y as usize);
                    let l = (perceptual_luma(c) - 0.55).max(0.0) * 2.2;
                    [c[0] * l, c[1] * l, c[2] * l, c[3] * l]
                })
            };
            let n = 24;
            paint(t.w, t.h, |x, y| {
                let c = b0.get(x as usize, y as usize);
                let r = zoom_blur(&bright, x, y, cx, cy, len * 0.9, n);
                let g = amt * env * 3.0;
                [c[0] + r[0] * g, c[1] + r[1] * g, c[2] + r[2] * g, c[3].max(r[3] * g.min(1.0))]
            })
        }
        "solarize" if t.num("style") == 1. => solarize(t, env),
        "solarize" => {
            let amt = t.frac("amount").clamp(0.0, 1.0) * env;
            paint(t.w, t.h, |x, y| {
                let c = base(t, x, y, k);
                let sol = |v: f32| {
                    let g = v.max(0.0).powf(1.0 / 2.2).min(1.0);
                    let s = if g > 0.5 { 1.0 - g } else { g } * 2.0;
                    s.min(1.0).powf(2.2)
                };
                let a = c[3];
                let s = [sol(c[0]) * a, sol(c[1]) * a, sol(c[2]) * a, a];
                mix(c, s, amt)
            })
        }
        "stripe" if matches!(t.num("style"), 1.0 | 2.0) => stripe_lanes(t),
        "stripe" => {
            let n = t.num("stripes").round().clamp(1.0, 64.0);
            let (dx, dy) = angle_dir(t.num("angle") + 90.0);
            let (px_, py_) = (-dy, dx);
            let col = t.color("color");
            let ends = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
            let rng = |f: &dyn Fn(f32, f32) -> f32| {
                let v = ends.map(|(a, b)| f(a, b));
                (v.iter().copied().fold(f32::INFINITY, f32::min), v.iter().copied().fold(f32::NEG_INFINITY, f32::max))
            };
            let (alo, ahi) = rng(&|x, y| x * dx + y * dy);
            let (clo, chi) = rng(&|x, y| x * px_ + y * py_);
            let span = (ahi - alo).max(1.0);
            let bar = span * 0.08;
            paint(t.w, t.h, |x, y| {
                let i = (((x * px_ + y * py_) - clo) / (chi - clo).max(1.0) * n).floor().clamp(0.0, n - 1.0);
                let qi = ((p - 0.4 * i / n) / 0.6).clamp(0.0, 1.0);
                let e = alo - bar + qi * (span + 2.0 * bar);
                let d = x * dx + y * dy - e;
                let c = mix(t.pa(x, y), t.pb(x, y), 1.0 - smoothstep(-1.0, 1.0, d));
                let light = if d >= 0.0 && d < bar { (1.0 - d / bar).powi(2) * smoothstep(0.0, 0.1, qi) * (1.0 - smoothstep(0.9, 1.0, qi)) } else { 0.0 };
                add_light(c, col, light * 1.5)
            })
        }
        _ => return None,
    };
    if matches!(id, "cross_zoom" | "directional_blur_transition") || (matches!(id, "radial_blur" | "zoom_blur") && t.num("style") == 1.) {
        // Up to one stop at the edit. Apply to premultiplied linear RGB after mixing so
        // exposure also works with no blur and leaves opacity and sampling unchanged.
        let stops = t.frac("exposure").clamp(0.0, 1.0) * env;
        if stops > 0.0 {
            let gain = stops.exp2();
            image.px.par_chunks_mut(4096).for_each(|chunk| {
                for pixel in chunk.as_chunks_mut::<4>().0 {
                    pixel[0] *= gain;
                    pixel[1] *= gain;
                    pixel[2] *= gain;
                }
            });
        }
    }
    Some(image)
}
