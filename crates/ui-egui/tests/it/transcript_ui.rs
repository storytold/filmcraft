//! Headless UI test of the Text panel's Transcript tab: the Transcribe button, the word view,
//! clicking words (In/Out from the selection) and extracting the selected text.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transcript-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("transcript-{name}.png"));
    }
}

fn show_transcript_with_words(d: &mut Driver) {
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let words = ["Hello", "world."]
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"text": w, "start": a.source_in.0 + (i as i64 * filmcraft_time::TICKS_PER_SECOND / 2), "end": a.source_in.0 + (i as i64 * filmcraft_time::TICKS_PER_SECOND / 2) + 1000, "speaker": 0}))
        .collect::<Vec<_>>();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
}

#[test]
fn transcript_tab_selects_and_extracts_words() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    assert_eq!(d.ids("text.transcript.generate"), vec!["text.transcript.generate".to_string()], "empty state offers Transcribe");

    // bring a transcript for the first A1 clip's media (as an agent without a speech model would)
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words: Vec<Value> = ["Hello", "um", "there", "friend."]
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"text": w, "start": tk(0.5 + i as f64 * 0.5), "end": tk(0.9 + i as f64 * 0.5), "speaker": 0}))
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    let export = d
        .ok("ui.elements", json!({"prefix": "text.transcript.export"}))
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == "text.transcript.export"))
        .cloned()
        .expect("Export Transcript toolbar button");
    assert_ne!(export["label"], "transcript.export", "the toolbar uses the command title");
    assert!(export["rect"][2].as_f64().is_some_and(|width| width < 60.0), "the command renders as an icon-sized button: {export}");
    let ids = d.ids("text.transcript.word.");
    assert_eq!(ids.len(), 4, "{ids:?}");
    d.snapshot("words");

    d.ok("ui.click", json!({"id": "text.transcript.word.1"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.extract"}));
    d.frames(3);
    let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    let left: Vec<&str> = r["words"].as_array().unwrap().iter().filter_map(|w| w["text"].as_str()).collect();
    assert_eq!(left, ["Hello", "there", "friend."]);
    assert_eq!(d.ids("text.transcript.word.").len(), 3);
}

/// The Transcript toolbar's Remove Pauses action applies the same edit as the engine command.
#[test]
fn transcript_toolbar_removes_pauses() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let item = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| item.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words = json!([
        {"text": "Hello", "start": tk(0.5), "end": tk(0.9)},
        {"text": "there.", "start": tk(3.0), "end": tk(3.4)}
    ]);
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    let gap = |d: &mut Driver| {
        let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
        let words = r["words"].as_array().unwrap();
        words[1]["start"].as_f64().unwrap() - words[0]["end"].as_f64().unwrap()
    };
    let before = gap(&mut d);
    assert!(before > 2.0, "the fixture starts with a long gap: {before}");
    assert!(d.ids("text.transcript.removePauses").iter().any(|id| id == "text.transcript.removePauses"), "the toolbar offers Remove Pauses");
    let _ = d.harness.get_by_role_and_label(egui::accesskit::Role::Button, "Remove Pauses");
    d.ok("ui.click", json!({"id": "text.transcript.removePauses"}));
    d.frames(3);
    let after = gap(&mut d);
    assert!(after < before / 2.0, "the pause was removed: {before} -> {after}");
}

/// #5614: Remove Pauses and Create captions both remain available in a narrow Text panel.
#[test]
fn transcript_toolbar_keeps_captions_and_remove_pauses_in_a_narrow_panel() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let item = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| item.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words = json!([
        {"text": "Hello", "start": tk(0.5), "end": tk(0.9)},
        {"text": "there.", "start": tk(3.0), "end": tk(3.4)}
    ]);
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    d.harness.set_size(egui::vec2(737.0, 980.0));
    d.frames(3);
    let panel = d.expect_rect("panel.Text");
    assert!((panel[2] - 230.0).abs() < 1.0, "the test uses a 230 pt Text panel: {panel:?}");
    let ids = d.ids("text.transcript.");
    assert!(ids.iter().any(|id| id == "text.transcript.removePauses"), "Remove Pauses must remain reachable at 230 pt: {ids:?}");
    assert!(ids.iter().any(|id| id == "text.transcript.createCaptions"), "Create captions must remain reachable at 230 pt: {ids:?}");
}

/// A transcript selection belongs to its sequence: showing another sequence drops it, so Extract and Lift never take
/// the other sequence's words at the same indices.
#[test]
fn another_sequence_drops_the_transcript_selection() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words: Vec<Value> = ["One", "two", "three", "four", "five", "six", "seven"]
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"text": w, "start": tk(0.5 + i as f64 * 0.5), "end": tk(0.9 + i as f64 * 0.5), "speaker": 0}))
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.word.1"}));
    d.frames(3);
    assert!(d.app().ui.transcript_sel.is_some(), "a word is selected");
    // a second sequence of the same clip: its transcript has as many words
    d.ok("engine.execute", json!({"command": "file.newSequenceFromClip", "params": {"items": [a.item.0]}}));
    d.frames(3);
    assert!(d.app().ui.transcript_sel.is_none(), "the other sequence starts with no selection");
}

/// #2402: when speech-to-text is unavailable, Transcribe is disabled.
#[test]
fn transcribe_is_disabled_without_speech_to_text() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics", "speechAvailable": false}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let els = d.ok("ui.elements", json!({"prefix": "text.transcript.generate"}));
    let button = els.as_array().unwrap().iter().find(|e| e["id"] == "text.transcript.generate").expect("the Transcribe button").clone();
    assert_eq!(button["enabled"], json!(false), "{button}");
}

/// A long transcript runs only the paragraphs in view: out-of-view paragraphs keep their size and add no nodes, and
/// scrolling to the end brings the last paragraph in.
#[test]
fn long_transcript_runs_only_the_paragraphs_in_view() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let paragraphs = 60usize;
    let words: Vec<Value> = (0..paragraphs * 3)
        .map(|i| json!({"text": format!("w{i}"), "start": tk(0.5 + i as f64 * 0.02), "end": tk(0.51 + i as f64 * 0.02), "speaker": (i / 3) % 2}))
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(4);
    let headings = |d: &mut Driver| d.ids("text.transcript.paragraph.").into_iter().filter(|id| id.ends_with(".heading")).collect::<Vec<_>>();
    let shown = headings(&mut d);
    assert!(!shown.is_empty(), "the first paragraphs are in view");
    assert!(shown.len() < paragraphs / 2, "a long transcript runs far fewer paragraphs than it has: {} of {paragraphs}", shown.len());
    let last = format!("text.transcript.paragraph.{}.heading", paragraphs - 1);
    assert!(!shown.contains(&last), "the last paragraph is out of view");

    let first = d.ok("ui.elements", json!({"prefix": "text.transcript.paragraph.0.heading"}));
    let rect = first[0]["rect"].as_array().expect("the first heading has a rect").iter().filter_map(Value::as_f64).collect::<Vec<_>>();
    for _ in 0..40 {
        d.ok("ui.scroll", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0, "dy": -2000.0}));
        d.frames(3);
        if headings(&mut d).contains(&last) {
            break;
        }
    }
    assert!(headings(&mut d).contains(&last), "scrolling to the end brings the last paragraph in");
}

/// An agent's `engine.execute` without a `path` gets the engine's error; the menu opens the dialog.
#[test]
fn transcript_export_without_a_path_errors_for_agents_and_opens_the_dialog_from_the_menu() {
    let mut d = Driver::demo();
    show_transcript_with_words(&mut d);
    let v = d.call("engine.execute", json!({"command": "transcript.export", "params": {}}));
    assert_eq!(v["ok"], json!(false), "{v}");
    assert!(d.ids("transcriptExport.ok").is_empty(), "no dialog for an agent call");
    let opened = d.ok("ui.menu.invoke", json!({"id": "transcript.export", "params": {}}));
    assert_eq!(opened["dialog"], "transcriptExport", "the menu command opens the export dialog: {opened}");
}

/// Next steps the playhead to each search match in turn, scrolls a match out of view into it and
/// shows its place; Previous goes back.
#[test]
fn transcript_search_next_and_previous_step_to_each_match() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    // 60 paragraphs of three words; "needle" is the middle word of paragraphs 30 and 59, far out of view
    let paragraphs = 60usize;
    let words: Vec<Value> = (0..paragraphs * 3)
        .map(|i| {
            let text = if i == 30 * 3 + 1 || i == 59 * 3 + 1 { "needle".to_string() } else { format!("w{i}") };
            json!({"text": text, "start": tk(0.5 + i as f64 * 0.02), "end": tk(0.51 + i as f64 * 0.02), "speaker": (i / 3) % 2})
        })
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": words}}}));
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"time": 0}}));
    d.frames(4);
    assert!(d.ids("text.transcript.search.next").is_empty(), "no stepping without search text");

    d.ok("ui.click", json!({"id": "text.transcript.search"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "needle"}));
    d.frames(3);
    let heading = |p: usize| format!("text.transcript.paragraph.{p}.heading");
    let shown = |d: &mut Driver, p: usize| d.ids(&heading(p)).contains(&heading(p));
    let place = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "text.transcript.search.place"}))[0]["label"].as_str().unwrap_or_default().to_string();
    let playhead = |d: &mut Driver| d.harness.state().session.playhead();
    assert!(!shown(&mut d, 30), "the first match starts out of view");
    d.snapshot("search-typed");

    let before = playhead(&mut d);
    d.ok("ui.click", json!({"id": "text.transcript.search.next"}));
    d.frames(90);
    let first = playhead(&mut d);
    assert!(first > before, "Next moved the playhead forward");
    d.snapshot("search-next-1");
    assert!(shown(&mut d, 30), "the first match's paragraph scrolled into view");
    assert_eq!(place(&mut d), "1 of 2");

    // clicked through the accessibility tree, so each frame from the click's own is looked at: the new place is
    // announced in a polite status, since focus stays on the button, and an announcement lives only a frame or two
    {
        use egui_kittest::kittest::Queryable as _;
        d.harness.get_by_label("Next match").click();
    }
    let announced = (0..30).any(|_| {
        use egui::accesskit::{Live, Role};
        use egui_kittest::kittest::{NodeT as _, Queryable as _};
        d.frames(1);
        d.harness.query_all_by_role(Role::Status).any(|node| {
            let node = node.accesskit_node();
            node.live() == Live::Polite && node.label().is_some_and(|label| label.contains("2 of 2"))
        })
    });
    assert!(announced, "the second Next announced its place");
    d.frames(60);
    assert!(playhead(&mut d) > first, "the second Next moved on to the later match");
    d.snapshot("search-next-2");
    assert!(shown(&mut d, 59), "the second match's paragraph scrolled into view");
    assert_eq!(place(&mut d), "2 of 2");

    d.ok("ui.click", json!({"id": "text.transcript.search.previous"}));
    d.frames(90);
    assert_eq!(playhead(&mut d), first, "Previous went back to the first match");

    // an edit at a match (here a marker) makes new highlights, but the next Next still moves on to the next match
    d.exec("markers.add", json!({"frame": 5}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.search.next"}));
    d.frames(60);
    assert!(playhead(&mut d) > first, "Next after an edit moved on");
    assert_eq!(place(&mut d), "2 of 2");
    d.ok("ui.click", json!({"id": "text.transcript.search.previous"}));
    d.frames(90);
    assert_eq!(playhead(&mut d), first, "Previous went back again");

    // a new search's first Next takes the match already under the playhead; the next one moves on
    d.ok("ui.click", json!({"id": "text.transcript.search"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "End"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.search.next"}));
    d.frames(30);
    assert_eq!((playhead(&mut d), place(&mut d)), (first, "1 of 2".to_string()), "the new search starts at the match under the playhead");
    d.ok("ui.click", json!({"id": "text.transcript.search.next"}));
    d.frames(30);
    assert!(playhead(&mut d) > first, "the next Next moves on");
    d.ok("ui.click", json!({"id": "text.transcript.search.previous"}));
    d.frames(60);

    // a step during playback stops at the match, as stepping to an edit point does
    d.ok("ui.menu.invoke", json!({"id": "playback.toggle", "params": {"monitor": "program"}}));
    d.frames(2);
    assert!(d.harness.state().playback.playing, "playback started");
    d.ok("ui.click", json!({"id": "text.transcript.search.next"}));
    d.frames(30);
    assert!(!d.harness.state().playback.playing, "playback stopped at the match");
    assert!(playhead(&mut d) > first, "the playhead stayed at the later match");

    // a transcript without the word drops the stale place
    let plain: Vec<Value> = (0..3).map(|i| json!({"text": format!("x{i}"), "start": tk(0.5 + i as f64 * 0.02), "end": tk(0.51 + i as f64 * 0.02)})).collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": plain}}}));
    d.frames(4);
    assert_eq!(place(&mut d), "No matches");
}
