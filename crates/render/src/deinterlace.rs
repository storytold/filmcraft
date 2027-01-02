//! Deinterlacing of decoded frames: the source stage behind Clip ▸ Field Options ▸ Always
//! Deinterlace.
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
use filmcraft_media::{FieldOrder, FrameRequest, MediaInfo, Result as MediaResult, SharedSource};
use filmcraft_project::{FieldProcessing, ItemKind, Project, TrackItem};
use filmcraft_time::Tick;
use rayon::prelude::*;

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
    /// The stable identifier reported by automation status.
    pub fn id(self) -> &'static str {
        match self {
            Method::LineDoubling => "lineDoubling",
            Method::FieldBlend => "fieldBlend",
            Method::EdgeInterpolation => "edgeInterpolation",
            Method::MotionAdaptive => "motionAdaptive",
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
}

/// Where a clip's deinterlacing comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Clip ▸ Field Options ▸ Always Deinterlace.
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
}

impl Params {
    /// The settings of Field Options ▸ Always Deinterlace: Motion Adaptive at its default threshold
    /// and automatic field-order detection (the field order recorded by the project, else the one
    /// the media reports; Upper First when it is progressive or says nothing), frame rate.
    /// The Program monitor runs the stage on the original when readable and falls back to the
    /// current proxy undeinterlaced when the original is missing or unreadable; exports always
    /// read the original at full resolution, so Always Deinterlace is applied to exported frames.
    pub const FIELD_OPTIONS: Params = Params { origin: Origin::FieldOptions, order: None, method: Method::MotionAdaptive, threshold: 10.0 };
}

/// The deinterlacing a clip asks for: Always Deinterlace in Field Options. `None`: the clip is shown
/// as decoded.
pub fn params_of(item: &TrackItem) -> Option<Params> {
    item.field_options.filter(|f| f.processing == FieldProcessing::AlwaysDeinterlace).map(|_| Params::FIELD_OPTIONS)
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
}

impl Stage {
    pub fn method(&self) -> Method {
        self.method
    }
    /// The settings for a source that reports `opened`.
    pub fn settings(&self, opened: Option<&MediaInfo>) -> Settings {
        let (keep, _) = dominant_field(self.order, media_order(self.recorded, opened), self.reverse_dominance);
        Settings { method: self.method, keep, threshold: self.threshold }
    }
}

/// The stage of `item`, if its deinterlacing applies to a media frame.
pub fn stage_for(project: &Project, item: &TrackItem) -> Option<Stage> {
    let p = params_of(item)?;
    if !shows_media(project, item) {
        return None;
    }
    Some(Stage {
        method: p.method,
        threshold: p.threshold,
        order: p.order,
        reverse_dominance: item.field_options.is_some_and(|f| f.reverse_field_dominance),
        recorded: recorded_order(project, item),
    })
}

/// Whether `item` shows a media frame (a clip or a subclip whose media has video), the only kind a
/// source stage reaches: a video clip relinked to audio-only media has no frame to deinterlace.
pub fn shows_media(project: &Project, item: &TrackItem) -> bool {
    project.item(item.item).is_some_and(|p| matches!(p.kind, ItemKind::Media(_) | ItemKind::Subclip { .. }))
        && project.resolve_media(item.item).is_some_and(|(_, m, _)| m.info.video.is_some())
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
        let (prev, next) = if settings.method == Method::MotionAdaptive { neighbours(src, time, turns) } else { (None, None) };
        MediaResult::Ok((cur, turns, prev, next))
    })?;
    if filmcraft_media::cancel::cancelled() {
        return Err(filmcraft_media::MediaError::Cancelled);
    }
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
fn neighbours(src: &SharedSource, time: Tick, turns: u8) -> (Option<Arc<VideoFrame>>, Option<Arc<VideoFrame>>) {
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
        (frame >= 0 && at < info.duration).then(|| read().ok()).flatten().and_then(|(frame, neighbor_turns)| (neighbor_turns % 4 == turns % 4).then_some(frame))
    };
    // During catch-up a skipped previous picture is not cached; reading one that would restart
    // the decoder's GOP walk for a motion reference is omitted while the current and next
    // pictures still decode forward. Direct reads and cached pictures are still used.
    let catch_up = filmcraft_media::cancel::playback() && filmcraft_media::cancel::catch_up().is_some();
    let prev = if catch_up {
        let at = rate.tick_of(f - 1);
        if f > 0 && at < info.duration && src.frame_read_without_restart(FrameRequest { time: at, scale: 1.0 }) { get(f - 1) } else { None }
    } else {
        get(f - 1)
    };
    (prev, get(f + 1))
}

// ---------------------------------------------------------------------------------------------
// status and notes (Rule 15: what the stage does and doesn't do, said in the GUI and in results)

/// Something worth telling the user about a clip's deinterlacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Note {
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
    /// Field Options ▸ Flicker Removal is stored but nothing applies it yet.
    FlickerRemovalNotApplied,
    /// The original is missing, so the monitors show the clip's proxy as it is.
    ProxyShownOriginalMissing,
    /// The original is missing and there is no proxy to show, so the monitors show the offline slate.
    OfflineSlateOriginalMissing,
}

impl Note {
    /// The note in English (the key the interface translates).
    pub fn text(self) -> String {
        match self {
            Note::VideoClipsOnly => "Deinterlace works on video clips only.".into(),
            Note::OrderFromMedia(f) => format!("Field order: {} (from the media).", f.label()),
            Note::OrderFromMediaReversed { media, used } => {
                format!("Field order: {} (Reverse Field Dominance; the media says {}).", used.label(), media.label())
            }
            Note::OrderAssumed(f) => format!("Field order: {} (assumed: the media does not say).", f.label()),
            Note::OrderProgressive(f) => format!("Field order: {} (the media says it is progressive).", f.label()),
            Note::FlickerRemovalNotApplied => "Flicker Removal is not applied yet.".into(),
            Note::ProxyShownOriginalMissing => {
                "Not deinterlaced in the monitors: the original media is missing or unreadable, so its proxy is shown as it is. Export needs the original."
                    .into()
            }
            Note::OfflineSlateOriginalMissing => {
                "Not deinterlaced in the monitors: the original media is missing, so the offline slate is shown as it is. Export needs the original.".into()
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

    /// Says that the monitors show the offline slate because the original is missing and no proxy
    /// stands in: the stage does not run there. Export still reads the original.
    pub fn skipped_for_offline_slate(&mut self) {
        self.active = false;
        self.notes.push(Note::OfflineSlateOriginalMissing);
    }
}

/// The status of `item`'s deinterlacing.
///
/// `opened` is the info of the opened original, for a project that records no field order (see
/// [`needs_opened_info`]); `None` where the file wasn't opened.
pub fn status(project: &Project, item: &TrackItem, opened: Option<&MediaInfo>) -> Status {
    let mut notes = Vec::new();
    if item.field_options.is_some_and(|f| f.processing == FieldProcessing::FlickerRemoval) {
        notes.push(Note::FlickerRemovalNotApplied);
    }
    let Some(p) = params_of(item) else {
        return Status { active: false, origin: None, field_order: Field::Upper, assumed: false, bypassed: false, notes };
    };
    if !shows_media(project, item) {
        notes.push(Note::VideoClipsOnly);
        return Status { active: false, origin: Some(p.origin), field_order: Field::Upper, assumed: false, bypassed: false, notes };
    }
    let media = media_order(recorded_order(project, item), opened);
    let (field_order, assumed) = dominant_field(p.order, media, item.field_options.is_some_and(|f| f.reverse_field_dominance));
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
    Status { active: true, origin: Some(p.origin), field_order, assumed, bypassed: false, notes }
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

/// Whether a packed straight-alpha RGBA picture has any pixel that is not fully opaque.
fn rgba_has_transparency<T: Sample>(data: &[T], max: f32) -> bool {
    data.as_chunks::<4>().0.iter().any(|p| p[3].get() < max)
}

/// Premultiply a packed straight-alpha RGBA picture's colour channels by its alpha, keeping the
/// result in floating point so rounding waits until after unpremultiplication.
fn premultiply_rgba<T: Sample>(data: &[T], max: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; data.len()];
    for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) {
        let a = (src[3].get() / max).clamp(0.0, 1.0);
        for c in 0..3 {
            dst[c] = src[c].get() * a;
        }
        dst[3] = src[3].get();
    }
    out
}

/// Divide a premultiplied packed RGBA picture's colour channels by its alpha and round to `T`.
fn unpremultiply_rgba<T: Sample>(data: &[f32], max: f32) -> Vec<T> {
    let mut out = vec![T::put(0.0, max); data.len()];
    for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) {
        let a = (src[3] / max).clamp(0.0, 1.0);
        for c in 0..3 {
            dst[c] = T::put(if a > 0.0 { src[c] / a } else { 0.0 }, max);
        }
        dst[3] = T::put(src[3], max);
    }
    out
}

/// Average alpha over the luma samples covered by one chroma sample (the luma sample itself for
/// full-resolution planes).
fn block_alpha<T: Sample>(alpha: &[T], w: usize, h: usize, subs: (u32, u32), cell: (usize, usize), max: f32) -> f32 {
    let (sx, sy) = subs;
    let (cx, cy) = cell;
    if sx == 0 && sy == 0 {
        return (alpha[cy * w + cx].get() / max).clamp(0.0, 1.0);
    }
    let (sw, sh) = (1usize << sx, 1usize << sy);
    let mut sum = 0.0f32;
    let mut n = 0.0f32;
    for dy in 0..sh {
        let y = (cy * sh + dy).min(h - 1);
        for dx in 0..sw {
            let x = (cx * sw + dx).min(w - 1);
            sum += alpha[y * w + x].get();
            n += 1.0;
        }
    }
    (sum / (n * max)).clamp(0.0, 1.0)
}

/// Premultiply one planar colour plane by the full-resolution alpha plane, keeping the result in
/// floating point so rounding waits until after unpremultiplication.
fn premultiply_plane<T: Sample>(plane: &[T], alpha: &[T], w: usize, h: usize, sx: u32, sy: u32, max: f32) -> Vec<f32> {
    let cw = w.div_ceil(1 << sx);
    let ch = h.div_ceil(1 << sy);
    let mut out = vec![0.0f32; cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            let idx = cy * cw + cx;
            let Some(&v) = plane.get(idx) else { continue };
            let a = block_alpha(alpha, w, h, (sx, sy), (cx, cy), max);
            out[idx] = v.get() * a;
        }
    }
    out
}

/// Divide one premultiplied planar colour plane by the restored full-resolution alpha plane and
/// round to `T`.
fn unpremultiply_plane<T: Sample>(plane: &[f32], alpha: &[T], w: usize, h: usize, sx: u32, sy: u32, max: f32) -> Vec<T> {
    let cw = w.div_ceil(1 << sx);
    let ch = h.div_ceil(1 << sy);
    let mut out = vec![T::put(0.0, max); cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            let idx = cy * cw + cx;
            let Some(v) = plane.get(idx) else { continue };
            let a = block_alpha(alpha, w, h, (sx, sy), (cx, cy), max);
            out[idx] = T::put(if a > 0.0 { v / a } else { 0.0 }, max);
        }
    }
    out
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

/// The value Edge Interpolation gives channel `c` of pixel `x`, between the rows `a` (above) and `b`
/// (below).
fn edge_value<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize, c: usize, shift: isize) -> f32 {
    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize * g.ch;
    let (xa, xb) = (col(x as isize + shift), col(x as isize - shift));
    let (mid_a, mid_b) = (a[x * g.ch + c].get(), b[x * g.ch + c].get());
    let v = (a[xa + c].get() + b[xb + c].get()) / 2.0;
    v.clamp(mid_a.min(mid_b), mid_a.max(mid_b))
}

/// The shift of the edge through pixel `x` between rows `a` and `b`: the one with the least summed
/// difference over three columns; a tie keeps the vertical, then the smaller shift.
fn edge_shift<T: Sample>(a: &[T], b: &[T], g: Geo, x: usize) -> isize {
    let col = |i: isize| i.clamp(0, g.w as isize - 1) as usize * g.ch;
    let cost = |d: isize| -> f32 {
        (-1..=1isize)
            .map(|k| {
                let (xa, xb) = (col(x as isize + k + d), col(x as isize + k - d));
                (0..g.cost_ch).map(|c| (a[xa + c].get() - b[xb + c].get()).abs()).sum::<f32>()
            })
            .sum()
    };
    let mut best = (cost(0), 0isize);
    for m in 1..=g.reach as isize {
        for d in [-m, m] {
            let c = cost(d);
            if c < best.0 {
                best = (c, d);
            }
        }
    }
    best.1
}

/// The plane with its missing rows (those not of the field `keep`) rebuilt. `alpha`: Motion Adaptive's
/// weight of the rebuilt sample per pixel.
fn rebuild<T: Sample>(planes: &Planes<'_, T>, g: Geo, mode: Mode, keep: Field, alpha: Option<&[f32]>) -> Vec<T> {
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
                    let d = edge_shift(a, b, g, x);
                    for c in 0..g.ch {
                        let e = edge_value(a, b, g, x, c, d);
                        row[at + c] = T::put(if w >= 1.0 { e } else { (1.0 - w) * src[at + c].get() + w * e }, g.max);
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
            packed(d, pick(prev), pick(next), (w, h), 255.0, true, settings).map(|v| PixelData::Rgba8(Arc::new(v)))
        }
        PixelData::RgbaF32(d) => {
            let pick = |f: Option<&VideoFrame>| match f.map(|f| &f.data) {
                Some(PixelData::RgbaF32(d)) => Some(Arc::clone(d)),
                _ => None,
            };
            packed(d, pick(prev), pick(next), (w, h), 1.0, false, settings).map(|v| PixelData::RgbaF32(Arc::new(v)))
        }
    };
    match data {
        Some(data) => VideoFrame { width: cur.width, height: cur.height, data, color: cur.color, par: cur.par, pts: cur.pts },
        // planes shorter than the picture say (a damaged frame): leave it alone
        None => cur.clone(),
    }
}

/// The method's plane mode.
fn mode_of(m: Method) -> Mode {
    match m {
        Method::LineDoubling => Mode::Line,
        Method::FieldBlend => Mode::Blend,
        Method::EdgeInterpolation => Mode::Edge,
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
/// Straight-alpha 8-bit pictures are reconstructed in premultiplied colour, so a transparent
/// neighbour cannot bleed its undefined colour into a rebuilt row.
fn packed<T: Sample>(
    cur: &Arc<Vec<T>>,
    prev: Option<Arc<Vec<T>>>,
    next: Option<Arc<Vec<T>>>,
    (w, h): (usize, usize),
    max: f32,
    straight_alpha: bool,
    s: Settings,
) -> Option<Vec<T>> {
    let g = Geo { w, h, ch: 4, cost_ch: 3, reach: 2, max };
    if cur.len() < g.len() {
        return None;
    }
    let planes = Planes { cur: cur.as_slice(), prev: sized(&prev, g), next: sized(&next, g) };
    let mode = mode_of(s.method);
    // the motion counts alpha too: a matte that moves over a still colour is rebuilt, while the edge
    // direction still follows the colour alone. Straight-alpha colour is measured premultiplied so
    // colour hidden under zero alpha cannot count as motion.
    let measured = Geo { cost_ch: 4, ..g };
    let has_transparency = straight_alpha
        && (rgba_has_transparency(cur.as_slice(), max)
            || planes.prev.is_some_and(|p| rgba_has_transparency(p, max))
            || planes.next.is_some_and(|n| rgba_has_transparency(n, max)));
    let alpha = (mode == Mode::Adaptive).then(|| {
        let motion = if has_transparency {
            let premultiplied = |data: &[T]| premultiply_rgba(data, max);
            let color_cur = premultiplied(cur.as_slice());
            let color_prev = planes.prev.map(premultiplied);
            let color_next = planes.next.map(premultiplied);
            let color_planes = Planes { cur: color_cur.as_slice(), prev: color_prev.as_deref(), next: color_next.as_deref() };
            let color = motion_map(&color_planes, Geo { cost_ch: 3, ..g }, s.keep);
            let alpha_values = |data: &[T]| data.as_chunks::<4>().0.iter().map(|p| (p[3].get() / max).clamp(0.0, 1.0)).collect::<Vec<f32>>();
            let alpha_cur = alpha_values(cur.as_slice());
            let alpha_prev = planes.prev.map(alpha_values);
            let alpha_next = planes.next.map(alpha_values);
            let alpha_planes = Planes { cur: alpha_cur.as_slice(), prev: alpha_prev.as_deref(), next: alpha_next.as_deref() };
            let alpha_g = Geo { ch: 1, cost_ch: 1, max: 1.0, ..g };
            let alpha_motion = motion_map(&alpha_planes, alpha_g, s.keep);
            color.iter().zip(alpha_motion).map(|(c, a)| c.max(a)).collect::<Vec<f32>>()
        } else {
            motion_map(&planes, measured, s.keep)
        };
        weights(&motion, s.threshold)
    });
    if straight_alpha && rgba_has_transparency(cur.as_slice(), max) {
        let premultiplied = premultiply_rgba(cur.as_slice(), max);
        let premultiplied_planes = Planes { cur: premultiplied.as_slice(), prev: None, next: None };
        let out = rebuild(&premultiplied_planes, g, mode, s.keep, alpha.as_deref());
        Some(unpremultiply_rgba(&out, max))
    } else {
        Some(rebuild(&planes, g, mode, s.keep, alpha.as_deref()))
    }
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
    // Measure colour motion premultiplied by alpha when an alpha plane can be transparent, so
    // colour hidden under zero alpha cannot count as motion. Missing reference alpha drops that
    // reference rather than comparing unassociated hidden colour.
    let alpha_motion_plane = |i: usize, g: Geo| {
        let alpha = input.alpha.as_ref();
        let Some(alpha) = alpha else {
            return motion_map(&plane(i), g, s.keep);
        };
        let (sx, sy) = if i == 0 { (0, 0) } else { shifts };
        let current = premultiply_plane(&input.planes[i], alpha.as_slice(), w, h, sx, sy, max);
        let premultiply_ref = |frame: &Option<[Arc<Vec<T>>; 3]>, ref_alpha: &Option<Arc<Vec<T>>>| -> Option<Vec<f32>> {
            let plane = sized_plane(frame, i, g)?;
            match ref_alpha {
                None => Some(plane.iter().take(g.len()).map(|v| v.get()).collect()),
                Some(_) => {
                    let a = sized(ref_alpha, luma)?;
                    Some(premultiply_plane(plane, a, w, h, sx, sy, max))
                }
            }
        };
        let prev = premultiply_ref(&input.prev, &input.prev_alpha);
        let next = premultiply_ref(&input.next, &input.next_alpha);
        motion_map(&Planes { cur: current.as_slice(), prev: prev.as_deref(), next: next.as_deref() }, g, s.keep)
    };
    let mode = mode_of(s.method);
    let (luma_weights, chroma_weights, alpha_weights) = if mode == Mode::Adaptive {
        let motion = alpha_motion_plane(0, luma);
        // A chroma sample moves where the luma around it moves, or where the chroma planes themselves
        // do: a coloured edge can move with no luminance step (the larger of Cb and Cr counts).
        let mut shared = resampled_motion(&motion, (w, h), (cw, ch), shifts);
        for i in [1, 2] {
            for (m, own) in shared.iter_mut().zip(alpha_motion_plane(i, chroma)) {
                *m = m.max(own);
            }
        }
        // alpha moves where the luma does, or where the matte itself does; premultiplied colour
        // must rebuild with alpha's weights too, so a moving matte also rebuilds the colour under it
        // and chroma follows the alpha motion at its own resolution
        let alpha_motion = input.alpha.as_ref().map(|a| {
            let opaque = vec![T::put(max, max); luma.len()];
            let prev = match (&input.prev, &input.prev_alpha) {
                (None, _) => None,
                (Some(_), None) => Some(opaque.as_slice()),
                (Some(_), Some(plane)) if plane.len() >= luma.len() => Some(plane.as_slice()),
                (Some(_), Some(_)) => None,
            };
            let next = match (&input.next, &input.next_alpha) {
                (None, _) => None,
                (Some(_), None) => Some(opaque.as_slice()),
                (Some(_), Some(plane)) if plane.len() >= luma.len() => Some(plane.as_slice()),
                (Some(_), Some(_)) => None,
            };
            let p = Planes { cur: a.as_slice(), prev, next };
            let mut with_alpha = motion.clone();
            for (m, own) in with_alpha.iter_mut().zip(motion_map(&p, luma, s.keep)) {
                *m = m.max(own);
            }
            with_alpha
        });
        if let Some(motion) = &alpha_motion {
            for (m, own) in shared.iter_mut().zip(resampled_motion(motion, (w, h), (cw, ch), shifts)) {
                *m = m.max(own);
            }
        }
        let luma_motion = alpha_motion.as_ref().unwrap_or(&motion);
        (Some(weights(luma_motion, s.threshold)), Some(weights(&shared, s.threshold)), alpha_motion.as_ref().map(|m| weights(m, s.threshold)))
    } else {
        (None, None, None)
    };
    let alpha = input.alpha.as_ref().map(|a| {
        let p = Planes { cur: a.as_slice(), prev: None, next: None };
        Arc::new(rebuild(&p, luma, mode, s.keep, alpha_weights.as_deref()))
    });
    let transparent = input.alpha.as_ref().is_some_and(|a| a[..luma.len()].iter().any(|v| v.get() < max));
    let out = if transparent {
        let alpha_in = input.alpha.as_ref().map(|a| a.as_slice()).unwrap_or(&[]);
        let alpha_out = alpha.as_ref().map(|a| a.as_slice()).unwrap_or(&[]);
        let (sx, sy) = shifts;
        let y = premultiply_plane(&input.planes[0], alpha_in, w, h, 0, 0, max);
        let cb = premultiply_plane(&input.planes[1], alpha_in, w, h, sx, sy, max);
        let cr = premultiply_plane(&input.planes[2], alpha_in, w, h, sx, sy, max);
        let y = {
            let p = Planes { cur: y.as_slice(), prev: None, next: None };
            let out = rebuild(&p, luma, mode, s.keep, luma_weights.as_deref());
            Arc::new(unpremultiply_plane(&out, alpha_out, w, h, 0, 0, max))
        };
        let chroma_out = |plane: Vec<f32>| {
            let p = Planes { cur: plane.as_slice(), prev: None, next: None };
            let out = rebuild(&p, chroma, mode, s.keep, chroma_weights.as_deref());
            Arc::new(unpremultiply_plane(&out, alpha_out, w, h, sx, sy, max))
        };
        [y, chroma_out(cb), chroma_out(cr)]
    } else {
        [
            Arc::new(rebuild(&plane(0), luma, mode, s.keep, luma_weights.as_deref())),
            Arc::new(rebuild(&plane(1), chroma, mode, s.keep, chroma_weights.as_deref())),
            Arc::new(rebuild(&plane(2), chroma, mode, s.keep, chroma_weights.as_deref())),
        ]
    };
    Some((out, alpha))
}

#[cfg(test)]
mod tests;
