//! Text-based editing: the sequence transcript and the edits made through it.
//!
//! Clip transcripts (`filmcraft_project::Transcript`) hold words in **media time**. The sequence
//! transcript ([`sequence_words`]) maps them through the audio track items that play them:
//!
//! - audio tracks are read top first (A1, A2…); a word is taken from the first track whose
//!   transcribed clip covers the word's midpoint, so a dialogue clip duplicated on two tracks (or a
//!   stereo pair split over two mono tracks) reads once;
//! - a word belongs to a clip when its midpoint, mapped through the clip's speed, falls inside the
//!   clip; its timeline bounds are clamped to the clip, so a word cut by an edit is shown cut;
//! - disabled clips, reversed clips and frame holds contribute no words (they don't play speech);
//! - a clip of a subclip reads the transcript of the media item the subclip comes from: track
//!   items, subclip ranges and transcripts all count in that media's time, so the clip's own
//!   source range picks the words and no offset applies.
//!
//! Text edits turn word ranges into timeline ranges ([`word_range`]) snapped outward to frames, then
//! reuse the ordinary [`crate::extract`] / [`crate::lift`] edits. Pause and filler-word removal
//! ([`find_pauses`], [`find_fillers`]) produce many ranges that [`ripple_delete_ranges`] removes in
//! one pass, right to left. Captions come from [`caption_blocks`].

use std::collections::BTreeMap;
use std::sync::Arc;

use filmcraft_project::{Caption, ClipId, ItemId, Sequence, TrackId, Transcript};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

use crate::EditCtx;

/// A word of the sequence transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct SeqWord {
    pub text: String,
    /// Sequence time.
    pub start: Tick,
    pub end: Tick,
    /// The track item it is heard through, and the media item whose transcript holds the word
    /// (for a clip of a subclip, the subclip's media item).
    pub clip: ClipId,
    pub item: ItemId,
    /// Index of the word in that media item's transcript.
    pub index: usize,
    /// Audio track index (0 = A1).
    pub track: usize,
    pub speaker: Option<String>,
    pub confidence: f32,
    /// A paragraph boundary set by hand (`Word::para`).
    pub para: Option<bool>,
}

impl SeqWord {
    pub fn normalized(&self) -> String {
        filmcraft_project::transcript::normalize_word(&self.text)
    }
    pub fn range(&self) -> TimeRange {
        TimeRange::from_bounds(self.start, self.end.max(self.start))
    }
}

/// Transcripts by media item (as in `Project::transcripts`).
pub type Transcripts = BTreeMap<ItemId, Arc<Transcript>>;

fn ticks(t: f64) -> Tick {
    Tick(t.round() as i64)
}

/// The sequence transcript: words of every transcribed clip on the audio tracks, in sequence
/// time order (see the module docs for the rules). `media_of` names the media item that holds the
/// transcript of a track item's item (`Project::resolve_media`: a subclip's media item); an item it
/// can't resolve keeps its own id.
pub fn sequence_words(seq: &Sequence, transcripts: &Transcripts, media_of: impl Fn(ItemId) -> Option<ItemId>) -> Vec<SeqWord> {
    let mut out: Vec<SeqWord> = Vec::new();
    // timeline ranges already served by a higher track's transcribed clips
    let mut claimed = Coverage::default();
    for (ti, track) in seq.audio_tracks.iter().enumerate() {
        let mut mine = Vec::new();
        for it in &track.items {
            if !it.enabled || it.reverse || it.frame_hold.is_some() || it.speed <= 0.0 {
                continue;
            }
            let media = media_of(it.item).unwrap_or(it.item);
            let Some(tr) = transcripts.get(&media) else { continue };
            mine.push(it.range());
            let speed = it.speed;
            let media_end = it.source_in + ticks(it.duration.0 as f64 * speed);
            let to_tl = |m: Tick| it.start + ticks((m - it.source_in).0 as f64 / speed);
            for wi in tr.words_in(TimeRange::from_bounds(it.source_in, media_end.max(it.source_in))) {
                let w = &tr.words[wi];
                let (a, b) = (to_tl(w.start), to_tl(w.end.max(w.start)));
                let mid = Tick(a.0 + (b.0 - a.0) / 2);
                if mid < it.start || mid >= it.end() || claimed.contains(mid) {
                    continue;
                }
                out.push(SeqWord {
                    text: w.text.clone(),
                    start: a.max(it.start),
                    end: b.min(it.end()).max(a.max(it.start)),
                    clip: it.id,
                    item: media,
                    index: wi,
                    track: ti,
                    speaker: tr.speaker_name(w),
                    confidence: w.confidence,
                    para: w.para,
                });
            }
        }
        claimed.add(mine);
    }
    out.sort_by_key(|w| (w.start, w.track));
    out
}

/// A clip transcript as the Text panel's source view lists it: every word of the media item, in
/// **media time** (`clip` is unset and `track` is 0, since no track item plays it).
pub fn source_words(t: &Transcript, item: ItemId) -> Vec<SeqWord> {
    t.words
        .iter()
        .enumerate()
        .map(|(i, w)| SeqWord {
            text: w.text.clone(),
            start: w.start,
            end: w.end.max(w.start),
            clip: ClipId(0),
            item,
            index: i,
            track: 0,
            speaker: t.speaker_name(w),
            confidence: w.confidence,
            para: w.para,
        })
        .collect()
}

/// Sorted, disjoint, non-empty `[start, end)` ranges: a point lookup is a binary search, so a
/// project with many clips and words is not checked range by range for every word.
#[derive(Debug, Default)]
struct Coverage(Vec<(Tick, Tick)>);

impl Coverage {
    /// Merge `ranges` in (empty and negative ones cover nothing).
    fn add(&mut self, ranges: Vec<TimeRange>) {
        let mut all: Vec<(Tick, Tick)> = std::mem::take(&mut self.0);
        all.extend(ranges.into_iter().filter(|r| r.end() > r.start).map(|r| (r.start, r.end())));
        all.sort_unstable();
        for (a, b) in all {
            match self.0.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => self.0.push((a, b)),
            }
        }
    }

    fn contains(&self, t: Tick) -> bool {
        let i = self.0.partition_point(|r| r.0 <= t);
        i.checked_sub(1).and_then(|i| self.0.get(i)).is_some_and(|r| t < r.1)
    }
}

/// Index of the word being spoken at `t` (the last word starting at or before `t` whose end is
/// after `t`).
pub fn word_at(words: &[SeqWord], t: Tick) -> Option<usize> {
    let i = words.partition_point(|w| w.start <= t).checked_sub(1)?;
    (t < words[i].end).then_some(i)
}

/// Paragraphs (Text panel segments): runs of words split where the speaker changes or at a pause
/// of at least `gap`, unless the word says otherwise (`para`: a split or a join made by hand).
pub fn paragraphs(words: &[SeqWord], gap: Tick) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut a = 0;
    for i in 1..=words.len() {
        let split = i == words.len()
            || match words[i].para {
                Some(by_hand) => by_hand,
                None => words[i].speaker != words[i - 1].speaker || words[i].start - words[i - 1].end >= gap,
            };
        if split {
            if a < i {
                out.push(a..i);
            }
            a = i;
        }
    }
    out
}

/// How [`search_with`] compares words (Text panel ▸ Search settings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// The last query word must be the whole word, not the start of one.
    pub whole_word: bool,
    /// Capitals must match.
    pub match_case: bool,
}

/// `s` without the punctuation and symbols around it, capitals kept.
fn trim_word(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_alphanumeric()).to_string()
}

/// Matches of `query` (one or more words, case and punctuation ignored; the last query word may be
/// a prefix) as word index ranges.
pub fn search(words: &[SeqWord], query: &str) -> Vec<std::ops::Range<usize>> {
    search_with(words, query, SearchOptions::default())
}

/// [`search`] with the Text panel's search settings.
pub fn search_with(words: &[SeqWord], query: &str, options: SearchOptions) -> Vec<std::ops::Range<usize>> {
    let form: fn(&str) -> String = if options.match_case { trim_word } else { filmcraft_project::transcript::normalize_word };
    let q: Vec<String> = query.split_whitespace().map(form).filter(|s| !s.is_empty()).collect();
    if q.is_empty() {
        return Vec::new();
    }
    let norm: Vec<String> = words.iter().map(|w| form(&w.text)).collect();
    let m = q.len();
    // The leading query words must match whole words; the last may be a prefix. Find every
    // occurrence of the leading words in one pass (KMP: a mismatch never restarts the query).
    let (lead, last) = (&q[..m - 1], &q[m - 1]);
    let mut fail = vec![0usize; lead.len()];
    for i in 1..lead.len() {
        let mut k = fail[i - 1];
        while k > 0 && lead[i] != lead[k] {
            k = fail[k - 1];
        }
        fail[i] = k + usize::from(lead[i] == lead[k]);
    }
    let mut starts = Vec::new();
    if lead.is_empty() {
        starts.extend(0..norm.len());
    } else {
        let mut k = 0;
        for (j, w) in norm.iter().enumerate() {
            while k > 0 && *w != lead[k] {
                k = fail[k - 1];
            }
            k += usize::from(*w == lead[k]);
            if k == lead.len() {
                starts.push(j + 1 - k);
                k = fail[k - 1];
            }
        }
    }
    let ends = |w: &String| if options.whole_word { w == last } else { w.starts_with(last.as_str()) };
    starts.into_iter().filter(|&i| norm.get(i + m - 1).is_some_and(ends)).map(|i| i..i + m).collect()
}

/// A word's text with a search match in it replaced: `first` and `last` are the texts of the first
/// and last matched words, `query_last` the last query word as typed. What the match did not
/// cover stays: the punctuation before the first word, the rest of a word matched by its start
/// (`rentals.` for `rental`) and the punctuation after it.
pub fn replaced_text(first: &str, last: &str, query_last: &str, with: &str) -> String {
    let lead: String = first.chars().take_while(|c| !c.is_alphanumeric()).collect();
    let tail_at = last.char_indices().rev().take_while(|(_, c)| !c.is_alphanumeric()).last().map_or(last.len(), |(i, _)| i);
    let core_at = last.char_indices().find(|(_, c)| c.is_alphanumeric()).map_or(tail_at, |(i, _)| i).min(tail_at);
    // the match is counted lowercased (as the search compares), then in the word's own characters:
    // lowercasing can make one character two (`İ`)
    let matched = trim_word(query_last).chars().flat_map(char::to_lowercase).count();
    let mut covered = 0;
    let rest: String = last[core_at..tail_at]
        .chars()
        .skip_while(|c| {
            let skip = covered < matched;
            covered += c.to_lowercase().count();
            skip
        })
        .collect();
    format!("{lead}{with}{rest}{}", &last[tail_at..])
}

/// Timeline range of words `a..=b`, snapped outward to frames.
pub fn word_range(words: &[SeqWord], a: usize, b: usize, rate: FrameRate) -> Option<TimeRange> {
    let (a, b) = (a.min(b), a.max(b));
    let (s, e) = (words.get(a)?.start, words.get(b)?.end);
    let s = rate.snap(s);
    let mut e2 = rate.snap(e);
    if e2 < e || e2 <= s {
        e2 += rate.frame_duration();
    }
    Some(TimeRange::from_bounds(s, e2))
}

/// Media range of words `a..=b` of a clip transcript, snapped outward to the media's frames (for
/// Source-monitor In/Out from a text selection).
pub fn media_word_range(t: &Transcript, a: usize, b: usize, rate: FrameRate) -> Option<TimeRange> {
    let (a, b) = (a.min(b), a.max(b));
    let (s, e) = (t.words.get(a)?.start, t.words.get(b)?.end);
    let s = rate.snap(s);
    let mut e2 = rate.snap(e);
    if e2 < e || e2 <= s {
        e2 += rate.frame_duration();
    }
    Some(TimeRange::from_bounds(s, e2))
}

/// A pause in the transcript: the silence after word `after`, up to the next word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pause {
    pub after: usize,
    pub start: Tick,
    pub end: Tick,
}

/// The silences between words: for each word after the first, the time from the latest end of
/// the words before it to its start, with the index of the word before it. A word heard on a lower
/// track can last through words of a higher one: the time it covers is not a silence.
fn gaps(words: &[SeqWord]) -> impl Iterator<Item = (usize, Tick, Tick)> + '_ {
    let mut covered = words.first().map_or(Tick::ZERO, |w| w.end);
    words.iter().enumerate().skip(1).filter_map(move |(i, w)| {
        let gap = (w.start > covered).then_some((i - 1, covered, w.start));
        covered = covered.max(w.end);
        gap
    })
}

/// The pauses between consecutive words that last at least `min` (Text panel: shown as `[...]`).
pub fn pauses(words: &[SeqWord], min: Tick) -> Vec<Pause> {
    gaps(words).filter(|(_, a, b)| *b - *a >= min).map(|(after, start, end)| Pause { after, start, end }).collect()
}

/// Pauses between consecutive words of at least `min`, as the ranges to remove: each keeps `keep`
/// of silence next to both words and is snapped inward to frames (pauses shorter than one frame
/// after that are skipped).
pub fn find_pauses(words: &[SeqWord], min: Tick, keep: Tick, rate: FrameRate) -> Vec<TimeRange> {
    pause_ranges(words, min, keep, rate).into_iter().map(|(_, r)| r).collect()
}

/// [`find_pauses`] with the index of the word each pause follows.
pub fn pause_ranges(words: &[SeqWord], min: Tick, keep: Tick, rate: FrameRate) -> Vec<(usize, TimeRange)> {
    let mut out = Vec::new();
    for (i, a, b) in gaps(words) {
        if b - a < min {
            continue;
        }
        let s = a + keep;
        let e = b - keep;
        let mut s2 = rate.snap(s);
        if s2 < s {
            s2 += rate.frame_duration();
        }
        let e2 = rate.snap(e);
        if e2 > s2 {
            out.push((i, TimeRange::from_bounds(s2, e2)));
        }
    }
    out
}

/// The default filler words and phrases (configurable in preferences and per command).
pub const DEFAULT_FILLERS: &[&str] = &["um", "uh", "umm", "uhm", "erm", "er", "ah", "hmm", "mm", "mhm"];

/// Filler words: word index ranges matching one of `fillers` (each a word or a phrase such as
/// "you know"; case and punctuation ignored), and every filler mark
/// ([`filmcraft_project::transcript::FILLER_MARK`]).
pub fn find_fillers(words: &[SeqWord], fillers: &[String]) -> Vec<std::ops::Range<usize>> {
    let norm: Vec<String> = words.iter().map(SeqWord::normalized).collect();
    let mut phrases: Vec<Vec<String>> = fillers
        .iter()
        .map(|f| f.split_whitespace().map(filmcraft_project::transcript::normalize_word).filter(|s| !s.is_empty()).collect::<Vec<_>>())
        .filter(|p| !p.is_empty())
        .collect();
    // longest phrases first, so "you know" wins over a lone "you"
    phrases.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut out = Vec::new();
    let mut i = 0;
    while i < norm.len() {
        if words[i].text == filmcraft_project::transcript::FILLER_MARK {
            out.push(i..i + 1);
            i += 1;
            continue;
        }
        // a phrase does not run into a filler mark: the mark is a filler of its own
        let hit = phrases.iter().find(|p| {
            i + p.len() <= norm.len() && p.iter().enumerate().all(|(k, w)| norm[i + k] == *w && words[i + k].text != filmcraft_project::transcript::FILLER_MARK)
        });
        match hit {
            Some(p) => {
                out.push(i..i + p.len());
                i += p.len();
            }
            None => i += 1,
        }
    }
    out
}

/// Timeline ranges removing the filler words `hits`: each word range snapped to the nearest frames
/// (never into the neighbouring words' frames).
pub fn filler_ranges(words: &[SeqWord], hits: &[std::ops::Range<usize>], rate: FrameRate) -> Vec<TimeRange> {
    let mut out = Vec::new();
    for h in hits {
        let (a, b) = (h.start, h.end - 1);
        let mut s = rate.snap_nearest(words[a].start);
        let mut e = rate.snap_nearest(words[b].end);
        if a > 0 && s < words[a - 1].end {
            s = rate.snap(words[a - 1].end) + rate.frame_duration();
        }
        if let Some(n) = words.get(b + 1)
            && e > n.start
        {
            e = rate.snap(n.start);
        }
        if e > s {
            out.push(TimeRange::from_bounds(s, e));
        }
    }
    out
}

/// Sort and merge ranges (overlapping or touching).
pub fn merge_ranges(mut r: Vec<TimeRange>) -> Vec<TimeRange> {
    r.sort_by_key(|x| x.start);
    let mut out: Vec<TimeRange> = Vec::new();
    for x in r {
        match out.last_mut() {
            Some(l) if x.start <= l.end() => *l = TimeRange::from_bounds(l.start, l.end().max(x.end())),
            _ => out.push(x),
        }
    }
    out
}

/// Ripple-delete every range on every unlocked track (and sync-locked caption tracks), right to
/// left so earlier ranges keep their positions. Returns the total time removed.
pub fn ripple_delete_ranges(seq: &mut Sequence, ranges: Vec<TimeRange>, ctx: &mut EditCtx) -> Tick {
    let tracks: Vec<TrackId> = seq.all_tracks().filter(|t| !t.locked).map(|t| t.id).collect();
    let mut total = Tick::ZERO;
    for r in merge_ranges(ranges).into_iter().rev() {
        if r.duration <= Tick::ZERO {
            continue;
        }
        crate::extract(seq, &tracks, r, ctx);
        total += r.duration;
    }
    total
}

/// Lift every range from every unlocked track: the clips are cut out and the gaps stay, so nothing
/// after them moves. Returns the total time lifted.
pub fn lift_ranges(seq: &mut Sequence, ranges: Vec<TimeRange>, ctx: &mut EditCtx) -> Tick {
    let tracks: Vec<TrackId> = seq.all_tracks().filter(|t| !t.locked).map(|t| t.id).collect();
    let mut total = Tick::ZERO;
    for r in merge_ranges(ranges) {
        if r.duration <= Tick::ZERO {
            continue;
        }
        crate::lift(seq, &tracks, r, ctx);
        total += r.duration;
    }
    total
}

/// Rules for Create Captions from a transcript (Premiere's dialog defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionRules {
    /// Maximum characters per line.
    pub max_chars: usize,
    /// Lines per caption (1 = single, 2 = double).
    pub lines: usize,
    /// Minimum caption duration; a short caption is extended into the silence after it, never
    /// over the next one.
    pub min_duration: Tick,
    /// Longest caption.
    pub max_duration: Tick,
    /// Frames left empty between consecutive captions.
    pub gap_frames: i64,
    /// A pause at least this long starts a new caption.
    pub break_pause: Tick,
}

impl Default for CaptionRules {
    fn default() -> Self {
        Self {
            max_chars: 42,
            lines: 2,
            min_duration: Tick(TICKS_PER_SECOND),
            max_duration: Tick(7 * TICKS_PER_SECOND),
            gap_frames: 0,
            break_pause: Tick(TICKS_PER_SECOND),
        }
    }
}

/// A caption block made from words.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionBlock {
    pub start: Tick,
    pub end: Tick,
    /// Lines joined by `\n`.
    pub text: String,
    pub speaker: Option<String>,
    /// The word index range it shows.
    pub words: std::ops::Range<usize>,
}

/// Lay words out as caption blocks: words fill lines of at most `max_chars` (a longer single word
/// gets a line of its own) and blocks of `lines` lines; a new block starts at a speaker change,
/// at a pause of `break_pause`, after `max_duration`, or after sentence-ending punctuation once the
/// block is past half full. Times are snapped to frames, blocks never overlap and keep
/// `gap_frames` between them.
pub fn caption_blocks(words: &[SeqWord], rules: &CaptionRules, rate: FrameRate) -> Vec<CaptionBlock> {
    let max_chars = rules.max_chars.max(1);
    let max_lines = rules.lines.max(1);
    let cap_chars = max_chars * max_lines;
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    let mut a = 0;
    let mut lines: Vec<usize> = vec![0];
    for i in 0..words.len() {
        let w = &words[i];
        let len = w.text.chars().count();
        if i > a {
            let prev = &words[i - 1];
            let cur = *lines.last().unwrap_or(&0);
            let fits_line = cur + 1 + len <= max_chars;
            let fits = fits_line || lines.len() < max_lines;
            let used: usize = lines.iter().sum::<usize>() + lines.len() - 1;
            let sentence_end = prev.text.ends_with(['.', '?', '!']) && used * 2 >= cap_chars;
            let brk =
                !fits || w.speaker != prev.speaker || w.start - prev.end >= rules.break_pause || w.end - words[a].start > rules.max_duration || sentence_end;
            if brk {
                groups.push(a..i);
                a = i;
                lines = vec![len];
                continue;
            }
            if fits_line {
                if let Some(l) = lines.last_mut() {
                    *l += 1 + len;
                }
            } else {
                lines.push(len);
            }
        } else {
            lines = vec![len];
        }
    }
    if a < words.len() {
        groups.push(a..words.len());
    }
    // text, frame-snapped times
    let fd = rate.frame_duration();
    let gap = Tick(fd.0 * rules.gap_frames.max(0));
    let mut out: Vec<CaptionBlock> = Vec::new();
    for g in groups {
        let mut text_lines: Vec<String> = vec![String::new()];
        for w in &words[g.clone()] {
            let Some(l) = text_lines.last_mut() else { break };
            if l.is_empty() {
                l.push_str(&w.text);
            } else if l.chars().count() + 1 + w.text.chars().count() <= max_chars {
                l.push(' ');
                l.push_str(&w.text);
            } else {
                text_lines.push(w.text.clone());
            }
        }
        let start = rate.snap(words[g.start].start);
        let mut end = rate.snap(words[g.end - 1].end);
        if end < words[g.end - 1].end {
            end += fd;
        }
        out.push(CaptionBlock { start, end: end.max(start + fd), text: text_lines.join("\n"), speaker: words[g.start].speaker.clone(), words: g });
    }
    // no overlaps, minimum duration (into the silence after a block, never over the next one)
    for i in 0..out.len() {
        if i > 0 {
            let min_start = out[i - 1].end + gap;
            if out[i].start < min_start {
                out[i].start = min_start;
                out[i].end = out[i].end.max(min_start + fd);
            }
        }
        let next = out.get(i + 1).map(|n| n.start);
        let b = &mut out[i];
        if b.end - b.start < rules.min_duration {
            let want = b.start + rules.min_duration;
            let mut e = rate.snap(want);
            if e < want {
                e += fd;
            }
            b.end = e;
        }
        if let Some(n) = next {
            b.end = b.end.min(n - gap).max(b.start + fd);
        }
    }
    out
}

/// Caption blocks as captions (ids from `ctx`).
pub fn blocks_to_captions(blocks: &[CaptionBlock], ctx: &mut EditCtx) -> Vec<Caption> {
    blocks
        .iter()
        .map(|b| Caption {
            id: ClipId(ctx.alloc()),
            start: b.start,
            duration: b.end - b.start,
            text: b.text.clone(),
            speaker: b.speaker.clone(),
            cue_id: None,
            settings: String::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests;
