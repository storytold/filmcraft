//! The effects library.
//!
//! Every effect is an [`EffectSpec`]: a stable id (`ec.blur.gaussian`), its display name and
//! category (the Effects & Presets tree), typed parameters with defaults and UI hints, and a CPU
//! render function. Effect instances on layers are ordinary property groups (see
//! [`instantiate`]), so parameters animate, take expressions and are addressable like any other
//! property.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod analysis_cache;
pub mod audio_fx;
mod blur2;
mod blur3;
pub mod camera_tracker;
mod card3d;
pub mod catalog;
mod channel;
mod channel2;
mod channel3d;
mod color2;
mod color3;
mod color_fx;
pub mod controls;
pub mod crypto_select;
#[cfg(test)]
mod display_names;
mod distort;
mod distort2;
mod distort3;
pub mod distort4;
pub mod face_track;
pub mod fidelity;
mod generate;
mod generate2;
mod generate3;
pub mod gpu_ids;
mod grain_shared;
mod keying;
mod keying2;
pub mod keylight;
mod matte;
#[cfg(test)]
mod tests_4368;

mod file_cache;
pub mod migrate;
mod misc;
pub mod mocha_shape;
mod noise;
mod noise2;
mod noise3;
pub mod object_matte;
mod obsolete;
mod ocio;
pub mod ocio_config;
pub mod paint;
mod perspective;
mod perspective2;
pub mod plugin;
pub mod psim;
pub mod puppet;
pub mod roto;
mod sim;
mod sim2;
mod sim3;
mod stylize2;
mod stylize3;
mod textfx;
mod time_fx;
mod transition;
mod transition2;
pub mod util;
mod utility;
mod utility2;
mod vr;
pub mod warp_stab;

use std::collections::HashMap;
use std::sync::OnceLock;

pub use card3d::{CompLight, CompScene};
pub use channel2::cc_composite_mode;
pub use color_fx::{
    BW_TINT_LUMA, EXPOSURE_LINEAR_GAMMA, HUESAT_CHANNELS, HUESAT_RANGES, LEVELS_CHANNELS, LUMA_601, PHOTO_FILTER_CUSTOM, PHOTO_FILTERS, exposure_settings,
    fill_uses_masks, huesat_ranges_identity, levels_channel_ids, levels_channel_settings, levels_channels_identity, levels_clip,
};
pub use color_fx::{COLORAMA_PRESETS, ColoramaPalette};
pub use color2::{
    Curve, auto_correct_settings, color_link_mode, color_link_sample, equalize_tables, luma_clip_points, manual_shadow_highlight_amounts,
    shadow_highlight_amounts, shadow_highlight_analysis,
};
pub use color3::{OffsetCurve, parse_map, tint_offset};
pub use distort::{transform_grow, transform_matrix_px, transform_shutter};
pub use distort2::{MAGNIFY_MODES, bezier_grid, mesh_grid, parse_mesh, turbulent_amount_px};
pub use distort3::{
    POWER_PIN_SHEET_EPSILON, RESHAPE_POINTS, ReshapeSetup, SmearSetup, cc_smear_pad, power_pin_domain, power_pin_pad, power_pin_partial_padding, reshape_setup,
    smear_setup, warp_inverse_map,
};
pub use distort4::liquify_mesh;
use effectcraft_keyframe::Value;
use effectcraft_project::build::Ids;
use effectcraft_project::{GroupKind, ParamUi, PropGroup, Property};
pub use effectcraft_raster::{AuxChannels, Image};
pub use misc::{
    GLOW_GAIN, GLOW_KNEE, INVERT_ALPHA, INVERT_CHANNELS, drop_shadow_pad, glow_ab_t, glow_operation, glow_sigma, linear_wipe_axis, linear_wipe_sigma,
    radial_wipe_sigma, radial_wipe_wedge, venetian_cover, venetian_origin,
};
pub use sim::particle_state;
pub use sim3::{PgBlit, PgPlan, playground_plan, playground_state};
pub use stylize2::{strobe_on, strobe_seed};
// CPU helpers the GPU kernels share (effectcraft-gpu).
pub use blur2::{CAMERA_LENS_MAX_RADIUS, camera_lens_plain, camera_lens_radius, camera_lens_spans, radial_fast_pad};
pub use generate::{cell_size, four_color_jitter, four_color_softening, gen_mode};
pub use generate2::pattern_kind as cell_pattern_kind;
pub use generate2::{BoltSeg, Contour, Ghost, RadioPlan, Wave, flare_ghosts, flare_style, lightning_segments, radio_plan};
pub use generate3::{
    Coverage, EyedropperSample, MarksPlan, PaintPlan, Seg, eyedropper_color, marks_plan, paint_bucket_region, paint_plan, plan_reads_pixels, poly_segs,
    scribble_style,
};
pub use keying::primary as key_primary;
pub use noise::{GrainLook, MEDIAN_MAX_RADIUS};
pub use textfx::{BoltPlan, TextLook, TextPass, bolt_plan, glyph_strokes, text_passes};
pub use transition::{GridWipe, max_corner_dist, place_layer};
pub use vr::eyes as vr_eyes;
// effectcraft-gpu fx_noise.
pub use generate::LATTICE_COORDINATE_MAX;
pub use keying2::{InnerOuterPlan, inner_outer_plan};
pub use noise::remove_grain_level;
pub use noise3::{FractalGpu, NOISE_CELL, OCTAVE_SCALE_MAX, fractal_gpu, noise_offset_px, sub_scaling_ratio};
pub use stylize3::{BumpLight, HexTile, block_reveal_passes, block_reveal_size, bump_layer_id};
pub use textfx::{TextLayer, text_layer};
pub use time_fx::{PixelMotion, TimewarpPlan, TwStep, pmb_plan, posterized_time, time_frames, timewarp_crop, timewarp_plan};
// effectcraft-gpu fx_tone.
pub use ocio::color_stabilizer_maps;
// GPU effects, part B (3D Channel, Immersive Video, colour management, simulation render passes).
pub use channel3d::{
    CRYPTO_LAYERS, CryptoOutput, CryptoPlane, EXTRACTOR_COPY, MATTE_ONLY_IN_ALPHA, aux_need, aux_needs, aux_point, crypto_aux_image, crypto_box_scale,
    crypto_layer_choices, crypto_layer_menu, crypto_layer_name, crypto_layer_named, crypto_plane, extractor_aux_channel, extractor_own_channel, id_color,
    is_extractor_copy, matte_only_px, pixel_margin, reads_aux, selection_hashes,
};
pub use file_cache::{check_lut_files, lut_generation};
pub use ocio::{ColorOp, Straight, Tf, color_program};
pub use sim::{Acc, Blob, Bubble, Post, Shape, Sprite, SpritePlan, Tint, bubble_list, bubble_sample_bounds, drizzle_drops, mercury_blobs, sprite_plan};
pub use sim2::{
    CausticsSetup, FoamDisc, FoamEnv, FoamPlan, Piece, PiecePlan, PieceTex, PixelPlan, WavePlan, Waves, caustics_setup, foam_full_plan, piece_plan, pixel_plan,
    wave_world_plan,
};
pub use utility::{Lut, cineon_gamma, cineon_gamma_scale, load_lut, lut_file, lut_files, lut_params};
pub use vr::{
    Proj as VrProjection, converter_projections as vr_converter_projections, cpu_only as vr_cpu_only, equi_dir as vr_equi_dir, rotation as vr_rotation,
};

/// Effect categories in Effects & Presets order.
pub const CATEGORIES: &[&str] = &[
    "3D Channel",
    "Audio",
    "Blur & Sharpen",
    "Channel",
    "Color Correction",
    "Distort",
    "Expression Controls",
    "Generate",
    "Immersive Video",
    "Keying",
    "Matte",
    "Noise & Grain",
    "Obsolete",
    "Paint",
    "Perspective",
    "Simulation",
    "Stylize",
    "Text",
    "Time",
    "Transition",
    "Utility",
];

pub struct ParamSpec {
    /// Point defaults are fractions of the layer size (0.5, 0.5 = layer centre).
    pub id: &'static str,
    pub name: &'static str,
    pub default: Value,
    pub ui: ParamUi,
}

/// Parameter values evaluated at the current time.
#[derive(Clone, Debug, Default)]
pub struct Params {
    pub values: HashMap<String, Value>,
}

impl Params {
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.values.get(id)
    }
    pub fn f(&self, id: &str) -> f64 {
        self.values.get(id).map(Value::as_f64).unwrap_or(0.0)
    }
    pub fn v2(&self, id: &str) -> [f64; 2] {
        self.values.get(id).map(Value::as_vec2).unwrap_or([0.0; 2])
    }
    pub fn color(&self, id: &str) -> [f32; 4] {
        self.values.get(id).map(Value::as_color).unwrap_or([1.0; 4])
    }
    pub fn b(&self, id: &str) -> bool {
        self.values.get(id).map(Value::as_bool).unwrap_or(false)
    }
    pub fn e(&self, id: &str) -> u32 {
        self.values.get(id).map(Value::as_enum).unwrap_or(0)
    }
    /// String parameter (`Value::Str`), empty when missing or of another kind.
    pub fn s(&self, id: &str) -> &str {
        match self.values.get(id) {
            Some(Value::Str(s)) => s,
            _ => "",
        }
    }
    /// Key prefixes (`{prefix}#1/`, `{prefix}#2/`, …) of the nested groups flattened under
    /// `prefix` by [`flatten_params`], in order.
    pub fn groups(&self, prefix: &str) -> Vec<String> {
        let mut out = vec![];
        for i in 1.. {
            let pre = format!("{prefix}#{i}/");
            if !self.values.contains_key(&format!("{pre}@match")) {
                break;
            }
            out.push(pre);
        }
        out
    }
    /// The first nested group under `prefix` with match id `m`.
    pub fn group(&self, prefix: &str, m: &str) -> Option<String> {
        self.groups(prefix).into_iter().find(|g| self.s(&format!("{g}@match")) == m)
    }
}

/// Evaluate an effect instance's parameters, including nested groups (Paint strokes, Puppet
/// meshes and pins). Direct properties keep their match id as the key. The `i`-th child group
/// (1-based, counting groups only) of a group with key prefix `pre` gets the prefix
/// `{pre}#{i}/`, its properties `{pre}#{i}/{match}`, and metadata keys `@match`, `@name`
/// (`Value::Str`), `@enabled` (`Value::Bool`) and `@uid` (`Value::Scalar`). Nested properties
/// are also keyed by their match path (`group/sub/param`, the first group with each match id),
/// which is how effects with twirl-down groups declare and read them.
pub fn flatten_params(g: &PropGroup, eval: &mut dyn FnMut(&Property) -> Value) -> Params {
    let helper = match &g.kind {
        GroupKind::Effect { effect }
            if !effect.starts_with("ec.") && g.props().any(|p| matches!(p.ui, ParamUi::Hidden) && matches!(p.value, Value::Enum(_))) =>
        {
            plugin::find_spec(effect)
        }
        _ => None,
    };
    fn walk(g: &PropGroup, pre: &str, mpre: &str, eval: &mut dyn FnMut(&Property) -> Value, out: &mut HashMap<String, Value>, helper: Option<&EffectSpec>) {
        let mut gi = 0;
        for c in &g.children {
            match c {
                effectcraft_project::Node::Prop(p) => {
                    // A returning popup without its original labels stays hidden. Omit the
                    // old index so the helper uses its declared default instead.
                    if matches!(p.ui, ParamUi::Hidden)
                        && helper.is_some_and(|s| s.params.iter().any(|ps| ps.id == p.match_id && matches!(ps.ui, ParamUi::Popup { .. })))
                    {
                        continue;
                    }
                    let v = eval(p);
                    if !mpre.is_empty() {
                        out.entry(format!("{mpre}{}", p.match_id)).or_insert_with(|| v.clone());
                    }
                    out.insert(format!("{pre}{}", p.match_id), v);
                }
                effectcraft_project::Node::Group(sg) => {
                    gi += 1;
                    let sp = format!("{pre}#{gi}/");
                    out.insert(format!("{sp}@match"), Value::Str(sg.match_id.clone()));
                    out.insert(format!("{sp}@name"), Value::Str(sg.name.clone()));
                    out.insert(format!("{sp}@enabled"), Value::Bool(sg.enabled));
                    out.insert(format!("{sp}@uid"), Value::Scalar(sg.uid as f64));
                    walk(sg, &sp, &format!("{mpre}{}/", sg.match_id), eval, out, None);
                }
            }
        }
    }
    let mut values = HashMap::new();
    walk(g, "", "", eval, &mut values, helper);
    Params { values }
}

/// The warning shown with effect instance `g` (Effect Controls, `effect.warning`), its
/// parameters evaluated by `eval`: settings it can't render as asked, such as an OCIO config it
/// can't read or transforms it passes through, or a Particle Playground grid drawn coarser than
/// its Particles Across / Down. `None` when it renders as asked.
pub fn warning(g: &PropGroup, eval: &mut dyn FnMut(&Property) -> Value) -> Option<String> {
    let GroupKind::Effect { effect } = &g.kind else { return None };
    // Only the effects that can warn evaluate their parameters.
    if ocio::CUSTOM_CONFIG_FX.contains(&effect.as_str()) {
        ocio::warning(effect, &flatten_params(g, eval))
    } else if effect == "ec.sim.particleplayground" {
        sim3::grid_warning(&flatten_params(g, eval))
    } else {
        None
    }
}

/// A layer image in flight: point `p` sits at pixel `p * scale + offset`. Points are in layer
/// space, or in effect space while the layer's effects run (see [`Buf::rebase`]).
#[derive(Clone, Debug, Default)]
pub struct Buf {
    pub img: Image,
    pub offset: [f64; 2],
    pub scale: f64,
}

impl Buf {
    pub fn to_px(&self, p: [f64; 2]) -> (f64, f64) {
        (p[0] * self.scale + self.offset[0], p[1] * self.scale + self.offset[1])
    }
    /// Grow the buffer so it covers a `size`-layer-pixel region starting at its offset (see
    /// [`cover_plan`]): the whole layer rectangle a sized source's buffer already is. Content
    /// keeps its place; the new area is transparent. No-op when the buffer already covers it.
    pub fn cover(&mut self, size: [f64; 2]) {
        let Some((dx, dy, w, h)) = cover_plan(self.offset, self.scale, size, self.img.width, self.img.height) else { return };
        let src = std::mem::replace(&mut self.img, Image::new(w, h));
        let (sw, sh) = (src.width as usize, src.height as usize);
        for y in 0..sh {
            let s = y * sw;
            let d = (y + dy as usize) * w as usize + dx as usize;
            self.img.data[d..d + sw].copy_from_slice(&src.data[s..s + sw]);
        }
        self.offset[0] += dx as f64;
        self.offset[1] += dy as f64;
    }
    /// Measure from `origin` (in the current coordinates): a point `p` becomes `p − origin`.
    /// Moves between layer space and effect space (the renderer's `effect_bounds`).
    pub fn rebase(&mut self, origin: [f64; 2]) {
        self.offset[0] += origin[0] * self.scale;
        self.offset[1] += origin[1] * self.scale;
    }
    /// Grow by transparent pixels: `sides` = left, top, right, bottom. Content keeps its place.
    pub fn pad_sides(&mut self, sides: [u32; 4]) {
        let [l, t, r, b] = sides;
        if l == 0 && t == 0 && r == 0 && b == 0 {
            return;
        }
        let (Some(w), Some(h)) = (self.img.width.checked_add(l).and_then(|v| v.checked_add(r)), self.img.height.checked_add(t).and_then(|v| v.checked_add(b)))
        else {
            return;
        };
        let mut out = Image::new(w, h);
        let (sw, ow) = (self.img.width as usize, w as usize);
        for y in 0..self.img.height as usize {
            let at = (y + t as usize) * ow + l as usize;
            let (Some(src), Some(dst)) = (self.img.data.get(y * sw..(y + 1) * sw), out.data.get_mut(at..at + sw)) else { continue };
            dst.copy_from_slice(src);
        }
        self.img = out;
        self.offset[0] += l as f64;
        self.offset[1] += t as f64;
    }
    /// Grow by `left` and `top` transparent pixels on those sides only.
    pub fn grow_left_top(&mut self, left: u32, top: u32) {
        self.pad_sides([left, top, 0, 0]);
    }
    /// Give the buffer the pixel-grid phase (modulo [`GRID_ALIGN`]) that [`Buf::cover`] of
    /// `size` would, by growing left/top only ([`align_plan`]). A downscaled layer is resampled
    /// through a pyramid whose 2x2 blocks follow the buffer's grid, so a buffer that starts at
    /// its content's corner instead of the cover's resamples to different pixels (#1205).
    pub fn align(&mut self, size: [f64; 2]) {
        if let Some((l, t)) = align_plan(self.offset, self.scale, size, self.img.width, self.img.height) {
            self.grow_left_top(l, t);
        }
    }
    /// Grow by `pad` transparent pixels on every side, within [`pad_within_budget`] and as
    /// clamped by [`Image::effective_pad`].
    pub fn pad(&mut self, pad: u32) {
        let eff = self.img.effective_pad(pad_within_budget(self.img.width, self.img.height, pad));
        if eff == 0 {
            return;
        }
        self.img = self.img.padded(eff);
        self.offset[0] += eff as f64;
        self.offset[1] += eff as f64;
    }
}

/// The most pixels a `w` × `h` effect buffer may grow to: 16 Mpx (256 MiB of f32 RGBA) or four
/// times its own area, whichever is larger. Shared by every effect that grows its buffer.
fn pixel_budget(w: f64, h: f64) -> f64 {
    const MIN_BUDGET: f64 = 16_777_216.0;
    MIN_BUDGET.max(4.0 * w * h)
}

/// `pad` on every side of a `w` × `h` effect buffer, cut so the padded buffer stays within
/// [`pixel_budget`]: a small layer far from an effect's centre can't ask for gigabytes (#2261).
/// Shared with the GPU path.
pub fn pad_within_budget(w: u32, h: u32, pad: u32) -> u32 {
    let (w, h) = (f64::from(w), f64::from(h));
    let budget = pixel_budget(w, h);
    if (w + 2.0 * f64::from(pad)) * (h + 2.0 * f64::from(pad)) <= budget {
        return pad;
    }
    // (w + 2p)(h + 2p) = budget, solved for p.
    let p = (((w - h).powi(2) + 4.0 * budget).sqrt() - (w + h)) / 4.0;
    (p.floor().max(0.0) as u32).min(pad)
}

/// The most pixels on a side that [`grow_sides`] grows a buffer to.
const MAX_GROWN_SIDE: f64 = 16384.0;

/// The transparent pixels to add (left, top, right, bottom; for [`Buf::pad_sides`]) so a
/// `width` × `height` buffer also spans the pixel box `lo`..`hi`, in the buffer's own coordinates.
/// When the full growth would pass [`MAX_GROWN_SIDE`] or the [`pixel_budget`], every side is cut
/// by the same factor instead of giving up, so the picture shrinks smoothly rather than popping.
/// `None` when the buffer already spans the box, or the box is not finite.
pub fn grow_sides(lo: [f64; 2], hi: [f64; 2], width: u32, height: u32) -> Option<[u32; 4]> {
    if !lo.iter().chain(hi.iter()).all(|v| v.is_finite()) {
        return None;
    }
    let (w, h) = (f64::from(width), f64::from(height));
    let want = |v: f64| v.clamp(0.0, MAX_GROWN_SIDE);
    let [l, t] = [want(-lo[0].floor()), want(-lo[1].floor())];
    let [r, b] = [want(hi[0].ceil() - w), want(hi[1].ceil() - h)];
    let (sx, sy) = (l + r, t + b);
    if sx == 0.0 && sy == 0.0 {
        return None;
    }
    let mut f = 1.0_f64;
    if sx > 0.0 {
        f = f.min((MAX_GROWN_SIDE - w).max(0.0) / sx);
    }
    if sy > 0.0 {
        f = f.min((MAX_GROWN_SIDE - h).max(0.0) / sy);
    }
    let budget = pixel_budget(w, h);
    if (w + sx * f) * (h + sy * f) > budget {
        // (w + sx·f)(h + sy·f) = budget, solved for f.
        let (a, bq, c) = (sx * sy, w * sy + h * sx, w * h - budget);
        let q = if a > 0.0 { (-bq + (bq * bq - 4.0 * a * c).max(0.0).sqrt()) / (2.0 * a) } else { -c / bq };
        f = f.min(q);
    }
    let f = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
    let sides = [l, t, r, b].map(|v| (v * f).floor() as u32);
    sides.iter().any(|&v| v != 0).then_some(sides)
}

/// Edge Tile Repeat's expansions `[left, right, up, down]` (pixels, not negative) for a `w` × `h`
/// layer, cut by one factor so the grown image stays within [`MAX_GROWN_SIDE`] a side and the
/// [`pixel_budget`] in all while keeping the requested proportions (#5020). Unchanged when they
/// already fit. Shared with the GPU path so both render the same size.
///
/// `w`, `h` and the expansions are in buffer pixels at render `scale`. Up to scale 1 the factor
/// is worked out in layer units (all divided by `scale`), so a reduced-resolution preview is cut
/// exactly as much as the full render. Above scale 1 (an output render at up to 400 %) the
/// limits apply to the buffer pixels themselves, so the allocated image never passes
/// [`MAX_GROWN_SIDE`] a side or the budget. The result is in buffer pixels. The factor is solved
/// in two steps, the side limit first and then the budget on the side-capped growth, so it stays finite
/// however large the request is. A request that is not finite gives no growth.
pub fn repetile_growth(w: f64, h: f64, scale: f64, [l, r, u, d]: [f64; 4]) -> [f64; 4] {
    if ![l, r, u, d].iter().all(|v| v.is_finite()) {
        return [0.0; 4];
    }
    // Layer units below scale 1; buffer pixels above it, where an output render's buffer is
    // bigger than the layer and is what gets allocated.
    let s = if scale.is_finite() && scale > 0.0 { scale.min(1.0) } else { 1.0 };
    let (w, h) = (w / s, h / s);
    // Half the per-axis sums, so a huge pair of values doesn't overflow while adding.
    let (hx, hy) = ((l * 0.5 + r * 0.5) / s, (u * 0.5 + d * 0.5) / s);
    let mut f = 1.0_f64;
    if hx > 0.0 {
        f = f.min(0.5 * (MAX_GROWN_SIDE - w).max(0.0) / hx);
    }
    if hy > 0.0 {
        f = f.min(0.5 * (MAX_GROWN_SIDE - h).max(0.0) / hy);
    }
    // The growth that is left after the side limit: at most MAX_GROWN_SIDE per axis.
    let (gx, gy) = (hx * f * 2.0, hy * f * 2.0);
    let budget = pixel_budget(w, h);
    if (w + gx) * (h + gy) > budget {
        // (w + gx·g)(h + gy·g) = budget, solved for g with the root that doesn't cancel:
        // a·g² + bq·g + c = 0 with c < 0, so g = -2c / (bq + √(bq² - 4ac)).
        let (a, bq, c) = (gx * gy, w * gy + h * gx, w * h - budget);
        let g = -2.0 * c / (bq + (bq * bq - 4.0 * a * c).max(0.0).sqrt());
        f *= g.clamp(0.0, 1.0);
    }
    [l, r, u, d].map(|v| if f.is_finite() && f > 0.0 { v * f } else { 0.0 })
}

/// The pixel box (min, max) enclosing the four points of a quad.
pub fn quad_bounds(q: &[[f64; 2]; 4]) -> ([f64; 2], [f64; 2]) {
    let f = |i: usize, init: f64, g: fn(f64, f64) -> f64| q.iter().fold(init, |a, p| g(a, p[i]));
    ([f(0, f64::INFINITY, f64::min), f(1, f64::INFINITY, f64::min)], [f(0, f64::NEG_INFINITY, f64::max), f(1, f64::NEG_INFINITY, f64::max)])
}

/// Motion Tile's output frame for a buffer with layer origin `offset` (pixels) at `scale`:
/// `(width, height, offset)`. Output Width / Height grow (or crop) the layer rectangle about its
/// centre, on adjustment layers too, where the rectangle is the comp's and starts at the comp
/// origin in the buffer below (After Effects; a Transform after it brings the tiles into view,
/// #1727). An adjustment at 100 % keeps the buffer it was given; one whose frame would pass
/// 16 384 pixels a side does too.
pub fn motion_tile_frame(ctx: &EffectCtx, offset: [f64; 2], size: (u32, u32), scale: f64) -> (u32, u32, [f64; 2]) {
    let (lw, lh) = (ctx.layer_size[0], ctx.layer_size[1]);
    let (pw, ph) = (ctx.params.f("outputWidth"), ctx.params.f("outputHeight"));
    let ow = (lw * pw / 100.0).max(1.0 / scale);
    let oh = (lh * ph / 100.0).max(1.0 / scale);
    let (nw, nh) = ((ow * scale).round().max(1.0), (oh * scale).round().max(1.0));
    let grow = [(ow - lw) * 0.5 * scale, (oh - lh) * 0.5 * scale];
    if !ctx.adjustment {
        return (nw as u32, nh as u32, grow);
    }
    // The grown rectangle's top-left in the buffer below, on whole pixels so the result lines
    // up with the comp again when the stack ends.
    let (x0, y0) = ((offset[0] - grow[0]).round(), (offset[1] - grow[1]).round());
    let fits = [x0, y0, nw, nh].iter().all(|v| v.is_finite()) && nw <= 16384.0 && nh <= 16384.0;
    if (pw == 100.0 && ph == 100.0) || !fits {
        return (size.0, size.1, offset);
    }
    (nw as u32, nh as u32, [offset[0] - x0, offset[1] - y0])
}

/// The rectangle `[x0, y0, x1, y1]` a `width`×`height` buffer with `offset` and `scale` covers,
/// in the coordinates it is measured in (see [`Buf`]).
pub fn buffer_extent(offset: [f64; 2], scale: f64, width: u32, height: u32) -> [f64; 4] {
    let at = |px: f64, origin: f64| (px - origin) / scale.max(1e-9);
    [at(0.0, offset[0]), at(0.0, offset[1]), at(f64::from(width), offset[0]), at(f64::from(height), offset[1])]
}

/// Where an adjustment stack's result (comp origin at `offset`, `size` pixels) lies on the canvas
/// it came from (comp origin at `canvas_offset`): the result pixel at canvas pixel (0, 0).
/// `None` when it already is the canvas, frame for frame.
pub fn adjustment_crop(offset: [f64; 2], canvas_offset: [f64; 2], size: (u32, u32), canvas: (u32, u32)) -> Option<(i64, i64)> {
    let (dx, dy) = ((offset[0] - canvas_offset[0]).round(), (offset[1] - canvas_offset[1]).round());
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0 && size == canvas) {
        return None;
    }
    Some((dx as i64, dy as i64))
}

/// Effects that grow their own buffer by what they need (blur and glow margins, Repeat Edge
/// Pixels through [`Buf::cover`], displacement through [`cover_pad`]): a stack of only these
/// skips the renderer's cover of the whole layer rectangle (#1205).
/// Drop Shadow also pads by its distance and softness on both CPU and GPU: covering the
/// layer rectangle first only inflates working images on highly scaled text and shapes (#3357).
pub const SKIPS_COVER: &[&str] = &["ec.blur.gaussian", "ec.blur.fastbox", "ec.stylize.glow", "ec.distort.turbulentdisplace", "ec.perspective.dropshadow"];

/// The grid phase [`Buf::align`] keeps and the step [`cover_pad`] grows in: covers the levels
/// of the resampling pyramid used for downscaled layers.
pub const GRID_ALIGN: u32 = 64;

/// Left/top growth giving a buffer [`cover_plan`]'s grid phase modulo [`GRID_ALIGN`]; `None`
/// when there is nothing to add.
pub fn align_plan(offset: [f64; 2], scale: f64, size: [f64; 2], width: u32, height: u32) -> Option<(u32, u32)> {
    let (dx, dy, _, _) = cover_plan(offset, scale, size, width, height)?;
    let (l, t) = (dx % GRID_ALIGN, dy % GRID_ALIGN);
    (l != 0 || t != 0).then_some((l, t))
}

/// Padding for an effect that moves pixels up to `want` past the content (not an adjustment
/// layer): `want`, capped at what reaches the layer rectangle, in whole [`GRID_ALIGN`] steps so
/// the grid phase stays. 0 once the buffer covers the layer.
pub fn cover_pad(ctx: &EffectCtx, size: [u32; 2], offset: [f64; 2], scale: f64, want: u32) -> u32 {
    if ctx.adjustment {
        return 0;
    }
    want.min(util::layer_cover_pad(ctx, size, offset, scale)).div_ceil(GRID_ALIGN) * GRID_ALIGN
}

/// Where [`Buf::cover`] would take a buffer: shift its pixels by `(dx, dy)` and resize it to
/// `width` × `height` so it spans the `size`-layer-pixel region that starts at its offset — the
/// whole layer rectangle, which a sized source's buffer already is. `None` when the buffer
/// already covers that region unchanged (footage, solids, the comp below an adjustment).
pub fn cover_plan(offset: [f64; 2], scale: f64, size: [f64; 2], width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    if scale <= 0.0 || !scale.is_finite() || !offset[0].is_finite() || !offset[1].is_finite() || !size[0].is_finite() || !size[1].is_finite() {
        return None;
    }
    // Region and content, both as pixel ranges in the buffer's own coordinates.
    let (rw, rh) = (offset[0] + (size[0] * scale).ceil(), offset[1] + (size[1] * scale).ceil());
    let (lo_x, lo_y) = (offset[0].min(0.0).floor(), offset[1].min(0.0).floor());
    let (hi_x, hi_y) = (rw.max(width as f64).ceil(), rh.max(height as f64).ceil());
    let (nw_f, nh_f) = (hi_x - lo_x, hi_y - lo_y);
    if !(nw_f <= 16384.0 && nh_f <= 16384.0) {
        return None;
    }
    let (dx, dy) = ((-lo_x) as u32, (-lo_y) as u32);
    let (nw, nh) = (nw_f.round().max(1.0) as u32, nh_f.round().max(1.0) as u32);
    (dx != 0 || dy != 0 || nw != width || nh != height).then_some((dx, dy, nw, nh))
}

/// A layer mask at the current time, flattened to a polyline in layer coordinates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaskShape {
    pub name: String,
    pub points: Vec<[f64; 2]>,
    pub closed: bool,
    pub inverted: bool,
}

/// Pixels of another layer referenced by a layer parameter: its buffer (layer space, see
/// [`Buf`]) and its source size in layer pixels.
#[derive(Clone, Debug, Default)]
pub struct LayerPixels {
    pub buf: Buf,
    pub size: [f64; 2],
}

/// Services the renderer offers effects that look beyond their own pixels.
pub trait EffectHost: Sync {
    /// A saved Object Matte cannot be used at this time, so the effect renders a live matte.
    fn note_object_matte_mismatch(&self) {}

    /// Pixels entering the effect stack, in effect space, before any effects. For an
    /// adjustment layer this is the composition below it, in the effect working space.
    fn original(&self) -> Option<&Buf> {
        None
    }

    /// Layer `id` of the same composition at the current comp time. `masks_and_effects`
    /// selects "Effects & Masks" over "Source". `None` for missing/recursive references; own Source reads are supported.
    fn layer(&self, id: u64, masks_and_effects: bool) -> Option<LayerPixels>;
    /// `frames` stereo sample frames (interleaved L R …) of layer `id`'s audio starting at comp
    /// time `start` seconds, at `rate` Hz. `None` when the layer has no audio.
    fn audio(&self, id: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>>;
    /// Layer `id` with its masks but none of its effects (a layer parameter's "Masks" choice).
    /// Defaults to the plain source.
    fn layer_masks(&self, id: u64) -> Option<LayerPixels> {
        self.layer(id, false)
    }
    /// [`EffectHost::layer`] / [`EffectHost::layer_masks`] (`mode` as in a layer parameter's
    /// source menu: 0 Source, 1 Masks, 2 Effects & Masks) for an effect that samples the result
    /// only at the points of its own buffer. `within` is that buffer's rectangle in effect space
    /// (see [`buffer_extent`]): a host that has to reproject the layer can leave out the rest.
    fn layer_within(&self, id: u64, mode: u32, _within: [f64; 4]) -> Option<LayerPixels> {
        match mode {
            0 => self.layer(id, false),
            1 => self.layer_masks(id),
            _ => self.layer(id, true),
        }
    }
    /// The effect's own layer at another **layer time** `layer_time` (seconds): its source with
    /// masks applied, followed by the first `effects` effects of its stack (0 = none; the host
    /// never goes past the effect being rendered). `None` when unavailable (no host, recursion
    /// limit, adjustment layers). Time effects use this to read neighbouring frames.
    fn self_at(&self, _layer_time: f64, _effects: usize) -> Option<Buf> {
        None
    }
    /// Layer `id` of the same composition at comp time `comp_time` (seconds), like
    /// [`EffectHost::layer`] but at another time.
    fn layer_at(&self, _id: u64, _comp_time: f64, _masks_and_effects: bool) -> Option<LayerPixels> {
        None
    }
    /// The unmasked source at another comp time (unlike the legacy `layer_at(false)` path).
    fn layer_source_at(&self, _id: u64, _comp_time: f64) -> Option<LayerPixels> {
        None
    }
    /// Map this effect layer's time in seconds to composition time, when the host knows it.
    fn comp_time_at_layer(&self, _layer_time: f64) -> Option<f64> {
        None
    }
    /// Map a composition time to this effect layer's time in seconds (the inverse of
    /// [`EffectHost::comp_time_at_layer`]), when the host knows it.
    fn layer_time_at_comp(&self, _comp_time: f64) -> Option<f64> {
        None
    }
    /// Layer `id` with its masks but none of its effects at comp time `comp_time` (seconds):
    /// [`EffectHost::layer_masks`] at another time. `None` when unavailable.
    fn layer_masks_at(&self, _id: u64, _comp_time: f64) -> Option<LayerPixels> {
        None
    }
    /// Auxiliary 3D channels (depth, object / material IDs, normals, Cryptomatte, any named
    /// EXR channel) of the effect's own layer source at the current time, in layer space (see
    /// [`AuxChannels`]). `None` when the source has none (the 3D Channel effects then pass the
    /// layer through).
    fn aux(&self) -> Option<std::sync::Arc<AuxChannels>> {
        None
    }
    /// The composition's camera and first light relative to the effect's layer (Card
    /// Dance / Shatter / Card Wipe's Comp Camera and First Comp Light). `None` when unknown.
    fn comp_scene(&self) -> Option<CompScene> {
        None
    }
    /// The running effect's own parameters evaluated at another **layer time** (Radio Waves'
    /// Parameters Are Set At: Birth). `None` when unavailable.
    fn params_at(&self, _layer_time: f64) -> Option<Params> {
        None
    }
    /// Stored keyframe times in layer seconds for a parameter of the current effect.
    fn param_key_times(&self, _id: &str) -> Vec<f64> {
        Vec::new()
    }
    /// Parameter `id` (a [`flatten_params`] id such as `birthRate`) of effect `effect_index` in
    /// the layer's stack (the running effect's [`EffectEnv::effect_index`]) at another **layer
    /// time**: stepped particle systems sample their Birth Rate (#1373) and producer position
    /// at every step they simulate. `None` when unavailable.
    fn param_at(&self, _effect_index: usize, _id: &str, _layer_time: f64) -> Option<Value> {
        None
    }
    /// Parameter `id` of effect `effect_index` has one value at every time (no keyframes, no
    /// expression), so sampling it over time can be skipped. `false` when unknown.
    fn param_is_static(&self, _effect_index: usize, _id: &str) -> bool {
        false
    }
    /// A particle simulation backend (GPU particles; see [`psim`]). `None` = simulate on the
    /// CPU.
    fn particles(&self) -> Option<&dyn psim::ParticleSim> {
        None
    }
}

/// Extra context the renderer may supply (all optional; `Default` is "nothing known").
#[derive(Clone, Copy, Default)]
pub struct EffectEnv<'a> {
    /// The layer's masks (enabled ones, top to bottom).
    pub masks: &'a [MaskShape],
    pub host: Option<&'a dyn EffectHost>,
    /// Composition time in seconds.
    pub comp_time: f64,
    /// Composition frame rate (0 when unknown).
    pub frame_rate: f64,
    /// Index of the running effect in its layer's stack (for [`EffectHost::self_at`]).
    pub effect_index: usize,
    /// The project's working colour space (`None` = unmanaged, treated as sRGB).
    pub working_space: Option<effectcraft_color::ColorSpace>,
    /// Working-space pixels are linear light (Linearize Working Space).
    pub working_linear: bool,
    /// Encode linear color written as RGB by effects that read raw auxiliary planes. None for a
    /// linear working buffer or an effect invoked without a colour pipeline.
    pub linear_aux_encoding: Option<effectcraft_color::ColorSpace>,
    /// The project works in 32 bpc float (Levels' "Off for 32 bpc Color" clips only below it).
    pub float_depth: bool,
    /// The composition's shutter (angle and phase in degrees, samples per frame) when both the
    /// comp's and the layer's motion blur switches are on (Transform's Use Composition's
    /// Shutter Angle).
    pub shutter: Option<(f64, f64, u32)>,
    /// The layer's source time range in **layer time** seconds as (first, end): the layer time of
    /// the first source frame and the time just past the last one (so the source lasts
    /// `end - first` seconds and its last frame starts one frame before `end`). `None` when the
    /// source has no duration (stills, solids, text, shapes) or the renderer does not know it.
    /// Retimers clamp their source requests to it.
    pub layer_span: Option<(f64, f64)>,
}

/// What an effect gets to render with.
pub struct EffectCtx<'a> {
    pub params: &'a Params,
    /// Layer time in seconds.
    pub time: f64,
    /// Layer source size in layer pixels (the effect's "layer bounds").
    pub layer_size: [f64; 2],
    /// Instance seed (stable per effect instance).
    pub seed: u32,
    /// Rendering for an adjustment layer (operating on the comp below).
    pub adjustment: bool,
    /// Masks, other layers, audio, comp timing.
    pub env: EffectEnv<'a>,
}

impl EffectCtx<'_> {
    /// The layer chosen in layer parameter `id`, via the host.
    /// `masks_and_effects` is the effect's built-in choice, used when the instance has no
    /// source companion parameter (see [`layer_source_id`]).
    pub fn layer_param(&self, id: &str, masks_and_effects: bool) -> Option<LayerPixels> {
        self.layer_param_selection(id, masks_and_effects).and_then(|selection| self.read_layer_param(selection))
    }

    /// [`EffectCtx::layer_param`] for an effect that samples the layer only at the points of its
    /// own buffer, whose rectangle is `within` (see [`EffectHost::layer_within`]).
    pub fn layer_param_within(&self, id: &str, masks_and_effects: bool, within: [f64; 4]) -> Option<LayerPixels> {
        self.layer_param_selection(id, masks_and_effects).and_then(|(lid, mode)| self.env.host?.layer_within(lid, mode, within))
    }

    fn layer_param_selection(&self, id: &str, masks_and_effects: bool) -> Option<(u64, u32)> {
        let lid = self.params.get(id)?.as_layer()?;
        let mode = self.params.get(&layer_source_id(id)).map(Value::as_enum).unwrap_or(if masks_and_effects { 2 } else { 0 });
        Some((lid, mode.min(2)))
    }

    fn read_layer_param(&self, (lid, mode): (u64, u32)) -> Option<LayerPixels> {
        let host = self.env.host?;
        match mode {
            0 => host.layer(lid, false),
            1 => host.layer_masks(lid),
            _ => host.layer(lid, true),
        }
    }
    /// Frame rate for frame-based maths (comp rate, else 30).
    pub fn fps(&self) -> f64 {
        if self.env.frame_rate > 0.0 { self.env.frame_rate } else { 30.0 }
    }
}

pub type RenderFn = fn(&EffectCtx, Buf) -> Buf;

pub struct EffectSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub params: Vec<ParamSpec>,
    pub render: RenderFn,
    /// Implemented on the GPU path too (shown with a badge).
    pub gpu: bool,
    /// Supports 32 bpc float (badge).
    pub float: bool,
}

impl EffectSpec {
    /// True when this effect grows its own buffer (blur/glow margins, Repeat Edge
    /// [`Buf::cover`], displacement [`cover_pad`]) so a stack of only these can skip the
    /// renderer's full-layer cover and keep the pyramid grid phase (#1205).
    pub fn skips_cover(&self) -> bool {
        SKIPS_COVER.contains(&self.id)
    }

    /// [`EffectSpec::skips_cover`] for one instance, given its current parameters (evaluated only
    /// when the answer depends on them). Fill without Invert or feather only recolours pixels the
    /// layer already has, masked or not, so it needs no room beyond them: covering the whole layer
    /// rectangle only inflated working images on scaled-up text (#4158). Inverted, it paints the
    /// layer's transparent area; feathered, a mask edge outside the painted pixels still blurs into
    /// them. Both keep the cover.
    pub fn skips_cover_for(&self, params: impl FnOnce() -> Params) -> bool {
        self.skips_cover()
            || (self.id == "ec.generate.fill" && {
                let p = params();
                !p.b("invert") && p.f("horizontalFeather") <= 0.0 && p.f("verticalFeather") <= 0.0
            })
    }
}

pub(crate) fn p(id: &'static str, name: &'static str, default: Value, ui: ParamUi) -> ParamSpec {
    ParamSpec { id, name, default, ui }
}
pub(crate) fn slider(min: f64, max: f64, smin: f64, smax: f64, decimals: u8) -> ParamUi {
    ParamUi::Slider { min, max, slider_min: smin, slider_max: smax, decimals }
}
pub(crate) fn pct() -> ParamUi {
    slider(0.0, 100.0, 0.0, 100.0, 1)
}
pub(crate) fn pt(x: f64, y: f64) -> Value {
    Value::Vec2([x, y])
}
/// A file parameter offering files with these extensions (Effect Controls' Choose…).
pub(crate) fn file_ui(exts: &[&str]) -> ParamUi {
    ParamUi::File { filters: exts.iter().map(|s| s.to_string()).collect() }
}
pub(crate) fn popup(opts: &[&str]) -> ParamUi {
    ParamUi::Popup { options: opts.iter().map(|s| s.to_string()).collect() }
}
pub(crate) fn num(v: f64) -> Value {
    Value::Scalar(v)
}
pub(crate) fn col(r: f64, g: f64, b: f64) -> Value {
    Value::Color([r, g, b, 1.0])
}

/// All effects, sorted by category then name.
pub fn registry() -> &'static [EffectSpec] {
    static R: OnceLock<Vec<EffectSpec>> = OnceLock::new();
    R.get_or_init(|| {
        let mut v = Vec::new();
        v.extend(misc::specs());
        v.extend(color_fx::specs());
        v.extend(generate::specs());
        v.extend(distort::specs());
        v.extend(controls::specs());
        v.extend(keying::specs());
        v.extend(matte::specs());
        v.extend(channel::specs());
        v.extend(blur2::specs());
        v.extend(color2::specs());
        v.extend(stylize2::specs());
        v.extend(noise::specs());
        v.extend(generate2::specs());
        v.extend(distort2::specs());
        v.extend(perspective::specs());
        v.extend(transition::specs());
        v.extend(utility::specs());
        v.extend(sim::specs());
        v.extend(sim2::specs());
        v.extend(distort3::specs());
        v.extend(perspective2::specs());
        v.extend(utility2::specs());
        v.extend(generate3::specs());
        v.extend(textfx::specs());
        v.extend(stylize3::specs());
        v.extend(transition2::specs());
        v.extend(channel2::specs());
        v.extend(keying2::specs());
        v.extend(noise2::specs());
        v.extend(noise3::specs());
        v.extend(color3::specs());
        v.extend(obsolete::specs());
        v.extend(ocio::specs());
        v.extend(vr::specs());
        v.extend(blur3::specs());
        v.extend(distort4::specs());
        v.extend(keylight::specs());
        v.extend(mocha_shape::specs());
        v.extend(sim3::specs());
        v.extend(channel3d::specs());
        v.extend(time_fx::specs());
        v.extend(audio_fx::specs());
        v.extend(paint::specs());
        v.extend(puppet::specs());
        v.extend(warp_stab::specs());
        v.extend(camera_tracker::specs());
        v.extend(face_track::specs());
        v.extend(roto::specs());
        v.extend(object_matte::specs());
        v.sort_by(|a, b| a.category.cmp(b.category).then(a.name.cmp(b.name)));
        for s in v.iter_mut() {
            if is_gpu_effect(s.id) {
                s.gpu = true;
            }
        }
        v
    })
}

/// A built-in effect or a registered plug-in by id.
pub fn find(id: &str) -> Option<&'static EffectSpec> {
    registry().iter().find(|s| s.id == id).or_else(|| plugin::plugins().into_iter().find(|s| s.id == id))
}

/// Every effect: the built-ins ([`registry`]) and the registered plug-ins
/// ([`plugin::register_plugin`]), sorted by category then name.
pub fn all() -> Vec<&'static EffectSpec> {
    let plugins = plugin::plugins();
    let mut v: Vec<&'static EffectSpec> = registry().iter().collect();
    if !plugins.is_empty() {
        v.extend(plugins);
        v.sort_by(|a, b| a.category.cmp(b.category).then(a.name.cmp(b.name)));
    }
    v
}

/// Effects & Presets categories: [`CATEGORIES`] then the plug-ins' own, alphabetically.
pub fn categories() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = CATEGORIES.to_vec();
    let mut extra: Vec<&'static str> = plugin::plugins().iter().map(|s| s.category).filter(|c| !CATEGORIES.contains(c)).collect();
    extra.sort_unstable();
    extra.dedup();
    v.extend(extra);
    v
}

/// Legacy display names accepted for saved scripts and searches. Never display these as
/// native feature names; stable effect IDs and external format match names stay unchanged.
const ALIASES: &[(&str, &[&str])] = &[
    ("ec.sim.ccballaction", &["CC Ball Action"]),
    ("ec.distort.ccbendit", &["CC Bend It"]),
    ("ec.distort.ccbender", &["CC Bender"]),
    ("ec.distort.ccblobbylize", &["CC Blobbylize"]),
    ("ec.stylize.ccblockload", &["CC Block Load"]),
    ("ec.sim.ccbubbles", &["CC Bubbles"]),
    ("ec.stylize.ccburnfilm", &["CC Burn Film"]),
    ("ec.color.cccolorneutralizer", &["CC Color Neutralizer"]),
    ("ec.color.cccoloroffset", &["CC Color Offset"]),
    ("ec.channel.cccomposite", &["CC Composite"]),
    ("ec.blur.cccross", &["CC Cross Blur"]),
    ("ec.perspective.cccylinder", &["CC Cylinder"]),
    ("ec.sim.ccdrizzle", &["CC Drizzle"]),
    ("ec.perspective.ccenvironment", &["CC Environment"]),
    ("ec.distort.ccflomotion", &["CC Flo Motion"]),
    ("ec.time.ccforcemotionblur", &["CC Force Motion Blur"]),
    ("ec.stylize.ccglass", &["CC Glass"]),
    ("ec.transition.ccglasswipe", &["CC Glass Wipe"]),
    ("ec.generate.ccgluegun", &["CC Glue Gun"]),
    ("ec.transition.ccgridwipe", &["CC Grid Wipe"]),
    ("ec.distort.ccgriddler", &["CC Griddler"]),
    ("ec.sim.cchair", &["CC Hair"]),
    ("ec.stylize.cchextile", &["CC HexTile"]),
    ("ec.transition.ccimagewipe", &["CC Image Wipe"]),
    ("ec.transition.ccjaws", &["CC Jaws"]),
    ("ec.stylize.cckaleida", &["CC Kaleida"]),
    ("ec.color.cckernel", &["CC Kernel"]),
    ("ec.distort.cclens", &["CC Lens"]),
    ("ec.generate.cclightburst", &["CC Light Burst 2.5"]),
    ("ec.generate.cclightrays", &["CC Light Rays"]),
    ("ec.generate.cclightsweep", &["CC Light Sweep"]),
    ("ec.transition.cclightwipe", &["CC Light Wipe"]),
    ("ec.transition.cclinesweep", &["CC Line Sweep"]),
    ("ec.sim.ccmrmercury", &["CC Mr. Mercury"]),
    ("ec.stylize.ccmrsmoothie", &["CC Mr. Smoothie"]),
    ("ec.utility.ccoverbrights", &["CC Overbrights"]),
    ("ec.distort.ccpageturn", &["CC Page Turn"]),
    ("ec.sim.ccparticlesystems2", &["CC Particle Systems II"]),
    ("ec.sim.ccparticleworld", &["CC Particle World"]),
    ("ec.sim.ccpixelpolly", &["CC Pixel Polly"]),
    ("ec.stylize.ccplastic", &["CC Plastic"]),
    ("ec.distort.ccpowerpin", &["CC Power Pin"]),
    ("ec.blur.ccradial", &["CC Radial Blur"]),
    ("ec.blur.ccradialfast", &["CC Radial Fast Blur"]),
    ("ec.transition.ccradialscalewipe", &["CC Radial ScaleWipe"]),
    ("ec.sim.ccrainfall", &["CC Rainfall"]),
    ("ec.stylize.ccrepetile", &["CC RepeTile"]),
    ("ec.distort.ccripplepulse", &["CC Ripple Pulse"]),
    ("ec.transition.ccscalewipe", &["CC Scale Wipe"]),
    ("ec.sim.ccscatterize", &["CC Scatterize"]),
    ("ec.key.ccsimplewireremoval", &["CC Simple Wire Removal"]),
    ("ec.distort.ccslant", &["CC Slant"]),
    ("ec.distort.ccsmear", &["CC Smear"]),
    ("ec.sim.ccsnowfall", &["CC Snowfall"]),
    ("ec.perspective.ccsphere", &["CC Sphere"]),
    ("ec.distort.ccsplit", &["CC Split"]),
    ("ec.distort.ccsplit2", &["CC Split 2"]),
    ("ec.perspective.ccspotlight", &["CC Spotlight"]),
    ("ec.sim.ccstarburst", &["CC Star Burst"]),
    ("ec.generate.ccthreads", &["CC Threads"]),
    ("ec.stylize.ccthreshold", &["CC Threshold"]),
    ("ec.stylize.ccthresholdrgb", &["CC Threshold RGB"]),
    ("ec.distort.cctiler", &["CC Tiler"]),
    ("ec.color.cctoner", &["CC Toner"]),
    ("ec.transition.cctwister", &["CC Twister"]),
    ("ec.blur.ccvector", &["CC Vector Blur"]),
    ("ec.stylize.ccvignette", &["CC Vignette"]),
    ("ec.transition.ccwarpomatic", &["CC WarpoMatic"]),
    ("ec.time.ccwidetime", &["CC Wide Time"]),
    ("ec.color.lumetri", &["Lumetri Color"]),
    ("ec.obsolete.mochashape", &["Mocha shape", "mocha shape"]),
    ("ec.keying.keylight", keylight::KEYLIGHT_ALIASES),
];

/// Other names effect `id` answers to (in [`lookup`] and searches).
pub fn aliases(id: &str) -> &'static [&'static str] {
    ALIASES.iter().find(|(i, _)| *i == id).map_or(&[], |(_, a)| a)
}

/// Search (Effects & Presets, `effect.list`): the display name or one of its [`aliases`]
/// contains `query` (lowercase).
pub fn name_matches(spec: &EffectSpec, query: &str) -> bool {
    std::iter::once(spec.name).chain(aliases(spec.id).iter().copied()).any(|n| n.to_lowercase().contains(query))
}

/// Find by id or (case-insensitive) display name.
pub fn lookup(name_or_id: &str) -> Option<&'static EffectSpec> {
    find(name_or_id)
        .or_else(|| all().into_iter().find(|s| s.name.eq_ignore_ascii_case(name_or_id)))
        .or_else(|| ALIASES.iter().find(|(_, names)| names.iter().any(|a| a.eq_ignore_ascii_case(name_or_id))).and_then(|(id, _)| find(id)))
        .or_else(|| {
            // Display names of earlier versions.
            migrate::EFFECT_NAME_ALIASES.iter().find(|(old, _)| old.eq_ignore_ascii_case(name_or_id)).and_then(|(_, id)| find(id))
        })
}

/// A parameter's default value on a layer of `layer_size` (point defaults are fractions of the
/// layer size).
pub fn default_value(ps: &ParamSpec, layer_size: [f64; 2]) -> Value {
    match (&ps.ui, &ps.default) {
        (ParamUi::Point, Value::Vec2(f)) => Value::Vec2([f[0] * layer_size[0], f[1] * layer_size[1]]),
        _ => ps.default.clone(),
    }
}

/// Options of a layer parameter's source popup (After Effects shows it next to the layer
/// popup): what of the chosen layer the effect sees.
pub const LAYER_SOURCE_OPTIONS: [&str; 3] = ["Source", "Masks", "Effects & Masks"];

/// Id of the hidden companion parameter holding layer parameter `id`'s source choice (an index
/// into [`LAYER_SOURCE_OPTIONS`]).
pub fn layer_source_id(id: &str) -> String {
    format!("{id}Source")
}

/// Build the property group for a new instance of an effect.
pub fn instantiate(spec: &EffectSpec, ids: &mut Ids, instance_name: &str, layer_size: [f64; 2]) -> PropGroup {
    let mut g = ids.group(spec.id, instance_name);
    g.kind = GroupKind::Effect { effect: spec.id.to_string() };
    for ps in &spec.params {
        let default = default_value(ps, layer_size);
        // `group/sub/param` ids nest the parameter in twirl-down groups (Warp Stabilizer's
        // Stabilization / Borders / Advanced).
        let (path, leaf) = ps.id.rsplit_once('/').map(|(g, l)| (Some(g), l)).unwrap_or((None, ps.id));
        let mut pr = Property::new(ids.alloc(), leaf, ps.name, default).with_ui(ps.ui.clone());
        if matches!(ps.ui, ParamUi::Point) {
            pr.spatial = true;
        }
        if matches!(ps.ui, ParamUi::Checkbox | ParamUi::Popup { .. } | ParamUi::Layer) {
            pr.hold_only = true;
        }
        // (the channels an effect reads: not animatable, as in After Effects)
        pr.static_only = channel3d::selects_channels(spec.id, ps.id);
        match path.and_then(|path| nested_group(&mut g, ids, path)) {
            Some(sub) => sub.children.push(pr.into()),
            None => g.children.push(pr.into()),
        }
        // Layer parameters carry a source choice (Source / Masks / Effects & Masks) unless the
        // effect declares its own (with its own default).
        // A grouped layer parameter's companion sits next to it in its group, so it flattens
        // to `group/paramSource` = `layer_source_id("group/param")`.
        let sid = layer_source_id(ps.id);
        if matches!(ps.ui, ParamUi::Layer) && !spec.params.iter().any(|q| q.id == sid) {
            let mut src = Property::new(ids.alloc(), &layer_source_id(leaf), &format!("{} Source", ps.name), Value::Enum(2)).with_ui(ParamUi::Hidden);
            src.hold_only = true;
            match path.and_then(|path| nested_group(&mut g, ids, path)) {
                Some(sub) => sub.children.push(src.into()),
                None => g.children.push(src.into()),
            }
        }
    }
    g
}

/// Display names of twirl-down parameter groups (`group/param` spec ids) by match id, for
/// effects without their own table.
pub const PARAM_GROUPS: &[(&str, &str)] = &[
    // Color Correction: Exposure, Levels (Individual Controls), Change to Color, Colorama,
    // Shadow/Highlight, Color Grading.
    ("master", "Master"),
    ("rgb", "RGB"),
    ("red", "Red"),
    ("green", "Green"),
    ("blue", "Blue"),
    ("alpha", "Alpha"),
    ("toleranceGroup", "Tolerance"),
    ("inputPhase", "Input Phase"),
    ("outputCycle", "Output Cycle"),
    ("modify", "Modify"),
    ("pixelSelection", "Pixel Selection"),
    ("masking", "Masking"),
    ("details", "Details"),
    ("reds", "Reds"),
    ("yellows", "Yellows"),
    ("greens", "Greens"),
    ("cyans", "Cyans"),
    ("blues", "Blues"),
    ("magentas", "Magentas"),
    ("whites", "Whites"),
    ("neutrals", "Neutrals"),
    ("blacks", "Blacks"),
    ("moreOptions", "More Options"),
    ("basicCorrection", "Basic Correction"),
    ("whiteBalance", "White Balance"),
    ("tone", "Tone"),
    ("creative", "Creative"),
    ("adjustments", "Adjustments"),
    ("curves", "Curves"),
    ("colorWheels", "Color Wheels"),
    ("vignette", "Vignette"),
    ("rgbCurves", "RGB Curves"),
    ("hueSaturationCurves", "Hue Saturation Curves"),
    ("hslSecondary", "HSL Secondary"),
    ("key", "Key"),
    ("refine", "Refine"),
    ("correction", "Correction"),
    // Camera Lens Blur.
    ("irisProperties", "Iris Properties"),
    ("highlight", "Highlight"),
    ("blurMap", "Blur Map"),
    // Numbers.
    ("format", "Format"),
    ("fillAndStroke", "Fill and Stroke"),
    // Stylize: Cartoon, Roughen Edges.
    ("fill", "Fill"),
    ("edge", "Edge"),
    ("evolutionOptions", "Evolution Options"),
    // Noise & Grain: Fractal / Turbulent Noise, Add / Match Grain, Remove Grain, Noise Alpha.
    ("transform", "Transform"),
    ("subSettings", "Sub Settings"),
    ("tweaking", "Tweaking"),
    ("channelIntensities", "Channel Intensities"),
    ("channelSize", "Channel Size"),
    ("color", "Color"),
    ("application", "Application"),
    ("animation", "Animation"),
    ("noiseReductionSettings", "Noise Reduction Settings"),
    ("fineTuning", "Fine Tuning"),
    ("unsharpMask", "Unsharp Mask"),
    ("noiseOptions", "Noise Options (Animation)"),
    ("previewRegion", "Preview Region"),
    ("sampling", "Sampling"),
    ("temporalFiltering", "Temporal Filtering"),
    // Add / Match / Remove Grain (`grain_shared`).
    ("channelBalance", "Channel Balance"),
    ("noiseSamplePoints", "Noise Sample Points"),
    ("intensity", "Intensity"),
    ("channelNoiseReduction", "Channel Noise Reduction"),
    ("blendWithOriginal", "Blend with Original"),
    ("colorMatching", "Color Matching"),
    ("maskingLayer", "Masking Layer"),
    // Time: Timewarp.
    ("tuning", "Tuning"),
    ("motionBlur", "Motion Blur"),
    ("smoothing", "Smoothing"),
    ("weighting", "Weighting"),
    ("sourceCrops", "Source Crops"),
    // Simulation.
    ("extras", "Extras"),
    ("effectCamera", "Effect Camera"),
    ("wiggle", "Wiggle"),
    ("light", "Light"),
    ("shading", "Shading"),
    ("producer", "Producer"),
    ("physics", "Physics"),
    ("directionAxis", "Direction Axis"),
    ("gravityVector", "Gravity Vector"),
    ("particle", "Particle"),
    ("hairfallMap", "Hairfall Map"),
    ("hairColor", "Hair Color"),
    ("bottom", "Bottom"),
    ("water", "Water"),
    ("sky", "Sky"),
    ("lighting", "Lighting"),
    ("material", "Material"),
    ("shape", "Shape"),
    ("force1", "Force 1"),
    ("force2", "Force 2"),
    ("bubbles", "Bubbles"),
    ("rendering", "Rendering"),
    ("flowMap", "Flow Map"),
    ("heightMapControls", "Height Map Controls"),
    ("wireframeControls", "Wireframe Controls"),
    ("ground", "Ground"),
    ("geometric", "Geometric Distortion"),
    ("target", "Target Point"),
    ("noise", "Noise"),
    ("rotateProjection", "Rotate Projection"),
    ("simulation", "Simulation"),
    ("producer1", "Producer 1"),
    ("producer2", "Producer 2"),
    ("xPosition", "X Position"),
    ("yPosition", "Y Position"),
    ("zPosition", "Z Position"),
    ("xRotation", "X Rotation"),
    ("yRotation", "Y Rotation"),
    ("zRotation", "Z Rotation"),
    ("xScale", "X Scale"),
    ("yScale", "Y Scale"),
    ("cameraPosition", "Camera Position"),
    ("cornerPins", "Corner Pins"),
    ("positionJitter", "Position Jitter"),
    ("rotationJitter", "Rotation Jitter"),
    ("textures", "Textures"),
    ("gradient", "Gradient"),
    ("cannon", "Cannon"),
    ("grid", "Grid"),
    ("layerExploder", "Layer Exploder"),
    ("layerMap", "Layer Map"),
    ("gravity", "Gravity"),
    ("repel", "Repel"),
    ("wall", "Wall"),
    ("persistentPropertyMapper", "Persistent Property Mapper"),
    ("ephemeralPropertyMapper", "Ephemeral Property Mapper"),
    ("particleExploder", "Particle Exploder"),
    ("affects", "Affects"),
    ("options", "Options"),
    ("repeller", "Repeller"),
    ("floor", "Floor"),
    ("texture", "Texture"),
    ("customColorMap", "Custom Color Map"),
    ("depthCue", "Depth Cue"),
    ("lightDirection", "Light Direction"),
    ("backgroundIllumination", "Background Illumination"),
    ("backgroundReflection", "Background Reflection"),
    // Keying, Matte, Obsolete (Screen Color Key's groups are in `keylight::GROUPS`).
    ("ultraSettings", "Ultra Settings"),
    ("additionalForeground", "Additional Foreground"),
    ("additionalBackground", "Additional Background"),
    ("cleanupForeground", "Cleanup Foreground"),
    ("cleanupBackground", "Cleanup Background"),
    ("cleanupForeground1", "Cleanup Foreground 1"),
    ("cleanupForeground2", "Cleanup Foreground 2"),
    ("cleanupForeground3", "Cleanup Foreground 3"),
    ("cleanupForeground4", "Cleanup Foreground 4"),
    ("cleanupForeground5", "Cleanup Foreground 5"),
    ("cleanupForeground6", "Cleanup Foreground 6"),
    ("cleanupForeground7", "Cleanup Foreground 7"),
    ("cleanupForeground8", "Cleanup Foreground 8"),
    ("cleanupForeground9", "Cleanup Foreground 9"),
    ("cleanupForeground10", "Cleanup Foreground 10"),
    ("cleanupBackground1", "Cleanup Background 1"),
    ("cleanupBackground2", "Cleanup Background 2"),
    ("cleanupBackground3", "Cleanup Background 3"),
    ("cleanupBackground4", "Cleanup Background 4"),
    ("cleanupBackground5", "Cleanup Background 5"),
    ("cleanupBackground6", "Cleanup Background 6"),
    ("cleanupBackground7", "Cleanup Background 7"),
    ("cleanupBackground8", "Cleanup Background 8"),
    ("cleanupBackground9", "Cleanup Background 9"),
    ("cleanupBackground10", "Cleanup Background 10"),
    ("fillAndStroke", "Fill and Stroke"),
    ("pathOptions", "Path Options"),
    ("controlPoints", "Control Points"),
    ("character", "Character"),
    ("orientation", "Orientation"),
    ("paragraph", "Paragraph"),
    ("preview", "Preview"),
    ("jitterSettings", "Jitter Settings"),
    // Generate.
    ("positionsColors", "Positions & Colors"),
    ("feather", "Feather"),
    ("tilingOptions", "Tiling Options"),
    ("polygon", "Polygon"),
    ("waveMotion", "Wave Motion"),
    ("waveStroke", "Stroke"),
    ("imageContour", "Image Contour"),
    ("waveMask", "Mask"),
    ("coreSettings", "Core Settings"),
    ("glowSettings", "Glow Settings"),
    ("expertSettings", "Expert Settings"),
    ("mandelbrot", "Mandelbrot"),
    ("julia", "Julia"),
    ("postInversionOffset", "Post-Inversion Offset"),
    ("fractalColor", "Color"),
    ("highQualitySettings", "High Quality Settings"),
    ("edgeOptions", "Edge Options"),
    ("strokeOptions", "Stroke Options"),
];

/// Display names of nested parameter groups by match id.
fn group_name(m: &str) -> &str {
    warp_stab::GROUPS
        .iter()
        .chain(roto::GROUPS)
        .chain(object_matte::GROUPS)
        .chain(keylight::GROUPS)
        .chain(PARAM_GROUPS)
        .find(|(id, _)| *id == m)
        .map(|(_, n)| *n)
        .unwrap_or(m)
}

/// The nested group at `path` (`borders/autoScale`) under `g`, created on first use.
fn nested_group<'a>(g: &'a mut PropGroup, ids: &mut Ids, path: &str) -> Option<&'a mut PropGroup> {
    let (first, rest) = match path.split_once('/') {
        Some((a, b)) => (a, Some(b)),
        None => (path, None),
    };
    if g.sub(first).is_none() {
        g.children.push(ids.group(first, group_name(first)).into());
    }
    let sub = g.sub_mut(first)?;
    match rest {
        Some(r) => nested_group(sub, ids, r),
        None => Some(sub),
    }
}

/// Effects the GPU compositor (`effectcraft-gpu`) implements with the CPU effect's semantics
/// (GPU Acceleration; the Effects & Presets GPU badge), from [`gpu_ids`]. Expression controls
/// are not listed and return `false` here: their specs set `gpu` themselves (pass-throughs).
pub fn is_gpu_effect(id: &str) -> bool {
    gpu_ids::GROUPS.iter().any(|g| g.contains(&id))
}

/// Effects that can read [`EffectHost::comp_scene`] (the comp camera or the first comp light):
/// their output changes when the camera, the lights or the layer's own transform move, so the
/// renderer's layer cache folds the comp scene into the key for these.
pub const READS_COMP_SCENE: &[&str] = &[
    "ec.sim.carddance",
    "ec.sim.shatter",
    "ec.transition.cardwipe",
    "ec.sim.caustics",
    "ec.sim.ccparticleworld",
    // Light ▸ Using ▸ Comp Lights.
    "ec.sim.ccdrizzle",
    "ec.sim.ccmrmercury",
    "ec.distort.ccblobbylize",
    "ec.generate.ccgluegun",
];

/// Effects whose output depends on [`EffectCtx::time`] directly (not only through animated
/// parameters). The renderer's layer cache folds the layer time into the key for these.
/// The `time_dependence_is_declared` test checks the list against every registered effect.
pub const TIME_DEPENDENT: &[&str] = &[
    "ec.distort.wavewarp",
    // Paint Beads' beads wobble with time.
    "ec.generate.ccgluegun",
    "ec.distort.ripple",
    "ec.generate.radiowaves",
    "ec.stylize.scatter",
    "ec.stylize.strobe",
    "ec.noise.noise",
    "ec.noise.addgrain",
    // Remove Grain's temporal filtering reads neighbouring frames.
    "ec.noise.removegrain",
    "ec.noise.noisealpha",
    "ec.noise.noisehlsauto",
    "ec.obsolete.lightning",
    "ec.text.timecode",
    "ec.text.numbers",
    // The audio visualisers read the Audio Layer's samples around the frame time.
    "ec.generate.audiospectrum",
    "ec.generate.audiowaveform",
    // Path Text's jitter changes every frame.
    "ec.obsolete.pathtext",
    // Time effects read neighbouring frames of the layer.
    "ec.time.echo",
    "ec.time.posterizetime",
    "ec.time.timedifference",
    "ec.time.timedisplacement",
    "ec.time.timewarp",
    "ec.time.ccforcemotionblur",
    "ec.time.ccwidetime",
    "ec.time.pixelmotionblur",
    // Refine mattes' Reduce Chatter / motion blur read neighbouring frames.
    "ec.matte.refinesoft",
    "ec.matte.refinehard",
    // Card Wipe's position / rotation jitter moves with time.
    "ec.transition.cardwipe",
    // Transform's motion blur and Radio Waves' birth parameters read the parameters at
    // other times.
    "ec.distort.transform",
    // Temporal Smoothing reads neighbouring frames.
    "ec.color.autolevels",
    "ec.color.autocontrast",
    "ec.color.autocolor",
    "ec.color.shadowhighlight",
    "ec.vr.digitalglitch",
    "ec.blur.camerashakedeblur",
    "ec.distort.rollingshutterrepair",
    "ec.obsolete.mochashape",
    // Each frame gets its own stabilizing warp.
    warp_stab::ID,
    // Render Track Points draws each frame's solved points.
    camera_tracker::ID,
    // Each frame has its own segmentation.
    roto::ID,
    object_matte::ID,
];

/// See [`TIME_DEPENDENT`].
pub fn is_time_dependent(id: &str) -> bool {
    // Simulations replay from layer time 0, so every frame differs even when the defaults
    // happen to look static at the test's two sample times.
    id.starts_with("ec.sim.") || TIME_DEPENDENT.contains(&id) || (!id.starts_with("ec.") && plugin::reads_other_times(id))
}

/// Does effect `id` read its own parameters at earlier times (the stepped particle systems sample
/// their Birth Rate and producer position at every step, #1373)? Caches keyed on the current
/// values can't see what an expression returned then.
pub fn reads_param_history(id: &str) -> bool {
    matches!(id, "ec.sim.ccparticleworld" | "ec.sim.ccparticlesystems2" | "ec.sim.ccmrmercury" | "ec.sim.particleplayground")
}

/// Run an effect on a buffer.
pub fn apply(spec: &EffectSpec, ctx: &EffectCtx, buf: Buf) -> Buf {
    (spec.render)(ctx, buf)
}

/// Test helper: run effect `id` on `img` (scale 1, layer size = image size) with its defaults
/// overridden by `vals`, at layer time `time`, with an optional environment.
#[cfg(test)]
pub(crate) fn run_fx(id: &str, vals: &[(&str, Value)], img: Image, time: f64, env: EffectEnv) -> Buf {
    let s = find(id).unwrap_or_else(|| panic!("no effect {id}"));
    let size = [img.width as f64, img.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), default_value(p, size))).collect() };
    for (k, v) in vals {
        assert!(params.values.contains_key(*k), "{id}: unknown param {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let ctx = EffectCtx { params: &params, time, layer_size: [img.width as f64, img.height as f64], seed: 1, adjustment: false, env };
    apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale: 1.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_parameter_limit_depends_on_manifest_api() {
        use plugin::{PluginManifest, PluginParam, PluginParamKind};

        let mut manifest = PluginManifest {
            api: 2,
            id: "org.example.many_parameters".into(),
            name: "Many Parameters".into(),
            category: "Test".into(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            params: Vec::new(),
        };
        let param = |index| PluginParam {
            id: format!("control_{index}"),
            name: format!("Control {index}"),
            group: String::new(),
            kind: PluginParamKind::Checkbox { default: false },
        };
        manifest.params.extend((0..1029).map(param));
        assert!(manifest.validate().is_ok());
        manifest.params.extend((1029..4096).map(param));
        assert!(manifest.validate().is_ok());
        manifest.params.push(param(4096));
        assert!(manifest.validate().unwrap_err().contains("at most 4096"));

        manifest.api = 1;
        manifest.params.truncate(257);
        assert!(manifest.validate().unwrap_err().contains("at most 256"));
        manifest.params.pop();
        assert!(manifest.validate().is_ok());
    }

    /// #1938: Corner Pin's growth spans the pinned quad, and past the side cap or the pixel
    /// budget it is cut by one factor instead of being dropped.
    #[test]
    fn grow_sides_spans_the_box_and_clamps_instead_of_giving_up() {
        let area = |w: u32, h: u32, s: [u32; 4]| (u64::from(w) + u64::from(s[0]) + u64::from(s[2])) * (u64::from(h) + u64::from(s[1]) + u64::from(s[3]));
        assert_eq!(grow_sides([-3.5, 2.0], [30.0, 40.2], 20, 10), Some([4, 0, 10, 31]));
        assert_eq!(grow_sides([1.0, 1.0], [19.0, 9.0], 20, 10), None, "already inside");
        assert_eq!(grow_sides([f64::NAN, 0.0], [30.0, 40.0], 20, 10), None);
        assert_eq!(grow_sides([0.0, 0.0], [f64::INFINITY, 40.0], 20, 10), None);
        // A pin near (16000, 16000) on a small layer: cut to the budget, still growing, in the same ratio.
        let s = grow_sides([0.0, 0.0], [16000.0, 16000.0], 20, 10).unwrap();
        assert!(s[2] > 1000 && s[3] > 1000 && area(20, 10, s) <= 1 << 24, "{s:?}");
        // An absurdly far pin is still bounded and still grows.
        let s = grow_sides([-1e12, -1e12], [1e12, 1e12], 1920, 1080).unwrap();
        assert!(s.iter().all(|&v| v > 0) && area(1920, 1080, s) <= 1 << 24, "{s:?}");
        assert!(1920 + u64::from(s[0]) + u64::from(s[2]) <= 16384);
        // A layer already past the side cap does not grow.
        assert_eq!(grow_sides([0.0, 0.0], [20000.0, 100.0], 17000, 50), None);
        // A degenerate quad (all four points equal) grows to its point only.
        let q = [[50.0, 30.0]; 4];
        let (lo, hi) = quad_bounds(&q);
        assert_eq!(grow_sides(lo, hi, 20, 10), Some([0, 0, 30, 20]));
    }

    /// #2261: a 20 × 20 layer with Fast Radial Blur's Center far away grows to at most 16 Mpx;
    /// big layers may still grow to four times their area, and small pads are untouched.
    #[test]
    fn padded_buffers_stay_within_the_budget() {
        let area = |w: u32, h: u32, p: u32| (u64::from(w) + 2 * u64::from(p)) * (u64::from(h) + 2 * u64::from(p));
        let far = radial_fast_pad((6500.0, 6500.0), 20, 20, 0.8);
        assert_eq!(far, 4096, "the effect asks for its full pad");
        let mut b = Buf { img: Image::new(20, 20), offset: [0.0; 2], scale: 1.0 };
        b.pad(far);
        assert!(area(20, 20, 0) < area(b.img.width, b.img.height, 0) && area(b.img.width, b.img.height, 0) <= 1 << 24, "{}x{}", b.img.width, b.img.height);
        assert_eq!(b.offset, [f64::from((b.img.width - 20) / 2); 2], "the content keeps its place");
        let p = pad_within_budget(3840, 2160, 4096);
        assert!(p > 1000 && area(3840, 2160, p) <= 4 * 3840 * 2160 && area(3840, 2160, p + 1) > 4 * 3840 * 2160);
        assert_eq!(pad_within_budget(640, 360, 200), 200);
        assert_eq!(pad_within_budget(20, 20, 0), 0);
    }

    #[test]
    fn run_fx_passthrough() {
        let img = Image::filled(4, 3, [0.5, 0.25, 0.125, 1.0]);
        let out = run_fx("ec.control.slider", &[("slider", num(3.0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(out.img.data, img.data);
    }

    #[test]
    fn pad_offset_follows_the_clamped_pad() {
        // Image::padded clamps a hostile pad to keep each side within MAX_PADDED_SIDE; the offset
        // must move by the pad actually applied, or the content drifts from its layer position.
        let mut img = Image::new(29_990, 2);
        img.set(0, 0, [1.0, 0.0, 0.0, 1.0]);
        let mut buf = Buf { img, offset: [3.0, 4.0], scale: 1.0 };
        buf.pad(u32::MAX);
        // Width binds: (MAX_PADDED_SIDE - 29 990) / 2 = 5.
        assert_eq!(buf.offset, [8.0, 9.0]);
        let (x, y) = buf.to_px([-3.0, -4.0]);
        assert_eq!(buf.img.get(x as i64, y as i64), [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn registry_is_consistent() {
        let r = registry();
        assert!(r.len() >= 40, "{}", r.len());
        let mut ids = std::collections::HashSet::new();
        for s in r {
            assert!(ids.insert(s.id), "duplicate {}", s.id);
            assert!(CATEGORIES.contains(&s.category), "{} in unknown category {}", s.id, s.category);
        }
    }

    /// Registry-wide parameter sanity: unique ids, non-empty display names, defaults
    /// of the right kind and inside their ranges, popup defaults inside their options.
    #[test]
    fn every_param_is_well_formed() {
        let mut problems = vec![];
        for s in registry() {
            if s.name.trim().is_empty() {
                problems.push(format!("{}: empty display name", s.id));
            }
            let mut ids = std::collections::HashSet::new();
            for p in &s.params {
                let at = format!("{} / {}", s.id, p.id);
                if !ids.insert(p.id) {
                    problems.push(format!("{at}: duplicate id"));
                }
                if p.id.is_empty() || p.id.contains(char::is_whitespace) {
                    problems.push(format!("{at}: bad id"));
                }
                if p.name.trim().is_empty() {
                    problems.push(format!("{at}: empty display name"));
                }
                match (&p.ui, &p.default) {
                    (ParamUi::Slider { min, max, slider_min, slider_max, .. }, d) => {
                        if !(min <= max && slider_min <= slider_max) {
                            problems.push(format!("{at}: inverted range"));
                        }
                        if !(slider_min >= min && slider_max <= max) {
                            problems.push(format!("{at}: slider range {slider_min}..{slider_max} outside valid range {min}..{max}"));
                        }
                        match d {
                            Value::Scalar(v) if v < min || v > max => problems.push(format!("{at}: default {v} outside {min}..{max}")),
                            Value::Scalar(_) => {}
                            d => problems.push(format!("{at}: slider default {d:?} is not a number")),
                        }
                    }
                    (ParamUi::Popup { options }, d) => {
                        if options.is_empty() || options.iter().any(|o| o.trim().is_empty()) {
                            problems.push(format!("{at}: empty popup option"));
                        }
                        let uniq: std::collections::HashSet<_> = options.iter().collect();
                        if uniq.len() != options.len() {
                            problems.push(format!("{at}: duplicate popup option"));
                        }
                        match d {
                            Value::Enum(i) if (*i as usize) < options.len() => {}
                            d => problems.push(format!("{at}: popup default {d:?} not among {} options", options.len())),
                        }
                    }
                    (ParamUi::Checkbox, d) if !matches!(d, Value::Bool(_)) => problems.push(format!("{at}: checkbox default {d:?}")),
                    (ParamUi::Color, d) if !matches!(d, Value::Color(_)) => problems.push(format!("{at}: color default {d:?}")),
                    (ParamUi::Point, d) if !matches!(d, Value::Vec2(_)) => problems.push(format!("{at}: point default {d:?}")),
                    (ParamUi::Point3, d) if !matches!(d, Value::Vec3(_)) => problems.push(format!("{at}: 3D point default {d:?}")),
                    (ParamUi::Layer, d) if !matches!(d, Value::Layer(_)) => problems.push(format!("{at}: layer default {d:?}")),
                    (ParamUi::Percent | ParamUi::Angle | ParamUi::Pixels | ParamUi::Number, d) if !matches!(d, Value::Scalar(_) | Value::Vec2(_)) => {
                        problems.push(format!("{at}: numeric default {d:?}"))
                    }
                    _ => {}
                }
            }
        }
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }

    /// Every effect runs on a small image with its default parameters without panicking and
    /// keeps alpha in range.
    #[test]
    fn all_effects_run_with_defaults() {
        let mut img = Image::new(48, 32);
        for y in 0..32 {
            for x in 0..48 {
                let a = if (8..40).contains(&x) && (6..26).contains(&y) { 1.0 } else { 0.0 };
                img.set(x, y, [x as f32 / 48.0 * a, y as f32 / 32.0 * a, 0.5 * a, a]);
            }
        }
        for s in registry() {
            let params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            let ctx = EffectCtx { params: &params, time: 0.5, layer_size: [48.0, 32.0], seed: 1, adjustment: false, env: Default::default() };
            let out = apply(s, &ctx, Buf { img: img.clone(), offset: [0.0, 0.0], scale: 1.0 });
            assert!(!out.img.is_empty(), "{}", s.id);
            assert!(out.img.data.iter().all(|p| p[3].is_finite() && p[3] >= -1e-4 && p[3] <= 1.0001), "{} alpha out of range", s.id);
        }
    }

    /// Effects that read the clock must be listed in `TIME_DEPENDENT`, or the layer cache would
    /// serve stale pixels. Render every effect at two times with default parameters (plus
    /// "random…" switches turned on) and require identical output from unlisted ones.
    #[test]
    fn time_dependence_is_declared() {
        let mut img = Image::new(40, 30);
        for y in 0..30 {
            for x in 0..40 {
                let a = if (6..34).contains(&x) && (5..25).contains(&y) { 1.0 } else { 0.3 };
                img.set(x, y, [((x * 7 + y * 3) % 11) as f32 / 11.0 * a, y as f32 / 30.0 * a, 0.4 * a, a]);
            }
        }
        let mut missing = vec![];
        for s in registry() {
            let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            for (k, v) in params.values.iter_mut() {
                if k.to_lowercase().contains("random") && matches!(v, Value::Bool(_)) {
                    *v = Value::Bool(true);
                }
            }
            let run = |t: f64| {
                let ctx = EffectCtx { params: &params, time: t, layer_size: [40.0, 30.0], seed: 7, adjustment: false, env: Default::default() };
                apply(s, &ctx, Buf { img: img.clone(), offset: [0.0, 0.0], scale: 1.0 }).img
            };
            let (a, b) = (run(0.0), run(1.37));
            if a != b && !is_time_dependent(s.id) {
                missing.push(s.id);
            }
        }
        assert!(missing.is_empty(), "these depend on time but are not in TIME_DEPENDENT: {missing:?}");
    }

    /// A host that tags the returned pixels with the requested mode (R = 0 source, 0.5 masks,
    /// 1 effects & masks).
    struct ModeHost;
    impl EffectHost for ModeHost {
        fn layer(&self, _: u64, me: bool) -> Option<LayerPixels> {
            let v = if me { 1.0 } else { 0.0 };
            Some(LayerPixels { buf: Buf { img: Image::filled(1, 1, [v, 0.0, 0.0, 1.0]), offset: [0.0; 2], scale: 1.0 }, size: [1.0, 1.0] })
        }
        fn layer_masks(&self, _: u64) -> Option<LayerPixels> {
            Some(LayerPixels { buf: Buf { img: Image::filled(1, 1, [0.5, 0.0, 0.0, 1.0]), offset: [0.0; 2], scale: 1.0 }, size: [1.0, 1.0] })
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }

    #[test]
    fn layer_param_source_companion_selects_the_mode() {
        let host = ModeHost;
        let mode = |companion: Option<u32>, builtin: bool| {
            let mut params = Params::default();
            params.values.insert("l".into(), Value::Layer(Some(3)));
            if let Some(c) = companion {
                params.values.insert(layer_source_id("l"), Value::Enum(c));
            }
            let env = EffectEnv { host: Some(&host), ..Default::default() };
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [1.0, 1.0], seed: 0, adjustment: false, env };
            ctx.layer_param("l", builtin).unwrap().buf.img.get(0, 0)[0]
        };
        assert_eq!(mode(None, true), 1.0);
        assert_eq!(mode(None, false), 0.0);
        assert_eq!(mode(Some(0), true), 0.0);
        assert_eq!(mode(Some(1), true), 0.5);
        assert_eq!(mode(Some(2), false), 1.0);
        // Instances get a companion (default Effects & Masks) unless the effect declares one.
        let mut next = 0;
        let g = instantiate(find("ec.channel.blend").unwrap(), &mut Ids(&mut next), "Blend", [10.0, 10.0]);
        assert_eq!(g.get("blendWithLayerSource").map(|p| p.value.clone()), Some(Value::Enum(2)));
        let g = instantiate(find("ec.noise.matchgrain").unwrap(), &mut Ids(&mut next), "Match Grain", [10.0, 10.0]);
        assert_eq!(g.get("noiseSourceLayerSource").map(|p| p.value.clone()), Some(Value::Enum(0)));
        assert_eq!(g.props().filter(|p| p.match_id == "noiseSourceLayerSource").count(), 1);
    }

    #[test]
    fn align_plan_is_cover_shift_mod_grid() {
        // Content inset from the layer origin: pixel 0 maps to layer (50, 30).
        let offset = [-50.0, -30.0];
        let scale = 1.0;
        let size = [1920.0, 1080.0];
        let (dx, dy, _, _) = cover_plan(offset, scale, size, 80, 40).unwrap();
        assert_eq!((dx, dy), (50, 30));
        assert_eq!(align_plan(offset, scale, size, 80, 40), Some((50, 30)));
        assert_eq!(align_plan([-64.0, -128.0], 1.0, size, 80, 40), None);
    }

    #[test]
    fn every_skips_cover_id_is_a_registered_effect() {
        for id in SKIPS_COVER {
            assert!(find(id).expect(id).skips_cover(), "{id}");
        }
    }
}
