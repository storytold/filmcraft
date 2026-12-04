//! Sections of a transcript: markers with a duration, read as the words they span.
//!
//! A marker that lasts longer than an instant covers a stretch of the transcript: a section. The
//! Transcript tab tints a section's words and writes its name where it begins; these commands
//! make sections from words, list them, select a section's words and step from one to the next.
//! Sections are ordinary markers, so the timeline, the Markers panel and marker export see them
//! too. In the sequence view they are the sequence's markers; with `item` they are that clip's
//! own markers (the clip opens in the Source monitor).

use serde_json::{Value, json};

use filmcraft_edit::transcript::{self as tx, SeqWord};
use filmcraft_project::{ItemId, Marker};
use filmcraft_time::Tick;

use super::{has_transcripts, index_p, item_p, media_item, spec, view_rate, view_words};
use crate::commands::{CommandSpec, always, bad};
use crate::{EngineError, Result, Session};

/// The most words, and characters, a section's name takes from its text; a longer name can always
/// be typed.
const NAME_WORDS: usize = 6;
const NAME_CHARS: usize = 48;

/// A section: a marker with a duration and the words it spans (`from..=to`).
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub marker: Marker,
    pub from: usize,
    pub to: usize,
}

fn mid(w: &SeqWord) -> Tick {
    Tick(w.start.0 + (w.end.0 - w.start.0) / 2)
}

/// Whether the words' middles are in order. They are unless a word heard on a lower track lasts
/// through words of a higher one.
fn mids_in_order(words: &[SeqWord]) -> bool {
    words.windows(2).all(|p| mid(&p[0]) <= mid(&p[1]))
}

/// The words a marker spans: from the first to the last word whose middle is inside its time, so
/// a word it only touches (the frame it starts on can begin before its first word, inside the
/// word said before) is not one of them. A section is one stretch of the text: a word between
/// those two whose middle is outside (a long word through others) is in it too. `None` for an
/// instant marker, or one over no words (silence, or past the end).
pub fn words_of(words: &[SeqWord], m: &Marker) -> Option<(usize, usize)> {
    span_of(words, m, mids_in_order(words))
}

fn span_of(words: &[SeqWord], m: &Marker, in_order: bool) -> Option<(usize, usize)> {
    if m.duration <= Tick::ZERO {
        return None;
    }
    let end = m.start + m.duration;
    if in_order {
        let from = words.partition_point(|w| mid(w) < m.start);
        let to = words.partition_point(|w| mid(w) < end);
        return (from < to).then(|| (from, to - 1));
    }
    let inside = |w: &SeqWord| (m.start..end).contains(&mid(w));
    Some((words.iter().position(inside)?, words.iter().rposition(inside)?))
}

/// The sections of `markers` over `words`, in the order they start.
pub fn sections(words: &[SeqWord], markers: &[Marker]) -> Vec<Section> {
    let in_order = mids_in_order(words);
    let mut out: Vec<Section> =
        markers.iter().filter_map(|m| span_of(words, m, in_order).map(|(from, to)| Section { marker: m.clone(), from, to })).collect();
    out.sort_by_key(|s| (s.from, s.marker.start, s.marker.id.0));
    out
}

/// A name for a section from its words: the first few, without the punctuation that ends them,
/// and "…" when there are more. Filler marks are left out.
pub fn name_from(words: &[SeqWord]) -> String {
    let trim = |s: &str| s.trim_end_matches(|c: char| !c.is_alphanumeric()).to_string();
    let mut name = String::new();
    let spoken = words.iter().map(|w| w.text.trim()).filter(|t| !t.is_empty() && *t != filmcraft_project::transcript::FILLER_MARK);
    for (k, text) in spoken.enumerate() {
        if k == 0 && text.chars().count() > NAME_CHARS {
            // one long word: as much of it as fits
            return format!("{}…", text.chars().take(NAME_CHARS - 1).collect::<String>());
        }
        let space = usize::from(!name.is_empty());
        if k == NAME_WORDS || name.chars().count() + space + text.chars().count() > NAME_CHARS {
            return format!("{}…", trim(&name));
        }
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(text);
    }
    trim(&name)
}

/// The markers the view's sections come from: the sequence's, or the clip's own with `item`.
fn markers_of(s: &Session, item: Option<ItemId>) -> Vec<Marker> {
    match item {
        Some(i) => media_item(s, i).and_then(|m| crate::clip_ops::source_view(s, m)).map(|v| v.markers).unwrap_or_default(),
        None => s.active_sequence().map(|q| q.markers.clone()).unwrap_or_default(),
    }
}

fn section_json(x: &Section, words: &[SeqWord]) -> Value {
    json!({
        "marker": x.marker.id.0,
        "name": x.marker.name,
        "from": x.from,
        "to": x.to,
        "start": x.marker.start.0,
        "end": (x.marker.start + x.marker.duration).0,
        "text": words[x.from..=x.to].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "),
    })
}

/// `transcript.markSection`: a marker spanning the words `from..=to`, named from them unless
/// `name` says otherwise.
fn mark_section(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.markSection";
    let words = view_words(s, p, cmd)?;
    let from = index_p(p, "from", cmd)?.ok_or_else(|| bad(cmd, "`from` (a word index) is required"))?;
    let to = index_p(p, "to", cmd)?.unwrap_or(from);
    let (from, to) = (from.min(to), from.max(to));
    if to >= words.len() {
        return Err(bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())));
    }
    let name = match p.get("name") {
        None | Some(Value::Null) => name_from(&words[from..=to]),
        Some(Value::String(n)) => n.trim().to_string(),
        Some(_) => return Err(bad(cmd, "`name` is text (empty: no name)")),
    };
    let mut add = json!({"name": name});
    for key in ["color", "comment"] {
        if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
            add[key] = v.clone();
        }
    }
    let item = item_p(p, cmd)?;
    let (start, end) = match item {
        None => {
            let rate = s.sequence_rate();
            let r = tx::word_range(&words, from, to, rate).ok_or_else(|| bad(cmd, "word index out of range"))?;
            let frame = rate.frame_duration().0.max(1);
            add["time"] = json!(r.start.0);
            add["durationFrames"] = json!((r.duration.0 + frame - 1) / frame);
            (r.start, r.end())
        }
        Some(_) => {
            let media = words[from].item;
            let t = s.project.transcripts.get(&media).cloned().ok_or_else(|| bad(cmd, "the item has no transcript"))?;
            let view = crate::clip_ops::source_view(s, media).ok_or_else(|| bad(cmd, "the item cannot be shown in the Source monitor"))?;
            let r = tx::media_word_range(&t, words[from].index, words[to].index, view.rate).ok_or_else(|| bad(cmd, "word index out of range"))?;
            let (a, b) = (r.start.clamp(view.start, view.end), r.end().clamp(view.start, view.end));
            if b <= a || a >= view.end {
                return Err(bad(cmd, "the words are outside the clip"));
            }
            let frame = view.rate.frame_duration().0.max(1);
            add["target"] = json!("source");
            add["time"] = json!(a.0);
            add["durationFrames"] = json!(((b - a).0 + frame - 1) / frame);
            (a, b)
        }
    };
    let marker = s.edit_group("Mark Section", |s| {
        if let Some(media) = item.map(|_| words[from].item)
            && s.state.source_item != Some(media)
        {
            s.execute("source.open", json!({"item": media.0}))?;
        }
        s.execute("markers.add", add)
    })?;
    Ok(json!({"marker": marker["marker"], "name": name, "from": from, "to": to, "start": start.0, "end": end.0}))
}

/// `transcript.sections`: the sections of the transcript, in order.
fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let words = view_words(s, p, "transcript.sections")?;
    let all = sections(&words, &markers_of(s, item_p(p, "transcript.sections")?));
    Ok(json!({"sections": all.iter().map(|x| section_json(x, &words)).collect::<Vec<_>>()}))
}

/// Mark the section's words as In and Out: in the sequence, or in the Source monitor's clip.
fn select_words(s: &mut Session, item: Option<ItemId>, x: &Section) -> Result<()> {
    match item {
        None => s.execute("transcript.select", json!({"from": x.from, "to": x.to}))?,
        Some(i) => s.execute("transcript.selectSource", json!({"item": i.0, "from": x.from, "to": x.to}))?,
    };
    Ok(())
}

/// `transcript.selectSection`: the words of the section made by `marker` become the selection
/// (In and Out), ready to cut, copy, insert or delete as one piece.
fn select_section(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.selectSection";
    let id = p.get("marker").and_then(Value::as_u64).ok_or_else(|| bad(cmd, "`marker` (a marker id) is required"))?;
    let words = view_words(s, p, cmd)?;
    let item = item_p(p, cmd)?;
    let markers = markers_of(s, item);
    let m = markers.iter().find(|m| m.id.0 == id).ok_or_else(|| bad(cmd, "no such marker in this transcript"))?;
    let (from, to) = words_of(&words, m).ok_or_else(|| EngineError::Other("the marker spans no words: give it a duration over the text".into()))?;
    let x = Section { marker: m.clone(), from, to };
    select_words(s, item, &x)?;
    Ok(section_json(&x, &words))
}

/// `transcript.goToSection`: the next (or previous) section from the playhead (the Source
/// monitor's with `item`): the playhead goes to its start and its words are selected.
/// `{"section": null}` when there is none that way.
fn go_to_section(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.goToSection";
    let forward = match p.get("direction") {
        None | Some(Value::Null) => true,
        Some(Value::String(d)) if d == "next" => true,
        Some(Value::String(d)) if d == "previous" => false,
        Some(other) => return Err(bad(cmd, format!("`direction` is next or previous, not {other}"))),
    };
    let words = view_words(s, p, cmd)?;
    let item = item_p(p, cmd)?;
    let all = sections(&words, &markers_of(s, item));
    let at = match item.and_then(|i| media_item(s, i)) {
        None => s.playhead(),
        Some(media) if s.state.source_item == Some(media) => s.state.source_playhead,
        // another clip is in the Source monitor: this one opens at its start, so a section there
        // is the next one
        Some(media) => crate::clip_ops::source_view(s, media).map_or(Tick::ZERO, |v| v.start) - Tick(1),
    };
    // where going to a section puts the playhead: where selecting its words puts it, the frame
    // its first word starts on (a marker can begin inside that word); in a clip, not before the
    // clip's start
    let rate = view_rate(s, p);
    let floor = item.and_then(|i| media_item(s, i)).and_then(|m| crate::clip_ops::source_view(s, m)).map(|v| v.start);
    let start = |x: &Section| {
        let t = rate.snap(words[x.from].start);
        floor.map_or(t, |f| t.max(f))
    };
    // a section the playhead is inside counts as passed going forward; going back, its start is
    // where the playhead goes
    let found = if forward { all.iter().find(|x| start(x) > at) } else { all.iter().rev().find(|x| start(x) < at) };
    let Some(x) = found.cloned() else { return Ok(json!({"section": null})) };
    select_words(s, item, &x)?;
    Ok(json!({"section": section_json(&x, &words)}))
}

pub(super) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.markSection",
            "Mark Section",
            &[],
            r#"{"from":word,"to":word?,"name":str? (absent: from the words; "": no name),"color":label_or_hex?,"comment":str?,"item":id? (that clip's transcript and markers)}"#,
            has_transcripts,
            mark_section,
            true,
        ),
        spec("transcript.sections", "List Sections", &[], r#"{"item":id?}"#, always, list, false),
        spec("transcript.selectSection", "Select Section", &[], r#"{"marker":id,"item":id?}"#, has_transcripts, select_section, true),
        spec("transcript.goToSection", "Go to Next Section", &[], r#"{"direction":"next|previous"?,"item":id?}"#, has_transcripts, go_to_section, true),
    ]
}
