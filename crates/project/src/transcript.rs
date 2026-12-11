//! Transcripts of media clips (Text panel ▸ Transcript).
//!
//! A [`Transcript`] belongs to one media item (`Project::transcripts`, keyed by the item id) and
//! lists the spoken [`Word`]s with their **media-time** bounds, so it stays valid however the clip
//! is trimmed, moved or reused: the sequence transcript is derived from the clip transcripts by
//! mapping each word through the track items that show it (`filmcraft_edit::transcript`).
//!
//! Speakers are numbered per transcript (`Word::speaker` indexes [`Transcript::speakers`]); the
//! Text panel shows and renames them by name, so two clips whose speakers share a name read as one
//! speaker in the sequence transcript.

use filmcraft_time::{Tick, TimeRange};
use serde::{Deserialize, Serialize};

/// One transcribed word.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    /// The word as written, with attached punctuation (`"Hello,"`). No surrounding spaces.
    pub text: String,
    /// Media time of the word's first sample.
    pub start: Tick,
    /// Media time just after the word (exclusive).
    pub end: Tick,
    /// Index into [`Transcript::speakers`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u32>,
    /// Recogniser confidence 0..1 (1 for hand-made or corrected words).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub confidence: f32,
    /// A paragraph (Text panel segment) boundary set by hand: `Some(true)` starts a paragraph at
    /// this word, `Some(false)` joins it to the word before it, `None` leaves the break to the
    /// speaker change or pause before the word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para: Option<bool>,
}

fn one() -> f32 {
    1.0
}
fn is_one(v: &f32) -> bool {
    *v == 1.0
}

impl Word {
    pub fn new(text: impl Into<String>, start: Tick, end: Tick) -> Self {
        Self { text: text.into(), start, end, speaker: None, confidence: 1.0, para: None }
    }
    pub fn range(&self) -> TimeRange {
        TimeRange::from_bounds(self.start, self.end.max(self.start))
    }
    /// Lower-case text without leading/trailing punctuation (`"Um,"` → `"um"`), for search and
    /// filler-word matching.
    pub fn normalized(&self) -> String {
        normalize_word(&self.text)
    }
}

/// The text of a word that stands for a filler sound ("um") the recogniser marked without writing
/// it out. Transcript files from other editors carry these as empty words tagged as a
/// disfluency; here the mark is a word like any other, so it is seen, selected and cut as one.
pub const FILLER_MARK: &str = "[filler]";

/// Lower-case `s` and trim punctuation and symbols from both ends (apostrophes inside a word stay:
/// `"Don't!"` → `"don't"`).
pub fn normalize_word(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// A speaker label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Speaker {
    pub name: String,
}

/// Longest speaker name [`Transcript::speaker_name`] hands out, in bytes.
pub const MAX_SPEAKER_NAME_BYTES: usize = 256;

/// Distinct speakers one transcript can label; [`Transcript::normalize`] drops larger indices.
pub const MAX_SPEAKERS: u32 = 1024;

/// The transcript of one media item.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transcript {
    /// ISO 639-1 code of the spoken language (`"en"`).
    pub language: String,
    /// What produced it: a model id (`"whisper-base"`), `"imported"` or `"manual"`.
    pub source: String,
    pub speakers: Vec<Speaker>,
    /// Words in time order, non-overlapping.
    pub words: Vec<Word>,
}

impl Transcript {
    /// The speaker name of `word` (`"Speaker 2"` when the label list is short; `None` when the word
    /// has no speaker).
    ///
    /// The name is cut to [`MAX_SPEAKER_NAME_BYTES`]: every word of a derived transcript carries a
    /// copy, so one huge stored name must not be copied into thousands of words.
    pub fn speaker_name(&self, word: &Word) -> Option<String> {
        let i = word.speaker? as usize;
        Some(match self.speakers.get(i) {
            Some(s) => {
                let end = (0..=MAX_SPEAKER_NAME_BYTES.min(s.name.len())).rev().find(|&e| s.name.is_char_boundary(e)).unwrap_or(0);
                s.name[..end].to_string()
            }
            None => format!("Speaker {}", i + 1),
        })
    }

    /// The text of all words joined by spaces.
    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    /// Indices of the words overlapping the media range.
    pub fn words_in(&self, r: TimeRange) -> std::ops::Range<usize> {
        let a = self.words.partition_point(|w| w.end <= r.start);
        let b = self.words.partition_point(|w| w.start < r.end());
        a..b.max(a)
    }

    /// Sort words by time and make the transcript well formed: empty words dropped, `end >= start`,
    /// no overlaps (a word ends at the next one's start at the latest), speaker indices in range
    /// (missing labels are added as "Speaker N").
    pub fn normalize(&mut self) {
        self.words.retain(|w| !w.text.trim().is_empty());
        for w in &mut self.words {
            w.text = w.text.trim().to_string();
            if w.end < w.start {
                w.end = w.start;
            }
            w.confidence = w.confidence.clamp(0.0, 1.0);
        }
        self.words.sort_by_key(|w| (w.start, w.end));
        for i in 1..self.words.len() {
            let s = self.words[i].start;
            if self.words[i - 1].end > s {
                self.words[i - 1].end = s.max(self.words[i - 1].start);
            }
        }
        // The largest index sizes the label table, so a single hostile word must not make it
        // allocate billions of labels: indices past the ceiling lose their speaker.
        for w in &mut self.words {
            if w.speaker.is_some_and(|s| s >= MAX_SPEAKERS) {
                w.speaker = None;
            }
        }
        let max = self.words.iter().filter_map(|w| w.speaker).max();
        if let Some(m) = max {
            while self.speakers.len() <= m as usize {
                let n = self.speakers.len() + 1;
                self.speakers.push(Speaker { name: format!("Speaker {n}") });
            }
        }
    }

    /// Index of the speaker named `name`, adding the label when there is none (`None` when the
    /// transcript already has [`MAX_SPEAKERS`] labels).
    pub fn speaker_index(&mut self, name: &str) -> Option<u32> {
        if let Some(i) = self.speakers.iter().position(|s| s.name == name) {
            return u32::try_from(i).ok();
        }
        if self.speakers.len() >= MAX_SPEAKERS as usize {
            return None;
        }
        self.speakers.push(Speaker { name: name.to_string() });
        u32::try_from(self.speakers.len() - 1).ok()
    }

    /// Remove the speaker label `index`: its words take `replacement` (an index as it is before
    /// the removal) or lose their speaker, and later labels move down one.
    pub fn remove_speaker(&mut self, index: u32, replacement: Option<u32>) {
        if index as usize >= self.speakers.len() {
            return;
        }
        let replacement = replacement.filter(|r| *r != index && (*r as usize) < self.speakers.len());
        self.speakers.remove(index as usize);
        let moved = |s: u32| if s > index { s - 1 } else { s };
        for w in &mut self.words {
            w.speaker = match w.speaker {
                Some(s) if s == index => replacement.map(moved),
                Some(s) => Some(moved(s)),
                None => None,
            };
        }
    }

    /// Replace the words `range` with the words of `text`, keeping the time the old words took
    /// (see [`retime`]). Returns how many words stand there now.
    pub fn replace_words(&mut self, range: std::ops::Range<usize>, text: &str) -> usize {
        let range = range.start.min(self.words.len())..range.end.min(self.words.len());
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let before = range.start.checked_sub(1).and_then(|i| self.words.get(i)).cloned();
        let after = self.words.get(range.end).cloned();
        let new = retime(&self.words[range.clone()], &tokens, before.as_ref(), after.as_ref());
        let n = new.len();
        self.words.splice(range, new);
        n
    }

    /// Validate the invariants [`Transcript::normalize`] establishes.
    pub fn check(&self) -> Result<(), String> {
        for (i, w) in self.words.iter().enumerate() {
            if w.end < w.start {
                return Err(format!("word {i} ({:?}) ends before it starts", w.text));
            }
            if i > 0 && self.words[i - 1].end > w.start {
                return Err(format!("word {i} ({:?}) overlaps the word before it", w.text));
            }
            if let Some(s) = w.speaker
                && s as usize >= self.speakers.len()
            {
                return Err(format!("word {i} has speaker {s}, but there are {} speakers", self.speakers.len()));
            }
        }
        Ok(())
    }

    /// Replace the words in the media range `range` with the words of `part` that fall in it, and
    /// keep the words outside it: what transcribing part of an item again changes.
    ///
    /// A word is in the range when its midpoint is (as the sequence transcript decides which clip
    /// a word is heard through); the words taken from `part` are clamped to the range. Speakers of
    /// `part` are matched to this transcript's speakers by name, and names it does not have yet
    /// are added. The language and source stay unless this transcript has none. The result is
    /// [normalized](Self::normalize).
    ///
    /// The words kept outside the range keep their bounds: a new word that overlaps one (a kept
    /// word whose midpoint is outside the range can reach into it) is cut back to the kept word's
    /// edge, and dropped when nothing of it is left.
    ///
    /// Fails, and changes nothing, when the new speakers would take the transcript past
    /// [`MAX_SPEAKERS`].
    pub fn splice(&mut self, range: TimeRange, part: &Transcript) -> Result<(), String> {
        let inside = |w: &Word| {
            // i128: a stored word may span nearly the whole i64 range, so `end - start` can overflow
            let (a, b) = (i128::from(w.start.0), i128::from(w.end.max(w.start).0));
            i64::try_from(a + (b - a) / 2).is_ok_and(|mid| range.contains(Tick(mid)))
        };
        // Map the new words' speakers first, so a transcript that cannot take them stays as it was.
        let mut speakers = self.speakers.clone();
        let mut incoming = Vec::new();
        for word in part.words.iter().filter(|w| inside(w)) {
            let mut w = word.clone();
            w.start = w.start.max(range.start);
            w.end = w.end.min(range.end()).max(w.start);
            if let Some(i) = word.speaker {
                let name = part.speakers.get(i as usize).map_or_else(|| format!("Speaker {}", i as usize + 1), |s| s.name.clone());
                let at = match speakers.iter().position(|s| s.name == name) {
                    Some(at) => at,
                    None => {
                        speakers.push(Speaker { name });
                        speakers.len() - 1
                    }
                };
                match u32::try_from(at) {
                    Ok(at) if at < MAX_SPEAKERS => w.speaker = Some(at),
                    _ => return Err(format!("the merged transcript would have more than {MAX_SPEAKERS} speakers")),
                }
            }
            incoming.push(w);
        }
        self.speakers = speakers;
        self.words.retain(|w| !inside(w));
        self.words.sort_by_key(|w| (w.start, w.end));
        let mut fitted = Vec::with_capacity(incoming.len());
        for mut w in incoming {
            let empty = w.end == w.start;
            for k in self.words_in(w.range()) {
                let kept = &self.words[k];
                if kept.start <= w.start {
                    w.start = w.start.max(kept.end);
                } else {
                    w.end = w.end.min(kept.start);
                }
            }
            if w.end > w.start || (empty && w.end == w.start) {
                fitted.push(w);
            }
        }
        self.words.extend(fitted);
        if self.language.is_empty() {
            self.language.clone_from(&part.language);
        }
        if self.source.is_empty() {
            self.source.clone_from(&part.source);
        }
        self.normalize();
        Ok(())
    }
}

/// One step of a word alignment ([`align`]): indices into the old and the new words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aligned {
    /// Old word `.0` is new word `.1`.
    Same(usize, usize),
    /// Old word `.0` is gone.
    Removed(usize),
    /// New word `.0` was added.
    Added(usize),
}

/// The most word differences [`align`] follows before it gives up: its memory grows with the
/// square of the number of differences, and a text this far from the transcript is another text.
pub const MAX_ALIGN_DIFFERENCES: usize = 4000;

/// Align two word lists by their [`normalize_word`] forms (Myers' shortest edit script): the
/// steps in order, or `None` when they differ in more than [`MAX_ALIGN_DIFFERENCES`] words.
pub fn align(old: &[String], new: &[String]) -> Option<Vec<Aligned>> {
    // lists whose lengths differ by more than the limit differ in more words than that: refuse
    // them here, before any work that grows with their length
    if old.len().abs_diff(new.len()) > MAX_ALIGN_DIFFERENCES {
        return None;
    }
    let (n, m) = (old.len() as isize, new.len() as isize);
    let max = (n + m) as usize;
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'search: for d in 0..=max.min(MAX_ALIGN_DIFFERENCES) as isize {
        // only diagonals -d..=d are read on the way back
        trace.push(v[(off - d - 1).max(0) as usize..=(off + d + 1) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let down = k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]);
            let mut x = if down { v[(off + k + 1) as usize] } else { v[(off + k - 1) as usize] + 1 };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'search;
            }
            k += 2;
        }
    }
    let d_end = found?;
    let (mut x, mut y) = (n, m);
    let mut out = Vec::with_capacity((n.max(m)) as usize);
    for d in (0..=d_end).rev() {
        let row = &trace[d as usize];
        // `row` holds diagonals from `-d-1` (clamped to the array) on
        let base = (off - d - 1).max(0);
        let at = |k: isize| row[(off + k - base) as usize];
        let k = x - y;
        let down = k == -d || (k != d && at(k - 1) < at(k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        let px = if d == 0 { 0 } else { at(pk) };
        let py = if d == 0 { 0 } else { px - pk };
        while x > px && y > py {
            x -= 1;
            y -= 1;
            out.push(Aligned::Same(x as usize, y as usize));
        }
        if d > 0 {
            if down {
                y -= 1;
                out.push(Aligned::Added(y as usize));
            } else {
                x -= 1;
                out.push(Aligned::Removed(x as usize));
            }
        }
    }
    out.reverse();
    Some(out)
}

/// The time a word added to a transcript is given per character (about 15 characters a second),
/// when there is silence to take it from.
const ADDED_WORD_TICKS_PER_CHAR: i64 = filmcraft_time::TICKS_PER_SECOND / 15;

/// The words of `tokens` in the time the words `old` took (a text correction): one word per
/// token, in order. A token that is an old word (ignoring case and punctuation) keeps that word's
/// time; where words were changed, added or removed, the new words share the time of the old
/// words they stand for, in proportion to their length (one for one when the counts match), or
/// the silence between the neighbours when there are none. `before` and `after` are the words
/// around `old`. Changed words are sure (confidence 1) and take the speaker of what they replace.
pub fn retime(old: &[Word], tokens: &[&str], before: Option<&Word>, after: Option<&Word>) -> Vec<Word> {
    // too different to follow word by word: the whole run is one change
    try_retime(old, tokens, before, after).unwrap_or_else(|| {
        retime_steps(old, tokens, before, after, (0..old.len()).map(Aligned::Removed).chain((0..tokens.len()).map(Aligned::Added)).collect())
    })
}

/// [`retime`], or `None` when the text is too far from the words to follow ([`align`]).
pub fn try_retime(old: &[Word], tokens: &[&str], before: Option<&Word>, after: Option<&Word>) -> Option<Vec<Word>> {
    let a: Vec<String> = old.iter().map(Word::normalized).collect();
    let b: Vec<String> = tokens.iter().map(|t| normalize_word(t)).collect();
    Some(retime_steps(old, tokens, before, after, align(&a, &b)?))
}

fn retime_steps(old: &[Word], tokens: &[&str], before: Option<&Word>, after: Option<&Word>, steps: Vec<Aligned>) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < steps.len() {
        if let Aligned::Same(o, t) = steps[i] {
            let mut w = old[o].clone();
            if w.text != tokens[t] {
                w.text = tokens[t].to_string();
            }
            out.push(w);
            i += 1;
            continue;
        }
        // a run of removed and added words between two kept ones
        let (mut gone, mut come): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
        while i < steps.len() {
            match steps[i] {
                Aligned::Removed(o) => gone.push(o),
                Aligned::Added(t) => come.push(t),
                Aligned::Same(..) => break,
            }
            i += 1;
        }
        if come.is_empty() {
            continue;
        }
        let prev = out.last().or(before);
        let next = steps.get(i).and_then(|s| if let Aligned::Same(o, _) = s { old.get(*o) } else { None }).or(after);
        let model = gone.first().map(|o| &old[*o]);
        let speaker = model.map(|w| w.speaker).or(prev.map(|w| w.speaker)).or(next.map(|w| w.speaker)).flatten();
        let para = model.and_then(|w| w.para);
        if gone.len() == come.len() {
            for (o, t) in gone.iter().zip(&come) {
                out.push(Word { text: tokens[*t].to_string(), confidence: 1.0, ..old[*o].clone() });
            }
            continue;
        }
        let weights: Vec<i128> = come.iter().map(|t| tokens[*t].chars().count().max(1) as i128).collect();
        let total: i128 = weights.iter().sum();
        let (start, end) = match (gone.first(), gone.last()) {
            (Some(a), Some(b)) => (old[*a].start, old[*b].end.max(old[*a].start)),
            _ => {
                // Added words take a spoken length out of the silence, next to the word they were
                // typed beside (the one before, or the one after at the start of the text), so a
                // long pause stays a pause.
                let s = prev.map(|w| w.end).or(next.map(|w| w.start)).unwrap_or(Tick::ZERO);
                let e = next.map(|w| w.start).unwrap_or(s).max(s);
                // in i128: the silence can be wider than the tick range
                let len = (total * i128::from(ADDED_WORD_TICKS_PER_CHAR)).min(i128::from(e.0) - i128::from(s.0));
                let at = |t: i128| Tick(i64::try_from(t).unwrap_or(i64::MAX));
                if out.is_empty() && next.is_some() { (at(i128::from(e.0) - len), e) } else { (s, at(i128::from(s.0) + len)) }
            }
        };
        // in i128: words as far apart as times go span more than the tick range; each share lands
        // between `start` and `end`, so it fits back in a tick
        let span = i128::from(end.0) - i128::from(start.0);
        let share = |done: i128| i64::try_from(i128::from(start.0) + span * done / total).unwrap_or(end.0);
        let mut done = 0i128;
        for (n, t) in come.iter().enumerate() {
            let a = share(done);
            done += weights[n];
            let b = share(done);
            out.push(Word { text: tokens[*t].to_string(), start: Tick(a), end: Tick(b), speaker, confidence: 1.0, para: if n == 0 { para } else { None } });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(t: &str, a: i64, b: i64) -> Word {
        Word::new(t, Tick(a), Tick(b))
    }

    #[test]
    fn normalize_sorts_clamps_and_labels() {
        let mut t = Transcript { words: vec![w("b", 10, 30), w(" a ", 0, 15), w("", 40, 50), w("c", 35, 20)], ..Default::default() };
        t.words[0].speaker = Some(1);
        t.normalize();
        assert_eq!(t.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(t.words[0].end, Tick(10));
        assert_eq!(t.words[2].end, Tick(35));
        assert_eq!(t.speakers.len(), 2);
        assert_eq!(t.speaker_name(&t.words[1]).as_deref(), Some("Speaker 2"));
        t.check().unwrap();
    }

    #[test]
    fn a_huge_speaker_name_is_cut_at_a_character_boundary() {
        let name = "é".repeat(MAX_SPEAKER_NAME_BYTES); // two bytes each: the cut lands on a boundary
        let mut t = Transcript { words: vec![w("a", 0, 10)], speakers: vec![Speaker { name: name.clone() }], ..Default::default() };
        t.words[0].speaker = Some(0);
        let got = t.speaker_name(&t.words[0]).unwrap();
        assert_eq!(got.len(), MAX_SPEAKER_NAME_BYTES);
        assert!(name.starts_with(&got));
        t.speakers[0].name = "Ann".into();
        assert_eq!(t.speaker_name(&t.words[0]).as_deref(), Some("Ann"));
    }

    #[test]
    fn hostile_speaker_index_does_not_size_the_label_table() {
        let mut t = Transcript { words: vec![w("a", 0, 10), w("b", 10, 20)], ..Default::default() };
        t.words[0].speaker = Some(u32::MAX);
        t.words[1].speaker = Some(MAX_SPEAKERS - 1);
        t.normalize();
        assert_eq!(t.words[0].speaker, None);
        assert_eq!(t.speakers.len(), MAX_SPEAKERS as usize);
        t.check().unwrap();
    }

    #[test]
    fn align_follows_changes_additions_and_removals() {
        let v = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        use Aligned::*;
        assert_eq!(align(&v("a b c"), &v("a b c")).unwrap(), [Same(0, 0), Same(1, 1), Same(2, 2)]);
        assert_eq!(align(&v("a b c"), &v("a x c")).unwrap().iter().filter(|s| matches!(s, Same(..))).count(), 2);
        assert_eq!(align(&v("a b c d"), &v("a d")).unwrap(), [Same(0, 0), Removed(1), Removed(2), Same(3, 1)]);
        assert_eq!(align(&v("a d"), &v("a b c d")).unwrap(), [Same(0, 0), Added(1), Added(2), Same(1, 3)]);
        assert_eq!(align(&v(""), &v("x y")).unwrap(), [Added(0), Added(1)]);
        assert_eq!(align(&v("x y"), &v("")).unwrap(), [Removed(0), Removed(1)]);
        assert!(align(&v(""), &v("")).unwrap().is_empty());
        // every step is consistent on a longer shuffle
        let (a, b) = (v("the quick brown fox jumps over the lazy dog again and again"), v("a quick red fox leaps over the dog again and then again"));
        let steps = align(&a, &b).unwrap();
        let (mut x, mut y) = (0, 0);
        for s in steps {
            match s {
                Same(i, j) => {
                    assert_eq!((i, j), (x, y));
                    assert_eq!(a[i], b[j]);
                    x += 1;
                    y += 1;
                }
                Removed(i) => {
                    assert_eq!(i, x);
                    x += 1;
                }
                Added(j) => {
                    assert_eq!(j, y);
                    y += 1;
                }
            }
        }
        assert_eq!((x, y), (a.len(), b.len()));
    }

    #[test]
    fn align_refuses_lists_too_far_apart_to_follow() {
        let list = |n: usize| (0..n).map(|i| format!("w{i}")).collect::<Vec<_>>();
        let (short, long) = (list(3), list(3 + MAX_ALIGN_DIFFERENCES + 1));
        assert_eq!(align(&short, &long), None, "far more words than the transcript has");
        assert_eq!(align(&long, &short), None, "far fewer");
        // and a correction that far from the words is refused, not followed word by word
        let old = [w("a", 0, 5_000_000), w("b", 5_000_000, 10_000_000)];
        let tokens: Vec<&str> = long.iter().map(String::as_str).collect();
        assert!(try_retime(&old, &tokens, None, None).is_none());
        // `retime` still answers: the whole run is one change, in the time the old words took
        let words = retime(&old, &tokens, None, None);
        assert_eq!(words.len(), tokens.len());
        assert!(words.windows(2).all(|p| p[0].end <= p[1].start), "in order");
        assert!(words.first().unwrap().start >= Tick(0) && words.last().unwrap().end <= Tick(10_000_000), "inside the old words' time");
    }

    #[test]
    fn a_correction_keeps_the_time_of_the_words_it_replaces() {
        let mut t =
            Transcript { words: vec![w("I", 0, 10), w("love", 10, 30), w("mid", 40, 50), w("term", 50, 60), w("rentals.", 60, 100)], ..Default::default() };
        for x in &mut t.words {
            x.speaker = Some(0);
            x.confidence = 0.5;
        }
        t.normalize();
        // same count: one for one; an unchanged word keeps its confidence
        assert_eq!(t.replace_words(1..2, "like"), 1);
        assert_eq!((t.words[1].text.as_str(), t.words[1].start, t.words[1].end, t.words[1].confidence), ("like", Tick(10), Tick(30), 1.0));
        assert_eq!(t.words[0].confidence, 0.5);
        // two words become one: it takes the time of both
        assert_eq!(t.replace_words(2..4, "mid-term"), 1);
        assert_eq!((t.words[2].text.as_str(), t.words[2].start, t.words[2].end), ("mid-term", Tick(40), Tick(60)));
        // one word becomes three: the time is shared by length, in order, without overlap
        assert_eq!(t.replace_words(3..4, "rental and more."), 3);
        assert_eq!(t.words[3..].iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["rental", "and", "more."]);
        assert_eq!((t.words[3].start, t.words[5].end), (Tick(60), Tick(100)));
        assert!(t.words[3].end == t.words[4].start && t.words[4].end == t.words[5].start);
        assert!(t.words[3..].iter().all(|w| w.speaker == Some(0) && w.confidence == 1.0));
        // a word added between two kept words sits in the silence between them
        assert_eq!(t.replace_words(1..3, "like the mid-term"), 3);
        assert_eq!((t.words[2].text.as_str(), t.words[2].start, t.words[2].end), ("the", Tick(30), Tick(40)));
        // only capitals and punctuation changed: the timing is untouched
        let before = t.words.clone();
        t.replace_words(0..2, "i Like,");
        assert_eq!((t.words[1].text.as_str(), t.words[1].start, t.words[1].end), ("Like,", before[1].start, before[1].end));
        // an empty text removes the words
        assert_eq!(t.replace_words(0..2, "  "), 0);
        assert_eq!(t.words[0].text, "the");
        t.check().unwrap();
    }

    #[test]
    fn speakers_are_found_added_and_removed() {
        let mut t = Transcript { words: vec![w("a", 0, 10), w("b", 10, 20), w("c", 20, 30)], ..Default::default() };
        assert_eq!(t.speaker_index("Host"), Some(0));
        assert_eq!(t.speaker_index("Guest"), Some(1));
        assert_eq!(t.speaker_index("Host"), Some(0));
        assert_eq!(t.speaker_index("Crew"), Some(2));
        t.words[0].speaker = Some(0);
        t.words[1].speaker = Some(1);
        t.words[2].speaker = Some(2);
        t.remove_speaker(1, Some(2));
        assert_eq!(t.speakers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Host", "Crew"]);
        assert_eq!(t.words.iter().map(|w| w.speaker).collect::<Vec<_>>(), [Some(0), Some(1), Some(1)]);
        t.remove_speaker(0, None);
        assert_eq!(t.words.iter().map(|w| w.speaker).collect::<Vec<_>>(), [None, Some(0), Some(0)]);
        t.check().unwrap();
    }

    #[test]
    fn words_in_range_and_normalized() {
        let t = Transcript { words: vec![w("Um,", 0, 10), w("Don't!", 10, 20), w("go", 25, 30)], ..Default::default() };
        assert_eq!(t.words_in(TimeRange::from_bounds(Tick(5), Tick(24))), 0..2);
        assert_eq!(t.words_in(TimeRange::from_bounds(Tick(20), Tick(25))), 2..2);
        assert_eq!(t.words[0].normalized(), "um");
        assert_eq!(t.words[1].normalized(), "don't");
        assert_eq!(t.text(), "Um, Don't! go");
    }

    /// Words as far apart as times go (a stored or imported transcript is not checked for that):
    /// the span is worked out without overflowing, and the new words share it in order.
    #[test]
    fn a_span_wider_than_the_tick_range_is_shared_without_overflow() {
        let old = [w("x", i64::MIN + 1, i64::MIN + 2), w("y", i64::MAX - 2, i64::MAX - 1)];
        let out = retime(&old, &["p", "q", "r"], None, None);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].start, Tick(i64::MIN + 1));
        assert_eq!(out[2].end, Tick(i64::MAX - 1));
        assert!(out.windows(2).all(|p| p[0].start <= p[0].end && p[0].end <= p[1].start), "{out:?}");
        // the time added words take out of a silence that wide
        let before = w("a", i64::MIN + 1, i64::MIN + 2);
        let after = w("b", i64::MAX - 2, i64::MAX - 1);
        let out = retime(&[], &["new"], Some(&before), Some(&after));
        assert_eq!(out[0].end, after.start, "typed first: next to the word after it");
        assert!(out[0].start < out[0].end && out[0].start > before.end);
    }

    #[test]
    fn splice_keeps_the_bounds_of_words_outside_the_range() {
        // "before" ends inside the range and "after" starts inside it, but their midpoints are
        // outside, so both stay; the new words that overlap them are cut back to their edges.
        let mut t = Transcript { words: vec![w("before", 0, 100), w("middle", 100, 130), w("after", 140, 300)], ..Default::default() };
        t.normalize();
        let kept: Vec<Word> = t.words.iter().filter(|x| x.text != "middle").cloned().collect();
        let part = Transcript { words: vec![w("new1", 90, 120), w("new2", 125, 150), w("gone", 95, 99)], ..Default::default() };
        let range = TimeRange::from_bounds(Tick(60), Tick(160));
        t.splice(range, &part).unwrap();
        t.check().unwrap();
        for k in &kept {
            assert!(t.words.contains(k), "{k:?} keeps its bounds: {:?}", t.words);
        }
        let new: Vec<&Word> = t.words.iter().filter(|x| !kept.contains(x)).collect();
        assert!(new.iter().all(|x| x.text.starts_with("new")), "the old middle word is replaced, and a new word inside a kept one is dropped: {new:?}");
        assert!(new.iter().all(|x| kept.iter().all(|k| x.end <= k.start || x.start >= k.end)), "new words sit between the kept ones: {new:?}");
        assert!(["new1", "new2"].iter().all(|n| new.iter().any(|x| x.text == *n)), "new words that only partly overlap are kept: {new:?}");
    }

    #[test]
    fn splice_finds_the_midpoint_of_a_word_spanning_all_of_time() {
        let mut t = Transcript { words: vec![w("huge", -i64::MAX, i64::MAX)], ..Default::default() };
        let part = Transcript { words: vec![w("new", 2, 8)], ..Default::default() };
        t.splice(TimeRange::from_bounds(Tick(0), Tick(10)), &part).unwrap();
        assert_eq!(t.text(), "new", "the huge word's midpoint is inside the range, so it is replaced");
    }

    #[test]
    fn splice_refuses_speakers_past_the_limit_and_changes_nothing() {
        let mut t = Transcript {
            speakers: (0..MAX_SPEAKERS).map(|i| Speaker { name: format!("Person {i}") }).collect(),
            words: vec![w("old", 0, 10)],
            ..Default::default()
        };
        t.words[0].speaker = Some(MAX_SPEAKERS - 1);
        let before = t.clone();
        let mut part = Transcript { words: vec![w("new", 2, 8)], speakers: vec![Speaker { name: "Someone new".into() }], ..Default::default() };
        part.words[0].speaker = Some(0);
        assert!(t.splice(TimeRange::from_bounds(Tick(0), Tick(10)), &part).is_err());
        assert_eq!(t, before);
        part.speakers[0].name = "Person 3".into();
        t.splice(TimeRange::from_bounds(Tick(0), Tick(10)), &part).unwrap();
        assert_eq!(t.speaker_name(&t.words[0]).as_deref(), Some("Person 3"), "a known name still matches at the limit");
    }
}
