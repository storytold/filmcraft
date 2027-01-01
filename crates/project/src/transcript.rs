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
}

fn one() -> f32 {
    1.0
}
fn is_one(v: &f32) -> bool {
    *v == 1.0
}

impl Word {
    pub fn new(text: impl Into<String>, start: Tick, end: Tick) -> Self {
        Self { text: text.into(), start, end, speaker: None, confidence: 1.0 }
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

/// Lower-case `s` and trim punctuation and symbols from both ends (apostrophes inside a word stay:
/// `"Don't!"` → `"don't"`).
pub fn normalize_word(s: &str) -> String {
    trim_word(s).to_lowercase()
}

/// `s` without the punctuation and symbols at both ends.
pub fn trim_word(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Maximum length of a stored speaker voice embedding (hostile input cap).
pub const MAX_EMBEDDING_DIMS: usize = 512;

/// A speaker label, optionally carrying a normalised neural voice embedding for cross-clip
/// matching across a sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Speaker {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
}

impl Speaker {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), embedding: None }
    }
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
                self.speakers.push(Speaker::new(format!("Speaker {n}")));
            }
        }
        for sp in &mut self.speakers {
            if sp.embedding.as_ref().is_some_and(|e| e.is_empty() || e.len() > MAX_EMBEDDING_DIMS || e.iter().any(|v| !v.is_finite())) {
                sp.embedding = None;
            }
        }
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
                let (name, embedding) = part
                    .speakers
                    .get(i as usize)
                    .map_or_else(|| (format!("Speaker {}", i as usize + 1), None), |s| (s.name.clone(), s.embedding.clone()));
                let at = match speakers.iter().position(|s| s.name == name) {
                    Some(at) => at,
                    None => {
                        speakers.push(Speaker { name, embedding });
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
        let mut t = Transcript { words: vec![w("a", 0, 10)], speakers: vec![Speaker::new(name.clone())], ..Default::default() };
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
    fn words_in_range_and_normalized() {
        let t = Transcript { words: vec![w("Um,", 0, 10), w("Don't!", 10, 20), w("go", 25, 30)], ..Default::default() };
        assert_eq!(t.words_in(TimeRange::from_bounds(Tick(5), Tick(24))), 0..2);
        assert_eq!(t.words_in(TimeRange::from_bounds(Tick(20), Tick(25))), 2..2);
        assert_eq!(t.words[0].normalized(), "um");
        assert_eq!(t.words[1].normalized(), "don't");
        assert_eq!(t.text(), "Um, Don't! go");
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
            speakers: (0..MAX_SPEAKERS).map(|i| Speaker::new(format!("Person {i}"))).collect(),
            words: vec![w("old", 0, 10)],
            ..Default::default()
        };
        t.words[0].speaker = Some(MAX_SPEAKERS - 1);
        let before = t.clone();
        let mut part = Transcript { words: vec![w("new", 2, 8)], speakers: vec![Speaker::new("Someone new")], ..Default::default() };
        part.words[0].speaker = Some(0);
        assert!(t.splice(TimeRange::from_bounds(Tick(0), Tick(10)), &part).is_err());
        assert_eq!(t, before);
        part.speakers[0].name = "Person 3".into();
        t.splice(TimeRange::from_bounds(Tick(0), Tick(10)), &part).unwrap();
        assert_eq!(t.speaker_name(&t.words[0]).as_deref(), Some("Person 3"), "a known name still matches at the limit");
    }
}
