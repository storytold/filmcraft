//! Headless UI tests of the Text to Speech panel: typing a script, Add pause, adding the narration
//! to the timeline, clicking the narration clip to load it back, and saving an edit in place.

use crate::support::{Drive, builder, demo_session, driver, launch, start};
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn demo(scratch: &str) -> Self {
        let mut session = demo_session();
        session.execute("file.projectSettings.scratchDisks", json!({"captured": scratch})).expect("scratch disk");
        let (harness, tx) = launch(session, builder());
        start(Driver { harness, tx })
    }

    fn type_text(&mut self, text: &str) {
        self.ok("ui.type", json!({"text": text}));
        self.frames(3);
    }

    fn ui(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))
    }

    fn draft(&mut self) -> Value {
        self.ui()["ui"]["tts"].clone()
    }

    /// Let a background synthesis job finish, for at most two minutes of wall-clock time.
    fn settle(&mut self) {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 120 {
            if self.draft()["pending"].is_null() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            self.frames(1);
        }
        panic!("synthesis never finished");
    }

    fn narration_clips(&mut self) -> Vec<u64> {
        let seq = self.exec("sequence.inspect", json!({}));
        let mut out = Vec::new();
        for t in seq["audio"].as_array().into_iter().flatten() {
            for it in t["items"].as_array().into_iter().flatten() {
                let id = it["clip"].as_u64().unwrap();
                if self.call("engine.execute", json!({"command": "tts.inspect", "params": {"clip": id}}))["ok"] == json!(true) {
                    out.push(id);
                }
            }
        }
        out
    }
}

fn scratch(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("filmcraft-tts-ui-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

#[test]
fn write_add_click_to_edit_and_save_in_place() {
    let dir = scratch("flow");
    let mut d = Driver::demo(&dir);
    d.exec("window.panel.TextToSpeech", json!({}));
    d.frames(3);
    // the panel opens beside Properties, leaving the Program monitor visible
    assert!(!d.ids("program.").is_empty(), "Program monitor still shown");
    let ids = d.ids("tts.");
    for id in ["tts.language", "tts.voice", "tts.hearVoice", "tts.advanced", "tts.pitch", "tts.pace", "tts.text", "tts.addPause", "tts.preview", "tts.save"] {
        assert!(ids.iter().any(|i| i == id), "missing {id} in {ids:?}");
    }
    // type a script and add a pause
    d.click("tts.text");
    d.type_text("Hello from the panel.");
    d.click("tts.addPause");
    d.click("tts.text");
    d.ok("ui.key", json!({"key": "End"}));
    d.type_text("Goodbye.");
    let text = d.draft()["text"].as_str().unwrap().to_string();
    assert!(text.starts_with("Hello from the panel. [pause 1s]") && text.ends_with("Goodbye."), "{text:?}");
    // add it to the timeline
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.click("tts.save");
    d.settle();
    let clips = d.narration_clips();
    let status = d.ui()["ui"]["status"].clone();
    assert_eq!(clips.len(), 1, "one narration clip; status {status}");
    let clip = clips[0];
    let n = d.exec("tts.inspect", json!({"clip": clip}));
    assert_eq!(n["narration"]["text"].as_str().unwrap(), text);
    assert_eq!(d.ui()["selection"], json!([clip]), "the new clip is selected");
    assert_eq!(d.draft()["loadedFrom"][0], json!(clip), "the panel now edits it");
    // deselect and start fresh, then click the clip on the timeline: the panel loads it back
    d.exec("edit.deselectAll", json!({}));
    d.frames(3);
    assert!(d.draft()["loadedFrom"].is_null());
    d.click("tts.text");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.type_text("Something else");
    // the new narration track can sit below the audio pane's visible rows: scroll to the end
    d.harness.state_mut().ui.timeline.a_scroll = f32::MAX;
    d.frames(3);
    let at = d.ok("ui.timeline.locate", json!({"clip": clip}));
    d.ok("ui.click", json!({"x": at["x"], "y": at["y"]}));
    d.frames(4);
    assert_eq!(d.ui()["selection"], json!([clip]));
    assert_eq!(d.draft()["text"].as_str().unwrap(), text, "clicking the clip loads its script");
    // change the script and save: same clip, new audio, one undo step
    let before = d.exec("tts.inspect", json!({"clip": clip}))["item"].clone();
    d.click("tts.text");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.type_text("A new script for the same clip.");
    d.click("tts.save");
    d.settle();
    let after = d.exec("tts.inspect", json!({"clip": clip}));
    assert_eq!(after["narration"]["text"], "A new script for the same clip.");
    assert_ne!(after["item"], before);
    assert_eq!(d.narration_clips(), vec![clip]);
    let hist = d.exec("history.list", json!({}));
    assert_eq!(hist["undo"].as_array().unwrap().last().unwrap(), "Edit Narration");
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.exec("tts.inspect", json!({"clip": clip}))["narration"]["text"].as_str().unwrap(), text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_controls_and_hear_this_voice() {
    let dir = scratch("controls");
    let mut d = Driver::demo(&dir);
    d.exec("window.panel.TextToSpeech", json!({}));
    d.frames(3);
    // Save is disabled with an empty script
    d.click("tts.save");
    assert!(d.narration_clips().is_empty());
    // Hear this voice renders the sample with the selected settings.
    d.harness.state_mut().ui.tts.voice = "basic-male".into();
    d.harness.state_mut().ui.tts.pitch = filmcraft_project::VocalPitch::High;
    d.harness.state_mut().ui.tts.pace = 1.25;
    d.frames(3);
    d.click("tts.hearVoice");
    d.settle();
    let preview = d.harness.state_mut().session.tts_preview.clone().expect("sample preview");
    d.exec("tts.preview", json!({"sample": true, "voice": "basic-male", "pitch": "high", "pace": 1.25}));
    let expected = d.harness.state_mut().session.tts_preview.clone().expect("reference preview");
    assert!(std::sync::Arc::ptr_eq(&preview, &expected), "sample used different settings");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_build_without_the_feature_does_not_offer_the_natural_voice_download() {
    let dir = scratch("unavailable");
    let mut d = Driver::demo(&dir);
    d.harness.state_mut().ui.tts.voice = "kokoro-heart".into();
    d.exec("window.panel.TextToSpeech", json!({}));
    d.frames(3);
    assert!(!filmcraft_engine::narration::natural_voices_available());
    let ids = d.ids("tts.");
    assert!(!ids.iter().any(|id| id == "tts.download" || id == "tts.download.confirm"), "{ids:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
