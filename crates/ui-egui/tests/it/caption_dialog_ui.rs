//! Headless UI test of the Create captions dialog: Create captions opens it, Create makes the
//! captions, and the next time it opens with the settings used last.

use crate::support::{Drive, Launch, builder, driver};
use filmcraft_engine::Session;
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn new(s: Session) -> Self {
        Self::open(s, builder())
    }

    fn dialog_open(&mut self) -> bool {
        !self.ids("captions.").is_empty()
    }
}

/// The demo project with a transcript on its first A1 clip.
fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let a = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let at = |x: f64| (a.source_in + Tick((x * TICKS_PER_SECOND as f64) as i64)).0;
    let words: Vec<Value> = ["Hello", "there", "this", "is", "a", "caption", "test."]
        .iter()
        .enumerate()
        .map(|(i, w)| json!({"text": w, "start": at(0.2 + i as f64 * 0.4), "end": at(0.5 + i as f64 * 0.4)}))
        .collect();
    s.execute("transcript.set", json!({"item": a.item.0, "transcript": {"language": "en", "words": words}})).unwrap();
    s
}

#[test]
fn create_captions_opens_the_dialog_and_remembers_its_settings() {
    let mut d = Driver::new(session());
    let r = d.ok("ui.menu.invoke", json!({"id": "transcript.createCaptions"}));
    assert_eq!(r["dialog"], "captions");
    d.frames(4);
    assert!(d.dialog_open(), "dialog is on screen");
    assert!(d.app().session.active_sequence().unwrap().caption_tracks.is_empty(), "nothing is made until Create");

    d.ok("ui.click", json!({"id": "captions.layout.single"}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "maxChars", "value": 7}, {"field": "minSeconds", "value": 1.2}]}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "captions.create"}));
    d.frames(4);
    assert!(!d.dialog_open(), "Create closes the dialog");
    let q = d.app().session.active_sequence().unwrap().clone();
    let tr = q.caption_tracks.first().expect("a caption track");
    assert!(tr.captions.len() >= 4, "short single-line captions: {:?}", tr.captions.iter().map(|c| &c.text).collect::<Vec<_>>());
    assert!(tr.captions.iter().all(|c| !c.text.contains('\n')));
    assert_eq!(d.app().ui.text_tab, "Captions");
    let last = d.app().session.prefs.captions.last.clone();
    assert_eq!((last.lines, last.max_chars, last.min_seconds), (1, 7, 1.2));

    // next time it opens with those settings; Cancel makes nothing
    d.ok("ui.menu.invoke", json!({"id": "transcript.createCaptions"}));
    d.frames(4);
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    let top = dialogs.as_array().and_then(|a| a.last()).expect("reopened dialog");
    assert_eq!(top["fields"]["lines"], 1);
    assert_eq!(top["fields"]["maxChars"], 7);
    assert_eq!(top["fields"]["minSeconds"], 1.2);
    d.ok("ui.click", json!({"id": "captions.cancel"}));
    d.frames(4);
    assert!(!d.dialog_open());
    assert_eq!(d.app().session.active_sequence().unwrap().caption_tracks.len(), 1);
}

#[test]
fn saved_presets_are_kept_in_preferences() {
    let mut d = Driver::new(session());
    d.ok("ui.menu.invoke", json!({"id": "transcript.createCaptions"}));
    d.frames(4);
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "maxChars", "value": 7}, {"field": "saving", "value": "Shorts"}]}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "captions.presetSave"}));
    d.frames(4);
    let presets = d.app().session.prefs.captions.user_presets.clone();
    assert_eq!(presets.len(), 1);
    assert_eq!((presets[0].name.as_str(), presets[0].settings.max_chars), ("Shorts", 7));
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    let top = dialogs.as_array().and_then(|a| a.last()).expect("dialog stays open after saving preset");
    assert!(top["fields"]["saving"].is_null());
}

/// Create still makes the captions when the preferences can't be written, and the status bar
/// keeps the save error instead of "Created n captions" covering it.
#[test]
fn a_failed_settings_save_stays_in_the_status_bar() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"").unwrap();
    let mut s = session();
    s.prefs_path = Some(blocker.join("preferences.json"));
    let mut d = Driver::new(s);
    d.ok("ui.menu.invoke", json!({"id": "transcript.createCaptions"}));
    d.frames(4);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "maxChars", "value": 7}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "captions.create"}));
    d.frames(4);
    assert!(!d.dialog_open(), "Create closes the dialog");
    assert_eq!(d.app().session.active_sequence().unwrap().caption_tracks.len(), 1);
    let status = d.app().ui.status.clone();
    assert!(status.starts_with("Couldn't save caption settings"), "{status}");
}

/// #1540: an agent can neither see nor close a dialog, so `engine.execute` without params makes
/// the captions with the command's defaults instead of opening one.
#[test]
fn engine_execute_makes_the_captions_without_the_dialog() {
    let mut d = Driver::new(session());
    let r = d.ok("engine.execute", json!({"command": "transcript.createCaptions"}));
    assert!(r.get("dialog").is_none(), "{r}");
    d.frames(3);
    assert!(!d.dialog_open());
    assert_eq!(d.app().session.active_sequence().unwrap().caption_tracks.len(), 1);
}
