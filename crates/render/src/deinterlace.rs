//! Deinterlacing of decoded frames: the source stage behind the Deinterlace effect and Clip ▸ Field
//! Options ▸ Always Deinterlace.
//!
//! The stage works on the decoded [`VideoFrame`], plane by plane, before colour management, box
//! decimation and the GPU upload: that is the only place where the rows of the two fields are still
//! told apart (the picture is read as coded, before the container's display rotation; later it is
//! scaled, rotated, converted to RGB and decimated). Rows are
//! numbered from 0; the *upper* field is the even rows, the *lower* field the odd rows, in every plane
//! (interlaced 4:2:0 chroma alternates between the fields by row too).
//!
//! The methods are written from first principles:
//!
//! - **Line Doubling**: the rows of one field are kept as they are, each row of the other is the
//!   average of the kept rows above and below it.
//! - **Field Blend**: every row becomes ¼ row above + ½ row + ¼ row below, so both fields are in
//!   every row.
//! - **Edge Interpolation**: like Line Doubling, but the two samples to average are looked for along
//!   the edge: the shift `d` (−2..=2 columns) with the smallest sum of absolute differences between
//!   the row above shifted by `+d` and the row below shifted by `−d`, over three columns. A tie goes
//!   to the vertical (`d = 0`), then to the smaller `|d|`. The result is held between the two
//!   vertical neighbours, so a wrong direction cannot overshoot.
//! - **Motion Adaptive**: where the picture is still, the other field of the same frame is right and
//!   the frame is kept (weave); where it moves, that field belongs to another instant and the sample
//!   is rebuilt as in Edge Interpolation. The motion of a missing sample is the larger of the change
//!   between the previous and the next frame at that row and the comb of the current frame
//!   (distance from the row's vertical neighbours' mean, less their own difference). A chroma
//!   sample also takes the motion measured on the chroma planes themselves, so a coloured edge that
//!   moves without a change of luma is rebuilt too.

use std::sync::Arc;

use filmcraft_frame::{Chroma, PixelData, VideoFrame};
use filmcraft_media::{FieldOrder, FrameRequest, MediaInfo, MediaKind, Result as MediaResult, SharedSource};
use filmcraft_project::{EffectInstance, FieldProcessing, ItemKind, Project, Sequence, TimeInterpolation, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use rayon::prelude::*;

/// The Deinterlace effect's id.
pub const EFFECT_ID: &str = "deinterlace";

// ---------------------------------------------------------------------------------------------
// parameters

/// How the missing rows of a field are rebuilt (the Method choice, in its order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    LineDoubling,
    FieldBlend,
    EdgeInterpolation,
    MotionAdaptive,
}

impl Method {
    fn from_choice(i: u32) -> Self {
        match i {
            0 => Method::LineDoubling,
            1 => Method::FieldBlend,
            2 => Method::EdgeInterpolation,
            _ => Method::MotionAdaptive,
        }
    }
}

/// One of the two fields of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The even rows.
    Upper,
    /// The odd rows.
    Lower,
}

impl Field {
    pub fn other(self) -> Field {
        match self {
            Field::Upper => Field::Lower,
            Field::Lower => Field::Upper,
        }
    }
    fn parity(self) -> usize {
        match self {
            Field::Upper => 0,
            Field::Lower => 1,
        }
    }
    /// The English label.
    pub fn label(self) -> &'static str {
        match self {
            Field::Upper => "Upper First",
            Field::Lower => "Lower First",
        }
    }
    fn of_media(order: FieldOrder) -> Option<Field> {
        match order {
            FieldOrder::UpperFirst => Some(Field::Upper),
            FieldOrder::LowerFirst => Some(Field::Lower),
            FieldOrder::Progressive => None,
        }
    }
}

/// What [`deinterlace`] does to one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub method: Method,
    /// The field whose rows are kept (Field Blend mixes both and ignores it).
    pub keep: Field,
    /// Motion Adaptive: the motion, in percent of the format's full scale, below which the frame is
    /// kept as it is and above twice which it is rebuilt (0: everything counts as moving).
    pub threshold: f32,
    /// Whether chroma rows alternate between the fields (interlaced source); progressive 4:2:0
    /// chroma rows describe adjacent luma row pairs and are not rebuilt by field parity.
    pub chroma_interlaced: bool,
}

/// Where a clip's deinterlacing comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// An enabled Deinterlace effect on the clip (the first one).
    Effect,
    /// Clip ▸ Field Options ▸ Always Deinterlace, with the effect's default settings.
    FieldOptions,
}

/// A clip's deinterlacing as it is asked for, before the media's field order and the time are known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub origin: Origin,
    /// The chosen field order; `None` is Auto.
    pub order: Option<Field>,
    pub method: Method,
    pub threshold: f32,
    /// Output ▸ Field Rate.
    pub field_rate: bool,
}

impl Params {
    /// The settings of Field Options ▸ Always Deinterlace: Motion Adaptive at its default threshold
    /// (the effect itself starts at Edge Interpolation).
    pub const FIELD_OPTIONS: Params = Params { origin: Origin::FieldOptions, order: None, method: Method::MotionAdaptive, threshold: 10.0, field_rate: false };

    fn of_effect(e: &EffectInstance) -> Params {
        let choice = |id: &str| {
            let def = e.def().and_then(|d| d.param(id));
            let len = def
                .map(|d| match &d.kind {
                    filmcraft_project::ParamKind::Choice(o) => o.len(),
                    _ => 0,
                })
                .unwrap_or(0);
            let default = def
                .and_then(|d| if let filmcraft_project::ParamValue::Choice(c) = &d.default { Some(*c) } else { None })
                .filter(|c| (*c as usize) < len)
                .unwrap_or(0);
            match e.param(id).map(|p| &p.value) {
                Some(filmcraft_project::ParamValue::Choice(c)) if (*c as usize) < len => *c,
                _ => default,
            }
        };
        // A non-animatable parameter's render value is its static value, not a stray saved key.
        let threshold = if e.def().and_then(|d| d.param("threshold")).is_some_and(|d| !d.animatable) {
            match e.param("threshold").map(|p| &p.value) {
                Some(filmcraft_project::ParamValue::Float(v)) => *v,
                _ => 10.0,
            }
        } else {
            e.f64_at("threshold", Tick::ZERO)
        };
        Params {
            origin: Origin::Effect,
            order: match choice("field_order") {
                1 => Some(Field::Upper),
                2 => Some(Field::Lower),
                _ => None,
            },
            method: Method::from_choice(choice("mode")),
            threshold: if threshold.is_finite() { threshold.clamp(0.0, 100.0) as f32 } else { 10.0 },
            field_rate: choice("output") == 1,
        }
    }
}

/// The deinterlacing a clip asks for: its first enabled Deinterlace effect, else Always Deinterlace
/// in Field Options (the effect's settings win when both are set, and the frame is deinterlaced
/// once). `None`: the clip is shown as decoded.
pub fn params_of(item: &TrackItem) -> Option<Params> {
    item.effects
        .iter()
        .find(|e| e.enabled && e.effect == EFFECT_ID)
        .map(Params::of_effect)
        .or_else(|| item.field_options.filter(|f| f.processing == FieldProcessing::AlwaysDeinterlace).map(|_| Params::FIELD_OPTIONS))
}

/// Whether Effect Controls shows parameter `id` of Deinterlace instance `e`: Motion Threshold only
/// counts for Motion Adaptive, so it is hidden with the other methods (its value is kept).
pub fn shows_param(e: &EffectInstance, id: &str) -> bool {
    id != "threshold" || Params::of_effect(e).method == Method::MotionAdaptive
}

/// The dominant (first in time) field and whether it was guessed. An explicit order wins; Auto takes
/// the media's, and with media that is progressive or says nothing it is Upper First, a guess.
/// Reverse Field Dominance turns Auto around (the guess too) and leaves an explicit order alone.
pub fn dominant_field(order: Option<Field>, media: Option<FieldOrder>, reverse_dominance: bool) -> (Field, bool) {
    if let Some(f) = order {
        return (f, false);
    }
    let (field, assumed) = match media.and_then(Field::of_media) {
        Some(f) => (f, false),
        None => (Field::Upper, true),
    };
    (if reverse_dominance { field.other() } else { field }, assumed)
}

/// The field order of a clip's media: the one the project records, else the one the opened source
/// reports. Projects saved before the order was recorded have none, and the file still knows it.
/// The stage and the status both use this, so they cannot disagree.
pub fn media_order(recorded: Option<FieldOrder>, opened: Option<&MediaInfo>) -> Option<FieldOrder> {
    recorded.or_else(|| opened.and_then(|i| i.video.as_ref()).and_then(|v| v.field_order))
}

/// The field order the project records for `item`'s media.
fn recorded_order(project: &Project, item: &TrackItem) -> Option<FieldOrder> {
    project.resolve_media(item.item).and_then(|(_, m, _)| m.info.video.as_ref()).and_then(|v| v.field_order)
}

/// Whether [`status`] needs the opened source's info to tell the media's order: the order is Auto
/// and the project records none. Only then is it worth opening the file to ask.
pub fn needs_opened_info(project: &Project, item: &TrackItem) -> bool {
    params_of(item).is_some_and(|p| p.order.is_none()) && shows_media(project, item) && recorded_order(project, item).is_none()
}

/// Whether the status or the stage should use the opened original's rate: movies can be replaced
/// at the same path with another frame rate, while stills keep the project timebase.
pub fn needs_opened_rate(project: &Project, item: &TrackItem) -> bool {
    params_of(item).is_some() && shows_media(project, item) && project.resolve_media(item.item).is_some_and(|(_, m, _)| m.info.kind != MediaKind::Still)
}

/// Which field Field Rate keeps at `phase`, the position (0..1) of the exact media time inside its
/// media frame: the dominant one in the first half, the other in the second.
pub fn field_at_phase(dominant: Field, phase: f64) -> Field {
    if phase >= 0.5 { dominant.other() } else { dominant }
}

/// A frame's deinterlacing ready to run. The field order is settled when a frame is fetched, from
/// the opened source (see [`media_order`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stage {
    method: Method,
    threshold: f32,
    /// The chosen field order; `None` is Auto.
    order: Option<Field>,
    reverse_dominance: bool,
    /// The order the project records for the media.
    recorded: Option<FieldOrder>,
    /// Field Rate: where the shown time falls inside its media frame; `None` keeps the dominant field.
    phase: Option<f64>,
}

impl Stage {
    pub fn method(&self) -> Method {
        self.method
    }
    /// The settings for a source that reports `opened`.
    pub fn settings(&self, opened: Option<&MediaInfo>) -> Settings {
        let order = media_order(self.recorded, opened);
        let (dominant, _) = dominant_field(self.order, order, self.reverse_dominance);
        let keep = self.phase.map_or(dominant, |phase| field_at_phase(dominant, phase));
        Settings { method: self.method, keep, threshold: self.threshold, chroma_interlaced: order != Some(FieldOrder::Progressive) }
    }
}

/// The stage of `item` at timeline time `t`, shown from media `src_rate` in a sequence running at
/// `seq_rate`. Field Rate alternates the fields only where [`field_rate_blocked`] says nothing stops it.
pub fn stage_for(project: &Project, item: &TrackItem, t: Tick, src_rate: FrameRate, seq_rate: FrameRate) -> Option<Stage> {
    let p = params_of(item)?;
    if !shows_media(project, item) {
        return None;
    }
    let kind = project.resolve_media(item.item).map(|(_, m, _)| m.info.kind);
    let phase = (p.field_rate && field_rate_blocked_kind(item, p.method, src_rate, seq_rate, kind).is_none()).then(|| media_phase(item, t, src_rate));
    Some(Stage {
        method: p.method,
        threshold: p.threshold,
        order: p.order,
        reverse_dominance: item.field_options.is_some_and(|f| f.reverse_field_dominance),
        recorded: recorded_order(project, item),
        phase,
    })
}

/// Why Output ▸ Field Rate shows the same as Frame Rate for `item`, if it does: a frame hold shows
/// one time; Frame Blending and Optical Flow mix whole frames when the speed or the rate differs
/// from the sequence's; Field Blend has both fields in every row already; and a sequence that does
/// not run faster than the clip puts every frame in the same half of a media frame. This decides
/// both what the stage does and what the notes say.
pub fn field_rate_blocked(item: &TrackItem, method: Method, media_rate: FrameRate, seq_rate: FrameRate) -> Option<Note> {
    field_rate_blocked_kind(item, method, media_rate, seq_rate, None)
}

/// [`field_rate_blocked`] with the source's media kind: a still never blends, matching
/// `media_interpolation`, so its interpolation setting must not block Field Rate.
fn field_rate_blocked_kind(item: &TrackItem, method: Method, media_rate: FrameRate, seq_rate: FrameRate, kind: Option<MediaKind>) -> Option<Note> {
    let blends = kind != Some(MediaKind::Still)
        && item.time_interpolation != TimeInterpolation::FrameSampling
        && ((item.speed.abs() - 1.0).abs() >= 1e-9 || media_rate.frame_duration() != seq_rate.frame_duration());
    if item.frame_hold.is_some() {
        Some(Note::FieldRateFrameHold)
    } else if blends {
        Some(Note::FieldRateInterpolation)
    } else if method == Method::FieldBlend {
        Some(Note::FieldRateFieldBlend)
    } else if kind != Some(MediaKind::Still) && seq_rate.as_f64() <= item.speed.abs() * media_rate.as_f64() + 1e-9 {
        // a sequence frame then spans a whole media frame or more: every one lands in the same half
        Some(Note::FieldRateSequenceRate)
    } else {
        None
    }
}

/// Whether `item` shows a media frame (a clip or a subclip whose media has video), the only kind a
/// source stage reaches: a video clip relinked to audio-only media has no frame to deinterlace.
pub fn shows_media(project: &Project, item: &TrackItem) -> bool {
    project.item(item.item).is_some_and(|p| matches!(p.kind, ItemKind::Media(_) | ItemKind::Subclip { .. }))
        && project.resolve_media(item.item).is_some_and(|(_, m, _)| m.info.video.is_some())
}

/// Where the exact media time shown at `t` falls inside its media frame, 0 (the frame's start) up to
/// 1 (the next frame's start). A frame hold shows one time, so one phase.
pub fn media_phase(item: &TrackItem, t: Tick, src_rate: FrameRate) -> f64 {
    if src_rate.frame_duration().0 <= 0 {
        return 0.0;
    }
    let ft = item.source_time_at(t);
    let f = src_rate.frame_at(ft);
    let (f0, f1) = (src_rate.tick_of(f), src_rate.tick_of(f + 1));
    ((ft - f0).0 as f64 / (f1 - f0).0.max(1) as f64).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------------------------
// fetching

/// The frame of `src` at `time` for a clip with `stage`: deinterlaced, its rows as coded
/// ([`filmcraft_media::coded`]: the clean aperture cut, the display rotation not applied, so the fields
/// are the file's), with the quarter turns still to apply: they come back with it. Without a stage it is the
/// source's frame at `want` of its size. With one the frame is asked at full size, so the rows are
/// the real ones, and the caller's decimation brings it down afterwards.
///
/// Motion Adaptive also reads the frames before and after `time` from the same source.
pub fn fetch_unturned(src: &SharedSource, time: Tick, want: f32, stage: Option<&Stage>) -> MediaResult<(Arc<VideoFrame>, u8)> {
    let Some(stage) = stage else { return src.video_frame_unturned(FrameRequest { time, scale: want }) };
    let settings = stage.settings(Some(src.info()));
    // the reads, the neighbours too (a turned neighbour would not fit the current frame); the work on
    // the rows needs none of the read scope
    let (cur, turns, prev, next) = filmcraft_media::coded::read(|| {
        let (cur, turns) = src.video_frame_unturned(FrameRequest { time, scale: 1.0 })?;
        let (prev, next) = if settings.method == Method::MotionAdaptive && settings.threshold > 0.0 { neighbours(src, time) } else { (None, None) };
        MediaResult::Ok((cur, turns, prev, next))
    })?;
    Ok((Arc::new(deinterlace(&cur, prev.as_deref(), next.as_deref(), settings)), turns))
}

/// [`fetch_unturned`] with the display rotation applied: the upright frame.
pub fn fetch(src: &SharedSource, time: Tick, want: f32, stage: Option<&Stage>) -> MediaResult<Arc<VideoFrame>> {
    let Some(stage) = stage else { return src.video_frame(FrameRequest { time, scale: want }) };
    let (frame, turns) = fetch_unturned(src, time, want, Some(stage))?;
    Ok(if turns % 4 == 0 { frame } else { Arc::new(frame.rotated(turns)) })
}

/// The media frames before and after the one shown at `time` (`None` at the ends of the media, or
/// where a frame can't be decoded).
fn neighbours(src: &SharedSource, time: Tick) -> (Option<Arc<VideoFrame>>, Option<Arc<VideoFrame>>) {
    let info: &filmcraft_media::MediaInfo = src.info();
    let rate = info.frame_rate();
    if rate.frame_duration().0 <= 0 {
        return (None, None);
    }
    let f = rate.frame_at(time);
    let get = |frame: i64| -> Option<Arc<VideoFrame>> {
        let at = rate.tick_of(frame);
        // a neighbour that can't be read only costs the frame its motion test: the monitors must not count it
        let read = || filmcraft_media::optional::read(|| src.video_frame_unturned(FrameRequest { time: at, scale: 1.0 }));
        (frame >= 0 && at < info.duration).then(|| read().ok()).flatten().map(|(f, _)| f)
    };
    (get(f - 1), get(f + 1))
}

// ---------------------------------------------------------------------------------------------
// status and notes (Rule 15: what the stage does and doesn't do, said in the GUI and in results)

/// Something worth telling the user about a clip's deinterlacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Note {
    /// The effect works on the clip's source frames, wherever it sits in the stack.
    BeforeOtherEffects,
    /// The clip isn't a video clip: nested sequences, graphics and adjustment layers are untouched.
    VideoClipsOnly,
    /// The order was read from the media.
    OrderFromMedia(Field),
    /// The order is the media's turned around by Reverse Field Dominance.
    OrderFromMediaReversed { media: Field, used: Field },
    /// The media doesn't say: Upper First (or Lower First, reversed) is a guess.
    OrderAssumed(Field),
    /// The media says it is progressive, so it has no field order: Upper First (or Lower First,
    /// reversed) is a guess.
    OrderProgressive(Field),
    /// Field Rate shows the same as Frame Rate: the sequence doesn't run faster than the clip.
    FieldRateSequenceRate,
    /// Field Rate shows the same as Frame Rate: a frame hold shows one time.
    FieldRateFrameHold,
    /// Field Rate shows the same as Frame Rate: Frame Blending or Optical Flow mixes whole frames.
    FieldRateInterpolation,
    /// Field Rate shows the same as Frame Rate: Field Blend already has both fields in every row.
    FieldRateFieldBlend,
    /// Field Options ▸ Always Deinterlace is set as well: the effect's settings are used.
    FieldOptionsToo,
    /// Another enabled Deinterlace effect comes first on the clip: this one is not used.
    NotUsed,
    /// Field Options ▸ Flicker Removal is stored but nothing applies it yet.
    FlickerRemovalNotApplied,
    /// The original is missing, so the monitors show the clip's proxy as it is.
    ProxyShownOriginalMissing,
}

impl Note {
    /// The note in English (the key the interface translates).
    pub fn text(self) -> String {
        match self {
            Note::BeforeOtherEffects => "Works on the clip's source frames, before other effects.".into(),
            Note::VideoClipsOnly => "Deinterlace works on video clips only.".into(),
            Note::OrderFromMedia(f) => format!("Field order: {} (from the media).", f.label()),
            Note::OrderFromMediaReversed { media, used } => {
                format!("Field order: {} (Reverse Field Dominance; the media says {}).", used.label(), media.label())
            }
            Note::OrderAssumed(f) => format!("Field order: {} (assumed: the media does not say).", f.label()),
            Note::OrderProgressive(f) => format!("Field order: {} (the media says it is progressive).", f.label()),
            Note::FieldRateSequenceRate => "Field Rate has no effect: the sequence frame rate is not above the clip's.".into(),
            Note::FieldRateFrameHold => "Field Rate has no effect: a frame hold shows one moment.".into(),
            Note::FieldRateInterpolation => "Field Rate has no effect: Frame Blending and Optical Flow mix whole frames, so it shows Frame Rate.".into(),
            Note::FieldRateFieldBlend => "Field Rate has no effect: Field Blend already mixes both fields.".into(),
            Note::FieldOptionsToo => "Clip \u{25B8} Field Options also deinterlaces this clip; the effect's settings are used.".into(),
            Note::NotUsed => "Only the first enabled Deinterlace effect on a clip is used; this one has no effect.".into(),
            Note::FlickerRemovalNotApplied => "Flicker Removal is not applied yet.".into(),
            Note::ProxyShownOriginalMissing => {
                "Not deinterlaced in the monitors: the original media is missing or unreadable, so its proxy is shown as it is. Export needs the original."
                    .into()
            }
        }
    }
}

/// What the source stage does for a clip, for the interface and for automation.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// The source stage runs for the clip.
    pub active: bool,
    pub origin: Option<Origin>,
    /// The dominant field the stage uses (Upper First when nothing asks for deinterlacing).
    pub field_order: Field,
    /// The order is a guess: the media is progressive or doesn't say.
    pub assumed: bool,
    /// The monitors show the clip's proxy as it is, the original being missing: the stage doesn't run
    /// there ([`Self::bypassed_for_proxy`]). Export still reads the original.
    pub bypassed: bool,
    pub notes: Vec<Note>,
}

impl Status {
    /// Says that the monitors show the proxy of a clip whose original is missing, without the stage.
    pub fn bypassed_for_proxy(&mut self) {
        self.bypassed = true;
        self.notes.push(Note::ProxyShownOriginalMissing);
    }
}

/// The status of `item`'s deinterlacing in `seq`.
///
/// `opened` is the info of the opened original, for a project that records no field order (see
/// [`needs_opened_info`]); `None` where the file wasn't opened.
pub fn status(project: &Project, seq: &Sequence, item: &TrackItem, opened: Option<&MediaInfo>) -> Status {
    let effect = item.effects.iter().find(|e| e.enabled && e.effect == EFFECT_ID);
    let options = item.field_options.filter(|f| f.processing == FieldProcessing::AlwaysDeinterlace);
    let mut notes = Vec::new();
    if item.field_options.is_some_and(|f| f.processing == FieldProcessing::FlickerRemoval) {
        notes.push(Note::FlickerRemovalNotApplied);
    }
    let p = params_of(item);
    let Some(p) = p else {
        return Status { active: false, origin: None, field_order: Field::Upper, assumed: false, bypassed: false, notes };
    };
    if effect.is_some() {
        notes.insert(0, Note::BeforeOtherEffects);
    }
    if !shows_media(project, item) {
        notes.push(Note::VideoClipsOnly);
        return Status { active: false, origin: Some(p.origin), field_order: Field::Upper, assumed: false, bypassed: false, notes };
    }
    let media_info = project.resolve_media(item.item).map(|(_, m, _)| &m.info);
    let media = media_order(recorded_order(project, item), opened);
    let (field_order, assumed) = dominant_field(p.order, media, item.field_options.is_some_and(|f| f.reverse_field_dominance));
    let rate_info = if media_info.is_some_and(|i| i.kind == MediaKind::Still) { media_info } else { opened.or(media_info) };
    if p.order.is_none() {
        notes.push(match (assumed, media) {
            (false, Some(m)) if Field::of_media(m).is_some_and(|f| f != field_order) => {
                Note::OrderFromMediaReversed { media: field_order.other(), used: field_order }
            }
            (false, _) => Note::OrderFromMedia(field_order),
            (true, Some(FieldOrder::Progressive)) => Note::OrderProgressive(field_order),
            (true, _) => Note::OrderAssumed(field_order),
        });
    }
    if effect.is_some() && options.is_some() {
        notes.push(Note::FieldOptionsToo);
    }
    if p.field_rate
        && let Some(media_rate) = rate_info.map(|i| i.frame_rate())
        && let Some(note) = field_rate_blocked_kind(item, p.method, media_rate, seq.settings.frame_rate, media_info.map(|i| i.kind))
    {
        notes.push(note);
    }
    Status { active: true, origin: Some(p.origin), field_order, assumed, bypassed: false, notes }
}

/// The notes to show for the Deinterlace instance at `effect_index` of `item`: the status's for the
/// instance that is used (the first enabled one, see [`params_of`]), [`Note::NotUsed`] for any other
/// enabled one, none for a disabled instance or another effect. `opened` as for [`status`];
/// `proxy_shown`: the monitors show the clip's proxy as it is, its original being missing.
pub fn instance_notes(project: &Project, seq: &Sequence, item: &TrackItem, effect_index: usize, opened: Option<&MediaInfo>, proxy_shown: bool) -> Vec<Note> {
    match item.effects.get(effect_index) {
        Some(e) if e.enabled && e.effect == EFFECT_ID => {
            if item.effects.iter().position(|e| e.enabled && e.effect == EFFECT_ID) == Some(effect_index) {
                let mut st = status(project, seq, item, opened);
                if proxy_shown && st.active {
                    st.bypassed_for_proxy();
                }
                st.notes
            } else {
                vec![Note::NotUsed]
            }
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// the algorithms

/// A sample type of a frame plane.
trait Sample: Copy + Send + Sync {
    /// The value as f32 (a float that isn't finite reads as 0).
    fn get(self) -> f32;
    /// The sample for `v`, rounded to the nearest and held inside `0..=max` (floats: finite).
    fn put(v: f32, max: f32) -> Self;
}

impl Sample for u8 {
    fn get(self) -> f32 {
        f32::from(self)
    }
    fn put(v: f32, max: f32) -> u8 {
        v.round().clamp(0.0, max.min(255.0)) as u8
    }
}

impl Sample for u16 {
    fn get(self) -> f32 {
        f32::from(self)
    }
    fn put(v: f32, max: f32) -> u16 {
        v.round().clamp(0.0, max.min(65535.0)) as u16
    }
}

impl Sample for f32 {
    fn get(self) -> f32 {
        if self.is_finite() { self } else { 0.0 }
    }
    fn put(v: f32, _max: f32) -> f32 {
        if v.is_finite() { v } else { 0.0 }
    }
}

/// The shape of one plane (or of the packed RGBA picture) and how the algorithms read it.
#[derive(Clone, Copy)]
struct Geo {
    w: usize,
    h: usize,
    /// Interleaved channels per pixel (1 for a plane, 4 for RGBA).
    ch: usize,
    /// Channels that add up to the edge direction's cost and to the motion (RGBA: the colour ones).
    cost_ch: usize,
    /// Largest horizontal shift the edge search tries.
    reach: usize,
    /// The format's full scale.
    max: f32,
}

impl Geo {
    fn row_len(&self) -> usize {
        self.w * self.ch
    }
    fn len(&self) -> usize {
        self.row_len() * self.h
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Line,
    Blend,
    Edge,
    /// Edge Interpolation weighed per sample by the motion map.
    Adaptive,
}

/// One plane with its previous and next frame's.
struct Planes<'a, T> {
    cur: &'a [T],
    prev: Option<&'a [T]>,
    next: Option<&'a [T]>,
}

/// The neighbours of a missing row: the rows above and below, a missing one standing for the other.
fn neighbours_of<T>(data: &[T], g: Geo, y: usize) -> (&[T], &[T]) {
    let rl = g.row_len();
    let row = |r: usize| &data[r * rl..(r + 1) * rl];
    match (y.checked_sub(1), (y + 1 < g.h).then_some(y + 1)) {
        (Some(a), Some(b)) => (row(a), row(b)),
        (Some(a), None) => (row(a), row(a)),
        (None, Some(b)) => (row(b), row(b)),
        (None, None) => (row(y), row(y)),
    }
}

/// The row indices of the neighbours above and below row `y`, with a missing one standing for the
/// other.
fn neighbour_rows(y: usize, h: usize) -> (usize, usize) {
    match (y.checked_sub(1), (y + 1 < h).then_some(y + 1)) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, a),
        (None, Some(b)) => (b, b),
        (None, None) => (y, y),
    }
}

/// The value Edge Interpolation gives channel `c` of pixel `x`, between the rows `a` (above) and `b`
/// (below).
fn edge_value<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize, c: usize, shift: isize) -> f32 {
    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize * g.ch;
    let (xa, xb) = (col(x as isize + shift), col(x as isize - shift));
    let (mid_a, mid_b) = (a[x * g.ch + c].get(), b[x * g.ch + c].get());
    let v = (a[xa + c].get() + b[xb + c].get()) / 2.0;
    v.clamp(mid_a.min(mid_b), mid_a.max(mid_b))
}

/// The value Edge Interpolation gives colour channel `c` of premultiplied RGBA pixel `x`, between
/// rows `a` and `b`: constrain the straight colour, then premultiply by the final alpha.
fn edge_straight_value<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize, c: usize, shift: isize) -> f32 {
    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize * g.ch;
    let (xa, xb) = (col(x as isize + shift), col(x as isize - shift));
    let (aa, ab) = (a[xa + 3].get() / g.max, b[xb + 3].get() / g.max);
    let cover = (aa + ab) / 2.0;
    let shifted = if cover > 0.0 { ((a[xa + c].get() / g.max) + (b[xb + c].get() / g.max)) / (2.0 * cover) } else { 0.0 };
    let straight = |row: &[T]| {
        let alpha = row[x * g.ch + 3].get() / g.max;
        (alpha > 0.0).then(|| (row[x * g.ch + c].get() / g.max) / alpha)
    };
    let value = match (straight(a), straight(b)) {
        (Some(ma), Some(mb)) => shifted.clamp(ma.min(mb), ma.max(mb)),
        (Some(m), None) | (None, Some(m)) => m,
        (None, None) => 0.0,
    };
    value * edge_value(a, b, g, x, 3, shift)
}

/// The shift of the edge through pixel `x` between rows `a` and `b`: the one with the least summed
/// difference over three columns; a tie keeps the vertical, then the smaller shift. `cost` scores
/// one pair of source columns `(upper, lower)`.
fn edge_shift_with(g: Geo, x: usize, cost: impl Fn(usize, usize) -> f32) -> isize {
    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize;
    let score = |d: isize| -> f32 {
        (-1..=1isize)
            .map(|k| {
                let (xa, xb) = (col(x as isize + k + d), col(x as isize + k - d));
                cost(xa, xb)
            })
            .sum()
    };
    let mut best = (score(0), 0isize);
    for m in 1..=g.reach as isize {
        for d in [-m, m] {
            let c = score(d);
            if c < best.0 {
                best = (c, d);
            }
        }
    }
    best.1
}

/// The edge shift of an opaque (or non-straight) plane: raw colour differences only.
fn edge_shift<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize) -> isize {
    edge_shift_with(g, x, |xa, xb| {
        let (ia, ib) = (xa * g.ch, xb * g.ch);
        (0..g.cost_ch).map(|c| (a[ia + c].get() - b[ib + c].get()).abs()).sum::<f32>()
    })
}

/// The edge shift of straight-alpha RGBA: hidden colour (alpha 0) contributes nothing, colour is
/// compared premultiplied by alpha, and the alpha matte itself counts as a difference.
fn edge_shift_straight<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize) -> isize {
    edge_shift_with(g, x, |xa, xb| {
        let (ia, ib) = (xa * g.ch, xb * g.ch);
        let (aa, ab) = (a[ia + 3].get() / g.max, b[ib + 3].get() / g.max);
        let alpha = (a[ia + 3].get() - b[ib + 3].get()).abs();
        alpha + (0..g.cost_ch).map(|c| (a[ia + c].get() * aa - b[ib + c].get() * ab).abs()).sum::<f32>()
    })
}

/// The edge shift of a straight-alpha planar colour plane, with the alpha matte on the same grid.
fn edge_shift_alpha<T: Sample>(a: &[T], b: &[T], g: Geo, ar: &[f32], br: &[f32], x: usize) -> isize {
    edge_shift_with(g, x, |xa, xb| {
        let (ia, ib) = (xa * g.ch, xb * g.ch);
        let (aa, ab) = (ar[xa] / g.max, br[xb] / g.max);
        let alpha = (ar[xa] - br[xb]).abs();
        alpha + (0..g.cost_ch).map(|c| (a[ia + c].get() * aa - b[ib + c].get() * ab).abs()).sum::<f32>()
    })
}

/// Whether a rebuilt plane is ordinary colour, an alpha matte, or premultiplied RGBA.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reconstruction {
    /// Ordinary colour plane.
    Plain,
    /// Alpha matte: a shifted pair with zero coverage falls back to the visible vertical pair.
    Matte,
    /// Packed RGBA with premultiplied colour, whose coverage is its alpha channel.
    Premultiplied,
}

/// The plane with its missing rows (those not of the field `keep`) rebuilt. `alpha`: Motion Adaptive's
/// weight of the rebuilt sample per pixel. `reconstruction` selects a plain colour plane, an alpha
/// matte, or premultiplied RGBA.
fn rebuild<T: Sample>(
    planes: &Planes<'_, T>,
    g: Geo,
    mode: Mode,
    keep: Field,
    alpha: Option<&[f32]>,
    shifts: Option<&[isize]>,
    reconstruction: Reconstruction,
) -> Vec<T> {
    let (matte, premultiplied) = match reconstruction {
        Reconstruction::Plain => (false, false),
        Reconstruction::Matte => (true, false),
        Reconstruction::Premultiplied => (false, true),
    };
    let rl = g.row_len();
    let mut out = vec![T::put(0.0, g.max); g.len()];
    if rl == 0 {
        return out;
    }
    let cur = planes.cur;
    out.par_chunks_mut(rl).enumerate().for_each(|(y, row)| {
        let src = &cur[y * rl..(y + 1) * rl];
        if mode == Mode::Blend {
            let (a, b) = neighbours_of(cur, g, y);
            let (a, b) = if y == 0 {
                (src, b)
            } else if y + 1 == g.h {
                (a, src)
            } else {
                (a, b)
            };
            for (i, o) in row.iter_mut().enumerate() {
                *o = T::put(0.25 * a[i].get() + 0.5 * src[i].get() + 0.25 * b[i].get(), g.max);
            }
            return;
        }
        if y % 2 == keep.parity() {
            for (o, s) in row.iter_mut().zip(src) {
                *o = T::put(s.get(), g.max);
            }
            return;
        }
        let (a, b) = neighbours_of(cur, g, y);
        match mode {
            Mode::Line => {
                for (i, o) in row.iter_mut().enumerate() {
                    *o = T::put((a[i].get() + b[i].get()) / 2.0, g.max);
                }
            }
            Mode::Edge | Mode::Adaptive | Mode::Blend => {
                for x in 0..g.w {
                    let w = if mode == Mode::Adaptive { alpha.and_then(|m| m.get(y * g.w + x)).copied().unwrap_or(1.0) } else { 1.0 };
                    let at = x * g.ch;
                    if w <= 0.0 {
                        for c in 0..g.ch {
                            row[at + c] = T::put(src[at + c].get(), g.max);
                        }
                        continue;
                    }
                    let d = shifts.and_then(|s| s.get(y * g.w + x)).copied().unwrap_or_else(|| edge_shift(a, b, g, x));
                    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize * g.ch;
                    let (xa, xb) = (col(x as isize + d), col(x as isize - d));
                    let clear_pair = premultiplied && a[xa + 3].get() <= 0.0 && b[xb + 3].get() <= 0.0 && (a[at + 3].get() > 0.0 || b[at + 3].get() > 0.0);
                    for c in 0..g.ch {
                        let shifted_pair_empty = (premultiplied && clear_pair)
                            || (matte && a[xa + c].get() <= 0.0 && b[xb + c].get() <= 0.0 && (a[at + c].get() > 0.0 || b[at + c].get() > 0.0));
                        let e = if shifted_pair_empty {
                            (a[at + c].get() + b[at + c].get()) / 2.0
                        } else if premultiplied && c < 3 {
                            edge_straight_value(a, b, g, x, c, d)
                        } else {
                            edge_value(a, b, g, x, c, d)
                        };
                        row[at + c] = T::put(if w >= 1.0 { e } else { (1.0 - w) * src[at + c].get() + w * e }, g.max);
                    }
                }
            }
        }
    });
    out
}

/// [`rebuild`] for straight-alpha RGBA: colour channels are mixed weighted by alpha, so a
/// transparent sample contributes no colour, while kept rows stay byte-for-byte as they were.
fn rebuild_straight<T: Sample>(planes: &Planes<'_, T>, g: Geo, mode: Mode, keep: Field, alpha: Option<&[f32]>) -> Vec<T> {
    let rl = g.row_len();
    let mut out = vec![T::put(0.0, g.max); g.len()];
    if rl == 0 {
        return out;
    }
    let cur = planes.cur;
    let load = |row: &[T], x: usize| -> [f32; 4] {
        let at = x * 4;
        [row[at].get(), row[at + 1].get(), row[at + 2].get(), row[at + 3].get()]
    };
    let mix = |samples: &[([f32; 4], f32)]| -> [f32; 4] {
        let weight: f32 = samples.iter().map(|(_, w)| *w).sum();
        let alpha_sum: f32 = samples.iter().map(|(p, w)| w * p[3]).sum();
        let alpha = if weight > 0.0 { alpha_sum / weight } else { 0.0 };
        let colour = |c: usize| {
            if alpha_sum > 0.0 { samples.iter().map(|(p, w)| w * p[c] * p[3]).sum::<f32>() / alpha_sum } else { 0.0 }
        };
        [colour(0), colour(1), colour(2), alpha]
    };
    out.par_chunks_mut(rl).enumerate().for_each(|(y, row)| {
        let src = &cur[y * rl..(y + 1) * rl];
        if mode == Mode::Blend {
            let (a, b) = neighbours_of(cur, g, y);
            let (a, b) = if y == 0 {
                (src, b)
            } else if y + 1 == g.h {
                (a, src)
            } else {
                (a, b)
            };
            for x in 0..g.w {
                let p = mix(&[(load(a, x), 0.25), (load(src, x), 0.5), (load(b, x), 0.25)]);
                for c in 0..4 {
                    row[x * 4 + c] = T::put(p[c], g.max);
                }
            }
            return;
        }
        if y % 2 == keep.parity() {
            for (o, s) in row.iter_mut().zip(src) {
                *o = T::put(s.get(), g.max);
            }
            return;
        }
        let (a, b) = neighbours_of(cur, g, y);
        match mode {
            Mode::Line => {
                for x in 0..g.w {
                    let p = mix(&[(load(a, x), 0.5), (load(b, x), 0.5)]);
                    for c in 0..4 {
                        row[x * 4 + c] = T::put(p[c], g.max);
                    }
                }
            }
            Mode::Edge | Mode::Adaptive | Mode::Blend => {
                let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize;
                for x in 0..g.w {
                    let w = if mode == Mode::Adaptive { alpha.and_then(|m| m.get(y * g.w + x)).copied().unwrap_or(1.0) } else { 1.0 };
                    if w <= 0.0 {
                        for c in 0..4 {
                            row[x * 4 + c] = T::put(src[x * 4 + c].get(), g.max);
                        }
                        continue;
                    }
                    let d = edge_shift_straight(a, b, g, x);
                    let (xa, xb) = (col(x as isize + d), col(x as isize - d));
                    let mut e = mix(&[(load(a, xa), 0.5), (load(b, xb), 0.5)]);
                    let (mid_a, mid_b) = (load(a, x), load(b, x));
                    let visible = (mid_a[3] > 0.0, mid_b[3] > 0.0);
                    if e[3] <= 0.0 && (visible.0 || visible.1) {
                        e = mix(&[(mid_a, 0.5), (mid_b, 0.5)]);
                    }
                    for c in 0..4 {
                        let (lo, hi) = if c < 3 && !(visible.0 && visible.1) {
                            match visible {
                                (true, false) => (mid_a[c], mid_a[c]),
                                (false, true) => (mid_b[c], mid_b[c]),
                                _ => continue,
                            }
                        } else {
                            (mid_a[c].min(mid_b[c]), mid_a[c].max(mid_b[c]))
                        };
                        e[c] = e[c].clamp(lo, hi);
                    }
                    let p = if w >= 1.0 { e } else { mix(&[(load(src, x), 1.0 - w), (e, w)]) };
                    for c in 0..4 {
                        row[x * 4 + c] = T::put(p[c], g.max);
                    }
                }
            }
        }
    });
    out
}

/// Motion at every sample of the missing rows, as a share of the format's full scale (0 on kept
/// rows): the larger of two measures. The temporal one, with the frames before and after, is the
/// change of the missing row across them, its distance from their mean, and the change of the kept
/// rows above and below against those frames. The spatial one is the comb of the current frame
/// ([`comb_at`]), which a picture that moved before and stopped (the frames before and after as
/// combed as this one) still shows.
fn motion_map<T: Sample>(planes: &Planes<'_, T>, g: Geo, keep: Field) -> Vec<f32> {
    let mut m = vec![0.0f32; g.w * g.h];
    if g.w == 0 || g.h == 0 {
        return m;
    }
    let rl = g.row_len();
    let scale = if g.max > 0.0 { 1.0 / g.max } else { 1.0 };
    let (cur, pn) = (planes.cur, planes.prev.zip(planes.next));
    // One readable neighbour still says whether the sample changed; only at both ends of a media
    // file (or with neither neighbour readable) does the spatial comb stand alone.
    let lone = planes.prev.or(planes.next).filter(|_| pn.is_none());
    m.par_chunks_mut(g.w).enumerate().for_each(|(y, row)| {
        if y % 2 == keep.parity() {
            return;
        }
        let (a, b) = neighbours_of(cur, g, y);
        let src = &cur[y * rl..(y + 1) * rl];
        // the rows of the missing row's own field above and below it, the row itself where there is none
        let same_field = |r: Option<usize>| &cur[r.unwrap_or(y) * rl..(r.unwrap_or(y) + 1) * rl];
        let (above, below) = (same_field(y.checked_sub(2)), same_field((y + 2 < g.h).then_some(y + 2)));
        // the other frames' rows, found once for the row
        let around = pn.map(|(p, n)| (&p[y * rl..(y + 1) * rl], &n[y * rl..(y + 1) * rl], neighbours_of(p, g, y), neighbours_of(n, g, y)));
        let one = lone.map(|f| (&f[y * rl..(y + 1) * rl], neighbours_of(f, g, y)));
        for (x, o) in row.iter_mut().enumerate() {
            let mut best = 0.0f32;
            for c in 0..g.cost_ch {
                let i = x * g.ch + c;
                let (up, down, here) = (a[i].get(), b[i].get(), src[i].get());
                let mut m = comb_at(here, up, down, above[i].get(), below[i].get());
                // same-field evidence across frames: the missing row in the frames before and after, and the
                // kept rows above and below against theirs in those frames. A line that is the same in all
                // three pictures is still, however it looks against its neighbours in the picture.
                if let Some((p, n, (pa, pb), (na, nb))) = around {
                    let (pv, nv) = (p[i].get(), n[i].get());
                    let kept_p = (pa[i].get() - up).abs().max((pb[i].get() - down).abs());
                    let kept_n = (na[i].get() - up).abs().max((nb[i].get() - down).abs());
                    m = m.max((pv - nv).abs().max((here - (pv + nv) / 2.0).abs()).max(kept_p).max(kept_n));
                } else if let Some((r, (ra, rb))) = one {
                    // The only reference: how far this sample is from it, and the kept rows from its own.
                    m = m.max((r[i].get() - here).abs()).max((ra[i].get() - up).abs()).max((rb[i].get() - down).abs());
                }
                best = best.max(m);
            }
            *o = best * scale;
        }
    });
    m
}

/// The comb of a missing row's sample `here` between the kept rows `up` and `down`: the field's own
/// rows `above` and `below` it (two rows away) lie on the same side of those, as the teeth of a comb
/// do. How far it is, the least of the four distances; 0 when any of them is on the other side or
/// level, as for a single line (its field neighbours do not stand out) or an edge.
fn comb_at(here: f32, up: f32, down: f32, above: f32, below: f32) -> f32 {
    let d = [here - up, here - down, above - up, below - down];
    if d.iter().all(|v| *v > 0.0) || d.iter().all(|v| *v < 0.0) { d.iter().map(|v| v.abs()).fold(f32::MAX, f32::min) } else { 0.0 }
}

/// How much of a sample is rebuilt for a motion `m` and a threshold `s` (both shares of full scale):
/// none up to `s`, all from `2 s` on; a zero threshold rebuilds everything.
fn weight(m: f32, s: f32) -> f32 {
    if s <= 0.0 { 1.0 } else { ((m - s) / s).clamp(0.0, 1.0) }
}

/// The motion of a plane that is the luma plane shrunk by the shifts `(sx, sy)`: each sample takes
/// the mean motion of the luma samples it covers (on the rows of its own field when the rows are
/// halved).
fn resampled_motion(motion: &[f32], luma: (usize, usize), plane: (usize, usize), shifts: (u32, u32)) -> Vec<f32> {
    let (w, h) = luma;
    let (pw, ph) = plane;
    let mut out = vec![0.0f32; pw * ph];
    if pw == 0 || ph == 0 || w == 0 || h == 0 {
        return out;
    }
    out.par_chunks_mut(pw).enumerate().for_each(|(py, row)| {
        // luma rows covered: the same row, or the two rows of the field of row `py` that it spans
        let rows: [Option<usize>; 2] = if shifts.1 == 0 {
            [Some(py), None]
        } else {
            let first = (2 * py).checked_sub(py % 2);
            [first, first.map(|r| r + 2)]
        };
        for (px, o) in row.iter_mut().enumerate() {
            let (x0, x1) = (px << shifts.0, ((px + 1) << shifts.0).min(w));
            let (mut sum, mut n) = (0.0f32, 0u32);
            for r in rows.iter().flatten().filter(|r| **r < h) {
                for x in x0..x1 {
                    sum += motion[r * w + x];
                    n += 1;
                }
            }
            *o = if n == 0 { 0.0 } else { sum / n as f32 };
        }
    });
    out
}

/// The weight of each sample for its motion and the threshold (percent).
fn weights(motion: &[f32], threshold: f32) -> Vec<f32> {
    let s = threshold / 100.0;
    motion.iter().map(|&m| weight(m, s)).collect()
}

/// Deinterlace `cur` as `settings` say. `prev` and `next` are the frames before and after it in the
/// same media (Motion Adaptive reads them; a missing or differently shaped one is ignored). A frame
/// of one row or none is returned as it is.
pub fn deinterlace(cur: &VideoFrame, prev: Option<&VideoFrame>, next: Option<&VideoFrame>, settings: Settings) -> VideoFrame {
    let (w, h) = (cur.width as usize, cur.height as usize);
    if h <= 1 || w == 0 {
        return cur.clone();
    }
    let (prev, next) = (prev.filter(|o| o.width == cur.width && o.height == cur.height), next.filter(|o| o.width == cur.width && o.height == cur.height));
    let data = match &cur.data {
        PixelData::Yuv8 { planes, chroma, alpha } => {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Yuv8 { planes, chroma: c, .. }) if c == chroma => Some(planes.clone()),
                _ => None,
            };
            let pick_alpha = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Yuv8 { chroma: c, alpha, .. }) if c == chroma => alpha.clone(),
                _ => None,
            };
            yuv(
                YuvIn {
                    planes: planes.clone(),
                    alpha: alpha.clone(),
                    prev: pick(prev),
                    next: pick(next),
                    prev_alpha: pick_alpha(prev),
                    next_alpha: pick_alpha(next),
                },
                (w, h),
                chroma.shifts(),
                255.0,
                settings,
            )
            .map(|(planes, alpha)| PixelData::Yuv8 { planes, chroma: *chroma, alpha })
        }
        PixelData::Yuv16 { planes, chroma, bits, alpha } => {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Yuv16 { planes, chroma: c, bits: b, .. }) if c == chroma && b == bits => Some(planes.clone()),
                _ => None,
            };
            let pick_alpha = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Yuv16 { chroma: c, bits: b, alpha, .. }) if c == chroma && b == bits => alpha.clone(),
                _ => None,
            };
            let max = ((1u64 << (*bits).clamp(1, 16)) - 1) as f32;
            yuv(
                YuvIn {
                    planes: planes.clone(),
                    alpha: alpha.clone(),
                    prev: pick(prev),
                    next: pick(next),
                    prev_alpha: pick_alpha(prev),
                    next_alpha: pick_alpha(next),
                },
                (w, h),
                chroma.shifts(),
                max,
                settings,
            )
            .map(|(planes, alpha)| PixelData::Yuv16 { planes, chroma: *chroma, bits: *bits, alpha })
        }
        // A picture resident on the device (the GPU planner asks for none while a stage runs): its
        // planes downloaded, 8-bit 4:2:0; one that can't be downloaded is left as decoded
        PixelData::Nv12(surface) => surface.download().ok().and_then(|planes| {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Yuv8 { planes, chroma: Chroma::C420, .. }) => Some(planes.clone()),
                Some(PixelData::Nv12(s)) => s.download().ok(),
                _ => None,
            };
            yuv(
                YuvIn { planes, alpha: None, prev: pick(prev), next: pick(next), prev_alpha: None, next_alpha: None },
                (w, h),
                Chroma::C420.shifts(),
                255.0,
                settings,
            )
            .map(|(planes, alpha)| PixelData::Yuv8 { planes, chroma: Chroma::C420, alpha })
        }),
        PixelData::Rgba8(d) => {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::Rgba8(d)) => Some(Arc::clone(d)),
                _ => None,
            };
            packed(d, pick(prev), pick(next), (w, h), 255.0, settings, true).map(|v| PixelData::Rgba8(Arc::new(v)))
        }
        PixelData::RgbaF32(d) => {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::RgbaF32(d)) => Some(Arc::clone(d)),
                _ => None,
            };
            packed(d, pick(prev), pick(next), (w, h), 1.0, settings, false).map(|v| PixelData::RgbaF32(Arc::new(v)))
        }
    };
    match data {
        Some(data) => VideoFrame { width: cur.width, height: cur.height, data, color: cur.color, par: cur.par, pts: cur.pts },
        // planes shorter than the picture say (a damaged frame): leave it alone
        None => cur.clone(),
    }
}

/// The method's plane mode. At threshold zero Motion Adaptive weighs every sample as moving,
/// which is Edge Interpolation, so it takes that path without motion maps or neighbours.
fn mode_of(s: Settings) -> Mode {
    match s.method {
        Method::LineDoubling => Mode::Line,
        Method::FieldBlend => Mode::Blend,
        Method::EdgeInterpolation => Mode::Edge,
        Method::MotionAdaptive if s.threshold <= 0.0 => Mode::Edge,
        Method::MotionAdaptive => Mode::Adaptive,
    }
}

/// The plane of a neighbouring frame, when it is big enough for `g`.
fn sized<T>(o: &Option<Arc<Vec<T>>>, g: Geo) -> Option<&[T]> {
    o.as_ref().filter(|d| d.len() >= g.len()).map(|d| d.as_slice())
}

/// Plane `i` of a neighbouring frame's planes, when it is big enough for `g`.
fn sized_plane<T>(o: &Option<[Arc<Vec<T>>; 3]>, i: usize, g: Geo) -> Option<&[T]> {
    o.as_ref().map(|p| &p[i]).filter(|d| d.len() >= g.len()).map(|d| d.as_slice())
}

/// A packed RGBA picture; the colour channels decide the edge direction and the motion, alpha follows.
fn packed<T: Sample>(
    cur: &Arc<Vec<T>>,
    prev: Option<Arc<Vec<T>>>,
    next: Option<Arc<Vec<T>>>,
    (w, h): (usize, usize),
    max: f32,
    s: Settings,
    straight: bool,
) -> Option<Vec<T>> {
    let g = Geo { w, h, ch: 4, cost_ch: 3, reach: 2, max };
    if cur.len() < g.len() {
        return None;
    }
    let planes = Planes { cur: cur.as_slice(), prev: sized(&prev, g), next: sized(&next, g) };
    let mode = mode_of(s);
    // the motion counts alpha too: a matte that moves over a still colour is rebuilt, while the edge
    // direction still follows the colour alone
    let measured = Geo { cost_ch: 4, ..g };
    let alpha = (mode == Mode::Adaptive).then(|| weights(&motion_map(&planes, measured, s.keep), s.threshold));
    Some(if straight {
        rebuild_straight(&planes, g, mode, s.keep, alpha.as_deref())
    } else {
        rebuild(&planes, g, mode, s.keep, alpha.as_deref(), None, Reconstruction::Premultiplied)
    })
}

/// Mix colour samples of a straight-alpha planar YUV plane: transparent samples contribute no
/// colour, while their stored colour still stays out of opaque neighbours. `neutral` is the colour
/// returned when every contributing sample is transparent.
fn mix_yuv(samples: &[(f32, f32, f32)], neutral: f32) -> f32 {
    let alpha_sum: f32 = samples.iter().map(|(_, alpha, weight)| *weight * *alpha).sum();
    if alpha_sum > 0.0 { samples.iter().map(|(value, alpha, weight)| *weight * *value * *alpha).sum::<f32>() / alpha_sum } else { neutral }
}

/// Resample an alpha plane to the chroma grid by averaging the full-resolution samples each
/// chroma sample covers.
fn resampled_alpha(alpha: &[f32], luma: (usize, usize), plane: (usize, usize), shifts: (u32, u32)) -> Vec<f32> {
    let (w, h) = luma;
    let (pw, ph) = plane;
    let mut out = vec![0.0f32; pw * ph];
    if pw == 0 || ph == 0 || w == 0 || h == 0 {
        return out;
    }
    out.par_chunks_mut(pw).enumerate().for_each(|(py, row)| {
        let rows: [Option<usize>; 2] = if shifts.1 == 0 {
            [Some(py), None]
        } else {
            let first = (2 * py).checked_sub(py % 2);
            [first, first.map(|r| r + 2)]
        };
        for (px, o) in row.iter_mut().enumerate() {
            let x0 = px << shifts.0;
            let x1 = ((px + 1) << shifts.0).min(w);
            let (mut sum, mut n) = (0.0f32, 0u32);
            for &y in rows.iter().flatten().filter(|r| **r < h) {
                for x in x0..x1 {
                    sum += alpha[y * w + x];
                    n += 1;
                }
            }
            *o = if n == 0 { 0.0 } else { sum / n as f32 };
        }
    });
    out
}

/// The alpha-aware inputs of [`rebuild_alpha_aware`].
struct AlphaAware<'a> {
    weights: Option<&'a [f32]>,
    alpha: &'a [f32],
    neutral: f32,
    shifts: Option<&'a [isize]>,
}

/// [`rebuild`] for a straight-alpha planar YUV colour plane: interpolation weights colour by the
/// alpha matte on the matching grid, and kept rows stay byte-for-byte as they were.
fn rebuild_alpha_aware<T: Sample>(planes: &Planes<'_, T>, g: Geo, mode: Mode, keep: Field, aware: AlphaAware<'_>) -> Vec<T> {
    let AlphaAware { weights, alpha, neutral, shifts } = aware;
    let rl = g.row_len();
    let mut out = vec![T::put(0.0, g.max); g.len()];
    if rl == 0 {
        return out;
    }
    let cur = planes.cur;
    out.par_chunks_mut(rl).enumerate().for_each(|(y, row)| {
        let src = &cur[y * rl..(y + 1) * rl];
        let yr = &alpha[y * g.w..(y + 1) * g.w];
        let (ya, yb) = neighbour_rows(y, g.h);
        let mut ar = &alpha[ya * g.w..(ya + 1) * g.w];
        let mut br = &alpha[yb * g.w..(yb + 1) * g.w];
        if mode == Mode::Blend {
            let (mut a, mut b) = neighbours_of(cur, g, y);
            if y == 0 {
                a = src;
                ar = yr;
            } else if y + 1 == g.h {
                b = src;
                br = yr;
            }
            for x in 0..g.w {
                let v = mix_yuv(&[(a[x].get(), ar[x], 0.25), (src[x].get(), yr[x], 0.5), (b[x].get(), br[x], 0.25)], neutral);
                row[x] = T::put(v, g.max);
            }
            return;
        }
        if y % 2 == keep.parity() {
            for (o, s) in row.iter_mut().zip(src) {
                *o = T::put(s.get(), g.max);
            }
            return;
        }
        let (a, b) = neighbours_of(cur, g, y);
        match mode {
            Mode::Line => {
                for x in 0..g.w {
                    let v = mix_yuv(&[(a[x].get(), ar[x], 0.5), (b[x].get(), br[x], 0.5)], neutral);
                    row[x] = T::put(v, g.max);
                }
            }
            Mode::Edge | Mode::Adaptive | Mode::Blend => {
                let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize;
                for x in 0..g.w {
                    let w = if mode == Mode::Adaptive { weights.and_then(|m| m.get(y * g.w + x)).copied().unwrap_or(1.0) } else { 1.0 };
                    let src_value = src[x].get();
                    if w <= 0.0 {
                        row[x] = T::put(src_value, g.max);
                        continue;
                    }
                    let d = shifts.and_then(|s| s.get(y * g.w + x)).copied().unwrap_or_else(|| edge_shift_alpha(a, b, g, ar, br, x));
                    let (xa, xb) = (col(x as isize + d), col(x as isize - d));
                    let mut edge_alpha = 0.5 * ar[xa] + 0.5 * br[xb];
                    let mut raw = mix_yuv(&[(a[xa].get(), ar[xa], 0.5), (b[xb].get(), br[xb], 0.5)], neutral);
                    if edge_alpha <= 0.0 && (ar[x] > 0.0 || br[x] > 0.0) {
                        edge_alpha = 0.5 * ar[x] + 0.5 * br[x];
                        raw = mix_yuv(&[(a[x].get(), ar[x], 0.5), (b[x].get(), br[x], 0.5)], neutral);
                    }
                    edge_alpha = edge_alpha.clamp(ar[x].min(br[x]), ar[x].max(br[x]));
                    let e = if ar[x] > 0.0 && br[x] > 0.0 {
                        raw.clamp(a[x].get().min(b[x].get()), a[x].get().max(b[x].get()))
                    } else if ar[x] > 0.0 {
                        raw.clamp(a[x].get(), a[x].get())
                    } else if br[x] > 0.0 {
                        raw.clamp(b[x].get(), b[x].get())
                    } else {
                        raw
                    };
                    if w >= 1.0 {
                        row[x] = T::put(e, g.max);
                    } else {
                        row[x] = T::put(mix_yuv(&[(src_value, yr[x], 1.0 - w), (e, edge_alpha, w)], neutral), g.max);
                    }
                }
            }
        }
    });
    out
}

/// The planes and the optional alpha plane of a deinterlaced Y'CbCr frame.
type YuvOut<T> = ([Arc<Vec<T>>; 3], Option<Arc<Vec<T>>>);

/// The planes of a Y'CbCr frame and its neighbours'.
struct YuvIn<T> {
    planes: [Arc<Vec<T>>; 3],
    alpha: Option<Arc<Vec<T>>>,
    prev: Option<[Arc<Vec<T>>; 3]>,
    next: Option<[Arc<Vec<T>>; 3]>,
    prev_alpha: Option<Arc<Vec<T>>>,
    next_alpha: Option<Arc<Vec<T>>>,
}

/// A planar Y'CbCr picture: luma and alpha at full size, chroma at its own. The motion is measured
/// on luma and shared with the chroma planes at their positions, which add their own; alpha takes
/// the larger of luma's and its own.
fn yuv<T: Sample>(input: YuvIn<T>, (w, h): (usize, usize), shifts: (u32, u32), max: f32, s: Settings) -> Option<YuvOut<T>> {
    let (cw, ch) = (w.div_ceil(1 << shifts.0), h.div_ceil(1 << shifts.1));
    let luma = Geo { w, h, ch: 1, cost_ch: 1, reach: 2, max };
    let chroma = Geo { w: cw, h: ch, ch: 1, cost_ch: 1, reach: if shifts.0 > 0 { 1 } else { 2 }, max };
    let geos = [luma, chroma, chroma];
    if input.planes.iter().zip(geos).any(|(p, g)| p.len() < g.len()) || input.alpha.as_ref().is_some_and(|a| a.len() < luma.len()) {
        return None;
    }
    let plane = |i: usize| Planes { cur: input.planes[i].as_slice(), prev: sized_plane(&input.prev, i, geos[i]), next: sized_plane(&input.next, i, geos[i]) };
    let mode = mode_of(s);
    let opaque = input.alpha.as_ref().is_some_and(|a| a.iter().all(|v| v.get() >= max));
    let use_alpha = input.alpha.is_some() && !opaque;
    let alpha_full: Option<Vec<f32>> = input.alpha.as_ref().filter(|_| use_alpha).map(|a| a.iter().map(|v| v.get()).collect());
    let luma_alpha = alpha_full.as_deref();
    // One edge footprint per missing luma sample, shared by colour and alpha on that grid.
    let luma_shifts: Option<Vec<isize>> = (input.alpha.is_some() && matches!(mode, Mode::Edge | Mode::Adaptive)).then(|| {
        let p = plane(0);
        let mut out = vec![0isize; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            if y % 2 == s.keep.parity() {
                return;
            }
            let (a, b) = neighbours_of(p.cur, luma, y);
            let (ya, yb) = neighbour_rows(y, luma.h);
            let (ar, br) = match luma_alpha {
                Some(alpha) => (&alpha[ya * w..(ya + 1) * w], &alpha[yb * w..(yb + 1) * w]),
                None => (&[][..], &[][..]),
            };
            for (x, o) in row.iter_mut().enumerate() {
                *o = if luma_alpha.is_some() { edge_shift_alpha(a, b, luma, ar, br, x) } else { edge_shift(a, b, luma, x) };
            }
        });
        out
    });
    let neighbor_matte = input.prev_alpha.is_some() || input.next_alpha.is_some();
    let alpha_motion = if mode == Mode::Adaptive && (input.alpha.is_some() || neighbor_matte) {
        let implicit = (input.alpha.is_none() || (input.prev.is_some() && input.prev_alpha.is_none()) || (input.next.is_some() && input.next_alpha.is_none()))
            .then(|| Arc::new(vec![T::put(max, max); luma.len()]));
        let current = input.alpha.as_ref().map(|a| a.as_slice()).or_else(|| if neighbor_matte { implicit.as_ref().map(|v| v.as_slice()) } else { None });
        current.map(|cur| {
            let prev_alpha =
                if input.prev.is_some() && input.prev_alpha.is_none() { implicit.as_ref().map(|v| v.as_slice()) } else { sized(&input.prev_alpha, luma) };
            let next_alpha =
                if input.next.is_some() && input.next_alpha.is_none() { implicit.as_ref().map(|v| v.as_slice()) } else { sized(&input.next_alpha, luma) };
            let p = Planes { cur, prev: prev_alpha, next: next_alpha };
            motion_map(&p, luma, s.keep)
        })
    } else {
        None
    };
    let (luma_weights, chroma_weights, alpha_weights) = if mode == Mode::Adaptive {
        let mut motion = motion_map(&plane(0), luma, s.keep);
        // A moving matte moves the colour too, as the packed straight-alpha path measures it.
        if let Some(own) = &alpha_motion {
            for (m, own) in motion.iter_mut().zip(own) {
                *m = m.max(*own);
            }
        }
        // A chroma sample moves where the luma around it moves, or where the chroma planes themselves
        // do: a coloured edge can move with no luminance step (the larger of Cb and Cr counts).
        let mut shared = resampled_motion(&motion, (w, h), (cw, ch), shifts);
        for i in [1, 2] {
            for (m, own) in shared.iter_mut().zip(motion_map(&plane(i), chroma, s.keep)) {
                *m = m.max(own);
            }
        }
        let luma_weights = weights(&motion, s.threshold);
        let alpha_weights = input.alpha.as_ref().map(|_| luma_weights.clone());
        (Some(luma_weights), Some(weights(&shared, s.threshold)), alpha_weights)
    } else {
        (None, None, None)
    };
    let chroma_alpha: Option<Vec<f32>> = alpha_full.as_ref().filter(|_| shifts != (0, 0)).map(|a| resampled_alpha(a, (w, h), (cw, ch), shifts));
    let alpha_luma = if use_alpha { alpha_full.as_deref() } else { None };
    let alpha_chroma = if !use_alpha {
        None
    } else if shifts == (0, 0) {
        alpha_full.as_deref()
    } else {
        chroma_alpha.as_deref()
    };
    let rebuild_plane = |i: usize, geo: Geo, wgt: Option<&[f32]>, alpha: Option<&[f32]>, neutral: f32, shifts: Option<&[isize]>| -> Arc<Vec<T>> {
        let p = plane(i);
        Arc::new(match alpha {
            Some(alpha) => rebuild_alpha_aware(&p, geo, mode, s.keep, AlphaAware { weights: wgt, alpha, neutral, shifts }),
            None => rebuild(&p, geo, mode, s.keep, wgt, shifts, Reconstruction::Plain),
        })
    };
    let chroma_plane = |i: usize| {
        if s.chroma_interlaced || shifts.1 == 0 {
            rebuild_plane(i, chroma, chroma_weights.as_deref(), alpha_chroma, max / 2.0, None)
        } else {
            Arc::new(input.planes[i].as_ref().clone())
        }
    };
    let out = [rebuild_plane(0, luma, luma_weights.as_deref(), alpha_luma, 0.0, luma_shifts.as_deref()), chroma_plane(1), chroma_plane(2)];
    let alpha = input.alpha.as_ref().map(|a| {
        let p = Planes { cur: a.as_slice(), prev: None, next: None };
        Arc::new(rebuild(&p, luma, mode, s.keep, alpha_weights.as_deref(), luma_shifts.as_deref(), Reconstruction::Matte))
    });
    Some((out, alpha))
}

#[cfg(test)]
mod tests;
