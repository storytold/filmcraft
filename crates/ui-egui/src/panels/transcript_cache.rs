//! Derived transcript data survives playhead movement and UI redraws, but never project edits.

use std::ops::Range;
use std::sync::{Arc, Weak};

use filmcraft_edit::transcript::{Pause, SearchOptions, SeqWord, find_fillers, paragraphs, pauses, search_with};
use filmcraft_engine::Session;
use filmcraft_project::{ItemId, Project};
use filmcraft_time::Tick;

#[derive(Default)]
pub(crate) struct Content {
    pub words: Vec<SeqWord>,
    pub paragraphs: Vec<Range<usize>>,
    /// Filler words and phrases, as word ranges.
    pub fillers: Vec<Range<usize>>,
    /// Whether word `i` is part of a filler.
    pub filler: Vec<bool>,
    /// The speakers in the order they first speak.
    pub speakers: Vec<String>,
}

/// What a search found: the matches, and whether word `i` is in one.
#[derive(Default)]
pub(crate) struct Hits {
    pub ranges: Vec<Range<usize>>,
    pub flags: Vec<bool>,
}

/// Which transcript is shown: the active sequence's, or one clip's own (the source view).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum View {
    #[default]
    Sequence,
    Source(ItemId),
}

#[derive(Default)]
pub(crate) struct TranscriptCache {
    // A weak key neither retains a closed project nor allows an allocation address to be reused.
    project: Weak<Project>,
    view: (View, Option<ItemId>),
    content: Arc<Content>,
    query: Option<(String, SearchOptions)>,
    hits: Arc<Hits>,
    pause_min: Option<Tick>,
    pauses: Arc<Vec<Pause>>,
}

impl TranscriptCache {
    pub fn view_content(&mut self, session: &Session, view: View) -> Arc<Content> {
        let key = (view, session.state.active_sequence);
        let project = Arc::downgrade(&session.project);
        if !self.project.ptr_eq(&project) || self.view != key {
            let words = match view {
                View::Sequence => filmcraft_engine::transcript::sequence_words(session),
                View::Source(item) => filmcraft_engine::transcript::source_words(session, item),
            };
            let paragraphs = paragraphs(&words, Tick::from_seconds_f64(1.5));
            let fillers: Vec<String> = filmcraft_edit::transcript::DEFAULT_FILLERS.iter().map(|f| f.to_string()).collect();
            let fillers = find_fillers(&words, &fillers);
            let mut filler = vec![false; words.len()];
            for r in &fillers {
                filler[r.clone()].fill(true);
            }
            let mut speakers: Vec<String> = Vec::new();
            for w in &words {
                if let Some(n) = &w.speaker
                    && !speakers.contains(n)
                {
                    speakers.push(n.clone());
                }
            }
            self.content = Arc::new(Content { words, paragraphs, fillers, filler, speakers });
            self.project = project;
            self.view = key;
            self.query = None;
            self.pause_min = None;
        }
        self.content.clone()
    }

    /// The search results in the content last asked for.
    pub fn hits(&mut self, query: &str, options: SearchOptions) -> Arc<Hits> {
        if self.query.as_ref().is_none_or(|(q, o)| q != query || *o != options) {
            let mut flags = vec![false; self.content.words.len()];
            // Search ranges can overlap. Mark their union in linear time rather than checking
            // every match for every word on every redraw.
            let mut marked = 0;
            let ranges = search_with(&self.content.words, query, options);
            for hit in &ranges {
                let start = hit.start.max(marked);
                if let Some(slice) = flags.get_mut(start..hit.end) {
                    slice.fill(true);
                }
                marked = marked.max(hit.end);
            }
            self.hits = Arc::new(Hits { ranges, flags });
            self.query = Some((query.to_owned(), options));
        }
        self.hits.clone()
    }

    /// The pauses of at least `min` in the content last asked for.
    pub fn pauses(&mut self, min: Tick) -> Arc<Vec<Pause>> {
        if self.pause_min != Some(min) {
            self.pauses = Arc::new(pauses(&self.content.words, min));
            self.pause_min = Some(min);
        }
        self.pauses.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cached_sequence_refreshes_after_edit_undo_and_project_replacement() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
        let transcript = |middle: &str| {
            json!({"words": [
            {"text": "hello", "start": clip.source_in.0, "end": clip.source_in.0 + 100},
            {"text": middle, "start": clip.source_in.0 + 100, "end": clip.source_in.0 + 200},
            {"text": "hello", "start": clip.source_in.0 + 200, "end": clip.source_in.0 + 300}]})
        };
        s.execute("transcript.set", json!({"item": clip.item.0, "transcript": transcript("hello")})).unwrap();
        let mut cache = TranscriptCache::default();
        let first = cache.view_content(&s, View::Sequence);
        assert_eq!(cache.hits("hello hello", SearchOptions::default()).flags, &[true, true, true]);
        assert_eq!(cache.hits("missing", SearchOptions::default()).flags, &[false, false, false]);
        s.set_playhead(Tick(150));
        assert!(Arc::ptr_eq(&first, &cache.view_content(&s, View::Sequence)));
        s.execute("transcript.set", json!({"item": clip.item.0, "transcript": transcript("world")})).unwrap();
        assert_eq!(cache.view_content(&s, View::Sequence).words[1].text, "world");
        assert_eq!(cache.hits("hello hello", SearchOptions::default()).flags, &[false, false, false]);
        s.undo();
        assert_eq!(cache.view_content(&s, View::Sequence).words[1].text, "hello");
        s.execute("file.openDemoProject", json!({"force": true})).unwrap();
        assert!(cache.view_content(&s, View::Sequence).words.is_empty());
        assert!(cache.hits("hello", SearchOptions::default()).flags.is_empty());
    }

    #[test]
    fn changing_sequence_invalidates_content_without_a_project_edit() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let mut cache = TranscriptCache::default();
        let first = cache.view_content(&s, View::Sequence);
        s.state.active_sequence = None;
        let empty = cache.view_content(&s, View::Sequence);
        assert!(!Arc::ptr_eq(&first, &empty));
        assert!(empty.words.is_empty());
    }

    #[test]
    fn the_source_view_lists_a_clips_own_words_with_fillers_pauses_and_speakers() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
        let sec = |x: f64| Tick::from_seconds_f64(x).0;
        // the words lie before the part of the media the clip plays: only the source view has them
        s.execute(
            "transcript.set",
            json!({"item": clip.item.0, "transcript": {"speakers": [{"name": "Host"}, {"name": "Guest"}], "words": [
            {"text": "Well,", "start": 0, "end": sec(0.01), "speaker": 0},
            {"text": "um", "start": sec(0.01), "end": sec(0.02), "speaker": 0},
            {"text": "yes.", "start": sec(2.0), "end": sec(2.01), "speaker": 1}]}}),
        )
        .unwrap();
        let mut cache = TranscriptCache::default();
        let source = cache.view_content(&s, View::Source(clip.item));
        assert_eq!(source.words.len(), 3);
        assert_eq!(source.words[2].start, Tick(sec(2.0)), "media time");
        assert_eq!(source.fillers, vec![1..2]);
        assert_eq!(source.filler, [false, true, false]);
        assert_eq!(source.speakers, ["Host", "Guest"]);
        assert_eq!(source.paragraphs, [0..2, 2..3]);
        assert_eq!(cache.pauses(Tick::from_seconds_f64(3.0)).len(), 0);
        assert_eq!(cache.pauses(Tick::from_seconds_f64(1.0)).len(), 1);
        assert!(cache.hits("ye", SearchOptions { whole_word: true, ..Default::default() }).ranges.is_empty());
        let hits = cache.hits("ye", SearchOptions::default());
        assert_eq!(hits.ranges, vec![2..3]);
        assert_eq!(hits.flags, [false, false, true]);
        // back to the sequence: another view, other content. The query, options and pause
        // threshold last asked for in the source are asked for again, so only the view change
        // can refresh them; they give what a cache that never saw the source gives
        let sequence = cache.view_content(&s, View::Sequence);
        assert!(!Arc::ptr_eq(&source, &sequence));
        let mut fresh = TranscriptCache::default();
        fresh.view_content(&s, View::Sequence);
        let (hits, want) = (cache.hits("ye", SearchOptions::default()), fresh.hits("ye", SearchOptions::default()));
        assert_eq!((&hits.ranges, &hits.flags), (&want.ranges, &want.flags));
        assert_eq!(cache.pauses(Tick::from_seconds_f64(1.0)), fresh.pauses(Tick::from_seconds_f64(1.0)));
    }
}
