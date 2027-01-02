//! Sequence ▸ Auto Reframe Sequence… (#1564): a copy of a sequence in another aspect ratio (9:16,
//! 1:1, 4:5 or 16:9) whose video clips follow their subject.
//!
//! With a target aspect chosen, the Auto Reframe effect pans a window of that shape across the
//! clip's own picture; it does not grow the picture, so on its own it leaves a 16:9 clip in a 9:16
//! frame letterboxed. The command therefore also places every video clip in the new frame:
//!
//! - A picture that filled the old frame, with or without bars, covers the new one, and gets Auto
//!   Reframe set to the target aspect, which then picks the window of the picture that shows.
//! - A picture smaller than that (a picture-in-picture) keeps its share of the frame and stays
//!   inside it. It shows whole, so it gets no Auto Reframe. The two cases meet at a hard edge: a
//!   16:9 clip at 99 % of a 16:9 frame is a picture-in-picture, at 100 % it fills the frame.
//! - Position offsets from the frame's centre grow or shrink with the picture; Scale, Scale Width
//!   and Position keyframes are each rescaled at their own time.
//!
//! Graphics, adjustment layers and audio stay as they are. One undo step; the new sequence opens.

use filmcraft_project::{EffectInstance, ItemKind, Label, Param, ParamValue, Project, Sequence, TrackItem, TrackKind, find_effect, par_ratio, sane_par};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, has_seq, item_p, str_p};
use crate::{EngineError, Result, Session};

const ID: &str = "sequence.autoReframe";

/// Motion Scale's upper bound (the parameter's range, in %).
const MAX_SCALE: f64 = 10_000.0;

/// A target aspect ratio: its width and height terms, its name in Auto Reframe's Target Aspect
/// list, and that list's index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aspect {
    pub w: u32,
    pub h: u32,
    pub label: &'static str,
    index: u32,
}

impl Aspect {
    /// The command's `aspect` parameter: `9:16`.
    pub fn ratio(self) -> String {
        format!("{}:{}", self.w, self.h)
    }
}

/// The aspects Auto Reframe Sequence offers.
pub const ASPECTS: [Aspect; 4] = [
    Aspect { w: 9, h: 16, label: "Vertical 9:16", index: 1 },
    Aspect { w: 1, h: 1, label: "Square 1:1", index: 2 },
    Aspect { w: 4, h: 5, label: "Vertical 4:5", index: 3 },
    Aspect { w: 16, h: 9, label: "Horizontal 16:9", index: 4 },
];

/// `9:16`, `9x16`, `vertical 9:16`, `square`, `1:1`… (any case).
pub fn aspect_named(s: &str) -> Option<Aspect> {
    let n = s.trim().to_ascii_lowercase().replace('x', ":");
    ASPECTS.iter().copied().find(|a| {
        n == a.ratio()
            || n == a.label.to_ascii_lowercase()
            || n.split_whitespace().next() == a.label.split_whitespace().next().map(str::to_ascii_lowercase).as_deref() && a.w == a.h
    })
}

/// The name a sequence's copy gets for an aspect: `Main Edit - Vertical 9x16`.
pub fn default_name(sequence: &str, a: Aspect) -> String {
    format!("{sequence} - {}", a.label.replace(':', "x"))
}

/// The frame of the new sequence, in its pixels of aspect `par`: the old frame's short side as it
/// is seen stays, the other follows the aspect (1920 × 1080 → 1080 × 1920 for 9:16, 1080 × 1350 for
/// 4:5), even numbers for the encoders.
pub fn target_size(old: (u32, u32), par: (u32, u32), a: Aspect) -> (u32, u32) {
    let q = par_ratio(sane_par(par));
    let short = (f64::from(old.0) * q).min(f64::from(old.1)).max(2.0);
    let even = |x: f64| ((x / 2.0).round() * 2.0).max(2.0) as u32;
    let (aw, ah) = (f64::from(a.w), f64::from(a.h));
    let (w, h) = if aw <= ah { (short, short * ah / aw) } else { (short * aw / ah, short) };
    (even(w / q), even(h))
}

/// Motion Preset index of Auto Reframe for `slower` / `default` / `faster`.
fn motion_preset(s: Option<&str>) -> Option<u32> {
    match s.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("default" | "") => Some(1),
        Some("slower" | "slower motion") => Some(0),
        Some("faster" | "faster motion") => Some(2),
        _ => None,
    }
}

/// How a clip's picture is rescaled from the old frame to the new one.
struct Rescale {
    /// Scale to Frame Size's factor in the old frame; it becomes part of the Scale.
    pre: f64,
    /// The scale at which the picture just covers the old and the new frame.
    cover: (f64, f64),
    /// The scale at which it just fits inside them.
    fit: (f64, f64),
}

impl Rescale {
    fn new(picture: (f64, f64), from: (u32, u32), to: (u32, u32), scale_to_frame: bool) -> Option<Self> {
        let ratios = |(w, h): (u32, u32)| (f64::from(w) / picture.0, f64::from(h) / picture.1);
        let ((w0, h0), (w1, h1)) = (ratios(from), ratios(to));
        let (cover, fit) = ((w0.max(h0), w1.max(h1)), (w0.min(h0), w1.min(h1)));
        let usable = |v: f64| v.is_finite() && v > 0.0;
        [cover.0, cover.1, fit.0, fit.1].into_iter().all(usable).then_some(Rescale { pre: if scale_to_frame { fit.0 } else { 1.0 }, cover, fit })
    }

    /// Whether the picture fills the old frame at Motion Scale `s` %, with or without bars. Set to
    /// Frame Size rounds the Scale to 0.1 %, so half of that below the exact fit still fills it.
    fn fills(&self, s: f64) -> bool {
        s > 0.0 && (s + 0.0501) / 100.0 * self.pre >= self.fit.0
    }

    /// How many times bigger the picture gets, at Motion Scale `s` %. One that filled the old frame
    /// covers the new one, and stays that much bigger than covering it where it was zoomed in
    /// further. A picture-in-picture takes the same share of the new frame as of the old one.
    fn growth(&self, s: f64) -> f64 {
        if self.fills(s) {
            let old = s / 100.0 * self.pre;
            self.cover.1 * (old / self.cover.0).max(1.0) / old
        } else {
            self.fit.1 / self.fit.0
        }
    }

    /// A Scale or Scale Width of `v` % for the new frame, where the Scale was `s` %.
    fn percent(&self, v: f64, s: f64) -> f64 {
        (v * self.pre * self.growth(s)).clamp(0.0, MAX_SCALE)
    }
}

/// [`Param::map_values`] with each value's time in the clip (the static value's is the clip's start).
fn map_timed(p: &mut Param, f: impl Fn(Tick, &ParamValue) -> ParamValue) {
    p.value = f(Tick::ZERO, &p.value);
    for k in &mut p.keyframes {
        k.value = f(k.time, &k.value);
    }
}

/// Reframe one video clip for the frame change `from` → `to`. Returns false for a clip without a
/// picture of its own to reframe (graphics, adjustment layers, offline sizes).
fn reframe_item(pr: &Project, it: &mut TrackItem, seq_par: (u32, u32), from: (u32, u32), to: (u32, u32), aspect: Aspect, preset: u32) -> bool {
    if it.graphic.is_some() || pr.source_par(it.item).is_none() {
        return false;
    }
    // the picture's size in sequence pixels at 100 %
    let Some(picture) = pr.conformed_source_size(it.item, seq_par) else { return false };
    let Some(rescale) = Rescale::new(picture, from, to, it.scale_to_frame) else { return false };
    if it.effect("motion").is_none()
        && let Some(def) = find_effect("motion")
    {
        it.effects.insert(0, def.instance());
    }
    let Some(motion) = it.effect_mut("motion") else { return false };
    for id in ["scale", "scale_width"] {
        motion.params.entry(id.into()).or_insert_with(|| Param::new(ParamValue::Float(100.0)));
    }
    let old = motion.clone();
    let scale_at = |t: Tick| Some(old.f64_at("scale", t)).filter(|s| s.is_finite()).unwrap_or(100.0);
    let uniform = old.param("uniform_scale").and_then(|p| p.value.as_bool()).unwrap_or(true);
    let fills = old.param("scale").is_some_and(|p| {
        let values = p.keyframes.iter().map(|k| &k.value);
        let values: Vec<_> = if p.is_animated() { values.collect() } else { vec![&p.value] };
        values.into_iter().filter_map(ParamValue::as_f64).any(|s| rescale.fills(s))
    });
    if let Some(p) = motion.param_mut("position") {
        map_timed(p, |t, v| match v {
            // an automatic (NaN) position stays automatic: it follows the frame centre
            ParamValue::Vec2(v) => {
                let s = scale_at(t);
                let growth = rescale.growth(s);
                let wide = if uniform { s } else { old.f64_at("scale_width", t) };
                // along one side: the offset grows with the picture. A picture-in-picture can grow
                // more than the frame does along that side (a portrait one in a frame that turns
                // portrait), so its offset grows no more than the room beside it.
                let place = |v: f64, old: u32, new: u32, side: f64, percent: f64| {
                    let (old, new) = (f64::from(old), f64::from(new));
                    let size = side * percent / 100.0 * rescale.pre;
                    let room = if rescale.fills(s) || size >= old { f64::INFINITY } else { (new - size * growth).max(0.0) / (old - size) };
                    new / 2.0 + growth.min(room) * (v - old / 2.0)
                };
                let mut v = *v;
                v.x = place(v.x, from.0, to.0, picture.0, wide);
                v.y = place(v.y, from.1, to.1, picture.1, s);
                ParamValue::Vec2(v)
            }
            other => other.clone(),
        });
    }
    // Scale decides; Scale Width (non-uniform scaling) follows by the same factor, so a stretch is kept
    for id in ["scale", "scale_width"] {
        if let Some(p) = motion.param_mut(id) {
            map_timed(p, |t, v| match v {
                ParamValue::Float(v) => ParamValue::Float(rescale.percent(if v.is_finite() { *v } else { 100.0 }, scale_at(t))),
                other => other.clone(),
            });
        }
    }
    it.scale_to_frame = false;
    let set = |e: &mut EffectInstance| {
        // one that already follows the sequence's aspect goes on doing so
        if e.param("aspect").is_none_or(|p| p.value != ParamValue::Choice(0)) {
            e.params.insert("aspect".into(), Param::new(ParamValue::Choice(aspect.index)));
        }
        e.params.insert("preset".into(), Param::new(ParamValue::Choice(preset)));
    };
    match it.effects.iter_mut().find(|e| e.effect == "auto_reframe") {
        Some(e) => set(e),
        None if fills => {
            if let Some(def) = find_effect("auto_reframe") {
                let mut e = def.instance();
                e.params.insert("aspect".into(), Param::new(ParamValue::Choice(aspect.index)));
                set(&mut e);
                it.effects.push(e);
            }
        }
        None => {}
    }
    true
}

/// Reframe every video clip of `seq` (already resized) that shows a picture of its own.
/// Returns how many were reframed.
fn reframe_sequence(pr: &Project, seq: &mut Sequence, from: (u32, u32), aspect: Aspect, preset: u32) -> usize {
    let to = (seq.settings.width, seq.settings.height);
    let seq_par = seq.settings.par;
    let mut n = 0;
    for track in seq.all_tracks_mut().filter(|t| t.kind == TrackKind::Video) {
        for it in &mut track.items {
            n += usize::from(reframe_item(pr, it, seq_par, from, to, aspect, preset));
        }
    }
    n
}

/// `sequence.autoReframe {sequence?, aspect, motion?, name?}`.
fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let source = item_p(p, "sequence").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
    let aspect = aspect_named(str_p(p, "aspect").unwrap_or("9:16")).ok_or_else(|| bad(ID, "`aspect` must be 9:16, 1:1, 4:5 or 16:9"))?;
    let preset = motion_preset(str_p(p, "motion")).ok_or_else(|| bad(ID, "`motion` must be slower, default or faster"))?;
    let item = s.project.item(source).ok_or_else(|| bad(ID, "no such sequence"))?;
    let ItemKind::Sequence(seq) = &item.kind else { return Err(bad(ID, "not a sequence")) };
    let from = (seq.settings.width, seq.settings.height);
    let size = target_size(from, seq.settings.par, aspect);
    let name = match str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => default_name(&item.name, aspect),
    };
    let label: Label = item.label;
    let bin = s.project.root.parent_of(source).filter(|b| *b != s.project.root.id);
    let (id, clips) = s.edit("Auto Reframe Sequence", |pr, st| {
        let mut seq = pr.sequence(source).ok_or_else(|| bad(ID, "no such sequence"))?.clone();
        seq.settings.width = size.0;
        seq.settings.height = size.1;
        seq.settings.preset = format!("{}x{} {}", size.0, size.1, seq.settings.frame_rate.label());
        seq.settings.validate().map_err(|e| bad(ID, e))?;
        let clips = reframe_sequence(pr, &mut seq, from, aspect, preset);
        let id = pr.add_item(&name, label, ItemKind::Sequence(std::sync::Arc::new(seq)), bin);
        st.active_sequence = Some(id);
        if !st.open_sequences.contains(&id) {
            st.open_sequences.push(id);
        }
        st.selection.clear();
        Ok((id, clips))
    })?;
    // Shows the new sequence's Timeline, restoring the panel if it was closed.
    s.events.push(crate::Event::OpenSequence(id));
    Ok(json!({"sequence": id.0, "name": name, "width": size.0, "height": size.1, "clips": clips}))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: ID,
        label: "Auto Reframe Sequence…",
        menu: &["Sequence"],
        shortcut: None,
        params: r#"{"sequence":itemId? (default: the active one),"aspect":"9:16|1:1|4:5|16:9"="9:16","motion":"slower|default|faster"="default","name":str? (default: "<name> - Vertical 9x16")}"#,
        enabled: has_seq,
        run,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_sizes_keep_the_short_side() {
        let a = |s: &str| aspect_named(s).unwrap();
        assert_eq!(target_size((1920, 1080), (1, 1), a("9:16")), (1080, 1920));
        assert_eq!(target_size((1920, 1080), (1, 1), a("1:1")), (1080, 1080));
        assert_eq!(target_size((1920, 1080), (1, 1), a("4:5")), (1080, 1350));
        assert_eq!(target_size((1080, 1920), (1, 1), a("16:9")), (1920, 1080));
        // 1440 × 1080 with 4:3 pixels is seen as 16:9: the copy is seen as 9:16
        assert_eq!(target_size((1440, 1080), (4, 3), a("9:16")), (810, 1920));
        assert_eq!(target_size((3840, 2160), (1, 1), a("9x16")), (2160, 3840));
        assert_eq!(target_size((1, 1), (1, 1), a("4:5")).0 % 2, 0, "even, never zero");
        assert_eq!(a("Square 1:1"), a("square"));
        assert_eq!(a("vertical 4:5").label, "Vertical 4:5");
        assert!(aspect_named("2:1").is_none() && aspect_named("vertical").is_none());
        assert_eq!(motion_preset(Some("Faster")), Some(2));
        assert_eq!(motion_preset(Some("sideways")), None);
    }
}
