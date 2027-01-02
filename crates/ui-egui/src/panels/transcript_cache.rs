//! Derived transcript data survives playhead movement and UI redraws, but never project edits.

use std::ops::Range;
use std::sync::{Arc, Weak};

use filmcraft_edit::transcript::{SeqWord, WordLookup, paragraphs, search};
use filmcraft_engine::Session;
use filmcraft_project::{ItemId, Project};
use filmcraft_time::Tick;

#[derive(Default)]
pub(crate) struct Content {
    pub paragraphs: Vec<Range<usize>>,
    word_lookup: WordLookup,
}

impl Content {
    pub fn words(&self) -> &[SeqWord] {
        self.word_lookup.words()
    }

    pub fn word_at(&self, t: Tick) -> Option<usize> {
        self.word_lookup.word_at(t)
    }
}

#[derive(Default)]
pub(crate) struct TranscriptCache {
    // A weak key neither retains a closed project nor allows an allocation address to be reused.
    project: Weak<Project>,
    view: Option<ItemId>,
    content: Arc<Content>,
    query: Option<String>,
    highlights: Arc<Vec<bool>>,
}

impl TranscriptCache {
    pub fn content(&mut self, session: &Session) -> Arc<Content> {
        let view = session.state.active_sequence;
        let project = Arc::downgrade(&session.project);
        if !self.project.ptr_eq(&project) || self.view != view {
            let words = filmcraft_engine::transcript::sequence_words(session);
            let paragraphs = paragraphs(&words, Tick::from_seconds_f64(1.5));
            let word_lookup = WordLookup::new(words);
            self.content = Arc::new(Content { paragraphs, word_lookup });
            self.project = project;
            self.view = view;
            self.query = None;
        }
        self.content.clone()
    }

    /// Words in the transcript last derived (by [`Self::content`]); 0 before the first one.
    pub fn word_count(&self) -> usize {
        self.content.words().len()
    }

    pub fn highlights(&mut self, query: &str) -> Arc<Vec<bool>> {
        if self.query.as_deref() != Some(query) {
            let mut flags = vec![false; self.content.words().len()];
            // Search ranges can overlap. Mark their union in linear time rather than checking
            // every match for every word on every redraw.
            let mut marked = 0;
            for hit in search(self.content.words(), query) {
                let start = hit.start.max(marked);
                if let Some(slice) = flags.get_mut(start..hit.end) {
                    slice.fill(true);
                }
                marked = marked.max(hit.end);
            }
            self.highlights = Arc::new(flags);
            self.query = Some(query.to_owned());
        }
        self.highlights.clone()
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
        let transcript = |middle: &str, middle_end: i64| {
            json!({"words": [
            {"text": "hello", "start": clip.source_in.0, "end": clip.source_in.0 + 100},
            {"text": middle, "start": clip.source_in.0 + 100, "end": clip.source_in.0 + middle_end},
            {"text": "hello", "start": clip.source_in.0 + 200, "end": clip.source_in.0 + 300}]})
        };
        s.execute("transcript.set", json!({"item": clip.item.0, "transcript": transcript("hello", 200)})).unwrap();
        let mut cache = TranscriptCache::default();
        let first = cache.content(&s);
        assert_eq!(&*cache.highlights("hello hello"), &[true, true, true]);
        assert_eq!(&*cache.highlights("missing"), &[false, false, false]);
        let before_edit_end = first.words()[1].end;
        let during_word = first.words()[1].start + Tick(50);
        s.set_playhead(during_word);
        assert!(Arc::ptr_eq(&first, &cache.content(&s)));
        assert_eq!(first.word_at(during_word), Some(1));
        assert_eq!(first.word_at(before_edit_end), Some(2));
        s.execute("transcript.set", json!({"item": clip.item.0, "transcript": transcript("world", 140)})).unwrap();
        let edited = cache.content(&s);
        assert!(!Arc::ptr_eq(&first, &edited));
        assert_eq!(edited.words()[1].text, "world");
        assert_eq!(edited.word_at(during_word), None);
        assert_eq!(edited.word_at(before_edit_end), Some(2));
        assert_eq!(&*cache.highlights("hello hello"), &[false, false, false]);
        s.undo();
        let undone = cache.content(&s);
        assert_eq!(undone.words()[1].text, "hello");
        assert_eq!(undone.word_at(during_word), Some(1));
        s.execute("file.openDemoProject", json!({"force": true})).unwrap();
        assert!(cache.content(&s).words().is_empty());
        assert!(cache.highlights("hello").is_empty());
    }

    #[test]
    fn changing_sequence_invalidates_content_without_a_project_edit() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let mut cache = TranscriptCache::default();
        let first = cache.content(&s);
        s.state.active_sequence = None;
        let empty = cache.content(&s);
        assert!(!Arc::ptr_eq(&first, &empty));
        assert!(empty.words().is_empty());
    }
}
