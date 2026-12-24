//! Headless UI tests of voice-over recording: the audio track header's microphone button, its
//! right-click Voice-Over Record Settings dialog, and a recording with the synthetic input landing
//! on the clicked track.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::{Drive, Launch, driver};
use filmcraft_engine::voiceover::{AudioInput, InputFormat, Synthetic, SyntheticInput};
use serde_json::{Value, json};

struct FailedInput;

impl AudioInput for FailedInput {
    fn devices(&self) -> Vec<String> {
        vec!["Failed Input".into()]
    }

    fn channels(&self, _device: &str) -> u16 {
        1
    }

    fn start(&mut self, _device: &str, sample_rate: u32) -> std::result::Result<InputFormat, String> {
        Ok(InputFormat { sample_rate, channels: 1 })
    }

    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        vec![vec![0.5; frames]]
    }

    fn error(&self) -> Option<String> {
        Some("ALSA poll returned POLLERR".into())
    }

    fn discard(&mut self) {}

    fn stop(&mut self) {}
}

/// [`FailedInput`] that counts how often it is stopped.
struct CountedStops(Arc<AtomicUsize>);

impl AudioInput for CountedStops {
    fn devices(&self) -> Vec<String> {
        FailedInput.devices()
    }

    fn channels(&self, device: &str) -> u16 {
        FailedInput.channels(device)
    }

    fn start(&mut self, device: &str, sample_rate: u32) -> std::result::Result<InputFormat, String> {
        FailedInput.start(device, sample_rate)
    }

    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        FailedInput.read(frames)
    }

    fn error(&self) -> Option<String> {
        FailedInput.error()
    }

    fn discard(&mut self) {}

    fn stop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// A working input of so many channels that its buffer holds 21 seconds; it counts how often it is stopped.
struct WideInput(Arc<AtomicUsize>);

impl AudioInput for WideInput {
    fn devices(&self) -> Vec<String> {
        vec!["Wide Input".into()]
    }

    fn channels(&self, _device: &str) -> u16 {
        256
    }

    fn start(&mut self, _device: &str, _sample_rate: u32) -> std::result::Result<InputFormat, String> {
        Ok(InputFormat { sample_rate: 48_000, channels: 256 })
    }

    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        vec![vec![0.5; frames]]
    }

    fn discard(&mut self) {}

    fn stop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

driver!(Driver);

impl Driver {
    fn click(&mut self, id: &str) {
        self.click_settle(id, 2);
    }

    fn settings(&mut self) -> Value {
        self.exec("audio.voiceover.settings", json!({}))["settings"].clone()
    }
}

#[test]
fn a_failed_take_can_be_discarded_from_the_settings_dialog() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    d.exec("audio.voiceover.start", json!({"track":"A1","time":0,"preroll":0}));
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let failure = d.call("engine.execute", json!({"command":"audio.voiceover.stop","params":{"seconds":1,"dir":blocker}}));
    assert_eq!(failure["ok"], false);
    assert!(d.harness.state().session.voiceover.recording());
    d.ok("ui.menu.invoke", json!({"id":"voiceover.settingsDialog"}));
    d.frames(4); // Allow the newly anchored window to settle before using its button rectangle.
    d.click("voiceover.discard");
    assert!(!d.harness.state().session.voiceover.recording(), "{}", d.harness.state().ui.status);
    assert!(!d.harness.state().playback.playing);
    assert!(d.ids("voiceover.ok").is_empty(), "discard closes the settings dialog");
    d.exec("file.newProject", json!({}));
}

#[test]
fn an_audio_input_error_stops_playback_and_reports_the_device_failure() {
    let mut d = Driver::demo();
    d.harness.state_mut().session.voiceover.input = Some(Box::new(FailedInput));

    d.click("timeline.track.A1.voiceover");

    let app = d.harness.state();
    assert!(!app.playback.playing, "failed voice-over input must stop playback");
    assert!(!app.session.voiceover.recording(), "failed voice-over input must clear the recording");
    assert!(app.ui.status.contains("ALSA poll returned POLLERR"), "{}", app.ui.status);
    assert!(app.ui.status.contains("Settings > Audio Hardware"), "{}", app.ui.status);
}

#[test]
fn a_failed_input_whose_take_cannot_be_saved_is_stopped_once() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": blocker.to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0.0}));
    let stops = Arc::new(AtomicUsize::new(0));
    d.harness.state_mut().session.voiceover.input = Some(Box::new(CountedStops(stops.clone())));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("audio.voiceover.start", json!({"track":"A1","time":0,"preroll":0}));
    d.frames(2);
    let stopped = stops.load(Ordering::Relaxed);
    let app = d.harness.state();
    assert!(stopped > 0 && app.session.voiceover.recording(), "the take is stopped and kept: {}", app.ui.status);
    d.frames(5);
    assert_eq!(stops.load(Ordering::Relaxed), stopped, "each stop writes the take again");
}

#[test]
fn settings_dialog_from_the_track_header_persists_on_ok() {
    let mut d = Driver::demo();
    assert!(d.ids("timeline.track.A1.voiceover").contains(&"timeline.track.A1.voiceover".to_string()));
    // right-click the microphone: the context menu has the settings entry
    d.ok("ui.click", json!({"id": "timeline.track.A1.voiceover", "button": "right"}));
    d.frames(2);
    d.click("timeline.track.A1.voiceover.settings");
    let ids = d.ids("voiceover.");
    for id in [
        "voiceover.name",
        "voiceover.source",
        "voiceover.input",
        "voiceover.countdown",
        "voiceover.preroll",
        "voiceover.postroll",
        "voiceover.ok",
        "voiceover.cancel",
    ] {
        assert!(ids.iter().any(|x| x == id), "{id} missing in {ids:?}");
    }
    // the Source options keep their numbered keys: 0 is Default Input
    d.click("voiceover.source");
    assert!(d.ids("voiceover.source.").iter().any(|id| id == "voiceover.source.0"), "{:?}", d.ids("voiceover.source."));
    d.click("voiceover.source.0");
    // edit: countdown off, name appended, input channel 2 from the dropdown
    d.click("voiceover.countdown");
    d.click("voiceover.name");
    d.ok("ui.type", json!({"text": " Take"}));
    d.frames(2);
    d.click("voiceover.input");
    d.click("voiceover.input.1");
    d.click("voiceover.ok");
    assert!(d.ids("voiceover.ok").is_empty(), "the dialog closed");
    let s = d.settings();
    assert_eq!(s["countdownSoundCues"], false);
    assert_eq!(s["name"], "Voice-over Take");
    assert_eq!(s["inputChannel"], 1);
    assert_eq!(s["source"], "", "Default Input");
    // Cancel discards edits (opened through the UI command this time)
    d.ok("ui.menu.invoke", json!({"id": "voiceover.settingsDialog"}));
    d.frames(2);
    d.click("voiceover.countdown");
    d.click("voiceover.cancel");
    assert!(d.ids("voiceover.ok").is_empty());
    assert_eq!(d.settings()["countdownSoundCues"], false);
}

/// #2204: a take without a voice in it is not announced as recorded.
#[test]
fn a_take_without_signal_says_what_is_wrong_with_the_input() {
    let mut d = Driver::demo();
    let dir = tempfile::tempdir().unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.path().to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0}));
    for (signal, says) in [(vec![vec![0.0]], "not muted"), (vec![vec![0.0], vec![0.3]], "Input 2 had sound")] {
        d.harness.state_mut().session.voiceover.input = Some(Box::new(SyntheticInput::new(Synthetic::Buffer(signal))));
        d.exec("playhead.set", json!({"seconds": 0}));
        d.click("timeline.track.A1.voiceover");
        d.exec("playhead.set", json!({"seconds": 1}));
        filmcraft_ui_egui::panels::voiceover::on_stop(d.harness.state_mut());
        let status = &d.harness.state().ui.status;
        assert!(status.contains(says) && status.contains(".wav"), "what is wrong, and where the take is: {status}");
        d.ok("ui.playback", json!({"action": "stop"}));
    }
}

/// Ending a take with the record button answers how it ended, also while playback runs.
#[test]
fn the_record_toggle_answers_how_the_take_ended() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    d.exec("file.projectSettings.scratchDisks", json!({"captured": takes.to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0}));
    for writable in [true, false] {
        if !writable {
            std::fs::remove_dir_all(&takes).unwrap();
            std::fs::write(&takes, b"not a directory").unwrap();
        }
        d.harness.state_mut().session.voiceover.input = Some(Box::new(SyntheticInput::new(Synthetic::Buffer(vec![vec![0.0]]))));
        d.exec("playhead.set", json!({"seconds": 0}));
        d.click("timeline.track.A1.voiceover");
        d.exec("playhead.set", json!({"seconds": 1}));
        let app = d.harness.state_mut();
        assert!(app.playback.playing && app.session.voiceover.capturing());
        let ended = filmcraft_ui_egui::panels::voiceover::toggle(app, None);
        assert!(!app.playback.playing && !app.session.voiceover.capturing());
        assert_eq!(app.session.voiceover.recording(), !writable);
        match ended {
            Ok(r) => assert!(writable && r["placed"] == true && r["inputProblem"]["kind"] == "silent", "{r}"),
            Err(e) => assert!(!writable && e.contains("takes"), "{e}"),
        }
    }
}

/// A stop the engine refuses is one try, turns the microphone off and keeps the take for another.
#[test]
fn a_refused_stop_turns_the_microphone_off_and_keeps_the_take() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    let dir = tempfile::tempdir().unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.path().to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0}));
    let stops = Arc::new(AtomicUsize::new(0));
    d.harness.state_mut().session.voiceover.input = Some(Box::new(WideInput(stops.clone())));
    d.exec("playhead.set", json!({"seconds": 0}));
    d.click("timeline.track.A1.voiceover");
    d.exec("playhead.set", json!({"seconds": 60}));
    let app = d.harness.state_mut();
    assert!(app.playback.playing && app.session.voiceover.capturing());
    stops.store(0, Ordering::Relaxed);
    let refused = filmcraft_ui_egui::panels::voiceover::toggle(app, None).unwrap_err();
    assert!(refused.contains("buffer limit"), "{refused}");
    assert_eq!(stops.load(Ordering::Relaxed), 1, "one press is one try, and the microphone is off");
    assert!(!app.playback.playing && app.session.voiceover.recording(), "the take is kept");
    app.play(1.0);
    app.stop();
    assert!(app.session.voiceover.recording(), "playback leaves it alone");
    d.exec("playhead.set", json!({"seconds": 1}));
    let end = d.harness.state().session.playhead().to_units_floor(48_000);
    let saved = filmcraft_ui_egui::panels::voiceover::toggle(d.harness.state_mut(), None).unwrap();
    assert_eq!((&saved["placed"], &saved["samples"]), (&json!(true), &json!(end)), "a stop within reach saves it up to there");
}

#[test]
fn microphone_button_records_onto_its_track() {
    let mut d = Driver::demo();
    let dir = std::env::temp_dir().join(format!("filmcraft-vo-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0.5}));
    let (n, label) = (2usize, "A2".to_string());
    d.exec("playhead.set", json!({"seconds": 2.0}));
    d.click(&format!("timeline.track.{label}.voiceover"));
    let st = d.settings();
    let rec = d.exec("audio.voiceover.settings", json!({}))["recording"].clone();
    assert!(rec.is_object(), "recording started: {st} {rec}");
    let (start, capture) = (rec["recordStart"].as_i64().unwrap(), rec["captureStart"].as_i64().unwrap());
    // half a second of pre-roll; playback starts on the frame at or before the capture start (the
    // playhead snaps to frames) and the capture restarts there when the audio clock starts
    let frame = 10_594_584_000; // 1/23.976 s
    assert!((127_008_000_000..=127_008_000_000 + frame).contains(&(start - capture)), "{}", start - capture);
    assert_eq!(d.ok("ui.inspect", json!({}))["playback"]["playing"], json!(true));
    // playing: the countdown / recording overlay is up
    assert!(!d.ids("voiceover.countdown.overlay").is_empty());
    // stop at 3 s (headless frames don't advance the playback clock; the engine command takes the
    // time) and look at the result on the record track
    let v = d.exec("audio.voiceover.stop", json!({"time": start + 254_016_000_000}));
    assert_eq!(v["placed"], true);
    assert_eq!(v["track"], label.as_str());
    assert_eq!(v["samples"], 48_000);
    d.ok("ui.playback", json!({"action": "stop"}));
    let q = d.exec("sequence.inspect", json!({}));
    let clips = q["audio"][n - 1]["items"].as_array().cloned().unwrap_or_default();
    assert!(clips.iter().any(|c| c["start"] == json!(start) && c["duration"] == json!(254_016_000_000i64) && c["clip"] == v["clip"]), "{q}");
    assert!(d.exec("audio.voiceover.settings", json!({}))["recording"].is_null());
    // clicking the microphone while recording stops the take (and playback)
    d.click(&format!("timeline.track.{label}.voiceover"));
    assert!(d.exec("audio.voiceover.settings", json!({}))["recording"].is_object());
    d.click(&format!("timeline.track.{label}.voiceover"));
    assert!(d.exec("audio.voiceover.settings", json!({}))["recording"].is_null());
    assert_eq!(d.ok("ui.inspect", json!({}))["playback"]["playing"], json!(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recording_past_the_end_of_the_timeline_starts_there_not_at_the_beginning() {
    let mut d = Driver::demo();
    let dir = std::env::temp_dir().join(format!("filmcraft-vo-ui-end-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0.5}));
    d.harness.state_mut().session.prefs.timeline.return_to_beginning = true;
    // far beyond the last clip: empty timeline
    d.exec("playhead.set", json!({"seconds": 10_000.0}));
    d.click("timeline.track.A2.voiceover");
    let rec = d.exec("audio.voiceover.settings", json!({}))["recording"].clone();
    assert!(rec.is_object(), "recording started: {rec}");
    let ps = d.ok("ui.inspect", json!({}));
    assert_eq!(ps["playback"]["playing"], json!(true));
    let playhead = ps["playhead"].as_i64().unwrap();
    assert!(playhead > 9_000 * 254_016_000_000i64, "playhead jumped back to {playhead}");
    d.click("timeline.track.A2.voiceover");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playback_stops_after_the_post_roll_past_the_out_point() {
    let mut d = Driver::demo();
    let dir = std::env::temp_dir().join(format!("filmcraft-vo-ui-postroll-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.to_string_lossy()}));
    d.exec("audio.voiceover.settings", json!({"prerollSeconds": 0.0, "postrollSeconds": 1.0}));
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    d.exec("markers.markOut", json!({"seconds": 2.0}));
    d.click("timeline.track.A1.voiceover");
    assert!(d.harness.state().session.voiceover.recording());
    let out = d.harness.state().session.voiceover.rec.as_ref().unwrap().punch_out.unwrap();
    d.harness.state_mut().session.set_playhead(out + filmcraft_time::Tick::from_seconds_f64(1.1));
    d.frames(3);
    assert!(!d.harness.state().session.voiceover.recording());
    assert!(!d.harness.state().playback.playing);
    let _ = std::fs::remove_dir_all(dir);
}
