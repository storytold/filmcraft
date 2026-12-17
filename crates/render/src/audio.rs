//! Clip-level audio: clip gain → clip effects → Volume / Channel Volume / Panner, audio transitions
//! and speed changes (varispeed resampling, or a time stretch that keeps the pitch with Maintain
//! Audio Pitch, see `stretch`), summed per track. The track/submix/Mix graph that
//! consumes it is [`crate::mixer`].
//!
//! Stereo, mono and adaptive tracks carry two channels. 5.1 tracks carry six (L, R, C, LFE, Ls,
//! Rs): their clips play the source's first six channels (or the six `source_channels` picked with
//! Modify ▸ Audio Channels); mono and stereo sources on a 5.1 track are upmixed onto the front
//! speakers ([`filmcraft_audio_dsp::channels`]). The clip Panner (stereo balance) does not apply to
//! 5.1 clips, and Channel Volume's left/right levels apply to L and R.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use filmcraft_audio_dsp::channels::{self as chans, Layout, Mixdown};
use filmcraft_frame::AudioBuffer;
use filmcraft_project::{AudioChannels, Project, Sequence, Track, TrackId, TrackItem};
use filmcraft_time::{Tick, TimeRange};

use crate::mixer::Override;
use crate::{SourceProvider, transitions};

/// Live Clip Mixer lanes ([`crate::mixer::LiveMix`] overrides keyed by the track id): the clip
/// Volume level (dB) and Panner balance of the clip under the playhead while a Clip Mixer control
/// is held.
pub const CLIP_LANE_VOLUME: &str = "clip.volume";
pub const CLIP_LANE_PAN: &str = "clip.pan";

pub fn db_to_gain(db: f64) -> f32 {
    if db <= -96.0 { 0.0 } else { 10f64.powf(db / 20.0) as f32 }
}

/// The typed outcome of a checked audio read: did it finish, or did a source read defer because
/// its media is still loading?
///
/// [`Deferred`](CheckedRead::Deferred) means the value is not final and the caller should retry
/// later (on the web, the bytes are still arriving). It is distinct from a decode failure, which
/// stays the `Err` of the enclosing `Result`, and from silence or no audio, which is the value's
/// own empty/`None`/zero case inside [`Ready`](CheckedRead::Ready): a silent clip is a completed
/// read, not a deferred one.
#[derive(Clone, Copy, Debug)]
pub enum CheckedRead<T> {
    /// The read completed; the value is the requested audio (which may itself be silent or empty).
    Ready(T),
    /// At least one source read was deferred because its media is still loading: retry later.
    Deferred,
}

impl<T> CheckedRead<T> {
    /// Map the completed value, keeping a deferral.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> CheckedRead<U> {
        match self {
            CheckedRead::Ready(v) => CheckedRead::Ready(f(v)),
            CheckedRead::Deferred => CheckedRead::Deferred,
        }
    }

    /// Whether the read was deferred (its value, if any, is not final).
    pub fn is_deferred(&self) -> bool {
        matches!(self, CheckedRead::Deferred)
    }
}

/// What a checked mix or clip read learned from its leaf source reads: the first decode failure
/// (a [`filmcraft_media::MediaError`] from a clip's `audio_stream` call, recorded instead of
/// being turned into silence) and whether any read was deferred as still-loading (pending).
/// Shared across the mixer graph's parallel tracks, because the tracks run on a thread pool where
/// a thread-local (the `pending` flag's mechanism) would not be seen by the caller. `None` in
/// place of a sink means the tolerant read, which keeps the old silence-on-error behaviour for
/// live playback and preview.
#[derive(Default)]
pub(crate) struct DecodeSink {
    error: Option<filmcraft_media::MediaError>,
    pending_seen: bool,
    /// Monotonic counts of deferred reads and recorded failures: a scope compares its
    /// before/after counts to tell whether *it* observed a deferral, even when an earlier
    /// read in the same request already set `pending_seen`.
    deferrals: u64,
    failures: u64,
    /// Nested graph states staged by a checked mix, committed to the graph cache only when
    /// the enclosing chunk commits (see `mixer::mix_graph_at`).
    pub(crate) staged: Vec<(u64, crate::mixer::GraphState)>,
}

pub(crate) type DecodeErrors = Arc<Mutex<DecodeSink>>;

pub(crate) fn new_decode_errors() -> DecodeErrors {
    Arc::new(Mutex::new(DecodeSink::default()))
}

/// Records `e` as the checked read's first failure. The caller has already attributed this read
/// (see [`checked_stream_read`]): a pending read never reaches here.
pub(crate) fn note_decode_error(errors: &Option<DecodeErrors>, e: filmcraft_media::MediaError) {
    let Some(sink) = errors else { return };
    let mut slot = sink.lock().unwrap_or_else(|p| p.into_inner());
    slot.failures += 1;
    if slot.error.is_none() {
        slot.error = Some(e);
    }
}

/// Records that at least one read of this checked read was deferred (still loading).
fn note_pending_read(errors: &Option<DecodeErrors>) {
    let Some(sink) = errors else { return };
    let mut slot = sink.lock().unwrap_or_else(|p| p.into_inner());
    slot.pending_seen = true;
    slot.deferrals += 1;
}

/// Whether `e` reports a read deferred because its bytes are still loading rather than a real
/// failure. A pending read's `Err` carries [`filmcraft_media::pending::WOULD_BLOCK_MESSAGE`]
/// inside whatever the container wraps it in; the pending *mark* (`was_pending`) alone cannot
/// say which read caused it or whether a real failure was returned alongside it.
pub(crate) fn err_is_pending_caused(e: &filmcraft_media::MediaError) -> bool {
    e.to_string().contains(filmcraft_media::pending::WOULD_BLOCK_MESSAGE)
}

/// One leaf source read, attributed per read: any pending flag left on this thread by an earlier
/// read is cleared first, the read runs, and the flag is consumed again right after, so
/// `was_pending` describes **this** read and not a stale mark from an earlier chunk or job on the
/// same (possibly pooled) thread. A pending read is recorded as pending-seen, never as a decode
/// failure; a non-pending failure is the checked read's first failure, and a real error returned
/// alongside a pending mark (a deferred read and a permanently broken read in one call) is a
/// permanently broken read, not a retry. Either way the read plays silence through the caller's
/// closure (effects/stretch/remix read the same way), and [`finish_checked_read`] decides what
/// the checked entry point returns.
pub(crate) fn checked_stream_read(
    errors: &Option<DecodeErrors>,
    src: &filmcraft_media::SharedSource,
    stream: usize,
    start: i64,
    frames: usize,
    sr: u32,
) -> Option<AudioBuffer> {
    // A tolerant read never touches the pending mark: it stays available to a same-thread
    // caller exactly as it did before checked reads existed.
    if errors.is_none() {
        return src.audio_stream(stream, start, frames, sr).ok();
    }
    let _ = filmcraft_media::pending::take();
    let read = src.audio_stream(stream, start, frames, sr);
    let was_pending = filmcraft_media::pending::take();
    if was_pending {
        note_pending_read(errors);
    }
    match read {
        Ok(b) => Some(b),
        Err(e) => {
            // A permanently broken read is reported even when a pending mark is left over (e.g.
            // a deferred pre-roll read ahead of the real failure): a real error is never hidden
            // by a pending mark. Only an error that itself says the read was deferred retries.
            if !err_is_pending_caused(&e) {
                note_decode_error(errors, e);
            } else {
                note_pending_read(errors);
            }
            None
        }
    }
}

/// Ends a checked read and settles its outcome, with this precedence: a recorded decode failure
/// wins over a deferral (`Err`; the caller's pending flag is left alone because the export is
/// refused, so a retry decision is moot). Only when no failure was recorded does a pending-seen
/// read re-mark the **caller's** thread ([`filmcraft_media::pending::mark`]) and return
/// [`CheckedRead::Deferred`], so callers that still decide retries by `pending::take()` (the
/// stepped export) keep working, while typed callers need not touch the flag at all.
pub(crate) fn finish_checked_read(errors: &DecodeErrors) -> filmcraft_media::Result<CheckedRead<()>> {
    let sink = std::mem::take(&mut *errors.lock().unwrap_or_else(|p| p.into_inner()));
    if let Some(e) = sink.error {
        return Err(e);
    }
    if sink.pending_seen {
        filmcraft_media::pending::mark();
        return Ok(CheckedRead::Deferred);
    }
    Ok(CheckedRead::Ready(()))
}

/// How many deferrals and failures a checked read's sink has recorded so far: a scope
/// compares its before/after counts to tell whether *it* observed a deferral or failure,
/// even when an earlier read in the same request already set the flags.
pub(crate) fn sink_outcome(errors: &Option<DecodeErrors>) -> (u64, u64) {
    let Some(sink) = errors else { return (0, 0) };
    let slot = sink.lock().unwrap_or_else(|p| p.into_inner());
    (slot.deferrals, slot.failures)
}

/// Resolve a clip's source, capturing a pending outcome from the resolution itself: a provider
/// whose bytes are still loading marks pending and may hand back a temporary slate (silence)
/// or nothing, and the leaf read that follows would clear that mark before recording anything.
/// An intentional offline slate marks nothing and is accepted as before. On a tolerant read
/// (`errors` `None`) the flag is not touched at all: resolution sees (and leaves) whatever
/// mark an earlier read left, exactly as before.
fn resolve_source(errors: &Option<DecodeErrors>, sources: &dyn SourceProvider, item: filmcraft_project::ItemId) -> Option<filmcraft_media::SharedSource> {
    if errors.is_none() {
        return sources.source(item);
    }
    let _ = filmcraft_media::pending::take();
    let src = sources.source(item);
    if filmcraft_media::pending::take() {
        note_pending_read(errors);
    }
    src
}

/// Mix `frames` stereo samples of sequence audio starting at sample `start` (sequence rate), through
/// the full mixer graph ([`crate::mixer`]). A 5.1 Mix is folded to stereo with the ITU-R BS.775
/// downmix. Export and playback use [`mix_sequence_layout`] for other channel counts.
///
/// A clip whose audio cannot be read contributes silence: this is the live-playback mix, which
/// must not stop for one broken packet. Callers that deliver the mix (export) use
/// [`mix_sequence_checked`] so a decode failure surfaces instead of leaving a silent window.
pub fn mix_sequence(project: &Project, seq: &Sequence, start: i64, frames: usize, sources: &dyn SourceProvider) -> AudioBuffer {
    to_layout(crate::mixer::mix_graph(project, seq, start, frames, sources, None), Layout::Stereo, Mixdown::FrontRear)
}

/// [`mix_sequence`] as a checked read: the first clip audio read that fails (a decode error,
/// other than a pending still-loading read) makes the whole mix an `Err`, so export can refuse
/// to deliver a mix with a silent window where sound should be. A mix deferred while media is
/// still loading is [`CheckedRead::Deferred`] (retry later), not a silent success.
pub fn mix_sequence_checked(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
) -> filmcraft_media::Result<CheckedRead<AudioBuffer>> {
    crate::mixer::mix_graph_checked(project, seq, start, frames, sources, None).map(|read| read.map(|b| to_layout(b, Layout::Stereo, Mixdown::FrontRear)))
}

/// The sequence mix in `layout` (mono, stereo or 5.1): a 5.1 Mix is downmixed with `mixdown`
/// (BS.775 for [`Mixdown::FrontRear`]), a stereo Mix is upmixed onto the front speakers. A clip
/// whose audio cannot be read contributes silence (see [`mix_sequence`]).
pub fn mix_sequence_layout(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    layout: Layout,
    mixdown: Mixdown,
) -> AudioBuffer {
    to_layout(crate::mixer::mix_graph(project, seq, start, frames, sources, None), layout, mixdown)
}

/// [`mix_sequence_layout`] as a checked read (see [`mix_sequence_checked`]): export pulls its
/// audio through here so a decode failure is an export error, not a silent gap in the file, and
/// a still-loading deferral is an explicit retry.
pub fn mix_sequence_layout_checked(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    layout: Layout,
    mixdown: Mixdown,
) -> filmcraft_media::Result<CheckedRead<AudioBuffer>> {
    crate::mixer::mix_graph_checked(project, seq, start, frames, sources, None).map(|read| read.map(|b| to_layout(b, layout, mixdown)))
}

/// Convert a mixed buffer (2 or 6 channels) to `layout`.
pub fn to_layout(b: AudioBuffer, layout: Layout, mixdown: Mixdown) -> AudioBuffer {
    if b.channels.len() == layout.channels() {
        return b;
    }
    AudioBuffer { sample_rate: b.sample_rate, channels: chans::convert_owned(b.channels, layout, mixdown) }
}

/// The layout of a sequence's Mix (`SequenceSettings::audio_master`; mono and adaptive Mixes play
/// as stereo).
pub fn master_layout(seq: &Sequence) -> Layout {
    if seq.settings.audio_master == AudioChannels::Surround51 { Layout::Surround51 } else { Layout::Stereo }
}

/// The summed clip audio of one track (clip gain, clip effects, Volume / Channel Volume / Panner,
/// audio transitions) for sequence samples `[start, start + frames)`: the track's mixer input
/// (2 channels, or 6 for a 5.1 track).
pub fn track_input(project: &Project, track: &Track, start: i64, frames: usize, sr: u32, sources: &dyn SourceProvider) -> AudioBuffer {
    track_input_live(project, track, start, frames, sr, sources, &HashMap::new())
}

/// [`track_input`] with the live mixer overrides: held Clip Mixer controls ([`CLIP_LANE_VOLUME`],
/// [`CLIP_LANE_PAN`] on this track) replace the clip's Volume / Panner values while held.
pub fn track_input_live(
    project: &Project,
    track: &Track,
    start: i64,
    frames: usize,
    sr: u32,
    sources: &dyn SourceProvider,
    ovs: &HashMap<(TrackId, String), Override>,
) -> AudioBuffer {
    track_input_at(project, track, Window { start, frames, sr }, sources, ovs, 0, &None)
}

/// A run of `frames` samples starting at sample `start`, counted at `sr` samples per second.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub start: i64,
    pub frames: usize,
    pub sr: u32,
}

/// [`track_input_live`] for a track `depth` nested sequences down from the one being mixed.
pub(crate) fn track_input_at(
    project: &Project,
    track: &Track,
    win: Window,
    sources: &dyn SourceProvider,
    ovs: &HashMap<(TrackId, String), Override>,
    depth: u32,
    errors: &Option<DecodeErrors>,
) -> AudioBuffer {
    let Window { start, frames, sr } = win;
    let w = crate::mixer::width_of(track.channels);
    let live = ClipLive {
        vol: ovs.get(&(track.id, CLIP_LANE_VOLUME.to_string())).copied(),
        pan: ovs.get(&(track.id, CLIP_LANE_PAN.to_string())).copied(),
        depth,
        errors: errors.clone(),
    };
    let range = TimeRange::from_bounds(Tick::from_units(start, sr as i64), Tick::from_units(start + frames as i64, sr as i64));
    let mut dry = AudioBuffer::silence(sr, w, frames);
    for item in track.items.iter().filter(|i| i.enabled && i.range().overlaps(&range)) {
        mix_item(project, item, item, win, sources, &mut dry, &live);
    }
    // Each transition replaces its span in track order. Keep the underlying clip mix
    // available so an overlapping fade always starts from the audio of the active piece.
    let mut transitioned = None;
    for tr in &track.transitions {
        if !tr.range().overlaps(&range) {
            continue;
        }
        let output = transitioned.get_or_insert_with(|| dry.clone());
        // A one-sided fade across multicamera edits follows what each piece actually
        // plays. Reading only the anchor's handles would play its angle over later cuts.
        if let Some(span) = track.multicam_fade_span(tr) {
            let fade_start = tr.start.to_units_floor(sr as i64);
            let duration = tr.duration.to_units_floor(sr as i64).max(1) as f32;
            let first = start.max(fade_start).max(span.start.to_units_floor(sr as i64));
            let end = (start + frames as i64).min(tr.end().to_units_floor(sr as i64)).min(span.end().to_units_floor(sr as i64));
            for sample in first..end {
                let (outgoing, incoming) = transitions::audio_gains(&tr.effect.effect, (sample - fade_start) as f32 / duration);
                let gain = if tr.to.is_some() { incoming } else { outgoing };
                let i = (sample - start) as usize;
                for (dst, src) in output.channels.iter_mut().zip(&dry.channels) {
                    dst[i] = src[i] * gain;
                }
            }
            continue;
        }
        // Re-mix: recompute the covered samples with crossfade gains. Both sides play over the
        // whole transition, into their handles as the picture does, so a transition centred on a
        // cut overlaps the two clips instead of only fading each on its own side of the cut.
        let (from_src, to_src) = (tr.from.and_then(|id| track.item(id)), tr.to.and_then(|id| track.item(id)));
        let from = from_src.map(|i| with_handles(i, tr.start, tr.end()));
        let to = to_src.map(|i| with_handles(i, tr.start, tr.end()));
        let s0 = tr.start.to_units_floor(sr as i64).max(start);
        let s1 = tr.end().to_units_floor(sr as i64).min(start + frames as i64);
        if s1 <= s0 {
            continue;
        }
        let n = (s1 - s0) as usize;
        let off = (s0 - start) as usize;
        let mut a = AudioBuffer::silence(sr, w, n);
        let mut b = AudioBuffer::silence(sr, w, n);
        if let (Some(f), Some(orig)) = (&from, from_src) {
            mix_item(project, f, orig, Window { start: s0, frames: n, sr }, sources, &mut a, &live);
        }
        if let (Some(tt), Some(orig)) = (&to, to_src) {
            mix_item(project, tt, orig, Window { start: s0, frames: n, sr }, sources, &mut b, &live);
        }
        let dur = (tr.end() - tr.start).to_units_floor(sr as i64).max(1) as f32;
        let base = (s0 - tr.start.to_units_floor(sr as i64)) as f32;
        for i in 0..n {
            let p = (base + i as f32) / dur;
            let (ga, gb) = transitions::audio_gains(&tr.effect.effect, p);
            for c in 0..w {
                output.channels[c][off + i] = a.channels[c][i] * ga + b.channels[c][i] * gb;
            }
        }
    }
    transitioned.unwrap_or(dry)
}

/// `item` lengthened to cover `[t0, t1)` with its media timing unchanged: the part before its in
/// point and after its out point plays the source's handles (silent where the source has none).
/// Remixed clips have no linear media to extend and stay as they are.
fn with_handles(item: &TrackItem, t0: Tick, t1: Tick) -> TrackItem {
    let mut ext = item.clone();
    if crate::remix::is_remixed(item) {
        return ext;
    }
    let head = (item.start - t0).max(Tick::ZERO);
    let tail = (t1 - item.end()).max(Tick::ZERO);
    ext.start = item.start - head;
    ext.duration = item.duration + head + tail;
    // forward media time is source_in + (t - start)·speed; reversed it counts down from the out
    // point, so the extra head (forward) or tail (reverse) moves source_in back
    let shift = if item.reverse { tail } else { head };
    // the speed the clip's audio is read at, so the handles line up with it above the speed cap
    ext.source_in = item.source_in - Tick((shift.0 as f64 * read_speed(item)).round() as i64);
    ext
}

/// Held Clip Mixer controls of one track.
#[derive(Default)]
struct ClipLive {
    vol: Option<Override>,
    pan: Option<Override>,
    /// How many nested sequences deep this track is ([`crate::MAX_NEST_DEPTH`] ends the descent).
    depth: u32,
    /// The checked read's failure sink (`None` plays a failed read silent, for live playback).
    errors: Option<DecodeErrors>,
}

/// Balance for stereo signals (clip Panner, stereo track pan): centre = unity on both sides, turning
/// one way attenuates the other side along the −3 dB constant-power curve (normalised so the
/// centre is 0 dB); hard left/right silences the opposite side.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let a = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
    let k = std::f32::consts::SQRT_2;
    ((a.cos() * k).min(1.0), (a.sin() * k).min(1.0))
}

/// `timing` is the clip as stored: keyframed volume and pan are evaluated on its media time, not on
/// `item`'s, whose `source_in` a transition's handles have shifted.
fn mix_item(project: &Project, item: &TrackItem, timing: &TrackItem, win: Window, sources: &dyn SourceProvider, out: &mut AudioBuffer, live: &ClipLive) {
    let Window { start, frames, sr } = win;
    let item_s0 = item.start.to_units_floor(sr as i64);
    let item_s1 = item.end().to_units_floor(sr as i64);
    let a0 = start.max(item_s0);
    let a1 = (start + frames as i64).min(item_s1);
    if a1 <= a0 {
        return;
    }
    if item.essential.as_ref().is_some_and(|e| e.mute) {
        return;
    }
    let w = out.channels.len();
    let n = (a1 - a0) as usize;
    let buf = if let Some(nested) = project.sequence(item.item) {
        // Past the depth limit a nest is silent, like its picture is empty, so a sequence that
        // contains itself (a damaged project; the editor refuses to make one) cannot recurse
        // without end.
        if live.depth >= crate::MAX_NEST_DEPTH {
            return;
        }
        // A multi-camera clip plays the audio of its source's audio setting: camera 1, all
        // cameras, or (when switching audio) the angle the clip selects.
        let q = if nested.multicam.is_some() {
            std::borrow::Cow::Owned(nested.with_angle_audio(item.multicam_angle(nested)))
        } else {
            std::borrow::Cow::Borrowed(nested)
        };
        // The nested sequence is the clip's source: speed, reverse and clip effects apply to its
        // mix exactly as they do to a media clip's sound.
        let read = |m0: i64, len: usize| Some(nested_mix(project, &q, Window { start: m0, frames: len, sr }, sources, w, live.depth, &live.errors));
        effected(item, &read, a0, n, sr, w, EffectedSource { source: None, errors: &live.errors })
    } else {
        let Some(src) = resolve_source(&live.errors, sources, item.item) else { return };
        if !src.info().has_audio() {
            return;
        }
        // a failed read still plays silence here (effects, stretch and remix read through the
        // same closure), but a checked mix records the failure and refuses the delivered mix
        effected(
            item,
            &|m0, len| checked_stream_read(&live.errors, &src, item.audio_stream, m0, len, sr),
            a0,
            n,
            sr,
            w,
            EffectedSource { source: Some(&src), errors: &live.errors },
        )
    };
    // gains: clip gain × Volume (keyframed, per 64-sample block) × channel volume × panner
    let clip_gain = db_to_gain(item.gain_db);
    let vol = item.effect("volume").filter(|e| e.enabled && !e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false));
    let chv = item.effect("channel_volume").filter(|e| e.enabled && !e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false));
    let pan = item.effect("panner").filter(|e| e.enabled);
    let off = (a0 - start) as usize;
    // Gains change on an absolute 64-sample grid, so the output does not depend on how callers cut
    // the timeline into requests.
    let mut blk = 0usize;
    while blk < n {
        let t_tl = Tick::from_units((a0 + blk as i64).div_euclid(64) * 64, sr as i64);
        let mt = timing.source_time_at(t_tl);
        let level = |auto: f64| live.vol.map(|o| o.at(t_tl, auto)).unwrap_or(auto);
        let v = match vol {
            Some(e) => db_to_gain(level(e.f64_at("level", mt))),
            None if live.vol.is_some() => db_to_gain(level(0.0)),
            None => 1.0,
        };
        let (cl, cr) = chv.map(|e| (db_to_gain(e.f64_at("left", mt)), db_to_gain(e.f64_at("right", mt)))).unwrap_or((1.0, 1.0));
        let balance = |auto: f64| live.pan.map(|o| o.at(t_tl, auto)).unwrap_or(auto);
        let (pl, pr) = match pan {
            Some(e) => pan_gains((balance(e.f64_at("balance", mt)) / 100.0) as f32),
            None if live.pan.is_some() => pan_gains((balance(0.0) / 100.0) as f32),
            None => (1.0, 1.0),
        };
        let g = clip_gain * v;
        let end = (((a0 + blk as i64).div_euclid(64) + 1) * 64 - a0).min(n as i64) as usize;
        if w == 2 {
            for i in blk..end {
                let (l, r) = (buf[0][i], buf[1][i]);
                out.channels[0][off + i] += l * g * cl * pl;
                out.channels[1][off + i] += r * g * cr * pr;
            }
        } else {
            for (c, (dst, src)) in out.channels.iter_mut().zip(&buf).enumerate() {
                let gc = g * match c {
                    chans::L => cl,
                    chans::R => cr,
                    _ => 1.0,
                };
                for i in blk..end {
                    dst[off + i] += src[i] * gc;
                }
            }
        }
        blk = end;
    }
}

/// `len` samples of a nested sequence's mix starting at sample `m0` of its own time, counted at
/// `sr` (the rate of the sequence the nest is in), as `w` channels. The nested sequence is mixed at
/// its own sample rate and converted when the two differ; time before its start is silent.
/// `depth` is the nesting depth of the sequence the nest is in.
fn nested_mix(
    project: &Project,
    nested: &Sequence,
    win: Window,
    sources: &dyn SourceProvider,
    w: usize,
    depth: u32,
    errors: &Option<DecodeErrors>,
) -> AudioBuffer {
    let Window { start: m0, frames: len, sr } = win;
    // a damaged project can claim any rate: keep the buffer below sized by a real one
    let own = bounded_sample_rate(nested.settings.sample_rate);
    let sr = sr.max(1);
    // the nested sequence's samples that cover [m0, m0 + len) at `sr`
    let at = |i: i64| i as f64 * own as f64 / sr as f64;
    let first = if own == sr { m0 } else { at(m0).floor() as i64 };
    let count = if own == sr { len } else { (at(m0.saturating_add(len as i64)).ceil() as i64).saturating_sub(first).max(0) as usize + 2 };
    // nothing plays before the sequence starts
    let lead = first.min(0).unsigned_abs().min(count as u64) as usize;
    let mut mix = AudioBuffer::silence(own, w, count);
    if count > lead {
        let b = crate::mixer::mix_graph_at(
            project,
            nested,
            first + lead as i64,
            count - lead,
            sources,
            None,
            crate::mixer::GraphAt { depth: depth + 1, errors: errors.clone() },
        );
        let b = to_layout(b, Layout::from_channels(w), Mixdown::FrontRear);
        for (dst, src) in mix.channels.iter_mut().zip(&b.channels) {
            let m = src.len().min(count - lead);
            dst[lead..lead + m].copy_from_slice(&src[..m]);
        }
    }
    if own == sr {
        mix.sample_rate = sr;
        return mix;
    }
    let mut out = AudioBuffer::silence(sr, w, len);
    for (dst, src) in out.channels.iter_mut().zip(&mix.channels) {
        for (i, d) in dst.iter_mut().enumerate() {
            let pos = (at(m0 + i as i64) - first as f64).max(0.0);
            let i0 = pos.floor() as usize;
            let fr = (pos - i0 as f64) as f32;
            let a = src.get(i0).copied().unwrap_or(0.0);
            let b = src.get(i0 + 1).copied().unwrap_or(a);
            *d = a + (b - a) * fr;
        }
    }
    out
}

/// A clip's source sound: `len` samples from sample `m0` of the source's own time, at the
/// sequence's sample rate (a media source's audio, or a nested sequence's mix).
pub(crate) type SourceAudio<'a> = &'a dyn Fn(i64, usize) -> Option<AudioBuffer>;

/// The clip's audio after speed/reverse and clip effects (before clip gain, Volume and Panner) for
/// timeline samples `[a0, a0 + n)`, `w` channels.
struct EffectedSource<'a> {
    source: Option<&'a filmcraft_media::SharedSource>,
    errors: &'a Option<DecodeErrors>,
}

fn effected(item: &TrackItem, src: SourceAudio, a0: i64, n: usize, sr: u32, w: usize, source: EffectedSource) -> Vec<Vec<f32>> {
    let read = |x0: i64, len: usize| raw_channels(item, src, x0, len, sr, w);
    if crate::audio_fx::has_effects(item) { crate::audio_fx::process_for_source(item, a0, n, sr, &read, source.source, source.errors) } else { read(a0, n) }
}

/// One clip's own signal for timeline samples `[start, start + frames)` (sequence rate): clip gain
/// and clip effects, without Volume / Channel Volume / Panner, transitions or Mute (silence outside
/// the clip). Loudness Auto-Match and ducking analyse this. `None` when the clip has no audio
/// source (nested sequences are not analysed).
pub fn clip_signal(item: &TrackItem, start: i64, frames: usize, sr: u32, sources: &dyn SourceProvider) -> Option<[Vec<f32>; 2]> {
    clip_signal_with(item, start, frames, sr, sources, &None)
}

/// [`clip_signal`] as a checked read: a clip audio read that fails (other than a pending
/// still-loading read, see [`CheckedRead`]) is an `Err` rather than the silence a failed read
/// plays in [`clip_signal`], so a measurement over the clip cannot present a part that never
/// sounded as the whole clip's level.
///
/// A read deferred while media is still loading is [`CheckedRead::Deferred`], never confused
/// with a silent or audioless clip (which is `Ready(None)`/`Ready(silence)`). The deferral's
/// pending mark is left on the caller's thread exactly as before for callers that still inspect
/// it; this function neither takes nor clears it.
pub fn clip_signal_checked(
    item: &TrackItem,
    start: i64,
    frames: usize,
    sr: u32,
    sources: &dyn SourceProvider,
) -> filmcraft_media::Result<CheckedRead<Option<[Vec<f32>; 2]>>> {
    let errors = new_decode_errors();
    let out = clip_signal_with(item, start, frames, sr, sources, &Some(errors.clone()));
    finish_checked_read(&errors).map(|read| read.map(|()| out))
}

fn clip_signal_with(
    item: &TrackItem,
    start: i64,
    frames: usize,
    sr: u32,
    sources: &dyn SourceProvider,
    errors: &Option<DecodeErrors>,
) -> Option<[Vec<f32>; 2]> {
    let src = resolve_source(errors, sources, item.item)?;
    if !src.info().has_audio() {
        return None;
    }
    let mut out = [vec![0.0f32; frames], vec![0.0f32; frames]];
    let a0 = start.max(item.start.to_units_floor(sr as i64));
    let a1 = (start + frames as i64).min(item.end().to_units_floor(sr as i64));
    if a1 > a0 {
        let n = (a1 - a0) as usize;
        let off = (a0 - start) as usize;
        let g = db_to_gain(item.gain_db);
        let buf = effected(
            item,
            &|m0, len| checked_stream_read(errors, &src, item.audio_stream, m0, len, sr),
            a0,
            n,
            sr,
            2,
            EffectedSource { source: Some(&src), errors },
        );
        for (dst, b) in out.iter_mut().zip(&buf) {
            for (d, x) in dst[off..off + n].iter_mut().zip(b) {
                *d = x * g;
            }
        }
    }
    Some(out)
}

/// Whether a clip plays one source channel on both sides: a mono source, or one picked channel
/// (Modify ▸ Audio Channels, Breakout to Mono). Loudness Auto-Match measures such a clip as the one
/// channel it is, as BS.1770 (and ffmpeg's `ebur128`) measure a mono programme, not as the
/// dual-mono pair [`clip_signal`] plays, which reads 3 LU louder. `None` when the clip has no
/// audio source.
pub fn clip_is_mono(item: &TrackItem, sources: &dyn SourceProvider) -> Option<bool> {
    let src = sources.source(item.item)?;
    let available = src.info().audio_streams.get(item.audio_stream)?.channels as usize;
    let (left, right) = source_pair(item, available);
    Some(left == right)
}

/// A sequence's sample rate as the mixer runs it: a damaged project can claim any rate, and the
/// request sizing in [`nested_mix`] and the mixing in `mixer::mix_graph_at` must agree.
pub(crate) fn bounded_sample_rate(rate: u32) -> u32 {
    rate.clamp(1_000, 768_000)
}

/// Fastest varispeed a clip is read at (Premiere's 10 000 %): a project can store any number, and
/// the speed multiplies the source window a playback block requests.
const MAX_CLIP_SPEED: f64 = 100.0;

/// The speed a clip's audio is read at: its own, held to what [`MAX_CLIP_SPEED`] allows.
fn read_speed(item: &TrackItem) -> f64 {
    item.speed.abs().clamp(1e-6, MAX_CLIP_SPEED)
}

/// The clip's audio (after speed/reverse) for timeline samples `[x0, x0 + len)` as `w` channels
/// (2: stereo, mono sources on both sides, 5.1 sources folded down; 6: 5.1), with silence outside
/// the clip.
fn raw_channels(item: &TrackItem, src: SourceAudio, x0: i64, len: usize, sr: u32, w: usize) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0.0f32; len]; w];
    let item_s0 = item.start.to_units_floor(sr as i64);
    let item_s1 = item.end().to_units_floor(sr as i64);
    let a0 = x0.max(item_s0);
    let a1 = (x0 + len as i64).min(item_s1);
    if a1 <= a0 {
        return out;
    }
    let n = (a1 - a0) as usize;
    let off = (a0 - x0) as usize;
    let speed = read_speed(item);
    // Block starts follow the speed the span is read at, or consecutive blocks of a clip above the cap would leave gaps.
    let at = Tick::from_units(a0, sr as i64);
    let src_start_ticks = if speed == item.speed.abs() { item.source_time_at(at) } else { TrackItem { speed, ..item.clone() }.source_time_at(at) };
    let remixed = crate::remix::read(item, &|m0, len| src(m0, len), a0 - item_s0, n, sr);
    let buf = if remixed.is_some() {
        remixed
    } else if (speed - 1.0).abs() < 1e-9 && !item.reverse {
        src(src_start_ticks.to_units_floor(sr as i64), n)
    } else if let Some(stretched) = crate::stretch::applies(item, speed).then(|| crate::stretch::read(item, src, a0, n, sr, w)).flatten() {
        // Maintain Audio Pitch: time-stretched (falls back to varispeed for a span too long to read)
        Some(stretched)
    } else {
        // varispeed: read a longer span and resample linearly
        let span = ((n as f64) * speed).ceil() as usize + 2;
        let s0 = if item.reverse { src_start_ticks.to_units_floor(sr as i64) - span as i64 } else { src_start_ticks.to_units_floor(sr as i64) };
        src(s0, span).map(|raw| {
            let mut b = AudioBuffer::silence(sr, raw.channel_count(), n);
            for (c, ch) in raw.channels.iter().enumerate() {
                for i in 0..n {
                    let pos = if item.reverse { span as f64 - 1.0 - i as f64 * speed } else { i as f64 * speed };
                    let i0 = pos.floor().max(0.0) as usize;
                    let fr = (pos - i0 as f64) as f32;
                    let a = ch.get(i0).copied().unwrap_or(0.0);
                    let bb = ch.get(i0 + 1).copied().unwrap_or(a);
                    b.channels[c][i] = a + (bb - a) * fr;
                }
            }
            b
        })
    };
    let Some(buf) = buf else { return out };
    if buf.channels.is_empty() {
        return out;
    }
    if w == 2 {
        // a 5.1 source (or a six-channel pick) folds down with ITU-R BS.775, as the Mix and the
        // Source Monitor do: picking its first two channels would drop C (dialogue) and surrounds
        if let Some(six) = source_51_fold(item, buf.channel_count()) {
            let picked: Vec<&[f32]> = six.iter().filter_map(|&c| buf.channels.get(c).map(Vec::as_slice)).collect();
            let conv = chans::convert(&picked, Layout::Surround51, Layout::Stereo, Mixdown::FrontRear);
            for (dst, ch) in out.iter_mut().zip(&conv) {
                let m = n.min(ch.len());
                dst[off..off + m].copy_from_slice(&ch[..m]);
            }
            return out;
        }
        let (left, right) = source_pair(item, buf.channel_count());
        for (c, dst) in out.iter_mut().enumerate() {
            let ch = &buf.channels[if c == 0 { left } else { right }];
            let m = n.min(ch.len());
            dst[off..off + m].copy_from_slice(&ch[..m]);
        }
        return out;
    }
    // 5.1 track: pick or upmix the source channels
    let picked: Vec<&[f32]> = source_51(item, buf.channel_count()).iter().map(|&c| buf.channels[c].as_slice()).collect();
    let layout = Layout::from_channels(picked.len());
    let conv =
        if picked.len() == 6 { picked.iter().map(|c| c.to_vec()).collect() } else { chans::convert(&picked, layout, Layout::Surround51, Mixdown::FrontRear) };
    for (dst, ch) in out.iter_mut().zip(&conv) {
        let m = n.min(ch.len());
        dst[off..off + m].copy_from_slice(&ch[..m]);
    }
    out
}

/// The source channels (of `available`) a clip plays on a track of `w` channels (2 or 6), as
/// [`raw_channels`] picks them: a six-channel fold-down, its [`source_pair`], or its [`source_51`]
/// channels. Maintain Audio Pitch aligns its grains on these and stretches only these.
pub(crate) fn played_channels(item: &TrackItem, available: usize, w: usize) -> Vec<usize> {
    let mut v = if w == 2 {
        source_51_fold(item, available).unwrap_or_else(|| {
            let (l, r) = source_pair(item, available);
            vec![l, r]
        })
    } else {
        source_51(item, available)
    };
    v.retain(|&c| c < available);
    v.sort_unstable();
    v.dedup();
    v
}

/// The source channels a clip on a 5.1 track plays: six picked channels (Modify ▸ Audio Channels),
/// else the source's first six; a mono pick or source gives one channel (upmixed to C), a stereo
/// pick or 2–5 channel source gives two (upmixed to L/R).
pub fn source_51(item: &TrackItem, available: usize) -> Vec<usize> {
    let ok = |c: u16| if (c as usize) < available { c as usize } else { 0 };
    match item.source_channels.len() {
        0 => match available {
            0 | 1 => vec![0],
            2..=5 => vec![0, 1],
            _ => (0..6).collect(),
        },
        1 => vec![ok(item.source_channels[0])],
        2..=5 => vec![ok(item.source_channels[0]), ok(item.source_channels[1])],
        _ => item.source_channels.iter().take(6).map(|&c| ok(c)).collect(),
    }
}

/// The six source channels (L, R, C, LFE, Ls, Rs) a clip on a stereo track folds down: a six-channel
/// pick (Modify ▸ Audio Channels), else all of a six-channel source. `None` plays [`source_pair`]
/// (sources with another channel count have no known 5.1 layout).
fn source_51_fold(item: &TrackItem, available: usize) -> Option<Vec<usize>> {
    match item.source_channels.len() {
        0 if available == 6 => Some((0..6).collect()),
        6.. => Some(source_51(item, available)),
        _ => None,
    }
}

/// The source channels (left, right) an audio clip plays: its `source_channels` (one = mono on
/// both sides; Modify ▸ Audio Channels, Breakout to Mono), else the first two (mono sources on
/// both sides). Channels the source doesn't have fall back to the first.
pub fn source_pair(item: &TrackItem, available: usize) -> (usize, usize) {
    let ok = |c: u16| if (c as usize) < available { c as usize } else { 0 };
    match item.source_channels.as_slice() {
        [] => (0, if available >= 2 { 1 } else { 0 }),
        [m] => (ok(*m), ok(*m)),
        [l, r, ..] => (ok(*l), ok(*r)),
    }
}

/// Peak (min, max) pairs per bucket of `bucket` samples for channel `ch` — waveform display.
pub fn peaks(buf: &AudioBuffer, ch: usize, bucket: usize) -> Vec<(f32, f32)> {
    let Some(c) = buf.channels.get(ch) else { return Vec::new() };
    c.chunks(bucket.max(1)).map(|b| b.iter().fold((0f32, 0f32), |(lo, hi), s| (lo.min(*s), hi.max(*s)))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(speed: f64) -> TrackItem {
        serde_json::from_value(serde_json::json!({
            "id": 1, "item": 2, "name": "m", "label": "Violet", "start": 0, "duration": Tick::from_seconds_f64(1.0).0, "source_in": 0,
            "speed": speed, "enabled": true, "effects": []
        }))
        .expect("track item")
    }

    /// Sample value = media sample index / 1e6, everywhere.
    fn ramp(m: i64, len: usize) -> Option<AudioBuffer> {
        let ch: Vec<f32> = (0..len as i64).map(|k| (m + k) as f32 / 1e6).collect();
        Some(AudioBuffer { sample_rate: 48_000, channels: vec![ch.clone(), ch] })
    }

    #[test]
    fn transition_handles_of_a_clip_above_the_speed_cap_line_up_with_its_audio() {
        // A 1000x clip is read at 100x: half a second of head handle is 50 s of source, not 500 s.
        let mut it = item(1000.0);
        it.start = Tick::from_seconds_f64(2.0);
        it.source_in = Tick::from_seconds_f64(600.0);
        let ext = with_handles(&it, Tick::from_seconds_f64(1.5), Tick::from_seconds_f64(3.0));
        assert_eq!(ext.source_in, Tick::from_seconds_f64(550.0));
        // read at the capped speed, the extended item is at the original in point where the clip starts
        assert_eq!(TrackItem { speed: MAX_CLIP_SPEED, ..ext }.source_time_at(it.start), it.source_in);
    }

    /// A pending-only checked read finishes as `Deferred` (not a failure) and re-marks the
    /// caller's thread, so a caller deciding retries by `pending::take()` (the stepped export)
    /// still sees the deferral.
    #[test]
    fn a_pending_only_checked_read_marks_the_caller_thread() {
        let _ = filmcraft_media::pending::take();
        let errors = new_decode_errors();
        note_pending_read(&Some(errors.clone()));
        let outcome = finish_checked_read(&errors);
        assert!(matches!(outcome, Ok(CheckedRead::Deferred)), "a pending read is Deferred for the caller to retry, not a decode failure: {outcome:?}");
        assert!(filmcraft_media::pending::take(), "the deferral is marked on the caller thread for the export caller to retry");
    }

    /// Precedence within one checked read: a recorded decode failure wins over pending reads.
    #[test]
    fn a_decode_error_wins_over_pending_and_is_the_first_failure() {
        let _ = filmcraft_media::pending::take();
        let errors = new_decode_errors();
        note_pending_read(&Some(errors.clone()));
        note_decode_error(&Some(errors.clone()), filmcraft_media::MediaError::Decode("bad packet".into()));
        note_decode_error(&Some(errors.clone()), filmcraft_media::MediaError::Decode("later packet".into()));
        match finish_checked_read(&errors) {
            Err(filmcraft_media::MediaError::Decode(m)) => assert!(m.contains("bad packet"), "the first failure wins, got {m}"),
            other => panic!("expected the first decode failure, got {other:?}"),
        }
        assert!(!filmcraft_media::pending::is_set(), "a refused read does not mark pending: the decode error wins");
    }

    /// A clean read is `Ready`, and leaves the caller's pending flag alone.
    #[test]
    fn a_clean_checked_read_is_ready() {
        let _ = filmcraft_media::pending::take();
        let errors = new_decode_errors();
        assert!(matches!(finish_checked_read(&errors), Ok(CheckedRead::Ready(()))));
        assert!(!filmcraft_media::pending::is_set());
    }

    #[test]
    fn blocks_of_a_clip_above_the_speed_cap_stay_contiguous() {
        let it = item(1000.0);
        let whole = raw_channels(&it, &ramp, 0, 200, 48_000, 2);
        let second = raw_channels(&it, &ramp, 100, 100, 48_000, 2);
        assert!((second[0][0] - whole[0][100]).abs() < 1e-4, "block 2 starts at {}, the whole read has {} there", second[0][0], whole[0][100]);
    }
}
