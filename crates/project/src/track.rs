use super::HexColor;
use super::label::Label;
use super::sequence::bounded_time_range;
use super::{
    ClipId, Deserialize, EffectInstance, EssentialSound, GraphicMeta, ItemId, MarkerId, MixerStrip, MulticamSel, ParamValue, Serialize, Tick, TimeRange,
    TrackId, TransitionId, graphic, mask,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkerKind {
    #[default]
    Comment,
    Chapter,
    Segmentation,
    WebLink,
    /// Markers ▸ Add Flash Cue Marker… (a cue point for interactive / Flash-style playback; kept
    /// for interchange). Schema v11.
    FlashCue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// Optional web address, separate from notes and retained when changing marker kind.
    /// Opening is explicit and must pass `marker_web_url`, including for imported projects.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Optional user attribution. Empty in older projects; never inferred from the OS account.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    /// Exact sRGB marker color. None retains the existing preset and its display mapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_color: Option<HexColor>,
    pub id: MarkerId,
    pub start: Tick,
    pub duration: Tick,
    pub name: String,
    pub comment: String,
    pub kind: MarkerKind,
    pub color: Label,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    #[default]
    Video,
    Audio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioChannels {
    Mono,
    #[default]
    Stereo,
    Surround51,
    Adaptive,
}

/// A clip instance on a track.
fn is_zero_stream(stream: &usize) -> bool {
    *stream == 0
}

fn is_zero_tick(t: &Tick) -> bool {
    t.0 == 0
}

/// Curve shape for quick clip-corner fades (opacity on video clips, volume on audio clips).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FadeCurve {
    /// Straight ramp `0 → 1` (or `1 → 0`).
    #[default]
    Linear,
    /// Smooth cosine S-curve (`0.5 - 0.5 cos(π·p)`).
    Smooth,
    /// Equal-power quarter-sine curve (`sin(π/2·p)`).
    EqualPower,
}

impl FadeCurve {
    pub const ALL: [FadeCurve; 3] = [FadeCurve::Linear, FadeCurve::Smooth, FadeCurve::EqualPower];

    pub fn is_default(&self) -> bool {
        *self == FadeCurve::Linear
    }

    pub fn name(self) -> &'static str {
        match self {
            FadeCurve::Linear => "linear",
            FadeCurve::Smooth => "smooth",
            FadeCurve::EqualPower => "equalPower",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FadeCurve::Linear => "Linear",
            FadeCurve::Smooth => "Smooth",
            FadeCurve::EqualPower => "Equal Power",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name().eq_ignore_ascii_case(s) || c.label().eq_ignore_ascii_case(s))
    }

    /// Evaluate the fade curve at progress `p` in `0.0..=1.0`, returning an amplitude/opacity factor in `0.0..=1.0`.
    pub fn eval(self, p: f64) -> f64 {
        let p = p.clamp(0.0, 1.0);
        match self {
            FadeCurve::Linear => p,
            FadeCurve::Smooth => 0.5 - 0.5 * (std::f64::consts::PI * p).cos(),
            FadeCurve::EqualPower => (std::f64::consts::FRAC_PI_2 * p).sin(),
        }
    }
}

/// Quick per-clip corner fade-in / fade-out durations and curve shapes.
/// Multiplies on top of clip Opacity (video) or Volume (audio) without altering keyframes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipFades {
    #[serde(default, skip_serializing_if = "is_zero_tick")]
    pub fade_in: Tick,
    #[serde(default, skip_serializing_if = "is_zero_tick")]
    pub fade_out: Tick,
    #[serde(default, skip_serializing_if = "FadeCurve::is_default")]
    pub in_curve: FadeCurve,
    #[serde(default, skip_serializing_if = "FadeCurve::is_default")]
    pub out_curve: FadeCurve,
}

impl ClipFades {
    /// Whether neither fade edge has a positive duration (used by renderers to skip fade math).
    pub fn is_empty(&self) -> bool {
        self.fade_in <= Tick::ZERO && self.fade_out <= Tick::ZERO
    }

    /// Whether both durations are zero and both curves are default (used for compact serialization
    /// so a non-default curve chosen on a zero-duration fade survives save/reload).
    pub fn is_default(&self) -> bool {
        self.is_empty() && self.in_curve.is_default() && self.out_curve.is_default()
    }

    /// Keep both fade durations non-negative and their sum within `clip_duration`.
    pub fn clamp_to(&mut self, clip_duration: Tick) {
        let dur = clip_duration.max(Tick::ZERO);
        self.fade_in = self.fade_in.max(Tick::ZERO).min(dur);
        self.fade_out = self.fade_out.max(Tick::ZERO).min(dur);
        let sum = i128::from(self.fade_in.0) + i128::from(self.fade_out.0);
        if sum > i128::from(dur.0) && sum > 0 {
            let fi = ((i128::from(self.fade_in.0) * i128::from(dur.0)) / sum) as i64;
            self.fade_in = Tick(fi.clamp(0, dur.0));
            self.fade_out = Tick((dur.0 - self.fade_in.0).max(0));
        }
    }

    /// Set one fade edge (`fade_in = true` for start, `false` for end), clamped so it cannot cross the opposite fade.
    pub fn set_edge(&mut self, fade_in: bool, duration: Tick, clip_duration: Tick, curve: Option<FadeCurve>) {
        let dur = clip_duration.max(Tick::ZERO);
        if fade_in {
            let max_in = (dur - self.fade_out.max(Tick::ZERO)).max(Tick::ZERO);
            self.fade_in = duration.clamp(Tick::ZERO, max_in);
            if let Some(c) = curve {
                self.in_curve = c;
            }
        } else {
            let max_out = (dur - self.fade_in.max(Tick::ZERO)).max(Tick::ZERO);
            self.fade_out = duration.clamp(Tick::ZERO, max_out);
            if let Some(c) = curve {
                self.out_curve = c;
            }
        }
    }

    /// Evaluate the fade multiplier (`0.0..=1.0`) at timeline offset `offset = t - clip.start`.
    pub fn factor_at(&self, offset: Tick, clip_duration: Tick) -> f64 {
        if self.is_empty() {
            return 1.0;
        }
        let mut factor = 1.0;
        if self.fade_in > Tick::ZERO && offset < self.fade_in {
            let p = if offset <= Tick::ZERO { 0.0 } else { offset.0 as f64 / self.fade_in.0 as f64 };
            factor *= self.in_curve.eval(p);
        }
        if self.fade_out > Tick::ZERO {
            let rem = clip_duration - offset;
            if rem < self.fade_out {
                let p = if rem <= Tick::ZERO { 0.0 } else { rem.0 as f64 / self.fade_out.0 as f64 };
                factor *= self.out_curve.eval(p);
            }
        }
        factor.clamp(0.0, 1.0)
    }

    /// Sample-accurate audio fade multiplier (`0.0..=1.0`) at absolute device sample `sample`.
    pub fn factor_at_sample(&self, sample: i64, clip_start: i64, clip_end: i64, sr: u32) -> f32 {
        if self.is_empty() {
            return 1.0;
        }
        let mut factor = 1.0;
        let in_len = self.fade_in.to_units_floor(i64::from(sr));
        if in_len > 0 {
            let off = sample - clip_start;
            if off < in_len {
                let p = if off <= 0 { 0.0 } else { off as f64 / in_len as f64 };
                factor *= self.in_curve.eval(p);
            }
        }
        let out_len = self.fade_out.to_units_floor(i64::from(sr));
        if out_len > 0 {
            let rem = clip_end - sample;
            if rem < out_len {
                let p = if rem <= 0 { 0.0 } else { rem as f64 / out_len as f64 };
                factor *= self.out_curve.eval(p);
            }
        }
        factor.clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackItem {
    pub id: ClipId,
    pub item: ItemId,
    pub name: String,
    pub label: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_label_color: Option<HexColor>,
    /// Timeline position (sequence ticks).
    pub start: Tick,
    /// Duration on the timeline.
    pub duration: Tick,
    /// Media time of the first frame shown.
    pub source_in: Tick,
    /// Playback speed (1.0 = 100%). Negative = reverse.
    pub speed: f64,
    #[serde(default)]
    pub reverse: bool,
    pub enabled: bool,
    /// Linked partner items (video ↔ audio of the same source).
    #[serde(default)]
    pub link: Option<u64>,
    #[serde(default)]
    pub group: Option<u64>,
    pub effects: Vec<EffectInstance>,
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Clip gain in dB (Audio Gain dialog), separate from the Volume effect.
    #[serde(default)]
    pub gain_db: f64,
    /// Frame hold: media time frozen (Frame Hold Options).
    #[serde(default)]
    pub frame_hold: Option<Tick>,
    /// Scale to frame size (Set to Frame Size / Scale to Frame Size).
    #[serde(default)]
    pub scale_to_frame: bool,
    /// Essential Sound audio type and settings (audio clips).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub essential: Option<EssentialSound>,
    /// Multi-camera clip (a nested multi-camera source sequence): enabled flag and angle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multicam: Option<MulticamSel>,
    /// Video Options ▸ Time Interpolation: how frames are made when the clip's speed is changed.
    #[serde(default, skip_serializing_if = "TimeInterpolation::is_default")]
    pub time_interpolation: TimeInterpolation,
    /// Speed/Duration ▸ Maintain Audio Pitch: at another speed the clip's audio is time-stretched
    /// and keeps its pitch, instead of being resampled (varispeed) and sounding higher or lower.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maintain_pitch: bool,
    /// Frame Hold Options ▸ Hold Filters: effects are evaluated at the held frame's time instead
    /// of animating through the hold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_filters: bool,
    /// Video Options ▸ Field Options… (stored; FilmCraft renders progressive frames).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_options: Option<FieldOptions>,
    /// Audio clips: the source channels this clip plays (0-based; one = mono on both sides, two =
    /// left/right). Empty = the first two channels (mono sources on both sides).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_channels: Vec<u16>,
    /// Audio stream within the media container (0 = the primary stream).
    #[serde(default, skip_serializing_if = "is_zero_stream")]
    pub audio_stream: usize,
    /// Graphic clips: roll / crawl, responsive time and the template the graphic came from
    /// ([`GraphicMeta`]). Schema v12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphic: Option<Box<GraphicMeta>>,
    /// Quick clip-corner fades (opacity on video clips, volume on audio clips).
    #[serde(default, skip_serializing_if = "ClipFades::is_default")]
    pub fades: ClipFades,
}

/// Time interpolation for speed-changed clips (Clip ▸ Video Options ▸ Time Interpolation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimeInterpolation {
    /// Show the nearest earlier source frame (repeats or drops frames).
    #[default]
    FrameSampling,
    /// Cross-fade the two source frames around the exact media time.
    FrameBlending,
    /// Motion-compensated in-between frames. Rendered as frame blending for now.
    OpticalFlow,
}

impl TimeInterpolation {
    pub const ALL: [TimeInterpolation; 3] = [TimeInterpolation::FrameSampling, TimeInterpolation::FrameBlending, TimeInterpolation::OpticalFlow];
    pub fn is_default(&self) -> bool {
        *self == TimeInterpolation::FrameSampling
    }
    pub fn name(self) -> &'static str {
        match self {
            TimeInterpolation::FrameSampling => "frameSampling",
            TimeInterpolation::FrameBlending => "frameBlending",
            TimeInterpolation::OpticalFlow => "opticalFlow",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            TimeInterpolation::FrameSampling => "Frame Sampling",
            TimeInterpolation::FrameBlending => "Frame Blending",
            TimeInterpolation::OpticalFlow => "Optical Flow",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name().eq_ignore_ascii_case(s) || t.label().eq_ignore_ascii_case(s))
    }
}

/// Field Options… (stored with the clip).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldOptions {
    pub reverse_field_dominance: bool,
    pub processing: FieldProcessing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FieldProcessing {
    #[default]
    None,
    AlwaysDeinterlace,
    FlickerRemoval,
}

impl TrackItem {
    pub fn end(&self) -> Tick {
        self.start + self.duration
    }
    pub fn range(&self) -> TimeRange {
        TimeRange::new(self.start, self.duration)
    }
    pub fn has_fade(&self) -> bool {
        !self.fades.is_empty()
    }
    pub fn fade_factor_at(&self, t: Tick) -> f64 {
        self.fades.factor_at(t - self.start, self.duration)
    }
    pub fn clamp_fades(&mut self) {
        self.fades.clamp_to(self.duration);
    }
    /// Media time displayed at timeline time `t` (ignores time remapping keyframes).
    pub fn source_time_at(&self, t: Tick) -> Tick {
        if let Some(h) = self.frame_hold {
            return h;
        }
        self.moving_source_time_at(t)
    }
    /// Media time at which effects and intrinsic attributes are evaluated at timeline time `t`: a
    /// frame hold freezes them only with Hold Filters on; otherwise they animate through the hold.
    pub fn effect_time_at(&self, t: Tick) -> Tick {
        match self.frame_hold {
            Some(h) if self.hold_filters => h,
            Some(_) => self.moving_source_time_at(t),
            None => self.source_time_at(t),
        }
    }
    /// Media time at timeline time `t` ignoring any frame hold.
    pub fn moving_source_time_at(&self, t: Tick) -> Tick {
        let rel = t - self.start;
        let scaled = Tick((rel.0 as f64 * self.speed.abs()).round() as i64);
        if self.reverse {
            self.source_in + Tick((self.duration.0 as f64 * self.speed.abs()).round() as i64) - scaled - Tick(1)
        } else {
            self.source_in + scaled
        }
    }
    /// Media time consumed by the item (the source out point).
    pub fn source_out(&self) -> Tick {
        self.source_in + Tick((self.duration.0 as f64 * self.speed.abs()).round() as i64)
    }
    pub fn effect(&self, id: &str) -> Option<&EffectInstance> {
        self.effects.iter().find(|e| e.effect == id)
    }
    pub fn effect_mut(&mut self, id: &str) -> Option<&mut EffectInstance> {
        self.effects.iter_mut().find(|e| e.effect == id)
    }
    /// Standard (non-intrinsic) effects applied, for the fx badge.
    /// The Opacity effect has masks (the layer is cut out before Motion).
    pub fn has_opacity_masks(&self) -> bool {
        self.effect("opacity").is_some_and(|e| e.enabled && e.masks.iter().any(|m| m.mode != mask::MaskMode::None))
    }
    pub fn has_standard_effects(&self) -> bool {
        self.effects.iter().any(|e| e.def().is_some_and(|d| !d.intrinsic) && !graphic::is_layer(e))
    }
    /// The graphic layers (text / shape) of a graphic clip, in paint order (first = back).
    pub fn graphic_layers(&self) -> impl Iterator<Item = &EffectInstance> {
        self.effects.iter().filter(|e| graphic::is_layer(e))
    }
    pub fn has_modified_intrinsics(&self) -> bool {
        self.effects.iter().any(|e| {
            e.def().is_some_and(|d| d.intrinsic)
                && (e.is_animated()
                    || !e.masks.is_empty()
                    || e.def().is_some_and(|d| d.params.iter().any(|p| e.params.get(p.id).is_some_and(|v| !param_eq_default(&v.value, &p.default)))))
        })
    }
}

fn param_eq_default(v: &ParamValue, d: &ParamValue) -> bool {
    match (v, d) {
        (ParamValue::Vec2(_), ParamValue::Vec2(dd)) if dd.x.is_nan() => true,
        _ => v == d,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionAlign {
    #[default]
    CenterAtCut,
    StartAtCut,
    EndAtCut,
}

/// A transition on a track. `at` is the cut point (or clip edge for single-sided transitions).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub id: TransitionId,
    pub effect: EffectInstance,
    /// Timeline range covered by the transition.
    pub start: Tick,
    pub duration: Tick,
    /// Outgoing clip (left) and incoming clip (right); one may be None (fade from/to nothing).
    pub from: Option<ClipId>,
    pub to: Option<ClipId>,
    pub align: TransitionAlign,
    #[serde(default)]
    pub reverse: bool,
}

impl Transition {
    pub fn end(&self) -> Tick {
        self.start + self.duration
    }
    pub fn range(&self) -> TimeRange {
        TimeRange::new(self.start, self.duration)
    }
    /// Progress 0..1 at timeline `t`.
    pub fn progress(&self, t: Tick) -> f64 {
        if self.duration.0 <= 0 {
            return 1.0;
        }
        (((t - self.start).0 as f64) / self.duration.0 as f64).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub kind: TrackKind,
    pub name: String,
    pub items: Vec<TrackItem>,
    pub transitions: Vec<Transition>,
    pub locked: bool,
    pub sync_lock: bool,
    /// Video: eye (output) toggle. Audio: not muted.
    pub enabled: bool,
    pub muted: bool,
    pub solo: bool,
    /// Audio track channel format.
    pub channels: AudioChannels,
    /// Audio track volume (dB) and pan (-100..100) for the Track Mixer.
    pub volume_db: f64,
    pub pan: f64,
    /// Track-level audio effects (mixer inserts, slots 1–5; `EffectInstance::post_fader` picks the side).
    #[serde(default)]
    pub effects: Vec<EffectInstance>,
    /// Audio Track Mixer state: automation mode and lanes, sends, output, record arm.
    #[serde(default)]
    pub mixer: MixerStrip,
    /// Colour label tinting the track's header and lane background (`None` = no colour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Label>,
}

impl Track {
    pub fn new(id: TrackId, kind: TrackKind, name: String) -> Self {
        Self {
            id,
            kind,
            name,
            items: Vec::new(),
            transitions: Vec::new(),
            locked: false,
            sync_lock: true,
            enabled: true,
            muted: false,
            solo: false,
            channels: AudioChannels::Stereo,
            volume_db: 0.0,
            pan: 0.0,
            effects: Vec::new(),
            mixer: MixerStrip::default(),
            label: None,
        }
    }
    pub fn end(&self) -> Tick {
        self.items.iter().map(|i| i.end()).max().unwrap_or(Tick::ZERO)
    }
    /// Item covering time `t`.
    pub fn item_at(&self, t: Tick) -> Option<&TrackItem> {
        // items are sorted by start
        let idx = self.items.partition_point(|i| i.start <= t);
        idx.checked_sub(1).map(|i| &self.items[i]).filter(|i| t < i.end())
    }
    /// A one-sided audio fade can span several pieces after a multicamera switch.
    /// Follow contiguous pieces of the same source so a shortened fade can grow again.
    pub fn multicam_fade_span(&self, fade: &Transition) -> Option<TimeRange> {
        if self.kind != TrackKind::Audio {
            return None;
        }
        let (anchor, incoming) = match (fade.from, fade.to) {
            (None, Some(id)) => (id, true),
            (Some(id), None) => (id, false),
            _ => return None,
        };
        let index = self.items.iter().position(|item| item.id == anchor)?;
        let item = &self.items[index];
        item.multicam.as_ref()?;
        let continues = |a: &TrackItem, b: &TrackItem| {
            a.end() == b.start
                && a.item == b.item
                && a.multicam.is_some()
                && b.multicam.is_some()
                && a.speed == b.speed
                && a.reverse == b.reverse
                && a.frame_hold == b.frame_hold
                && a.source_time_at(b.start).0.abs_diff(b.source_time_at(b.start).0) <= 1
        };
        let (mut first, mut last) = (index, index);
        if incoming {
            while self.items.get(last + 1).is_some_and(|next| continues(&self.items[last], next)) {
                last += 1;
            }
        } else {
            while first > 0 && continues(&self.items[first - 1], &self.items[first]) {
                first -= 1;
            }
        }
        Some(TimeRange::from_bounds(self.items[first].start, self.items[last].end()))
    }

    pub fn item(&self, id: ClipId) -> Option<&TrackItem> {
        self.items.iter().find(|i| i.id == id)
    }
    pub fn item_mut(&mut self, id: ClipId) -> Option<&mut TrackItem> {
        self.items.iter_mut().find(|i| i.id == id)
    }
    pub fn sort(&mut self) {
        self.items.sort_by_key(|i| i.start);
        self.transitions.sort_by_key(|t| t.start);
    }
    /// Invariant check: items do not overlap.
    pub fn check(&self) -> Result<(), String> {
        // Validate before calling end(), including on a single-item track.
        self.check_bounds()?;
        for w in self.items.windows(2) {
            if w[0].end() > w[1].start {
                return Err(format!("{}: items {:?} and {:?} overlap", self.name, w[0].id, w[1].id));
            }
        }
        for i in &self.items {
            if i.duration.0 <= 0 {
                return Err(format!("{}: item {:?} has non-positive duration", self.name, i.id));
            }
        }
        Ok(())
    }
    /// Only the value bounds that keep timeline arithmetic from overflowing (no structural rules
    /// such as overlap or positive duration); what a loaded project must satisfy.
    pub fn check_bounds(&self) -> Result<(), String> {
        for item in &self.items {
            if !bounded_time_range(item.start, item.duration) {
                return Err(format!("{}: item {:?} is outside supported time bounds", self.name, item.id));
            }
        }
        for transition in &self.transitions {
            if !bounded_time_range(transition.start, transition.duration) {
                return Err(format!("{}: transition {:?} is outside supported time bounds", self.name, transition.id));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod fade_tests {
    use super::*;

    #[test]
    fn clamp_to_keeps_sum_within_i64_max_duration() {
        let mut f = ClipFades { fade_in: Tick(i64::MAX - 10), fade_out: Tick(i64::MAX - 20), in_curve: FadeCurve::Linear, out_curve: FadeCurve::Linear };
        f.clamp_to(Tick(i64::MAX));
        assert!(i128::from(f.fade_in.0) + i128::from(f.fade_out.0) <= i128::from(i64::MAX));
    }

    #[test]
    fn non_default_curve_survives_serialization_with_zero_durations() {
        let f = ClipFades { fade_in: Tick::ZERO, fade_out: Tick::ZERO, in_curve: FadeCurve::Smooth, out_curve: FadeCurve::Linear };
        assert!(f.is_empty(), "zero durations still count as empty for rendering");
        assert!(!f.is_default(), "non-default curve must serialize");
        let raw = serde_json::to_string(&f).unwrap();
        let back: ClipFades = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, f);
    }
}
