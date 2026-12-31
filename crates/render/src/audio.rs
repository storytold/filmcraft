//! Clip-level audio: clip gain → clip effects → Volume / Channel Volume / Panner, audio transitions
//! and speed changes (varispeed: the source read band-limited at each timeline sample's own media
//! position; or a time stretch that keeps the pitch with Maintain Audio Pitch, see
//! `stretch`), summed per track. The track/submix/Mix graph that consumes it is
//! [`crate::mixer`].
//!
//! Stereo, mono and adaptive tracks carry two channels. 5.1 tracks carry six (L, R, C, LFE, Ls,
//! Rs): their clips play the source's first six channels (or the six `source_channels` picked with
//! Modify ▸ Audio Channels); mono and stereo sources on a 5.1 track are upmixed onto the front
//! speakers ([`filmcraft_audio_dsp::channels`]). The clip Panner (stereo balance) does not apply to
//! 5.1 clips, and Channel Volume's left/right levels apply to L and R.

use std::borrow::Cow;
use std::collections::HashMap;

use filmcraft_audio_dsp::channels::{self as chans, Layout, Mixdown};
use filmcraft_audio_dsp::sinc::{SincKernel, VarispeedKernel};
use filmcraft_frame::AudioBuffer;
use filmcraft_project::{AudioChannels, Project, Sequence, Track, TrackId, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};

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

/// Mix `frames` stereo samples of sequence audio starting at sample `start` (sequence rate), through
/// the full mixer graph ([`crate::mixer`]). A 5.1 Mix is folded to stereo with the ITU-R BS.775
/// downmix. Export and playback use [`mix_sequence_layout`] for other channel counts.
pub fn mix_sequence(project: &Project, seq: &Sequence, start: i64, frames: usize, sources: &dyn SourceProvider) -> AudioBuffer {
    to_layout(crate::mixer::mix_graph(project, seq, start, frames, sources, None), Layout::Stereo, Mixdown::FrontRear)
}

/// The sequence mix in `layout` (mono, stereo or 5.1): a 5.1 Mix is downmixed with `mixdown`
/// (BS.775 for [`Mixdown::FrontRear`]), a stereo Mix is upmixed onto the front speakers.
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
    track_input_at(project, track, Window { start, frames, sr }, sources, ovs, 0)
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
) -> AudioBuffer {
    let Window { start, frames, sr } = win;
    let w = crate::mixer::width_of(track.channels);
    let live =
        ClipLive { vol: ovs.get(&(track.id, CLIP_LANE_VOLUME.to_string())).copied(), pan: ovs.get(&(track.id, CLIP_LANE_PAN.to_string())).copied(), depth };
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
        let read = |m0: i64, len: usize| Some(nested_mix(project, &q, Window { start: m0, frames: len, sr }, sources, w, live.depth));
        effected(item, &read, a0, n, sr, w, None)
    } else {
        let Some(src) = sources.source(item.item) else { return };
        if !src.info().has_audio() {
            return;
        }
        effected(item, &|m0, len| src.audio_stream(item.audio_stream, m0, len, sr).ok(), a0, n, sr, w, Some(&src))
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
fn nested_mix(project: &Project, nested: &Sequence, win: Window, sources: &dyn SourceProvider, w: usize, depth: u32) -> AudioBuffer {
    let Window { start: m0, frames: len, sr } = win;
    // a damaged project can claim any rate: keep the buffer below sized by a real one
    let own = bounded_sample_rate(nested.settings.sample_rate);
    let sr = sr.max(1);
    // the nested sequence's samples that [m0, m0 + len) at `sr` reads: the same ones at its own rate
    let kernel = SincKernel::shared(own, sr);
    let (first, count) = kernel.window(m0, len);
    // nothing plays before the sequence starts
    let lead = first.min(0).unsigned_abs().min(count as u64) as usize;
    let mut mix = AudioBuffer::silence(own, w, count);
    if count > lead {
        let b = crate::mixer::mix_graph_at(project, nested, first + lead as i64, count - lead, sources, None, depth + 1);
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
    // output before the nested sequence's time 0 stays silent: no filter ringing leads into it
    let lead = m0.min(0).unsigned_abs().min(len as u64) as usize;
    kernel.convert(&mix.channels, first, m0, &mut out.channels, lead..len, &mut Vec::new());
    out
}

/// A clip's source sound: `len` samples from sample `m0` of the source's own time, at the
/// sequence's sample rate (a media source's audio, or a nested sequence's mix).
pub(crate) type SourceAudio<'a> = &'a dyn Fn(i64, usize) -> Option<AudioBuffer>;

/// The clip's audio after speed/reverse and clip effects (before clip gain, Volume and Panner) for
/// timeline samples `[a0, a0 + n)`, `w` channels.
fn effected(item: &TrackItem, src: SourceAudio, a0: i64, n: usize, sr: u32, w: usize, source: Option<&filmcraft_media::SharedSource>) -> Vec<Vec<f32>> {
    let read = |x0: i64, len: usize| raw_channels(item, src, x0, len, sr, w);
    if crate::audio_fx::has_effects(item) { crate::audio_fx::process_for_source(item, a0, n, sr, &read, source) } else { read(a0, n) }
}

/// One clip's own signal for timeline samples `[start, start + frames)` (sequence rate): clip gain
/// and clip effects, without Volume / Channel Volume / Panner, transitions or Mute (silence outside
/// the clip). Loudness Auto-Match and ducking analyse this. `None` when the clip has no audio
/// source (nested sequences are not analysed).
pub fn clip_signal(item: &TrackItem, start: i64, frames: usize, sr: u32, sources: &dyn SourceProvider) -> Option<[Vec<f32>; 2]> {
    let src = sources.source(item.item)?;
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
        let buf = effected(item, &|m0, len| src.audio_stream(item.audio_stream, m0, len, sr).ok(), a0, n, sr, 2, Some(&src));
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

/// Varispeed and reverse: the source read at the media position of each timeline sample of `win`
/// (inside the clip), at the speed `speed` the clip is read at. Each position comes from the
/// absolute timeline sample alone, so the output is the same however the timeline is cut into
/// requests. Reversed at 100 % copies whole samples; any other speed reads band-limited
/// ([`VarispeedKernel`]). Source before sample 0 is silent, and so are the channels the clip does
/// not play on a track of `w` channels.
fn varispeed(item: &TrackItem, src: SourceAudio, win: Window, w: usize, speed: f64) -> Option<AudioBuffer> {
    let Window { start: a0, frames: n, sr } = win;
    // Positions follow the speed the clip is read at, or consecutive blocks of a clip above the cap would leave gaps.
    let timed = if speed == item.speed.abs() { Cow::Borrowed(item) } else { Cow::Owned(TrackItem { speed, ..item.clone() }) };
    let unity = (speed - 1.0).abs() < 1e-9;
    // Reversed, `moving_source_time_at` steps one tick back so that a position on a sample boundary
    // reads the sample before it. Between samples that is one whole sample back: put the tick back
    // and step the sample off, so a reversed source of N samples starts at sample N - 1.
    let (tick, sample) = if item.reverse && !unity { (1, 1) } else { (0, 0) };
    let (rate, second) = (i128::from(sr), i128::from(TICKS_PER_SECOND));
    // (whole source frame, fraction) per output sample, in exact integer maths
    let positions: Vec<(i64, f32)> = (0..n as i64)
        .map(|i| {
            let t = timed.moving_source_time_at(Tick::from_units(a0 + i, i64::from(sr)));
            let at = (i128::from(t.0) + tick) * rate;
            // an i64 of ticks at a u32 rate is far inside i64 samples
            ((at.div_euclid(second) - sample) as i64, (at.rem_euclid(second) as f64 / second as f64) as f32)
        })
        .collect();
    let lo = positions.iter().map(|p| p.0).min()?;
    let hi = positions.iter().map(|p| p.0).max()?;
    let kernel = (!unity).then(|| VarispeedKernel::shared(speed));
    let (before, after) = kernel.as_ref().map_or((0, 0), |k| (k.reach() as i64, k.reach() as i64 + 1));
    // the source frames `[m0, m1)` those positions read, never before the source's first
    let m0 = lo.saturating_sub(before).max(0);
    let m1 = hi.saturating_add(after).saturating_add(1);
    let len = usize::try_from(m1.saturating_sub(m0)).ok().filter(|l| *l > 0)?;
    let mut raw = src(m0, len)?.channels;
    let played = played_channels(item, raw.len(), w);
    for (c, ch) in raw.iter_mut().enumerate() {
        if !played.contains(&c) {
            ch.clear();
        }
    }
    let mut out = AudioBuffer::silence(sr, raw.len(), n);
    match kernel {
        Some(kernel) => kernel.read(&raw, m0, &positions, &mut out.channels),
        None => {
            for (dst, x) in out.channels.iter_mut().zip(&raw) {
                for (d, &(s, _)) in dst.iter_mut().zip(&positions) {
                    *d = usize::try_from(s.saturating_sub(m0)).ok().and_then(|i| x.get(i)).copied().unwrap_or(0.0);
                }
            }
        }
    }
    Some(out)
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
    let remixed = crate::remix::read(item, &|m0, len| src(m0, len), a0 - item_s0, n, sr);
    let buf = if remixed.is_some() {
        remixed
    } else if (speed - 1.0).abs() < 1e-9 && !item.reverse {
        src(item.source_time_at(Tick::from_units(a0, sr as i64)).to_units_floor(sr as i64), n)
    } else if let Some(stretched) = crate::stretch::applies(item, speed).then(|| crate::stretch::read(item, src, a0, n, sr, w)).flatten() {
        // Maintain Audio Pitch: time-stretched (falls back to varispeed for a span too long to read)
        Some(stretched)
    } else {
        varispeed(item, src, Window { start: a0, frames: n, sr }, w, speed)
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
/// channels. Maintain Audio Pitch aligns its grains on these and stretches only these; varispeed
/// reads only these.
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

    #[test]
    fn blocks_of_a_clip_above_the_speed_cap_stay_contiguous() {
        let it = item(1000.0);
        let whole = raw_channels(&it, &ramp, 0, 200, 48_000, 2);
        let second = raw_channels(&it, &ramp, 100, 100, 48_000, 2);
        assert!((second[0][0] - whole[0][100]).abs() < 1e-4, "block 2 starts at {}, the whole read has {} there", second[0][0], whole[0][100]);
    }

    /// Noise in [-0.5, 0.5) at source sample `m`, another sequence per channel.
    fn noise(c: usize, m: i64) -> f32 {
        let z = (m as u64).wrapping_add((c as u64) << 40).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let z = (z ^ (z >> 31)).wrapping_mul(0xBF58_4476_D1CE_4E5B);
        (z >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    }

    /// A two-channel noise source of `frames` samples: it returns fewer samples than asked past its
    /// end, and must not be asked for any before sample 0.
    fn noise_of(frames: i64) -> impl Fn(i64, usize) -> Option<AudioBuffer> {
        move |m, len| {
            assert!(m >= 0, "asked for source sample {m}");
            let end = frames.min(m + len as i64);
            Some(AudioBuffer { sample_rate: 48_000, channels: (0..2).map(|c| (m..end).map(|k| noise(c, k)).collect()).collect() })
        }
    }

    /// Timeline samples `[0, total)` of `item`, read in blocks of the sizes in `blocks`, repeated.
    fn in_blocks(item: &TrackItem, src: SourceAudio, total: usize, blocks: &[usize]) -> Vec<Vec<f32>> {
        let mut out = vec![Vec::new(), Vec::new()];
        for &block in blocks.iter().cycle() {
            let at = out[0].len();
            if at >= total {
                break;
            }
            for (o, c) in out.iter_mut().zip(raw_channels(item, src, at as i64, block.min(total - at), 48_000, 2)) {
                o.extend(c);
            }
        }
        out
    }

    fn bits(x: &[Vec<f32>]) -> Vec<Vec<u32>> {
        x.iter().map(|c| c.iter().map(|v| v.to_bits()).collect()).collect()
    }

    /// A clip of `frames` timeline samples from `start`, playing the source from sample `source_in`.
    fn clip(speed: f64, reverse: bool, start: Tick, frames: i64, source_in: i64) -> TrackItem {
        let mut it = item(speed);
        it.reverse = reverse;
        it.start = start;
        it.duration = Tick::from_units(frames, 48_000);
        it.source_in = Tick::from_units(source_in, 48_000);
        it
    }

    #[test]
    fn a_varispeed_clip_reads_the_same_whole_or_in_blocks() {
        // the clip starts between two timeline samples, and the source ends inside it
        let start = Tick::from_units(500, 48_000) + Tick(1_234_567);
        let src = noise_of(4_000);
        for speed in [1.5, 0.973, 0.5, 100.0] {
            for reverse in [false, true] {
                let it = clip(speed, reverse, start, 6_000, 100);
                let whole = in_blocks(&it, &src, 7_000, &[7_000]);
                assert!(whole[0][..500].iter().chain(&whole[0][6_501..]).all(|v| *v == 0.0), "silent outside the clip");
                assert!(whole.iter().all(|c| c.iter().any(|v| v.abs() > 0.001) && c.iter().all(|v| v.is_finite())));
                let cut = in_blocks(&it, &src, 7_000, &[1, 7, 333, 1024]);
                assert_eq!(bits(&whole), bits(&cut), "{speed}x, reversed: {reverse}");
            }
        }
    }

    #[test]
    fn a_reversed_clip_at_full_speed_is_the_source_mirrored() {
        let src = noise_of(4_800);
        let it = clip(1.0, true, Tick::ZERO, 4_800, 0);
        for blocks in [[4_800].as_slice(), &[1, 7, 333, 1024]] {
            let out = in_blocks(&it, &src, 4_800, blocks);
            for (c, out) in out.iter().enumerate() {
                let want: Vec<f32> = (0..4_800).rev().map(|m| noise(c, m)).collect();
                assert_eq!(out, &want, "channel {c}");
            }
        }
    }

    #[test]
    fn a_reversed_clip_at_another_speed_also_starts_at_the_last_source_sample() {
        for speed in [2.0, 1.5, 0.5] {
            let n = 4_800i64;
            let it = clip(speed, true, Tick::ZERO, (n as f64 / speed) as i64, 0);
            let out = raw_channels(&it, &ramp, 0, 200, 48_000, 2);
            for (k, v) in out[0].iter().enumerate() {
                let at = (n - 1) as f64 - k as f64 * speed;
                assert!((f64::from(*v) * 1e6 - at).abs() < 0.1, "{speed}x: sample {k} is source {}, not {at}", f64::from(*v) * 1e6);
            }
        }
    }

    #[test]
    fn a_varispeed_tone_has_its_level_and_pitch_on_a_clip_off_the_sample_grid() {
        let tone = |at: f64| (std::f64::consts::TAU * 1_000.0 * at / 48_000.0).sin() as f32;
        let src = |m: i64, len: usize| {
            let ch: Vec<f32> = (m..m + len as i64).map(|k| tone(k as f64)).collect();
            Some(AudioBuffer { sample_rate: 48_000, channels: vec![ch] })
        };
        // 0.4 of a sample past timeline sample 100
        let start = Tick::from_units(100, 48_000) + Tick::from_units(2, 240_000);
        for reverse in [false, true] {
            let it = clip(1.5, reverse, start, 9_000, 1_000);
            let out = raw_channels(&it, &src, 200, 4_800, 48_000, 2);
            for (i, (l, r)) in out[0].iter().zip(&out[1]).enumerate() {
                let along = (200.0 + i as f64 - 100.4) * 1.5;
                // reversed it counts down from the out point, one whole sample back
                let at = if reverse { 1_000.0 + 9_000.0 * 1.5 - along - 1.0 } else { 1_000.0 + along };
                assert!((l - tone(at)).abs() < 1e-3 && l == r, "reversed: {reverse}, sample {i}: {l}, not {}", tone(at));
            }
        }
    }

    #[test]
    fn a_varispeed_clip_is_silent_where_its_source_has_nothing() {
        for (speed, reverse) in [(1.5, false), (0.5, true), (1.0, true)] {
            // the whole clip, and more than it, lies past a 10-sample source
            let it = clip(speed, reverse, Tick::ZERO, 4_800, 2_000);
            let silent = |out: Vec<Vec<f32>>| out.len() == 2 && out.iter().all(|c| c.len() == 6_000 && c.iter().all(|v| *v == 0.0));
            assert!(silent(raw_channels(&it, &noise_of(10), 0, 6_000, 48_000, 2)), "{speed}x: short source");
            assert!(silent(raw_channels(&it, &|_, _| None, 0, 6_000, 48_000, 2)), "{speed}x: no source");
            let empty = |_: i64, _: usize| Some(AudioBuffer { sample_rate: 48_000, channels: Vec::new() });
            assert!(silent(raw_channels(&it, &empty, 0, 6_000, 48_000, 2)), "{speed}x: no channels");
        }
    }
}
