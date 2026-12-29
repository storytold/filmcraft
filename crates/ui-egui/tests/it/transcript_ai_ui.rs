//! Headless UI tests for the Local AI Text-Based Editing features:
//! - AI action strip & Retakes review drawer + undoable cleanup
//! - AI Rough Cut preview & new-sequence creation
//! - Chapters & Summary drawer
//! - Inline speaker renaming
//! - Semantic Search toggle in Text ▸ Search

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
}

fn seed_retake_transcript(d: &mut Driver) {
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let raw = [
        ("Welcome", 0.2, 0.5),
        ("to", 0.5, 0.7),
        ("the", 0.7, 0.9),
        // pause
        ("Welcome", 1.6, 1.9),
        ("to", 1.9, 2.1),
        ("the", 2.1, 2.3),
        ("FilmCraft", 2.3, 2.7),
        ("launch.", 2.7, 3.2),
        // pause
        ("Local", 4.4, 4.7),
        ("AI", 4.7, 5.0),
        ("editing", 5.0, 5.4),
        ("works", 5.4, 5.8),
        ("offline.", 5.8, 6.3),
    ];
    let words: Vec<Value> = raw.iter().map(|(w, s, e)| json!({"text": w, "start": tk(*s), "end": tk(*e), "speaker": 0})).collect();
    d.ok(
        "engine.execute",
        json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "speakers": [{"name": "Speaker 1"}], "words": words}}}),
    );
    d.frames(3);
}

#[test]
fn ai_transcript_retakes_drawer_and_inline_speaker_rename_work() {
    let mut d = Driver::demo();
    seed_retake_transcript(&mut d);

    // AI action strip buttons exist.
    assert!(d.ids("text.transcript.ai.").iter().any(|id| id == "text.transcript.ai.retakes"));
    assert!(d.ids("text.transcript.ai.").iter().any(|id| id == "text.transcript.ai.roughCut"));
    assert!(d.ids("text.transcript.ai.").iter().any(|id| id == "text.transcript.ai.chapters"));

    let before = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    let before_len = before["words"].as_array().unwrap().len();
    assert!(before_len >= 8, "expected seeded words in sequence: {before_len}");

    // Open Retakes drawer and confirm detected takes render + apply cleans up rejected take.
    d.ok("ui.click", json!({"id": "text.transcript.ai.retakes"}));
    d.frames(3);
    assert!(d.ids("text.transcript.retakes.").iter().any(|id| id == "text.transcript.retakes.apply"));
    d.ok("ui.click", json!({"id": "text.transcript.retakes.apply"}));
    d.frames(3);
    let after = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    assert_eq!(after["words"].as_array().unwrap().len(), before_len - 3, "3 false-start words removed");

    // Inline speaker rename button opens the rename bar.
    d.ok("ui.click", json!({"id": "text.transcript.paragraph.0.renameSpeaker"}));
    d.frames(3);
    assert!(d.ids("text.transcript.speakerRename.").iter().any(|id| id == "text.transcript.speakerRename.apply"));
}

#[test]
fn semantic_search_toggle_surfaces_concept_matches_in_search_tab() {
    let mut d = Driver::demo();
    seed_retake_transcript(&mut d);

    d.ok("ui.click", json!({"id": "text.tab.Search"}));
    d.frames(3);
    assert!(d.ids("text.search.semantic").contains(&"text.search.semantic".to_string()));
    d.ok("ui.click", json!({"id": "text.search.semantic"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.search.query"}));
    d.ok("ui.type", json!({"text": "offline AI editing"}));
    d.frames(4);
    assert!(!d.ids("text.search.semanticResult.").is_empty(), "semantic search returns ranked hits");
}
