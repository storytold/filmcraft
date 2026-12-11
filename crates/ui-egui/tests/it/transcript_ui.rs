//! Headless UI test of the Text panel's Transcript tab: the Transcribe button, the word view,
//! clicking words (In/Out from the selection) and extracting the selected text.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transcript-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use craft::host::Files as _;
use egui_kittest::kittest::Queryable as _;
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::{Value, json};

/// The demo sequence with one long clip saying `n` words, two speakers taking turns every 40
/// words, and the Transcript tab open on it.
fn long_talk(n: usize, text: impl Fn(usize) -> String) -> Driver {
    let mut d = Driver::demo();
    let item = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let words: Vec<Value> = (0..n)
        .map(|i| {
            json!({"text": text(i), "start": filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4).0,
            "end": filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4 + 0.3).0, "speaker": (i / 40) % 2})
        })
        .collect();
    d.ok(
        "engine.execute",
        json!({"command": "transcript.set", "params": {"item": item.0,
        "transcript": {"language": "en", "speakers": [{"name": "First"}, {"name": "Second"}], "words": words}}}),
    );
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.harness.state_mut().ui.text_tab = "Transcript".into();
    // Extend only the synthetic fixture clip so every word is in the sequence.
    let session = &mut d.harness.state_mut().session;
    let id = session.state.active_sequence.unwrap();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(id).unwrap();
    seq.audio_tracks[0].items.truncate(1);
    seq.audio_tracks[0].items[0].source_in = filmcraft_time::Tick::ZERO;
    seq.audio_tracks[0].items[0].duration = filmcraft_time::Tick::from_seconds_f64(n as f64 * 0.4);
    assert_eq!(filmcraft_engine::transcript::sequence_words(session).len(), n);
    d
}

/// Reproducible redraw cost for a long sequence transcript, with and without many search hits.
/// Run alone with `--ignored --nocapture`; timings are observations, not CI thresholds.
#[test]
#[ignore = "manual transcript performance measurement"]
fn long_transcript_redraw_benchmark() {
    let mut d = long_talk(10_000, |_| "hello".into());
    for query in ["", "hello"] {
        d.harness.state_mut().ui.transcript_search = query.into();
        d.frames(5);
        let mut times = Vec::new();
        for _ in 0..40 {
            let start = std::time::Instant::now();
            d.frames(1);
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!("transcript words=10000 query={query:?} p50_ms={:.3} p95_ms={:.3}", times[20], times[38]);
    }
}

/// A long transcript lays out the paragraphs in view, not all of them, and the list still
/// reaches any word: following the playhead, stepping through results, and scrolling back.
#[test]
fn long_transcript_draws_what_is_in_view() {
    let mut d = long_talk(2_000, |i| format!("w{i}"));
    d.frames(4);
    let all = 2_000;
    let near_top = d.ids("text.transcript.word.").len();
    assert!(near_top > 0 && near_top < all / 2, "{near_top} of {all} words laid out at the top");
    assert!(d.find_element("text.transcript.word.0").is_some());
    assert!(d.find_element("text.transcript.word.1990").is_none(), "the end is out of view");

    // the playhead near the end: the list follows it there
    let at = |i: usize| filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4 + 0.1).0;
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"time": at(1_990)}}));
    d.frames(4);
    let panel = crate::support::rect_of(&d.find_element("text.transcript.view.sequence").expect("the view buttons"));
    let word = crate::support::rect_of(&d.find_element("text.transcript.word.1990").expect("the word at the playhead is drawn"));
    assert!(word[1] > 0.0 && word[1] < panel[1], "the word at the playhead is in the list, above the bottom bar: {word:?}");
    let near_end = d.ids("text.transcript.word.").len();
    assert!(near_end < all / 2, "{near_end} of {all} words laid out at the end");
    assert!(d.find_element("text.transcript.word.0").is_none(), "the start is out of view");

    // a search result in the middle: stepping to it brings it into view
    d.harness.state_mut().ui.transcript_search = "w1000".into();
    d.frames(2);
    d.click_settle("text.transcript.nextResult", 4);
    assert!(d.find_element("text.transcript.word.1000").is_some(), "the result is drawn");

    // and back to the start
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"time": at(0)}}));
    d.frames(4);
    let first = crate::support::rect_of(&d.find_element("text.transcript.word.0").expect("the first word is drawn again"));
    assert!(first[1] > 0.0 && first[1] < panel[1], "{first:?}");
}
driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let d = Self::open(demo_session(), with_snapshots(builder()).with_step_dt(1.0 / 60.0));
        // egui_kittest defaults ctx.os() to Nix while ShellInfo::default() uses the host OS; keep them aligned so Cmd chords match on macOS too.
        d.harness.ctx.set_os(egui::os::OperatingSystem::from_target_os());
        d
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("transcript-{name}.png"));
    }
    fn scripted_files(&mut self) -> std::sync::Arc<craft::host::ScriptedFiles> {
        let files = std::sync::Arc::new(craft::host::ScriptedFiles::held());
        let ctx = &self.harness.ctx;
        let host = craft::host::Host::try_of_ctx(ctx).expect("host installed");
        host.with_files(files.clone()).install(ctx);
        files
    }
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

/// The Transcript tab on the demo sequence with a transcript on its first A1 clip: the host says
/// "Hello um there friend.", a 1.4 s pause, the guest "Yes really."
fn talk() -> (Driver, u64) {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let words: Vec<Value> = [("Hello", 0.2, 0), ("um", 0.6, 0), ("there", 1.0, 0), ("friend.", 1.4, 0), ("Yes", 3.2, 1), ("really.", 3.6, 1)]
        .iter()
        .map(|(w, at, speaker)| json!({"text": w, "start": tk(*at), "end": tk(at + 0.4), "speaker": speaker}))
        .collect();
    d.ok(
        "engine.execute",
        json!({"command": "transcript.set", "params": {"item": a.item.0,
        "transcript": {"language": "en", "speakers": [{"name": "Host"}, {"name": "Guest"}], "words": words}}}),
    );
    d.frames(3);
    (d, a.item.0)
}

/// A double-click on the element keyed `id` (control-channel event pacing is too slow for a physical double-click).
fn double_click(d: &mut Driver, id: &str) {
    let e = d.find_element(id).unwrap_or_else(|| panic!("no element {id}"));
    let r = crate::support::rect_of(&e);
    let pos = egui::pos2((r[0] + r[2] * 0.5) as f32, (r[1] + r[3] * 0.5) as f32);
    d.frames(60);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            d.frames(1);
        }
    }
    d.frames(3);
}

fn sequence_text(d: &mut Driver) -> Vec<(String, String)> {
    let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    r["paragraphs"].as_array().unwrap().iter().map(|p| (p["speaker"].as_str().unwrap_or("").to_string(), p["text"].as_str().unwrap().to_string())).collect()
}

fn label(d: &mut Driver, id: &str) -> String {
    d.find_element(id).unwrap_or_else(|| panic!("no element {id}"))["label"].as_str().unwrap_or("").to_string()
}

#[test]
fn transcript_text_is_corrected_in_place() {
    let (mut d, _) = talk();
    d.snapshot("talk");
    assert!(d.has("text.transcript.pause.3"), "the pause between the speakers is shown: {:?}", d.ids("text.transcript.pause."));
    // double-click a word: its paragraph becomes a text field
    double_click(&mut d, "text.transcript.word.2");
    assert!(d.has("text.transcript.editor"));
    d.snapshot("correct-text");
    assert!(d.ids("text.transcript.word.").len() < 6, "the paragraph's words made way for the field");
    assert_eq!(d.harness.state().ui.transcript.editing.as_ref().unwrap().text, "Hello um there friend.");
    d.harness.state_mut().ui.transcript.editing.as_mut().unwrap().text = "Hello there, my friend.".into();
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d)[0].1, "Hello there, my friend.");
    assert!(!d.has("text.transcript.editor"));
    let before = d.harness.state().session.active_sequence().unwrap().duration();
    // Escape leaves the text as it was
    // the pen button opens the selected word's paragraph the same way
    d.click_settle("text.transcript.word.4", 3);
    d.click_settle("text.transcript.edit", 3);
    assert!(d.has("text.transcript.editor"));
    d.harness.state_mut().ui.transcript.editing.as_mut().unwrap().text = "No".into();
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d)[1].1, "Yes really.");
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), before, "correcting text never cuts");
}

/// A correction is over the words as they were when it began. When they change under it (an undo,
/// a command from outside the panel), the field closes and what was typed is not applied to the
/// words that took their place.
#[test]
fn a_correction_is_dropped_when_its_words_change_under_it() {
    let (mut d, _) = talk();
    let edit = |d: &mut Driver, p: Value| d.ok("engine.execute", json!({"command": "transcript.editText", "params": p}));
    let typing = |d: &mut Driver, text: &str| {
        double_click(d, "text.transcript.word.4");
        assert!(d.has("text.transcript.editor"));
        d.harness.state_mut().ui.transcript.editing.as_mut().unwrap().text = text.into();
    };

    // a word of the paragraph is changed from outside: the same place, another text
    typing(&mut d, "Absolutely not.");
    edit(&mut d, json!({"from": 4, "text": "Yeah"}));
    d.frames(3);
    assert!(!d.has("text.transcript.editor"), "the field closes");
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d)[1].1, "Yeah really.", "what was typed is not applied");

    // words before the paragraph are removed from outside: the paragraph's words move up
    typing(&mut d, "Absolutely not.");
    edit(&mut d, json!({"from": 0, "to": 1, "text": ""}));
    d.frames(3);
    assert!(!d.has("text.transcript.editor"));
    assert!(d.harness.state().ui.transcript.editing.is_none());
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d), [("Host".to_string(), "there friend.".to_string()), ("Guest".to_string(), "Yeah really.".to_string())]);

    // the transcript goes away altogether while a correction is open
    double_click(&mut d, "text.transcript.word.2");
    assert!(d.has("text.transcript.editor"));
    d.ok("engine.execute", json!({"command": "transcript.delete", "params": {}}));
    d.frames(3);
    assert!(d.harness.state().ui.transcript.editing.is_none());
}

/// Clicking a tool while a paragraph is being corrected applies the correction, as clicking away
/// does, and nothing else: the tool was aimed at words by their place, which the correction moves.
#[test]
fn a_tool_clicked_while_correcting_applies_only_the_correction() {
    let (mut d, _) = talk();
    let before = d.harness.state().session.active_sequence().unwrap().duration();
    d.click_settle("text.transcript.word.4", 3);
    d.click_settle("text.transcript.edit", 3);
    assert!(d.has("text.transcript.editor"));
    d.harness.state_mut().ui.transcript.editing.as_mut().unwrap().text = "Yes it really is.".into();
    d.click_settle("text.transcript.extract", 4);
    assert!(!d.has("text.transcript.editor"));
    assert_eq!(
        sequence_text(&mut d),
        [("Host".to_string(), "Hello um there friend.".to_string()), ("Guest".to_string(), "Yes it really is.".to_string())],
        "the correction is applied and no word is cut"
    );
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), before);
}

#[test]
fn transcript_speakers_are_changed_from_the_paragraph() {
    let (mut d, _) = talk();
    assert_eq!(label(&mut d, "text.transcript.speaker.1"), "Guest");
    // the speaker's menu gives the paragraph to another speaker
    d.click_settle("text.transcript.speaker.1", 3);
    assert!(d.has("text.transcript.speaker.option.Host"), "{:?}", d.ids("text.transcript.speaker."));
    d.snapshot("speaker-menu");
    d.click_settle("text.transcript.speaker.option.Host", 3);
    assert_eq!(sequence_text(&mut d), [("Host".to_string(), "Hello um there friend. Yes really.".to_string())]);
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    d.frames(2);
    // rename
    d.click_settle("text.transcript.speaker.1", 3);
    d.harness.state_mut().ui.transcript.name_draft = "Dana".into();
    d.frames(2);
    d.click_settle("text.transcript.speaker.rename", 3);
    assert_eq!(sequence_text(&mut d)[1].0, "Dana");
    assert_eq!(label(&mut d, "text.transcript.speaker.1"), "Dana");
    // a new name for the first paragraph adds the speaker
    d.click_settle("text.transcript.speaker.0", 3);
    d.harness.state_mut().ui.transcript.name_draft = "Producer".into();
    d.frames(2);
    d.click_settle("text.transcript.speaker.add", 3);
    assert_eq!(sequence_text(&mut d)[0].0, "Producer");
}

#[test]
fn transcript_paragraphs_split_and_join_from_the_toolbar() {
    let (mut d, _) = talk();
    d.click_settle("text.transcript.word.2", 3);
    d.click_settle("text.transcript.split", 3);
    assert_eq!(sequence_text(&mut d).iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Hello um", "there friend.", "Yes really."]);
    // a drag over the words of two paragraphs selects them, and Join makes them one
    d.ok("ui.drag", json!({"from": {"id": "text.transcript.word.1"}, "to": {"id": "text.transcript.word.3"}}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((1, 3)));
    let q = d.harness.state().session.active_sequence().unwrap();
    assert!(q.mark_in.is_some() && q.mark_out.is_some(), "the dragged selection marks In and Out");
    d.click_settle("text.transcript.merge", 3);
    assert_eq!(sequence_text(&mut d).iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Hello um there friend.", "Yes really."]);
}

#[test]
fn transcript_filters_step_through_and_delete_pauses_and_fillers() {
    let (mut d, _) = talk();
    let full = d.harness.state().session.active_sequence().unwrap().duration();
    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.pauses", 3);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results");
    d.snapshot("filter-pauses");
    d.click_settle("text.transcript.delete", 3);
    let after_pause = d.harness.state().session.active_sequence().unwrap().duration();
    assert!(full - after_pause > filmcraft_time::Tick::from_seconds_f64(1.0), "the pause is cut out");
    assert_eq!(label(&mut d, "text.transcript.results"), "No results");

    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.fillers", 3);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results");
    // lift: the filler goes, the timing stays
    d.click_settle("text.transcript.deleteMode", 3);
    d.click_settle("text.transcript.deleteAll", 3);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), after_pause);
    assert_eq!(sequence_text(&mut d)[0].1, "Hello there friend.");

    // one speaker's paragraphs
    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.speakers", 3);
    assert_eq!(d.harness.state().ui.transcript.speaker.as_deref(), Some("Host"));
    assert_eq!(d.ids("text.transcript.word.").len(), 3, "only the host's words are listed");
}

#[test]
fn transcript_search_results_are_replaced() {
    let (mut d, _) = talk();
    d.harness.state_mut().ui.transcript_search = "friend".into();
    d.frames(3);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results");
    d.click_settle("text.transcript.replaceToggle", 3);
    d.harness.state_mut().ui.transcript.replace_with = "old pal".into();
    d.frames(2);
    d.snapshot("replace");
    d.click_settle("text.transcript.replaceAll", 3);
    assert_eq!(sequence_text(&mut d)[0].1, "Hello um there old pal.");
    assert_eq!(label(&mut d, "text.transcript.results"), "No results");
}

#[test]
fn transcript_search_results_are_deleted_all_at_once() {
    let (mut d, _) = talk();
    let full = d.harness.state().session.active_sequence().unwrap().duration();
    d.harness.state_mut().ui.transcript_search = "the".into();
    d.frames(3);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results");
    // lift: the word goes, the timing stays
    d.click_settle("text.transcript.deleteMode", 3);
    d.click_settle("text.transcript.deleteAll", 3);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), full);
    assert_eq!(sequence_text(&mut d).iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Hello um friend.", "Yes really."]);
    assert_eq!(label(&mut d, "text.transcript.results"), "No results");
    // extract: the sequence gets shorter, and one undo brings the word back
    d.click_settle("text.transcript.deleteMode", 3);
    d.harness.state_mut().ui.transcript_search = "friend".into();
    d.frames(3);
    d.click_settle("text.transcript.deleteAll", 3);
    assert!(d.harness.state().session.active_sequence().unwrap().duration() < full);
    assert_eq!(sequence_text(&mut d).iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Hello um", "Yes really."]);
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    d.frames(2);
    assert_eq!(sequence_text(&mut d).iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["Hello um friend.", "Yes really."]);
}

#[test]
fn transcript_text_is_cut_copied_and_pasted_with_the_edit_keys() {
    let (mut d, _) = talk();
    let full = d.harness.state().session.active_sequence().unwrap().duration();
    let text = |d: &mut Driver| sequence_text(d).into_iter().map(|p| format!("{}: {}", p.0, p.1)).collect::<Vec<_>>();
    // select "Yes really." and Cut: the words and their footage leave the sequence
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.focused, PanelKind::Text, "clicking in the transcript gives it the keyboard");
    d.ok("ui.key", json!({"key": "Cmd+X"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello um there friend."]);
    assert!(d.harness.state().session.active_sequence().unwrap().duration() < full);
    assert!(d.harness.state().ui.transcript_sel.is_none());

    // click "Hello" and Paste: the guest now speaks first, and nothing was lost
    d.click_settle("text.transcript.word.0", 3);
    d.ok("ui.key", json!({"key": "Cmd+V"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Guest: Yes really.", "Host: Hello um there friend."]);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), full);

    // Copy leaves the sequence as it is; Paste before a word from its menu adds the words there
    d.click_settle("text.transcript.word.2", 3);
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    d.frames(2);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), full);
    assert!(!d.harness.state().session.state.clipboard.is_empty());
    d.ok("ui.click", json!({"id": "text.transcript.word.0", "button": "right"}));
    d.frames(3);
    d.click_settle("text.transcript.context.paste", 3);
    assert_eq!(text(&mut d), ["Host: Hello", "Guest: Yes really.", "Host: Hello um there friend."]);
    d.snapshot("cut-paste");
}

#[test]
fn delete_keys_act_on_the_selected_transcript_words() {
    let (mut d, _) = talk();
    let length = |d: &mut Driver| d.harness.state().session.active_sequence().unwrap().duration();
    let text = |d: &mut Driver| sequence_text(d).into_iter().map(|p| format!("{}: {}", p.0, p.1)).collect::<Vec<_>>();
    let full = length(&mut d);
    // Option+delete with "um" selected lifts it: the word goes, the sequence keeps its length
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.key", json!({"key": "Alt+Backspace"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello there friend.", "Guest: Yes really."]);
    assert_eq!(length(&mut d), full);
    assert!(d.harness.state().ui.transcript_sel.is_none());

    // the delete key with "there friend." selected also closes the gap
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "shift": true}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello", "Guest: Yes really."]);
    let shorter = length(&mut d);
    assert!(shorter < full);

    // Edit > Clear and Edit > Ripple Delete act on the selected words too, not on Timeline clips
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.menu.invoke", json!({"id": "edit.clear"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello", "Guest: really."]);
    assert_eq!(length(&mut d), shorter);
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.menu.invoke", json!({"id": "edit.rippleDelete"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello"]);
    assert!(length(&mut d) < shorter);
}

/// The left edge and the top of an element.
fn at(d: &mut Driver, id: &str) -> (f64, f64) {
    let r = crate::support::rect_of(&d.find_element(id).unwrap_or_else(|| panic!("no element {id}")));
    (r[0], r[1])
}

#[test]
fn markers_show_in_the_transcript_at_their_words() {
    let (mut d, item) = talk();
    let r = d.ok("engine.execute", json!({"command": "transcript.inspect", "params": {}}));
    let start = |i: usize| r["words"][i]["start"].as_i64().unwrap();
    let end = |i: usize| r["words"][i]["end"].as_i64().unwrap();
    let add = |d: &mut Driver, p: Value| d.ok("engine.execute", json!({"command": "markers.add", "params": p}))["marker"].as_u64().unwrap();
    // the demo sequence has markers of its own
    let had = d.ids("text.transcript.marker.");
    // one inside "there", one in the silence before "Yes", one after the last word
    let on_word = add(&mut d, json!({"time": (start(2) + end(2)) / 2, "name": "Beat", "comment": "use this"}));
    let in_pause = add(&mut d, json!({"time": (end(3) + start(4)) / 2, "color": "rose"}));
    let after = add(&mut d, json!({"time": end(5) + filmcraft_time::TICKS_PER_SECOND, "name": "Out"}));
    d.frames(3);
    let id = |m: u64| format!("text.transcript.marker.{m}");
    assert_eq!(d.ids("text.transcript.marker.").len(), had.len() + 3);
    assert_eq!(label(&mut d, &id(on_word)), "Beat");
    assert_eq!(label(&mut d, &id(in_pause)), "Marker", "a marker with no name");
    // each sits just before its word, on the word's line; the last one after the last word
    let (m, w, prev) = (at(&mut d, &id(on_word)), at(&mut d, "text.transcript.word.2"), at(&mut d, "text.transcript.word.1"));
    assert!(m.0 < w.0 && m.0 > prev.0 && (m.1 - w.1).abs() < 8.0, "{m:?} before {w:?}, after {prev:?}");
    let (m, w) = (at(&mut d, &id(in_pause)), at(&mut d, "text.transcript.word.4"));
    assert!(m.0 < w.0 && (m.1 - w.1).abs() < 8.0, "{m:?} before {w:?}");
    let (m, w) = (at(&mut d, &id(after)), at(&mut d, "text.transcript.word.5"));
    assert!(m.0 > w.0 && (m.1 - w.1).abs() < 8.0, "{m:?} after {w:?}");
    d.snapshot("markers");

    // a click puts the playhead on the marker; a double-click opens Edit Marker
    d.click_settle(&id(in_pause), 3);
    let session = &d.harness.state().session;
    let marker = session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == in_pause).unwrap().start;
    let frame = session.sequence_rate().frame_duration();
    assert!((session.playhead() - marker).0.abs() < frame.0, "the playhead is on the marker's frame");
    double_click(&mut d, &id(on_word));
    let draft = d.harness.state().ui.marker_properties.as_ref().expect("Edit Marker is open");
    assert_eq!(draft.original.name, "Beat");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);

    // markers can be left out of the text
    d.harness.state_mut().ui.transcript.show_markers = false;
    d.frames(2);
    assert!(d.ids("text.transcript.marker.").is_empty());
    d.harness.state_mut().ui.transcript.show_markers = true;

    // the source view shows the clip's own markers, not the sequence's
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    d.ok("ui.set", json!({"workspace": "Transcript"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "source.open", "params": {"item": item}}));
    let media = a.source_in.0 + filmcraft_time::TICKS_PER_SECOND * 37 / 10;
    d.ok("engine.execute", json!({"command": "source.setPlayhead", "params": {"time": media}}));
    let own = add(&mut d, json!({"target": "source", "name": "Clip note"}));
    d.frames(2);
    d.click_settle("text.transcript.view.source", 3);
    let shown = d.ids("text.transcript.marker.");
    assert!(shown.contains(&id(own)) && !shown.contains(&id(on_word)) && !had.iter().any(|m| shown.contains(m)), "{shown:?}");
    let (m, w, prev) = (at(&mut d, &id(own)), at(&mut d, "text.transcript.word.5"), at(&mut d, "text.transcript.word.4"));
    assert!(m.0 < w.0 && m.0 > prev.0, "{m:?} before {w:?}, after {prev:?}");
}

#[test]
fn source_transcript_marks_the_source_and_inserts_the_selection() {
    let (mut d, item) = talk();
    d.ok("ui.set", json!({"workspace": "Transcript"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "source.open", "params": {"item": item}}));
    d.frames(2);
    assert!(d.has("source.picture") && d.has("program.picture"), "the transcript sits beside both monitors");
    d.click_settle("text.transcript.view.source", 3);
    assert!(d.harness.state().ui.transcript.source);
    assert_eq!(d.ids("text.transcript.word.").len(), 6);
    assert!(d.has("text.transcript.insert") && !d.has("text.transcript.extract"), "the source view inserts, it does not cut");
    // select "Yes really.": In and Out go to the Source monitor
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    let session = &d.harness.state().session;
    let view = filmcraft_engine::clip_ops::source_view(session, filmcraft_project::ItemId(item)).unwrap();
    let marked = view.selected_range().duration;
    assert!(view.mark_in.is_some() && view.mark_out.is_some());
    assert!(marked >= filmcraft_time::Tick::from_seconds_f64(0.8) && marked <= filmcraft_time::Tick::from_seconds_f64(0.9), "{marked:?}");
    let before = session.active_sequence().unwrap().duration();
    d.snapshot("source-view");
    d.ok("engine.execute", json!({"command": "playhead.end", "params": {}}));
    d.click_settle("text.transcript.insert", 3);
    let after = d.harness.state().session.active_sequence().unwrap().duration();
    assert_eq!(after - before, marked, "the selected words went into the sequence");
    // back to the sequence transcript: the inserted words are at its end
    d.click_settle("text.transcript.view.sequence", 3);
    let text = sequence_text(&mut d);
    assert_eq!(text.last().unwrap().1, "Yes really.", "{text:?}");
    assert_eq!(text.len(), 3);
}

/// Window ▸ Workspaces ▸ Transcript shows the transcript, whichever tab the Text panel was last
/// left on.
#[test]
fn the_transcript_workspace_opens_on_the_transcript_tab() {
    let (mut d, _) = talk();
    d.click_settle("text.tab.Captions", 3);
    assert_eq!(d.harness.state().ui.text_tab, "Captions");
    d.ok("ui.menu.invoke", json!({"id": "window.workspace.transcript"}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.workspace, "Transcript");
    assert_eq!(d.harness.state().ui.text_tab, "Transcript");
    assert!(d.has("text.transcript.word.0"), "the words are on show");
}

/// Double-clicking a word to correct it selects that word in the field, so typing replaces it;
/// the pen button does the same for the selected words.
#[test]
fn a_correction_starts_with_the_clicked_words_selected() {
    let (mut d, _) = talk();
    double_click(&mut d, "text.transcript.word.2");
    assert!(d.has("text.transcript.editor"));
    d.frames(2);
    d.ok("ui.type", json!({"text": "then"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d)[0].1, "Hello um then friend.");

    // two selected words, then the pen: both are selected in the field
    d.click_settle("text.transcript.word.0", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.1", "shift": true}));
    d.frames(3);
    d.click_settle("text.transcript.edit", 3);
    d.frames(2);
    d.ok("ui.type", json!({"text": "Hi"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(sequence_text(&mut d)[0].1, "Hi then friend.");
}

/// Choosing a filter brings its first result into view, and deleting one brings the next: Delete
/// never acts on a word the editor cannot see.
#[test]
fn the_current_result_is_brought_into_view() {
    let mut d = long_talk(2_000, |i| if i == 1_500 || i == 1_800 { "um".into() } else { format!("w{i}") });
    d.frames(4);
    assert!(d.find_element("text.transcript.word.1500").is_none(), "the filler is far below the top");
    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.fillers", 4);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/2 results");
    assert!(d.find_element("text.transcript.word.1500").is_some(), "the first result is on show");
    d.click_settle("text.transcript.delete", 4);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results");
    // the second filler is word 1799 now
    assert!(d.find_element("text.transcript.word.1799").is_some(), "the next result is on show");
}

/// Escape lets go of the selected words and of the In and Out they marked, so an export or a
/// render afterwards is of the whole sequence again.
#[test]
fn escape_clears_the_selected_words_and_their_marks() {
    let (mut d, _) = talk();
    let marks = |d: &Driver| {
        let q = d.harness.state().session.active_sequence().unwrap();
        (q.mark_in, q.mark_out)
    };
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.3", "shift": true}));
    d.frames(3);
    assert!(marks(&d).0.is_some() && marks(&d).1.is_some());
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.harness.state().ui.transcript_sel.is_none(), "the words are no longer selected");
    assert_eq!(marks(&d), (None, None), "nor marked");

    // Escape in the correction field only closes the field
    d.click_settle("text.transcript.word.4", 3);
    double_click(&mut d, "text.transcript.word.4");
    assert!(d.has("text.transcript.editor"));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!d.has("text.transcript.editor"));
    assert!(marks(&d).0.is_some(), "the marks stay");
}

/// A word that does not fit at the end of a line starts the next one whole: its rectangle is one
/// line high and covers no other word, so a click or a drag over a word finds that word.
#[test]
fn a_word_that_wraps_covers_only_itself() {
    let mut d = long_talk(120, |i| if i % 7 == 6 { format!("together{i}.") } else { format!("w{i}") });
    d.frames(4);
    let rects: Vec<(String, [f64; 4])> = d
        .ids("text.transcript.word.")
        .into_iter()
        .map(|id| {
            let r = crate::support::rect_of(&d.find_element(&id).unwrap());
            (id, r)
        })
        .collect();
    assert!(rects.len() > 20, "{} words drawn", rects.len());
    for (i, (a, ra)) in rects.iter().enumerate() {
        for (b, rb) in &rects[i + 1..] {
            let overlap = ra[0] < rb[0] + rb[2] - 0.5 && rb[0] < ra[0] + ra[2] - 0.5 && ra[1] < rb[1] + rb[3] - 0.5 && rb[1] < ra[1] + ra[3] - 0.5;
            assert!(!overlap, "{a} {ra:?} covers {b} {rb:?}");
        }
    }
}

/// Words cut from one place can be pasted after the last word, from that word's menu: Paste before
/// alone could not put them at the end of a paragraph or of the sequence.
#[test]
fn cut_words_are_pasted_after_a_word() {
    let (mut d, _) = talk();
    let full = d.harness.state().session.active_sequence().unwrap().duration();
    d.click_settle("text.transcript.word.0", 3);
    d.ok("ui.key", json!({"key": "Cmd+X"}));
    d.frames(3);
    // "um there friend." / "Yes really.": paste after "really."
    d.ok("ui.click", json!({"id": "text.transcript.word.4", "button": "right"}));
    d.frames(3);
    d.click_settle("text.transcript.context.pasteAfter", 3);
    let text: Vec<String> = sequence_text(&mut d).into_iter().map(|p| format!("{}: {}", p.0, p.1)).collect();
    assert_eq!(text, ["Host: um there friend.", "Guest: Yes really.", "Host: Hello"]);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().duration(), full, "nothing was lost");
}

/// With no clip in the Source monitor, switching the tab to the source view opens the clip the
/// editor was reading (the selected word's, else the one at the playhead) at that word, instead
/// of an empty tab.
#[test]
fn the_source_view_opens_the_clip_being_read() {
    let (mut d, item) = talk();
    d.ok("ui.set", json!({"workspace": "Transcript"}));
    d.frames(2);
    assert!(d.harness.state().session.state.source_item.is_none());
    d.click_settle("text.transcript.word.4", 3);
    d.click_settle("text.transcript.view.source", 4);
    let session = &d.harness.state().session;
    assert_eq!(session.state.source_item.map(|i| i.0), Some(item), "the clip under the selected word is open");
    let word = session.project.transcripts.get(&filmcraft_project::ItemId(item)).unwrap().words[4].start;
    let frame = filmcraft_time::Tick::from_seconds_f64(0.05);
    assert!((session.state.source_playhead - word).0.abs() <= frame.0, "at the word: {:?} vs {word:?}", session.state.source_playhead);
    assert_eq!(d.ids("text.transcript.word.").len(), 6, "its words are on show");
}

/// The section markers of the sequence, as (id, name, start, end).
fn section_markers(d: &Driver) -> Vec<(u64, String, i64, i64)> {
    let q = d.harness.state().session.active_sequence().unwrap();
    q.markers.iter().filter(|m| m.duration.0 > 0).map(|m| (m.id.0, m.name.clone(), m.start.0, (m.start + m.duration).0)).collect()
}

/// Words selected and M make a section: a marker over those words, named from them. Its name
/// shows where its words begin and a closing mark after them; clicking the name selects its words;
/// the Sections filter steps from one section to the next and selects each.
#[test]
fn selected_words_become_a_section_that_is_selected_from_its_name() {
    let (mut d, _) = talk();
    let before = section_markers(&d).len();
    // "Hello um there" and M
    d.click_settle("text.transcript.word.0", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "shift": true}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(3);
    let made = section_markers(&d);
    assert_eq!(made.len(), before + 1, "one marker with a duration was added");
    let (id, name, ..) = made.iter().find(|m| m.1 == "Hello um there").cloned().unwrap_or_else(|| panic!("named from its words: {made:?}"));
    assert_eq!(label(&mut d, &format!("text.transcript.section.{id}")), name);
    assert!(d.find_element(&format!("text.transcript.marker.{id}")).is_none(), "drawn as a section, not as a marker");
    // the name is before the first word, the closing mark after the last
    let (s, w0, end, w2, w3) = (
        at(&mut d, &format!("text.transcript.section.{id}")),
        at(&mut d, "text.transcript.word.0"),
        at(&mut d, &format!("text.transcript.sectionEnd.{id}")),
        at(&mut d, "text.transcript.word.2"),
        at(&mut d, "text.transcript.word.3"),
    );
    assert!(s.0 < w0.0 && end.0 > w2.0 && end.0 < w3.0, "name {s:?} before {w0:?}; end {end:?} between {w2:?} and {w3:?}");
    d.snapshot("section");

    // one word selected and M: an ordinary marker, not a section
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(3);
    assert_eq!(section_markers(&d).len(), before + 1);

    // a click on the name selects the section's words
    d.click_settle("text.transcript.word.5", 3);
    d.click_settle(&format!("text.transcript.section.{id}"), 3);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((0, 2)));
    let q = d.harness.state().session.active_sequence().unwrap();
    assert!(q.mark_in.is_some() && q.mark_out.is_some(), "In and Out on the section");

    // Option+click on one of its words does too
    d.click_settle("text.transcript.word.5", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.1", "alt": true}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((0, 2)));

    // a second section, from the word's menu: "Yes really."
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "button": "right"}));
    d.frames(3);
    d.click_settle("text.transcript.context.marker", 3);
    assert!(section_markers(&d).iter().any(|m| m.1 == "Yes really"), "{:?}", section_markers(&d));

    // the Sections filter steps through them, each one selected in turn
    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.sections", 3);
    let count = label(&mut d, "text.transcript.results");
    assert!(count.starts_with("Section 1 of "), "{count}");
    assert!(!d.has("text.transcript.delete"), "sections are not deleted from the results bar");
    d.click_settle("text.transcript.nextResult", 3);
    assert!(label(&mut d, "text.transcript.results").starts_with("Section 2 of "));
    let sel = d.harness.state().ui.transcript_sel;
    assert_eq!(sel, Some((4, 5)), "the next section is selected");

    // hiding markers hides the sections' tint and names too
    d.harness.state_mut().ui.transcript.show_markers = false;
    d.frames(2);
    assert!(d.ids("text.transcript.section.").is_empty());
}

/// "Add marker and name it…" marks the words as a section with no name and opens Edit Marker on
/// it; the name typed there is the section's.
#[test]
fn a_section_is_named_in_edit_marker() {
    let (mut d, _) = talk();
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.word.4", "button": "right"}));
    d.frames(3);
    d.click_settle("text.transcript.context.sectionNamed", 3);
    let made = section_markers(&d);
    let (id, name, ..) = made.last().cloned().expect("a section");
    assert_eq!(name, "", "left for the editor to name");
    let draft = d.harness.state().ui.marker_properties.as_ref().expect("Edit Marker is open");
    assert_eq!(draft.original.name, "");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert_eq!(label(&mut d, &format!("text.transcript.section.{id}")), "Section");
}

/// The middle of an element, or a point at a fraction of its width (`fx`) and height.
fn point_in(d: &mut Driver, id: &str, fx: f64) -> egui::Pos2 {
    let r = crate::support::rect_of(&d.find_element(id).unwrap_or_else(|| panic!("no element {id}")));
    egui::pos2((r[0] + r[2] * fx) as f32, (r[1] + r[3] * 0.5) as f32)
}

/// Press at `from`, move to `to` a frame at a time, and leave the button down.
fn drag_to(d: &mut Driver, from: egui::Pos2, to: egui::Pos2) {
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(1);
    for k in 1..=8 {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 8.0)));
        d.frames(1);
    }
}

fn release(d: &mut Driver, at: egui::Pos2) {
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(3);
}

/// Selected words have a grip beside them. Dragging it shows a line at the gap between words the
/// pointer is nearest; dropping moves the words and their footage there, in one undo step, and
/// they stay selected. A drop next to the words themselves changes nothing.
#[test]
fn selected_words_are_dragged_to_another_place() {
    let (mut d, _) = talk();
    let length = |d: &Driver| d.harness.state().session.active_sequence().unwrap().duration();
    let text = |d: &mut Driver| sequence_text(d).into_iter().map(|p| format!("{}: {}", p.0, p.1)).collect::<Vec<_>>();
    let full = length(&d);
    assert!(!d.has("text.transcript.move"), "no grip with nothing selected");
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    assert!(d.has("text.transcript.move"));
    // the grip is beside the words, over none of them
    let grip = crate::support::rect_of(&d.find_element("text.transcript.move").unwrap());
    for id in d.ids("text.transcript.word.") {
        let w = crate::support::rect_of(&d.find_element(&id).unwrap());
        assert!(grip[0] + grip[2] <= w[0] + 0.5 || w[1] + w[3] <= grip[1] || grip[1] + grip[3] <= w[1], "the grip {grip:?} covers {id} {w:?}");
    }

    // dropped just after one of its own words: no line, nothing moves
    let (from, beside) = (point_in(&mut d, "text.transcript.move", 0.5), point_in(&mut d, "text.transcript.word.5", 0.9));
    drag_to(&mut d, from, beside);
    assert!(d.ids("text.transcript.drop.").is_empty(), "{:?}", d.ids("text.transcript.drop."));
    release(&mut d, beside);
    assert_eq!(text(&mut d), ["Host: Hello um there friend.", "Guest: Yes really."]);

    // to the start of "Hello": the line is drawn before it, and the drop moves the words there
    let steps = d.harness.state().session.history.undo.len();
    let (from, target) = (point_in(&mut d, "text.transcript.move", 0.5), point_in(&mut d, "text.transcript.word.0", 0.2));
    drag_to(&mut d, from, target);
    assert_eq!(d.ids("text.transcript.drop."), ["text.transcript.drop.0"]);
    let line = crate::support::rect_of(&d.find_element("text.transcript.drop.0").unwrap());
    assert!(line[0] < at(&mut d, "text.transcript.word.0").0, "the line is before the word");
    release(&mut d, target);
    assert_eq!(text(&mut d), ["Guest: Yes really.", "Host: Hello um there friend."]);
    assert_eq!(length(&d), full, "nothing lost, no gap left");
    assert_eq!(d.harness.state().ui.transcript_sel, Some((0, 1)), "the moved words stay selected");
    assert_eq!(d.harness.state().session.history.undo.len(), steps + 1, "one undo step");
    assert!(d.ids("text.transcript.drop.").is_empty());
    d.snapshot("moved");
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(3);
    assert_eq!(text(&mut d), ["Host: Hello um there friend.", "Guest: Yes really."]);
}

/// Copy and Cut in the transcript put the selected words' text on the system clipboard as well
/// as their clips on the app's own, so the words can be pasted into a script or an email while
/// Paste in the transcript still moves the footage.
#[test]
fn copied_words_are_text_on_the_system_clipboard_too() {
    let (mut d, _) = talk();
    // the text is in the output of the frame that ran the command, or of one soon after
    let copied = |d: &mut Driver| {
        let mut found = None;
        for _ in 0..4 {
            found = found.or_else(|| {
                d.harness.output().platform_output.commands.iter().find_map(|c| match c {
                    egui::OutputCommand::CopyText(t) => Some(t.clone()),
                    _ => None,
                })
            });
            d.frames(1);
        }
        found
    };
    d.click_settle("text.transcript.word.0", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "shift": true}));
    d.frames(3);
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    assert_eq!(copied(&mut d).as_deref(), Some("Hello um there"));
    assert!(!d.harness.state().session.state.clipboard.is_empty(), "and the clips, for Paste");
    d.frames(2);
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "shift": true}));
    d.frames(3);
    // the Text panel's own Cut (its key) does the same
    d.ok("ui.menu.invoke", json!({"id": "textPanel.cut"}));
    assert_eq!(copied(&mut d).as_deref(), Some("Yes really."));
    assert_eq!(sequence_text(&mut d).len(), 1, "the words were cut");
}

/// Typing over the search with text of the same length is a new search too: the results bar goes
/// back to the text found, from whatever filter was listing.
#[test]
fn a_search_replaced_by_one_as_long_lists_its_results() {
    let (mut d, _) = talk();
    d.harness.state_mut().ui.transcript_search = "cat".into();
    d.frames(2);
    d.click_settle("text.transcript.filter", 3);
    d.click_settle("text.transcript.filter.option.fillers", 3);
    assert_eq!(label(&mut d, "text.transcript.results"), "1/1 results", "the filler");
    // "cat" selected and typed over with "dog"
    double_click(&mut d, "text.transcript.search");
    d.harness.input_mut().events.push(egui::Event::Text("dog".into()));
    d.frames(3);
    assert_eq!(d.harness.state().ui.transcript_search, "dog");
    assert_eq!(label(&mut d, "text.transcript.results"), "No results", "the search's results, not the fillers");
}

/// The word menu's Cut and Copy put the words' text on the system clipboard as the edit keys do.
#[test]
fn the_word_menus_cut_and_copy_put_the_text_on_the_system_clipboard() {
    let (mut d, _) = talk();
    // a click on a menu entry; the text is in the output of the frame that ran it, or one soon after
    let choose = |d: &mut Driver, id: &str| {
        let e = d.find_element(id).unwrap_or_else(|| panic!("no element {id}"));
        let r = crate::support::rect_of(&e);
        let pos = egui::pos2((r[0] + r[2] * 0.5) as f32, (r[1] + r[3] * 0.5) as f32);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        d.frames(1);
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut found = None;
        for _ in 0..4 {
            d.frames(1);
            found = found.or_else(|| {
                d.harness.output().platform_output.commands.iter().find_map(|c| match c {
                    egui::OutputCommand::CopyText(t) => Some(t.clone()),
                    _ => None,
                })
            });
        }
        found
    };
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "button": "right"}));
    d.frames(3);
    assert_eq!(choose(&mut d, "text.transcript.context.copy").as_deref(), Some("there"));
    assert!(!d.harness.state().session.state.clipboard.is_empty(), "and the clips, for Paste");
    d.ok("ui.click", json!({"id": "text.transcript.word.5", "button": "right"}));
    d.frames(3);
    assert_eq!(choose(&mut d, "text.transcript.context.cut").as_deref(), Some("really."));
    assert_eq!(sequence_text(&mut d)[1].1, "Yes", "the word was cut");
}

/// Words selected with the keys (which move the selection, not the Source marks) are what Insert
/// puts in the sequence.
#[test]
fn words_selected_with_the_keys_are_what_insert_puts_in() {
    let (mut d, item) = talk();
    d.ok("ui.set", json!({"workspace": "Transcript"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "source.open", "params": {"item": item}}));
    d.frames(2);
    d.click_settle("text.transcript.view.source", 3);
    d.click_settle("text.transcript.word.4", 3);
    d.ok("ui.menu.invoke", json!({"id": "textPanel.selectNextWord"}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((4, 5)));
    let before = d.harness.state().session.active_sequence().unwrap().duration();
    d.ok("engine.execute", json!({"command": "playhead.end", "params": {}}));
    d.click_settle("text.transcript.insert", 3);
    let added = d.harness.state().session.active_sequence().unwrap().duration() - before;
    assert!(added >= filmcraft_time::Tick::from_seconds_f64(0.8) && added <= filmcraft_time::Tick::from_seconds_f64(0.9), "both words went in: {added:?}");
}

/// Edit ▸ Clear and Ripple Delete with a clip's own words selected are refused like the keys are:
/// they do not fall through to the Timeline clips left selected.
#[test]
fn delete_from_the_edit_menu_leaves_the_timeline_alone_in_the_source_view() {
    let (mut d, item) = talk();
    d.ok("ui.set", json!({"workspace": "Transcript"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "source.open", "params": {"item": item}}));
    d.frames(2);
    d.click_settle("text.transcript.view.source", 3);
    let clip = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].id;
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip.0]}}));
    d.click_settle("text.transcript.word.4", 3);
    assert_eq!(d.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Text);
    let before = d.harness.state().session.active_sequence().unwrap().clone();
    for id in ["edit.clear", "edit.rippleDelete"] {
        let r = d.call("ui.menu.invoke", json!({"id": id}));
        assert!(r["error"].as_str().is_some_and(|e| e.contains("not cut")), "{id}: {r}");
        d.frames(3);
        assert_eq!(*d.harness.state().session.active_sequence().unwrap(), before, "{id} changed the sequence");
    }
}

/// With transcript words selected and no Timeline clip, Edit ▸ Cut, Copy, Clear and Ripple Delete
/// are enabled: they act on the words.
#[test]
fn the_edit_menu_is_enabled_for_selected_words() {
    let (mut d, _) = talk();
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": []}}));
    d.click_settle("text.transcript.word.1", 3);
    let items = d.ok("ui.menu.list", json!({}));
    for id in ["edit.cut", "edit.copy", "edit.clear", "edit.rippleDelete"] {
        let it = items.as_array().unwrap().iter().find(|it| it["id"] == id).unwrap_or_else(|| panic!("no {id}"));
        assert_eq!(it["enabled"], true, "{id}");
    }
}

/// An export of the sequence transcript is of the sequence it was asked for: when another becomes
/// active while the save dialog is open, nothing is written.
#[test]
fn a_transcript_export_is_not_written_for_another_sequence() {
    let (mut d, item) = talk();
    let files = d.scripted_files();
    d.click_settle("text.transcript.exportFile", 3);
    d.click_settle("text.transcript.exportFile.json", 3);
    let first = d.harness.state().session.state.active_sequence;
    // a sequence of the transcribed clip: it has a transcript too
    d.ok("engine.execute", json!({"command": "file.newSequenceFromClip", "params": {"items": [item]}}));
    assert_ne!(d.harness.state().session.state.active_sequence, first);
    let path = std::env::temp_dir().join(format!("fc-transcript-ui-{}-other.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    files.answer_next(craft::host::Picked::Saved { path: path.clone(), file_type: None }).expect("the save dialog");
    d.frames(4);
    assert!(!path.exists(), "the other sequence's transcript was written");
    assert!(d.harness.state().ui.status.contains("sequence"), "{}", d.harness.state().ui.status);
}

/// Assistive technology reads each word by its text, as an option of the list that is selected
/// or not.
#[test]
fn words_are_read_with_whether_they_are_selected() {
    let (mut d, _) = talk();
    d.click_settle("text.transcript.word.1", 3);
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "shift": true}));
    d.frames(3);
    use egui_kittest::kittest::{NodeT, Queryable};
    let selected = |d: &Driver, text: &str| {
        let node = d.harness.get_by_label(text);
        assert_eq!(node.accesskit_node().role(), egui::accesskit::Role::ListBoxOption, "{text}");
        node.accesskit_node().is_selected()
    };
    assert_eq!(selected(&d, "um"), Some(true));
    assert_eq!(selected(&d, "there"), Some(true));
    assert_eq!(selected(&d, "Hello"), Some(false));
}

/// An engine command sent over the control channel is the engine's: `edit.clear` clears the
/// Timeline selection even while transcript words are selected in the tab (the Edit menu acts on
/// the words).
#[test]
fn an_engine_call_to_clear_is_not_taken_by_the_transcript() {
    let (mut d, _) = talk();
    let clip = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].id;
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip.0]}}));
    d.click_settle("text.transcript.word.1", 3);
    assert!(d.harness.state().ui.transcript_sel.is_some());
    d.ok("engine.execute", json!({"command": "edit.clear", "params": {}}));
    d.frames(3);
    let seq = d.harness.state().session.active_sequence().unwrap().clone();
    assert!(seq.audio_tracks[0].items.iter().all(|i| i.id != clip), "the selected clip is cleared");
}

/// Nor for another project opened while the save dialog is open, though its ids are the same.
#[test]
fn a_transcript_export_is_not_written_for_another_project() {
    let (mut d, item) = talk();
    let files = d.scripted_files();
    d.click_settle("text.transcript.exportFile", 3);
    d.click_settle("text.transcript.exportFile.json", 3);
    let first = d.harness.state().session.state.active_sequence;
    // the demo project opened again, with a transcript on the same clip: the same ids
    d.ok("engine.execute", json!({"command": "file.openDemoProject", "params": {"force": true}}));
    assert_eq!(d.harness.state().session.state.active_sequence, first);
    let tick = |s| filmcraft_time::Tick::from_seconds_f64(s).0;
    let at = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].source_in.0 + tick(0.2);
    let words = json!([{"text": "Other", "start": at, "end": at + tick(0.4)}]);
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item, "transcript": {"language": "en", "words": words}}}));
    let path = std::env::temp_dir().join(format!("fc-transcript-ui-{}-other-project.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    files.answer_next(craft::host::Picked::Saved { path: path.clone(), file_type: None }).expect("the save dialog");
    d.frames(4);
    let written = path.exists();
    let _ = std::fs::remove_file(&path);
    assert!(!written, "the other project's transcript was written");
    assert!(d.harness.state().ui.status.contains("project"), "{}", d.harness.state().ui.status);
}

/// A file chosen for Import or Merge after another project was opened goes into nothing, though
/// that project has a clip with the same id.
#[test]
fn an_import_or_merge_is_not_applied_to_another_project() {
    let dir = std::env::temp_dir();
    let json = dir.join(format!("fc-transcript-ui-{}-import.json", std::process::id()));
    let txt = dir.join(format!("fc-transcript-ui-{}-merge.txt", std::process::id()));
    std::fs::write(&txt, "Other words entirely here now.").unwrap();
    for (entry, file) in [("text.transcript.menu.import", &json), ("text.transcript.menu.merge", &txt)] {
        let (mut d, item) = talk();
        d.ok("engine.execute", json!({"command": "transcript.exportFile", "params": {"item": item, "path": json, "format": "json"}}));
        d.ok("ui.set", json!({"workspace": "Transcript"}));
        d.frames(2);
        d.ok("engine.execute", json!({"command": "source.open", "params": {"item": item}}));
        d.frames(2);
        d.click_settle("text.transcript.view.source", 3);
        let files = d.scripted_files();
        d.click_settle("text.transcript.menu", 3);
        d.click_settle(entry, 3);
        // the demo project opened again, the same clip with a transcript of its own
        d.ok("engine.execute", json!({"command": "file.openDemoProject", "params": {"force": true}}));
        let tick = |s| filmcraft_time::Tick::from_seconds_f64(s).0;
        let at = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].source_in.0 + tick(0.2);
        let words = json!([{"text": "Other", "start": at, "end": at + tick(0.4)}]);
        d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item, "transcript": {"language": "en", "words": words}}}));
        let revision = d.harness.state().session.revision;
        files.answer_next(craft::host::Picked::Paths(vec![file.clone()])).unwrap_or_else(|e| panic!("{entry}: no file dialog ({e})"));
        d.frames(4);
        let (after, status) = (d.harness.state().session.revision, d.harness.state().ui.status.clone());
        let _ = std::fs::remove_file(&json);
        assert_eq!(after, revision, "{entry} changed the other project ({status})");
        assert!(status.contains("project"), "{entry}: {status}");
    }
    let _ = std::fs::remove_file(&txt);
}

/// Words selected in one project are not selected in the next one opened, even where its sequence
/// and words are the same.
#[test]
fn opening_another_project_drops_the_selected_words() {
    let (mut d, item) = talk();
    d.click_settle("text.transcript.word.1", 3);
    assert!(d.harness.state().ui.transcript_sel.is_some());
    let (id, words) = d.harness.state().session.project.transcripts.iter().find(|(i, _)| i.0 == item).map(|(i, t)| (*i, t.clone())).unwrap();
    d.ok("engine.execute", json!({"command": "file.openDemoProject", "params": {"force": true}}));
    std::sync::Arc::make_mut(&mut d.harness.state_mut().session.project).transcripts.insert(id, words);
    d.frames(3);
    assert_eq!(d.harness.state().ui.transcript_sel, None);
}

/// A Delete pressed in the frame another project is opened in (by a control request, before the tab
/// is drawn again) does not act on words selected in the last project.
#[test]
fn a_key_in_the_frame_another_project_opens_leaves_its_words_alone() {
    let (mut d, item) = talk();
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": []}}));
    d.click_settle("text.transcript.word.1", 3);
    d.click_settle("text.transcript.word.2", 3);
    assert!(d.harness.state().ui.transcript_sel.is_some());
    let words = d.harness.state().session.project.transcripts.iter().find(|(i, _)| i.0 == item).map(|(_, t)| serde_json::to_value(&**t).unwrap()).unwrap();
    // the demo project opened again with the same words, and Backspace, all in one frame
    let tx = d.parts().1.clone();
    let mut replies = Vec::new();
    for (command, params) in [("file.openDemoProject", json!({"force": true})), ("transcript.set", json!({"item": item, "transcript": words}))] {
        let (req, reply) = filmcraft_ui_egui::control::ControlRequest::new("engine.execute", json!({"command": command, "params": params}));
        tx.send(req).unwrap();
        replies.push(reply);
    }
    for pressed in [true, false] {
        d.harness.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    d.frames(3);
    for r in replies {
        assert_eq!(r.try_recv().unwrap()["ok"], json!(true));
    }
    let fresh = demo_session();
    assert_eq!(d.harness.state().session.active_sequence().unwrap(), fresh.active_sequence().unwrap(), "the words selected in the last project were deleted");
}
