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

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, str_p, u64_p};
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
        Channel::Mix => Some(asr::downmix(channels)),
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
    let sr = asr::SAMPLE_RATE;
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
    if asr::models::find(model).is_none() {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    }
    Ok(model.to_string())
}

/// The transcriber for `model` (from [`model_id`]): the installed one, else the catalogue model.
fn transcriber(s: &Session, model: &str) -> Result<Arc<dyn Transcriber>> {
    if let Some(t) = &s.transcriber {
        return Ok(t.clone());
    }
    if !asr::available() {
        return Err(EngineError::Other(NO_SPEECH.into()));
    }
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    asr::load(&dir, model).map_err(|e| load_error(&dir, e))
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
pub(crate) fn load_error(dir: &std::path::Path, e: SpeechError) -> EngineError {
    let SpeechError::NotInstalled(id) = e else { return speech_err(e) };
    if let Some(m) = asr::models::find(&id).filter(|m| crate::speech_models::present(dir, m).1) {
        set_damaged(m.id, true);
        return EngineError::Other(format!(
            "a file of the speech model `{id}` is damaged (its checksum does not match): Transcribe again to download it again, or run transcript.downloadModel"
        ));
    }
    EngineError::Other(format!(
        "the speech model `{id}` is not downloaded: Transcribe in the Text panel offers to download it, or run transcript.downloadModel"
    ))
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
            let mut tr = from_asr(rec.transcribe(&audio, &opts, &mut |_, _| true).map_err(speech_err)?);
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
    let q = str_p(p, "query").ok_or_else(|| bad("transcript.search", "`query` is required"))?;
    let words = sequence_words(s);
    let hits: Vec<Value> = tx::search(&words, q)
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

/// [`selected_model`] without the checksums: the chosen model, its bytes on disk and whether every
/// file is there by size. Cheap enough for a click handler.
pub fn selected_model_present(s: &Session) -> Option<(&'static asr::models::ModelInfo, u64, bool)> {
    if s.transcriber.is_some() {
        return None;
    }
    model_status(&s.prefs.media_analysis.whisper_model)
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
        spec("transcript.inspect", "Inspect Transcript", &[], r#"{"paragraphGapSeconds":f?}"#, always, inspect, false),
        spec("transcript.search", "Search Transcript", &[], r#"{"query":str}"#, always, search, false),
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
