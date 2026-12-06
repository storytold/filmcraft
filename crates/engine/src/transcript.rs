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

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use filmcraft_edit as edit;
use filmcraft_edit::transcript::{self as tx, CaptionRules, SeqWord};
use filmcraft_project::{CaptionFormat, CaptionTrack, ClipId, ItemId, ItemKind, MediaRef, Project, TrackId, Transcript};
use filmcraft_speech::{Options, SpeechError, Transcriber};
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
    filmcraft_speech::available()
}

/// The words of the active sequence's transcript.
pub fn sequence_words(s: &Session) -> Vec<SeqWord> {
    match s.active_sequence() {
        Some(q) => tx::sequence_words(q, &s.project.transcripts),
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

/// The longest media item `transcript.generate` reads: 6 hours of mono 16 kHz audio is about 1.4 GB.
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

/// One media item to transcribe: its readable source and how to read it.
struct TranscribeWork {
    name: String,
    src: filmcraft_media::SharedSource,
    /// Length in speech-rate samples.
    len: i64,
    /// Samples decoded per read (see [`audio_chunk_frames`]).
    chunk: i64,
    /// The recording's identity for the resume store (file path, size and modification time, or
    /// the item id).
    identity: String,
}

/// What to transcribe for `item`: `Ok(None)` when it has no audio, `Err` when its audio cannot be
/// read (offline, still loading, longer than [`MAX_TRANSCRIBE_SECONDS`], an impossible channel count).
fn item_source(s: &Session, item: ItemId) -> std::result::Result<Option<TranscribeWork>, String> {
    let Some(project_item) = s.project.item(item) else { return Ok(None) };
    let dur = match &project_item.kind {
        ItemKind::Media(m) => m.duration(),
        _ => return Ok(None),
    };
    if project_item.as_media().is_some_and(|media| media.offline) {
        return Err(format!("{}: media is offline", project_item.name));
    }
    let name = project_item.name.clone();
    // The pending flag is thread-local and may have been left by another media request.
    let _ = filmcraft_media::pending::take();
    let Some(mut src) = s.source(item) else {
        if filmcraft_media::pending::take() {
            return Err(format!("{name}: media is still loading"));
        }
        return Ok(None);
    };
    if filmcraft_media::pending::take() {
        return Err(format!("{name}: media is still loading"));
    }
    // The recorded status may belong to the missing original even when resolve selected a live
    // proxy. Only the resolved source tells us whether this read would return the silent slate.
    let offline_status = s.media.offline_status(item);
    if src.is_offline_slate() {
        let detail = offline_status.as_ref().map_or_else(|| "offline fallback source".to_string(), |offline| offline.error.clone());
        return Err(format!("{name}: media is offline: {detail}"));
    }
    if let Some(offline) = offline_status.filter(|offline| offline.reason == filmcraft_render::offline::OfflineReason::Unreadable) {
        // Unreadable is also recorded when a readable file's video decoder fails. Re-open the
        // original to distinguish that wrapper (which forwards audio) from a silent SlateSource.
        let Some(MediaRef::File { path }) = project_item.as_media().map(|media| &media.media) else {
            return Err(format!("{name}: media is offline: {}", offline.error));
        };
        let path = s.media.follow(path).map_err(|e| format!("{name}: media is offline: {e}"))?;
        let _ = filmcraft_media::pending::take();
        let reopened = s.media.open_file(&path, &*s.services);
        if filmcraft_media::pending::take() {
            return Err(format!("{name}: media is still loading"));
        }
        src = reopened.map_err(|e| format!("{name}: cannot read its audio source: {e}"))?;
    }
    if !src.info().has_audio() {
        return Ok(None);
    }
    let rate = i64::from(filmcraft_speech::SAMPLE_RATE);
    let len = dur.to_units_floor(rate).max(0);
    if len > MAX_TRANSCRIBE_SECONDS.saturating_mul(rate) {
        return Err(format!("{name}: longer than {} hours, too long to transcribe in one go", MAX_TRANSCRIBE_SECONDS / 3600));
    }
    let audio_info = src.audio_info();
    let channels = audio_info.map_or(1, |audio| audio.channels);
    let source_rate = audio_info.map_or(filmcraft_media::MAX_AUDIO_SAMPLE_RATE, |audio| audio.sample_rate);
    let chunk =
        audio_chunk_frames(rate, source_rate, channels).ok_or_else(|| format!("{name}: invalid audio format ({source_rate} Hz, {channels} channels)"))?;
    let identity = match project_item.as_media().map(|media| &media.media) {
        Some(MediaRef::File { path }) => {
            let read_path = s.media.proxy_audio_path(item, &src).unwrap_or_else(|| path.clone());
            let path = s.media.follow(&read_path).unwrap_or(read_path);
            let meta = std::fs::metadata(&path).ok();
            let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
            let modified = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            format!("{path}|{size}|{modified}")
        }
        Some(MediaRef::Generator(generator)) => generator_identity(generator),
        _ => format!("item:{}", item.0),
    };
    Ok(Some(TranscribeWork { name, src, len, chunk, identity }))
}

fn generator_identity(generator: &filmcraft_media::Generator) -> String {
    format!("generator:{generator:?}")
}

#[cfg(test)]
pub(crate) fn test_item_source_identity(s: &Session, item: ItemId) -> std::result::Result<Option<String>, String> {
    item_source(s, item).map(|work| work.map(|work| work.identity))
}

/// The mono speech-rate samples `from..from + len` of `w`, read piece by piece and downmixed as
/// they arrive.
fn decode_range(w: &TranscribeWork, from: i64, len: i64) -> std::result::Result<Vec<f32>, String> {
    let name = &w.name;
    let sr = filmcraft_speech::SAMPLE_RATE;
    let from = from.max(0);
    let end = from.saturating_add(len.max(0)).min(w.len);
    let mut out: Vec<f32> = Vec::new();
    out.try_reserve_exact(usize::try_from(end - from).unwrap_or(0)).map_err(|e| format!("{name}: not enough memory for its audio ({e})"))?;
    let mut start = from;
    while start < end {
        let frames = usize::try_from(w.chunk.min(end - start)).unwrap_or(0);
        if frames == 0 {
            break;
        }
        let buf = w.src.audio(start, frames, sr).map_err(|e| format!("{name}: cannot read its audio: {e}"))?;
        out.extend(filmcraft_speech::downmix(&buf.channels));
        start = start.saturating_add(w.chunk);
    }
    Ok(out)
}

fn speech_err(e: SpeechError) -> EngineError {
    EngineError::Other(e.to_string())
}

/// The transcriber to use: the installed one, else the named catalogue model.
fn transcriber(s: &Session, p: &Value) -> Result<Arc<dyn Transcriber>> {
    if let Some(t) = &s.transcriber {
        return Ok(t.clone());
    }
    // Settings ▸ Media Analysis & Transcription ▸ Speech model
    let model = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model);
    if filmcraft_speech::models::find(model).is_none() {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    }
    if !filmcraft_speech::available() {
        return Err(EngineError::Other(NO_SPEECH.into()));
    }
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    filmcraft_speech::load(&dir, model).map_err(speech_err)
}

fn generate(s: &mut Session, p: &Value) -> Result<Value> {
    let items = targets(s, p);
    if items.is_empty() {
        return Err(bad("transcript.generate", "nothing to transcribe (pass `items`, select clips, or open a sequence with audio)"));
    }
    let requested_part_seconds = requested_part_seconds(p, "transcript.generate")?;
    let t = transcriber(s, p)?;
    let opts = options(s, p);
    let model = t.id();
    let requested = match str_p(p, "mode") {
        None | Some("auto") => None,
        Some(m) => Some(crate::transcript_long::Mode::parse(m).ok_or_else(|| bad("transcript.generate", "`mode` is auto, whole or segmented"))?),
    };
    let available = available_memory(s);
    crate::transcript_long::cleanup_old();
    let mut done: Vec<(ItemId, Transcript, Option<crate::transcript_long::Store>)> = Vec::new();
    let mut skipped = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for item in items {
        let w = match item_source(s, item) {
            Ok(Some(w)) => w,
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
        let key = store_key(&w, &model, &opts);
        let plan = plan_for(&w, &key, &model, available, requested_part_seconds);
        let mode = requested.unwrap_or(plan.recommended);
        let (mut tr, store) = match mode {
            crate::transcript_long::Mode::Segmented => match transcribe_in_parts(&w, &key, t.as_ref(), &opts, plan.part_seconds) {
                Ok(parts) => (parts.transcript, parts.store),
                Err(PartsError::Speech(e)) => return Err(speech_err(e)),
                Err(PartsError::Read(e)) => {
                    log::warn!("transcript.generate: {e}");
                    skipped.push(item.0);
                    unreadable.push(e);
                    continue;
                }
            },
            crate::transcript_long::Mode::Whole => {
                let audio = match decode_range(&w, 0, w.len) {
                    Ok(audio) => audio,
                    Err(e) => {
                        log::warn!("transcript.generate: {e}");
                        skipped.push(item.0);
                        unreadable.push(e);
                        continue;
                    }
                };
                (t.transcribe(&audio, &opts, &mut |_, _| true).map_err(speech_err)?, None)
            }
        };
        tr.normalize();
        done.push((item, tr, store));
    }
    if done.is_empty() {
        // say why a clip with audio could not be read, not that there was no audio
        if let Some(e) = unreadable.first() {
            return Err(EngineError::Other(e.clone()));
        }
        return Err(EngineError::Other("none of the clips has audio to transcribe".into()));
    }
    let report: Vec<Value> = done
        .iter()
        .map(|(i, t, _)| json!({
            "item": i.0,
            "words": t.words.len(),
            "speakers": t.speakers.len(),
            "speakerLabels": t.speakers.iter().map(|speaker| &speaker.name).collect::<Vec<_>>(),
            "warnings": t.speakers.iter().filter(|speaker| speaker.name.contains("speaker labeling degraded")).map(|speaker| &speaker.name).collect::<Vec<_>>(),
            "language": t.language,
            "source": t.source
        }))
        .collect();
    let stores: Vec<_> = done.iter_mut().filter_map(|(_, _, store)| store.take()).collect();
    s.edit("Transcribe", move |pr, _| {
        for (i, t, _) in done {
            pr.transcripts.insert(i, Arc::new(t));
        }
        Ok(())
    })?;
    for store in stores {
        store.remove();
    }
    Ok(json!({"items": report, "skipped": skipped, "errors": unreadable}))
}

/// Settings ▸ Media Analysis & Transcription (language or auto-detect, speaker labelling) and the
/// command's own `language`, `diarize` and `maxSpeakers`.
fn options(s: &Session, p: &Value) -> Options {
    let ma = &s.prefs.media_analysis;
    let default_language = if ma.language_auto_detect { None } else { Some(ma.default_language.clone()) };
    Options {
        language: match str_p(p, "language") {
            Some(l) => Some(l).filter(|l| !l.is_empty() && *l != "auto").map(str::to_string),
            None => default_language,
        },
        diarize: bool_p(p, "diarize").unwrap_or(ma.speaker_labeling != "off"),
        max_speakers: u64_p(p, "maxSpeakers").map(|n| n.clamp(1, 32) as usize).unwrap_or(Options::default().max_speakers),
    }
}

/// Physical memory free for a transcription: what the host reports ([`Session::memory_probe`])
/// minus Settings ▸ Memory ▸ RAM reserved for other applications. `None` when the host cannot tell.
fn available_memory(s: &Session) -> Option<u64> {
    let free = (s.memory_probe?)()?;
    Some(free.saturating_sub(u64::from(s.prefs.memory.ram_reserved_gb).saturating_mul(1 << 30)))
}

/// The resume store's key: the recording, model, language, speaker labelling (with its speaker
/// limit) and length, so parts made with other settings are never reused.
fn store_key(w: &TranscribeWork, model: &str, opts: &Options) -> String {
    let language = opts.language.clone().unwrap_or_default();
    let speakers = if opts.diarize { format!("d{}", opts.max_speakers) } else { "-".into() };
    crate::transcript_long::key(&[&w.identity, model, &language, &speakers, &w.len.to_string()])
}

fn plan_for(w: &TranscribeWork, key: &str, model: &str, available: Option<u64>, requested_part_seconds: u64) -> crate::transcript_long::Plan {
    let total = u64::try_from(w.len).unwrap_or(0);
    let resumed = crate::transcript_long::Store::open(key).and_then(|st| st.done_samples(total));
    crate::transcript_long::plan(total, model, available, resumed, requested_part_seconds)
}

fn requested_part_seconds(p: &Value, cmd: &str) -> Result<u64> {
    match p.get("partSeconds") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .filter(|seconds| matches!(*seconds, 0 | crate::transcript_long::PART_SECONDS))
            .ok_or_else(|| bad(cmd, format!("`partSeconds` must be 0 (automatic) or {}", crate::transcript_long::PART_SECONDS))),
    }
}

/// `transcript.plan`: for the clips Transcribe would read, how long they are, the memory a one-pass
/// run needs and has, whether an unfinished run can continue, and which way the table recommends.
/// The top-level fields describe the longest clip (what a host asks about).
fn plan_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let requested_part_seconds = requested_part_seconds(p, "transcript.plan")?;
    let model = match &s.transcriber {
        Some(t) => t.id(),
        None => str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model).to_string(),
    };
    let opts = options(s, p);
    let available = available_memory(s);
    let targets = targets(s, p);
    let selected_count = targets.len();
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut longest: Option<(f64, Value)> = None;
    for item in targets {
        let w = match item_source(s, item) {
            Ok(Some(work)) => work,
            Ok(None) => continue,
            Err(reason) => {
                errors.push(json!({"item": item.0, "reason": reason}));
                continue;
            }
        };
        let key = store_key(&w, &model, &opts);
        let pl = plan_for(&w, &key, &model, available, requested_part_seconds);
        let v = json!({
            "item": item.0,
            "durationSeconds": pl.duration_seconds,
            "needBytes": pl.need_bytes,
            "availableBytes": pl.available_bytes,
            "partSeconds": pl.part_seconds,
            "parts": pl.parts,
            "recommended": pl.recommended.name(),
            "reasonCode": pl.reason,
            "resume": pl.resume.map(|(done, total)| json!({"doneSeconds": done, "totalSeconds": total})),
            "askUser": pl.ask_user,
            "model": model,
        });
        if longest.as_ref().is_none_or(|(d, _)| pl.duration_seconds > *d) {
            longest = Some((pl.duration_seconds, v.clone()));
        }
        items.push(v);
    }
    let mut out = longest.map_or_else(|| json!({"askUser": false}), |(_, v)| v);
    if let Some(o) = out.as_object_mut() {
        o.insert("items".into(), json!(items));
        o.insert("errors".into(), json!(errors));
        o.insert("selectedItemCount".into(), json!(selected_count));
    }
    Ok(out)
}

enum PartsError {
    /// The audio could not be read: the item is skipped like an unreadable one.
    Read(String),
    /// The recogniser failed: the command fails, keeping the parts saved so far.
    Speech(SpeechError),
}

struct CompletedParts {
    transcript: Transcript,
    store: Option<crate::transcript_long::Store>,
}

/// Transcribe `w` in parts of about ten minutes ([`crate::transcript_long`]): each part is decoded,
/// transcribed, shifted to its place and saved before the next, so memory stays at one part and a
/// run that stops continues from its last saved part. With auto-detect, the language the first
/// part finds is kept for the others. Completed part stores are returned and removed only after
/// the project edit commits.
fn transcribe_in_parts(
    w: &TranscribeWork,
    key: &str,
    t: &dyn Transcriber,
    opts: &Options,
    part_seconds: u64,
) -> std::result::Result<CompletedParts, PartsError> {
    use crate::transcript_long::{CUT_SEARCH_SECONDS, Store, cut_point, merge_part};
    let rate = u64::from(filmcraft_speech::SAMPLE_RATE);
    let total = u64::try_from(w.len).unwrap_or(0);
    let store = Store::open(key);
    let (mut all, mut start, mut language) = match store.as_ref().and_then(|st| st.load(total)) {
        Some(r) => (r.transcript, r.next_start, r.language),
        None => (Transcript::default(), 0, String::new()),
    };
    // A resumed run starts at its manifest boundary even when today's memory estimate changes.
    let part = part_seconds.saturating_mul(rate).max(1);
    while start < total {
        let span = (total - start).min(part);
        let audio = decode_range(w, i64::try_from(start).unwrap_or(i64::MAX), i64::try_from(span).unwrap_or(i64::MAX)).map_err(PartsError::Read)?;
        // the last part keeps everything; the others end at the quietest point near their end
        let cut = if start + span < total && span > CUT_SEARCH_SECONDS * rate { cut_point(&audio) } else { audio.len() };
        let piece = audio.get(..cut).unwrap_or(&audio);
        let mut o = opts.clone();
        if o.language.is_none() && !language.is_empty() {
            o.language = Some(language.clone());
        }
        let tr = t.transcribe(piece, &o, &mut |_, _| true).map_err(PartsError::Speech)?;
        if language.is_empty() {
            language = tr.language.clone();
        }
        let end = (start + cut as u64).max(start + 1);
        let mut shifted = Transcript::default();
        merge_part(&mut shifted, tr, start);
        if let Some(st) = &store
            && let Err(e) = st.save_part(total, &language, start, end, &shifted)
        {
            log::warn!("transcript.generate: cannot save part {} for resuming: {e}", start / part + 1);
        }
        merge_part(&mut all, shifted, 0);
        start = end;
    }
    if all.language.is_empty() {
        all.language = language;
    }
    Ok(CompletedParts { transcript: all, store })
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
    vec![
        spec(
            "transcript.generate",
            "Transcribe…",
            &["Sequence", "Transcript"],
            r#"{"items":[id]?,"model":"whisper-base"?,"language":"en|auto"?,"diarize":bool?,"maxSpeakers":n?,"mode":"auto|whole|segmented"=auto,"partSeconds":0|600=0}"#,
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
        spec(
            "transcript.plan",
            "Plan Transcription",
            &[],
            r#"{"items":[id]?,"model":str?,"language":str?,"diarize":bool?,"maxSpeakers":n?,"partSeconds":0|600=0}"#,
            always,
            plan_cmd,
            false,
        ),
        spec("transcript.downloadModel", "Download Speech Model", &[], r#"{"model":"whisper-base"?}"#, can_download, download_model, true),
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

#[cfg(test)]
mod tests {
    use super::{
        ItemId, MAX_AUDIO_CHUNK_BYTES, Options, Session, Transcript, audio_chunk_frames, audio_chunk_frames_with_usize_limit, generator_identity, item_source,
        store_key, transcribe_in_parts,
    };
    use filmcraft_media::MediaSource as _;
    use filmcraft_time::Tick;

    #[test]
    fn generator_resume_identity_includes_generator_parameters() {
        let a = filmcraft_media::Generator::Tone { hz: 440.0, db: -6.0 };
        let b = filmcraft_media::Generator::Tone { hz: 880.0, db: -6.0 };
        assert_ne!(generator_identity(&a), generator_identity(&b));
    }

    #[test]
    fn segmented_parts_remain_saved_until_the_project_edit_commits() {
        let dir = tempfile::tempdir().unwrap();
        crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().to_path_buf()));
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let item = session.execute("file.newBarsAndTone", serde_json::json!({"seconds": 25.0 * 60.0})).unwrap()["item"].as_u64().unwrap();
        let work = item_source(&session, ItemId(item)).unwrap().unwrap();
        let options = Options::default();
        let key = store_key(&work, "fixed", &options);
        let transcriber = filmcraft_speech::FixedTranscriber {
            transcript: Transcript { words: vec![filmcraft_project::Word::new("saved", Tick::ZERO, Tick::from_seconds_f64(0.5))], ..Default::default() },
            id: "fixed".into(),
        };
        let completed = transcribe_in_parts(&work, &key, &transcriber, &options, crate::transcript_long::PART_SECONDS)
            .unwrap_or_else(|_| panic!("segmented recognition succeeds"));
        let store = crate::transcript_long::Store::open(&key).unwrap();
        assert_eq!(store.done_samples(work.len as u64), Some(work.len as u64));
        assert!(!completed.transcript.words.is_empty());
        crate::transcript_long::TEST_ROOT.with(|root| *root.borrow_mut() = None);
    }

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
}
