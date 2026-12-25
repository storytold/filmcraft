//! Headless UI tests of voice-over recording: the audio track header's microphone button, its
//! right-click Voice-Over Record Settings dialog, and a recording with the synthetic input landing
//! on the clicked track.

use crate::support::{Drive, Launch, driver};
use filmcraft_engine::voiceover::{AudioInput, InputFormat};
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
    let blocker = std::env::temp_dir().join(format!("filmcraft-voiceover-ui-blocker-{}", std::process::id()));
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
    std::fs::remove_file(blocker).unwrap();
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
fn the_take_grows_on_its_track_from_the_record_point_while_it_records() {
    use filmcraft_time::Tick;
    const TAKE: &str = "timeline.voiceover.take";
    let mut d = Driver::demo();
    let second = Tick::from_seconds_f64(1.0);
    d.exec("audio.voiceover.start", json!({"track": "A2", "time": 2 * second.0, "preroll": 0.5}));
    let (start, track) = d.harness.state().session.voiceover.rec.as_ref().map(|r| (r.record_start, r.track)).unwrap();
    let at = |d: &mut Driver, t: Tick| {
        d.harness.state_mut().session.set_playhead(t);
        d.frames(2);
        d.element(TAKE)
    };
    // Where the Timeline puts time `t` on the take's row, to check the block's edges against.
    let x_of = |d: &mut Driver, t: Tick| {
        let tl = &d.app().tl;
        let row = tl.rows.iter().find(|r| r.track.0 == track.0).unwrap();
        tl.axis.as_ref().unwrap().x_of(t, row.lane_left)
    };
    // The pre-roll shows nothing on the track.
    assert_eq!(at(&mut d, start - Tick::from_seconds_f64(0.25)), None);
    for secs in [1.0, 2.0] {
        let block = at(&mut d, start + Tick::from_seconds_f64(secs)).expect("the take shows once capture passes the record point");
        // The playhead as the session placed it.
        let now = d.harness.state().session.playhead();
        let (x0, x1) = (x_of(&mut d, start), x_of(&mut d, now));
        // Within a point: the pre-roll's half second is several points wide at the zoom the demo opens with.
        assert!((block[0] - x0).abs() < 1.0, "it starts at the record point, x {x0}: {block:?}");
        assert!((block[0] + block[2] - x1).abs() < 1.0, "it ends at the playhead, x {x1}: {block:?}");
    }
    // On the take's track: the row whose header holds A2's microphone button.
    let (block, mic) = (d.element(TAKE).unwrap(), d.element("timeline.track.A2.voiceover").unwrap());
    let mid = mic[1] + mic[3] / 2.0;
    assert!(block[1] <= mid && mid <= block[1] + block[3], "on A2: {block:?} {mic:?}");
    // A stop whose save fails ends the capture: the take waits for a retry, and the block goes.
    crate::support::allow_host_error_text(&d.harness.ctx);
    let blocker = std::env::temp_dir().join(format!("filmcraft-voiceover-take-blocker-{}", std::process::id()));
    std::fs::write(&blocker, b"not a directory").unwrap();
    let failure = d.call("engine.execute", json!({"command": "audio.voiceover.stop", "params": {"dir": blocker}}));
    assert_eq!(failure["ok"], false);
    assert!(d.harness.state().session.voiceover.recording(), "the take is kept for a retry");
    d.frames(2);
    assert_eq!(d.element(TAKE), None, "a take whose capture stopped leaves no block");
    d.exec("audio.voiceover.stop", json!({"discard": true}));
    std::fs::remove_file(blocker).unwrap();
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
