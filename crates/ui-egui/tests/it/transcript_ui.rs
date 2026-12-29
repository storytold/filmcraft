//! Headless UI test of the Text panel's Transcript tab: the Transcribe button, the word view,
//! clicking words (In/Out from the selection) and extracting the selected text.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transcript-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use craft::ui::runtime::windows::WindowHost;
use egui_kittest::kittest::Queryable as _;
use filmcraft_engine::time::Tick;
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
    let edit_copy_enabled = |d: &mut Driver| {
        d.ok("ui.menu.list", json!({})).as_array().unwrap().iter().find(|item| item["id"] == "edit.copy").expect("Edit > Copy menu item")["enabled"]
            .as_bool()
            .unwrap()
    };
    assert!(!edit_copy_enabled(&mut d), "Copy is disabled without a transcript selection");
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
    assert!(edit_copy_enabled(&mut d), "Copy is enabled for the selected transcript word");
    d.ok("ui.menu.invoke", json!({"id": "edit.copy", "params": {}}));
    assert!(
        d.harness.output().platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "um")),
        "Edit > Copy copies the selected transcript word"
    );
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

fn transcript_with_words(words: &[&str]) -> Driver {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    let probe = demo_session();
    let a = probe.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
    let transcript: Vec<Value> = words
        .iter()
        .enumerate()
        .map(|(i, word)| json!({"text": word, "start": tk(0.5 + i as f64 * 0.1), "end": tk(0.58 + i as f64 * 0.1), "speaker": 0}))
        .collect();
    d.ok("engine.execute", json!({"command": "transcript.set", "params": {"item": a.item.0, "transcript": {"language": "en", "words": transcript}}}));
    d.frames(3);
    d
}

#[test]
fn right_clicking_a_word_outside_the_selection_selects_and_copies_it() {
    let mut d = transcript_with_words(&["Hello", "there", "This", "works"]);
    d.ok("ui.click", json!({"id": "text.transcript.word.2"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.transcript.word.0", "fx": 0.5, "fy": 0.5, "button": "right"}));
    d.frames(3);
    assert_eq!(d.app().ui.transcript_sel, Some((0, 0)), "right-clicking outside the selection selects the clicked word");
    let copy = d.elements("text.transcript.menu.copy");
    assert_eq!(copy.len(), 1, "Copy is exposed in the open context menu: {copy:?}");
    assert_eq!(copy[0]["enabled"], json!(true), "the clicked word is copyable");
    assert_eq!(d.ids("text.transcript.menu.selectAll"), ["text.transcript.menu.selectAll"]);
    let rect: Vec<f64> = copy[0]["rect"].as_array().unwrap().iter().filter_map(Value::as_f64).collect();
    d.ok("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0}));
    let mut copied_from_menu = false;
    for _ in 0..3 {
        copied_from_menu |=
            d.harness.output().platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "Hello"));
        if copied_from_menu {
            break;
        }
        d.frames(1);
    }
    assert!(copied_from_menu, "clicking the Copy menu row copies the word under the pointer");
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    assert!(
        d.harness.output().platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "Hello")),
        "Copy uses the word under the pointer"
    );
}

#[test]
fn right_clicking_inside_the_selection_keeps_it() {
    let mut d = transcript_with_words(&["Hello", "there", "This", "works"]);
    d.ok("ui.click", json!({"id": "text.transcript.word.2"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.transcript.word.2", "fx": 0.5, "fy": 0.5, "button": "right"}));
    d.frames(3);
    assert_eq!(d.app().ui.transcript_sel, Some((2, 2)), "right-clicking inside the selection keeps it");
}

#[test]
fn right_clicking_a_word_replaces_a_stale_transcript_range() {
    let mut d = transcript_with_words(&["Hello", "This"]);
    let owner = {
        let app = d.app();
        (app.session.document_epoch, app.session.state.active_sequence)
    };
    d.app().ui.transcript_sel = Some((0, 3));
    d.app().ui.transcript_sel_of = Some(owner);
    d.ok("ui.click", json!({"id": "text.transcript.word.0", "fx": 0.5, "fy": 0.5, "button": "right"}));
    d.frames(3);
    assert_eq!(d.app().ui.transcript_sel, Some((0, 0)), "a stale range is replaced by the clicked word");
    let copy = d.elements("text.transcript.menu.copy");
    assert_eq!(copy.len(), 1, "Copy is exposed in the open context menu: {copy:?}");
    assert_eq!(copy[0]["enabled"], json!(true), "the clicked word is copyable despite the stale range");
}

#[test]
fn transcript_empty_state_and_word_run_have_accessible_names_and_roles() {
    let mut empty = Driver::demo();
    // held off: a workspace build has speech-to-text, and the notice then reads differently
    empty.ok("ui.set", json!({"workspace": "Captions and Graphics", "speechAvailable": false}));
    empty.frames(2);
    empty.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    empty.frames(3);
    let empty_tree = WindowHost::of(&empty.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("empty transcript has an access tree");
    let empty_names: Vec<_> = empty_tree.keys().iter().filter_map(|key| empty_tree.name_of(*key)).collect();
    assert!(empty_names.contains(&"Transcribe sequence"), "empty transcript notice is named: {empty_names:?}");
    let notice = empty_tree.find_key("text.transcript").into_iter().next().expect("the empty transcript notice has its automation key");
    assert_eq!(empty_tree.role_of(notice), Some(craft::ui::contract::Role::Node(egui::accesskit::Role::Label)));
    assert_eq!(empty_tree.name_of(notice), Some("This build has no speech-to-text; import a transcript with transcript.set."));

    let content = transcript_with_words(&["Hello", "there"]);
    let content_tree = WindowHost::of(&content.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("transcript has an access tree");
    let run = content_tree.find_key("text.transcript.paragraph.0").into_iter().next().expect("WordRun has its automation key");
    assert_eq!(content_tree.role_of(run), Some(craft::ui::contract::Role::Node(egui::accesskit::Role::ListBox)));
    assert_eq!(content_tree.name_of(run), Some("Transcript words"));
}

/// The transcript's keyboard focus targets are its words (`text.transcript.word.N`), which replaced the old
/// `text.transcript.body` surface: each paragraph's WordRun is one Tab stop whose words take the focus. Focusing a
/// word by automation puts egui's focus on it: Space picks that word, Select All from the keyboard takes every
/// word, and Copy copies them.
#[test]
fn transcript_words_take_keyboard_focus_and_select_all_by_keyboard() {
    let mut d = transcript_with_words(&["Hello", "there"]);
    d.ok("ui.focus", json!({"id": "text.transcript.word.1"}));
    d.frames(2);
    let focused = d.elements("text.transcript.word.1");
    assert_eq!(focused.len(), 1, "the word is listed: {focused:?}");
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert_eq!(d.app().ui.transcript_sel, Some((1, 1)), "the focused word takes Space, so the focus is on it");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Text, "the Text panel is the focused panel");
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.frames(2);
    assert_eq!(d.app().ui.transcript_sel, Some((0, 1)), "Select All from the keyboard selects every transcript word");
    d.ok("ui.menu.invoke", json!({"id": "edit.copy", "params": {}}));
    let mut copied = false;
    for _ in 0..3 {
        copied |=
            d.harness.output().platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == "Hello there"));
        if copied {
            break;
        }
        d.frames(1);
    }
    assert!(copied, "Copy then copies every selected word");
}

/// The right-click area over the transcript stays off the empty state: a pointer click on its Transcribe button
/// transcribes, as clicking the button by id does. The test brings its own transcriber, so it runs the same with and
/// without speech-to-text in the build, and never asks for a model.
#[test]
fn empty_state_transcribe_takes_a_pointer_click() {
    let transcribes = |by_pointer: bool| {
        let mut d = Driver::demo();
        let spoken = filmcraft_engine::project::Transcript {
            language: "en".into(),
            words: vec![filmcraft_engine::project::Word::new("word", Tick::ZERO, Tick::from_seconds_f64(0.5))],
            ..Default::default()
        };
        d.app().session.transcriber =
            Some(std::sync::Arc::new(craft_asr::transcribe::FixedTranscriber { transcript: filmcraft_engine::transcript::to_asr(spoken), id: "fixed".into() }));
        d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
        d.frames(2);
        d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
        d.frames(3);
        assert!(d.app().session.project.transcripts.is_empty(), "nothing is transcribed before the click");
        if by_pointer {
            let els = d.ok("ui.elements", json!({"prefix": "text.transcript.generate"}));
            let button = els.as_array().unwrap().iter().find(|e| e["id"] == "text.transcript.generate").expect("the Transcribe button").clone();
            let r: Vec<f32> = button["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
            let at = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            let push = |d: &mut Driver, e: egui::Event| d.parts().0.input_mut().events.push(e);
            push(&mut d, egui::Event::PointerMoved(at));
            d.frames(1);
            push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
            d.frames(1);
            push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        } else {
            d.ok("ui.click", json!({"id": "text.transcript.generate"}));
        }
        // Transcribe runs in the background
        for _ in 0..400 {
            d.frames(1);
            if !d.app().session.project.transcripts.is_empty() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    };
    assert!(transcribes(false), "clicking Transcribe by id transcribes");
    assert!(transcribes(true), "a pointer click on Transcribe transcribes, as the click by id does");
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

/// With words shown, the right-click area under the transcript leaves the toolbar the pointer: a pointer click on
/// Export runs it as clicking it by id does.
#[test]
fn transcript_toolbar_takes_a_pointer_click_over_words() {
    let dialogs_after = |by_pointer: bool| {
        let mut d = transcript_with_words(&["Hello", "there", "This", "works"]);
        let id = "text.transcript.export";
        if by_pointer {
            let el = d.elements(id).into_iter().find(|e| e["id"] == id).expect("the Export tool");
            let r: Vec<f32> = el["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
            let at = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            let push = |d: &mut Driver, e: egui::Event| d.parts().0.input_mut().events.push(e);
            push(&mut d, egui::Event::PointerMoved(at));
            d.frames(1);
            push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
            d.frames(1);
            push(&mut d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        } else {
            d.ok("ui.click", json!({"id": id}));
        }
        d.frames(3);
        d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().filter_map(|dialog| dialog["key"].as_str().map(str::to_owned)).collect::<Vec<_>>()
    };
    assert_eq!(dialogs_after(false), ["transcriptExport"], "Export by id opens its dialog");
    assert_eq!(dialogs_after(true), ["transcriptExport"], "a pointer click on Export opens the dialog as the click by id does");
}
