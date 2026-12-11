//! Changes to the transcript itself (Text panel ▸ Transcript): correcting text, find and replace,
//! speakers, paragraph splits and joins, and the pause and filler-word lists a review steps
//! through. None of these touch the timeline; the clip transcripts change (`Project::transcripts`).
//!
//! Words are addressed as the panel shows them: indices of the sequence transcript
//! (`transcript.inspect`), or with `item` the indices of that clip's transcript (the source view).
//! A range of the sequence transcript can run through several clips; it is resolved into the run of
//! media words behind each one ([`runs`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Value, json};

use filmcraft_edit::transcript::{self as tx, SeqWord};
use filmcraft_project::transcript::{Aligned, align, normalize_word};
use filmcraft_project::{ItemId, Transcript};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use super::{fillers_p, has_transcripts, index_p, media_item, min_pause_p, search_options, spec, view_words};
use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, str_p};
use crate::{EngineError, Result, Session};

/// The media words behind a run of consecutive view words: words `lo..=hi` of `item`'s transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Run {
    pub item: ItemId,
    pub lo: usize,
    pub hi: usize,
    /// How many view words the run holds.
    pub len: usize,
}

/// View words `from..=to` as runs of media words: a new run starts where the clip changes or the
/// media words stop following one another (a clip used twice, or a word of the clip that a higher
/// track hides: a run never takes in a word that is not shown).
pub(super) fn runs(words: &[SeqWord], from: usize, to: usize) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut clip = None;
    for w in &words[from..=to] {
        match out.last_mut() {
            Some(r) if clip == Some(w.clip) && r.item == w.item && w.index == r.hi + 1 => {
                r.hi = w.index;
                r.len += 1;
            }
            _ => out.push(Run { item: w.item, lo: w.index, hi: w.index, len: 1 }),
        }
        clip = Some(w.clip);
    }
    out
}

/// `from` / `to` (inclusive, `to` defaults to `from`) checked against the words.
fn bounds_p(p: &Value, words: &[SeqWord], cmd: &str) -> Result<(usize, usize)> {
    let from = index_p(p, "from", cmd)?.ok_or_else(|| bad(cmd, "`from` (word index) is required"))?;
    let to = index_p(p, "to", cmd)?.unwrap_or(from);
    let (from, to) = (from.min(to), from.max(to));
    if to >= words.len() {
        return Err(bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())));
    }
    Ok((from, to))
}

/// The transcripts of the project, to change and hand to [`commit`].
fn working(s: &Session) -> BTreeMap<ItemId, Arc<Transcript>> {
    s.project.transcripts.clone()
}

fn transcript_mut<'a>(next: &'a mut BTreeMap<ItemId, Arc<Transcript>>, item: ItemId, cmd: &str) -> Result<&'a mut Transcript> {
    next.get_mut(&item).map(Arc::make_mut).ok_or_else(|| bad(cmd, "the clip has no transcript"))
}

/// Store the changed transcripts as one undo step. Each one the change touched is checked first:
/// a change that left a transcript out of order is refused, not saved. A transcript the change
/// left alone is not checked, so one that was already out of order (an old or hand-made project)
/// does not stop an edit to another clip.
fn commit(s: &mut Session, label: &str, cmd: &str, next: BTreeMap<ItemId, Arc<Transcript>>) -> Result<()> {
    for (item, t) in &next {
        if s.project.transcripts.get(item).is_some_and(|old| Arc::ptr_eq(old, t)) {
            continue;
        }
        t.check().map_err(|e| bad(cmd, e))?;
    }
    s.edit(label, move |pr, _| {
        pr.transcripts = next;
        Ok(())
    })
}

/// Replace media words in several places of several transcripts: the changes of one transcript are
/// applied from its end, so earlier indices stay good; a change that overlaps one already made is
/// dropped (the same words reached through two clips). Returns how many were applied.
fn apply(next: &mut BTreeMap<ItemId, Arc<Transcript>>, mut changes: Vec<(ItemId, usize, usize, String)>, cmd: &str) -> Result<usize> {
    changes.sort_by(|a, b| (a.0, b.1).cmp(&(b.0, a.1)));
    let mut done = 0;
    let mut floor: Option<(ItemId, usize)> = None;
    for (item, lo, hi, text) in changes {
        if floor.is_some_and(|(i, f)| i == item && hi >= f) {
            continue;
        }
        let t = transcript_mut(next, item, cmd)?;
        if hi >= t.words.len() {
            return Err(bad(cmd, "word index out of range"));
        }
        t.replace_words(lo..hi + 1, &text);
        floor = Some((item, lo));
        done += 1;
    }
    Ok(done)
}

/// A change of media words: `lo..=hi` of `item`'s transcript read `text`.
type Change = (ItemId, usize, usize, String);

/// The changes of one correction when it reaches the same media words more than once (a clip used
/// twice in the selection), settled before any is made: a change of word for word is taken word by
/// word, the same change twice is made once, one that leaves its words as they read is left out,
/// and two changes that would make the same words read differently are refused. Otherwise one of
/// them would be dropped while the correction reported success.
fn settle(transcripts: &BTreeMap<ItemId, Arc<Transcript>>, changes: Vec<Change>, cmd: &str) -> Result<Vec<Change>> {
    let mut per_item: BTreeMap<ItemId, usize> = BTreeMap::new();
    for c in &changes {
        *per_item.entry(c.0).or_default() += 1;
    }
    let reads_so = |c: &Change| {
        transcripts.get(&c.0).and_then(|t| t.words.get(c.1..=c.2)).is_some_and(|w| w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ") == c.3)
    };
    // a long clip selected twice is many changes of one word: kept in a set and scanned in order,
    // not compared pair by pair
    let mut seen: BTreeSet<Change> = BTreeSet::new();
    let mut out: Vec<Change> = Vec::new();
    for c in &changes {
        let tokens: Vec<&str> = c.3.split_whitespace().collect();
        let each: Vec<Change> = if per_item[&c.0] > 1 && tokens.len() == c.2 + 1 - c.1 {
            tokens.iter().enumerate().map(|(k, t)| (c.0, c.1 + k, c.1 + k, t.to_string())).collect()
        } else {
            vec![c.clone()]
        };
        for c in each {
            if seen.insert(c.clone()) {
                out.push(c);
            }
        }
    }
    // two changes overlap when one starts before the other ends; in order of where they start, a
    // change overlaps an earlier one when it starts before the furthest end so far. They conflict
    // unless both leave their words as they read.
    let unchanged: Vec<bool> = out.iter().map(reads_so).collect();
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by_key(|&i| (out[i].0, out[i].1, out[i].2));
    let mut reach: Option<(ItemId, usize, Option<usize>)> = None;
    for i in order {
        let (item, lo, hi, _) = &out[i];
        let (all, changing) = match reach.filter(|r| r.0 == *item) {
            Some((_, all, changing)) => {
                if all >= *lo && (!unchanged[i] || changing.is_some_and(|h| h >= *lo)) {
                    return Err(bad(cmd, "the selection reaches the same words of a clip twice and corrects them differently; correct one of them"));
                }
                (all.max(*hi), if unchanged[i] { changing } else { Some(changing.map_or(*hi, |h| h.max(*hi))) })
            }
            None => (*hi, (!unchanged[i]).then_some(*hi)),
        };
        reach = Some((*item, all, changing));
    }
    Ok(out.into_iter().zip(unchanged).filter(|(_, same)| !same).map(|(c, _)| c).collect())
}

/// `transcript.editText`: the selected words read `text` from now on. The new words take the time
/// of the words they replace, so the picture and sound are untouched.
fn edit_text(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.editText";
    let text = str_p(p, "text").ok_or_else(|| bad(cmd, "`text` is required (an empty text removes the words)"))?;
    let words = view_words(s, p, cmd)?;
    let (from, to) = bounds_p(p, &words, cmd)?;
    let runs = runs(&words, from, to);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut changes: Vec<Change> = Vec::new();
    if let [r] = runs.as_slice() {
        changes.push((r.item, r.lo, r.hi, text.to_string()));
    } else {
        // The selection runs through several clips: each new word goes to the clip of the old word
        // it stands for, and every clip is corrected on its own (their times are not comparable).
        let old: Vec<String> = words[from..=to].iter().map(SeqWord::normalized).collect();
        let new: Vec<String> = tokens.iter().map(|t| normalize_word(t)).collect();
        let steps = align(&old, &new).ok_or_else(|| bad(cmd, "the text is too different from the selection to follow; correct a shorter stretch"))?;
        let mut owner = vec![0usize; old.len()];
        let mut k = 0;
        for (ri, r) in runs.iter().enumerate() {
            owner[k..k + r.len].fill(ri);
            k += r.len;
        }
        let mut parts: Vec<Vec<&str>> = vec![Vec::new(); runs.len()];
        let mut last = 0;
        let mut i = 0;
        while i < steps.len() {
            if let Aligned::Same(o, t) = steps[i] {
                last = owner[o];
                parts[last].push(tokens[t]);
                i += 1;
                continue;
            }
            // words taken out and put in between two kept ones: the new words are shared out over
            // the clips of the old ones in order (one for one when the counts match), so a change
            // across a cut keeps each word in its clip; with none taken out they go with the word
            // before
            let (mut gone, mut come) = (Vec::new(), Vec::new());
            while let Some(step) = steps.get(i).filter(|s| !matches!(s, Aligned::Same(..))) {
                match *step {
                    Aligned::Removed(o) => gone.push(o),
                    Aligned::Added(t) => come.push(t),
                    Aligned::Same(..) => {}
                }
                i += 1;
            }
            for (k, &t) in come.iter().enumerate() {
                let to = if gone.is_empty() { last } else { owner[gone[k * gone.len() / come.len()]] };
                parts[to].push(tokens[t]);
            }
            if let Some(&o) = gone.last() {
                last = owner[o];
            }
        }
        for (r, part) in runs.iter().zip(parts) {
            changes.push((r.item, r.lo, r.hi, part.join(" ")));
        }
    }
    let changes = settle(&s.project.transcripts, changes, cmd)?;
    let mut next = working(s);
    apply(&mut next, changes, cmd)?;
    commit(s, "Correct Transcript Text", cmd, next)?;
    Ok(json!({"words": tokens.len()}))
}

/// `transcript.replace`: replace what a search finds, everywhere or at one result.
fn replace(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.replace";
    let query = str_p(p, "query").filter(|q| !q.trim().is_empty()).ok_or_else(|| bad(cmd, "`query` is required"))?;
    // absent or "": what is found is removed; anything but text is refused, not read as ""
    let with = match p.get("with") {
        None | Some(Value::Null) => "",
        Some(Value::String(w)) => w.trim(),
        Some(other) => return Err(bad(cmd, format!("`with` is text (\"\" removes what is found), not {other}"))),
    };
    let words = view_words(s, p, cmd)?;
    let hits = tx::search_with(&words, query, search_options(p));
    let total = hits.len();
    let chosen: Vec<std::ops::Range<usize>> = match index_p(p, "index", cmd)? {
        Some(i) => vec![hits.get(i).cloned().ok_or_else(|| bad(cmd, format!("no result {i} (the search has {total} results)")))?],
        None if bool_p(p, "all").unwrap_or(true) => hits,
        None => hits.into_iter().take(1).collect(),
    };
    // the last query word the search matched by: one with a letter or digit in it (a lone "?" is
    // not searched for)
    let query_last = query.split_whitespace().rfind(|w| w.chars().any(char::is_alphanumeric)).unwrap_or("");
    let mut changes = Vec::new();
    let mut skipped = 0;
    let mut end = 0;
    for h in chosen {
        // overlapping results ("a a a" for "a a"): the first one wins
        if h.start < end {
            continue;
        }
        let rs = runs(&words, h.start, h.end - 1);
        let [r] = rs.as_slice() else {
            // a phrase said across a cut is two clips' words: there is no one place to write it
            skipped += 1;
            continue;
        };
        end = h.end;
        changes.push((r.item, r.lo, r.hi, tx::replaced_text(&words[h.start].text, &words[h.end - 1].text, query_last, with)));
    }
    if changes.is_empty() {
        return Ok(json!({"replaced": 0, "results": total, "skipped": skipped}));
    }
    let mut next = working(s);
    let done = apply(&mut next, changes, cmd)?;
    commit(s, "Replace in Transcript", cmd, next)?;
    Ok(json!({"replaced": done, "results": total, "skipped": skipped}))
}

/// A join made by hand does not outlive a speaker change at it: the paragraph break is left to the
/// speakers again at word `i`.
fn unjoin(t: &mut Transcript, i: usize) {
    if let Some(w) = t.words.get_mut(i)
        && w.para == Some(false)
    {
        w.para = None;
    }
}

/// `transcript.setSpeaker`: the selected words are said by `speaker` (a name; a new name adds the
/// speaker), or by nobody when it is null.
fn set_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.setSpeaker";
    let name = match p.get("speaker") {
        Some(Value::String(n)) if !n.trim().is_empty() => Some(n.trim().to_string()),
        Some(Value::Null) => None,
        _ => return Err(bad(cmd, "`speaker` (a name, or null for none) is required")),
    };
    let words = view_words(s, p, cmd)?;
    let (from, to) = bounds_p(p, &words, cmd)?;
    let mut next = working(s);
    let mut n = 0;
    let runs = runs(&words, from, to);
    // the media words selected: a join between two of them is inside the selection, not at its
    // edge, even with a cut between them (two runs)
    let selected: BTreeSet<(ItemId, usize)> = runs.iter().flat_map(|r| (r.lo..=r.hi).map(move |i| (r.item, i))).collect();
    for r in &runs {
        let t = transcript_mut(&mut next, r.item, cmd)?;
        let index = match &name {
            Some(name) => Some(t.speaker_index(name).ok_or_else(|| bad(cmd, "the transcript has too many speakers"))?),
            None => None,
        };
        let words = t.words.get_mut(r.lo..=r.hi).ok_or_else(|| bad(cmd, "word index out of range"))?;
        let (first, last) = (words[0].speaker, words[words.len() - 1].speaker);
        for w in words {
            w.speaker = index;
            n += 1;
        }
        // a join made by hand stays where the speaker did not change
        if first != index && !(r.lo > 0 && selected.contains(&(r.item, r.lo - 1))) {
            unjoin(t, r.lo);
        }
        if last != index && !selected.contains(&(r.item, r.hi + 1)) {
            unjoin(t, r.hi + 1);
        }
    }
    commit(s, "Change Speaker", cmd, next)?;
    Ok(json!({"words": n}))
}

/// The transcripts a speaker command works on: `item`'s, else those heard in the active sequence,
/// else every one.
fn speaker_items(s: &Session, p: &Value, cmd: &str) -> Result<Vec<ItemId>> {
    if let Some(i) = super::item_p(p, cmd)? {
        let item = media_item(s, i).filter(|m| s.project.transcripts.contains_key(m)).ok_or_else(|| bad(cmd, "the item has no transcript"))?;
        return Ok(vec![item]);
    }
    let mut heard: Vec<ItemId> = Vec::new();
    for w in super::sequence_words(s) {
        if !heard.contains(&w.item) {
            heard.push(w.item);
        }
    }
    if heard.is_empty() {
        heard = s.project.transcripts.keys().copied().collect();
    }
    Ok(heard)
}

fn name_p<'a>(p: &'a Value, k: &str, cmd: &str) -> Result<&'a str> {
    str_p(p, k).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, format!("`{k}` is required")))
}

/// `transcript.addSpeaker`: a speaker nobody has been given words of yet (Edit Speakers ▸ Add).
fn add_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.addSpeaker";
    let name = name_p(p, "name", cmd)?;
    let mut next = working(s);
    let mut n = 0;
    for item in speaker_items(s, p, cmd)? {
        let t = transcript_mut(&mut next, item, cmd)?;
        if !t.speakers.iter().any(|k| k.name == name) {
            t.speaker_index(name).ok_or_else(|| bad(cmd, "the transcript has too many speakers"))?;
            n += 1;
        }
    }
    if n == 0 {
        return Err(EngineError::Other(format!("there is already a speaker named {name}")));
    }
    commit(s, "Add Speaker", cmd, next)?;
    Ok(json!({"added": n}))
}

/// `transcript.removeSpeaker`: the speaker leaves the list; the words go to `replaceWith` or to
/// nobody.
fn remove_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.removeSpeaker";
    let name = name_p(p, "speaker", cmd)?;
    let replacement = str_p(p, "replaceWith").map(str::trim).filter(|n| !n.is_empty());
    if replacement == Some(name) {
        return Err(bad(cmd, "`replaceWith` is the speaker being removed"));
    }
    let mut next = working(s);
    let (mut n, mut moved) = (0, 0);
    for item in speaker_items(s, p, cmd)? {
        let t = transcript_mut(&mut next, item, cmd)?;
        let Some(index) = t.speakers.iter().position(|k| k.name == name).and_then(|i| u32::try_from(i).ok()) else { continue };
        let to = match replacement {
            Some(r) => Some(t.speaker_index(r).ok_or_else(|| bad(cmd, "the transcript has too many speakers"))?),
            None => None,
        };
        moved += t.words.iter().filter(|w| w.speaker == Some(index)).count();
        t.remove_speaker(index, to);
        n += 1;
    }
    if n == 0 {
        return Err(EngineError::Other("no such speaker".into()));
    }
    commit(s, "Remove Speaker", cmd, next)?;
    Ok(json!({"removed": n, "words": moved}))
}

fn gap_p(p: &Value) -> Tick {
    Tick::from_seconds_f64(f64_p(p, "paragraphGapSeconds").unwrap_or(1.5))
}

/// `transcript.splitParagraph`: a paragraph starts at word `at`.
fn split_paragraph(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.splitParagraph";
    let words = view_words(s, p, cmd)?;
    let at = index_p(p, "at", cmd)?.ok_or_else(|| bad(cmd, "`at` (the word the new paragraph starts with) is required"))?;
    let w = words.get(at).ok_or_else(|| bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())))?;
    if tx::paragraphs(&words, gap_p(p)).iter().any(|r| r.start == at) {
        return Err(EngineError::Other("a paragraph already starts at that word".into()));
    }
    let mut next = working(s);
    let t = transcript_mut(&mut next, w.item, cmd)?;
    t.words.get_mut(w.index).ok_or_else(|| bad(cmd, "word index out of range"))?.para = Some(true);
    commit(s, "Split Paragraph", cmd, next)?;
    Ok(json!({"at": at}))
}

/// `transcript.mergeParagraphs`: the paragraphs the words `from..=to` reach into become one, said
/// by the first one's speaker.
fn merge_paragraphs(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.mergeParagraphs";
    let words = view_words(s, p, cmd)?;
    let (from, to) = bounds_p(p, &words, cmd)?;
    let paras = tx::paragraphs(&words, gap_p(p));
    let first = paras.iter().position(|r| r.contains(&from)).ok_or_else(|| bad(cmd, "word index out of range"))?;
    let last = paras.iter().position(|r| r.contains(&to)).ok_or_else(|| bad(cmd, "word index out of range"))?;
    if first == last {
        return Err(EngineError::Other("select text in more than one paragraph to join them".into()));
    }
    let speaker = words[paras[first].start].speaker.clone();
    let mut next = working(s);
    for r in &paras[first + 1..=last] {
        for (k, i) in r.clone().enumerate() {
            let w = &words[i];
            let t = transcript_mut(&mut next, w.item, cmd)?;
            let index = match &speaker {
                Some(name) => Some(t.speaker_index(name).ok_or_else(|| bad(cmd, "the transcript has too many speakers"))?),
                None => None,
            };
            let word = t.words.get_mut(w.index).ok_or_else(|| bad(cmd, "word index out of range"))?;
            word.speaker = index;
            if k == 0 {
                word.para = Some(false);
            }
        }
    }
    commit(s, "Join Paragraphs", cmd, next)?;
    Ok(json!({"from": paras[first].start, "to": paras[last].end - 1, "paragraphs": last - first + 1}))
}

fn seconds(t: Tick) -> f64 {
    t.0 as f64 / TICKS_PER_SECOND as f64
}

/// `transcript.findPauses`: the pauses a review steps through (and the panel shows as `[...]`).
fn find_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let words = view_words(s, p, "transcript.findPauses")?;
    let list: Vec<Value> = tx::pauses(&words, min_pause_p(p))
        .into_iter()
        .map(|x| json!({"after": x.after, "start": x.start.0, "end": x.end.0, "seconds": seconds(x.end - x.start)}))
        .collect();
    Ok(json!({"pauses": list}))
}

/// `transcript.findFillers`: the filler words a review steps through.
fn find_fillers(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.findFillers";
    let words = view_words(s, p, cmd)?;
    let list: Vec<Value> = tx::find_fillers(&words, &fillers_p(p, cmd)?)
        .into_iter()
        .map(|h| {
            let text = words[h.clone()].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            json!({"from": h.start, "to": h.end - 1, "text": text, "start": words[h.start].start.0, "end": words[h.end - 1].end.0})
        })
        .collect();
    Ok(json!({"fillers": list}))
}

pub(super) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.editText",
            "Correct Text",
            &[],
            r#"{"from":word,"to":word?,"text":str,"item":id? (word indices of that clip's transcript)}"#,
            has_transcripts,
            edit_text,
            true,
        ),
        spec(
            "transcript.replace",
            "Replace in Transcript…",
            &[],
            r#"{"query":str,"with":str,"all":bool=true,"index":n? (one search result),"wholeWord":bool?,"matchCase":bool?,"item":id?}"#,
            has_transcripts,
            replace,
            true,
        ),
        spec("transcript.setSpeaker", "Change Speaker", &[], r#"{"from":word,"to":word?,"speaker":str|null,"item":id?}"#, has_transcripts, set_speaker, true),
        spec("transcript.addSpeaker", "Add Speaker…", &[], r#"{"name":str,"item":id?}"#, has_transcripts, add_speaker, true),
        spec("transcript.removeSpeaker", "Remove Speaker", &[], r#"{"speaker":str,"replaceWith":str?,"item":id?}"#, has_transcripts, remove_speaker, true),
        spec("transcript.splitParagraph", "Split Paragraph", &[], r#"{"at":word,"item":id?,"paragraphGapSeconds":f?}"#, has_transcripts, split_paragraph, true),
        spec(
            "transcript.mergeParagraphs",
            "Join Paragraphs",
            &[],
            r#"{"from":word,"to":word,"item":id?,"paragraphGapSeconds":f?}"#,
            has_transcripts,
            merge_paragraphs,
            true,
        ),
        spec("transcript.findPauses", "List Pauses", &[], r#"{"minSeconds":f=1,"item":id?}"#, always, find_pauses, false),
        spec("transcript.findFillers", "List Filler Words", &[], r#"{"fillers":[str]?,"item":id?}"#, always, find_fillers, false),
    ]
}
