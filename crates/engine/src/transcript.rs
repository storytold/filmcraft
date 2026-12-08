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

use filmcraft_edit as edit;
use filmcraft_edit::transcript::{self as tx, CaptionRules, SeqWord};
use filmcraft_project::{CaptionFormat, CaptionTrack, ClipId, ItemId, ItemKind, Project, TrackId, Transcript};
use filmcraft_speech::{Options, SpeechError, Transcriber};
use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, str_p, u64_p};
use crate::{EngineError, Result, Session};

mod edits;
mod files;
pub mod sections;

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
    filmcraft_speech::available()
}

/// The words of the active sequence's transcript. Clips of a subclip read the transcript of the
/// subclip's media item, where `transcript.generate` and `transcript.set` store it.
pub fn sequence_words(s: &Session) -> Vec<SeqWord> {
    match s.active_sequence() {
        Some(q) => tx::sequence_words(q, &s.project.transcripts, |item| media_item(s, item)),
        None => Vec::new(),
    }
}

/// The words of a media item's transcript as the Text panel's source view lists them (media time).
pub fn source_words(s: &Session, item: ItemId) -> Vec<SeqWord> {
    media_item(s, item).and_then(|m| s.project.transcripts.get(&m).map(|t| tx::source_words(t, m))).unwrap_or_default()
}

/// `item`, the clip whose own transcript a command works on: an item id. `None` when the key is
/// absent or null (the sequence transcript). Anything else (text, a fraction, a negative number)
/// is refused: read as absent, the command would work on the whole sequence instead; rounded, on
/// another item.
pub(super) fn item_p(p: &Value, cmd: &str) -> Result<Option<ItemId>> {
    let Some(v) = p.get("item").filter(|v| !v.is_null()) else { return Ok(None) };
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && (0.0..=9.0e15).contains(f)).map(|f| f as u64))
        .map(|i| Some(ItemId(i)))
        .ok_or_else(|| bad(cmd, "`item` is an item id: a whole number"))
}

/// The words a command works on: the transcript of `item` when it names one (media time, the
/// source view), else the sequence transcript.
fn view_words(s: &Session, p: &Value, cmd: &str) -> Result<Vec<SeqWord>> {
    match item_p(p, cmd)? {
        Some(i) => {
            let item = media_item(s, i).filter(|m| s.project.transcripts.contains_key(m)).ok_or_else(|| bad(cmd, "the item has no transcript"))?;
            Ok(source_words(s, item))
        }
        None => Ok(sequence_words(s)),
    }
}

/// Whether the command works on a clip's own transcript (`item`), as [`view_words`] decides it.
pub(super) fn source_view_p(p: &Value) -> bool {
    p.get("item").is_some_and(|v| !v.is_null())
}

/// A word index from `key`: a whole number, 0 or more. `None` when the key is absent. Anything
/// else (a negative or fractional number, text) is refused: rounded to an index, it would name a
/// word the caller did not.
pub(super) fn index_p(p: &Value, key: &str, cmd: &str) -> Result<Option<usize>> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    whole(v).map(Some).ok_or_else(|| bad(cmd, format!("`{key}` is a word index: a whole number, 0 or more")))
}

/// A whole number, 0 or more, as an index (`3` or `3.0`; not `-1`, `1.5` or `"3"`).
fn whole(v: &Value) -> Option<usize> {
    v.as_u64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && (0.0..=9.0e15).contains(f)).map(|f| f as u64)).and_then(|n| usize::try_from(n).ok())
}

/// `mode`, one of two names: whether it is the second. The first when the key is absent. A value
/// that is neither name, or is not text, is refused rather than read as the first.
fn second_mode_p(p: &Value, cmd: &str, first: &str, second: &str) -> Result<bool> {
    match p.get("mode") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(m)) if m == first => Ok(false),
        Some(Value::String(m)) if m == second => Ok(true),
        Some(other) => Err(bad(cmd, format!("`mode` is {first} or {second}, not {other}"))),
    }
}

/// The frame rate the words of [`view_words`] are timed against.
fn view_rate(s: &Session, p: &Value) -> filmcraft_time::FrameRate {
    item_p(p, "").ok().flatten().and_then(|i| crate::clip_ops::source_view(s, i)).map(|v| v.rate).unwrap_or_else(|| s.sequence_rate())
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
    let mut raw = ids_p(p, "items").or_else(|| u64_p(p, "item").map(|i| vec![ItemId(i)])).unwrap_or_default();
    if raw.is_empty() {
        raw = s.state.project_selection.clone();
    }
    if raw.is_empty()
        && let Some(q) = s.active_sequence()
    {
        raw = q.audio_tracks.iter().flat_map(|t| t.items.iter()).filter(|it| it.enabled).map(|it| it.item).collect();
    }
    let mut out = Vec::new();
    for i in raw {
        if let Some(m) = media_item(s, i)
            && !out.contains(&m)
        {
            out.push(m);
        }
    }
    out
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
        Channel::Mix => Some(filmcraft_speech::downmix(channels)),
        Channel::One(i) => channels.get(i).cloned(),
    }
}

/// Mono 16 kHz audio of the media range `range` of an item, and the media time of its first
/// sample. `Ok(None)`: the item has no audio; an error: it has no channel `channel`.
///
/// One channel is read from the original media, never a proxy: a proxy may carry fewer channels
/// (a stereo proxy of a six-channel recording), so its channel `n` is not the original's. When
/// the original can't be read (offline, missing or unreadable) that is an error: the pool would
/// hand back its slate, whose silence would replace the transcript. A file whose picture alone
/// fails to decode is still read. A read the host defers while still fetching the file's bytes is
/// refused by the caller, which checks the pending flag after this read. The mix reads the source
/// the monitors play, as before.
fn item_audio(s: &Session, item: ItemId, range: TimeRange, channel: Channel) -> Result<Option<(Vec<f32>, Tick)>> {
    let Some(ItemKind::Media(m)) = s.project.item(item).map(|i| &i.kind) else { return Ok(None) };
    let src = match channel {
        Channel::Mix => s.source(item),
        Channel::One(_) => {
            let src = s.media.full_res_source(&s.project, item, &*s.services);
            let unreadable = || {
                bad("transcript.generate", format!("item {}: the original media can't be read, and one channel is read from the original, not a proxy", item.0))
            };
            if m.offline {
                return Err(unreadable());
            }
            match s.media.offline_status(item) {
                None => src,
                // "Unreadable" is also recorded when only the picture fails to decode, and the
                // pool's source still reads the file's audio then. So open the original again:
                // if it opens, read its audio; if not, the pool's source is the silent slate.
                Some(st) if st.reason == filmcraft_render::offline::OfflineReason::Unreadable => {
                    let filmcraft_project::MediaRef::File { path } = &m.media else { return Err(unreadable()) };
                    let fresh = s.media.follow(path).ok().and_then(|file| s.media.open_file(&file, &*s.services).ok());
                    Some(fresh.ok_or_else(unreadable)?)
                }
                Some(_) => return Err(unreadable()),
            }
        }
    };
    let Some(src) = src else { return Ok(None) };
    if !src.info().has_audio() {
        return Ok(None);
    }
    let sr = filmcraft_speech::SAMPLE_RATE;
    let first = range.start.to_units_floor(sr as i64).max(0);
    let len = (range.end().to_units_floor(sr as i64) - first).max(0) as usize;
    let Ok(buf) = src.audio(first, len, sr) else { return Ok(None) };
    let mono = pick_channel(&buf.channels, channel).ok_or_else(|| {
        let n = buf.channels.len();
        bad("transcript.generate", format!("item {} has {n} audio channel{} (channels count from 0)", item.0, if n == 1 { "" } else { "s" }))
    })?;
    Ok(Some((mono, Tick::from_units(first, sr as i64))))
}

fn speech_err(e: SpeechError) -> EngineError {
    EngineError::Other(e.to_string())
}

/// The id of the model `transcript.generate` uses: the installed transcriber's, else the named
/// catalogue model (checked, not loaded).
fn model_id(s: &Session, p: &Value) -> Result<String> {
    if let Some(t) = &s.transcriber {
        return Ok(t.id());
    }
    // Settings ▸ Media Analysis & Transcription ▸ Speech model
    let model = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model);
    if filmcraft_speech::models::find(model).is_none() {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    }
    Ok(model.to_string())
}

/// The transcriber for `model` (from [`model_id`]): the installed one, else the catalogue model.
fn transcriber(s: &Session, model: &str) -> Result<Arc<dyn Transcriber>> {
    if let Some(t) = &s.transcriber {
        return Ok(t.clone());
    }
    if !filmcraft_speech::available() {
        return Err(EngineError::Other(NO_SPEECH.into()));
    }
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    filmcraft_speech::load(&dir, model).map_err(speech_err)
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
/// proxy can have different audio, so neither reuse nor populate that cache while proxies are on.
fn may_use_cache(s: &Session, item: ItemId) -> bool {
    !(s.media.use_proxies() && s.project.item(item).and_then(|it| it.as_media()).is_some_and(|m| m.proxy.is_some()))
}

/// What a cached transcript of `item` must match: the file's identity ([`current_identity`]), the
/// item's duration, the model and the options.
fn cache_key(s: &Session, item: ItemId, model: &str, opts: &Options) -> Option<crate::transcript_cache::Key> {
    let identity = current_identity(s, item)?;
    let ItemKind::Media(m) = &s.project.item(item)?.kind else { return None };
    Some(crate::transcript_cache::Key {
        identity,
        duration: m.duration().0,
        model: model.to_string(),
        language: opts.language.clone(),
        diarize: opts.diarize,
        max_speakers: if opts.diarize { opts.max_speakers } else { 0 },
    })
}

fn generate(s: &mut Session, p: &Value) -> Result<Value> {
    let channel = channel_p(p)?;
    let span = span_p(s, p)?;
    let merge = bool_p(p, "merge").unwrap_or(false);
    let explicit = p.get("items").is_some() || p.get("item").is_some();
    let items = match span {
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
    };
    if items.is_empty() {
        return Err(bad("transcript.generate", "nothing to transcribe (pass `items`, select clips, or open a sequence with audio)"));
    }
    let model = model_id(s, p)?;
    // Settings ▸ Media Analysis & Transcription: language (or auto-detect) and speaker labelling
    let ma = &s.prefs.media_analysis;
    let default_language = if ma.language_auto_detect { None } else { Some(ma.default_language.clone()) };
    let opts = Options {
        language: match str_p(p, "language") {
            Some(l) => Some(l).filter(|l| !l.is_empty() && *l != "auto").map(str::to_string),
            None => default_language,
        },
        diarize: bool_p(p, "diarize").unwrap_or(ma.speaker_labeling != "off"),
        max_speakers: u64_p(p, "maxSpeakers").map(|n| n.clamp(1, 32) as usize).unwrap_or(Options::default().max_speakers),
    };
    // Only a whole-item mix that replaces the transcript is the file's transcript; a channel, a
    // range or a merge neither reuses the media cache nor stores in it.
    let cache = transcript_cache(s).filter(|_| matches!(span, Span::Whole) && channel == Channel::Mix && !merge);
    // Loaded at the first item the cache doesn't have, so reusing never loads the model.
    let mut t: Option<Arc<dyn Transcriber>> = None;
    let mut done: Vec<(ItemId, Transcript, Vec<TimeRange>)> = Vec::new();
    let mut skipped = Vec::new();
    let mut cached = Vec::new();
    'items: for item in items {
        let ranges = media_ranges(s, item, span);
        let key = cache.as_ref().filter(|_| may_use_cache(s, item)).and_then(|_| cache_key(s, item, &model, &opts));
        if let (Some(dir), Some(key)) = (&cache, &key)
            && let Some(tr) = crate::transcript_cache::load(dir, key)
        {
            cached.push(item.0);
            done.push((item, tr, ranges));
            continue;
        }
        // The recogniser is loaded before the audio is decoded, so a model that fails to load
        // fails before a long recording is read. (One channel is read from the original, which
        // `item_audio` checks itself.)
        if channel == Channel::Mix && !s.source(item).is_some_and(|src| src.info().has_audio()) {
            skipped.push(item.0);
            continue;
        }
        let rec = match &t {
            Some(t) => t.clone(),
            None => t.insert(transcriber(s, &model)?).clone(),
        };
        // Without `merge` the result replaces the transcript; with it, the words outside the
        // transcribed ranges stay.
        let mut out = if merge { s.project.transcripts.get(&item).map(|t| (**t).clone()).unwrap_or_default() } else { Transcript::default() };
        let mut heard = false;
        // Whether every read came from the file itself: neither the offline slate's silence nor a
        // read the host deferred while still fetching the file's bytes (the web build).
        let mut from_file = true;
        for &range in &ranges {
            // A deferral flagged before this read is not this read's: it neither refuses this read
            // nor counts as one, and it is set again for whoever set it.
            let earlier = filmcraft_media::pending::take();
            let read = item_audio(s, item, range, channel);
            let deferred = filmcraft_media::pending::take();
            if earlier || deferred {
                filmcraft_media::pending::mark();
            }
            // A read the host deferred while still fetching the file's bytes (the web build) got the
            // pool's stand-in, not the file's audio. A channel, a range or a merge would splice it into
            // the transcript or replace it, so refuse; the caller retries once the bytes are here. (A
            // whole-file mix is kept as before, and not cached: `from_file` below.)
            if deferred && (channel != Channel::Mix || !matches!(span, Span::Whole) || merge) {
                return Err(bad("transcript.generate", format!("item {}: the media is still loading; transcribe it again once it has loaded", item.0)));
            }
            let Some((audio, offset)) = read? else {
                skipped.push(item.0);
                continue 'items;
            };
            from_file &= !deferred && s.media.offline_status(item).is_none();
            let mut tr = rec.transcribe(&audio, &opts, &mut |_, _| true).map_err(speech_err)?;
            tr.normalize();
            if matches!(span, Span::Whole) && !merge {
                out = tr;
            } else {
                for w in &mut tr.words {
                    w.start += offset;
                    w.end += offset;
                }
                out.splice(range, &tr).map_err(|e| bad("transcript.generate", format!("item {}: {e}", item.0)))?;
            }
            heard = true;
        }
        if !heard {
            skipped.push(item.0);
            continue;
        }
        // Stored only if the audio came from the file itself, and the file still is what the key
        // says after decoding (a cheap guard: the fingerprint covers the size and both ends, not
        // every byte).
        if let (Some(dir), Some(key)) = (&cache, &key)
            && from_file
            && current_identity(s, item) == Some(key.identity)
            && let Err(e) = crate::transcript_cache::store(dir, key, &out)
        {
            // The transcript is still used; only the next project has to transcribe it again.
            log::warn!("could not cache the transcript of item {}: {e}", item.0);
        }
        done.push((item, out, ranges));
    }
    if done.is_empty() {
        let msg =
            if matches!(span, Span::Whole) { "none of the clips has audio to transcribe" } else { "none of the clips has audio in the range to transcribe" };
        return Err(EngineError::Other(msg.into()));
    }
    let report: Vec<Value> = done
        .iter()
        .map(|(i, t, ranges)| {
            let mut v = json!({"item": i.0, "words": t.words.len(), "speakers": t.speakers.len(), "language": t.language, "source": t.source});
            if !matches!(span, Span::Whole) {
                v["ranges"] = ranges.iter().map(|r| range_json(*r)).collect();
            }
            v
        })
        .collect();
    let done: Vec<(ItemId, Transcript)> = done.into_iter().map(|(i, t, _)| (i, t)).collect();
    s.edit("Transcribe", move |pr, _| {
        for (i, t) in done {
            pr.transcripts.insert(i, Arc::new(t));
        }
        Ok(())
    })?;
    Ok(json!({"items": report, "skipped": skipped, "cached": cached}))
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
    let items: Vec<ItemId> = match ids_p(p, "items").or_else(|| u64_p(p, "item").map(|i| vec![ItemId(i)])) {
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
    json!({"i": i, "text": w.text, "start": w.start.0, "end": w.end.0, "speaker": w.speaker, "clip": w.clip.0, "item": w.item.0, "index": w.index, "confidence": w.confidence})
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let words = view_words(s, p, "transcript.inspect")?;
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
    // a clip's current word is under the Source monitor's playhead, and only while that clip is
    // open there
    let current = match item_p(p, "transcript.inspect")?.and_then(|i| media_item(s, i)) {
        None => tx::word_at(&words, s.playhead()),
        Some(media) if s.state.source_item == Some(media) => tx::word_at(&words, s.state.source_playhead),
        Some(_) => None,
    };
    Ok(json!({
        "words": words.iter().enumerate().map(|(i, w)| word_json(i, w)).collect::<Vec<_>>(),
        "paragraphs": paras,
        "speakers": speakers,
        "current": current,
        "items": s.project.transcripts.iter().map(|(i, t)| json!({"item": i.0, "words": t.words.len(), "language": t.language, "source": t.source, "speakers": t.speakers.iter().map(|k| &k.name).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    }))
}

pub(crate) fn search_options(p: &Value) -> tx::SearchOptions {
    tx::SearchOptions { whole_word: bool_p(p, "wholeWord").unwrap_or(false), match_case: bool_p(p, "matchCase").unwrap_or(false) }
}

fn search(s: &mut Session, p: &Value) -> Result<Value> {
    let q = str_p(p, "query").ok_or_else(|| bad("transcript.search", "`query` is required"))?;
    let words = view_words(s, p, "transcript.search")?;
    let hits: Vec<Value> = tx::search_with(&words, q, search_options(p))
        .into_iter()
        .map(|r| json!({"from": r.start, "to": r.end - 1, "start": words[r.start].start.0, "end": words[r.end - 1].end.0}))
        .collect();
    Ok(json!({"matches": hits}))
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
    // clicking from word to word is one undo step, not one per click
    s.edit_sequence_as("Mark Transcript Selection", Some("transcript.select"), |q, _, _| {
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
    // the cut goes to the clipboard, as the sequence's own Lift and Extract do: Paste puts the
    // words back somewhere else
    let cut = s.edit_sequence(if extract { "Extract Text" } else { "Lift Text" }, |q, ctx, st| {
        let cut = crate::commands::cut_range(q, &tg, r, ctx, st.copy_paste_sequence_markers);
        if extract {
            edit::extract(q, &tg, r, ctx);
        } else {
            edit::lift(q, &tg, r, ctx);
        }
        q.mark_in = None;
        q.mark_out = None;
        Ok(cut)
    })?;
    let copied = crate::commands::store_cut(s, cut);
    s.set_playhead(r.start);
    let mut out = range_json(r);
    out["copied"] = json!(copied);
    Ok(out)
}

/// Copy the words `from..=to` (their clips on the targeted tracks) without changing the sequence.
fn copy(s: &mut Session, p: &Value) -> Result<Value> {
    let r = range_p(s, p, "transcript.copy")?;
    let tg = s.targeting().targeted;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    // the copied pieces get ids of their own when pasted; nothing here is written to the project
    let mut next = s.project.next_id;
    let (no_limit, from_zero) = (|_: ItemId| None, |_: ItemId| Tick::ZERO);
    let mut ctx = edit::EditCtx { next_id: &mut next, media_duration: &no_limit, media_start: &from_zero, min_duration: s.sequence_rate().frame_duration() };
    let cut = crate::commands::cut_range(q, &tg, r, &mut ctx, s.state.copy_paste_sequence_markers);
    // nothing to copy: an error, and the clipboard keeps what it held (a Paste then would put
    // back something else than these words)
    let copied = crate::commands::store_cut(s, cut);
    if copied == 0 {
        return Err(EngineError::Other("no clips under those words on the targeted tracks: nothing was copied".into()));
    }
    let mut out = range_json(r);
    out["copied"] = json!(copied);
    Ok(out)
}

/// Paste the clipboard before word `at` (the word count: after the last word; absent, or 0 with
/// no words: at the playhead), pushing what follows later (`mode` `"overwrite"` writes over it
/// instead).
fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.paste";
    let insert = !second_mode_p(p, cmd, "insert", "overwrite")?;
    if s.state.clipboard.is_empty() {
        return Err(EngineError::Other("nothing to paste: cut or copy text first".into()));
    }
    let words = sequence_words(s);
    let at = match index_p(p, "at", cmd)? {
        None => s.playhead(),
        // after the last word of none: where the playhead is
        Some(0) if words.is_empty() => s.playhead(),
        Some(i) => before_word(&words, i, s.sequence_rate()).ok_or_else(|| bad(cmd, "word index out of range"))?,
    };
    s.set_playhead(at);
    crate::commands::paste(s, insert)?;
    Ok(json!({"start": at.0, "end": s.playhead().0}))
}

/// The frame words go to when they are put before word `i` (the word count: after the last
/// word): the frame at or before its start, where the word's own range starts (the nearest frame
/// can be inside the word), or after the last word the first frame at or after its end.
fn before_word(words: &[SeqWord], i: usize, rate: filmcraft_time::FrameRate) -> Option<Tick> {
    match (words.get(i), words.last()) {
        (Some(w), _) => Some(rate.snap(w.start)),
        (None, Some(last)) if i == words.len() => {
            let frame = rate.snap(last.end);
            Some(if frame < last.end { frame + rate.frame_duration() } else { frame })
        }
        _ => None,
    }
}

/// `transcript.move`: the words `from..=to` and their footage go before word `at` (the word
/// count: after the last word), as one undo step. Where they were closes up, what follows `at`
/// moves later, and the moved words are selected where they now are. The clipboard is left as it
/// was: a move is not a Cut.
fn move_words(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.move";
    let words = sequence_words(s);
    let from = index_p(p, "from", cmd)?.ok_or_else(|| bad(cmd, "`from` (a word index) is required"))?;
    let to = index_p(p, "to", cmd)?.unwrap_or(from);
    let (from, to) = (from.min(to), from.max(to));
    let at = index_p(p, "at", cmd)?.ok_or_else(|| bad(cmd, "`at` (the word to put them before) is required"))?;
    if to >= words.len() || at > words.len() {
        return Err(bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())));
    }
    if (from..=to + 1).contains(&at) {
        return Err(bad(cmd, "the words are already there: `at` is one of them or the word after them"));
    }
    let rate = s.sequence_rate();
    let r = tx::word_range(&words, from, to, rate).ok_or_else(|| bad(cmd, "word index out of range"))?;
    let dest = before_word(&words, at, rate).ok_or_else(|| bad(cmd, "word index out of range"))?;
    // where that is once the moved words' gap has closed (a word shorter than a frame can share
    // the moved words' first or last frame: it goes to their edge)
    let dest = if dest >= r.end() {
        dest - r.duration
    } else if dest > r.start {
        r.start
    } else {
        dest
    };
    let n = to - from;
    let (new_from, new_to) = if at > to { (at - n - 1, at - 1) } else { (at, at + n) };
    let kept = (s.state.clipboard.clone(), s.state.clipboard_markers.clone(), s.state.clipboard_transitions.clone(), s.state.caption_clipboard.clone());
    let out = s.edit_group("Move Text", |s| {
        let cut = extract_or_lift(s, &json!({"from": from, "to": to}), true)?;
        if cut["copied"].as_u64() == Some(0) {
            return Err(EngineError::Other("no clips under those words on the targeted tracks".into()));
        }
        s.set_playhead(dest);
        crate::commands::paste(s, true)?;
        let end = s.playhead();
        // the moved words, selected where they landed (In and Out on them)
        let words = sequence_words(s);
        if new_to < words.len() {
            select(s, &json!({"from": new_from, "to": new_to}))?;
        }
        Ok(json!({"from": new_from, "to": new_to, "start": dest.0, "end": end.0}))
    });
    (s.state.clipboard, s.state.clipboard_markers, s.state.clipboard_transitions, s.state.caption_clipboard) = kept;
    out
}

fn rename_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("transcript.renameSpeaker", "`name` is required"))?.to_string();
    // `item`: that clip's transcript only. One that names no transcript is refused: read as
    // absent, the rename would go to every transcript.
    let item = match item_p(p, "transcript.renameSpeaker")? {
        Some(i) => Some(
            media_item(s, i).filter(|m| s.project.transcripts.contains_key(m)).ok_or_else(|| bad("transcript.renameSpeaker", "the item has no transcript"))?,
        ),
        None => None,
    };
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

/// Remove `ranges` from the timeline: `mode` `"extract"` (the default) closes the gaps, `"lift"`
/// leaves them.
fn remove_ranges(s: &mut Session, cmd: &str, label: &str, p: &Value, ranges: Vec<TimeRange>) -> Result<Value> {
    let lift = second_mode_p(p, cmd, "extract", "lift")?;
    let n = ranges.len();
    if n == 0 {
        return Ok(json!({"removed": 0, "ticks": 0}));
    }
    let total = s.edit_sequence(label, |q, ctx, _| Ok(if lift { tx::lift_ranges(q, ranges, ctx) } else { tx::ripple_delete_ranges(q, ranges, ctx) }))?;
    Ok(json!({"removed": n, "ticks": total.0, "seconds": total.0 as f64 / TICKS_PER_SECOND as f64}))
}

/// Word indices from the array `k`: `None` when the key is absent or null (every one), an empty
/// array for none. Anything else (one number instead of an array, an entry that is not a word
/// index) is refused: read as absent, it would remove every one instead of those named.
fn indices_p(p: &Value, k: &str, cmd: &str) -> Result<Option<Vec<usize>>> {
    let Some(v) = p.get(k).filter(|v| !v.is_null()) else { return Ok(None) };
    let refused = || bad(cmd, format!("`{k}` is a list of word indices, such as [3]"));
    v.as_array().ok_or_else(refused)?.iter().map(|x| whole(x).ok_or_else(refused)).collect::<Result<Vec<_>>>().map(Some)
}

/// The filler words from `fillers`: the default list when the key is absent or null. Anything
/// else that is not a list of words (one word instead of a list, an entry that is not text) is
/// refused: read as absent, it would remove every default filler instead of those named.
pub(crate) fn fillers_p(p: &Value, cmd: &str) -> Result<Vec<String>> {
    let Some(v) = p.get("fillers").filter(|v| !v.is_null()) else { return Ok(tx::DEFAULT_FILLERS.iter().map(|f| f.to_string()).collect()) };
    let refused = || bad(cmd, "`fillers` is a list of words, such as [\"um\", \"you know\"]");
    v.as_array().ok_or_else(refused)?.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(refused)).collect()
}

pub(crate) fn min_pause_p(p: &Value) -> Tick {
    Tick::from_seconds_f64(f64_p(p, "minSeconds").unwrap_or(1.0).max(0.0))
}

fn remove_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let keep = Tick::from_seconds_f64(f64_p(p, "keepSeconds").unwrap_or(0.15).max(0.0));
    // `after`: only the pauses that follow these words (one result of a review, or a few)
    let only = indices_p(p, "after", "transcript.removePauses")?;
    let ranges = tx::pause_ranges(&words, min_pause_p(p), keep, s.sequence_rate())
        .into_iter()
        .filter(|(i, _)| only.as_ref().is_none_or(|o| o.contains(i)))
        .map(|(_, r)| r)
        .collect();
    remove_ranges(s, "transcript.removePauses", "Remove Pauses", p, ranges)
}

fn remove_fillers(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    // `at`: only the filler words that start at these words
    let only = indices_p(p, "at", "transcript.removeFillers")?;
    let hits: Vec<_> = tx::find_fillers(&words, &fillers_p(p, "transcript.removeFillers")?)
        .into_iter()
        .filter(|h| only.as_ref().is_none_or(|o| o.contains(&h.start)))
        .collect();
    let ranges = tx::filler_ranges(&words, &hits, s.sequence_rate());
    remove_ranges(s, "transcript.removeFillers", "Remove Filler Words", p, ranges)
}

/// Remove every search result (or only those starting at the words `at`) from the timeline.
fn remove_matches(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.removeMatches";
    let q = str_p(p, "query").filter(|q| !q.trim().is_empty()).ok_or_else(|| bad(cmd, "`query` is required"))?;
    let words = sequence_words(s);
    let only = indices_p(p, "at", cmd)?;
    let hits: Vec<_> = tx::search_with(&words, q, search_options(p)).into_iter().filter(|h| only.as_ref().is_none_or(|o| o.contains(&h.start))).collect();
    let ranges = tx::filler_ranges(&words, &hits, s.sequence_rate());
    remove_ranges(s, cmd, "Remove Search Results", p, ranges)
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
    // a filler mark is not something anyone reads
    let words: Vec<SeqWord> = words.into_iter().filter(|w| w.text != filmcraft_project::transcript::FILLER_MARK).collect();
    let blocks = tx::caption_blocks(&words, &rules, s.sequence_rate());
    if blocks.is_empty() {
        return Err(bad("transcript.createCaptions", "the transcript has no text to caption (only filler marks)"));
    }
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
        "available": filmcraft_speech::available(),
        "default": filmcraft_speech::models::DEFAULT_MODEL,
        "dir": dir.as_ref().map(|d| d.to_string_lossy().to_string()),
        "models": filmcraft_speech::models::catalogue().iter().map(|m| json!({
            "id": m.id, "name": m.name, "multilingual": m.multilingual, "description": m.description,
            "license": m.license, "source": m.source, "size": m.size(),
            "installed": dir.as_ref().is_some_and(|d| filmcraft_speech::models::installed(d, m)),
        })).collect::<Vec<_>>(),
    }))
}

/// Download a catalogue model into `<data dir>/models` (feature `speech-download`). Hosts show
/// the size, source and licence (`transcript.models`) and ask before running this.
fn download_model(_: &mut Session, p: &Value) -> Result<Value> {
    let id = str_p(p, "model").unwrap_or(filmcraft_speech::models::DEFAULT_MODEL);
    let m = filmcraft_speech::models::find(id).ok_or_else(|| speech_err(SpeechError::UnknownModel(id.into())))?;
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    #[cfg(feature = "speech-download")]
    {
        filmcraft_speech::models::download(&dir, m, &mut |_, _, _| true).map_err(speech_err)?;
        Ok(json!({"model": m.id, "dir": filmcraft_speech::models::model_dir(&dir, m).to_string_lossy()}))
    }
    #[cfg(not(feature = "speech-download"))]
    {
        let _ = (m, dir);
        Err(EngineError::Other("model downloads are not available in this build (built without the `speech-download` feature)".into()))
    }
}

pub fn commands() -> Vec<CommandSpec> {
    let mut v = base_commands();
    v.extend(edits::commands());
    v.extend(files::commands());
    v.extend(sections::commands());
    v
}

fn base_commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.generate",
            "Transcribe…",
            &["Sequence", "Transcript"],
            r#"{"items":[id]?,"model":"whisper-base"?,"language":"en|auto"?,"diarize":bool?,"maxSpeakers":n?,"channel":n|"mix"?,"range":{"start":tick,"end":tick}?,"inOut":bool?,"merge":bool?}"#,
            can_transcribe,
            generate,
            true,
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
        spec(
            "transcript.inspect",
            "Inspect Transcript",
            &[],
            r#"{"paragraphGapSeconds":f?,"item":id? (that clip's transcript, media time)}"#,
            always,
            inspect,
            false,
        ),
        spec("transcript.search", "Search Transcript", &[], r#"{"query":str,"wholeWord":bool?,"matchCase":bool?,"item":id?}"#, always, search, false),
        spec("transcript.models", "List Speech Models", &[], "{}", always, models, false),
        spec("transcript.downloadModel", "Download Speech Model", &[], r#"{"model":"whisper-base"?}"#, can_download, download_model, true),
        spec("transcript.select", "Mark Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, select, true),
        spec("transcript.extract", "Extract Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, true), true),
        spec("transcript.lift", "Lift Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, false), true),
        spec("transcript.copy", "Copy Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, copy, true),
        spec(
            "transcript.move",
            "Move Selected Text",
            &[],
            r#"{"from":word,"to":word?,"at":word (the word count: after the last word)}"#,
            has_transcript,
            move_words,
            true,
        ),
        spec(
            "transcript.paste",
            "Paste Text",
            &[],
            r#"{"at":word? (before this word; the word count: after the last),"mode":"insert|overwrite"?}"#,
            has_seq,
            paste,
            true,
        ),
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
            r#"{"minSeconds":f?,"keepSeconds":f?,"mode":"extract|lift"?,"after":[word]? (only the pauses after these words)}"#,
            has_transcript,
            remove_pauses,
            true,
        ),
        spec(
            "transcript.removeFillers",
            "Remove Filler Words",
            &["Sequence", "Transcript"],
            r#"{"fillers":[str]?,"mode":"extract|lift"?,"at":[word]? (only the filler words starting at these words)}"#,
            has_transcript,
            remove_fillers,
            true,
        ),
        spec(
            "transcript.removeMatches",
            "Remove Search Results",
            &[],
            r#"{"query":str,"wholeWord":bool?,"matchCase":bool?,"mode":"extract|lift"?,"at":[word]? (only the results starting at these words)}"#,
            has_transcript,
            remove_matches,
            true,
        ),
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
#[path = "transcript/tests.rs"]
mod edit_tests;
