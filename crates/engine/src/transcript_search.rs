//! Project-wide, source-time transcript search. It never edits the document or media.
use std::collections::VecDeque;

use filmcraft_project::transcript::{normalize_word, trim_word};
use filmcraft_project::{ItemId, ItemKind, Project};
use filmcraft_time::Tick;
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::{bad, str_p};
use crate::{Result, Session};

const MAX_WORDS: usize = 1_000_000;
/// The longest query, in bytes.
pub const MAX_QUERY_BYTES: usize = 1024;
const MAX_ITEMS: usize = 100_000;
/// Longer words are not searched, so a hostile transcript cannot make one huge string be normalized.
const MAX_WORD_BYTES: usize = 8192;
/// Each this many bytes of a word cost one more word of a [`Scan::step`]'s budget, so a transcript
/// of very long words takes more steps and not longer ones. Real words are shorter and cost one.
const BUDGET_BYTES: usize = 64;
/// A result's words around the match stop once it carries about this many bytes. The match itself
/// is shown in full, as the query bounds it.
const EXCERPT_BYTES: usize = 1024;
/// The punctuation shown on each side of a matched word, in characters: the rest is cut, so a
/// hostile transcript cannot bury the word in it.
const EDGE_CHARS: usize = 8;
/// The words of context a result shows on each side of the match.
const CONTEXT_WORDS: usize = 3;

#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub item: ItemId,
    pub name: String,
    pub from: usize,
    pub to: usize,
    pub start: Tick,
    pub end: Tick,
    pub text: String,
    pub context: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub matches: Vec<Hit>,
    pub transcribed_sources: usize,
    pub untranscribed_sources: usize,
    pub scanned_words: usize,
    /// Words over 8 KB, which are not searched; a phrase that crosses one is not found.
    pub skipped_words: usize,
    /// Matches whose times fall outside their source; they are not listed.
    pub out_of_range_matches: usize,
    /// The search stopped at the result, item or word limit, or was cancelled: more matches may exist.
    pub incomplete: bool,
}

/// The most words in a query.
pub const MAX_QUERY_WORDS: usize = 32;

/// Why [`search`] refused a query, so an interface can say it in its own language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryError {
    /// Longer than [`MAX_QUERY_BYTES`].
    TooLong,
    /// More than [`MAX_QUERY_WORDS`] words.
    TooManyWords,
    /// A result limit outside 1–500.
    BadLimit,
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::TooLong => write!(f, "search query must be at most {MAX_QUERY_BYTES} bytes"),
            QueryError::TooManyWords => write!(f, "search query must contain at most {MAX_QUERY_WORDS} words"),
            QueryError::BadLimit => f.write_str("search limit must be between 1 and 500"),
        }
    }
}

fn terms(query: &str) -> std::result::Result<Vec<String>, QueryError> {
    if query.len() > MAX_QUERY_BYTES {
        return Err(QueryError::TooLong);
    }
    let words: Vec<_> = query.split_whitespace().map(normalize_word).filter(|w| !w.is_empty()).collect();
    if words.len() > MAX_QUERY_WORDS {
        return Err(QueryError::TooManyWords);
    }
    Ok(words)
}

/// The text of the matched `words`.
fn excerpt(words: &[filmcraft_project::Word]) -> String {
    words.iter().map(|word| matched(&word.text)).collect::<Vec<_>>().join(" ")
}

/// A matched word with the punctuation beside it.
fn matched(text: &str) -> &str {
    let word = trim_word(text);
    let start = text.find(word).unwrap_or(0);
    let (before, from_word) = text.split_at(start);
    let after = from_word.strip_prefix(word).unwrap_or_default();
    let lead: usize = before.chars().rev().take(EDGE_CHARS).map(char::len_utf8).sum();
    let trail: usize = after.chars().take(EDGE_CHARS).map(char::len_utf8).sum();
    text.get(start - lead..start + word.len() + trail).unwrap_or(word)
}

/// A word beside a match, cut short as imported transcripts can have enormous ones.
fn clipped(word: &filmcraft_project::Word) -> impl Iterator<Item = char> + '_ {
    word.text.chars().take(128)
}

/// The match `words[from..=to]` with the words around it, nearest first until there is no room, so
/// very long neighbours never push the match itself out.
fn context(words: &[filmcraft_project::Word], from: usize, to: usize) -> String {
    let mut out = excerpt(&words[from..=to]);
    let mut before = words[..from].iter().rev();
    let mut after = words[to + 1..].iter();
    for _ in 0..CONTEXT_WORDS {
        if out.len() < EXCERPT_BYTES
            && let Some(word) = before.next()
        {
            out = clipped(word).chain(std::iter::once(' ')).chain(out.chars()).collect();
        }
        if out.len() < EXCERPT_BYTES
            && let Some(word) = after.next()
        {
            out.push(' ');
            out.extend(clipped(word));
        }
    }
    out
}

/// What reading `word` costs of a [`Scan::step`]'s budget.
fn cost(word: &filmcraft_project::Word) -> usize {
    match word.text.len() {
        // skipped unread
        len if len > MAX_WORD_BYTES => 1,
        len => 1 + len / BUDGET_BYTES,
    }
}

/// Literal word phrases, Unicode lowercase, ignoring punctuation at word edges (as the transcript
/// editor does). `keep_going` makes background readers cancellable; a cancelled report is incomplete.
pub fn search(project: &Project, query: &str, limit: usize, mut keep_going: impl FnMut() -> bool) -> std::result::Result<Report, QueryError> {
    let mut scan = Scan::new(project, query, limit)?;
    loop {
        if !keep_going() {
            scan.report.incomplete = true;
            break;
        }
        if scan.step(project, CANCEL_EVERY) {
            break;
        }
    }
    Ok(scan.into_report())
}

/// Words a [`search`] reads between checks of `keep_going`.
const CANCEL_EVERY: usize = 4096;

/// A project search that stops after a bounded amount of work and resumes where it stopped, so a
/// host without threads (the web build) can spread it over frames and drop it for a newer query.
/// Every [`Scan::step`] must be given the project the scan was made for.
pub struct Scan {
    needle: Vec<String>,
    limit: usize,
    /// The item to read next, from word `word`; `None` before the first.
    at: Option<ItemId>,
    word: usize,
    window: VecDeque<String>,
    items_read: usize,
    /// Still reading words; once the search stops early the rest of the items are only counted.
    searching: bool,
    done: bool,
    report: Report,
}

impl Scan {
    /// Check the query; no item is read yet. The sources are counted as [`Scan::step`] reaches
    /// them, within its budget, so a host that steps on its UI thread never walks the whole
    /// project in one go.
    pub fn new(project: &Project, query: &str, limit: usize) -> std::result::Result<Self, QueryError> {
        if !(1..=500).contains(&limit) {
            return Err(QueryError::BadLimit);
        }
        let needle = terms(query)?;
        let report = Report { incomplete: project.items.len() > MAX_ITEMS, ..Report::default() };
        let searching = !needle.is_empty();
        let window = VecDeque::with_capacity(needle.len());
        Ok(Scan { needle, limit, at: None, word: 0, window, items_read: 0, searching, done: false, report })
    }

    /// Count `item` among the transcribed or untranscribed sources, if it is one.
    fn count(&mut self, project: &Project, item: &filmcraft_project::ProjectItem) {
        if matches!(&item.kind, ItemKind::Media(m) if m.info.has_audio()) {
            if project.transcripts.contains_key(&item.id) {
                self.report.transcribed_sources += 1;
            } else {
                self.report.untranscribed_sources += 1;
            }
        }
    }

    /// Read up to about `budget` words (each item also counts one, and each [`BUDGET_BYTES`] of a
    /// long word one more); true once the search is finished and every source counted.
    pub fn step(&mut self, project: &Project, budget: usize) -> bool {
        let mut spent = 0;
        while !self.done {
            let next = match self.at {
                None => project.items.iter().next(),
                Some(id) => project.items.range(id..).next(),
            };
            let Some((&id, item)) = next else {
                self.done = true;
                break;
            };
            if self.items_read >= MAX_ITEMS {
                self.done = true;
                break;
            }
            self.at = Some(id);
            if self.searching
                && let (ItemKind::Media(media), Some(transcript)) = (&item.kind, project.transcripts.get(&id))
            {
                while self.word < transcript.words.len() {
                    if spent >= budget {
                        return false;
                    }
                    if self.report.scanned_words >= MAX_WORDS {
                        self.report.incomplete = true;
                        self.searching = false;
                        break;
                    }
                    let index = self.word;
                    spent += cost(&transcript.words[index]);
                    self.word += 1;
                    if !self.read(item, media, transcript, index) {
                        self.searching = false;
                        break;
                    }
                }
            }
            self.count(project, item);
            spent += 1;
            self.items_read += 1;
            self.word = 0;
            self.window.clear();
            match project.items.range((std::ops::Bound::Excluded(id), std::ops::Bound::Unbounded)).next() {
                Some((&following, _)) => self.at = Some(following),
                None => self.done = true,
            }
            if spent >= budget && !self.done {
                return false;
            }
        }
        true
    }

    /// Read word `index` of `item`'s transcript; false when the result limit stops the search.
    fn read(
        &mut self,
        item: &filmcraft_project::ProjectItem,
        media: &filmcraft_project::MediaClip,
        transcript: &filmcraft_project::Transcript,
        index: usize,
    ) -> bool {
        let report = &mut self.report;
        let word = &transcript.words[index];
        report.scanned_words += 1;
        // Do not normalize unbounded hostile strings.
        if word.text.len() > MAX_WORD_BYTES {
            self.window.clear();
            report.skipped_words += 1;
            return true;
        }
        self.window.push_back(word.normalized());
        if self.window.len() > self.needle.len() {
            self.window.pop_front();
        }
        if self.window.len() != self.needle.len() || !self.window.iter().eq(self.needle.iter()) {
            return true;
        }
        let from = index + 1 - self.needle.len();
        let Some(first) = transcript.words.get(from) else { return true };
        // Zero-length words are normal (normalizing clamps overlaps); opening one only seeks.
        if first.start.0 < 0 || word.end < first.start || word.end > media.duration() {
            report.out_of_range_matches += 1;
            return true;
        }
        if report.matches.len() == self.limit {
            report.incomplete = true;
            return false;
        }
        let matched = &transcript.words[from..=index];
        report.matches.push(Hit {
            item: item.id,
            name: item.name.chars().take(256).collect(),
            from,
            to: index,
            start: first.start,
            end: word.end,
            text: excerpt(matched),
            context: context(&transcript.words, from, index),
        });
        true
    }

    /// The report so far: complete once [`Scan::step`] returned true.
    pub fn into_report(self) -> Report {
        self.report
    }
}

/// `limit` of `transcript.search`, checked the same way in both scopes.
pub(crate) fn limit_p(p: &Value) -> Result<Option<usize>> {
    match p.get("limit") {
        None => Ok(None),
        Some(v) => match v.as_u64().filter(|n| (1..=500).contains(n)) {
            Some(n) => Ok(Some(n as usize)),
            None => Err(bad("transcript.search", "`limit` must be an integer between 1 and 500")),
        },
    }
}

pub(crate) fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let query = str_p(p, "query").ok_or_else(|| bad("transcript.search", "`query` must be a string"))?;
    let limit = limit_p(p)?.unwrap_or(100);
    let report = search(&s.project, query, limit, || true).map_err(|e| bad("transcript.search", e.to_string()))?;
    serde_json::to_value(report).map_err(|e| bad("transcript.search", e.to_string()))
}

/// Validate a hit against the current source transcript, then seek without setting project marks.
pub(crate) fn open(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "transcript.openSearchResult";
    let item = p.get("item").and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(cmd, "`item` is required"))?;
    let index = |key| p.get(key).and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(cmd, format!("`{key}` must be a word index")));
    let (from, to) = (index("from")?, index("to")?);
    // An item that is gone and a source that has no transcript (never had one, or it was cleared) are
    // different refusals, so the message says which.
    let view = crate::clip_ops::source_view(s, item).ok_or_else(|| bad(cmd, "source is gone"))?;
    let words = &s.project.transcripts.get(&item).ok_or_else(|| bad(cmd, "source has no transcript"))?.words;
    let range = words.get(from..=to).filter(|w| !w.is_empty()).ok_or_else(|| bad(cmd, "search result is out of range"))?;
    let (start, end) = (range[0].start, range[range.len() - 1].end);
    if start < view.start || end > view.end || end < start {
        return Err(bad(cmd, "search result is outside the source"));
    }
    s.execute("source.open", json!({"item":item.0}))?;
    s.execute("source.setPlayhead", json!({"time":start.0}))?;
    Ok(json!({"item":item.0,"start":start.0,"end":end.0}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn session() -> (Session, ItemId, ItemId) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clips = &s.active_sequence().unwrap().audio_tracks[0].items;
        let (a, b) = (clips[0].item, clips[1].item);
        for (item, text) in [(a, ["Before", "HÉLLO,", "world!", "hello", "world", "after"]), (b, ["Other", "hello", "world", "clip", "hello", "world"])] {
            let words: Vec<_> = text.iter().enumerate().map(|(i, w)| json!({"text":w,"start": i as i64 * 100,"end":i as i64 * 100 + 90})).collect();
            s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":words}})).unwrap();
        }
        s.state.active_sequence = None;
        (s, a, b)
    }

    #[test]
    fn project_search_finds_unused_sources_unicode_context_and_exact_ranges() {
        let (mut s, a, b) = session();
        let snapshot = s.project.clone();
        let r = s.execute("transcript.search", json!({"scope":"project","query":"hello world"})).unwrap();
        assert_eq!(r["matches"].as_array().unwrap().len(), 3);
        assert_eq!(r["matches"][0]["item"], a.0);
        assert_eq!(r["matches"][1]["item"], b.0);
        assert_eq!(r["matches"][0]["start"], 300);
        assert!(r["matches"][0]["context"].as_str().unwrap().contains("Before"));
        let r = s.execute("transcript.search", json!({"scope":"project","query":"héllo world"})).unwrap();
        assert_eq!(r["matches"][0]["start"], 100);
        assert_eq!(r["matches"][0]["end"], 290);
        assert!(Arc::ptr_eq(&snapshot, &s.project));
        assert!(s.execute("transcript.search", json!({"query":"hello"})).unwrap()["matches"].as_array().unwrap().is_empty());
    }

    #[test]
    fn hostile_parameters_limits_and_cancellation_are_bounded() {
        let (mut s, _, _) = session();
        let snapshot = s.project.clone();
        for p in [
            json!({"scope":false,"query":"hello"}),
            json!({"scope":"project","query":7}),
            json!({"scope":"project","query":"hello","limit":0}),
            json!({"scope":"project","query":"hello","limit":1.5}),
            json!({"scope":"project","query":"x".repeat(1025)}),
        ] {
            assert!(s.execute("transcript.search", p).is_err());
        }
        let r = search(&s.project, "hello world", 1, || true).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert!(r.incomplete);
        let r = search(&s.project, "hello", 100, || false).unwrap();
        assert_eq!(r.scanned_words, 0);
        assert!(r.incomplete);
        assert!(search(&s.project, " ", 100, || true).unwrap().matches.is_empty());
        assert!(Arc::ptr_eq(&snapshot, &s.project));
    }

    #[test]
    fn a_scan_in_small_steps_finds_what_one_pass_finds() {
        let (s, _, _) = session();
        let key = |r: &Report| r.matches.iter().map(|h| (h.item, h.from, h.to)).collect::<Vec<_>>();
        let whole = search(&s.project, "hello world", 100, || true).unwrap();
        assert!(!whole.matches.is_empty());
        // a budget of one word puts a step edge inside every two-word phrase
        for budget in [1, 2, 3, 7] {
            let mut scan = Scan::new(&s.project, "hello world", 100).unwrap();
            let mut steps = 0;
            while !scan.step(&s.project, budget) {
                steps += 1;
                assert!(steps < 10_000, "a scan always finishes");
            }
            assert!(steps > 1, "budget {budget} spreads the scan over steps");
            let stepped = scan.into_report();
            assert_eq!(key(&stepped), key(&whole), "budget {budget}");
            assert_eq!(stepped.scanned_words, whole.scanned_words);
        }
    }

    /// The words of `texts`, as the only transcript of the project.
    fn transcribed(texts: &[String]) -> Session {
        let (mut s, a, b) = session();
        s.execute("transcript.delete", json!({"items": [b.0]})).unwrap();
        let words: Vec<_> = texts.iter().enumerate().map(|(i, w)| json!({"text": w, "start": i as i64 * 100, "end": i as i64 * 100 + 90})).collect();
        s.execute("transcript.set", json!({"item": a.0, "transcript": {"words": words}})).unwrap();
        s
    }

    #[test]
    fn a_step_reads_a_bounded_amount_of_long_words() {
        let mut texts = vec!["x".repeat(MAX_WORD_BYTES); 200];
        texts.push("needle".into());
        let s = transcribed(&texts);
        let budget = 1000;
        let mut scan = Scan::new(&s.project, "needle", 10).unwrap();
        let (mut steps, mut read) = (0, 0);
        loop {
            let done = scan.step(&s.project, budget);
            let bytes = (scan.report.scanned_words - read) * MAX_WORD_BYTES;
            assert!(bytes <= budget * BUDGET_BYTES + MAX_WORD_BYTES, "one step read {bytes} bytes");
            read = scan.report.scanned_words;
            steps += 1;
            assert!(steps < 10_000, "a scan always finishes");
            if done {
                break;
            }
        }
        let report = scan.into_report();
        assert_eq!((report.matches.len(), report.scanned_words, report.skipped_words), (1, texts.len(), 0));
        // ordinary words still cost one each
        let s = transcribed(&vec!["internationalization".to_string(); 2 * budget]);
        let mut scan = Scan::new(&s.project, "needle", 10).unwrap();
        while scan.report.scanned_words == 0 {
            assert!(!scan.step(&s.project, budget));
        }
        assert!(scan.report.scanned_words > budget * 9 / 10, "{} words in a step", scan.report.scanned_words);
    }

    #[test]
    fn the_context_of_a_match_always_shows_the_match() {
        let context = |texts: &[&str], query: &str| {
            let s = transcribed(&texts.iter().map(ToString::to_string).collect::<Vec<_>>());
            search(&s.project, query, 1, || true).unwrap().matches.remove(0).context
        };
        assert_eq!(
            context(&["one", "two", "three", "four", "a", "needle", "six", "seven", "eight", "nine"], "a needle"),
            "two three four a needle six seven eight"
        );
        assert_eq!(context(&["needle"], "needle"), "needle");
        // neighbours too long to show in full, as any script may have
        let long = "\u{754c}".repeat(128);
        let shown = context(&[&long, &long, &long, "needle", &long, &long, &long], "needle");
        assert_eq!(shown, format!("{long} {long} needle {long}"), "the words nearest the match, as many as fit");
        let shown = context(&[&long.repeat(20), "needle"], "needle");
        assert_eq!(shown, format!("{long} needle"), "each is cut short");
    }

    #[test]
    fn a_result_shows_the_whole_match_whatever_punctuation_is_joined_to_it() {
        let hit = |texts: &[String], query: &str| {
            let hit = search(&transcribed(texts).project, query, 1, || true).unwrap().matches.remove(0);
            assert_eq!(hit.text, hit.context);
            hit.text
        };
        let dots = "…".repeat(1000);
        let edge = "…".repeat(EDGE_CHARS);
        assert_eq!(hit(&["¿Qué?»".into()], "qué"), "¿Qué?»", "ordinary punctuation stays");
        assert_eq!(hit(&[format!("{dots}needle{dots}")], "needle"), format!("{edge}needle{edge}"));
        assert_eq!(hit(&[format!("{dots}don't")], "don't"), format!("{edge}don't"));
        // every word of a phrase, and all of a long one
        let words: Vec<_> = (0..MAX_QUERY_WORDS).map(|i| format!("{dots}w{i}")).collect();
        let query = (0..MAX_QUERY_WORDS).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        assert_eq!(hit(&words, &query), (0..MAX_QUERY_WORDS).map(|i| format!("{edge}w{i}")).collect::<Vec<_>>().join(" "));
        let long = "x".repeat(MAX_QUERY_BYTES);
        assert_eq!(hit(std::slice::from_ref(&long), &long), long);
    }

    #[test]
    fn sources_are_counted_in_steps_and_past_an_early_stop() {
        // many sources without a transcript, and a limit of one result, which stops the search at
        // the first item with a match: every source is still counted, a few per step
        let (mut s, a, _) = session();
        let untranscribed = s
            .project
            .items
            .values()
            .filter(|i| matches!(&i.kind, ItemKind::Media(m) if m.info.has_audio()) && !s.project.transcripts.contains_key(&i.id))
            .count();
        let item = s.project.item(a).unwrap().clone();
        let project = Arc::make_mut(&mut s.project);
        for i in 0..200 {
            let mut it = item.clone();
            it.id = ItemId(1_000_000 + i);
            project.items.insert(it.id, it);
        }
        let whole = search(&s.project, "hello world", 1, || true).unwrap();
        assert!(whole.incomplete, "the limit stopped the search");
        assert_eq!(whole.untranscribed_sources, untranscribed + 200);
        assert_eq!(whole.transcribed_sources, 2);
        let mut scan = Scan::new(&s.project, "hello world", 1).unwrap();
        let mut steps = 0;
        while !scan.step(&s.project, 8) {
            steps += 1;
            assert!(steps < 10_000, "a scan always finishes");
        }
        assert!(steps * 8 >= 200, "the sources were counted within the step budget");
        let stepped = scan.into_report();
        assert_eq!((stepped.transcribed_sources, stepped.untranscribed_sources), (whole.transcribed_sources, whole.untranscribed_sources));
        assert_eq!(stepped.matches.len(), whole.matches.len());
    }

    #[test]
    fn a_zero_length_word_is_found_and_opens_at_its_time() {
        let (mut s, a, _) = session();
        s.execute("transcript.set", json!({"item":a.0,"transcript":{"words":[{"text":"before","start":0,"end":90},{"text":"blink","start":100,"end":100}]}}))
            .unwrap();
        let r = search(&s.project, "blink", 100, || true).unwrap();
        assert_eq!(r.matches.len(), 1, "a word normalizing left without length is still spoken text");
        let hit = &r.matches[0];
        let opened = s.execute("transcript.openSearchResult", json!({"item":a.0,"from":hit.from,"to":hit.to})).unwrap();
        assert_eq!(opened["start"], hit.start.0);
        assert_eq!(s.state.source_item, Some(a));
    }

    #[test]
    fn skipped_words_and_unplayable_matches_are_reported_apart_from_limits() {
        let (mut s, a, b) = session();
        let words = [json!({"text":"x".repeat(9000),"start":0,"end":90}), json!({"text":"hello","start":100,"end":190})];
        s.execute("transcript.set", json!({"item":a.0,"transcript":{"words":words}})).unwrap();
        let project = Arc::make_mut(&mut s.project);
        let beyond = Arc::make_mut(project.transcripts.get_mut(&b).unwrap());
        let last = beyond.words.iter().rposition(|w| w.normalized() == "hello").unwrap();
        beyond.words[last].end = Tick(i64::MAX);
        let r = search(&s.project, "hello", 100, || true).unwrap();
        assert!(r.skipped_words > 0);
        assert!(r.out_of_range_matches > 0, "the match ending past its media is counted, not dropped silently");
        assert!(!r.incomplete, "no limit was reached, so refining the query would not help");
        assert!(r.matches.iter().all(|hit| hit.end != Tick(i64::MAX)));
    }

    #[test]
    fn limit_is_checked_and_applied_in_the_sequence_scope_too() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clips = &s.active_sequence().unwrap().audio_tracks[0].items;
        let item = clips[0].item;
        let at = |seconds: f64| (clips[0].source_in + Tick::from_seconds_f64(seconds)).0;
        let words: Vec<_> = (0..6).map(|i| json!({"text":"hello","start":at(0.2 + i as f64 * 0.5),"end":at(0.6 + i as f64 * 0.5)})).collect();
        s.execute("transcript.set", json!({"item":item.0,"transcript":{"words":words}})).unwrap();
        let all = s.execute("transcript.search", json!({"query":"hello"})).unwrap();
        let total = all["matches"].as_array().unwrap().len();
        assert!(total > 1);
        let capped = s.execute("transcript.search", json!({"query":"hello","limit":1})).unwrap();
        assert!(capped["matches"].as_array().unwrap().len() < total);
        assert_eq!(capped["incomplete"], true);
        for limit in [json!(0), json!(9999), json!(1.5)] {
            assert!(s.execute("transcript.search", json!({"query":"hello","limit":limit})).is_err());
        }
    }

    #[test]
    fn opening_hit_seeks_the_source_without_marks_or_document_changes() {
        let (mut s, a, _) = session();
        let snapshot = s.project.clone();
        let result = s.execute("transcript.openSearchResult", json!({"item":a.0,"from":1,"to":2})).unwrap();
        assert_eq!(result["start"], 100);
        assert_eq!(s.state.source_item, Some(a));
        assert!(Arc::ptr_eq(&snapshot, &s.project));
        for p in [json!({"item":a.0,"from":3,"to":1}), json!({"item":a.0,"from":0,"to":u64::MAX}), json!({"item":999999,"from":0,"to":0})] {
            assert!(s.execute("transcript.openSearchResult", p).is_err());
            assert_eq!(s.state.source_item, Some(a));
            assert!(Arc::ptr_eq(&snapshot, &s.project));
        }
        // A source with no transcript is refused for that reason, not as a source that is gone.
        let bare = s.project.items.keys().copied().find(|i| !s.project.transcripts.contains_key(i) && crate::clip_ops::source_view(&s, *i).is_some());
        let bare = bare.expect("the demo project has an untranscribed source");
        let untranscribed = s.execute("transcript.openSearchResult", json!({"item":bare.0,"from":0,"to":0})).unwrap_err().to_string();
        let gone = s.execute("transcript.openSearchResult", json!({"item":999999,"from":0,"to":0})).unwrap_err().to_string();
        assert_ne!(untranscribed, gone);
        assert!(untranscribed.contains("no transcript"), "{untranscribed}");
        assert_eq!(s.state.source_item, Some(a));
    }

    #[test]
    fn edits_undo_and_roundtrip_are_seen_by_new_searches() {
        let (mut s, a, _) = session();
        let before = search(&s.project, "héllo", 100, || true).unwrap();
        assert_eq!(before.matches.len(), 1);
        s.execute("transcript.delete", json!({"items":[a.0]})).unwrap();
        assert!(search(&s.project, "héllo", 100, || true).unwrap().matches.is_empty());
        s.undo();
        assert_eq!(search(&s.project, "héllo", 100, || true).unwrap().matches.len(), 1);
        let encoded = serde_json::to_vec(&*s.project).unwrap();
        let reopened: Project = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(search(&reopened, "hello world", 100, || true).unwrap().matches.len(), 3);
    }
}
