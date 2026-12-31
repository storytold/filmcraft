//! Headless UI tests of voice-over recording: the audio track header's microphone button, its
//! right-click Voice-Over Record Settings dialog, and a recording with the synthetic input landing
//! on the clicked track.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::{Drive, Launch, driver};
use filmcraft_engine::voiceover::{AudioInput, InputFormat};
use serde_json::{Value, json};

pub(crate) struct FailedInput;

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

impl Driver {
    /// The demo saved in a new folder, with a take of a second in progress; `captured` is a file in the way of the
    /// recordings' folder.
    fn recording(captured: bool) -> (Self, tempfile::TempDir) {
        let mut d = Driver::demo();
        crate::support::allow_host_error_text(&d.harness.ctx);
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        if captured {
            std::fs::write(dir.join("blocker"), b"not a directory").unwrap();
            d.exec("file.projectSettings.scratchDisks", json!({"captured": dir.join("blocker").to_string_lossy()}));
        }
        d.exec("file.saveAs", json!({"path": dir.join("other.fcproj").to_string_lossy()}));
        d.exec("file.saveAs", json!({"path": dir.join("current.fcproj").to_string_lossy()}));
        d.exec("audio.voiceover.start", json!({"track":"A1","time":0,"preroll":0}));
        d.exec("playhead.set", json!({"seconds": 1.0}));
        assert!(!d.harness.state().session.is_dirty());
        (d, root)
    }

    fn close_window(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(3);
    }

    /// Asks the window to close; whether it does.
    fn closes(&mut self) -> bool {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(1);
        let commands = &self.harness.output().viewport_output[&egui::ViewportId::ROOT].commands;
        // held, the window comes forward to ask; on macOS a close that goes on is cancelled too, and ends the app
        let held = commands.contains(&egui::ViewportCommand::CancelClose) && !cfg!(target_os = "macos");
        self.frames(2);
        !held && self.dialogs().is_empty()
    }

    /// The keys of the open dialogs.
    fn dialogs(&mut self) -> Vec<String> {
        let open = self.ok("ui.inspect", json!({}))["dialogs"].clone();
        open.as_array().unwrap().iter().map(|d| d["key"].as_str().unwrap_or_default().to_owned()).collect()
    }

    fn confirm(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(3);
    }
}

fn wavs(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|e| e == "wav")).count()
}

/// Quitting, closing the project or opening another one while recording ends the take, saves it and then asks about the
/// project it was placed in.
#[test]
fn leaving_the_project_while_recording_keeps_the_take() {
    for (leave, prompt) in [("quit", "quit"), ("file.closeProject", "closeProject"), ("file.open", "openProject"), ("file.revert", "revert")] {
        let (mut d, root) = Driver::recording(false);
        let dir = root.path();
        match leave {
            "quit" => d.close_window(),
            "file.open" => {
                d.exec("file.open", json!({"path": dir.join("other.fcproj").to_string_lossy()}));
            }
            command => {
                d.ok("ui.menu.invoke", json!({"id": command}));
            }
        }
        d.frames(3);
        assert_eq!(d.dialogs(), [prompt], "{leave}: {}", d.harness.state().ui.status);
        let app = d.harness.state();
        assert!(!app.session.voiceover.recording() && !app.quit_confirmed, "{leave}");
        assert_eq!(wavs(dir), 1, "{leave}: the take is in a file");
    }
}

/// A take that cannot be saved holds the quit back with a question: Cancel keeps the app and the take, Discard take
/// quits.
#[test]
fn a_quit_whose_take_cannot_be_saved_asks_to_discard_it() {
    let (mut d, _root) = Driver::recording(true);
    d.close_window();
    assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{}", d.harness.state().ui.status);
    d.confirm("cancel");
    assert!(d.dialogs().is_empty());
    let app = d.harness.state();
    assert!(app.session.voiceover.recording() && !app.quit_confirmed, "the app and the take stay");
    d.close_window();
    d.confirm("proceed");
    let app = d.harness.state();
    assert!(!app.session.voiceover.recording() && app.quit_confirmed, "{}", app.ui.status);
}

/// A take whose save has failed already is still a take to save: a quit tries again, and asks when that fails too.
#[test]
fn a_quit_after_a_failed_save_neither_drops_the_take_nor_calls_it_saved() {
    let (mut d, root) = Driver::recording(true);
    let dir = root.path();
    assert_eq!(d.call("engine.execute", json!({"command": "audio.voiceover.stop", "params": {}}))["ok"], false);
    assert_eq!(d.call("app.quit", json!({}))["ok"], false, "a script is told");
    d.close_window();
    assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{}", d.harness.state().ui.status);
    d.confirm("cancel");
    let app = d.harness.state();
    assert!(app.session.voiceover.recording() && !app.quit_confirmed, "the app and the take stay");
    // the folder can be written again: the next quit saves the take, which is a change to ask about
    std::fs::remove_file(dir.join("blocker")).unwrap();
    d.close_window();
    assert_eq!(d.dialogs(), ["quit"], "{}", d.harness.state().ui.status);
    assert!(!d.harness.state().session.voiceover.recording() && !d.harness.state().quit_confirmed);
    assert_eq!(wavs(&dir.join("blocker")), 1);
}

#[test]
fn another_project_opens_once_the_unsaved_take_is_discarded() {
    let (mut d, root) = Driver::recording(true);
    let dir = root.path();
    let other = dir.join("other.fcproj").to_string_lossy().into_owned();
    d.ok("ui.menu.invoke", json!({"id": "file.open", "params": {"path": other}}));
    d.frames(3);
    assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{}", d.harness.state().ui.status);
    assert_ne!(d.harness.state().session.path.as_ref(), Some(&other));
    d.confirm("proceed");
    assert_eq!(d.harness.state().session.path.as_ref(), Some(&other), "{}", d.harness.state().ui.status);
}

/// A script's `app.quit` is not asked, so it is refused while the take cannot be saved.
#[test]
fn a_scripted_quit_does_not_drop_the_take() {
    let (mut d, _root) = Driver::recording(true);
    assert_eq!(d.call("app.quit", json!({}))["ok"], false);
    assert!(d.harness.state().session.voiceover.recording() && !d.harness.state().quit_confirmed);
    d.exec("audio.voiceover.stop", json!({"discard": true}));
    d.ok("app.quit", json!({}));
    assert!(d.harness.state().quit_confirmed);
}

/// Once the take of a failed input is in its file, there is nothing left to hold the quit for.
#[test]
fn a_quit_goes_on_once_the_take_of_a_failed_input_is_saved() {
    let (mut d, root) = Driver::recording(true);
    let dir = root.path();
    d.harness.state_mut().session.voiceover.input = Some(Box::new(FailedInput));
    assert!(!d.closes());
    assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{}", d.harness.state().ui.status);
    d.confirm("cancel");
    std::fs::remove_file(dir.join("blocker")).unwrap();
    assert!(d.closes(), "{}", d.harness.state().ui.status);
    assert!(!d.harness.state().session.voiceover.recording());
    assert_eq!(wavs(&dir.join("blocker")), 1);
}

/// A take whose record track is locked can't be placed: a stop keeps it until the track is back, and a quit, after
/// which there is no track to bring back, writes it to a file and names that.
#[test]
fn a_quit_saves_the_take_of_a_locked_track_to_a_file() {
    let (mut d, root) = Driver::recording(false);
    let dir = root.path();
    d.exec("timeline.setTrack", json!({"track": "A1", "locked": true}));
    assert_eq!(d.call("engine.execute", json!({"command": "audio.voiceover.stop", "params": {}}))["ok"], false);
    assert!(d.harness.state().session.voiceover.recording());
    assert_eq!(wavs(dir), 0);
    d.close_window();
    assert_eq!(d.dialogs(), ["quit"], "the lock is a change to ask about: {}", d.harness.state().ui.status);
    let app = d.harness.state();
    assert!(!app.session.voiceover.recording() && !app.quit_confirmed);
    assert_eq!(wavs(dir), 1);
    assert!(app.ui.status.contains(".wav"), "{}", app.ui.status);
}

/// A window close while the take is asked about for another operation makes its answer the quit's.
#[test]
fn a_quit_over_the_question_about_the_take_quits_with_its_answer() {
    let (mut d, root) = Driver::recording(true);
    let dir = root.path();
    let current = d.harness.state().session.path.clone();
    d.ok("ui.menu.invoke", json!({"id": "file.open", "params": {"path": dir.join("other.fcproj").to_string_lossy()}}));
    d.frames(3);
    d.close_window();
    assert_eq!(d.dialogs(), ["voiceover.unsaved"]);
    d.confirm("proceed");
    assert!(d.harness.state().quit_confirmed);
    assert_eq!(d.harness.state().session.path, current, "the other project is not opened on the way out");
}

#[test]
fn opening_a_missing_project_leaves_the_take_running() {
    let (mut d, root) = Driver::recording(false);
    let missing = root.path().join("gone.fcproj").to_string_lossy().into_owned();
    assert_eq!(d.call("engine.execute", json!({"command": "file.open", "params": {"path": missing}}))["ok"], false);
    assert!(d.harness.state().session.voiceover.capturing());
    assert_eq!(wavs(root.path()), 0);
}

/// Discard take gives the take up for the operation that waits. When that is then cancelled, or fails, the take is still
/// there; it is not asked about twice on the way.
#[test]
fn a_take_given_up_is_dropped_only_when_the_operation_goes_on() {
    let (mut d, root) = Driver::recording(true);
    let broken = root.path().join("broken.fcproj");
    std::fs::write(&broken, b"not a project").unwrap();
    d.ok("ui.menu.invoke", json!({"id": "file.open", "params": {"path": broken.to_string_lossy()}}));
    d.frames(3);
    d.confirm("proceed");
    assert!(d.dialogs().is_empty());
    assert!(d.harness.state().session.voiceover.recording(), "nothing opened: {}", d.harness.state().ui.status);

    d.exec("markers.markIn", json!({"seconds": 1.0}));
    for answer in ["cancel", "dontSave"] {
        d.close_window();
        assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{answer}");
        d.confirm("proceed");
        assert_eq!(d.dialogs(), ["quit"], "{answer}");
        d.close_window();
        assert_eq!(d.dialogs(), ["quit"], "{answer}: the take is not asked about again");
        d.confirm(answer);
        let app = d.harness.state();
        assert_eq!((app.session.voiceover.recording(), app.quit_confirmed), (answer == "cancel", answer != "cancel"), "{answer}");
    }
}

/// The answer to a question about one take says nothing about a take started since.
#[test]
fn an_old_question_does_not_drop_a_newer_take() {
    let (mut d, _root) = Driver::recording(true);
    d.close_window();
    assert_eq!(d.dialogs(), ["voiceover.unsaved"]);
    // no frame passes between these and the answer
    let session = &mut d.harness.state_mut().session;
    session.execute("audio.voiceover.stop", json!({"discard": true})).unwrap();
    session.execute("audio.voiceover.start", json!({"track": "A1", "time": 0, "preroll": 0})).unwrap();
    d.call("ui.dialog.confirm", json!({"dialog": "top", "choice": "proceed"}));
    d.frames(3);
    let app = d.harness.state();
    assert!(app.session.voiceover.recording() && !app.quit_confirmed, "{}", app.ui.status);
}

/// A script is not asked about the take: its command fails, with the way to discard it.
#[test]
fn a_scripted_command_gets_the_error_of_a_take_that_cannot_be_saved() {
    let (mut d, root) = Driver::recording(true);
    let other = root.path().join("other.fcproj").to_string_lossy().into_owned();
    for (command, params) in [
        ("file.open", json!({"path": other})),
        ("file.open", json!({"path": other, "force": true})),
        ("file.closeProject", json!({})),
        ("file.revert", json!({})),
    ] {
        let r = d.call("engine.execute", json!({"command": command, "params": params}));
        assert!(r["ok"] == false && r["error"].as_str().unwrap().contains("discard"), "{command}: {r}");
        d.frames(3);
        assert!(d.dialogs().is_empty() && d.harness.state().session.voiceover.recording(), "{command}");
    }
}

/// A take a script starts while the save question of a quit is open is not lost with the window, whatever the answer.
#[test]
fn a_take_started_over_the_save_question_holds_the_quit() {
    for (answer, blocked) in [("dontSave", true), ("dontSave", false), ("save", true), ("save", false)] {
        let (mut d, root) = Driver::recording(blocked);
        d.exec("audio.voiceover.stop", json!({"discard": true}));
        d.exec("markers.markIn", json!({"seconds": 0.0}));
        d.close_window();
        assert_eq!(d.dialogs(), ["quit"]);
        d.exec("audio.voiceover.start", json!({"track": "A1", "time": 0, "preroll": 0}));
        d.exec("playhead.set", json!({"seconds": 1.0}));
        d.confirm(answer);
        assert_eq!(d.harness.state().quit_confirmed, answer == "dontSave" && !blocked, "{answer}");
        if d.harness.state().quit_confirmed {
            assert_eq!(wavs(root.path()), 1, "the take is saved before the window closes");
        } else if blocked {
            assert_eq!(d.dialogs(), ["voiceover.unsaved"], "{answer}");
            assert!(d.harness.state().session.voiceover.recording(), "{answer}");
        } else {
            assert_eq!(d.dialogs(), ["quit"], "the take is a change to the project just saved");
            assert_eq!(wavs(root.path()), 1);
        }
    }
}
