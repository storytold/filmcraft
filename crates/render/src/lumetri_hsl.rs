//! Color Grading ▸ HSL Secondary's key: how its sliders read ([`HslKey`], shared by the renderer in
//! `effects::hsl_secondary` and the eyedroppers, so a pick keys exactly what the picture shows) and the
//! Key's Set / Add / Remove color eyedroppers ([`lumetri_hsl_key_pick`]).

use filmcraft_color::{GradeSpace, rgb_to_hsl};
use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_time::Tick;

/// HSL Secondary's key in 0…1 units (hue in turns), read from its sliders the one way both the
/// renderer and the key eyedroppers use, so a pick keys exactly what the picture shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HslKey {
    hc: f32,
    hr: f32,
    smin: f32,
    lmin: f32,
    lmax: f32,
    soft: f32,
}

impl HslKey {
    /// The key from its sliders' values (`at` reads one by id).
    pub(crate) fn read(at: impl Fn(&str) -> f32) -> Self {
        Self {
            hc: at("hsl_hue") / 360.0,
            hr: (at("hsl_hue_range") / 360.0).max(1e-3),
            smin: at("hsl_sat_min") / 100.0,
            lmin: at("hsl_luma_min") / 100.0,
            lmax: at("hsl_luma_max") / 100.0,
            soft: (at("hsl_soft") / 100.0 * 0.3).max(0.01),
        }
    }

    /// The key of a colour in HSL (0…1 per channel). Soften ramps the key up inside each limit; a
    /// limit at the end of its range (Saturation Min or Luma Min at 0, Luma Max at 1) has nothing
    /// to soften towards, so it has no ramp: greys, black and white are fully keyed (#5204).
    pub(crate) fn of_hsl(&self, h: [f32; 3]) -> f32 {
        let Self { hc, hr, smin, lmin, lmax, soft } = *self;
        let dh = (h[0] - hc).abs().min(1.0 - (h[0] - hc).abs());
        let mh = 1.0 - ((dh - hr / 2.0) / soft).clamp(0.0, 1.0);
        let ms = if smin <= 0.0 { 1.0 } else { ((h[1] - smin) / soft).clamp(0.0, 1.0) };
        let above_min = if lmin <= 0.0 { 1.0 } else { ((h[2] - lmin) / soft).clamp(0.0, 1.0) };
        let below_max = if lmax >= 1.0 { 1.0 } else { ((lmax - h[2]) / soft).clamp(0.0, 1.0) };
        mh * ms * above_min.min(below_max)
    }

    /// The key as slider values, each clamped to its slider's range.
    fn sliders(&self) -> [(&'static str, f32); 5] {
        let lmin = self.lmin.clamp(0.0, 1.0);
        [
            ("hsl_hue", self.hc.rem_euclid(1.0) * 360.0),
            ("hsl_hue_range", (self.hr * 360.0).clamp(1.0, 180.0)),
            ("hsl_sat_min", (self.smin * 100.0).clamp(0.0, 100.0)),
            ("hsl_luma_min", lmin * 100.0),
            ("hsl_luma_max", self.lmax.clamp(lmin, 1.0) * 100.0),
        ]
    }
}

/// A pixel's HSL Secondary grading signal in 0…1 per channel: the working signal (normalised to the
/// Curves section's HDR Range in HDR), HDR highlights scaled down instead of clipped.
#[inline]
pub(crate) fn hsl_unit(gs: &GradeSpace, c: [f32; 3]) -> [f32; 3] {
    crate::effects::to_unit(gs.encode(c), gs.is_hdr()).0
}

/// What a click with one of HSL Secondary's key eyedroppers does to the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HslKeyPick {
    /// Set color: a new key around the picked colour.
    Set,
    /// Add color: widen the key just enough that the picked colour is fully inside.
    Add,
    /// Remove color: narrow the key on one axis just enough that the picked colour is outside.
    Remove,
}

impl HslKeyPick {
    /// Every pick, in the order the Lumetri panel shows them.
    pub const ALL: [Self; 3] = [Self::Set, Self::Add, Self::Remove];

    /// `"set"`, `"add"` or `"remove"`.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.id() == s)
    }

    /// The pick's id: `"set"`, `"add"` or `"remove"`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

/// The widest hue arc the Hue Range slider allows, in turns.
const HSL_MAX_HUE_RANGE: f32 = 0.5;

/// How far Remove moves a limit off the end of its range, so it starts to limit (0.1 on the slider).
const RANGE_END_STEP: f32 = 1e-3;

/// Lumetri ▸ HSL Secondary ▸ Set / Add / Remove color: the key sliders (`hsl_hue`, `hsl_hue_range`,
/// `hsl_sat_min`, `hsl_luma_min`, `hsl_luma_max`, in slider units) after a pick of the linear
/// working-space colour `c`, read the way the key at media time `t` reads it. `working` is the
/// sequence's working space. Soften is left alone and sets the margins, so the picked colour ends
/// up fully keyed (Set, Add) or fully outside the key (Remove), as far as the slider ranges allow.
///
/// - **Set**: Hue on the colour's hue, the slider's default Hue Range, Saturation Min at half the
///   colour's saturation, a Luma window of ±(Soften + 0.2) around its lightness. A limit that
///   would pass the end of its range sits on the end, which keys fully up to it (#5204).
/// - **Add**: the hue arc grows from its far edge to the colour (at most Hue Range's maximum),
///   Saturation Min and the Luma window move out to take it in. A colour already fully keyed
///   changes nothing.
/// - **Remove**: of the four ways to drop the colour (pull the near hue edge in, raise Saturation
///   Min, raise Luma Min, lower Luma Max) the one that moves its edge the least, so a neighbouring
///   hue is cut off on the hue axis and a darker shade of the keyed hue at Luma Min. A colour
///   already outside the key changes nothing.
///
/// `None` for a colour that is not finite.
pub fn lumetri_hsl_key_pick(
    e: &EffectInstance,
    t: Tick,
    working: filmcraft_color::WorkingSpace,
    c: [f32; 3],
    mode: HslKeyPick,
) -> Option<[(&'static str, f32); 5]> {
    if !c.iter().all(|v| v.is_finite()) {
        return None;
    }
    let at = |id: &str| e.f64_at(id, t) as f32;
    let gs = GradeSpace::new(working, at("curves_hdr_range"));
    let u = hsl_unit(&gs, c);
    let hsl = rgb_to_hsl(u[0], u[1], u[2]);
    let [h, s, l] = hsl;
    let mut k = HslKey::read(at);
    k.hc = k.hc.rem_euclid(1.0);
    k.hr = k.hr.min(HSL_MAX_HUE_RANGE);
    let soft = k.soft;
    // signed hue offset of the colour from the centre, -0.5…0.5 turns
    let d = (h - k.hc + 0.5).rem_euclid(1.0) - 0.5;
    let dir = if d < 0.0 { -1.0 } else { 1.0 };
    match mode {
        HslKeyPick::Set => {
            let range = filmcraft_project::find_effect("lumetri").and_then(|d| d.param("hsl_hue_range")).and_then(|p| p.default.as_f64()).unwrap_or(30.0);
            k.hc = h;
            k.hr = range as f32 / 360.0;
            k.smin = (s * 0.5).min(s - soft).max(0.0);
            let m = soft + 0.2;
            k.lmin = (l - m).max(0.0);
            k.lmax = (l + m).min(1.0);
        }
        HslKeyPick::Add => {
            if k.of_hsl(hsl) >= 1.0 {
                return Some(k.sliders());
            }
            if d.abs() > k.hr / 2.0 {
                // the arc from its far edge to the colour (Soften ramps outside the edge, so the
                // colour on it is fully keyed)
                let far = k.hc - dir * k.hr / 2.0;
                let len = d.abs() + k.hr / 2.0;
                if len <= HSL_MAX_HUE_RANGE {
                    k.hc = far + dir * len / 2.0;
                    k.hr = len;
                } else {
                    // as wide as the slider goes, with the colour on its edge
                    k.hc = h - dir * HSL_MAX_HUE_RANGE / 2.0;
                    k.hr = HSL_MAX_HUE_RANGE;
                }
            }
            k.smin = k.smin.min((s - soft).max(0.0));
            k.lmin = k.lmin.min((l - soft).max(0.0));
            k.lmax = k.lmax.max((l + soft).min(1.0));
        }
        HslKeyPick::Remove => {
            if k.of_hsl(hsl) <= 0.0 {
                return Some(k.sliders());
            }
            // the hue arc from its far edge to `soft` short of the colour
            let len = d.abs() + k.hr / 2.0 - soft;
            // each edge that could leave the colour out, as the key it gives and how far that edge
            // moves (the key softens every axis by the same `soft`, so hue turns and saturation /
            // lightness units compare). A limit on the end of its range means "no limit" (#5204), so
            // one that has to pass a colour there moves just off the end.
            let mut hue = k;
            hue.hc += dir * (len - k.hr) / 2.0; // the far edge stays where it is
            hue.hr = len;
            let (mut sat, mut lo, mut hi) = (k, k, k);
            sat.smin = s.max(RANGE_END_STEP);
            lo.lmin = l.max(RANGE_END_STEP);
            hi.lmax = l.min(1.0 - RANGE_END_STEP);
            let candidates =
                [(len >= 1.0 / 360.0).then_some((k.hr - len, hue)), Some((sat.smin - k.smin, sat)), Some((lo.lmin - k.lmin, lo)), Some((k.lmax - hi.lmax, hi))];
            if let Some((_, best)) =
                candidates.into_iter().flatten().filter(|(cost, key)| cost.is_finite() && key.of_hsl(hsl) <= 0.0).min_by(|a, b| a.0.total_cmp(&b.0))
            {
                k = best;
            }
        }
    }
    Some(k.sliders())
}

/// Prepare a clip's effects so its picture is what Color Grading's HSL Secondary key at `at` sees:
/// that effect on, without HSL Secondary, its sharpening or its own masks (which mix the graded
/// picture back towards the original after the key), and the standard effects after it off. The
/// intrinsic ones stay: Motion places the picture where the Program monitor shows it.
fn key_probe(effects: &mut [EffectInstance], at: usize) {
    if let Some(e) = effects.get_mut(at) {
        e.enabled = true;
        e.masks.clear();
        for (k, v) in [("hsl_on", ParamValue::Bool(false)), ("sharpen", ParamValue::Float(0.0))] {
            if let Some(p) = e.params.get_mut(k) {
                *p = filmcraft_project::Param::new(v);
            }
        }
    }
    for e in effects.iter_mut().skip(at + 1).filter(|e| !e.def().is_some_and(|d| d.intrinsic)) {
        e.enabled = false;
    }
}

/// [`key_probe`] for the clip `clip` of sequence `seq` in a copy of the project, set up so that the
/// sequence, rendered, shows what the key reads. The clip is switched on, its track has no
/// transitions, its Opacity (opacity, masks, blend mode) is off and no captions show. An ordinary
/// clip is shown alone. Color Grading on an adjustment layer grades the whole picture below it
/// before the layer's Opacity and Motion frame mix that back in, so the tracks above are hidden and
/// the layer covers the frame. The key eyedroppers' sample (`lumetri.hslKey`) and their ring
/// preview both use it.
pub fn key_probe_project(project: &mut filmcraft_project::Project, seq: filmcraft_project::ItemId, clip: filmcraft_project::ClipId, at: usize) {
    use filmcraft_project::ItemKind;
    let Some(q) = project.sequence(seq) else { return };
    let (w, h) = (q.settings.width, q.settings.height);
    let Some((_, it)) = q.find_item(clip) else { return };
    let layer = project.item(it.item).and_then(|pi| match pi.kind {
        ItemKind::AdjustmentLayer { rate, duration, .. } => Some((pi.name.clone(), pi.label, rate, duration)),
        _ => None,
    });
    // a layer of the sequence's size, so that Motion off leaves it covering the frame; a new item,
    // since other clips may use the original
    let full =
        layer.map(|(name, label, rate, duration)| project.add_item(&name, label, ItemKind::AdjustmentLayer { width: w, height: h, rate, duration }, None));
    let Some(q) = project.sequence_mut(seq) else { return };
    let Some(track) = q.video_tracks.iter().position(|t| t.items.iter().any(|i| i.id == clip)) else { return };
    for (i, t) in q.video_tracks.iter_mut().enumerate() {
        // a hidden track below an adjustment layer stays hidden: the layer does not grade it
        t.enabled = i == track || (full.is_some() && i < track && t.enabled);
    }
    if let Some(t) = q.video_tracks.get_mut(track) {
        t.transitions.clear();
    }
    for t in &mut q.caption_tracks {
        t.enabled = false;
    }
    let Some((_, it)) = q.find_item_mut(clip) else { return };
    it.enabled = true;
    key_probe(&mut it.effects, at);
    let off: &[&str] = if full.is_some() { &["opacity", "motion"] } else { &["opacity"] };
    for e in it.effects.iter_mut().filter(|e| off.contains(&e.effect.as_str())) {
        e.enabled = false;
    }
    if let Some(full) = full {
        it.item = full;
    }
}
