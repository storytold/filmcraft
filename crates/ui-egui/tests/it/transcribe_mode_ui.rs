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

fn long_sequence() -> (Driver, u64) {
    let mut d = Driver::open(demo_session(), builder());
    d.exec("file.newSequence", json!({"video": 1, "audio": 1}));
    let item = d.exec("file.newBarsAndTone", json!({"seconds": 25.0 * 60.0}))["item"].as_u64().unwrap();
    d.exec("source.open", json!({"item": item}));
    d.exec("source.insert", json!({}));
    (d, item)
}

fn choose_one_pass(d: &mut Driver, language: &str) {
    d.ok("ui.menu.invoke", json!({"id": "sequence.transcribe"}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "language", "value": language}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    let listed = d.ok("ui.inspect", json!({}));
    assert!(listed["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "transcribeMode"), "the sequence is long: {listed}");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "mode", "value": "whole"}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
}

#[test]
fn long_sequence_mode_preserves_the_default_and_explicit_languages() {
    use craft_asr::transcribe::{Options, ProgressFn, SpeechError, Transcriber, Transcript};
    use std::sync::{Arc, Mutex};

    struct Recorder(Arc<Mutex<Vec<Option<String>>>>);

    impl Transcriber for Recorder {
        fn id(&self) -> String {
            "language-recorder".into()
        }

        fn transcribe(&self, _: &[f32], options: &Options, _: ProgressFn<'_>) -> Result<Transcript, SpeechError> {
            self.0.lock().unwrap().push(options.language.clone());
            Ok(Transcript::default())
        }
    }

    for (form_language, expected) in [("auto", "fr"), ("en", "en")] {
        let (mut d, _) = long_sequence();
        let observed = Arc::new(Mutex::new(Vec::new()));
        d.app().session.transcriber = Some(Arc::new(Recorder(observed.clone())));
        d.app().session.prefs.media_analysis.language_auto_detect = false;
        d.app().session.prefs.media_analysis.default_language = "fr".into();

        choose_one_pass(&mut d, form_language);

        assert_eq!(observed.lock().unwrap().as_slice(), &[Some(expected.into())], "recognizer language for {form_language}");
    }
}

#[test]
fn long_sequence_mode_offers_the_missing_model_download() {
    // This path exists only when the UI is built with the engine's whisper support.
    if !filmcraft_engine::transcript::speech_available() {
        return;
    }
    const CHILD: &str = "FILMCRAFT_TEST_LONG_MODE_MISSING_MODEL";
    if std::env::var_os(CHILD).is_none() {
        // Isolate model discovery without changing the environment of concurrent tests.
        let data = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "transcribe_mode_ui::long_sequence_mode_offers_the_missing_model_download"])
            .env(CHILD, "1")
            .env("FILMCRAFT_DATA_DIR", data.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
        return;
    }

    let (mut d, item) = long_sequence();
    d.app().session.prefs.media_analysis.whisper_model = "whisper-tiny".into();
    assert!(filmcraft_engine::transcript::selected_model(&d.app().session).is_some_and(|(_, ready)| !ready));
    choose_one_pass(&mut d, "en");
    d.frames(3);

    assert!(d.has("speechModel.download"), "the download action is shown after accepting the long-recording mode");
    let download = d.app().ui.speech_download.as_ref().expect("pending transcription");
    assert_eq!(download.then_command, "transcript.generate");
    assert_eq!(download.then_params["items"], json!([item]));
    assert_eq!(download.then_params["mode"], "whole");
    assert_eq!(download.then_params["language"], "en");
}
