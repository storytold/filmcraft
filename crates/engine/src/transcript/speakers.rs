//! Correcting a transcript by hand, and labelling its speakers again without recognising it again:
//! `transcript.correctWord`, `transcript.assignSpeaker` and `transcript.identifySpeakers`.
//!
//! Words are addressed by the media item's transcript (`item`) and the word's index in it, which
//! `transcript.inspect` lists as `index` next to its sequence position. An optional `expected`
//! snapshot makes a correction made from an older view fail instead of changing other words.

use std::sync::Arc;

use serde_json::{Value, json};

use craft_asr::transcribe::diarize;
use filmcraft_project::{ItemId, Speaker, Transcript};
use filmcraft_time::{Tick, TimeRange};

use super::{
    AudioSource, Basis, Channel, PendingResults, PendingTranscribe, RangeError, Recognised, Span, apply_transcripts, audio_source, basis, lock, media_item,
    media_ranges, read_audio, running_job, targets,
};
use crate::commands::{bad, bool_p, checked_u64_p, str_p};
use crate::{EngineError, Result, Session};

/// The longest speaker name, in bytes.
pub(super) const MAX_NAME_BYTES: usize = 256;
/// The most speakers a transcript gets by hand (`transcript.assignSpeaker` with a new `name`).
pub(super) const MAX_SPEAKERS: usize = 64;
/// The most words one `transcript.assignSpeaker` names.
pub(super) const MAX_ASSIGNED_WORDS: usize = 10_000;
/// The longest corrected word, in bytes.
pub(super) const MAX_WORD_BYTES: usize = 1024;
/// `transcript.identifySpeakers`' `maxSpeakers`: the range, and the default.
const MAX_IDENTIFIED: u64 = 32;
const DEFAULT_IDENTIFIED: u64 = 6;

/// `name`: a speaker name, trimmed, nonempty, at most [`MAX_NAME_BYTES`] and without control characters.
pub(super) fn speaker_name(p: &Value, cmd: &str) -> Result<String> {
    str_p(p, "name")
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.len() <= MAX_NAME_BYTES && !n.chars().any(char::is_control))
        .map(str::to_string)
        .ok_or_else(|| bad(cmd, format!("`name` must be a nonempty speaker name of at most {MAX_NAME_BYTES} bytes, without control characters")))
}

/// `item` as a media item with a transcript, and a copy of that transcript to change.
fn transcript_of(s: &Session, p: &Value, cmd: &str) -> Result<(ItemId, Transcript)> {
    let asked = checked_u64_p(p, "item").map(ItemId).ok_or_else(|| bad(cmd, "`item` is required"))?;
    let item = media_item(s, asked).ok_or_else(|| bad(cmd, "no such media item"))?;
    let t = s.project.transcripts.get(&item).ok_or_else(|| bad(cmd, "the item has no transcript"))?;
    Ok((item, (**t).clone()))
}

/// `transcript.correctWord`: one word's spelling. Its timing and speaker stay; it counts as
/// certain from now on (confidence 1). One undo step; nothing changes when the text is the same.
pub(super) fn correct_word(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "transcript.correctWord";
    let (item, mut t) = transcript_of(s, p, CMD)?;
    let index = checked_u64_p(p, "index")
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| bad(CMD, "`index` (the word's index in the item's transcript) is required"))?;
    let text = str_p(p, "text")
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.len() <= MAX_WORD_BYTES && !t.chars().any(|c| c.is_whitespace() || c.is_control()))
        .ok_or_else(|| bad(CMD, format!("`text` must be one word of at most {MAX_WORD_BYTES} bytes, without spaces")))?
        .to_string();
    let words = t.words.len();
    let word = t.words.get_mut(index).ok_or_else(|| bad(CMD, format!("word index out of range (the transcript has {words} words)")))?;
    if str_p(p, "expected").is_some_and(|expected| expected != word.text) {
        return Err(bad(CMD, "the word has changed since it was read: read the transcript again"));
    }
    if word.text == text && word.confidence == 1.0 {
        return Ok(json!({"item": item.0, "index": index, "changed": false}));
    }
    word.text = text;
    word.confidence = 1.0;
    t.check().map_err(|e| bad(CMD, e))?;
    s.edit("Correct Transcript Word", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "index": index, "changed": true}))
}

/// `transcript.assignSpeaker`: the words `indices` of one item's transcript to an existing
/// `speaker` (its index), to no speaker (`speaker: null`), or to the speaker called `name`, added
/// when the transcript has none by that name. Only those words change, so a passage cut apart in
/// the sequence never takes the words between its pieces with it. One undo step.
pub(super) fn assign_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "transcript.assignSpeaker";
    let (item, mut t) = transcript_of(s, p, CMD)?;
    let asked = p
        .get("indices")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= MAX_ASSIGNED_WORDS)
        .ok_or_else(|| bad(CMD, format!("`indices` must list 1 to {MAX_ASSIGNED_WORDS} word indices")))?;
    let mut indices = asked
        .iter()
        .map(|v| v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|i| *i < t.words.len()))
        .collect::<Option<Vec<usize>>>()
        .ok_or_else(|| bad(CMD, format!("every index must be a word of the transcript (it has {} words)", t.words.len())))?;
    indices.sort_unstable();
    indices.dedup();
    // `expected`: the words as they were read, `[{index, text}]` in index order
    if let Some(expected) = p.get("expected") {
        let now: Vec<Value> = indices.iter().filter_map(|i| t.words.get(*i).map(|w| json!({"index": i, "text": w.text}))).collect();
        if *expected != Value::Array(now) {
            return Err(bad(CMD, "the words have changed since they were read: read the transcript again"));
        }
    }
    let speaker = match (p.get("name"), p.get("speaker")) {
        (Some(_), Some(_)) => return Err(bad(CMD, "pass `speaker` or `name`, not both")),
        (Some(_), None) => {
            let name = speaker_name(p, CMD)?;
            let index = match t.speakers.iter().position(|sp| sp.name == name) {
                Some(index) => index,
                None if t.speakers.len() >= MAX_SPEAKERS => return Err(bad(CMD, format!("a transcript has at most {MAX_SPEAKERS} speakers"))),
                None => {
                    t.speakers.push(Speaker { name });
                    t.speakers.len() - 1
                }
            };
            Some(u32::try_from(index).map_err(|_| bad(CMD, "too many speakers"))?)
        }
        (None, Some(Value::Null)) => None,
        (None, Some(v)) => Some(
            v.as_u64()
                .filter(|n| usize::try_from(*n).is_ok_and(|n| n < t.speakers.len()))
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad(CMD, format!("`speaker` must be a speaker index (the transcript has {} speakers) or null", t.speakers.len())))?,
        ),
        (None, None) => return Err(bad(CMD, "pass `speaker` (an index, or null for none) or a `name`")),
    };
    for i in &indices {
        if let Some(w) = t.words.get_mut(*i) {
            w.speaker = speaker;
        }
    }
    t.check().map_err(|e| bad(CMD, e))?;
    let n = indices.len();
    s.edit("Assign Speaker", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "words": n, "speaker": speaker}))
}

/// One item whose speakers are labelled again.
struct IdentifyWork {
    item: ItemId,
    source: AudioSource,
    range: TimeRange,
    transcript: Transcript,
}

/// The transcript of `w` with its speakers labelled from its audio: the words' text, timing and
/// confidence stay as they are, the speakers and who says which word are replaced.
fn label(w: &IdentifyWork, params: &diarize::Params, stop: &dyn Fn() -> bool) -> std::result::Result<(Transcript, Option<String>), RangeError> {
    let (audio, first) = read_audio(&w.source, w.range, Channel::Mix, stop)?;
    // the labelling reads word times from the first sample it is given
    let mut asr = super::to_asr(w.transcript.clone());
    for word in &mut asr.words {
        word.start = Tick(word.start.0.saturating_sub(first.0).max(0));
        word.end = Tick(word.end.0.saturating_sub(first.0)).max(word.start);
    }
    let labelling = diarize::diarize(&audio, &mut asr, params);
    let mut out = w.transcript.clone();
    if asr.words.len() != out.words.len() {
        return Err(RangeError::Read(format!("{}: the speaker labelling changed the words", w.source.name)));
    }
    out.speakers = asr.speakers.iter().map(|sp| Speaker { name: sp.name.clone() }).collect();
    for (word, labelled) in out.words.iter_mut().zip(&asr.words) {
        word.speaker = labelled.speaker;
    }
    out.check().map_err(|e| RangeError::Read(format!("{}: {e}", w.source.name)))?;
    let note = labelling.degraded.map(|d| match d {
        diarize::Degraded::TooManyTurns => format!("{}: too many turns to tell the voices apart; one speaker was kept", w.source.name),
        diarize::Degraded::OutOfMemory => format!("{}: not enough memory for the voice analysis; one speaker was kept", w.source.name),
    });
    Ok((out, note))
}

/// Label every item of `work`, reporting progress and stopping on cancel. Returns the transcripts,
/// notes on labellings that fell back to one speaker, and the items whose audio could not be read.
fn run(
    work: &[IdentifyWork],
    params: &diarize::Params,
    prog: &filmcraft_export::Progress,
    mut stage: impl FnMut(&str, &str),
) -> Result<(Vec<Recognised>, Vec<String>, Vec<(u64, String)>)> {
    use std::sync::atomic::Ordering;
    let (mut done, mut notes, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    let stop = || prog.cancel.load(Ordering::Relaxed);
    for (k, w) in work.iter().enumerate() {
        if stop() {
            return Err(EngineError::Other("stopped: nothing was changed".into()));
        }
        stage(&w.source.name, "Labelling speakers");
        *lock(&prog.status) = format!("{}: Labelling speakers", w.source.name);
        match label(w, params, &stop) {
            Ok((transcript, note)) => {
                notes.extend(note);
                done.push(Recognised { item: w.item, transcript, stores: Vec::new() });
            }
            Err(RangeError::Stopped) => return Err(EngineError::Other("stopped: nothing was changed".into())),
            Err(RangeError::Speech(e)) => return Err(super::speech_err(e)),
            Err(RangeError::Read(e)) => {
                log::warn!("transcript.identifySpeakers: {e}");
                failed.push((w.item.0, e));
            }
        }
        prog.done.store((k as u64 + 1) * super::PROGRESS_STEPS, Ordering::Relaxed);
    }
    if stop() {
        return Err(EngineError::Other("stopped: nothing was changed".into()));
    }
    Ok((done, notes, failed))
}

fn report(done: &[Recognised]) -> Vec<Value> {
    done.iter().map(|d| json!({"item": d.item.0, "words": d.transcript.words.len(), "speakers": d.transcript.speakers.len()})).collect()
}

/// `transcript.identifySpeakers`: label the speakers of existing transcripts again from their
/// audio, without recognising the words again (no speech model needed). The items are `items` /
/// `item`, else the Project panel selection, else the media of the open sequence's audio clips;
/// those without a transcript are skipped. The words keep their text and timing; the speakers and
/// who says which word are replaced, in one undo step. `maxSpeakers` (1 to 32, default 6) is an
/// upper bound, not a count. With `wait: false` it runs as a background job, like
/// `transcript.generate`, and a transcript changed meanwhile keeps that change.
pub(super) fn identify(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "transcript.identifySpeakers";
    let max_speakers = match p.get("maxSpeakers") {
        None | Some(Value::Null) => DEFAULT_IDENTIFIED,
        Some(v) => v.as_u64().filter(|n| (1..=MAX_IDENTIFIED).contains(n)).ok_or_else(|| bad(CMD, format!("`maxSpeakers` is 1 to {MAX_IDENTIFIED}")))?,
    };
    let params = diarize::Params { max_speakers: usize::try_from(max_speakers).unwrap_or(1), ..Default::default() };
    let items = targets(s, p);
    let mut work = Vec::new();
    let mut bases: Vec<(ItemId, Basis)> = Vec::new();
    let (mut skipped, mut unreadable) = (Vec::new(), Vec::<String>::new());
    for item in items {
        let Some(t) = s.project.transcripts.get(&item).filter(|t| !t.words.is_empty()) else {
            skipped.push(item.0);
            continue;
        };
        let transcript = (**t).clone();
        let ranges = media_ranges(s, item, Span::Whole);
        let Some(range) = ranges.first().copied() else {
            skipped.push(item.0);
            continue;
        };
        match audio_source(s, item, Channel::Mix, &ranges) {
            Ok(Some(source)) => {
                bases.push((item, basis(s, item)));
                work.push(IdentifyWork { item, source, range, transcript });
            }
            Ok(None) => skipped.push(item.0),
            Err(e) => {
                log::warn!("{CMD}: {e}");
                skipped.push(item.0);
                unreadable.push(e);
            }
        }
    }
    if work.is_empty() {
        let why = unreadable.first().cloned().unwrap_or_else(|| "no transcript with audio to identify speakers in (transcribe first)".into());
        return Err(EngineError::Other(why));
    }
    // one transcription or speaker labelling at a time
    if running_job(s).is_some() {
        return Err(EngineError::Other("a transcription is already running: wait for it, or cancel it in the Text panel".into()));
    }
    if bool_p(p, "wait").unwrap_or(true) {
        let (done, notes, failed) = run(&work, &params, &filmcraft_export::Progress::default(), |_, _| {})?;
        for (item, e) in failed {
            skipped.push(item);
            unreadable.push(e);
        }
        if done.is_empty() {
            return Err(EngineError::Other(unreadable.first().cloned().unwrap_or_else(|| "nothing was labelled".into())));
        }
        let items = report(&done);
        let left_out = apply_transcripts(s, done, &bases, "Identify Speakers")?;
        return Ok(json!({"items": items, "skipped": skipped, "errors": unreadable, "notes": notes, "leftOut": left_out}));
    }
    let label = format!("Identify Speakers ({} clip{})", work.len(), if work.len() == 1 { "" } else { "s" });
    let job = crate::narration::new_job(s, label);
    job.progress.total.store(work.len() as u64 * super::PROGRESS_STEPS, std::sync::atomic::Ordering::Relaxed);
    let results: PendingResults = Arc::default();
    let (prog, res, out) = (job.progress.clone(), job.result.clone(), results.clone());
    let id = job.id;
    let stage = Arc::new(std::sync::Mutex::new(None));
    s.transcribe_jobs.push(PendingTranscribe {
        stage: stage.clone(),
        job: id,
        epoch: s.document_epoch,
        results,
        bases,
        cached: Vec::new(),
        cache: None,
        keys: Vec::new(),
        label: "Identify Speakers",
    });
    crate::narration::spawn(s, job, false, "filmcraft-speakers", move || {
        let t0 = web_time::Instant::now();
        let r = run(&work, &params, &prog, |name, step| {
            *lock(&stage) = Some((name.to_owned(), step.to_owned()));
        })
        .map_err(|e| e.to_string())
        .and_then(|(fresh, notes, failed)| {
            if fresh.is_empty() {
                return Err(failed.first().map_or_else(|| "nothing was labelled".to_string(), |(_, e)| e.clone()));
            }
            let n = fresh.len();
            *lock(&out) = Some(fresh);
            let mut status = format!("Labelled the speakers of {n} clip(s)");
            for note in notes.iter().chain(failed.iter().map(|(_, e)| e)) {
                status.push_str("; ");
                status.push_str(note);
            }
            Ok(status)
        });
        crate::narration::finish(&prog, &res, r, t0);
    })?;
    Ok(json!({"job": id, "skipped": skipped, "errors": unreadable}))
}
