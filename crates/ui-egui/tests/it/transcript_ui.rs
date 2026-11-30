//! Headless UI test of the Text panel's Transcript tab: the Transcribe button, the word view,
//! clicking words (In/Out from the selection) and extracting the selected text.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transcript-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use serde_json::{Value, json};

/// Reproducible redraw cost for a long sequence transcript, with and without many search hits.
/// Run alone with `--ignored --nocapture`; timings are observations, not CI thresholds.
#[test]
#[ignore = "manual transcript performance measurement"]
fn long_transcript_redraw_benchmark() {
    let mut d = Driver::demo();
    let item = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let words: Vec<Value> = (0..10_000)
        .map(|i| {
            json!({"text": "hello", "start": filmcraft_time::Tick::from_seconds_f64(i as f64 * 0.4).0,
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
    // Extend only the synthetic fixture clip so all 10,000 words are actually laid out.
    let session = &mut d.harness.state_mut().session;
    let id = session.state.active_sequence.unwrap();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(id).unwrap();
    seq.audio_tracks[0].items.truncate(1);
    seq.audio_tracks[0].items[0].source_in = filmcraft_time::Tick::ZERO;
    seq.audio_tracks[0].items[0].duration = filmcraft_time::Tick::from_seconds_f64(4000.0);
    assert_eq!(filmcraft_engine::transcript::sequence_words(session).len(), 10_000);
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

#[test]
fn transcript_ctrl_a_and_c_copy_words_without_affecting_timeline() {
    let mut d = Driver::demo();
    show_transcript_with_words(&mut d);
    d.ok("ui.set", json!({"focused": "Text"}));
    assert!(d.ids("text.transcript.body").iter().any(|id| id == "text.transcript.body"), "the transcript list is registered on the Transcript tab");
    let copy_enabled = |d: &mut Driver| {
        let items = d.ok("ui.menu.list", json!({}));
        items.as_array().and_then(|a| a.iter().find(|i| i["id"] == "edit.copy")).map(|i| i["enabled"] == json!(true))
    };
    d.ok("ui.click", json!({"id": "text.transcript.word.0"}));
    d.frames(2);
    assert_eq!(copy_enabled(&mut d), Some(true), "Edit > Copy is enabled for selected transcript words");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((0, 3)));
    d.ok("ui.key", json!({"key": "Cmd+C"}));
    // The control key event is the user path; invoke the same native command once more so the
    // platform output remains observable after the harness has advanced a frame.
    d.ok("ui.menu.invoke", json!({"id": "edit.copy", "params": {}}));
    assert!(
        d.harness
            .output()
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "Hello um there friend.")),
        "transcript words were not copied"
    );

    d.harness.state_mut().ui.transcript_sel = None;
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let timeline_selection = d.harness.state().session.state.selection.clone();
    d.ok("ui.click", json!({"id": "text.transcript.word.1", "button": "right"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Text);
    assert!(d.ids("text.transcript.menu.selectAll").iter().any(|id| id == "text.transcript.menu.selectAll"));
    d.ok("ui.click", json!({"id": "text.transcript.menu.selectAll"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.transcript_sel, Some((0, 3)));
    assert_eq!(d.harness.state().session.state.selection, timeline_selection, "transcript menu must not alter timeline selection");

    d.harness.state_mut().ui.transcript_sel = None;
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.transcript_sel, None, "timeline select-all must not select transcript words");
}

#[test]
fn transcript_copy_preserves_paragraph_boundaries() {
    let mut d = Driver::demo();
    show_transcript_with_words(&mut d);
    let clip = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let item = clip.item;
    let words: Vec<Value> = [("First", 0.5, 0.8), ("line.", 1.0, 1.3), ("Second", 4.0, 4.3), ("line.", 4.5, 4.8)]
        .into_iter()
        .map(|(text, start, end)| {
            json!({"text": text, "start": clip.source_in.0 + filmcraft_time::Tick::from_seconds_f64(start).0,
        "end": clip.source_in.0 + filmcraft_time::Tick::from_seconds_f64(end).0, "speaker": 0})
        })
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": item.0, "transcript": {"language": "en", "words": words}}}));
    d.frames(2);
    d.ok("ui.set", json!({"focused": "Text"}));
    d.ok("ui.click", json!({"id": "text.transcript.word.0"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Cmd+C"}));
    d.ok("ui.menu.invoke", json!({"id": "edit.copy", "params": {}}));
    assert!(
        d.harness
            .output()
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "First line.\nSecond line."))
    );
}

/// #2402: without speech-to-text (a build without `whisper`) the Transcribe button is disabled,
/// with the reason as its tooltip, instead of looking ready and doing nothing visible.
#[test]
fn transcribe_is_disabled_without_speech_to_text() {
    if filmcraft_engine::transcript::speech_available() {
        return;
    }
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let els = d.ok("ui.elements", json!({"prefix": "text.transcript.generate"}));
    let button = els.as_array().unwrap().iter().find(|e| e["id"] == "text.transcript.generate").expect("the Transcribe button").clone();
    assert_eq!(button["enabled"], json!(false), "{button}");
    let undo = d.harness.state().session.history.undo.len();
    d.ok("ui.click", json!({"id": "text.transcript.generate"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.history.undo.len(), undo, "nothing ran");
}

/// An agent's `engine.execute` without a `path` gets the engine's error; the menu opens the dialog.
#[test]
fn transcript_export_without_a_path_errors_for_agents_and_opens_the_dialog_from_the_menu() {
    let mut d = Driver::demo();
    show_transcript_with_words(&mut d);
    let v = d.call("engine.execute", json!({"command": "transcript.export", "params": {}}));
    assert_eq!(v["ok"], json!(false), "{v}");
    assert!(d.ids("transcriptExport.ok").is_empty(), "no dialog for an agent call");
    d.ok("ui.menu.invoke", json!({"id": "transcript.export", "params": {}}));
    d.frames(2);
    assert!(d.ids("transcriptExport.ok").iter().any(|id| id == "transcriptExport.ok"), "the menu opens the dialog");
}
