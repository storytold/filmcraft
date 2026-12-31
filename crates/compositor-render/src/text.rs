//! Text layers: Source Text layout → text animators (Range / Wiggly / Expression selectors,
//! combined by mode) → per-character transforms and paint → outlines, optionally placed on a mask
//! path (Path Options) and drawn with More Options (anchor point grouping, fill & stroke order,
//! inter-character blending). Per-character 3D characters are handed to the 3D compositor as
//! separate planes (see [`per_char_planes`]).

use std::borrow::Cow;

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_geom::{Mat3, Mat4, Vec3, vec2, vec3};
use effectcraft_keyframe::{Justify, TextDoc, Value};
use effectcraft_path::{BezPath, FillRule, StrokeStyle};
use effectcraft_project::{Layer, PropGroup};
use effectcraft_raster::{Image, Mask};
use effectcraft_text::path_text::{self, PathMeasure};
use effectcraft_text::selectors::{self, BasedOn, Mode, Range, Shape, Wiggly};
use effectcraft_text::{CharGlyph, TextLayout, char_glyph_style, layout_doc};

use crate::eval::EvalCtx;

mod placement;
use placement::Placed;
pub use placement::TextPlacement;

/// Evaluated per-character animation state (sums of every animator, weighted by selection).
#[derive(Clone, Copy, Debug)]
pub struct CharXf {
    pub offset: [f64; 3],
    pub anchor: [f64; 3],
    pub scale: [f64; 3],
    /// Z rotation (2D rotation).
    pub rotation: f64,
    pub rotation_x: f64,
    pub rotation_y: f64,
    pub skew: f64,
    pub skew_axis: f64,
    pub opacity: f64,
    pub fill: Option<[f32; 4]>,
    pub fill_k: f32,
    /// Hue (degrees), saturation and brightness (percent) offsets.
    pub fill_hsb: [f64; 3],
    pub fill_opacity: f64,
    pub stroke: Option<[f32; 4]>,
    pub stroke_k: f32,
    pub stroke_hsb: [f64; 3],
    pub stroke_opacity: f64,
    pub stroke_width: f64,
    /// Tracking (pixels: an animator's Tracking Amount, as After Effects) added before / after
    /// the character.
    pub track_before: f64,
    pub track_after: f64,
    /// Line Anchor (percent) and the selection weight it was set with.
    pub line_anchor: f64,
    pub line_anchor_k: f64,
    pub line_spacing: [f64; 2],
    pub char_offset: f64,
    /// Character Value (code point) and its selection.
    pub char_value: Option<(f64, f64)>,
    pub char_range: u32,
    pub char_align: u32,
    pub blur: [f64; 2],
    /// Variable Font Axes offsets (axis tag, user units), the first `n_axes` used.
    pub axes: [([u8; 4], f64); 4],
    pub n_axes: u8,
    /// Front / Bevel / Side / Back Color of the extruded character (Advanced 3D), by
    /// `effectcraft_model::extrude::OutlineSurface` index, and the selection each was set with.
    pub surface: [Option<[f32; 4]>; 4],
    pub surface_k: [f32; 4],
}

impl CharXf {
    /// The surface colours of an extrusion painted `base` (the character's fill or stroke):
    /// each animated surface colour blended over `base` by its selection.
    pub fn surface_colors(&self, base: [f32; 4]) -> crate::shapes::SurfaceColors {
        std::array::from_fn(|i| {
            let (c, k) = (self.surface.get(i).copied().flatten()?, self.surface_k.get(i).copied().unwrap_or(0.0));
            Some(std::array::from_fn(|d| base[d] + (c[d] - base[d]) * k))
        })
    }
    /// The variable-font axis offsets that move the outline.
    pub fn axis_deltas(&self) -> Vec<(String, f32)> {
        self.axes[..self.n_axes as usize]
            .iter()
            .filter(|(_, d)| d.abs() > 1e-6)
            .map(|(t, d)| (String::from_utf8_lossy(t).trim_end().to_string(), *d as f32))
            .collect()
    }
    fn add_axis(&mut self, tag: [u8; 4], d: f64) {
        if let Some(a) = self.axes[..self.n_axes as usize].iter_mut().find(|a| a.0 == tag) {
            a.1 += d;
        } else if (self.n_axes as usize) < self.axes.len() {
            self.axes[self.n_axes as usize] = (tag, d);
            self.n_axes += 1;
        }
    }
}

/// Animator property match ids of Front / Bevel / Side / Back Color, in
/// `effectcraft_model::extrude::OutlineSurface::ALL` order.
pub const SURFACE_ANIM_PROPS: [&str; 4] = ["frontColor", "bevelColor", "sideColor", "backColor"];

/// Animator property match id of a Variable Font Axes property (`axis_wght`).
pub const AXIS_PREFIX: &str = "axis_";

impl Default for CharXf {
    fn default() -> Self {
        CharXf {
            offset: [0.0; 3],
            anchor: [0.0; 3],
            scale: [100.0; 3],
            rotation: 0.0,
            rotation_x: 0.0,
            rotation_y: 0.0,
            skew: 0.0,
            skew_axis: 0.0,
            opacity: 100.0,
            fill: None,
            fill_k: 0.0,
            fill_hsb: [0.0; 3],
            fill_opacity: 100.0,
            stroke: None,
            stroke_k: 0.0,
            stroke_hsb: [0.0; 3],
            stroke_opacity: 100.0,
            stroke_width: 0.0,
            track_before: 0.0,
            track_after: 0.0,
            line_anchor: 0.0,
            line_anchor_k: 0.0,
            line_spacing: [0.0; 2],
            char_offset: 0.0,
            char_value: None,
            char_range: 0,
            char_align: 1,
            blur: [0.0; 2],
            axes: [([0; 4], 0.0); 4],
            n_axes: 0,
            surface: [None; 4],
            surface_k: [0.0; 4],
        }
    }
}

/// The unit a glyph belongs to for a selector's Based On, and the unit count.
fn unit_of(based: BasedOn, g: &CharGlyph, lay: &TextLayout) -> (usize, usize) {
    match based {
        BasedOn::Characters => (g.char_index, lay.chars),
        BasedOn::CharactersExcludingSpaces => (g.char_index_no_space.min(lay.chars_no_space.saturating_sub(1)), lay.chars_no_space),
        BasedOn::Words => (g.word_index, lay.words),
        BasedOn::Lines => (g.line_index, lay.lines),
    }
}

fn layer_seed(layer: &Layer, seed: f64) -> u64 {
    (seed as i64 as u64) ^ layer.id.0.wrapping_mul(0x9E37_79B9)
}

/// Range Selector parameters at the context time (fractions of `n` units).
fn range_params(ctx: &EvalCtx, layer: &Layer, sel: &PropGroup, n: usize) -> Range {
    let adv = sel.sub("advanced");
    let af = |m: &str, d: f64| adv.map(|a| ctx.f(layer, a, m, d)).unwrap_or(d);
    let units_index = adv.map(|a| ctx.e(layer, a, "units") == 1).unwrap_or(false);
    let div = if units_index { n.max(1) as f64 } else { 100.0 };
    Range {
        // Start and End stay within 0..100% (0..n in Index units); Offset within -100..100%.
        start: ctx.f(layer, sel, "start", 0.0).clamp(0.0, div) / div,
        end: ctx.f(layer, sel, "end", if units_index { n as f64 } else { 100.0 }).clamp(0.0, div) / div,
        offset: ctx.f(layer, sel, "offset", 0.0).clamp(-div, div) / div,
        amount: af("amount", 100.0) / 100.0,
        shape: Shape::from_index(adv.map(|a| ctx.e(layer, a, "shape")).unwrap_or(0)),
        smoothness: af("smoothness", 100.0) / 100.0,
        ease_high: af("easeHigh", 0.0) / 100.0,
        ease_low: af("easeLow", 0.0) / 100.0,
    }
}

/// A Range Selector as the viewer's bars see it (#1011): Based On, whether Units is Index, and
/// Start / End / Offset as the fractions the renderer uses.
pub fn range_bars(ctx: &EvalCtx, layer: &Layer, sel: &PropGroup, lay: &TextLayout) -> (BasedOn, bool, Range) {
    let adv = sel.sub("advanced");
    let based = BasedOn::from_index(adv.map(|a| ctx.e(layer, a, "basedOn")).unwrap_or(0));
    let index = adv.is_some_and(|a| ctx.e(layer, a, "units") == 1);
    (based, index, range_params(ctx, layer, sel, lay.units(based)))
}

/// The Start / End value that puts a Range Selector bar at fraction `f` of the `n` units, with
/// Offset `offset` (a fraction): the bar's place less the Offset, within 0..100%, or in whole
/// units with Units = Index.
pub fn range_value_of(f: f64, offset: f64, units_index: bool, n: usize) -> f64 {
    let v = (f - offset).clamp(0.0, 1.0);
    if units_index { (v * n as f64).round() } else { v * 100.0 }
}

/// Whether property `uid` of `layer` is a Range Selector's Start, End or Offset while its Units
/// are Index: the value is then a count of characters (words, lines), not a percentage.
pub fn in_index_units(layer: &Layer, uid: effectcraft_project::Uid) -> bool {
    let Some(sel) = layer.props.parent_of(uid).filter(|g| g.match_id == "rangeSelector") else { return false };
    let is_range_value = sel.props().any(|p| p.uid == uid && matches!(p.match_id.as_str(), "start" | "end" | "offset"));
    is_range_value && sel.prop("advanced/units").is_some_and(|u| u.value == Value::Enum(1))
}

/// Selection of every glyph by an animator's selectors, per dimension.
pub fn animator_selection(ctx: &EvalCtx, layer: &Layer, anim: &PropGroup, lay: &TextLayout) -> Vec<[f64; 3]> {
    animator_selection_within(ctx, layer, anim, lay, &SelectorBudget::new())
}

/// The Expression Selector evaluations one layer's animators may run in all: counted, not timed,
/// so the same frame renders the same on every machine.
pub struct SelectorBudget(std::cell::Cell<usize>);

impl SelectorBudget {
    pub fn new() -> SelectorBudget {
        SelectorBudget(std::cell::Cell::new(MAX_SELECTOR_EVALS))
    }

    /// Take one evaluation; `false` when none are left.
    fn take(&self) -> bool {
        let left = self.0.get();
        self.0.set(left.saturating_sub(1));
        left > 0
    }
}

impl Default for SelectorBudget {
    fn default() -> Self {
        Self::new()
    }
}

/// [`animator_selection`] drawing its Expression Selector evaluations from `budget`, which the
/// caller shares across the layer's animators.
pub fn animator_selection_within(ctx: &EvalCtx, layer: &Layer, anim: &PropGroup, lay: &TextLayout, budget: &SelectorBudget) -> Vec<[f64; 3]> {
    let sels: Vec<&PropGroup> = anim.sub("selectors").map(|s| s.groups().filter(|g| g.enabled).collect()).unwrap_or_default();
    if sels.is_empty() {
        // No selectors: every character is fully affected.
        return vec![[1.0; 3]; lay.glyphs.len()];
    }
    let mut acc: Vec<[f64; 3]> = vec![[0.0; 3]; lay.glyphs.len()];
    let lt = layer.layer_time(ctx.time).seconds();
    for (si, sel) in sels.iter().enumerate() {
        let (mode, based) = match sel.match_id.as_str() {
            "rangeSelector" => {
                let adv = sel.sub("advanced");
                (adv.map(|a| ctx.e(layer, a, "mode")).unwrap_or(0), adv.map(|a| ctx.e(layer, a, "basedOn")).unwrap_or(0))
            }
            "wigglySelector" => (ctx.e(layer, sel, "mode"), ctx.e(layer, sel, "basedOn")),
            _ => (0, ctx.e(layer, sel, "basedOn")),
        };
        let mode = Mode::from_index(mode);
        let based = BasedOn::from_index(based);
        let n = lay.units(based);
        let values: Box<dyn Fn(usize, usize, [f64; 3]) -> [f64; 3]> = match sel.match_id.as_str() {
            "rangeSelector" => {
                let r = range_params(ctx, layer, sel, n);
                let adv = sel.sub("advanced");
                let perm =
                    adv.filter(|a| ctx.b(layer, a, "randomize")).map(|a| selectors::random_order(n, layer_seed(layer, ctx.f(layer, a, "randomSeed", 0.0))));
                Box::new(move |i, n, _| {
                    let i = perm.as_ref().and_then(|p| p.get(i).copied()).unwrap_or(i);
                    [selectors::range_value(&r, i, n); 3]
                })
            }
            "wigglySelector" => {
                let w = Wiggly {
                    max: ctx.f(layer, sel, "maxAmount", 100.0) / 100.0,
                    min: ctx.f(layer, sel, "minAmount", -100.0) / 100.0,
                    wiggles_per_second: ctx.f(layer, sel, "wigglesPerSecond", 2.0),
                    correlation: ctx.f(layer, sel, "correlation", 50.0) / 100.0,
                    temporal_phase: ctx.f(layer, sel, "temporalPhase", 0.0),
                    spatial_phase: ctx.f(layer, sel, "spatialPhase", 0.0),
                    lock_dimensions: ctx.b(layer, sel, "lockDimensions"),
                    seed: layer_seed(layer, ctx.f(layer, sel, "randomSeed", 0.0)),
                };
                Box::new(move |i, _, _| [0, 1, 2].map(|d| selectors::wiggly_value(&w, lt, i, d)))
            }
            "expressionSelector" => {
                let Some(prop) = sel.get("amount") else { continue };
                // Evaluated per character (`textIndex`): the layer's cache key holds the amount
                // for the first character only, so the buffer must not outlive the session.
                if prop.has_expression()
                    && let Some(log) = ctx.reads
                {
                    log.mark_unkeyed();
                }
                // The keyframed amount, read without running its expression (the fallback when the
                // expression cannot run); an Essential Property override still applies.
                let stat = if prop.has_expression() {
                    // The expression is not run here, but an Essential Property override still wins over the base value.
                    match ctx.property_overrides.iter().rev().find(|o| o.layer == layer.id && o.prop == prop.uid) {
                        Some(o) => o.value_at_layer_time(prop, layer.layer_time(ctx.time)),
                        None => prop.value_at(layer.layer_time(ctx.time)),
                    }
                } else {
                    ctx.value(layer, prop)
                }
                .as_vec3();
                // One allowance for the whole layer (`budget`, shared by its animators): the
                // expression runs per character, so a slow expression on a long text is stopped
                // once it has failed or the layer's evaluations pass MAX_SELECTOR_EVALS.
                let stopped = std::cell::Cell::new(false);
                Box::new(move |i, n, prev| {
                    let pv = prev.map(|x| x * 100.0);
                    // Without an expression engine: the static amount scales the selection.
                    let fallback = [0, 1, 2].map(|d| stat[d] * prev[d]);
                    let r = match ctx.expr.filter(|_| prop.has_expression() && !stopped.get() && budget.take()) {
                        Some(h) => h.eval_text_selector(ctx, layer, prop, i, n, pv).unwrap_or_else(|_| {
                            stopped.set(true);
                            fallback
                        }),
                        None => fallback,
                    };
                    r.map(|x| (x / 100.0).clamp(-1.0, 1.0))
                })
            }
            _ => continue,
        };
        // The Expression Selector's result replaces the selection (it reads it as selectorValue).
        let replace = sel.match_id == "expressionSelector";
        let mut memo: std::collections::HashMap<(usize, [u64; 3]), [f64; 3]> = std::collections::HashMap::new();
        for (gi, g) in lay.glyphs.iter().enumerate() {
            let (i, n) = unit_of(based, g, lay);
            let prev = match si {
                0 if replace => [1.0; 3],
                0 => [mode.initial(); 3],
                _ => acc[gi],
            };
            let key = (i, prev.map(f64::to_bits));
            let v = *memo.entry(key).or_insert_with(|| values(i, n, prev));
            acc[gi] = if replace { v } else { [0, 1, 2].map(|d| mode.combine(prev[d], v[d])) };
        }
    }
    acc
}

/// The most Expression Selector evaluations one layer's animators run across all its characters
/// (a text of 32,768 characters under one expression selector, or fewer under several).
const MAX_SELECTOR_EVALS: usize = 32_768;
/// Evaluate animators for every glyph.
pub fn char_transforms(ctx: &EvalCtx, layer: &Layer, text: &PropGroup, lay: &TextLayout) -> Vec<CharXf> {
    let mut out = vec![CharXf::default(); lay.glyphs.len()];
    let Some(anims) = text.sub("animators") else { return out };
    let budget = SelectorBudget::new();
    for anim in anims.groups().filter(|g| g.enabled) {
        let Some(props) = anim.sub("properties") else { continue };
        let sel = animator_selection_within(ctx, layer, anim, lay, &budget);
        let get = |m: &str| props.get(m).map(|p| ctx.value(layer, p).components());
        let get1 = |m: &str| props.get(m).map(|p| ctx.value(layer, p).as_f64());
        let c3 = |v: Vec<f64>, d: f64| [v.first().copied().unwrap_or(d), v.get(1).copied().unwrap_or(d), v.get(2).copied().unwrap_or(d)];
        let pos = get("position").map(|v| c3(v, 0.0));
        let anchor = get("anchor").map(|v| c3(v, 0.0));
        let scale = get("scale").map(|v| c3(v, 100.0));
        let angles = CharacterAngles {
            rotation: get1("rotation"),
            rotation_x: get1("rotationX"),
            rotation_y: get1("rotationY"),
            skew: get1("skew"),
            skew_axis: get1("skewAxis"),
        };
        let op = get1("opacity");
        let fill = props.get("fillColor").map(|p| ctx.value(layer, p).as_color());
        let stroke = props.get("strokeColor").map(|p| ctx.value(layer, p).as_color());
        let fill_hsb = [get1("fillHue"), get1("fillSaturation"), get1("fillBrightness")];
        let stroke_hsb = [get1("strokeHue"), get1("strokeSaturation"), get1("strokeBrightness")];
        let fill_op = get1("fillOpacity");
        let stroke_op = get1("strokeOpacity");
        let sw = get1("strokeWidth");
        let tracking = get1("tracking");
        let tracking_type = props.get("trackingType").map(|p| ctx.value(layer, p).as_enum()).unwrap_or(0);
        let line_anchor = get1("lineAnchor");
        let line_spacing = props.get("lineSpacing").map(|p| ctx.value(layer, p).as_vec2());
        let char_offset = get1("characterOffset");
        let char_value = get1("characterValue");
        let char_range = props.get("characterRange").map(|p| ctx.value(layer, p).as_enum());
        let char_align = props.get("characterAlignment").map(|p| ctx.value(layer, p).as_enum());
        let blur = props.get("blur").map(|p| ctx.value(layer, p).as_vec2());
        let surface = SURFACE_ANIM_PROPS.map(|m| props.get(m).map(|p| ctx.value(layer, p).as_color()));
        let axes: Vec<([u8; 4], f64)> = props
            .props()
            .filter_map(|p| {
                let t = p.match_id.strip_prefix(AXIS_PREFIX)?;
                let mut tag = [b' '; 4];
                for (i, c) in t.bytes().take(4).enumerate() {
                    tag[i] = c;
                }
                Some((tag, ctx.value(layer, p).as_f64()))
            })
            .collect();
        for (gi, k3) in sel.iter().enumerate() {
            let k = k3[0];
            if k3.iter().all(|x| *x == 0.0) {
                continue;
            }
            let c = &mut out[gi];
            for d in 0..3 {
                if let Some(p) = pos {
                    c.offset[d] += p[d] * k3[d];
                }
                if let Some(a) = anchor {
                    c.anchor[d] += a[d] * k3[d];
                }
                if let Some(s) = scale {
                    c.scale[d] *= 1.0 + (s[d] / 100.0 - 1.0) * k3[d];
                }
            }
            angles.apply(c, k);
            if let Some(o) = op {
                // Blend toward this animator's value, so a later animator can show characters an
                // earlier one hid (Lottie files rely on it: Opacity 0 % on every character, then
                // animators at 100 % that sweep in). With one animator this is the same as before.
                c.opacity += (o - c.opacity) * k;
            }
            if let Some(f) = fill {
                c.fill = Some(f);
                c.fill_k = (c.fill_k + k as f32).clamp(0.0, 1.0);
            }
            if let Some(f) = stroke {
                c.stroke = Some(f);
                c.stroke_k = (c.stroke_k + k as f32).clamp(0.0, 1.0);
            }
            for d in 0..3 {
                if let Some(v) = fill_hsb[d] {
                    c.fill_hsb[d] += v * k;
                }
                if let Some(v) = stroke_hsb[d] {
                    c.stroke_hsb[d] += v * k;
                }
            }
            if let Some(o) = fill_op {
                c.fill_opacity *= 1.0 + (o / 100.0 - 1.0) * k;
            }
            if let Some(o) = stroke_op {
                c.stroke_opacity *= 1.0 + (o / 100.0 - 1.0) * k;
            }
            if let Some(w) = sw {
                c.stroke_width += w * k;
            }
            apply_tracking(c, tracking, tracking_type, k);
            if let Some(a) = line_anchor
                && k.abs() >= c.line_anchor_k
            {
                c.line_anchor = a;
                c.line_anchor_k = k.abs();
            }
            if let Some(l) = line_spacing {
                c.line_spacing[0] += l[0] * k;
                c.line_spacing[1] += l[1] * k;
            }
            if let Some(o) = char_offset {
                c.char_offset += o * k;
            }
            if let Some(v) = char_value {
                c.char_value = Some((v, k));
            }
            if let Some(r) = char_range {
                c.char_range = r;
            }
            if let Some(a) = char_align {
                c.char_align = a;
            }
            if let Some(b) = blur {
                c.blur[0] += (b[0] * k3[0]).abs();
                c.blur[1] += (b[1] * k3[1]).abs();
            }
            for (tag, v) in &axes {
                c.add_axis(*tag, v * k);
            }
            for ((s, sk), v) in c.surface.iter_mut().zip(&mut c.surface_k).zip(surface) {
                if let Some(v) = v {
                    *s = Some(v);
                    *sk = (*sk + k as f32).clamp(0.0, 1.0);
                }
            }
        }
    }
    out
}

/// Optional animator orientation properties; an omitted property leaves the glyph unchanged.
struct CharacterAngles {
    rotation: Option<f64>,
    rotation_x: Option<f64>,
    rotation_y: Option<f64>,
    skew: Option<f64>,
    skew_axis: Option<f64>,
}

impl CharacterAngles {
    fn apply(&self, c: &mut CharXf, k: f64) {
        if let Some(r) = self.rotation {
            c.rotation += r * k;
        }
        if let Some(r) = self.rotation_x {
            c.rotation_x += r * k;
        }
        if let Some(r) = self.rotation_y {
            c.rotation_y += r * k;
        }
        if let Some(s) = self.skew {
            c.skew += s * k;
        }
        if let Some(a) = self.skew_axis {
            c.skew_axis = a;
        }
    }
}

/// Distribute selected tracking before and/or after a glyph according to Tracking Type.
fn apply_tracking(c: &mut CharXf, tracking: Option<f64>, tracking_type: u32, k: f64) {
    if let Some(t) = tracking {
        let t = t * k;
        match tracking_type {
            1 => c.track_before += t,
            2 => c.track_after += t,
            _ => {
                c.track_before += t * 0.5;
                c.track_after += t * 0.5;
            }
        }
    }
}

/// Character Offset / Character Value substitution (None = unchanged).
pub fn substitute(ch: char, x: &CharXf) -> Option<char> {
    if ch.is_whitespace() {
        return None;
    }
    let mut code = ch as u32 as f64;
    if let Some((v, k)) = x.char_value {
        code += (v - code) * k;
    }
    let off = x.char_offset.round() as i64;
    let base = code.round().max(0.0) as u32;
    let out = if x.char_range == 1 {
        char::from_u32((base as i64 + off).max(0) as u32)
    } else {
        let c = char::from_u32(base)?;
        let wrap = |lo: char, n: i64| char::from_u32((lo as i64 + ((c as i64 - lo as i64 + off).rem_euclid(n))) as u32);
        if c.is_ascii_lowercase() {
            wrap('a', 26)
        } else if c.is_ascii_uppercase() {
            wrap('A', 26)
        } else if c.is_ascii_digit() {
            wrap('0', 10)
        } else {
            Some(c)
        }
    }?;
    (out != ch).then_some(out)
}

/// Whether measuring this text can be skipped without losing expression
/// reads or font dependencies. The bundled regular face covers printable
/// ASCII. Other characters, style runs and substitutions may use fallback.
pub(crate) fn plain_bundled_text(ctx: &EvalCtx, layer: &Layer) -> bool {
    use effectcraft_text::fonts;
    if layer.is_3d() || !ctx.property_overrides.is_empty() || !ctx.media_overrides.is_empty() || crate::cache::has_expression(&layer.props) {
        return false;
    }
    let Some(text) = layer.props.sub("text") else { return false };
    let Some(source) = text.get("sourceText") else { return false };
    let Value::Text(doc) = &source.value else { return false };
    source.keys.is_empty()
        && text.sub("animators").is_none_or(|a| a.children.is_empty())
        && doc.runs.is_empty()
        && doc.font == fonts::DEFAULT_FAMILY
        && doc.style == "Regular"
        && doc.text.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
}

/// The Source Text value at the current time.
pub fn source_text(ctx: &EvalCtx, layer: &Layer) -> Option<TextDoc> {
    let text = layer.props.sub("text")?;
    match ctx.group_value(layer, text, "sourceText")? {
        Value::Text(t) => Some(*t),
        Value::Str(s) => Some(TextDoc { text: s, ..Default::default() }),
        _ => None,
    }
}

/// Per-character 3D is on for this layer (and the layer is 3D).
pub fn per_char_3d(ctx: &EvalCtx, layer: &Layer) -> bool {
    layer.is_3d() && layer.props.sub("text").is_some_and(|t| ctx.b(layer, t, "perChar3d"))
}

/// Animator blur can read glyph pixels beyond a viewport raster window. Conservatively
/// keep the whole raster even when the current selector happens to select no characters.
pub(crate) fn animator_blur(ctx: &EvalCtx, layer: &Layer) -> bool {
    layer.props.group("text/animators").is_some_and(|anims| {
        anims.groups().filter(|anim| anim.enabled).any(|anim| {
            anim.sub("properties").and_then(|props| props.get("blur")).is_some_and(|blur| ctx.value(layer, blur).as_vec2().iter().any(|value| *value != 0.0))
        })
    })
}

/// One drawn character.
#[derive(Clone, Debug)]
pub struct PlacedGlyph {
    /// Outline in character space (the anchor pivot at the origin).
    pub local: BezPath,
    /// Character space → layer space.
    pub m: Mat4,
    pub xf: CharXf,
    pub fill: [f32; 4],
    pub stroke: [f32; 4],
    pub stroke_width: f64,
    pub join: effectcraft_path::Join,
    /// Faux Bold (or synthetic bold for a family without a bold face): how far the outline grows
    /// on every side, in character space (0 when not bold).
    pub bold: f64,
    /// The character's style fills it (Character panel fill on).
    pub apply_fill: bool,
    /// Index of the character in the text.
    pub char_index: usize,
    /// Where the pivot sits in the unanimated layout (layer space): `m · (p − rest)` carries a
    /// point of the static layout to where the animation puts this character.
    pub rest: [f64; 2],
}

fn flatten(m: &Mat4) -> Mat3 {
    let m = &m.0;
    Mat3([[m[0][0], m[0][1], m[0][3]], [m[1][0], m[1][1], m[1][3]], [0.0, 0.0, 1.0]])
}

impl PlacedGlyph {
    /// Character space → layer space, flattened to 2D (ignores Z).
    pub fn m2(&self) -> Mat3 {
        flatten(&self.m)
    }
    /// Outline in layer space (2D).
    pub fn path(&self) -> BezPath {
        effectcraft_path::transform(std::slice::from_ref(&self.local), &self.m2()).remove(0)
    }
    /// [`Self::bold`] in layer space.
    fn bold_in_layer(&self) -> f64 {
        self.bold * self.m2().mean_scale()
    }
    /// Whether [`Self::bold`] grows the outline as evenly in layer space as in character space:
    /// no bold, or a matrix that only rotates and scales uniformly.
    fn bold_is_even(&self) -> bool {
        let [[a, b, _], [c, d, _], _] = self.m2().0;
        let n = a * a + b * b + c * c + d * d;
        self.bold == 0.0 || ((a * a + c * c - b * b - d * d).abs() <= 1e-9 * n && (a * b + c * d).abs() <= 1e-9 * n)
    }
}

/// How far a circle of radius `r` reaches along x and along y once mapped by `m`.
fn axis_reach(m: &Mat3, r: f64) -> [f64; 2] {
    let [[a, b, _], [c, d, _], _] = m.0;
    [r * a.hypot(b), r * c.hypot(d)]
}

/// How far Faux Bold grows a glyph's outline on every side, as a fraction of its size: Inter
/// Regular grown by this has about the stems of Inter Bold, so synthetic bold stands in for a
/// missing bold face.
const FAUX_BOLD_RADIUS: f64 = 0.03;

/// Laid-out, animated text of a layer at the context time.
pub struct TextGeom {
    pub doc: TextDoc,
    pub glyphs: Vec<PlacedGlyph>,
    /// Fill & Stroke: 0 per character palette, 1 all fills over all strokes, 2 all strokes over
    /// all fills.
    pub fill_stroke: u32,
    pub blend: BlendMode,
}

fn adjust_color(base: [f32; 4], rgb: Option<[f32; 4]>, k: f32, hsb: [f64; 3], opacity: f64) -> [f32; 4] {
    let mut c = match rgb {
        Some(f) => [base[0] + (f[0] - base[0]) * k, base[1] + (f[1] - base[1]) * k, base[2] + (f[2] - base[2]) * k, base[3] + (f[3] - base[3]) * k],
        None => base,
    };
    if hsb != [0.0; 3] {
        let (h, s, v) = effectcraft_color::rgb_to_hsv(c[0], c[1], c[2]);
        let h = h + (hsb[0] / 360.0) as f32;
        let s = (s + (hsb[1] / 100.0) as f32).clamp(0.0, 1.0);
        let v = (v + (hsb[2] / 100.0) as f32).clamp(0.0, 1.0);
        let (r, g, b) = effectcraft_color::hsv_to_rgb(h, s, v);
        c = [r, g, b, c[3]];
    }
    c[3] *= (opacity / 100.0).clamp(0.0, 1.0) as f32;
    c
}

/// Whether `path` encloses more area clockwise than counter-clockwise. A path with no inside (a
/// symmetric figure-eight) does not, whatever rounding leaves of its area.
fn runs_clockwise(path: &BezPath) -> bool {
    let bounds = kurbo::Shape::bounding_box(path);
    kurbo::Shape::area(path) > bounds.area() * 1e-9
}

/// The mask path chosen in Path Options (layer space), measured.
fn text_path(ctx: &EvalCtx, layer: &Layer, text: &PropGroup) -> Option<(PathMeasure, bool, bool, f64, f64)> {
    let po = text.sub("pathOptions")?;
    let k = ctx.e(layer, po, "path") as usize;
    if k == 0 {
        return None;
    }
    let mask = layer.masks()?.groups().nth(k - 1)?;
    let Some(Value::Path(sp)) = ctx.group_value(layer, mask, "path") else { return None };
    let bp = effectcraft_path::to_kurbo(&sp);
    let clockwise_loop = sp.closed && runs_clockwise(&bp);
    let pm = PathMeasure::new(&bp, ctx.b(layer, po, "reversePath") != clockwise_loop);
    if pm.is_empty() {
        return None;
    }
    let perpendicular = po.get("perpendicular").map(|p| ctx.value(layer, p).as_bool()).unwrap_or(true);
    Some((pm, perpendicular, ctx.b(layer, po, "forceAlignment"), ctx.f(layer, po, "firstMargin", 0.0), ctx.f(layer, po, "lastMargin", 0.0)))
}

/// Where the characters of `doc`, the text being edited on the layer, are drawn. When the layer
/// draws that text, its placement; when it draws other text (an expression rewrites it), `doc`
/// laid out where it stands, as character positions in one text say nothing about the other.
pub fn edited_text_placement(ctx: &EvalCtx, layer: &Layer, doc: &TextDoc) -> TextPlacement {
    drawn_placement(ctx, layer)
        .filter(|(drawn, _)| drawn.text == doc.text)
        .map(|(_, placement)| placement)
        .unwrap_or_else(|| TextPlacement::straight(doc, layout_doc(doc)))
}

/// The text the layer draws, and where its characters are drawn: its unanimated layout, and for
/// every character the map from that layout (layer space) to where animators and Path Options put it.
fn drawn_placement(ctx: &EvalCtx, layer: &Layer) -> Option<(TextDoc, TextPlacement)> {
    let text = layer.props.sub("text")?;
    let animated = text.sub("animators").is_some_and(|a| a.groups().next().is_some());
    let on_path = text.sub("pathOptions").is_some_and(|po| ctx.e(layer, po, "path") != 0);
    if !animated && !on_path {
        let doc = source_text(ctx, layer)?;
        let placement = TextPlacement::straight(&doc, layout_doc(&doc));
        return Some((doc, placement));
    }
    let (geom, placed) = geom_and_placement(ctx, layer, Outlines::Skip)?;
    let placement = TextPlacement::new(&geom.doc, placed);
    Some((geom.doc, placement))
}

/// A paragraph's alignment: 0 left, 1 centre, 2 right (a justified paragraph by its last line).
fn align_index(j: Justify) -> u8 {
    match j {
        Justify::Center | Justify::JustifyLastCenter => 1,
        Justify::Right | Justify::JustifyLastRight => 2,
        _ => 0,
    }
}

/// Note the font files `lay` is drawn with in [`EvalCtx::reads`] (#3184), each with its identity
/// as its bytes were read, so a cache entry of the text is checked against them. What the
/// files can't vouch for makes the list incomplete: a family that is not installed (installing
/// it changes the text), a character drawn with a fallback face or with none (another installed
/// font could take it), a font from memory.
fn note_fonts(ctx: &EvalCtx, lay: &TextLayout) {
    note_layout_fonts(ctx, &lay.styles, &lay.layout);
}

/// A character put in by Character Offset or Character Value (`ch`, in style `st`), outside a
/// relayout: its outline and advance, with the font it is drawn with noted as [`note_fonts`] does
/// (the run's face may not have it: a fallback face then draws it).
fn substituted_glyph(ctx: &EvalCtx, st: &effectcraft_keyframe::CharStyle, ch: char) -> (BezPath, f64) {
    if ctx.reads.is_some() {
        // (the layout `char_glyph_style` makes, served from the layout cache there)
        let lay = effectcraft_text::layout_text(&ch.to_string(), &effectcraft_text::text_style(st), &effectcraft_text::ParagraphStyle::default());
        note_layout_fonts(ctx, std::slice::from_ref(st), &lay);
    }
    char_glyph_style(st, ch)
}

/// [`note_fonts`] for `layout`, whose glyphs' runs index `styles`.
fn note_layout_fonts(ctx: &EvalCtx, styles: &[effectcraft_keyframe::CharStyle], layout: &effectcraft_text::Layout) {
    use crate::reads::{FileStamp, ReadFile};
    use effectcraft_text::fonts;
    let Some(log) = ctx.reads else { return };
    let resolved: Vec<fonts::Resolved> = styles.iter().map(|s| fonts::resolve(&s.font, &s.style)).collect();
    if resolved.iter().any(|r| r.missing) {
        log.mark_incomplete();
    }
    // Each run's face, glyphs or not: an empty paragraph's face sets its line's metrics (in a
    // box, the first baseline that places every later line).
    let mut faces: Vec<fonts::FaceId> = Vec::new();
    for r in &resolved {
        if !faces.contains(&r.face) {
            faces.push(r.face);
        }
    }
    for g in &layout.glyphs {
        if g.id == 0 || resolved.get(g.run).is_none_or(|r| r.face != g.face) {
            log.mark_incomplete();
        }
        if !faces.contains(&g.face) {
            faces.push(g.face);
        }
    }
    for id in faces {
        let face = fonts::face(id);
        match &face.info.data {
            fonts::FaceData::Static(_) => {}
            fonts::FaceData::Shared(_) => log.mark_incomplete(),
            fonts::FaceData::File(_) => {
                if let Some((path, meta)) = face.file_read() {
                    let stamp = meta.map_or(FileStamp::Missing, FileStamp::of_metadata);
                    log.note(ReadFile::new(path.to_string_lossy().as_ref(), stamp));
                }
            }
        }
    }
}

/// The glyphs of a line (in visual order) without its logically trailing white space, which
/// bidi puts at the visual right of a left-to-right line and the visual left of a right-to-left
/// one: the whole line if it is all white space.
fn line_content(glyphs: &[CharGlyph], line: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let Some(last_char) = line.clone().filter(|&gi| !glyphs[gi].is_space).map(|gi| glyphs[gi].char_index).max() else { return line };
    let mut content = line.filter(|&gi| glyphs[gi].char_index <= last_char);
    let first = content.next().unwrap_or_default();
    first..content.next_back().unwrap_or(first) + 1
}

/// The glyph index range of each line, in visual order.
fn line_spans(glyphs: &[CharGlyph]) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        let line = glyphs.get(start)?.line_index;
        let end = start + glyphs[start..].iter().take_while(|g| g.line_index == line).count();
        let span = start..end;
        start = end;
        Some(span)
    })
}

/// What a forced loop changes in each character's slot (its advance, in pixels). On each line's
/// last visible character, `closing` is the gap across the loop's seam: the tracking after it and
/// the manual kern the first character would have had, as every other gap has. `trim` is the kern
/// of the space after it on a line with trailing white space: the advance includes it, but the
/// visible content's fit must not.
#[derive(Default)]
struct LoopGaps {
    closing: Vec<f64>,
    trim: Vec<f64>,
}

impl LoopGaps {
    /// The change to a character's advance that its slot on the loop takes.
    fn fit(&self, gi: usize) -> f64 {
        self.closing[gi] - self.trim[gi]
    }
}

/// The closing gaps and trims of each line of a forced loop (none unless `forced_loop`).
fn loop_gaps(lay: &TextLayout, forced_loop: bool) -> LoopGaps {
    let n = lay.glyphs.len();
    let mut gaps = LoopGaps { closing: vec![0.0; n], trim: vec![0.0; n] };
    if !forced_loop {
        return gaps;
    }
    let style = |gi: usize| lay.styles.get(lay.glyphs[gi].run).map(effectcraft_text::text_style);
    for line in line_spans(&lay.glyphs) {
        let content = line_content(&lay.glyphs, line.clone());
        let visible = content.clone().filter(|&gi| !lay.glyphs[gi].is_space).count();
        if visible == 0 {
            continue;
        }
        let tail = content.end - 1;
        if tail + 1 < line.end {
            gaps.trim[tail] = lay.glyphs[tail + 1].space_before;
        }
        // A line of one visible character is not fitted (it stays on First Margin), so it has no
        // closing gap to make up.
        if visible > 1 {
            let tracking = style(tail).map_or(0.0, |st| f64::from(st.tracking_step()));
            let kern = style(content.start).map_or(0.0, |st| f64::from(st.manual_kern_step()));
            gaps.closing[tail] = tracking + kern;
        }
    }
    gaps
}

/// The arc-length offset of every character on a path, line by line (see
/// [`path_text::arc_positions`]); `origin` and `slot` give a character's origin and slot.
fn arc_offsets(
    lay: &TextLayout,
    xfs: &[CharXf],
    fit: &path_text::PathFit,
    align: u8,
    origin: impl Fn(usize) -> [f64; 2],
    slot: impl Fn(usize) -> f64,
) -> Vec<f64> {
    let mut arc = vec![0.0f64; lay.glyphs.len()];
    for span in line_spans(&lay.glyphs) {
        let line = lay.glyphs[span.start].line_index;
        let content = line_content(&lay.glyphs, span.clone());
        let (first, last) = (content.start, content.end - 1);
        let xs: Vec<f64> = span.clone().map(|gi| origin(gi)[0] + slot(gi) / 2.0).collect();
        let ends = [origin(first)[0] - xfs[first].track_before, origin(last)[0] + slot(last) + xfs[last].track_after];
        let lb = lay.line_boxes.get(line).copied().unwrap_or([0.0; 4]);
        let visible = first - span.start..last + 1 - span.start;
        let pos = path_text::arc_positions(&xs, visible, [lb[0], lb[0] + lb[2]], ends, align, fit);
        arc[span.clone()].copy_from_slice(&pos);
    }
    arc
}

/// Lay out and animate a text layer.
pub fn text_geom(ctx: &EvalCtx, layer: &Layer) -> Option<TextGeom> {
    text_geom_placed(ctx, layer).map(|(geom, _)| geom)
}

fn text_geom_placed(ctx: &EvalCtx, layer: &Layer) -> Option<(TextGeom, Placed)> {
    geom_and_placement(ctx, layer, Outlines::Build)
}

/// Whether [`geom_and_placement`] draws the characters or only places them (for picking).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outlines {
    Build,
    Skip,
}

fn geom_and_placement(ctx: &EvalCtx, layer: &Layer, outlines: Outlines) -> Option<(TextGeom, Placed)> {
    let doc = source_text(ctx, layer)?;
    let text = layer.props.sub("text")?;
    let lay = layout_doc(&doc);
    note_fonts(ctx, &lay);
    let xfs = char_transforms(ctx, layer, text, &lay);
    let three = per_char_3d(ctx, layer);
    let more = text.sub("moreOptions");
    let grouping = more.map(|m| ctx.e(layer, m, "anchorGrouping")).unwrap_or(0);
    let galign = more.map(|m| ctx.v2(layer, m, "groupingAlignment", [0.0; 2])).unwrap_or([0.0; 2]);
    let fill_stroke = more.map(|m| ctx.e(layer, m, "fillStroke")).unwrap_or(0);
    let blend_idx = more.map(|m| ctx.e(layer, m, "interCharBlend")).unwrap_or(0) as usize;
    let blend = effectcraft_project::build::INTER_CHAR_BLEND_MODES.get(blend_idx).and_then(|n| BlendMode::from_name(n)).unwrap_or_default();

    // Character substitutions (Character Offset / Value). Adjust Kerning re-lays out the text.
    let mut subs: Vec<Option<char>> = lay.glyphs.iter().zip(&xfs).map(|(g, x)| substitute(g.ch, x)).collect();
    let relayout = subs.iter().zip(&xfs).any(|(s, x)| s.is_some() && x.char_align == 3);
    let (lay, xfs) = if relayout {
        let mut chars: Vec<char> = doc.text.chars().collect();
        for (g, s) in lay.glyphs.iter().zip(&subs) {
            if let (Some(c), Some(slot)) = (s, chars.get_mut(g.char_index)) {
                *slot = *c;
            }
        }
        // Same character count: the style runs still line up.
        let d2 = TextDoc { text: chars.into_iter().collect(), ..doc.clone() };
        let l2 = layout_doc(&d2);
        note_fonts(ctx, &l2);
        let by_char: std::collections::HashMap<usize, CharXf> = lay.glyphs.iter().zip(&xfs).map(|(g, x)| (g.char_index, *x)).collect();
        let x2: Vec<CharXf> = l2.glyphs.iter().map(|g| by_char.get(&g.char_index).copied().unwrap_or_default()).collect();
        subs = vec![None; l2.glyphs.len()];
        (l2, x2)
    } else {
        (lay, xfs)
    };

    // Variable Font Axes: the advance at the animated design-space position (later characters
    // on the line move with it).
    let n = lay.glyphs.len();
    let vadv: Vec<f64> = (0..n)
        .map(|gi| match (subs[gi], xfs[gi].axis_deltas()) {
            (None, d) if !d.is_empty() => effectcraft_text::variable::char_advance_delta(&lay.glyphs[gi], &d).unwrap_or(0.0),
            _ => 0.0,
        })
        .collect();
    let advance = |gi: usize| lay.glyphs[gi].advance + vadv[gi];
    // A line's last glyph reaches past the content when it is a trailing space (layout_doc gives it
    // its own width, for its place on a path). Anchor grouping reads it only up to the content's end,
    // as it did before, so a group's pivot does not move with the trailing white space.
    let grouping_advance = |gi: usize| match (lay.layout.glyphs.get(gi), lay.layout.lines.get(lay.glyphs[gi].line_index)) {
        (Some(lg), Some(line)) if gi + 1 == line.glyphs.end => lay.glyphs[gi].advance.min(f64::from(line.x + line.width - lg.x)) + vadv[gi],
        _ => advance(gi),
    };
    // Tracking (before / after each character) and Line Anchor, per line. Without a Line Anchor
    // a line grows from where its paragraph's alignment pins it (left, centre or right).
    let paras = doc.paras();
    let on_path = text_path(ctx, layer, text);
    let path_fit = on_path.as_ref().map(|(pm, _, force, fm, lm)| path_text::PathFit {
        length: pm.length(),
        closed: pm.closed,
        first_margin: *fm,
        last_margin: *lm,
        force: *force,
    });
    // Only a line spread round the whole loop closes it with tracking; on a partial arc the last
    // visible pivot sits on Last Margin, as on an open path.
    let forced_loop = path_fit.is_some_and(|fit| fit.spans_loop());
    let gaps = loop_gaps(&lay, forced_loop);
    let mut shift = vec![0.0f64; n];
    for span in line_spans(&lay.glyphs) {
        let (li_start, li_end) = (span.start, span.end);
        let line = lay.glyphs[li_start].line_index;
        let mut pen = 0.0;
        let justify = lay.layout.lines.get(line).and_then(|l| paras.get(l.para)).map_or(doc.justify, |p| p.justify);
        let (mut la, mut la_k) = (50.0 * f64::from(align_index(justify)), 0.0);
        for gi in li_start..li_end {
            let x = &xfs[gi];
            // An animator's Tracking Amount is in pixels, whatever the font size (After Effects
            // 2026: Amount 30 adds 30 px between selected characters at 80 px and at 40 px), unlike
            // the Character panel's tracking in 1/1000 em.
            pen += x.track_before;
            shift[gi] = pen;
            pen += x.track_after + vadv[gi] + gaps.closing[gi];
            if x.line_anchor_k > la_k {
                la = x.line_anchor;
                la_k = x.line_anchor_k;
            }
        }
        let back = pen * la / 100.0;
        for s in &mut shift[li_start..li_end] {
            *s -= back;
        }
    }

    // Glyph origins after tracking / line spacing, and pivots by anchor point grouping.
    let origin = |gi: usize| -> [f64; 2] {
        let g = &lay.glyphs[gi];
        let x = &xfs[gi];
        [g.origin.x + shift[gi] + x.line_spacing[0] * g.line_index as f64, g.origin.y + x.line_spacing[1] * g.line_index as f64]
    };
    let group_key = |g: &CharGlyph| -> usize {
        match grouping {
            1 => g.word_index * 4096 + g.line_index,
            2 => g.line_index,
            3 => 0,
            _ => usize::MAX,
        }
    };
    let mut extents: std::collections::HashMap<usize, [f64; 4]> = std::collections::HashMap::new();
    if grouping != 0 {
        // A line's logically trailing white space is not part of its group, at either visual end:
        // right-to-left text puts it before the content, where its origin would widen the group.
        let mut last_content = vec![None; lay.lines];
        for g in &lay.glyphs {
            if !g.is_space
                && let Some(slot) = last_content.get_mut(g.line_index)
            {
                *slot = Some(slot.map_or(g.char_index, |last: usize| last.max(g.char_index)));
            }
        }
        for gi in 0..n {
            let g = &lay.glyphs[gi];
            if g.is_space && (grouping == 1 || last_content.get(g.line_index).copied().flatten().is_some_and(|last| g.char_index > last)) {
                continue;
            }
            let o = origin(gi);
            let e = extents.entry(group_key(g)).or_insert([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY]);
            e[0] = e[0].min(o[0]);
            e[2] = e[2].max(o[0] + grouping_advance(gi));
            e[1] = e[1].min(o[1]);
            e[3] = e[3].max(o[1]);
        }
    }

    // Path Options.
    let align = align_index(doc.justify);
    let first_baseline = lay.line_boxes.first().map(|b| b[1]).unwrap_or(0.0);
    let slot = |gi: usize| advance(gi) + gaps.fit(gi);
    let arc = match &path_fit {
        Some(fit) => arc_offsets(&lay, &xfs, fit, align, origin, slot),
        None => vec![0.0f64; n],
    };

    let base = doc.base_style();
    let mut glyphs = Vec::with_capacity(n);
    let mut frames: Vec<Option<Mat3>> = vec![None; lay.chars];
    for gi in 0..n {
        let g = &lay.glyphs[gi];
        let mut x = xfs[gi];
        if !three {
            x.offset[2] = 0.0;
            x.anchor[2] = 0.0;
            x.scale[2] = 100.0;
            x.rotation_x = 0.0;
            x.rotation_y = 0.0;
        }
        let o = origin(gi);
        let st = lay.styles.get(g.run).unwrap_or(&base);
        let size = st.size;
        // The slot the pivot sits in: the advance, with the closing gap of a loop's last character.
        let adv = advance(gi) + gaps.fit(gi);
        let pivot = match extents.get(&group_key(g)) {
            Some(e) if grouping != 0 => [(e[0] + e[2]) / 2.0 + galign[0] / 100.0 * (e[2] - e[0]), (e[1] + e[3]) / 2.0 + galign[1] / 100.0 * size],
            _ => [o[0] + adv / 2.0 + galign[0] / 100.0 * adv, o[1] + galign[1] / 100.0 * size],
        };
        // Rx · Ry · Rz (Z turns first): the order After Effects gives a 3D layer's X / Y / Z
        // Rotation too. #1876 moves layers to it with a helper, `Mat4::rotation_xyz`; once both
        // land, this should call that helper (one convention, one place).
        let char_m = Mat4::rotate_x(x.rotation_x)
            * Mat4::rotate_y(x.rotation_y)
            * Mat4::rotate_z(x.rotation)
            * Mat4::from_mat3_affine(&Mat3::skew_deg(-x.skew, x.skew_axis))
            * Mat4::scale(Vec3::from(x.scale) / 100.0)
            * Mat4::translate(-Vec3::from(x.anchor));
        let m = match &on_path {
            Some((pm, perp, ..)) => {
                // Position X slides along the path, Y moves off it.
                let char_center = o[0] + adv / 2.0;
                let s = arc[gi] + (pivot[0] - char_center) + x.offset[0];
                let (p, ang) = path_text::place(pm, s, pivot[1] - first_baseline + x.offset[1], *perp);
                Mat4::translate(vec3(p.x, p.y, x.offset[2])) * Mat4::rotate_z(ang) * char_m
            }
            None => Mat4::translate(vec3(pivot[0] + x.offset[0], pivot[1] + x.offset[1], x.offset[2])) * char_m,
        };
        let rest = [pivot[0] - (o[0] - g.origin.x), pivot[1] - (o[1] - g.origin.y)];
        keep_first_frame(frames.get_mut(g.char_index), &m, rest);
        if g.is_space || outlines == Outlines::Skip {
            continue;
        }
        // Outline (substituted characters aligned in the original slot).
        let outline = match subs[gi] {
            Some(c) => {
                let (p, a) = substituted_glyph(ctx, st, c);
                let dx = match x.char_align {
                    0 => 0.0,
                    2 => adv - a,
                    _ => (adv - a) / 2.0,
                };
                kurbo::Affine::translate((dx, 0.0)) * p
            }
            // Variable Font Axes: the outline redrawn at the animated design-space position.
            None => match x.axis_deltas() {
                d if !d.is_empty() => effectcraft_text::variable::char_outline_varied(g, &d).unwrap_or_else(|| g.path.clone()),
                _ => g.path.clone(),
            },
        };
        if outline.elements().is_empty() {
            continue;
        }
        // Outline relative to the pivot.
        let local = kurbo::Affine::translate((o[0] - pivot[0], o[1] - pivot[1])) * outline;
        let fill = adjust_color(st.fill, x.fill, x.fill_k, x.fill_hsb, x.fill_opacity);
        let stroke = adjust_color(st.stroke, x.stroke, x.stroke_k, x.stroke_hsb, x.stroke_opacity);
        let base_stroke_w = if st.apply_stroke { st.stroke_width } else { 0.0 };
        glyphs.push(PlacedGlyph {
            local,
            m,
            xf: x,
            fill,
            stroke,
            stroke_width: (base_stroke_w + x.stroke_width).max(0.0),
            join: path_join(doc.line_join),
            bold: if g.synth_bold { FAUX_BOLD_RADIUS * g.size } else { 0.0 },
            apply_fill: st.apply_fill,
            char_index: g.char_index,
            rest,
        });
    }
    let fallback = empty_text_frame(&lay, on_path.as_ref(), align);
    let placed = Placed { layout: lay, frames, fallback, on_path: on_path.is_some() };
    Some((TextGeom { doc, glyphs, fill_stroke, blend }, placed))
}

fn keep_first_frame(slot: Option<&mut Option<Mat3>>, m: &Mat4, rest: [f64; 2]) {
    if let Some(slot @ None) = slot {
        *slot = Some(flatten(m) * Mat3::translate(vec2(-rest[0], -rest[1])));
    }
}

/// Where empty text's caret goes: on a path, where its first character would be drawn.
fn empty_text_frame(lay: &TextLayout, on_path: Option<&(PathMeasure, bool, bool, f64, f64)>, align: u8) -> Mat3 {
    let (Some((pm, perp, force, fm, lm)), 0, Some(lb)) = (on_path, lay.chars, lay.line_boxes.first()) else { return Mat3::IDENTITY };
    let fit = path_text::PathFit { length: pm.length(), closed: pm.closed, first_margin: *fm, last_margin: *lm, force: *force };
    let s = path_text::arc_positions(&[lb[0]], 0..1, [lb[0], lb[0] + lb[2]], [lb[0]; 2], align, &fit)[0];
    let (p, ang) = path_text::place(pm, s, 0.0, *perp);
    Mat3::translate(vec2(p.x, p.y)) * Mat3::rotate_deg(ang) * Mat3::translate(vec2(-lb[0], -lb[1]))
}

/// Outlines of all glyphs in layer space with their animation state (for text → shapes, bounds
/// and hit testing).
pub fn glyph_paths(ctx: &EvalCtx, layer: &Layer) -> Vec<(BezPath, CharXf)> {
    #[cfg(test)]
    tests::GLYPH_PATH_CALLS.set(tests::GLYPH_PATH_CALLS.get() + 1);
    text_geom(ctx, layer).map(|t| t.glyphs.iter().map(|g| (g.path(), g.xf)).collect()).unwrap_or_default()
}

fn path_join(j: effectcraft_keyframe::LineJoin) -> effectcraft_path::Join {
    use effectcraft_keyframe::LineJoin;
    match j {
        LineJoin::Miter => effectcraft_path::Join::Miter,
        LineJoin::Round => effectcraft_path::Join::Round,
        LineJoin::Bevel => effectcraft_path::Join::Bevel,
    }
}

/// One paint pass of a glyph: fill (false) or stroke (true).
type Pass = (usize, bool);

fn passes(geom: &TextGeom) -> Vec<Pass> {
    let doc = &geom.doc;
    let n = geom.glyphs.len();
    let fill_on = |i: usize| geom.glyphs[i].apply_fill;
    let has_stroke = |i: usize| geom.glyphs[i].stroke_width > 0.0;
    let mut v = Vec::with_capacity(n * 2);
    match geom.fill_stroke {
        1 => {
            v.extend((0..n).filter(|i| has_stroke(*i)).map(|i| (i, true)));
            v.extend((0..n).filter(|i| fill_on(*i)).map(|i| (i, false)));
        }
        2 => {
            v.extend((0..n).filter(|i| fill_on(*i)).map(|i| (i, false)));
            v.extend((0..n).filter(|i| has_stroke(*i)).map(|i| (i, true)));
        }
        _ => {
            for i in 0..n {
                let f = fill_on(i).then_some((i, false));
                let s = has_stroke(i).then_some((i, true));
                if doc.stroke_over_fill {
                    v.extend(f);
                    v.extend(s);
                } else {
                    v.extend(s);
                    v.extend(f);
                }
            }
        }
    }
    v
}

/// Coverage of the outline grown by `d` on every side (shrunk when `d` is negative): the fill
/// merged with, or cut by, a round stroke `2|d|` wide, which keeps the edges anti-aliased.
fn grown_coverage(paths: &[BezPath], mm: &Mat3, w: u32, h: u32, d: f64) -> Mask {
    let mut cov = effectcraft_path::fill_coverage(paths, mm, w, h, FillRule::NonZero);
    if d.abs() < 1e-9 {
        return cov;
    }
    let st = StrokeStyle { width: 2.0 * d.abs(), join: effectcraft_path::Join::Round, ..Default::default() };
    let ring = effectcraft_path::stroke_coverage(paths, &st, mm, w, h);
    for (c, r) in cov.data.iter_mut().zip(&ring.data) {
        *c = if d > 0.0 { c.max(*r) } else { c.min(1.0 - r) };
    }
    cov
}

/// Rasterize one pass of a glyph — or of a run of glyphs painted alike, as one outline — (paths
/// mapped into target pixels by `m`) into a premultiplied patch over the target rect, blurred
/// when the character has Blur. `bold` is the glyph's Faux Bold in the paths' space.
fn raster_pass(g: &PlacedGlyph, stroke: bool, paths: &[BezPath], m: &Mat3, rect: [i64; 4], blur_px: [f64; 2], bold: f64) -> Image {
    let (w, h) = ((rect[2] - rect[0]) as u32, (rect[3] - rect[1]) as u32);
    let mm = Mat3::translate(vec2(-rect[0] as f64, -rect[1] as f64)) * *m;
    let cov = if stroke && bold > 0.0 {
        // The stroke of the bold outline: the band between it grown and shrunk by half the width.
        let half = g.stroke_width / 2.0;
        let mut outer = grown_coverage(paths, &mm, w, h, bold + half);
        let inner = grown_coverage(paths, &mm, w, h, bold - half);
        for (o, i) in outer.data.iter_mut().zip(&inner.data) {
            *o = o.min(1.0 - i);
        }
        outer
    } else if stroke {
        let st = StrokeStyle { width: g.stroke_width, join: g.join, ..Default::default() };
        effectcraft_path::stroke_coverage(paths, &st, &mm, w, h)
    } else {
        grown_coverage(paths, &mm, w, h, bold)
    };
    let col = if stroke { g.stroke } else { g.fill };
    let op = (g.xf.opacity / 100.0).clamp(0.0, 1.0) as f32;
    let a = col[3] * op;
    let mut img = Image::new(w, h);
    for (px, c) in img.data.iter_mut().zip(&cov.data) {
        let k = c * a;
        if k > 0.0 {
            *px = [col[0] * k, col[1] * k, col[2] * k, k];
        }
    }
    if blur_px[0] > 0.05 || blur_px[1] > 0.05 {
        img = effectcraft_raster::gaussian_blur(&img, blur_px[0] / 2.0, blur_px[1] / 2.0, false);
    }
    img
}

fn blit(dst: &mut Image, src: &Image, at: [i64; 2], mode: BlendMode) {
    for y in 0..src.height as i64 {
        let ty = y + at[1];
        if ty < 0 || ty >= dst.height as i64 {
            continue;
        }
        for x in 0..src.width as i64 {
            let tx = x + at[0];
            if tx < 0 || tx >= dst.width as i64 {
                continue;
            }
            let s = src.data[(y * src.width as i64 + x) as usize];
            if s[3] <= 0.0 && s[0] == 0.0 && s[1] == 0.0 && s[2] == 0.0 {
                continue;
            }
            let d = &mut dst.data[(ty * dst.width as i64 + tx) as usize];
            *d = effectcraft_color::blend_pixel(mode, *d, s, 0.5);
        }
    }
}

/// An opaque, unblurred fill pass: where such fills of one colour touch or overlap, compositing
/// them one by one would let their anti-aliased edges show the background through.
fn solid_fill(g: &PlacedGlyph, stroke: bool) -> bool {
    !stroke && g.xf.blur == [0.0; 2] && g.fill[3] >= 1.0 && g.xf.opacity >= 100.0
}

/// The passes in drawing order, consecutive opaque fills of one colour gathered into a run that
/// is rasterised as one outline, as After Effects draws a line of text: glyphs that touch (the
/// crossbars of "ff") or overlap join without a seam (#415). Under an Inter-Character Blending
/// mode other than Normal every character is still composited onto the others on its own.
fn runs(geom: &TextGeom) -> Vec<(Vec<usize>, bool)> {
    let mut out: Vec<(Vec<usize>, bool)> = vec![];
    for (gi, stroke) in passes(geom) {
        let g = &geom.glyphs[gi];
        if g.xf.opacity <= 0.0 {
            continue;
        }
        // A run grows its outline in layer space by one radius, which matches each glyph grown in
        // its own space only when the bold stays round there.
        if geom.blend == BlendMode::Normal
            && solid_fill(g, stroke)
            && g.bold_is_even()
            && let Some((run, false)) = out.last_mut()
            && run.last().is_some_and(|&p| {
                let q = &geom.glyphs[p];
                solid_fill(q, false) && q.fill == g.fill && q.bold_is_even() && (q.bold_in_layer() - g.bold_in_layer()).abs() < 1e-6
            })
        {
            run.push(gi);
            continue;
        }
        out.push((vec![gi], stroke));
    }
    out
}

/// Draw glyphs (paths mapped by `to_px` from layer space into `img`).
fn draw_glyphs(geom: &TextGeom, img: &mut Image, to_px: &Mat3, s: f64, only: Option<usize>) {
    let (w, h) = (img.width as i64, img.height as i64);
    let runs = match only {
        Some(o) => passes(geom).into_iter().filter(|(gi, _)| *gi == o && geom.glyphs[*gi].xf.opacity > 0.0).map(|(gi, st)| (vec![gi], st)).collect(),
        None => runs(geom),
    };
    for (run, stroke) in runs {
        let Some(g) = run.first().map(|&gi| &geom.glyphs[gi]) else { continue };
        // One glyph is drawn from its own outline; a run from its glyphs' outlines in layer
        // space, all wound the same way so overlaps add up instead of cancelling (NonZero).
        let local = Cow::Borrowed(std::slice::from_ref(&g.local));
        let (paths, m, bold): (Cow<[BezPath]>, Mat3, f64) = match (only, run.as_slice()) {
            (Some(_), _) => (local, *to_px, g.bold),
            (None, [_]) => (local, *to_px * g.m2(), g.bold),
            (None, _) => {
                let wound = |p: BezPath| if kurbo::Shape::area(&p) < 0.0 { p.reverse_subpaths() } else { p };
                (Cow::Owned(run.iter().map(|&gi| wound(geom.glyphs[gi].path())).collect()), *to_px, g.bold_in_layer())
            }
        };
        let Some(b) = effectcraft_path::bounds(&paths) else { continue };
        let blur = [g.xf.blur[0] * s, g.xf.blur[1] * s];
        // Stroke and bold grow the outline in the paths' space: under a non-uniform `m` they reach
        // further along one axis than the other.
        let [px, py] = axis_reach(&m, g.stroke_width + 2.0 * bold);
        let pad = 2.0 + blur[0].max(blur[1]) * 1.5;
        let r = m.map_rect(&effectcraft_geom::Rect::new(b.x0, b.y0, b.x1, b.y1));
        let rect = [
            ((r.x0 - px - pad).floor() as i64).max(0),
            ((r.y0 - py - pad).floor() as i64).max(0),
            ((r.x1 + px + pad).ceil() as i64).min(w),
            ((r.y1 + py + pad).ceil() as i64).min(h),
        ];
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            continue;
        }
        let patch = raster_pass(g, stroke, &paths, &m, rect, blur, bold);
        blit(img, &patch, [rect[0], rect[1]], if only.is_some() { BlendMode::Normal } else { geom.blend });
    }
}

/// Buffer pixels kept around a clip (see [`raster_window`]).
const CLIP_PAD: f64 = 24.0;

/// The buffer for content bounds `b` (layer space) at scale `s`: (width, height, layer → buffer
/// offset), two pixels of padding around it. With `clip`, only the pixels of that grid inside
/// `clip`, padded by [`CLIP_PAD`]: a whole-pixel window of the whole buffer's grid. Its pixels are
/// the whole buffer's, except that a glyph cut by the window is rasterised from the window's edge:
/// tiny-skia's 4 × 4 anti-aliasing then lands a sub-sample differently on a few edge pixels, up to
/// a dozen rows in from that edge — inside the padding, out of the frame. `None` when `clip`
/// misses the content.
pub(crate) fn raster_window(b: kurbo::Rect, s: f64, clip: Option<kurbo::Rect>) -> Option<(u32, u32, [f64; 2])> {
    let (full_w, full_h) = ((b.width() * s).ceil() + 4.0, (b.height() * s).ceil() + 4.0);
    let full = [-b.x0 * s + 2.0, -b.y0 * s + 2.0];
    let (x0, y0, x1, y1) = match clip {
        None => (0.0, 0.0, full_w, full_h),
        // Nothing shows (behind the camera).
        Some(c) if c.area() <= 0.0 => return None,
        Some(c) => (
            (c.x0 * s + full[0] - CLIP_PAD).floor().max(0.0),
            (c.y0 * s + full[1] - CLIP_PAD).floor().max(0.0),
            (c.x1 * s + full[0] + CLIP_PAD).ceil().min(full_w),
            (c.y1 * s + full[1] + CLIP_PAD).ceil().min(full_h),
        ),
    };
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let w = ((x1 - x0) as u32).clamp(1, 16384);
    let h = ((y1 - y0) as u32).clamp(1, 16384);
    Some((w, h, [full[0] - x0, full[1] - y0]))
}

/// Render a text layer into a layer-space buffer at scale `s`.
pub fn render(ctx: &EvalCtx, layer: &Layer, s: f64) -> Buf {
    render_in(ctx, layer, s, None)
}

/// [`render`], only the part of the layer inside `clip` (layer space; the part the output shows,
/// see `Renderer::raster_clip`).
pub fn render_in(ctx: &EvalCtx, layer: &Layer, s: f64, clip: Option<kurbo::Rect>) -> Buf {
    let empty = || Buf { img: Image::new(1, 1), offset: [0.0; 2], scale: s };
    let Some(geom) = text_geom(ctx, layer) else { return empty() };
    let mut bounds: Option<kurbo::Rect> = None;
    for g in &geom.glyphs {
        if let Some(b) = effectcraft_path::bounds(&[g.path()]) {
            let [bx, by] = axis_reach(&g.m2(), 2.0 * g.bold);
            let pad = g.stroke_width + 2.0 + g.xf.blur[0].max(g.xf.blur[1]) * 1.5;
            let b = b.inflate(pad + bx, pad + by);
            bounds = Some(bounds.map_or(b, |a| a.union(b)));
        }
    }
    let Some(b) = bounds else { return empty() };
    let b = b.intersect(kurbo::Rect::new(-20000.0, -20000.0, 20000.0, 20000.0));
    let Some((w, h, offset)) = raster_window(b, s, clip) else { return empty() };
    let mut img = Image::new(w, h);
    let base = Mat3::translate(vec2(offset[0], offset[1])) * Mat3::scale(vec2(s, s));
    draw_glyphs(&geom, &mut img, &base, s, None);
    Buf { img, offset, scale: s }
}

/// Per-character 3D: each character as its own plane — (buffer in character space, character
/// space → layer space matrix).
pub fn per_char_planes(ctx: &EvalCtx, layer: &Layer, s: f64) -> Vec<(Buf, Mat4)> {
    let Some(geom) = text_geom(ctx, layer) else { return vec![] };
    let mut out = Vec::with_capacity(geom.glyphs.len());
    for (gi, g) in geom.glyphs.iter().enumerate() {
        if g.xf.opacity <= 0.0 {
            continue;
        }
        let Some(b) = effectcraft_path::bounds(std::slice::from_ref(&g.local)) else { continue };
        let pad = g.stroke_width + 2.0 * g.bold + 2.0 + g.xf.blur[0].max(g.xf.blur[1]) * 1.5;
        let b = b.inflate(pad, pad);
        let w = ((b.width() * s).ceil() as u32 + 4).clamp(1, 4096);
        let h = ((b.height() * s).ceil() as u32 + 4).clamp(1, 4096);
        let offset = [-b.x0 * s + 2.0, -b.y0 * s + 2.0];
        let mut img = Image::new(w, h);
        let base = Mat3::translate(vec2(offset[0], offset[1])) * Mat3::scale(vec2(s, s));
        draw_glyphs(&geom, &mut img, &base, s, Some(gi));
        out.push((Buf { img, offset, scale: s }, g.m));
    }
    out
}

#[cfg(test)]
mod tests;
