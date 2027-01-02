//! Text-based editing commands (`transcript.*`): the Text panel ▸ Transcript tab.
//!
//! Transcripts belong to media items (`Project::transcripts`, media time); the sequence transcript
//! is derived from them ([`filmcraft_edit::transcript::sequence_words`]). Words of the sequence
//! transcript are addressed by index (`from`, `to`, inclusive), as `transcript.inspect` lists them.
//!
//! Speech recognition goes through a [`Transcriber`]: [`Session::transcriber`] when a host or a
//! test installed one, else the Whisper model named by `model` from `<data dir>/models` (needs the
//! engine feature `whisper`; without it `transcript.generate` fails with a clear error, and agents
//! can still bring their own transcript with `transcript.set`).
//!
//! With Settings ▸ Media Analysis & Transcription ▸ Cache analysis results for re-use set to
//! "In the Media Cache", recogniser results are kept in the media cache and reused for the same
//! file, model and options in any project ([`crate::transcript_cache`]); the result lists those
//! items in `cached`.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use craft_asr::transcribe::{self as asr, Options, SpeechError, Transcriber};
use filmcraft_edit as edit;
use filmcraft_edit::transcript::{self as tx, CaptionRules, SeqWord};
use filmcraft_project::{CaptionFormat, CaptionTrack, ClipId, ItemId, ItemKind, Project, TrackId, Transcript};
use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, str_p, target_items_p, u64_p};
use crate::media_pool::mxf_layout;
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

fn spec(id: &'static str, label: &'static str, menu: &'static [&'static str], params: &'static str, enabled: Enabled, run: Run, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
}

/// Where downloaded speech models live (`<data dir>/models`).
pub fn models_dir() -> Option<std::path::PathBuf> {
    crate::autosave::default_data_dir().map(|d| d.join("models"))
}

/// Whether this build can transcribe with Whisper (feature `whisper`).
pub fn speech_available() -> bool {
    asr::available()
}

/// A recogniser's transcript as FilmCraft saves it. craft-asr's [`asr::Transcript`] has the same
/// fields and serialized form as [`Transcript`]; FilmCraft keeps its own type for the project file
/// and its FilmCraft-only lookups, and converts here, where a [`Transcriber`] hands one over.
pub fn from_asr(t: asr::Transcript) -> Transcript {
    use filmcraft_project::transcript::{Speaker, Word};
    Transcript {
        language: t.language,
        source: t.source,
        speakers: t.speakers.into_iter().map(|sp| Speaker { name: sp.name }).collect(),
        words: t.words.into_iter().map(|w| Word { text: w.text, start: w.start, end: w.end, speaker: w.speaker, confidence: w.confidence }).collect(),
    }
}

/// [`from_asr`] the other way: a saved transcript as a recogniser's, for a [`asr::FixedTranscriber`]
/// (tests, demos and agents that bring their own transcript).
pub fn to_asr(t: Transcript) -> asr::Transcript {
    asr::Transcript {
        language: t.language,
        source: t.source,
        speakers: t.speakers.into_iter().map(|sp| asr::Speaker { name: sp.name }).collect(),
        words: t.words.into_iter().map(|w| asr::Word { text: w.text, start: w.start, end: w.end, speaker: w.speaker, confidence: w.confidence }).collect(),
    }
}

/// The words of the active sequence's transcript. Clips of a subclip read the transcript of the
/// subclip's media item, where `transcript.generate` and `transcript.set` store it.
pub fn sequence_words(s: &Session) -> Vec<SeqWord> {
    match s.active_sequence() {
        Some(q) => tx::sequence_words(q, &s.project.transcripts, |item| media_item(s, item)),
        None => Vec::new(),
    }
}

fn has_transcript(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if sequence_words(s).is_empty() { Err("the sequence has no transcript (Transcribe first)".into()) } else { Ok(()) }
}

fn has_transcripts(s: &Session) -> std::result::Result<(), String> {
    if s.project.transcripts.is_empty() { Err("there are no transcripts".into()) } else { Ok(()) }
}

/// Why speech-to-text can't run in this build (no installed transcriber, built without `whisper`).
pub(crate) const NO_SPEECH: &str =
    "speech-to-text is not available in this build (built without the `whisper` feature); import a transcript with transcript.set instead";

/// `transcript.generate` can run: a host installed a transcriber or the build has speech-to-text
/// (#97: it reported enabled and then always failed).
pub(crate) fn can_transcribe(s: &Session) -> std::result::Result<(), String> {
    if s.transcriber.is_some() || speech_available() { Ok(()) } else { Err(NO_SPEECH.into()) }
}

/// `transcript.downloadModel` can run: built with `speech-download` (#98).
fn can_download(_: &Session) -> std::result::Result<(), String> {
    if cfg!(feature = "speech-download") {
        Ok(())
    } else {
        Err("model downloads are not available in this build (built without the `speech-download` feature)".into())
    }
}

/// The media item behind a project item (subclips resolve to their parent).
fn media_item(s: &Session, item: ItemId) -> Option<ItemId> {
    s.project.resolve_media(item).map(|(root, _, _)| root)
}

fn ids_p(p: &Value, k: &str) -> Option<Vec<ItemId>> {
    p.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(ItemId).collect())
}

/// Items to transcribe: `items` / `item`, else the Project panel selection, else the media of the
/// active sequence's enabled audio clips. Subclips resolve to their media; duplicates are removed.
fn targets(s: &Session, p: &Value) -> Vec<ItemId> {
    let media = |raw: Vec<ItemId>| {
        let mut out = Vec::new();
        for i in raw {
            if let Some(m) = media_item(s, i)
                && !out.contains(&m)
            {
                out.push(m);
            }
        }
        out
    };
    if let Some(asked) = ids_p(p, "items").or_else(|| u64_p(p, "item").map(|i| vec![ItemId(i)])).filter(|asked| !asked.is_empty()) {
        return media(asked);
    }
    // a selection with no media in it (the sequence, selected to open it) reads the open sequence, as no selection does
    let selected = media(s.state.project_selection.clone());
    if !selected.is_empty() {
        return selected;
    }
    s.active_sequence()
        .map(|q| media(q.audio_tracks.iter().flat_map(|t| t.items.iter()).filter(|it| it.enabled).map(|it| it.item).collect()))
        .unwrap_or_default()
}

/// The longest media item `transcript.generate` reads. 6 hours of mono 16 kHz audio is about
/// 1.4 GB here; while Whisper analyses it, the padded copy (about 1.4 GB), the power spectrum
/// (about 1.7 GB) and the mel spectrogram (about 0.7 GB) are alive too, so the peak is near 5 GB.
/// Those buffers are reserved fallibly, so a refusal is an error, but a system that
/// over-commits memory may not refuse.
const MAX_TRANSCRIBE_SECONDS: i64 = 6 * 3600;
/// How much audio is decoded at a time. The whole of a long recording in one read is over the
/// media layer's per-buffer limit (`MAX_AUDIO_BUFFER_BYTES`: a 70-minute stereo file at 16 kHz
/// already is), so it is read in pieces and downmixed as it goes.
const AUDIO_CHUNK_SECONDS: i64 = 300;
const MAX_AUDIO_CHUNK_BYTES: u64 = 64 * 1024 * 1024;

fn audio_chunk_frames(rate: i64, source_rate: u32, channels: u32) -> Option<i64> {
    audio_chunk_frames_with_usize_limit(rate, source_rate, channels, usize::MAX as u64)
}

fn audio_chunk_frames_with_usize_limit(rate: i64, source_rate: u32, channels: u32, usize_limit: u64) -> Option<i64> {
    if channels > filmcraft_media::MAX_AUDIO_CHANNELS {
        return None;
    }
    let channels = channels.max(1);
    let bytes_per_frame = u64::from(channels).saturating_mul(std::mem::size_of::<f32>() as u64);
    let max_frames = MAX_AUDIO_CHUNK_BYTES / bytes_per_frame;
    // Decoders may add two interpolation samples to the source window.
    let source_frame_budget = max_frames.checked_sub(2)?;
    let source_rate =
        if source_rate == 0 || source_rate > filmcraft_media::MAX_AUDIO_SAMPLE_RATE { filmcraft_media::MAX_AUDIO_SAMPLE_RATE } else { source_rate };
    let rate = u32::try_from(rate).ok()?;
    if rate == 0 {
        return None;
    }
    let source_limited = (u128::from(source_frame_budget) * u128::from(rate) / u128::from(source_rate)).min(i64::MAX as u128) as i64;
    let output_limited = i64::try_from(max_frames).unwrap_or(i64::MAX);
    // resample_source_frames checks `frames * source_rate + output_rate - 1` in usize.
    let arithmetic_limited = (u128::from(usize_limit).saturating_sub(u128::from(rate - 1)) / u128::from(source_rate)).min(i64::MAX as u128) as i64;
    let mut frames = AUDIO_CHUNK_SECONDS.saturating_mul(i64::from(rate)).min(output_limited).min(source_limited).min(arithmetic_limited);
    while frames > 0 {
        let source_frames = filmcraft_media::resample_source_frames(frames as usize, source_rate, rate).ok()?.saturating_add(2);
        if u64::try_from(source_frames).ok()?.saturating_mul(bytes_per_frame) <= MAX_AUDIO_CHUNK_BYTES {
            return Some(frames);
        }
        frames -= 1;
    }
    None
}

/// Which audio of the primary stream `transcript.generate` hears (`channel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    /// Every channel mixed down to mono (the default).
    Mix,
    /// One channel (0 = the first), for example the lavalier of a file that has a boom on another.
    One(usize),
}

fn channel_p(p: &Value) -> Result<Channel> {
    match p.get("channel") {
        None | Some(Value::Null) => Ok(Channel::Mix),
        Some(Value::String(v)) if v == "mix" => Ok(Channel::Mix),
        Some(v) => {
            // `try_from`: on a 32-bit target (wasm) a larger index must not wrap to a real channel.
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .map(Channel::One)
                .ok_or_else(|| bad("transcript.generate", "`channel` is a channel index (0 = the first) or \"mix\""))
        }
    }
}

/// Which part of each item `transcript.generate` transcribes.
#[derive(Clone, Copy, Debug)]
enum Span {
    /// The whole item.
    Whole,
    /// A media-time range (`range`), clamped to each item.
    Media(TimeRange),
    /// The active sequence's In to Out (`inOut`), mapped to the media of the clips inside it.
    InOut(TimeRange),
}

fn span_p(s: &Session, p: &Value) -> Result<Span> {
    let cmd = "transcript.generate";
    let range = p.get("range").filter(|v| !v.is_null());
    let in_out = bool_p(p, "inOut").unwrap_or(false);
    match (range, in_out) {
        (Some(_), true) => Err(bad(cmd, "pass `range` or `inOut`, not both")),
        (Some(r), false) => {
            let tick = |k: &str| r.get(k).and_then(Value::as_i64).map(Tick);
            let (Some(a), Some(b)) = (tick("start"), tick("end")) else {
                return Err(bad(cmd, "`range` needs `start` and `end` (media time, ticks)"));
            };
            if a < Tick::ZERO || b <= a {
                return Err(bad(cmd, "`range` must start at 0 or later and end after it starts"));
            }
            Ok(Span::Media(TimeRange::from_bounds(a, b)))
        }
        (None, true) => {
            let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
            if q.mark_in.is_none() && q.mark_out.is_none() {
                return Err(bad(cmd, "the sequence has no In or Out point"));
            }
            Ok(Span::InOut(crate::commands::in_out_range(s)?))
        }
        (None, false) => Ok(Span::Whole),
    }
}

/// The active sequence's clips that `transcript.generate` reads through In to Out: enabled audio
/// clips that play forward, as (media item, the clip's sequence range inside In to Out, the clip).
fn in_out_clips(s: &Session, seq: TimeRange) -> Vec<(ItemId, TimeRange, &filmcraft_project::TrackItem)> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    q.audio_tracks
        .iter()
        .flat_map(|t| t.items.iter())
        .filter(|it| it.enabled && !it.reverse && it.frame_hold.is_none() && it.speed > 0.0)
        .filter_map(|it| Some((media_item(s, it.item)?, it.range().intersect(&seq)?, it)))
        .collect()
}

/// Items to transcribe over `span`: `transcript.generate`'s, and so the ones `transcript.plan` plans.
fn span_targets(s: &Session, p: &Value, span: Span) -> Vec<ItemId> {
    let explicit = p.get("items").is_some() || p.get("item").is_some();
    match span {
        // In to Out reads the sequence, so without `items` it takes the media of the clips there
        // rather than the Project panel selection.
        Span::InOut(seq) if !explicit => {
            let mut v: Vec<ItemId> = Vec::new();
            for (m, _, _) in in_out_clips(s, seq) {
                if !v.contains(&m) {
                    v.push(m);
                }
            }
            v
        }
        _ => targets(s, p),
    }
}

/// Sorted, merged media ranges of `item` to transcribe for `span` (empty: nothing to transcribe).
fn media_ranges(s: &Session, item: ItemId, span: Span) -> Vec<TimeRange> {
    let Some(ItemKind::Media(m)) = s.project.item(item).map(|i| &i.kind) else { return Vec::new() };
    let whole = TimeRange::from_bounds(Tick::ZERO, m.duration());
    let mut out: Vec<TimeRange> = match span {
        Span::Whole => vec![whole],
        Span::Media(r) => r.intersect(&whole).into_iter().collect(),
        Span::InOut(seq) => in_out_clips(s, seq)
            .into_iter()
            .filter(|(media, _, _)| *media == item)
            .filter_map(|(_, r, it)| {
                let to_media = |t: Tick| it.source_in + Tick(((t - it.start).0 as f64 * it.speed).round() as i64);
                TimeRange::from_bounds(to_media(r.start), to_media(r.end())).intersect(&whole)
            })
            .collect(),
    };
    out.sort_by_key(|r| r.start);
    let mut merged: Vec<TimeRange> = Vec::new();
    for r in out {
        match merged.last_mut() {
            Some(last) if r.start <= last.end() => *last = TimeRange::from_bounds(last.start, last.end().max(r.end())),
            _ => merged.push(r),
        }
    }
    merged
}

/// The mono signal of `channel` from a decoded buffer (None: no such channel).
fn pick_channel(channels: &[Vec<f32>], channel: Channel) -> Option<Vec<f32>> {
    match channel {
        Channel::Mix => Some(asr::downmix(channels)),
        Channel::One(i) => channels.get(i).cloned(),
    }
}

/// An item's audio source, checked before the recogniser is loaded: what [`read_audio`] reads.
struct AudioSource {
    name: String,
    src: filmcraft_media::SharedSource,
    /// Output frames per read.
    chunk: i64,
    /// Identity of the file that supplies this source's audio (proxy when selected).
    identity: String,
}

/// Puts back a deferral flagged before this read: it is not this read's, and whoever set it still
/// has to retry.
pub(crate) struct KeepEarlierDeferral(pub bool);

impl Drop for KeepEarlierDeferral {
    fn drop(&mut self) {
        if self.0 {
            filmcraft_media::pending::mark();
        }
    }
}

/// Whether a media request since the last check was deferred while the host was still fetching
/// the file's bytes (the web build). The flag stays set, so the caller still retries.
fn still_loading() -> bool {
    let deferred = filmcraft_media::pending::take();
    if deferred {
        filmcraft_media::pending::mark();
    }
    deferred
}

/// The source of an item's audio for `channel`: `Ok(None)` when it has no audio, `Err` when its
/// audio cannot be read (offline, still loading, an unusable format, no such channel, or `ranges`
/// together longer than [`MAX_TRANSCRIBE_SECONDS`]). Only the file's own audio is returned, never
/// the offline slate's silence or a deferred read, so whatever is transcribed from it may be cached.
///
/// One channel is read from the original media, never a proxy: a proxy may carry fewer channels
/// (a stereo proxy of a six-channel recording), so its channel `n` is not the original's. A file
/// whose picture alone fails to decode is still read. The mix reads the source the monitors play.
fn audio_source(s: &Session, item: ItemId, channel: Channel, ranges: &[TimeRange]) -> std::result::Result<Option<AudioSource>, String> {
    let Some(project_item) = s.project.item(item) else { return Ok(None) };
    let ItemKind::Media(m) = &project_item.kind else { return Ok(None) };
    let name = project_item.name.clone();
    let original_unreadable = || format!("{name}: the original media can't be read, and one channel is read from the original, not a proxy");
    if m.offline {
        return Err(match channel {
            Channel::Mix => format!("{name}: media is offline"),
            Channel::One(_) => original_unreadable(),
        });
    }
    let _earlier = KeepEarlierDeferral(filmcraft_media::pending::take());
    let src = match channel {
        Channel::Mix => s.source(item),
        Channel::One(_) => {
            let src = s.media.full_res_source(&s.project, item, &*s.services);
            match s.media.offline_status(item) {
                None => src,
                // "Unreadable" is also recorded when only the picture fails to decode, and the
                // pool's source still reads the file's audio then. So open the original again:
                // if it opens, read its audio; if not, the pool's source is the silent slate.
                Some(st) if st.reason == filmcraft_render::offline::OfflineReason::Unreadable => {
                    let filmcraft_project::MediaRef::File { path } = &m.media else { return Err(original_unreadable()) };
                    let fresh = s.media.follow(path).ok().and_then(|file| s.media.open_media_file(m, &file, &name, &*s.services).ok());
                    Some(fresh.ok_or_else(original_unreadable)?)
                }
                Some(_) => return Err(original_unreadable()),
            }
        }
    };
    if still_loading() {
        return Err(format!("{name}: media is still loading"));
    }
    let Some(src) = src else { return Ok(None) };
    // The recorded status may belong to the missing original even when resolve selected a live
    // proxy. Only the resolved source tells us whether this read would return the silent slate.
    if src.is_offline_slate() {
        let detail = s.media.offline_status(item).map_or_else(|| "offline fallback source".to_string(), |offline| offline.error);
        return Err(format!("{name}: media is offline: {detail}"));
    }
    if !src.info().has_audio() {
        return Ok(None);
    }
    let rate = i64::from(asr::SAMPLE_RATE);
    let len = ranges.iter().map(|r| (r.end().to_units_floor(rate) - r.start.to_units_floor(rate).max(0)).max(0)).fold(0i64, i64::saturating_add);
    if len > MAX_TRANSCRIBE_SECONDS.saturating_mul(rate) {
        return Err(format!("{name}: longer than {} hours, too long to transcribe in one go", MAX_TRANSCRIBE_SECONDS / 3600));
    }
    let audio_info = src.audio_info();
    // MXF transcription numbers channels across the recorded tracks in file order.
    let layout = mxf_layout(src.info());
    let channels = if !layout.is_empty() { layout.iter().copied().fold(0u32, u32::saturating_add) } else { audio_info.map_or(1, |audio| audio.channels) };
    if let Channel::One(i) = channel
        && i >= channels as usize
    {
        return Err(no_such_channel(&name, channels as usize));
    }
    // A proxy may supply streams with different rates. Bound the whole multi-track read.
    let source_rate = if !layout.is_empty() {
        filmcraft_media::MAX_AUDIO_SAMPLE_RATE
    } else {
        audio_info.map_or(filmcraft_media::MAX_AUDIO_SAMPLE_RATE, |audio| audio.sample_rate)
    };
    let chunk =
        audio_chunk_frames(rate, source_rate, channels).ok_or_else(|| format!("{name}: invalid audio format ({source_rate} Hz, {channels} channels)"))?;
    // The source can be a proxy, and its audio may itself come from the original when the proxy
    // has fewer channels. Use the pool's resolved audio path for every channel selection.
    let path = s.media.audio_source_path(&s.project, item, &*s.services);
    let identity = path.map_or_else(
        || format!("item:{}", item.0),
        |path| {
            let meta = std::fs::metadata(&path).ok();
            let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
            let modified =
                meta.and_then(|m| m.modified().ok()).and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |time| time.as_nanos());
            format!("{path}|{size}|{modified}")
        },
    );
    Ok(Some(AudioSource { name, src, chunk, identity }))
}

#[cfg(test)]
pub(crate) fn test_audio_source_identity(s: &Session, item: ItemId) -> std::result::Result<Option<String>, String> {
    let ranges = media_ranges(s, item, Span::Whole);
    audio_source(s, item, Channel::Mix, &ranges).map(|source| source.map(|source| source.identity))
}

fn no_such_channel(name: &str, n: usize) -> String {
    format!("{name} has {n} audio channel{} (channels count from 0)", if n == 1 { "" } else { "s" })
}

/// Mono 16 kHz audio of `channel` over the media range `range` of a checked source, read in
/// pieces, and the media time of its first sample. `Err` when a read fails or was deferred.
fn read_audio(a: &AudioSource, range: TimeRange, channel: Channel, stop: &dyn Fn() -> bool) -> std::result::Result<(Vec<f32>, Tick), RangeError> {
    let AudioSource { name, src, chunk, .. } = a;
    let chunk = *chunk;
    let sr = asr::SAMPLE_RATE;
    let rate = i64::from(sr);
    let first = range.start.to_units_floor(rate).max(0);
    let end = range.end().to_units_floor(rate).max(first);
    let _earlier = KeepEarlierDeferral(filmcraft_media::pending::take());
    let mut out: Vec<f32> = Vec::new();
    out.try_reserve_exact(usize::try_from(end - first).unwrap_or(0)).map_err(|e| RangeError::Read(format!("{name}: not enough memory for its audio ({e})")))?;
    let layout = mxf_layout(src.info());
    let mut start = first;
    while start < end {
        if stop() {
            return Err(RangeError::Stopped);
        }
        let frames = usize::try_from(chunk.min(end - start)).unwrap_or(0);
        if frames == 0 {
            break;
        }
        let failed = |e| RangeError::Read(format!("{name}: cannot read its audio: {e}"));
        let mut buf = src.audio(start, frames, sr).map_err(failed)?;
        for stream in 1..layout.len() {
            if stop() {
                return Err(RangeError::Stopped);
            }
            match src.audio_stream(stream, start, frames, sr) {
                Ok(next) => buf.channels.extend(next.channels),
                // a one-stream proxy standing in for a missing original: mix what it has
                Err(filmcraft_media::MediaError::NoStream(_)) => break,
                Err(e) => return Err(failed(e)),
            }
        }
        out.extend(pick_channel(&buf.channels, channel).ok_or_else(|| RangeError::Read(no_such_channel(name, buf.channels.len())))?);
        start = start.saturating_add(chunk);
    }
    if stop() {
        return Err(RangeError::Stopped);
    }
    // A read made while the host was still fetching the bytes may be incomplete.
    if still_loading() {
        return Err(RangeError::Read(format!("{name}: media is still loading")));
    }
    Ok((out, Tick::from_units(first, rate)))
}

fn speech_err(e: SpeechError) -> EngineError {
    EngineError::Other(e.to_string())
}

/// A load error in words the person can act on.
fn load_err(e: SpeechError) -> String {
    match e {
        SpeechError::NotInstalled(id) => {
            format!("the speech model `{id}` is not downloaded: Transcribe in the Text panel offers to download it, or run transcript.downloadModel")
        }
        e => e.to_string(),
    }
}

/// Where the recogniser comes from: a host's, installed in the session, or a catalogue model that
/// is loaded where the work runs (the job's thread for a background transcription: loading
/// Whisper takes a while and must not hold up the editor).
enum TranscriberSource {
    Installed(Arc<dyn Transcriber>),
    Model { dir: std::path::PathBuf, id: String },
}

impl TranscriberSource {
    fn load(self) -> std::result::Result<Arc<dyn Transcriber>, String> {
        match self {
            TranscriberSource::Installed(t) => Ok(t),
            TranscriberSource::Model { dir, id } => asr::load(&dir, &id).map_err(|e| load_error(&dir, e)),
        }
    }
}

/// The id of the model `transcript.generate` uses: the installed transcriber's, else the named
/// catalogue model (checked, not loaded).
fn model_id(s: &Session, p: &Value) -> Result<String> {
    if let Some(t) = &s.transcriber {
        return Ok(t.id());
    }
    // Settings ▸ Media Analysis & Transcription ▸ Speech model
    let model = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model);
    if asr::models::find(model).is_none() {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    }
    Ok(model.to_string())
}

/// The recogniser for `model` (from [`model_id`]): the installed one, else the catalogue model, checked here (a build
/// without speech-to-text or a model that isn't downloaded fails at once) but not loaded yet.
fn transcriber(s: &Session, model: &str) -> Result<TranscriberSource> {
    if let Some(t) = &s.transcriber {
        return Ok(TranscriberSource::Installed(t.clone()));
    }
    let Some(info) = asr::models::find(model) else {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    };
    if !asr::available() {
        return Err(EngineError::Other(NO_SPEECH.into()));
    }
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    // by size only, following links as loading does: loading checks every file's SHA-256 in the job
    if !files_at_size(&dir, info) {
        return Err(EngineError::Other(load_err(SpeechError::NotInstalled(model.into()))));
    }
    Ok(TranscriberSource::Model { dir, id: model.to_string() })
}

/// Catalogue models whose files all had the right size but failed their checksums when loaded:
/// a damaged file. The size check Transcribe makes before offering the download
/// ([`model_status`]) counts them as missing, so the download notice comes up and the download replaces
/// the damaged file. A finished download or a removal clears the mark.
static DAMAGED: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// Marks or clears model `id` as damaged. A change bumps [`models_generation`], so an open
/// Settings page shows the model as incomplete (or complete again) at once.
pub(crate) fn set_damaged(id: &'static str, damaged: bool) {
    let mut list = DAMAGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = list.contains(&id) != damaged;
    list.retain(|d| *d != id);
    if damaged {
        list.push(id);
    }
    drop(list);
    if changed {
        models_changed();
    }
}

/// After `transcript.removeModel` tried to delete model `m` from `dir`: the models on disk may
/// have changed, even after a partial failure. The damage mark goes unless every file is still
/// there by size, as when the removal failed before deleting anything; then the next Transcribe
/// still offers the repair download.
pub(crate) fn removal_done(dir: &std::path::Path, m: &'static asr::models::ModelInfo, removed: bool) {
    models_changed();
    if removed || !crate::speech_models::present(dir, m).1 {
        set_damaged(m.id, false);
    }
}

pub(crate) fn damaged(id: &str) -> bool {
    DAMAGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&id)
}

/// Why a catalogue model in `dir` could not be loaded. Every file there by size but the model
/// still not installed means a checksum failed: the model is marked damaged (see [`DAMAGED`]).
pub(crate) fn load_error(dir: &std::path::Path, e: SpeechError) -> String {
    let SpeechError::NotInstalled(id) = e else { return e.to_string() };
    // every file at its size, following links as loading does: a linked file that fails its checksum
    // is damaged too, or Transcribe ([`model_ready`]) would count it ready and never offer the download
    if let Some(m) = asr::models::find(&id).filter(|m| files_at_size(dir, m)) {
        set_damaged(m.id, true);
        return format!(
            "a file of the speech model `{id}` is damaged (its checksum does not match): Transcribe again to download it again, or run transcript.downloadModel"
        );
    }
    load_err(SpeechError::NotInstalled(id))
}

/// The media cache folder transcripts are kept in, when Settings ▸ Media Analysis &
/// Transcription ▸ Cache analysis results for re-use is "In the Media Cache" (None: "In the
/// project", or no media cache in this session).
fn transcript_cache(s: &Session) -> Option<std::path::PathBuf> {
    (s.prefs.media_analysis.cache_results == "mediaCache").then(|| s.media_cache_dir()).flatten()
}

/// The identity of `item`'s file as it is now, if it is the one recorded on the item. The record
/// is made when the file is imported, linked or reopened after a change (`media_watch`), when the
/// media pool opens the source the audio is decoded from; a file that changed since then would be
/// transcribed from the source of the old file. None also for items without a readable file
/// (generators, offline or missing media) and items from older projects, which have no record.
fn current_identity(s: &Session, item: ItemId) -> Option<filmcraft_project::MediaIdentity> {
    let ItemKind::Media(m) = &s.project.item(item)?.kind else { return None };
    let filmcraft_project::MediaRef::File { path } = &m.media else { return None };
    if m.offline {
        return None;
    }
    let file = s.media.follow(path).ok()?;
    let identity = crate::relink::identity_of(&*s.services, &file).ok()?;
    (m.identity == Some(identity)).then_some(identity)
}

/// Whether the active audio source can use the original file's transcript cache. An attached
/// proxy can have different audio, so neither reuse nor populate that cache while proxies are on
/// and a proxy is read. A stale proxy is not read: the mix reads the original again, so the cache
/// holds for it too.
fn may_use_cache(s: &Session, item: ItemId) -> bool {
    !(s.media.use_proxies() && s.project.item(item).and_then(|it| it.as_media()).is_some_and(|m| m.proxy.is_some() && !m.proxy_is_stale()))
}

/// The MXF audio layout a transcript depends on: the channels of each track, or of the one stream
/// that reads every track to its own end. Empty for other files, and for the combined stream of an
/// older project, which keeps the key it had.
fn cached_mxf_channels(info: &filmcraft_media::MediaInfo) -> Vec<u32> {
    match info.audio_streams.as_slice() {
        [all] if filmcraft_codecs::mxf::reads_all_tracks(info) => vec![all.channels],
        _ => mxf_layout(info),
    }
}

/// What a cached transcript of `item` must match: the file's identity ([`current_identity`]), the
/// item's duration, the model and the options.
fn cache_key(s: &Session, item: ItemId, model: &str, opts: &Options) -> Option<crate::transcript_cache::Key> {
    let identity = current_identity(s, item)?;
    let ItemKind::Media(m) = &s.project.item(item)?.kind else { return None };
    Some(crate::transcript_cache::Key {
        identity,
        // an empty container: described by a timeline document while the file was missing
        mxf_channels: if m.info.container.starts_with("MXF ") || m.info.container.is_empty() {
            cached_mxf_channels(s.source(item)?.info())
        } else {
            Vec::new()
        },
        duration: m.duration().0,
        model: model.to_string(),
        language: opts.language.clone(),
        diarize: opts.diarize,
        max_speakers: if opts.diarize { opts.max_speakers } else { 0 },
    })
}

fn options(s: &Session, p: &Value) -> Options {
    let ma = &s.prefs.media_analysis;
    let default_language = if ma.language_auto_detect { None } else { Some(ma.default_language.clone()) };
    Options {
        language: match str_p(p, "language") {
            Some(language) => Some(language).filter(|language| !language.is_empty() && *language != "auto").map(str::to_string),
            None => default_language,
        },
        diarize: bool_p(p, "diarize").unwrap_or(ma.speaker_labeling != "off"),
        max_speakers: u64_p(p, "maxSpeakers").map(|n| n.clamp(1, 32) as usize).unwrap_or(Options::default().max_speakers),
    }
}

fn available_memory(s: &Session) -> Option<u64> {
    available_memory_with(s.memory_probe, u64::from(s.prefs.memory.ram_reserved_gb).saturating_mul(1 << 30))
}

fn available_memory_with(probe: Option<fn() -> Option<u64>>, reserved: u64) -> Option<u64> {
    let free = (probe?)()?;
    Some(free.saturating_sub(reserved))
}

/// Largest whole-second part whose additional estimate fits current memory. The speech model is
/// already loaded during recognition, so it is removed from the estimate before comparing.
fn part_seconds_that_fit(available: u64, model: &str, max_seconds: u64) -> u64 {
    let rate = u64::from(asr::SAMPLE_RATE);
    let baseline = crate::transcript_long::need_bytes(0, model);
    let mut low = 0;
    let mut high = max_seconds;
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let need = crate::transcript_long::need_bytes(middle.saturating_mul(rate), model).saturating_sub(baseline);
        if need <= available {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

fn additional_transcription_need(samples: u64, model: &str) -> u64 {
    // Keep the existing estimate; the 30-minute sample measured about 7.4% conservative, not a guarantee.
    crate::transcript_long::need_bytes(samples, model).saturating_sub(crate::transcript_long::need_bytes(0, model))
}

fn memory_shortage_message(available: u64, needed: u64, completed_saved: bool) -> String {
    let checkpoint = if completed_saved {
        "Completed segments were saved for resume."
    } else {
        "No completed segments were checkpointed; the incomplete transcript was not applied."
    };
    format!(
        "Available memory ({available} bytes) is below the estimated remaining transcription need ({needed} bytes). {checkpoint} Free memory and retry with shorter segments."
    )
}

fn requested_part_seconds(p: &Value, command: &str) -> Result<u64> {
    match p.get("partSeconds") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .filter(|seconds| matches!(*seconds, 0 | crate::transcript_long::PART_SECONDS))
            .ok_or_else(|| bad(command, format!("`partSeconds` must be 0 (automatic) or {}", crate::transcript_long::PART_SECONDS))),
    }
}

fn store_key(source: &AudioSource, model: &str, opts: &Options, range: TimeRange, channel: Channel) -> String {
    let language = opts.language.as_deref().unwrap_or("");
    let speakers = if opts.diarize { format!("d{}", opts.max_speakers) } else { "-".into() };
    let channel = match channel {
        Channel::Mix => "mix".to_string(),
        Channel::One(index) => format!("channel-{index}"),
    };
    let layout = cached_mxf_channels(source.src.info());
    let channel = if layout.is_empty() { channel } else { format!("{channel}-mxf-{layout:?}") };
    crate::transcript_long::key(&[&source.identity, model, language, &speakers, &channel, &range.start.0.to_string(), &range.end().0.to_string()])
}

fn plan_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let channel = channel_p(p)?;
    let span = span_p(s, p)?;
    let model = model_id(s, p)?;
    let opts = options(s, p);
    let part_seconds = requested_part_seconds(p, "transcript.plan")?;
    let available = available_memory(s);
    let store_instance = crate::transcript_long::new_instance_id();
    let items = span_targets(s, p, span);
    let selected_item_count = items.len();
    let mut reports = Vec::new();
    let mut errors = Vec::new();
    let mut longest: Option<(f64, Value)> = None;
    for item in items {
        let ranges = media_ranges(s, item, span);
        let source = match audio_source(s, item, channel, &ranges) {
            Ok(Some(source)) => source,
            Ok(None) => continue,
            Err(reason) => {
                errors.push(json!({"item": item.0, "reason": reason}));
                continue;
            }
        };
        for range in ranges {
            let plan = plan_range(
                &source,
                &model,
                &opts,
                range,
                channel,
                RangePlanOptions {
                    available,
                    part_seconds,
                    resume_storage_allowed: s.prefs.media_analysis.cache_results == "mediaCache",
                    model_loaded: s.transcriber.is_some(),
                    store_instance: store_instance.clone(),
                },
            )
            .1;
            let report = json!({
                "item": item.0, "durationSeconds": plan.duration_seconds, "needBytes": plan.need_bytes,
                "availableBytes": plan.available_bytes, "partSeconds": plan.part_seconds, "parts": plan.parts,
                "recommended": plan.recommended.name(), "reasonCode": plan.reason,
                "resume": plan.resume.map(|(done,total)| json!({"doneSeconds": done, "totalSeconds": total})),
                "askUser": plan.ask_user, "model": model
            });
            if longest.as_ref().is_none_or(|(duration, _)| plan.duration_seconds > *duration) {
                longest = Some((plan.duration_seconds, report.clone()));
            }
            reports.push(report);
        }
    }
    let mut out = longest.map_or_else(|| json!({"askUser": false}), |(_, report)| report);
    if let Some(object) = out.as_object_mut() {
        object.insert("items".into(), json!(reports));
        object.insert("errors".into(), json!(errors));
        object.insert("selectedItemCount".into(), json!(selected_item_count));
    }
    Ok(out)
}

/// Why one range of a clip was not transcribed.
enum RangeError {
    /// Its audio could not be read: the clip is left out, and the others go on.
    Read(String),
    Speech(SpeechError),
    Memory(String),
    /// Cancel was pressed.
    Stopped,
}

/// One range's transcript, and the time its words count from (zero when they are already media times).
fn transcribe_range(
    w: &TranscribeWork,
    part: &RangeWork,
    t: &dyn Transcriber,
    opts: &Options,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(f32, &str) -> bool,
) -> std::result::Result<(Transcript, Tick), RangeError> {
    match part.mode {
        crate::transcript_long::Mode::Segmented => Ok((transcribe_in_parts(w, part, t, opts, stop, progress)?, Tick::ZERO)),
        crate::transcript_long::Mode::Whole => {
            let samples = u64::try_from(
                part.range.end().to_units_floor(i64::from(asr::SAMPLE_RATE)).max(0) - part.range.start.to_units_floor(i64::from(asr::SAMPLE_RATE)).max(0),
            )
            .unwrap_or(0);
            if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes) {
                let needed = additional_transcription_need(samples, &w.model);
                if needed > available {
                    return Ok((transcribe_in_parts(w, part, t, opts, stop, progress)?, Tick::ZERO));
                }
            }
            let (audio, offset) = read_audio(&w.source, part.range, w.channel, stop)?;
            let needed = additional_transcription_need(audio.len() as u64, &w.model);
            let resident_audio = (audio.len() as u64).saturating_mul(4);
            let remaining = needed.saturating_sub(resident_audio);
            if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes)
                && remaining > available
            {
                drop(audio);
                let transcript = transcribe_in_parts(w, part, t, opts, stop, progress)?;
                return Ok((transcript, Tick::ZERO));
            }
            let mut last_sample = web_time::Instant::now();
            let mut shortage = None;
            let mut monitor = |fraction: f32, what: &str| {
                if last_sample.elapsed() >= std::time::Duration::from_secs(1) {
                    last_sample = web_time::Instant::now();
                    if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes) {
                        let estimate = (remaining as f64 * (1.0 - f64::from(fraction).clamp(0.0, 1.0))).ceil() as u64;
                        if estimate > available {
                            shortage = Some((available, estimate));
                            return false;
                        }
                    }
                }
                progress(fraction, what)
            };
            let recognized = t.transcribe(&audio, opts, &mut monitor);
            drop(monitor);
            if shortage.is_some() {
                drop(audio);
                let transcript = transcribe_in_parts(w, part, t, opts, stop, progress)?;
                return Ok((transcript, Tick::ZERO));
            }
            Ok((from_asr(recognized.map_err(RangeError::Speech)?), offset))
        }
    }
}

/// Transcribe a long range a part at a time, saving each finished part, so a run that stops (Cancel, an error, the app
/// closing) continues from there next time.
fn transcribe_in_parts(
    w: &TranscribeWork,
    work: &RangeWork,
    transcriber: &dyn Transcriber,
    opts: &Options,
    stop: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(f32, &str) -> bool,
) -> std::result::Result<Transcript, RangeError> {
    use crate::transcript_long::{CUT_SEARCH_SECONDS, cut_point, merge_part};
    let rate = u64::from(asr::SAMPLE_RATE);
    let ticks_per_sample = TICKS_PER_SECOND / i64::from(asr::SAMPLE_RATE);
    let first_sample = u64::try_from(work.range.start.to_units_floor(i64::from(asr::SAMPLE_RATE)).max(0)).unwrap_or(0);
    let last_sample = u64::try_from(work.range.end().to_units_floor(i64::from(asr::SAMPLE_RATE)).max(0)).unwrap_or(first_sample);
    let total = last_sample.saturating_sub(first_sample);
    let store = work.store.as_ref();
    let (mut all, mut start, mut language) = match store.and_then(|store| store.load(total)) {
        Some(resumed) => (resumed.transcript, resumed.next_start, resumed.language),
        None => (Transcript::default(), 0, String::new()),
    };
    let mut completed_saved = start > 0;
    let mut checkpoint_writable = true;
    let max_part = work.part_seconds.saturating_mul(rate).max(1);
    let fraction = |samples: f64| (samples / total.max(1) as f64) as f32;
    while start < total {
        progress(fraction(start as f64), "reading the audio");
        let max_span = total.saturating_sub(start).min(max_part);
        let span = if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes) {
            let fitted_seconds = part_seconds_that_fit(available, &w.model, max_span.div_ceil(rate));
            if fitted_seconds == 0 {
                let exact_need = additional_transcription_need(max_span, &w.model);
                if max_span < rate && exact_need <= available {
                    max_span
                } else {
                    return Err(RangeError::Memory(memory_shortage_message(available, exact_need, completed_saved)));
                }
            } else {
                max_span.min(fitted_seconds.saturating_mul(rate))
            }
        } else {
            max_span
        };
        let absolute_start = first_sample.saturating_add(start);
        let absolute_end = absolute_start.saturating_add(span);
        let read_range = TimeRange::from_bounds(
            Tick(i64::try_from(absolute_start).unwrap_or(i64::MAX).saturating_mul(ticks_per_sample)),
            Tick(i64::try_from(absolute_end).unwrap_or(i64::MAX).saturating_mul(ticks_per_sample)),
        );
        let audio = read_audio(&w.source, read_range, w.channel, stop)?.0;
        let cut = if start.saturating_add(span) < total && span > CUT_SEARCH_SECONDS.saturating_mul(rate) { cut_point(&audio) } else { audio.len() };
        let piece = audio.get(..cut).unwrap_or(&audio);
        let mut options = opts.clone();
        if options.language.is_none() && !language.is_empty() {
            options.language = Some(language.clone());
        }
        // The recogniser reports a fraction of this part. Sample OS memory at most once a second,
        // Windows counters showed available memory falling by about 1 GB within one second.
        let peak = additional_transcription_need(piece.len() as u64, &w.model);
        let already_resident = (piece.len() as u64).saturating_mul(4);
        let remaining = peak.saturating_sub(already_resident);
        if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes)
            && remaining > available
        {
            return Err(RangeError::Memory(memory_shortage_message(available, remaining, completed_saved)));
        }
        let mut last_sample = web_time::Instant::now();
        let mut shortage = None;
        let mut part_progress = |f: f32, what: &str| {
            let f = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
            if last_sample.elapsed() >= std::time::Duration::from_secs(1) {
                last_sample = web_time::Instant::now();
                if let Some(available) = available_memory_with(w.memory_probe, w.reserved_bytes) {
                    let estimate = (remaining as f64 * (1.0 - f64::from(f))).ceil() as u64;
                    if estimate > available {
                        shortage = Some(memory_shortage_message(available, estimate, completed_saved));
                        return false;
                    }
                }
            }
            progress(fraction(start as f64 + f64::from(f) * piece.len() as f64), what)
        };
        let recognized = transcriber.transcribe(piece, &options, &mut part_progress);
        drop(part_progress);
        if let Some(message) = shortage {
            return Err(RangeError::Memory(message));
        }
        let transcript = from_asr(recognized.map_err(RangeError::Speech)?);
        if language.is_empty() {
            language = transcript.language.clone();
        }
        let consumed = u64::try_from(cut).unwrap_or(0).max(1);
        let end = start.saturating_add(consumed).min(total);
        let mut shifted = Transcript::default();
        merge_part(&mut shifted, transcript, absolute_start);
        if checkpoint_writable && let Some(store) = store {
            match store.save_part(total, &language, start, end, &shifted) {
                Ok(()) => completed_saved = true,
                Err(error) => {
                    checkpoint_writable = false;
                    log::warn!("transcript.generate: cannot save part for resuming; later parts will not be checkpointed: {error}");
                }
            }
        }
        merge_part(&mut all, shifted, 0);
        start = end;
    }
    if all.language.is_empty() {
        all.language = language;
    }
    Ok(all)
}

/// What [`plan_range`] needs besides the range: the memory available, the requested part length,
/// and whether resume data may be written to the application data directory.
struct RangePlanOptions {
    available: Option<u64>,
    part_seconds: u64,
    resume_storage_allowed: bool,
    model_loaded: bool,
    store_instance: String,
}

/// The saved parts of `range` (a long recording's unfinished run) and how to transcribe it.
fn plan_range(
    source: &AudioSource,
    model: &str,
    opts: &Options,
    range: TimeRange,
    channel: Channel,
    options: RangePlanOptions,
) -> (Option<crate::transcript_long::Store>, crate::transcript_long::Plan) {
    let rate = i64::from(asr::SAMPLE_RATE);
    let start = range.start.to_units_floor(rate).max(0);
    let end = range.end().to_units_floor(rate).max(start);
    let samples = u64::try_from(end.saturating_sub(start)).unwrap_or(0);
    // Resume transcripts use the same storage choice as reusable analysis results: when the user
    // chose "In the project", do not write transcript text to the application data directory.
    let store = options
        .resume_storage_allowed
        .then(|| crate::transcript_long::Store::open(&store_key(source, model, opts, range, channel), &options.store_instance))
        .flatten();
    let resumed = store.as_ref().and_then(|store| store.done_samples(samples));
    let plan = crate::transcript_long::plan_with_model_loaded(samples, model, options.available, resumed, options.part_seconds, options.model_loaded);
    (store, plan)
}

fn generate(s: &mut Session, p: &Value) -> Result<Value> {
    let channel = channel_p(p)?;
    let span = span_p(s, p)?;
    let requested_part_seconds = requested_part_seconds(p, "transcript.generate")?;
    let requested_mode = match str_p(p, "mode") {
        None | Some("auto") => None,
        Some(mode) => Some(crate::transcript_long::Mode::parse(mode).ok_or_else(|| bad("transcript.generate", "`mode` is auto, whole or segmented"))?),
    };
    let available = available_memory(s);
    let memory_probe = s.memory_probe;
    let reserved_bytes = u64::from(s.prefs.memory.ram_reserved_gb).saturating_mul(1 << 30);
    crate::transcript_long::cleanup_old();
    let merge = bool_p(p, "merge").unwrap_or(false);
    let items = span_targets(s, p, span);
    if items.is_empty() {
        return Err(bad("transcript.generate", "nothing to transcribe (pass `items`, select clips, or open a sequence with audio)"));
    }
    let model = model_id(s, p)?;
    let model_loaded = s.transcriber.is_some();
    let store_instance = crate::transcript_long::new_instance_id();
    // Settings ▸ Media Analysis & Transcription: language (or auto-detect) and speaker labelling
    let opts = options(s, p);
    // Only a whole-item mix that replaces the transcript is the file's transcript; a channel, a
    // range or a merge neither reuses the media cache nor stores in it.
    let whole = matches!(span, Span::Whole) && !merge;
    let cache = transcript_cache(s).filter(|_| whole && channel == Channel::Mix);
    let none_msg =
        if matches!(span, Span::Whole) { "none of the clips has audio to transcribe" } else { "none of the clips has audio in the range to transcribe" };
    let mut work = Vec::new();
    // reused from the cache: no recogniser and no job for these
    let mut done: Vec<Recognised> = Vec::new();
    let mut done_bases = Vec::new();
    let mut skipped = Vec::new();
    let mut cached = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for item in items {
        let ranges = media_ranges(s, item, span);
        let key = cache.as_ref().filter(|_| may_use_cache(s, item)).and_then(|_| cache_key(s, item, &model, &opts));
        if let (Some(dir), Some(key)) = (&cache, &key)
            && let Some(tr) = crate::transcript_cache::load(dir, key)
        {
            cached.push(item.0);
            done_bases.push((item, basis(s, item)));
            done.push(Recognised { item, transcript: tr, stores: Vec::new() });
            continue;
        }
        if ranges.is_empty() {
            skipped.push(item.0);
            continue;
        }
        // Checked here, before any recogniser is loaded or job started; the audio itself is read
        // where the work runs. `audio_source` and `read_audio` refuse the offline slate's silence
        // and reads the host deferred (the web build), so what is transcribed is the file's own
        // audio and the cache may take it.
        let source = match audio_source(s, item, channel, &ranges) {
            Ok(Some(source)) => source,
            Ok(None) => {
                skipped.push(item.0);
                continue;
            }
            Err(e) => {
                log::warn!("transcript.generate: {e}");
                skipped.push(item.0);
                unreadable.push(e);
                continue;
            }
        };
        let basis = basis(s, item);
        // With `merge` the words outside the transcribed ranges stay; without it the result replaces the
        // transcript. The transcript it starts from is the one the basis records, so a change meanwhile keeps
        // the result out.
        let base = if merge { s.project.transcripts.get(&item).map(|t| (**t).clone()) } else { None };
        let ranges = ranges
            .into_iter()
            .map(|range| {
                let (store, plan) = plan_range(
                    &source,
                    &model,
                    &opts,
                    range,
                    channel,
                    RangePlanOptions {
                        available,
                        part_seconds: requested_part_seconds,
                        resume_storage_allowed: s.prefs.media_analysis.cache_results == "mediaCache",
                        model_loaded,
                        store_instance: store_instance.clone(),
                    },
                );
                RangeWork { range, mode: requested_mode.unwrap_or(plan.recommended), part_seconds: plan.part_seconds, store }
            })
            .collect();
        work.push(TranscribeWork { item, source, ranges, channel, whole, base, basis, key, memory_probe, reserved_bytes, model: model.clone() });
    }
    // say why a clip with audio could not be read, not that there was no audio
    let nothing = |unreadable: &[String]| EngineError::Other(unreadable.first().map_or(none_msg, String::as_str).to_string());
    if work.is_empty() && done.is_empty() {
        return Err(nothing(&unreadable));
    }
    let item_ranges: Vec<(ItemId, Vec<TimeRange>)> = work.iter().map(|w| (w.item, w.ranges.iter().map(|r| r.range).collect())).collect();
    let report = |done: &[Recognised]| -> Vec<Value> {
        done.iter()
            .map(|Recognised { item: i, transcript: t, .. }| {
                let mut v = json!({"item": i.0, "words": t.words.len(), "speakers": t.speakers.len(), "language": t.language, "source": t.source});
                if !matches!(span, Span::Whole)
                    && let Some((_, ranges)) = item_ranges.iter().find(|(x, _)| x == i)
                {
                    v["ranges"] = ranges.iter().map(|r| range_json(*r)).collect();
                }
                v
            })
            .collect()
    };
    // everything came from the cache: nothing to recognise, so no model and no job
    if work.is_empty() {
        let items = report(&done);
        apply_transcripts(s, done, &done_bases)?;
        return Ok(json!({"items": items, "skipped": skipped, "cached": cached, "errors": unreadable}));
    }
    // the model is checked (not loaded) only when something needs recognising
    let t = transcriber(s, &model)?;
    // one at a time, here or in the background: a second would load another copy of the model next
    // to the first
    if running_job(s).is_some() {
        return Err(EngineError::Other("a transcription is already running: wait for it, or cancel it in the Text panel".into()));
    }
    let keys = keys(&work);
    done_bases.extend(bases(&work));
    // here until done (agents, the CLI and automatic transcription, as before): no job, and a
    // panic reaches the caller as it always did
    if bool_p(p, "wait").unwrap_or(true) {
        let t = t.load().map_err(EngineError::Other)?;
        let (fresh, failed) = run_transcription(&work, t.as_ref(), &opts, &filmcraft_export::Progress::default(), |_, _| {})?;
        for (item, e) in failed {
            skipped.push(item);
            unreadable.push(e);
        }
        store_in_cache(s, cache.as_deref(), &keys, &fresh);
        done.extend(fresh);
        if done.is_empty() {
            return Err(nothing(&unreadable));
        }
        let items = report(&done);
        apply_transcripts(s, done, &done_bases)?;
        return Ok(json!({"items": items, "skipped": skipped, "cached": cached, "errors": unreadable}));
    }
    // in the background (the app): progress and Cancel; `poll` stores the result
    let label = format!("Transcribe ({} clip{})", work.len(), if work.len() == 1 { "" } else { "s" });
    let job = crate::narration::new_job(s, label);
    job.progress.total.store(work.len() as u64 * PROGRESS_STEPS, std::sync::atomic::Ordering::Relaxed);
    let results: PendingResults = Arc::default();
    let (prog, res, out) = (job.progress.clone(), job.result.clone(), results.clone());
    let id = job.id;
    let reused = !done.is_empty();
    let stage = Arc::new(std::sync::Mutex::new(None));
    s.transcribe_jobs.push(PendingTranscribe { stage: stage.clone(), job: id, epoch: s.document_epoch, results, bases: done_bases, cached: done, cache, keys });
    crate::narration::spawn(s, job, false, "filmcraft-transcribe", move || {
        let t0 = web_time::Instant::now();
        // the model loads here, in the job: a failure ends the job with its reason
        *lock(&prog.status) = "Loading the speech model".into();
        let r = t
            .load()
            .and_then(|t| {
                run_transcription(&work, t.as_ref(), &opts, &prog, |name, step| {
                    *lock(&stage) = Some((name.to_owned(), step.to_owned()));
                })
                .map_err(|e| e.to_string())
            })
            .and_then(|(fresh, failed)| {
                if fresh.is_empty() && !reused {
                    return Err(failed.first().map_or_else(|| none_msg.to_string(), |(_, e)| e.clone()));
                }
                let words: usize = fresh.iter().map(|d| d.transcript.words.len()).sum();
                *lock(&out) = Some(fresh);
                Ok(match failed.as_slice() {
                    [] => format!("Transcribed {words} word(s)"),
                    [(_, e)] => format!("Transcribed {words} word(s); {e}"),
                    [(_, e), ..] => format!("Transcribed {words} word(s); {} clip(s) or range(s) could not be transcribed ({e})", failed.len()),
                })
            });
        crate::narration::finish(&prog, &res, r, t0);
    })?;
    Ok(json!({"job": id, "skipped": skipped, "cached": cached, "errors": unreadable}))
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Progress steps per clip (the recogniser reports a fraction).
const PROGRESS_STEPS: u64 = 1000;

/// One clip's new transcript, recognised or from the cache.
struct Recognised {
    item: ItemId,
    transcript: Transcript,
    /// Its saved parts ([`crate::transcript_long`]), removed once the transcript is stored.
    stores: Vec<crate::transcript_long::Store>,
}

type PendingStage = Arc<std::sync::Mutex<Option<(String, String)>>>;

type PendingResults = Arc<std::sync::Mutex<Option<Vec<Recognised>>>>;

/// One range of a clip to transcribe, in one pass or in parts.
struct RangeWork {
    range: TimeRange,
    mode: crate::transcript_long::Mode,
    part_seconds: u64,
    /// Where an unfinished run's parts are kept.
    store: Option<crate::transcript_long::Store>,
}

/// One clip's audio to transcribe.
struct TranscribeWork {
    item: ItemId,
    /// Checked by [`audio_source`]; read by [`read_audio`] where the work runs.
    source: AudioSource,
    /// Sorted, merged media ranges to read ([`media_ranges`]); the whole item unless `range` or `inOut`.
    ranges: Vec<RangeWork>,
    channel: Channel,
    /// The result replaces the transcript (a whole item, no `merge`); else each range's words are spliced into `base`.
    whole: bool,
    /// The transcript a `merge` keeps the words outside the ranges of.
    base: Option<Transcript>,
    basis: Basis,
    /// What the cache files its transcript under, when the cache may take it.
    key: Option<crate::transcript_cache::Key>,
    /// Re-sample the host's existing OS-memory probe while a job runs.
    memory_probe: Option<fn() -> Option<u64>>,
    reserved_bytes: u64,
    model: String,
}

/// What an item was when its transcription started. A result is stored only while the item still
/// is: Replace Footage, or a transcript set meanwhile (imported, edited), keeps it out.
#[derive(Clone)]
struct Basis {
    media: Option<filmcraft_project::MediaRef>,
    /// The file reread at the same path ([`Session::media_revisions`]): new audio, same reference.
    revision: u64,
    transcript: Option<Arc<Transcript>>,
    /// Changes to its transcript so far ([`Session::transcript_revisions`]): one set and deleted
    /// again while it ran ends where it began, but it was touched.
    transcript_revision: u64,
}

fn basis(s: &Session, item: ItemId) -> Basis {
    let media = s.project.item(item).and_then(|i| match &i.kind {
        ItemKind::Media(m) => Some(m.media.clone()),
        _ => None,
    });
    let revision = s.media_revisions.get(&item).copied().unwrap_or(0);
    let transcript_revision = s.transcript_revisions.get(&item).copied().unwrap_or(0);
    Basis { media, revision, transcript: s.project.transcripts.get(&item).cloned(), transcript_revision }
}

fn bases(work: &[TranscribeWork]) -> Vec<(ItemId, Basis)> {
    work.iter().map(|w| (w.item, w.basis.clone())).collect()
}

fn keys(work: &[TranscribeWork]) -> Vec<(ItemId, crate::transcript_cache::Key)> {
    work.iter().filter_map(|w| w.key.clone().map(|k| (w.item, k))).collect()
}

/// Whether `item` is still what it was when its transcription started (and still exists).
fn unchanged(s: &Session, item: ItemId, bases: &[(ItemId, Basis)]) -> bool {
    let Some((_, then)) = bases.iter().find(|(i, _)| *i == item) else { return false };
    let now = basis(s, item);
    now.media.is_some()
        && now.media == then.media
        && now.revision == then.revision
        && now.transcript_revision == then.transcript_revision
        && match (&now.transcript, &then.transcript) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
}

/// Files freshly recognised transcripts in the media cache (`dir`, when it is on): the audio was the file's own
/// ([`read_audio`] refuses the slate and deferred reads), and they are filed only while the file still is what its key says after decoding (a cheap guard: the fingerprint covers the size
/// and both ends, not every byte).
fn store_in_cache(s: &Session, dir: Option<&std::path::Path>, keys: &[(ItemId, crate::transcript_cache::Key)], fresh: &[Recognised]) {
    let Some(dir) = dir else { return };
    for d in fresh {
        let Some((_, key)) = keys.iter().find(|(i, _)| *i == d.item) else { continue };
        if current_identity(s, d.item) == Some(key.identity)
            && let Err(e) = crate::transcript_cache::store(dir, key, &d.transcript)
        {
            // The transcript is still used; only the next project has to transcribe it again.
            log::warn!("could not cache the transcript of item {}: {e}", d.item.0);
        }
    }
}

/// A background transcription whose transcripts are stored when it finishes ([`poll`]).
pub struct PendingTranscribe {
    stage: PendingStage,
    pub job: u64,
    /// `Session::document_epoch` when it started: another project opened meanwhile gets nothing.
    epoch: u64,
    results: PendingResults,
    bases: Vec<(ItemId, Basis)>,
    /// Transcripts the cache already had, stored with the recognised ones in one undo step.
    cached: Vec<Recognised>,
    /// The media cache folder the recognised transcripts go to, and their keys.
    cache: Option<std::path::PathBuf>,
    keys: Vec<(ItemId, crate::transcript_cache::Key)>,
}

impl PendingTranscribe {
    /// Source name and recogniser step for the UI, kept separate for translation.
    /// No source has started while the model loads.
    pub fn stage(&self) -> Option<(String, String)> {
        lock(&self.stage).clone()
    }
}

/// Transcribe every clip of `work` in turn, reporting progress and stopping on cancel. Returns the
/// transcripts, and the items whose audio could not be read with the reason ([`read_audio`]).
fn run_transcription(
    work: &[TranscribeWork],
    t: &dyn Transcriber,
    opts: &Options,
    prog: &filmcraft_export::Progress,
    mut stage: impl FnMut(&str, &str),
) -> Result<(Vec<Recognised>, Vec<(u64, String)>)> {
    use std::sync::atomic::Ordering;
    let mut done = Vec::new();
    let mut failed = Vec::new();
    let stopped = || EngineError::Other("stopped: nothing was changed".into());
    let stop = || prog.cancel.load(Ordering::Relaxed);
    'work: for (k, w) in work.iter().enumerate() {
        let base = k as u64 * PROGRESS_STEPS;
        let count = w.ranges.len().max(1);
        let mut out = w.base.clone().unwrap_or_default();
        let mut stores = Vec::new();
        for (n, part) in w.ranges.iter().enumerate() {
            if stop() {
                return Err(stopped());
            }
            let name = if count == 1 { w.source.name.clone() } else { format!("{} ({}/{count})", w.source.name, n + 1) };
            stage(&name, "reading the audio");
            *lock(&prog.status) = format!("Reading the audio of {name}");
            let mut progress = |f: f32, what: &str| {
                let f = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
                let fraction = (n as f64 + f64::from(f)) / count as f64;
                prog.done.store(base + (fraction * PROGRESS_STEPS as f64) as u64, Ordering::Relaxed);
                stage(&name, what);
                *lock(&prog.status) = format!("{name}: {what}");
                !stop()
            };
            let (mut tr, offset) = match transcribe_range(w, part, t, opts, &stop, &mut progress) {
                Ok(recognised) => recognised,
                Err(RangeError::Stopped) => return Err(stopped()),
                Err(RangeError::Speech(e)) => return Err(speech_err(e)),
                Err(RangeError::Memory(message)) => {
                    log::warn!("transcript.generate: item {} was skipped because of memory pressure: {message}", w.item.0);
                    failed.push((w.item.0, message));
                    continue 'work;
                }
                Err(RangeError::Read(e)) => {
                    log::warn!("transcript.generate: {e}");
                    failed.push((w.item.0, e));
                    continue 'work;
                }
            };
            // a one-pass run also supersedes an older run's parts
            stores.extend(part.store.clone());
            tr.normalize();
            if w.whole {
                out = tr;
            } else {
                for word in &mut tr.words {
                    word.start += offset;
                    word.end += offset;
                }
                out.splice(part.range, &tr).map_err(|e| bad("transcript.generate", format!("item {}: {e}", w.item.0)))?;
            }
        }
        done.push(Recognised { item: w.item, transcript: out, stores });
        prog.done.store(base + PROGRESS_STEPS, Ordering::Relaxed);
    }
    preserve_failed_checkpoints(work, &mut done, &failed);
    Ok((done, failed))
}

/// A completed item must not remove a resume directory that a refused item still needs.
fn preserve_failed_checkpoints(work: &[TranscribeWork], done: &mut Vec<Recognised>, failed: &[(u64, String)]) {
    // A timeline item may produce more than one work entry (for example, separate clips).
    // If any entry is refused, don't apply an earlier partial transcript for that same item.
    done.retain(|completed| !failed.iter().any(|(item, _)| completed.item.0 == *item));
    for (item, _) in failed {
        let Some(failed_work) = work.iter().find(|w| w.item.0 == *item) else { continue };
        let needed: Vec<_> = failed_work.ranges.iter().filter_map(|range| range.store.as_ref()).collect();
        for completed in done.iter_mut() {
            completed.stores.retain(|store| !needed.iter().any(|needed| store.shares_directory(needed)));
        }
    }
}

/// Store transcripts as one undo step. Items deleted or changed since the transcription started
/// are left out (their count is returned); with none left there is no undo step.
fn apply_transcripts(s: &mut Session, done: Vec<Recognised>, bases: &[(ItemId, Basis)]) -> Result<usize> {
    let total = done.len();
    let mut keep: Vec<_> = done.into_iter().filter(|d| unchanged(s, d.item, bases)).collect();
    let left_out = total - keep.len();
    if !keep.is_empty() {
        let stores: Vec<_> = keep.iter_mut().flat_map(|d| std::mem::take(&mut d.stores)).collect();
        s.edit("Transcribe", move |pr, _| {
            for d in keep {
                pr.transcripts.insert(d.item, Arc::new(d.transcript));
            }
            Ok(())
        })?;
        // in the project now: the parts kept for continuing the run are done with
        for store in stores {
            store.remove();
        }
    }
    Ok(left_out)
}

/// Store the transcripts of finished background transcriptions (one undo step each) and drop
/// finished or cancelled ones. Called once per UI frame from [`Session::poll_persistence`], and
/// before each command in headless sessions ([`Session::execute`]).
pub fn poll(s: &mut Session) {
    use std::sync::atomic::Ordering;
    // a dynamic trim re-applies the project from before it on every tick and on cancel, which
    // would drop a transcript stored now: results wait until the trim is committed or cancelled
    if s.trim_play.dynamic.is_some() {
        return;
    }
    let mut i = 0;
    while i < s.transcribe_jobs.len() {
        let job = s.jobs.iter().find(|j| j.id == s.transcribe_jobs[i].job);
        let finished = job.is_none_or(|j| j.progress.finished.load(Ordering::Acquire));
        let cancelled = job.is_some_and(|j| j.progress.cancel.load(Ordering::Relaxed));
        if !finished {
            i += 1;
            continue;
        }
        let pj = s.transcribe_jobs.remove(i);
        let Some(fresh) = lock(&pj.results).take() else { continue };
        if cancelled {
            // the recogniser may have finished just as Cancel was pressed: its status must not
            // read as stored
            job_outcome(s, pj.job, "cancelled; nothing was stored");
            continue;
        }
        if pj.epoch != s.document_epoch {
            job_outcome(s, pj.job, "nothing was stored: another project was opened meanwhile");
            s.error_toast("transcript.generate", "Transcribe: another project was opened meanwhile; nothing was changed");
            continue;
        }
        store_in_cache(s, pj.cache.as_deref(), &pj.keys, &fresh);
        let mut done = pj.cached;
        done.extend(fresh);
        let total = done.len();
        match apply_transcripts(s, done, &pj.bases) {
            Ok(0) => {}
            Ok(n) => {
                job_outcome(s, pj.job, &format!("stored for {} clip(s); {n} deleted or changed meanwhile were left as they are", total - n));
                s.toast(format!("Transcribe: {n} clip(s) were deleted or changed meanwhile (new footage or another transcript) and were left as they are"));
            }
            Err(e) => {
                job_outcome(s, pj.job, &format!("nothing was stored: {e}"));
                s.error_toast("transcript.generate", format!("Transcribe: {e}"));
            }
        }
    }
}

/// Add what happened to a finished job's results to its outcome (`jobs.list`, Progress).
fn job_outcome(s: &Session, job: u64, note: &str) {
    if let Some(j) = s.jobs.iter().find(|j| j.id == job) {
        let mut status = lock(&j.progress.status);
        *status = format!("{status}; {note}");
    }
}

/// Whether a transcription is running in the background (its job id).
pub fn running_job(s: &Session) -> Option<u64> {
    s.transcribe_jobs.first().map(|j| j.job)
}

/// Enabled audio placements, including media inside nested sequences, without recursive walks.
fn audio_placements(project: &Project) -> impl Iterator<Item = (ItemId, ClipId, ItemId)> + '_ {
    project.sequences().filter_map(|item| item.as_sequence().map(|q| (item.id, q))).flat_map(|(sequence, q)| {
        q.audio_tracks.iter().flat_map(|track| &track.items).filter(|clip| clip.enabled).map(move |clip| (sequence, clip.id, clip.item))
    })
}

/// Transcribe newly placed audio once per underlying media item. This runs after the outermost
/// editing command so every placement route shares the same scope, including paste and expansion.
pub(crate) fn auto_transcribe_sequence_clips(s: &mut Session, before: &Project) -> Result<()> {
    let old: HashSet<_> = audio_placements(before).collect();
    let items: BTreeSet<_> = audio_placements(&s.project)
        .filter(|placement| !old.contains(placement))
        .filter_map(|(_, _, item)| s.project.resolve_media(item))
        .filter(|(root, media, _)| media.info.has_audio() && !s.project.transcripts.contains_key(root))
        .map(|(root, _, _)| root.0)
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    // Fold the transcript into the placement's undo step. Preserve the whole history, including
    // its bounded oldest entry and merge key; generate's own edit must not consume another slot.
    let history = s.history.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| generate(s, &json!({"items": items}))))
        .unwrap_or_else(|_| Err(EngineError::Other("internal error during automatic transcription (see the crash log); the clips were placed".into())));
    s.history = history;
    result.map(|_| ())
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("transcript.set", "`item` is required"))?;
    let item = media_item(s, item).ok_or_else(|| bad("transcript.set", "no such media item"))?;
    let v = p.get("transcript").cloned().ok_or_else(|| bad("transcript.set", "`transcript` is required"))?;
    let mut t: Transcript = serde_json::from_value(v).map_err(|e| bad("transcript.set", e.to_string()))?;
    if t.source.is_empty() {
        t.source = "imported".into();
    }
    t.normalize();
    t.check().map_err(|e| bad("transcript.set", e))?;
    let n = t.words.len();
    s.edit("Set Transcript", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "words": n}))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    // only a call that names no item deletes every transcript: one that names them unreadably is refused
    let items: Vec<ItemId> = match target_items_p(p, "transcript.delete")? {
        Some(v) => v.into_iter().filter_map(|i| media_item(s, i)).collect(),
        None => s.project.transcripts.keys().copied().collect(),
    };
    let n = items.iter().filter(|i| s.project.transcripts.contains_key(i)).count();
    if n == 0 {
        return Err(EngineError::Other("no transcript to delete".into()));
    }
    s.edit("Delete Transcript", move |pr, _| {
        for i in items {
            pr.transcripts.remove(&i);
        }
        Ok(())
    })?;
    Ok(json!({"deleted": n}))
}

fn word_json(i: usize, w: &SeqWord) -> Value {
    json!({"i": i, "text": w.text, "start": w.start.0, "end": w.end.0, "speaker": w.speaker, "clip": w.clip.0, "item": w.item.0, "confidence": w.confidence})
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let gap = Tick::from_seconds_f64(f64_p(p, "paragraphGapSeconds").unwrap_or(1.5));
    let paras: Vec<Value> = tx::paragraphs(&words, gap)
        .into_iter()
        .map(|r| {
            let text = words[r.clone()].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            json!({"from": r.start, "to": r.end - 1, "speaker": words[r.start].speaker, "start": words[r.start].start.0, "end": words[r.end - 1].end.0, "text": text})
        })
        .collect();
    let speakers: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        for w in &words {
            if let Some(n) = &w.speaker
                && !v.contains(n)
            {
                v.push(n.clone());
            }
        }
        v
    };
    let current = tx::word_at(&words, s.playhead());
    Ok(json!({
        "words": words.iter().enumerate().map(|(i, w)| word_json(i, w)).collect::<Vec<_>>(),
        "paragraphs": paras,
        "speakers": speakers,
        "current": current,
        "items": s.project.transcripts.iter().map(|(i, t)| json!({"item": i.0, "words": t.words.len(), "language": t.language, "source": t.source, "speakers": t.speakers.iter().map(|k| &k.name).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    }))
}

fn search(s: &mut Session, p: &Value) -> Result<Value> {
    match p.get("scope") {
        Some(Value::String(scope)) if scope == "project" => return crate::transcript_search::run(s, p),
        None => {}
        Some(Value::String(scope)) if scope == "sequence" => {}
        _ => return Err(bad("transcript.search", "`scope` must be sequence or project")),
    }
    let q = str_p(p, "query").ok_or_else(|| bad("transcript.search", "`query` is required"))?;
    let limit = crate::transcript_search::limit_p(p)?;
    let words = sequence_words(s);
    let found = tx::search(&words, q);
    let incomplete = limit.is_some_and(|n| found.len() > n);
    let hits: Vec<Value> = found
        .into_iter()
        .take(limit.unwrap_or(usize::MAX))
        .map(|r| json!({"from": r.start, "to": r.end - 1, "start": words[r.start].start.0, "end": words[r.end - 1].end.0}))
        .collect();
    Ok(json!({"matches": hits, "incomplete": incomplete}))
}

/// Timeline range of the words `from..=to` (frame-snapped outward).
fn range_p(s: &Session, p: &Value, cmd: &str) -> Result<TimeRange> {
    let words = sequence_words(s);
    let from = u64_p(p, "from").ok_or_else(|| bad(cmd, "`from` (word index) is required"))? as usize;
    let to = u64_p(p, "to").map(|n| n as usize).unwrap_or(from);
    tx::word_range(&words, from, to, s.sequence_rate()).ok_or_else(|| bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())))
}

fn range_json(r: TimeRange) -> Value {
    json!({"start": r.start.0, "end": r.end().0})
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let r = range_p(s, p, "transcript.select")?;
    let fd = s.sequence_rate().frame_duration();
    s.edit_sequence("Mark Transcript Selection", |q, _, _| {
        q.mark_in = Some(r.start);
        q.mark_out = Some(r.end() - fd);
        Ok(())
    })?;
    s.set_playhead(r.start);
    Ok(range_json(r))
}

fn extract_or_lift(s: &mut Session, p: &Value, extract: bool) -> Result<Value> {
    let cmd = if extract { "transcript.extract" } else { "transcript.lift" };
    let r = range_p(s, p, cmd)?;
    let tg = s.targeting().targeted;
    s.edit_sequence(if extract { "Extract Text" } else { "Lift Text" }, |q, ctx, _| {
        if extract {
            edit::extract(q, &tg, r, ctx);
        } else {
            edit::lift(q, &tg, r, ctx);
        }
        q.mark_in = None;
        q.mark_out = None;
        Ok(())
    })?;
    s.set_playhead(r.start);
    Ok(range_json(r))
}

fn rename_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("transcript.renameSpeaker", "`name` is required"))?.to_string();
    let item = u64_p(p, "item").map(ItemId).and_then(|i| media_item(s, i));
    // `speaker`: the current name (every transcript), or an index (needs `item`)
    let (old_name, index) = match p.get("speaker") {
        Some(Value::String(n)) => (Some(n.clone()), None),
        Some(v) if v.is_u64() => (None, v.as_u64().map(|n| n as usize)),
        _ => return Err(bad("transcript.renameSpeaker", "`speaker` (name, or index with `item`) is required")),
    };
    if index.is_some() && item.is_none() {
        return Err(bad("transcript.renameSpeaker", "a speaker index needs `item`"));
    }
    let mut n = 0;
    let mut next = s.project.transcripts.clone();
    for (i, t) in next.iter_mut() {
        if item.is_some_and(|x| x != *i) {
            continue;
        }
        let renames = |k: usize, sp: &filmcraft_project::Speaker| old_name.as_ref().is_some_and(|o| *o == sp.name) || index == Some(k);
        // a transcript without this speaker keeps its `Arc`, so a background transcription
        // started on it still sees it unchanged
        if !t.speakers.iter().enumerate().any(|(k, sp)| renames(k, sp)) {
            continue;
        }
        let tt = Arc::make_mut(t);
        for (k, sp) in tt.speakers.iter_mut().enumerate() {
            if old_name.as_ref().is_some_and(|o| *o == sp.name) || index == Some(k) {
                sp.name = name.clone();
                n += 1;
            }
        }
    }
    if n == 0 {
        return Err(EngineError::Other("no such speaker".into()));
    }
    s.edit("Rename Speaker", move |pr, _| {
        pr.transcripts = next;
        Ok(())
    })?;
    Ok(json!({"renamed": n}))
}

fn remove_ranges(s: &mut Session, label: &str, ranges: Vec<TimeRange>) -> Result<Value> {
    let n = ranges.len();
    if n == 0 {
        return Ok(json!({"removed": 0, "ticks": 0}));
    }
    let total = s.edit_sequence(label, |q, ctx, _| Ok(tx::ripple_delete_ranges(q, ranges, ctx)))?;
    Ok(json!({"removed": n, "ticks": total.0, "seconds": total.0 as f64 / TICKS_PER_SECOND as f64}))
}

fn remove_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let min = Tick::from_seconds_f64(f64_p(p, "minSeconds").unwrap_or(1.0));
    let keep = Tick::from_seconds_f64(f64_p(p, "keepSeconds").unwrap_or(0.15));
    let ranges = tx::find_pauses(&words, min, keep, s.sequence_rate());
    remove_ranges(s, "Remove Pauses", ranges)
}

fn remove_fillers(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let fillers: Vec<String> = match p.get("fillers").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => tx::DEFAULT_FILLERS.iter().map(|f| f.to_string()).collect(),
    };
    let hits = tx::find_fillers(&words, &fillers);
    let ranges = tx::filler_ranges(&words, &hits, s.sequence_rate());
    remove_ranges(s, "Remove Filler Words", ranges)
}

fn create_captions(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let d = CaptionRules::default();
    let rules = CaptionRules {
        max_chars: u64_p(p, "maxChars").map(|n| n as usize).unwrap_or(d.max_chars),
        lines: u64_p(p, "lines").map(|n| n as usize).unwrap_or(d.lines),
        min_duration: f64_p(p, "minSeconds").map(Tick::from_seconds_f64).unwrap_or(d.min_duration),
        max_duration: f64_p(p, "maxSeconds").map(Tick::from_seconds_f64).unwrap_or(d.max_duration),
        gap_frames: p.get("gapFrames").and_then(Value::as_i64).unwrap_or(d.gap_frames),
        break_pause: d.break_pause,
    };
    let blocks = tx::caption_blocks(&words, &rules, s.sequence_rate());
    let format = str_p(p, "format").and_then(CaptionFormat::from_name).unwrap_or_default();
    let name = str_p(p, "name").unwrap_or("Transcript").to_string();
    let n = blocks.len();
    let tid = s.edit_sequence("Create Captions", |q, ctx, st| {
        let tid = TrackId(ctx.alloc());
        let mut t = CaptionTrack::new(tid, name, format);
        t.captions = tx::blocks_to_captions(&blocks, ctx);
        q.caption_tracks.insert(0, t);
        st.caption_selection.clear();
        Ok(tid)
    })?;
    Ok(json!({"track": tid.0, "captions": n}))
}

fn models(_: &mut Session, _: &Value) -> Result<Value> {
    let dir = models_dir();
    Ok(json!({
        "available": asr::available(),
        "default": asr::models::DEFAULT_MODEL,
        "dir": dir.as_ref().map(|d| d.to_string_lossy().to_string()),
        "models": asr::models::catalogue().iter().map(|m| json!({
            "id": m.id, "name": m.name, "multilingual": m.multilingual, "description": m.description,
            "license": m.license, "licences": crate::speech_models::licences(m), "source": m.source, "size": m.size(),
            "installed": dir.as_ref().is_some_and(|d| asr::models::installed(d, m)),
        })).collect::<Vec<_>>(),
    }))
}

/// Catalogue models with a download job still running in this process, including one that was
/// cancelled and is still stopping: a second download of the same model would write the same
/// `.part` files.
static DOWNLOADING: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// Whether a download of model `id` is still running (or still stopping after Cancel).
pub fn downloading(id: &str) -> bool {
    DOWNLOADING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&id)
}

/// Marks a model as downloading until dropped, so a panicking or cancelled worker frees it too.
/// Public so UI tests can hold one; nothing else should need it.
pub struct InFlight(&'static str);

impl InFlight {
    /// Mark `id` as downloading; None when it already is.
    pub fn start(id: &'static str) -> Option<Self> {
        let mut list = DOWNLOADING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if list.contains(&id) {
            return None;
        }
        list.push(id);
        Some(InFlight(id))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        DOWNLOADING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|id| *id != self.0);
        models_changed();
    }
}

/// Bumped when a download ends (done, failed or cancelled) or a model is removed.
static MODELS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn models_changed() {
    MODELS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Changes whenever the speech models on disk may have changed (a download ended, a model was
/// removed, by any frontend or automation), so a UI can tell when to look at the disk again.
pub fn models_generation() -> u64 {
    MODELS_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// What `transcript.removeModel` would delete for model `id`: the bytes of its files and partial
/// downloads, and whether anything is there at all.
pub fn model_leftovers(id: &str) -> Option<(u64, bool)> {
    let m = asr::models::find(id)?;
    Some(crate::speech_models::leftovers(&models_dir()?, m))
}

/// A transcription command with its targets resolved now: `transcript.generate` with the items it
/// would transcribe at this moment named, for `transcript.generate` and `sequence.transcribe`.
/// Run later (after a download), it transcribes the clips asked for, whatever is selected by then.
/// None: the command is not a transcription, or there is nothing to transcribe.
pub fn pinned_transcription(s: &Session, command: &str, p: &Value) -> Option<(String, Value)> {
    let params = match command {
        "transcript.generate" => {
            let items: Vec<u64> = targets(s, p).into_iter().map(|i| i.0).collect();
            if items.is_empty() {
                return None;
            }
            let mut q = p.clone();
            if !q.is_object() {
                q = json!({});
            }
            q.as_object_mut()?.remove("item");
            q["items"] = json!(items);
            q
        }
        "sequence.transcribe" => crate::sequence_extras::transcribe_params(s, p).ok()?,
        _ => return None,
    };
    Some(("transcript.generate".into(), params))
}

/// Model `id`'s bytes on disk (files of the right size, not checksummed) and whether every file
/// is there, for showing in Settings. None for an id outside the catalogue or without a data
/// directory.
pub fn model_status(id: &str) -> Option<(&'static asr::models::ModelInfo, u64, bool)> {
    let m = asr::models::find(id)?;
    let (bytes, complete) = present_in(&models_dir()?, m);
    Some((m, bytes, complete))
}

/// [`asr::models::present`], except that a model found damaged is not complete.
pub(crate) fn present_in(dir: &std::path::Path, m: &'static asr::models::ModelInfo) -> (u64, bool) {
    let (bytes, complete) = crate::speech_models::present(dir, m);
    (bytes, complete && !damaged(m.id))
}

/// Whether every file of `m` is in `dir` at its size, following symbolic links as loading does.
/// Not checksummed: loading checks every file's SHA-256.
pub(crate) fn files_at_size(dir: &std::path::Path, m: &asr::models::ModelInfo) -> bool {
    let d = asr::models::model_dir(dir, m);
    m.files.iter().all(|f| std::fs::metadata(d.join(f.name)).is_ok_and(|md| md.is_file() && md.len() == f.size))
}

/// Whether `m` in `dir` can be loaded without a download, as far as a size check tells: every file
/// at its size, following links as loading does ([`files_at_size`]), and not found damaged. Unlike
/// [`present_in`] (what Settings shows), a linked file counts: the engine loads it.
pub(crate) fn ready_in(dir: &std::path::Path, m: &asr::models::ModelInfo) -> bool {
    !damaged(m.id) && files_at_size(dir, m)
}

/// What Transcribe checks before it asks to download a model: model `id` (the one Settings names
/// when None), and whether it can be loaded without a download ([`ready_in`]). None when a host
/// installed its own recogniser, for an id outside the catalogue, or without a data directory.
/// Cheap enough for a click handler.
pub fn model_ready(s: &Session, id: Option<&str>) -> Option<(&'static asr::models::ModelInfo, bool)> {
    if s.transcriber.is_some() {
        return None;
    }
    let m = asr::models::find(id.unwrap_or(&s.prefs.media_analysis.whisper_model))?;
    Some((m, ready_in(&models_dir()?, m)))
}

/// A catalogue speech model by id.
pub fn find_model(id: &str) -> Option<&'static asr::models::ModelInfo> {
    asr::models::find(id)
}

/// The speech model `transcript.generate` will use (Settings ▸ Media Analysis & Transcription ▸
/// Speech model), and whether it is downloaded. None when no transcriber needs one (a host
/// installed its own) or the setting names no catalogue model.
pub fn selected_model(s: &Session) -> Option<(&'static asr::models::ModelInfo, bool)> {
    if s.transcriber.is_some() {
        return None;
    }
    let m = asr::models::find(&s.prefs.media_analysis.whisper_model)?;
    let installed = models_dir().is_some_and(|d| asr::models::installed(&d, m));
    Some((m, installed))
}

/// Download a catalogue model into `<data dir>/models` (feature `speech-download`). Hosts show
/// the size, source and licence (`transcript.models`) and ask before running this. With
/// `"wait": false` it runs as a background job (progress, cancel) and returns its id; by default
/// it finishes before returning, as it always did.
fn download_model(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.downloadModel";
    let id = str_p(p, "model").unwrap_or(asr::models::DEFAULT_MODEL);
    let m = asr::models::find(id).ok_or_else(|| speech_err(SpeechError::UnknownModel(id.into())))?;
    // first, so a cancelled download that is still stopping is never joined by a second one
    let Some(in_flight) = InFlight::start(m.id) else {
        return Err(bad(cmd, format!("the previous download of {} is still stopping; try again in a moment", m.name)));
    };
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
    // checking what is there hashes up to 1 GB: here only when the caller waits anyway (agents,
    // the CLI) or this build can't download; the app's download checks in its job, where the
    // download skips every file already there
    if (wait || !cfg!(feature = "speech-download")) && asr::models::installed(&dir, m) {
        set_damaged(m.id, false);
        return Ok(json!({"model": m.id, "job": null, "installed": true, "dir": asr::models::model_dir(&dir, m).to_string_lossy()}));
    }
    if !cfg!(feature = "speech-download") {
        return Err(bad(cmd, "model downloads are not available in this build (built without the `speech-download` feature)"));
    }
    // the total is unknown (0) until the job has counted what is missing
    let job = crate::narration::new_job(s, format!("Downloading {}", m.name));
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let target = asr::models::model_dir(&dir, m).to_string_lossy().to_string();
    let job_id = crate::narration::spawn(s, job, wait, "filmcraft-speech-download", move || {
        let _in_flight = in_flight;
        let t0 = web_time::Instant::now();
        let r = fetch_model(&dir, m, &prog);
        if r.is_ok() {
            // every file was checked as it was written: a damaged one is replaced
            set_damaged(m.id, false);
        }
        crate::narration::finish(&prog, &res, r.map(|()| format!("{} installed", m.name)), t0);
    })?;
    if wait {
        // the job ran here: report its outcome as the command's
        let failed = s.jobs.iter().find(|j| j.id == job_id).and_then(|j| j.progress.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone());
        if let Some(e) = failed {
            return Err(EngineError::Other(e));
        }
        return Ok(json!({"model": m.id, "job": job_id, "installed": true, "dir": target}));
    }
    Ok(json!({"model": m.id, "job": job_id, "installed": false, "dir": target}))
}

/// Delete a downloaded catalogue model (default: the one Settings ▸ Speech model names). Refused
/// while it is downloading. Only the catalogue's own files go.
fn remove_model(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.removeModel";
    let id = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model).to_string();
    let m = asr::models::find(&id).ok_or_else(|| speech_err(SpeechError::UnknownModel(id.clone())))?;
    // reserved like a download, so none can start between this check and the removal
    let Some(_reserved) = InFlight::start(m.id) else {
        return Err(bad(cmd, format!("{} is still downloading; cancel it and wait for it to stop first", m.name)));
    };
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    let r = crate::speech_models::remove(&dir, m);
    removal_done(&dir, m, r.is_ok());
    let bytes = r.map_err(|e| EngineError::Other(format!("could not remove {}: {e}", m.name)))?;
    Ok(json!({"model": m.id, "bytes": bytes}))
}

#[cfg(feature = "speech-download")]
fn fetch_model(dir: &std::path::Path, m: &'static asr::models::ModelInfo, prog: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    crate::speech_models::fetch(dir, m, prog)
}

#[cfg(not(feature = "speech-download"))]
fn fetch_model(_: &std::path::Path, _: &'static asr::models::ModelInfo, _: &filmcraft_export::Progress) -> std::result::Result<(), String> {
    Err("model downloads are not available in this build (built without the `speech-download` feature)".into())
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.generate",
            "Transcribe…",
            &["Sequence", "Transcript"],
            r#"{"items":[id]?,"model":"whisper-base"?,"language":"en|auto"?,"diarize":bool?,"maxSpeakers":n?,"channel":n|"mix"?,"range":{"start":tick,"end":tick}?,"inOut":bool?,"merge":bool?,"mode":"auto|whole|segmented"?,"partSeconds":0|600?,"wait":bool=true}"#,
            can_transcribe,
            generate,
            true,
        ),
        spec(
            "transcript.plan",
            "Plan Transcription",
            &[],
            r#"{"items":[id]?,"model":str?,"language":str?,"diarize":bool?,"maxSpeakers":n?,"channel":n|"mix"?,"range":{"start":tick,"end":tick}?,"inOut":bool?,"partSeconds":0|600?}"#,
            can_transcribe,
            plan_cmd,
            false,
        ),
        spec(
            "transcript.set",
            "Import Transcript",
            &[],
            r#"{"item":id,"transcript":{"language":str,"speakers":[{"name":str}],"words":[{"text":str,"start":tick,"end":tick,"speaker":n?}]}}"#,
            always,
            set,
            true,
        ),
        spec("transcript.delete", "Delete Transcript", &["Sequence", "Transcript"], r#"{"items":[id]?}"#, has_transcripts, delete, true),
        spec("transcript.inspect", "Inspect Transcript", &[], r#"{"paragraphGapSeconds":f?}"#, always, inspect, false),
        spec("transcript.search", "Search Transcript", &[], r#"{"query":str,"scope":"sequence|project"?,"limit":1..500?}"#, always, search, false),
        spec(
            "transcript.openSearchResult",
            "Open Transcript Search Result",
            &[],
            r#"{"item":id,"from":word,"to":word}"#,
            always,
            crate::transcript_search::open,
            false,
        ),
        spec("transcript.models", "List Speech Models", &[], "{}", always, models, false),
        spec("transcript.downloadModel", "Download Speech Model", &[], r#"{"model":"whisper-base"?,"wait":bool=true}"#, can_download, download_model, false),
        spec("transcript.removeModel", "Remove Speech Model", &[], r#"{"model":"whisper-base"?}"#, always, remove_model, false),
        spec("transcript.select", "Mark Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, select, true),
        spec("transcript.extract", "Extract Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, true), true),
        spec("transcript.lift", "Lift Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, false), true),
        spec(
            "transcript.renameSpeaker",
            "Rename Speaker…",
            &[],
            r#"{"speaker":"Speaker 1"|index,"name":str,"item":id?}"#,
            has_transcripts,
            rename_speaker,
            true,
        ),
        spec(
            "transcript.removePauses",
            "Remove Pauses",
            &["Sequence", "Transcript"],
            r#"{"minSeconds":f?,"keepSeconds":f?}"#,
            has_transcript,
            remove_pauses,
            true,
        ),
        spec(
            "transcript.export",
            "Export Transcript…",
            &["File", "Export"],
            r#"{"path":str,"format":"txt|docx|hwpx"? (default: from the extension, else txt),"timecodes":bool=false,"speakers":bool=true,"paragraphGapSeconds":f=1.5,"replace":bool=true (false: an existing file is an error)}"#,
            has_transcript,
            crate::transcript_export::export,
            true,
        ),
        spec("transcript.removeFillers", "Remove Filler Words", &["Sequence", "Transcript"], r#"{"fillers":[str]?}"#, has_transcript, remove_fillers, true),
        spec(
            "transcript.createCaptions",
            "Create Captions from Transcript…",
            &["Sequence", "Transcript"],
            r#"{"maxChars":n?,"lines":1|2?,"minSeconds":f?,"maxSeconds":f?,"gapFrames":n?,"format":str?,"name":str?}"#,
            has_transcript,
            create_captions,
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        AudioSource, Basis, Channel, MAX_AUDIO_CHUNK_BYTES, RangeWork, TranscribeWork, audio_chunk_frames, audio_chunk_frames_with_usize_limit,
        run_transcription,
    };
    use crate::transcript_long::Mode;
    use filmcraft_media::MediaSource as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn audio_chunks_fit_the_buffer_budget_for_wide_sources() {
        for channels in [0, 32, filmcraft_media::MAX_AUDIO_CHANNELS] {
            let frames = audio_chunk_frames(16_000, 16_000, channels).unwrap();
            let bytes_per_frame = u64::from(channels.max(1)) * std::mem::size_of::<f32>() as u64;
            let bytes = u64::try_from(frames).unwrap().saturating_mul(bytes_per_frame);
            assert!(frames > 0, "channels={channels}");
            assert!(bytes <= MAX_AUDIO_CHUNK_BYTES, "channels={channels}, bytes={bytes}");
        }
        assert!(audio_chunk_frames(16_000, 16_000, u32::MAX).is_none(), "unrepresentable channel counts are refused safely");
    }

    #[test]
    fn high_sample_rate_audio_chunks_fit_the_source_buffer_budget() {
        for (source_rate, channels) in [(384_000, 32), (384_000, filmcraft_media::MAX_AUDIO_CHANNELS), (0, 2), (384_001, 2)] {
            let output_frames = audio_chunk_frames(16_000, source_rate, channels).unwrap() as usize;
            let effective_source_rate =
                if source_rate == 0 || source_rate > filmcraft_media::MAX_AUDIO_SAMPLE_RATE { filmcraft_media::MAX_AUDIO_SAMPLE_RATE } else { source_rate };
            let source_frames = filmcraft_media::resample_source_frames(output_frames, effective_source_rate, 16_000).unwrap() + 2;
            let source_bytes = source_frames * channels.max(1) as usize * std::mem::size_of::<f32>();
            assert!(source_bytes <= MAX_AUDIO_CHUNK_BYTES as usize, "rate={source_rate}, channels={channels}, source window uses {source_bytes} bytes");
        }
    }

    #[test]
    fn audio_chunks_keep_resampling_arithmetic_within_32_bit_usize() {
        let frames = audio_chunk_frames_with_usize_limit(16_000, 48_000, 2, u64::from(u32::MAX)).unwrap() as u64;
        let resample_product = frames * 48_000 + 15_999;
        assert!(resample_product <= u64::from(u32::MAX), "frames={frames}, checked arithmetic={resample_product}");
    }

    #[test]
    fn mxf_transcription_reads_each_fresh_track_and_mixes_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fresh.mxf");
        crate::audio_placement_tests::mxf_pcm(&file, &[1, 1], 16);
        let (s, items, _) = crate::media_test_util::session_with(&[&file]);
        let item = items[0];
        let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, s.source(item).unwrap().info().duration);
        let read = |channel| {
            let source = super::audio_source(&s, item, channel, &[range]).unwrap().unwrap();
            let Ok((samples, _)) = super::read_audio(&source, range, channel, &|| false) else { panic!("missing MXF audio") };
            samples[100]
        };
        let first = read(Channel::One(0));
        let second = read(Channel::One(1));
        assert!(first > 0.2 && second < -0.4);
        assert!((read(Channel::Mix) - (first + second) / 2.0).abs() < 0.001);
        assert!(super::audio_source(&s, item, Channel::One(2), &[range]).is_err());
    }

    #[test]
    fn mxf_transcription_distinguishes_saved_and_split_cache_entries() {
        let dir = tempfile::tempdir().unwrap();
        let (legacy, item) = crate::audio_placement_tests::legacy_mxf(dir.path());
        let (fresh, items, _) = crate::media_test_util::session_with(&[&dir.path().join("legacy.mxf")]);
        let keys = |s: &crate::Session, item| {
            let opts = super::Options::default();
            let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, s.source(item).unwrap().info().duration);
            let source = super::audio_source(s, item, Channel::Mix, &[range]).unwrap().unwrap();
            let cache = super::cache_key(s, item, "model", &opts).unwrap();
            (cache, super::store_key(&source, "model", &opts, range, Channel::Mix))
        };
        let old = keys(&legacy, item);
        let new = keys(&fresh, items[0]);
        assert_eq!(old.0.identity, new.0.identity);
        assert_eq!(old.0.duration, new.0.duration);
        assert_ne!(old.0, new.0);
        assert_ne!(old.1, new.1);
        // one combined stream keeps the key it had before tracks were separate
        assert!(old.0.mxf_channels.is_empty());
    }

    #[test]
    fn mxf_mix_reads_a_one_stream_proxy_for_a_missing_original() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("take.mxf");
        let proxy = dir.path().join("proxy.mxf");
        crate::audio_placement_tests::mxf_pcm(&file, &[1, 1], 16);
        crate::audio_placement_tests::mxf_pcm(&proxy, &[1], 16);
        let (mut s, items, _) = crate::media_test_util::session_with(&[&file]);
        let media = std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap();
        media.proxy = Some(filmcraft_project::MediaRef::File { path: proxy.to_string_lossy().into_owned() });
        s.media.set_use_proxies(true);
        s.media.remove(items[0]);
        std::fs::remove_file(&file).unwrap();
        let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, s.source(items[0]).unwrap().info().duration);
        let source = super::audio_source(&s, items[0], Channel::Mix, &[range]).unwrap().unwrap();
        let Ok((samples, _)) = super::read_audio(&source, range, Channel::Mix, &|| false) else { panic!("the proxy's sound is readable") };
        assert!(samples[100] > 0.2);
    }

    #[test]
    fn mxf_transcription_keeps_the_saved_channel_on_picture_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (s, item) = crate::audio_placement_tests::legacy_mxf(dir.path());
        let source = s.source(item).unwrap();
        source.video_frame(filmcraft_media::FrameRequest::full(filmcraft_time::Tick::ZERO)).unwrap();
        assert_eq!(s.media.offline_status(item).unwrap().reason, filmcraft_render::offline::OfflineReason::Unreadable);
        let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, source.info().duration);
        let audio = super::audio_source(&s, item, Channel::One(1), &[range]).unwrap().unwrap();
        let Ok((samples, _)) = super::read_audio(&audio, range, Channel::One(1), &|| false) else { panic!("second channel unavailable") };
        assert!(samples[100] < -0.2);
    }

    struct MismatchedAudioSource {
        original: filmcraft_media::MediaInfo,
        proxy: filmcraft_media::MediaInfo,
    }

    impl filmcraft_media::MediaSource for MismatchedAudioSource {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.original
        }

        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }

        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            let actual = self.proxy.audio().ok_or(filmcraft_media::MediaError::NoStream("audio"))?;
            let source_frames = filmcraft_media::resample_source_frames(frames, actual.sample_rate, sample_rate)?.saturating_add(2);
            filmcraft_media::validate_audio_buffer_shape(actual.channels as usize, source_frames)?;
            filmcraft_media::validate_audio_buffer_shape(actual.channels as usize, frames)?;
            Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, actual.channels as usize, frames))
        }

        fn audio_info(&self) -> Option<&filmcraft_media::AudioStreamInfo> {
            self.proxy.audio()
        }
    }

    fn audio_info(sample_rate: u32, channels: u32) -> filmcraft_media::MediaInfo {
        filmcraft_media::MediaInfo {
            name: "test".into(),
            kind: filmcraft_media::MediaKind::AudioOnly,
            duration: filmcraft_time::Tick::ZERO,
            video: None,
            audio_streams: vec![filmcraft_media::AudioStreamInfo { sample_rate, channels, codec: "pcm".into(), bits_per_sample: Some(32) }],
            container: "test".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        }
    }

    #[test]
    fn chunk_sizing_uses_the_active_proxy_audio_dimensions() {
        let source = MismatchedAudioSource { original: audio_info(48_000, 2), proxy: audio_info(192_000, 8) };
        let audio = source.audio_info().unwrap();
        let frames = audio_chunk_frames(16_000, audio.sample_rate, audio.channels).unwrap() as usize;
        let decoded = source.audio(0, frames, 16_000).unwrap();
        assert_eq!(decoded.channels.len(), 8);
        assert_eq!(decoded.channels[0].len(), frames);
    }

    /// Counts its reads, and presses Cancel during the first.
    struct CancelledWhileReading {
        info: filmcraft_media::MediaInfo,
        progress: std::sync::Arc<filmcraft_export::Progress>,
        reads: AtomicUsize,
    }

    impl filmcraft_media::MediaSource for CancelledWhileReading {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }

        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }

        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.progress.cancel.store(true, Ordering::SeqCst);
            Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 1, frames))
        }
    }

    struct CountsCalls(AtomicUsize);

    impl craft_asr::transcribe::Transcriber for CountsCalls {
        fn id(&self) -> String {
            "counts-calls".into()
        }

        fn transcribe(
            &self,
            _: &[f32],
            _: &craft_asr::transcribe::Options,
            _: craft_asr::transcribe::ProgressFn<'_>,
        ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(craft_asr::transcribe::Transcript::default())
        }
    }

    /// Cancel while a long recording is read stops after the read in hand: the rest isn't read and the recogniser isn't run,
    /// in one pass or in parts. One read is the whole audio when it is short, and then too.
    #[test]
    fn cancel_while_the_audio_is_read_stops_reading() {
        for mode in [Mode::Whole, Mode::Segmented] {
            for seconds in [1, 3] {
                let progress = std::sync::Arc::new(filmcraft_export::Progress::default());
                let src = std::sync::Arc::new(CancelledWhileReading { info: audio_info(48_000, 1), progress: progress.clone(), reads: AtomicUsize::new(0) });
                let recogniser = CountsCalls(AtomicUsize::new(0));
                let work = TranscribeWork {
                    item: filmcraft_project::ItemId(1),
                    source: AudioSource { name: "long".into(), src: src.clone(), chunk: 16_000, identity: "long".into() },
                    ranges: vec![RangeWork {
                        range: filmcraft_time::TimeRange::from_bounds(filmcraft_time::Tick::ZERO, filmcraft_time::Tick::from_seconds_f64(f64::from(seconds))),
                        mode,
                        part_seconds: 600,
                        store: None,
                    }],
                    channel: Channel::Mix,
                    whole: true,
                    base: None,
                    basis: Basis { media: None, revision: 0, transcript: None, transcript_revision: 0 },
                    key: None,
                    memory_probe: None,
                    reserved_bytes: 0,
                    model: "whisper-small".into(),
                };
                let r = run_transcription(&[work], &recogniser, &craft_asr::transcribe::Options::default(), &progress, |_, _| {});
                assert!(r.is_err_and(|e| e.to_string().contains("stopped")), "{mode:?}, {seconds} s");
                assert_eq!(src.reads.load(Ordering::SeqCst), 1, "no further read ({mode:?}, {seconds} s)");
                assert_eq!(recogniser.0.load(Ordering::SeqCst), 0, "no recognition ({mode:?}, {seconds} s)");
            }
        }
    }
}
