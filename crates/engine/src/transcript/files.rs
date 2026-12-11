//! Transcripts to and from files (Text panel ▸ … ▸ Export / Import) and the source view's
//! selection.
//!
//! Formats:
//!
//! - `json`: the layout Premiere Pro's Text panel exports and imports: `language`, `speakers`
//!   (`id`, `name`) and `segments` (`start`, `duration`, `speaker`, `language`, `words`), each word
//!   with `text`, `start`, `duration`, `confidence`, `eos`, `tags`, `type`; times in seconds. A
//!   segment is a paragraph of one speaker, so the paragraphs survive the trip in both directions
//!   (a paragraph joined by hand across a speaker change goes out as one a speaker).
//! - `native`: a [`Transcript`] as the project stores it (times in ticks), as `transcript.set`
//!   takes it.
//! - `txt`: paragraphs as `timecode - timecode`, the speaker, then the text, a blank line between.
//! - `csv`: `Speaker Name,Start Time,End Time,Text`, one paragraph a row.
//!
//! A text file corrected by hand goes back in with `transcript.mergeText`: the words keep their
//! times and only what was changed is re-timed ([`filmcraft_project::transcript::try_retime`]).

use std::sync::Arc;

use serde_json::{Value, json};

use filmcraft_edit::transcript::{self as tx, SeqWord};
use filmcraft_project::transcript::{FILLER_MARK, try_retime};
use filmcraft_project::{ItemId, Speaker, Transcript, Word};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeDisplay, format_time};

use super::{has_transcripts, index_p, item_p, media_item, source_view_p, spec, view_rate, view_words};
use crate::commands::{CommandSpec, always, bad, f64_p, str_p};
use crate::{EngineError, Result, Session};

/// The largest transcript file read (a day of speech as JSON is a few megabytes).
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// The tag a `json` transcript puts on a filler the recogniser heard but did not write out.
const DISFLUENCY: &str = "disfluency";

fn seconds(t: Tick) -> f64 {
    // milliseconds are as fine as the format's own files are written
    (t.0 as f64 / TICKS_PER_SECOND as f64 * 1000.0).round() / 1000.0
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '\'', ')', ']', '”', '’']).ends_with(['.', '?', '!', '…'])
}

/// A stable id for speaker `n` in the `json` layout (its files name speakers by UUID).
fn speaker_id(n: usize) -> String {
    format!("00000000-0000-4000-8000-{:012x}", n + 1)
}

/// The paragraphs of `words` with their speaker, bounds and text.
struct Para<'a> {
    speaker: Option<&'a str>,
    start: Tick,
    end: Tick,
    words: &'a [SeqWord],
}

impl Para<'_> {
    /// The paragraph as it reads (filler marks left out).
    fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).filter(|t| *t != FILLER_MARK).collect::<Vec<_>>().join(" ")
    }
}

/// A file names one speaker a paragraph, so a paragraph joined by hand across a speaker change
/// goes out as one paragraph per speaker: each word keeps its speaker, and the join does not
/// survive the trip (the `native` format keeps it).
fn paras(words: &[SeqWord], gap: Tick) -> Vec<Para<'_>> {
    let mut out = Vec::new();
    for r in tx::paragraphs(words, gap) {
        let mut a = r.start;
        for i in r.start + 1..=r.end {
            if i == r.end || words[i].speaker != words[a].speaker {
                out.push(Para { speaker: words[a].speaker.as_deref(), start: words[a].start, end: words[i - 1].end, words: &words[a..i] });
                a = i;
            }
        }
    }
    out
}

/// `speakers`: the labels to list first, in their order (a clip's own, so that one nobody speaks
/// as yet is kept); the speakers of the words follow.
fn to_json(words: &[SeqWord], gap: Tick, language: &str, speakers: &[String]) -> Value {
    let mut names: Vec<&str> = speakers.iter().map(String::as_str).collect();
    for w in words {
        if let Some(n) = w.speaker.as_deref()
            && !names.contains(&n)
        {
            names.push(n);
        }
    }
    let segments: Vec<Value> = paras(words, gap)
        .iter()
        .map(|p| {
            let speaker = p.speaker.and_then(|n| names.iter().position(|x| *x == n)).map(speaker_id);
            json!({
                "duration": seconds(p.end - p.start),
                "language": language,
                "speaker": speaker,
                "start": seconds(p.start),
                "words": p.words.iter().map(|w| {
                    // a filler mark goes out the way these files carry one: no text, tagged
                    let filler = w.text == FILLER_MARK;
                    json!({
                        "confidence": w.confidence,
                        "duration": seconds(w.end - w.start),
                        "eos": ends_sentence(&w.text),
                        "start": seconds(w.start),
                        "tags": if filler { vec![DISFLUENCY] } else { Vec::new() },
                        "text": if filler { "" } else { w.text.as_str() },
                        "type": "word",
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "language": language,
        "segments": segments,
        "speakers": names.iter().enumerate().map(|(i, n)| json!({"id": speaker_id(i), "name": n})).collect::<Vec<_>>(),
    })
}

/// The words as a [`Transcript`] in the time of the view they came from (speakers by name).
fn to_native(words: &[SeqWord], language: &str, source: &str) -> Transcript {
    let mut t = Transcript { language: language.into(), source: source.into(), ..Default::default() };
    for w in words {
        let speaker = w.speaker.as_deref().and_then(|n| t.speaker_index(n));
        t.words.push(Word { text: w.text.clone(), start: w.start, end: w.end, speaker, confidence: w.confidence, para: w.para });
    }
    t
}

fn to_txt(words: &[SeqWord], gap: Tick, tc: &dyn Fn(Tick) -> String) -> String {
    let mut out = String::new();
    for p in paras(words, gap) {
        out.push_str(&format!("{} - {}\n{}\n{}\n\n", tc(p.start), tc(p.end), p.speaker.unwrap_or("Unknown"), p.text()));
    }
    out
}

fn csv_field(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn to_csv(words: &[SeqWord], gap: Tick, tc: &dyn Fn(Tick) -> String) -> String {
    let mut out = String::from("Speaker Name,Start Time,End Time,Text\n");
    for p in paras(words, gap) {
        out.push_str(&[csv_field(p.speaker.unwrap_or("")), csv_field(&tc(p.start)), csv_field(&tc(p.end)), csv_field(&p.text())].join(","));
        out.push('\n');
    }
    out
}

/// `transcript.exportFile`: the sequence transcript, or with `item` that clip's, as a file.
fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.exportFile";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "`path` is required"))?.to_string();
    let ext = std::path::Path::new(&path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let format = str_p(p, "format").map(str::to_ascii_lowercase).or(ext).unwrap_or_default();
    let words = view_words(s, p, cmd)?;
    if words.is_empty() {
        return Err(EngineError::Other("there is no transcript to export".into()));
    }
    let gap = Tick::from_seconds_f64(f64_p(p, "paragraphGapSeconds").unwrap_or(1.5));
    let source = s.project.transcripts.get(&words[0].item);
    let language = source.map(|t| t.language.clone()).unwrap_or_default();
    let rate = view_rate(s, p);
    let of_clip = source_view_p(p);
    let drop_frame = !of_clip && s.active_sequence().is_some_and(|q| q.settings.drop_frame);
    let tc = |t: Tick| format_time(t, rate, drop_frame, TimeDisplay::Timecode, 48_000);
    let pretty = |v: &Value| serde_json::to_string_pretty(v).map_err(|e| EngineError::Other(e.to_string()));
    let text = match format.as_str() {
        "json" => {
            let own: Vec<String> = if of_clip { source.map(|t| t.speakers.iter().map(|k| k.name.clone()).collect()).unwrap_or_default() } else { Vec::new() };
            pretty(&to_json(&words, gap, &language, &own))?
        }
        "native" => {
            // a clip's transcript goes out as it is stored; the sequence's is built from its words
            let t = match source.filter(|_| of_clip) {
                Some(t) => (**t).clone(),
                None => to_native(&words, &language, source.map(|t| t.source.as_str()).unwrap_or("exported")),
            };
            pretty(&serde_json::to_value(&t).map_err(|e| EngineError::Other(e.to_string()))?)?
        }
        "txt" | "text" => to_txt(&words, gap, &tc),
        "csv" => to_csv(&words, gap, &tc),
        other => return Err(bad(cmd, format!("`format` is json, native, txt or csv, not {other:?} (or name the file .json, .txt or .csv)"))),
    };
    s.services.write_file(&path, text.as_bytes()).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "format": format, "words": words.len(), "paragraphs": paras(&words, gap).len(), "bytes": text.len()}))
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// A transcript in the `json` layout (see the module docs). A segment starts a paragraph; a long
/// pause inside one does not end it.
fn from_json(v: &Value, gap: Tick) -> std::result::Result<Transcript, String> {
    let segments = v.get("segments").and_then(Value::as_array).ok_or("no `segments`")?;
    let mut t = Transcript { language: lang(v.get("language").and_then(Value::as_str).unwrap_or("")), ..Default::default() };
    let mut ids: Vec<String> = Vec::new();
    for k in v.get("speakers").and_then(Value::as_array).into_iter().flatten() {
        let id = k.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let name = k.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty());
        t.speakers.push(Speaker { name: name.map(str::to_string).unwrap_or_else(|| format!("Speaker {}", ids.len() + 1)) });
        ids.push(id);
    }
    if t.speakers.len() > filmcraft_project::transcript::MAX_SPEAKERS as usize {
        return Err("too many speakers".into());
    }
    for (si, seg) in segments.iter().enumerate() {
        let speaker = seg.get("speaker").and_then(Value::as_str).and_then(|id| ids.iter().position(|x| x == id)).and_then(|i| u32::try_from(i).ok());
        let mut first = true;
        // a segment without a list of words is not one this layout writes: read as none, the
        // import would drop its words and still succeed
        let list = seg.get("words").and_then(Value::as_array).ok_or_else(|| format!("segment {si}: `words` is not a list"))?;
        for w in list {
            let text = w.get("text").and_then(Value::as_str).unwrap_or("").trim();
            // a word without text is a filler the recogniser heard and did not write
            let tagged = w.get("tags").and_then(Value::as_array).is_some_and(|tags| tags.iter().any(|x| x.as_str() == Some(DISFLUENCY)));
            let text = match (text.is_empty(), tagged) {
                (false, _) => text,
                (true, true) => FILLER_MARK,
                (true, false) => continue,
            };
            let start = num(w, "start").ok_or_else(|| format!("segment {si}: a word has no `start`"))?;
            let duration = num(w, "duration").unwrap_or(0.0).max(0.0);
            if !(0.0..=1.0e7).contains(&start) || duration > 1.0e7 {
                return Err(format!("segment {si}: a word's time is out of range"));
            }
            let (a, b) = (Tick::from_seconds_f64(start), Tick::from_seconds_f64(start + duration));
            let para = match (first, t.words.last()) {
                (true, Some(_)) => Some(true),
                (false, Some(prev)) if a - prev.end >= gap => Some(false),
                _ => None,
            };
            first = false;
            t.words.push(Word { text: text.to_string(), start: a, end: b, speaker, confidence: num(w, "confidence").unwrap_or(1.0) as f32, para });
        }
    }
    Ok(t)
}

/// `en-us` → `en` (the project stores the two-letter code).
fn lang(s: &str) -> String {
    s.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase()
}

fn target_item(s: &Session, p: &Value, cmd: &str) -> Result<ItemId> {
    let item = item_p(p, cmd)?.ok_or_else(|| bad(cmd, "`item` is required"))?;
    media_item(s, item).ok_or_else(|| bad(cmd, "no such media item"))
}

fn read_text(s: &Session, path: &str) -> Result<String> {
    let bytes = s.services.read_file_bounded(path, MAX_FILE_BYTES).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let text = String::from_utf8(bytes).map_err(|_| EngineError::Other(format!("{path}: not a text file (UTF-8)")))?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// `transcript.import`: a transcript file becomes the transcript of `item`.
fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.import";
    let item = target_item(s, p, cmd)?;
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "`path` is required"))?.to_string();
    let text = read_text(s, &path)?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|_| EngineError::Other(format!("{path}: not a transcript file (JSON); a corrected text file goes in with transcript.mergeText")))?;
    let gap = Tick::from_seconds_f64(f64_p(p, "paragraphGapSeconds").unwrap_or(1.5));
    let mut t = if v.get("segments").is_some() {
        from_json(&v, gap).map_err(|e| EngineError::Other(format!("{path}: {e}")))?
    } else if v.get("words").is_some() {
        serde_json::from_value::<Transcript>(v).map_err(|e| EngineError::Other(format!("{path}: {e}")))?
    } else {
        return Err(EngineError::Other(format!("{path}: no `segments` or `words` in it, so not a transcript")));
    };
    if t.source.is_empty() {
        t.source = "imported".into();
    }
    t.normalize();
    t.check().map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let (words, speakers) = (t.words.len(), t.speakers.len());
    s.edit("Import Transcript", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "words": words, "speakers": speakers}))
}

/// Whether `line` is `timecode - timecode` (the first line of a paragraph in a `txt` export).
fn is_timecode_range(line: &str) -> bool {
    let tc = |s: &str| {
        let s = s.trim();
        s.len() >= 8 && s.chars().all(|c| c.is_ascii_digit() || matches!(c, ':' | ';' | '.')) && s.chars().filter(|c| !c.is_ascii_digit()).count() >= 2
    };
    line.split_once(" - ").is_some_and(|(a, b)| tc(a) && tc(b))
}

/// A corrected text as words: each with the speaker its paragraph names (when the text is laid
/// out like a `txt` export) and whether a paragraph starts at it.
fn corrected_words(text: &str) -> Vec<(String, Option<String>, bool)> {
    let mut out = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut flush = |block: &mut Vec<&str>| {
        let mut lines = block.as_slice();
        let mut speaker = None;
        let mut laid_out = false;
        // the first two lines hold the timecodes and the speaker, in either order
        if lines.len() >= 2 && is_timecode_range(lines[0]) {
            laid_out = true;
            lines = &lines[1..];
            if lines.len() >= 2 {
                speaker = Some(lines[0].trim().to_string());
                lines = &lines[1..];
            }
        } else if lines.len() >= 3 && is_timecode_range(lines[1]) {
            laid_out = true;
            speaker = Some(lines[0].trim().to_string());
            lines = &lines[2..];
        }
        let speaker = speaker.filter(|n| !n.is_empty() && n != "Unknown");
        for (i, token) in lines.iter().flat_map(|l| l.split_whitespace()).enumerate() {
            out.push((token.to_string(), speaker.clone(), laid_out && i == 0));
        }
        block.clear();
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut block);
        } else {
            block.push(line);
        }
    }
    flush(&mut block);
    out
}

/// The filler marks a merge keeps hold their time: a word the merge timed over one (a word added
/// next to it) keeps only the longer part of its time beside the mark. A word with no time left
/// beside it is refused rather than the mark shortened, which would change a word nobody edited.
fn keep_clear_of(words: &mut [Word], marks: &[Word]) -> Result<()> {
    for w in words.iter_mut() {
        for m in marks {
            if w.start >= m.end || w.end <= m.start {
                continue;
            }
            let (before, after) = (m.start - w.start, w.end - m.end);
            if before <= Tick::ZERO && after <= Tick::ZERO {
                return Err(EngineError::Other(format!(
                    "the text puts \"{}\" where a filler mark is, with no time beside it: correct it in the Text panel",
                    w.text
                )));
            }
            if before >= after {
                w.end = m.start;
            } else {
                w.start = m.end;
            }
        }
    }
    Ok(())
}

/// `transcript.mergeText`: a text corrected outside the application replaces the words of `item`'s
/// transcript. Words that were not touched keep their times; changed ones are re-timed in place.
fn merge_text(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.mergeText";
    let item = target_item(s, p, cmd)?;
    let old = s.project.transcripts.get(&item).cloned().ok_or_else(|| bad(cmd, "the item has no transcript to merge the text into"))?;
    let text = match (str_p(p, "text"), str_p(p, "path")) {
        (Some(t), _) => t.to_string(),
        (None, Some(path)) => read_text(s, path)?,
        (None, None) => return Err(bad(cmd, "`path` or `text` is required")),
    };
    let new = corrected_words(&text);
    if new.is_empty() {
        return Err(EngineError::Other("the text is empty".into()));
    }
    let tokens: Vec<&str> = new.iter().map(|(t, _, _)| t.as_str()).collect();
    // the text file leaves filler marks out: they are not words someone took away, so they stay
    let keep_marks = !tokens.contains(&FILLER_MARK);
    let (marks, spoken): (Vec<Word>, Vec<Word>) = old.words.iter().cloned().partition(|w| keep_marks && w.text == FILLER_MARK);
    let mut words = try_retime(&spoken, &tokens, None, None)
        .ok_or_else(|| EngineError::Other("the text is too different from the transcript to merge (is it the text of this clip?)".into()))?;
    keep_clear_of(&mut words, &marks)?;
    let mut t = Transcript { words, ..(*old).clone() };
    let mut changed = 0;
    let mut k = 0;
    for (i, (token, speaker, starts)) in new.iter().enumerate() {
        // a word found again is the old word; count the others
        while k < old.words.len() && old.words[k].start < t.words[i].start {
            k += 1;
        }
        if old.words.get(k).is_none_or(|w| w.text != *token || w.start != t.words[i].start) {
            changed += 1;
        }
        if let Some(name) = speaker {
            t.words[i].speaker = Some(t.speaker_index(name).ok_or_else(|| bad(cmd, "the text names too many speakers"))?);
        }
        if *starts && i > 0 {
            t.words[i].para = Some(true);
        }
    }
    t.words.extend(marks);
    t.normalize();
    t.check().map_err(|e| bad(cmd, e))?;
    let n = t.words.len();
    s.edit("Merge Corrected Transcript", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "words": n, "changed": changed}))
}

/// `transcript.selectSource`: the words `from..=to` of `item`'s transcript become the Source
/// monitor's In and Out (the clip opens there), ready for Insert or Overwrite.
fn select_source(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.selectSource";
    let item = item_p(p, cmd)?.ok_or_else(|| bad(cmd, "`item` is required"))?;
    let media = media_item(s, item).ok_or_else(|| bad(cmd, "no such media item"))?;
    let t = s.project.transcripts.get(&media).cloned().ok_or_else(|| bad(cmd, "the item has no transcript"))?;
    let view = crate::clip_ops::source_view(s, media).ok_or_else(|| bad(cmd, "the item cannot be shown in the Source monitor"))?;
    let from = index_p(p, "from", cmd)?.ok_or_else(|| bad(cmd, "`from` (word index) is required"))?;
    let to = index_p(p, "to", cmd)?.unwrap_or(from);
    let r = tx::media_word_range(&t, from, to, view.rate)
        .ok_or_else(|| bad(cmd, format!("word index out of range (the transcript has {} words)", t.words.len())))?;
    let fd: FrameRate = view.rate;
    let (start, end) = (r.start.clamp(view.start, view.end), r.end().clamp(view.start, view.end));
    // words timed outside the clip (an imported transcript can have them) mark nothing
    if end <= start {
        return Err(bad(cmd, "the words are outside the clip"));
    }
    let out = Tick((end.0 - fd.frame_duration().0).max(start.0));
    if s.state.source_item != Some(media) {
        s.execute("source.open", json!({"item": media.0}))?;
    }
    s.execute("project.setMarks", json!({"item": media.0, "in": start.0, "out": out.0}))?;
    s.execute("source.setPlayhead", json!({"time": start.0}))?;
    Ok(json!({"item": media.0, "start": start.0, "end": end.0}))
}

pub(super) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.exportFile",
            "Export Transcript File…",
            &[],
            r#"{"path":str,"format":"json|native|txt|csv"? (default: from the extension),"item":id? (that clip's transcript),"paragraphGapSeconds":f?}"#,
            has_transcripts,
            export,
            false,
        ),
        spec(
            "transcript.import",
            "Import Transcript File…",
            &[],
            r#"{"item":id,"path":str (.json: the Text panel's export layout, or a native transcript)}"#,
            always,
            import,
            true,
        ),
        spec("transcript.mergeText", "Merge Corrected Transcript…", &[], r#"{"item":id,"path":str|"text":str}"#, has_transcripts, merge_text, true),
        spec("transcript.selectSource", "Mark Selected Source Text", &[], r#"{"item":id,"from":word,"to":word?}"#, has_transcripts, select_source, true),
    ]
}
