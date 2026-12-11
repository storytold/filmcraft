//! The hosted long-recording choice dialog.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver!(Driver);

#[test]
fn long_recording_mode_is_accessible_and_cancel_does_not_transcribe() {
    let mut d = Driver::open(demo_session(), builder());
    let item = d.exec("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0}))["item"].as_u64().unwrap();
    d.app().session.transcriber =
        Some(std::sync::Arc::new(craft_asr::transcribe::FixedTranscriber { transcript: craft_asr::transcribe::Transcript::default(), id: "fixed".into() }));
    let before = d.app().session.project.transcripts.len();
    d.ok("ui.menu.invoke", json!({"id": "transcript.generate", "params": {"items": [item]}}));
    d.frames(3);

    let listed = d.ok("ui.inspect", json!({}));
    let dialog = listed["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "transcribeMode").expect("long recording dialog");
    let dialog_id = dialog["id"].as_str().expect("dialog id").to_owned();
    let elements = d.ok("ui.elements", json!({"prefix": "transcribeMode"}));
    let entries = elements.as_array().unwrap();
    assert!(
        entries.iter().any(
            |entry| entry["id"].as_str().unwrap_or_default().contains("mode") && entry["label"].as_str().unwrap_or_default().contains("Transcription mode")
        ),
        "named mode control is exposed to automation: {entries:?}"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["id"].as_str().unwrap_or_default().contains("partSeconds")
                && entry["label"].as_str().unwrap_or_default().contains("Segment size")),
        "named segment size control is exposed: {entries:?}"
    );
    let nodes = d.ok("ui.accessTree", json!({}))["nodes"].as_array().unwrap().clone();
    for name in ["Transcription mode", "Segment size"] {
        assert!(
            nodes.iter().any(|node| { node["name"].as_str().is_some_and(|shown| shown.contains(name)) && node["role"].as_str().is_some() }),
            "accessibility tree exposes a named control and role for {name}: {nodes:?}"
        );
    }

    d.ok("ui.dialog.set", json!({"dialog": dialog_id, "field": "mode", "value": "whole"}));
    let updated = d.ok("ui.inspect", json!({}));
    let dialog = updated["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "transcribeMode").unwrap();
    assert_eq!(dialog["fields"]["mode"], "whole", "the selected mode is editable through the hosted form");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "transcribeMode"));
    assert_eq!(d.app().session.project.transcripts.len(), before, "Cancel does not start transcription");
}

#[test]
fn short_recording_does_not_open_the_mode_choice() {
    let mut d = Driver::open(demo_session(), builder());
    let item = d.exec("file.newBarsAndTone", json!({"seconds": 4}))["item"].as_u64().unwrap();
    d.app().session.transcriber =
        Some(std::sync::Arc::new(craft_asr::transcribe::FixedTranscriber { transcript: craft_asr::transcribe::Transcript::default(), id: "fixed".into() }));
    d.ok("ui.menu.invoke", json!({"id": "transcript.generate", "params": {"items": [item]}}));
    d.frames(3);
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().clone();
    assert!(!dialogs.iter().any(|dialog| dialog["key"] == "transcribeMode"), "short recordings proceed without a mode choice");
}
