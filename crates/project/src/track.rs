use super::HexColor;
use super::label::Label;
use super::sequence::bounded_time_range;
use super::{
    ClipId, Deserialize, EffectInstance, EssentialSound, FrameRate, GraphicMeta, ItemId, MarkerId, MixerStrip, MulticamSel, Param, ParamValue, Serialize, Tick,
    TimeMap, TimeRange, TrackId, TransitionId, graphic, mask,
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
    /// Audio clips: the clip got its speed from its linked picture's Time Remapping (Remap Audio),
    /// not on its own, so it returns to normal speed when Remap Audio is turned off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub follows_remap: bool,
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
    /// The timeline time an edit or a read at playhead `ph` uses on this clip when it has no
    /// explicit time: the playhead held on one of the clip's sequence frames at `rate`. With the
    /// playhead at or past the out point, that is the start of the clip's last frame, where the
    /// keyframe navigator can stop, not the tick before the out point between two frames. A clip
    /// with no sequence-frame start keeps the playhead pinned to `[start, end - 1]`.
    pub fn playhead_edit_time(&self, ph: Tick, rate: FrameRate) -> Tick {
        self.playhead_frame_in(ph, rate).unwrap_or_else(|| ph.clamp(self.start, (self.end() - Tick(1)).max(self.start)))
    }
    /// The playhead `ph` held on the first or last sequence frame that starts inside `[start, end)`,
    /// or snapped to a frame between them; `None` when no frame starts inside it.
    fn playhead_frame_in(&self, ph: Tick, rate: FrameRate) -> Option<Tick> {
        if self.duration <= Tick::ZERO {
            return None;
        }
        let end_minus_one = self.start.0.checked_add(self.duration.0)?.checked_sub(1)?;
        let start = self.start.max(Tick::ZERO);
        if end_minus_one < 0 || start.0 > end_minus_one {
            return None;
        }
        let last = rate.snap(Tick(end_minus_one));
        if last < start || last.0 > end_minus_one {
            return None;
        }
        let snapped_start = rate.snap(start);
        let first = if snapped_start >= start {
            snapped_start
        } else {
            let next_tick = rate.tick_of(rate.frame_at(start).checked_add(1)?);
            if next_tick < start || rate.snap(next_tick) != next_tick {
                return None;
            }
            next_tick
        };
        if first > last {
            return None;
        }
        Some(if ph <= first {
            first
        } else if ph >= last {
            last
        } else {
            rate.snap(ph).clamp(first, last)
        })
    }
    /// Media time displayed at timeline time `t`.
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
        self.source_clock().moving_at(t)
    }
    /// [`TrackItem::source_time_at`] for many timeline times (every sample of a sound, every pixel
    /// of a waveform): a remapped clip's speed curve is built once.
    pub fn source_clock(&self) -> SourceClock<'_> {
        let map = self.time_map();
        let out = map.as_ref().map(|m| m.advance(self.source_in, self.duration));
        SourceClock { item: self, map, out }
    }
    /// Media time consumed by the item (the source out point).
    pub fn source_out(&self) -> Tick {
        self.media_after(self.source_in, self.duration)
    }
    /// The Time Remapping speed curve, when the clip's Time Remapping speed is keyframed (and the
    /// effect is on): the clip's timing then follows it and `speed` holds the average speed.
    pub fn time_map(&self) -> Option<TimeMap> {
        if !self.is_remapped() {
            return None;
        }
        TimeMap::from_param(self.effect("time_remap")?.param("speed")?)
    }
    /// Whether the clip plays at the speeds of keyframed Time Remapping (see [`TrackItem::time_map`]).
    pub fn is_remapped(&self) -> bool {
        self.effect("time_remap").is_some_and(|e| e.enabled && e.param("speed").is_some_and(Param::is_animated))
    }
    /// Whether the clip's Time Remapping also changes the speed of its linked sound (Remap Audio,
    /// off unless turned on).
    pub fn remaps_audio(&self) -> bool {
        self.effect("time_remap").and_then(|e| e.param("audio")).and_then(|p| p.value.as_bool()).unwrap_or(false)
    }
    /// The media time reached by playing `d` of this clip's timeline (backwards when negative) from
    /// media time `m`, at the clip's speed or along its Time Remapping curve.
    pub fn media_after(&self, m: Tick, d: Tick) -> Tick {
        match self.time_map() {
            Some(map) => map.advance(m, d),
            None => m + Tick((d.0 as f64 * self.speed.abs()).round() as i64),
        }
    }
    /// Timeline time the clip takes to play the media from `a` to `b` (negative when `b` comes
    /// first), unrounded: callers round or floor it as their limit needs.
    pub fn timeline_span(&self, a: Tick, b: Tick) -> f64 {
        match self.time_map() {
            Some(map) => map.span(a, b),
            None => (b - a).0 as f64 / self.speed.abs().max(1e-9),
        }
    }
    /// The keyframe of `param` (one of this clip's parameters) that a playhead showing media time
    /// `mt` is on: one at `mt`, or, on a remapped clip, the nearest within half a `frame` of it on
    /// the timeline. A ramp's change moves the clip's keyframes off the sequence's frames, where a
    /// playhead (which snaps to frames) can no longer land on them exactly. On the clip's last frame
    /// that is any keyframe from there to the clip's end: the frame after it is outside the clip.
    /// Keyframes trimmed off the clip don't count, however close to its edge they are; one that
    /// rounding left a hair past the edge (a thousandth of a frame) does.
    pub fn keyframe_near(&self, param: &Param, mt: Tick, frame: Tick) -> Option<Tick> {
        if param.keyframes.iter().any(|k| k.time == mt) {
            return Some(mt);
        }
        let map = self.time_map()?;
        let out = map.advance(self.source_in, self.duration);
        let hair = Tick(frame.0.max(0) / 1000 + 1);
        let shown = self.source_in - hair..out + hair;
        let frame = frame.0.max(1) as f64;
        let half = (frame / 2.0).floor();
        // timeline time from `mt` to the clip's end
        let left = if self.reverse { map.span(self.source_in, mt + Tick(1)) } else { map.span(mt, out) };
        let on = |d: f64| d.abs() <= half || (left <= frame + 1.0 && d > 0.0 && d < left);
        let away = |k: Tick| if self.reverse { map.span(k, mt) } else { map.span(mt, k) };
        param
            .keyframes
            .iter()
            .filter(|k| shown.contains(&k.time))
            .map(|k| (k.time, away(k.time)))
            .filter(|(_, d)| on(*d))
            .min_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .map(|(k, _)| k)
    }
    /// Timeline time at which the clip shows media time `m` (the inverse of
    /// [`TrackItem::moving_source_time_at`]; outside the clip for media it doesn't show).
    pub fn timeline_time_of(&self, m: Tick) -> Tick {
        let rel = if self.reverse { self.timeline_span(m + Tick(1), self.source_out()) } else { self.timeline_span(self.source_in, m) };
        Tick(self.start.0.saturating_add(rel.round() as i64))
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
                // a static Time Remapping speed is the clip's speed, shown by the speed badge
                && (e.effect != "time_remap" || e.is_animated())
                && (e.is_animated()
                    || !e.masks.is_empty()
                    || e.def().is_some_and(|d| d.params.iter().any(|p| e.params.get(p.id).is_some_and(|v| !param_eq_default(&v.value, &p.default)))))
        })
    }
}

/// A clip's media times at timeline times ([`TrackItem::source_clock`]).
pub struct SourceClock<'a> {
    item: &'a TrackItem,
    map: Option<TimeMap>,
    /// The source out point along the curve (where a reversed remapped clip starts).
    out: Option<Tick>,
}

impl SourceClock<'_> {
    /// [`TrackItem::source_time_at`].
    pub fn at(&self, t: Tick) -> Tick {
        match self.item.frame_hold {
            Some(h) => h,
            None => self.moving_at(t),
        }
    }
    /// [`TrackItem::moving_source_time_at`].
    pub fn moving_at(&self, t: Tick) -> Tick {
        let it = self.item;
        let rel = t - it.start;
        if let (Some(m), Some(out)) = (&self.map, self.out) {
            return if it.reverse { m.advance(out, -rel) - Tick(1) } else { m.advance(it.source_in, rel) };
        }
        let scaled = Tick((rel.0 as f64 * it.speed.abs()).round() as i64);
        if it.reverse { it.source_in + Tick((it.duration.0 as f64 * it.speed.abs()).round() as i64) - scaled - Tick(1) } else { it.source_in + scaled }
    }
    /// Whether the clock follows a Time Remapping curve.
    pub fn is_remapped(&self) -> bool {
        self.map.is_some()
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
