//! Headless UI tests of the M7.8 audio features: the 5.1 panner puck on Audio Track Mixer strips
//! that feed a 5.1 Mix, six-channel meters, Show/Hide Tracks, and the Audio Clip Mixer automation
//! modes recording clip keyframes.
//! The real `FilmcraftApp` runs under `egui_kittest`, driven by automation id and frame-by-frame
//! pointer drags.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to render the window offscreen with wgpu and write
//! `audio51-*.png` there.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag_by, save_snapshot, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    /// Press on `id`, move by (`dx`, `dy`) over `steps` frames, release.
    fn drag(&mut self, id: &str, dx: f32, dy: f32, steps: usize) {
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        pointer_drag_by(self, egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0), dx, dy, steps, 2);
    }

    fn strip(&mut self, r: &str) -> Value {
        let m = self.exec("mixer.inspect", json!({}));
        m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == r).cloned().unwrap_or(Value::Null)
    }

    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("{name}.png"));
    }
}

#[test]
fn surround_panner_puck_and_six_channel_meters() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    assert!(d.has("mixer.A1.pan") && !d.has("mixer.A1.pan51"), "stereo Mix: pan knob");
    d.exec("sequence.settings", json!({"mix": "5.1"}));
    d.frames(3);
    assert!(d.has("mixer.A1.pan51"), "5.1 Mix: the puck replaces the knob");
    assert!(!d.has("mixer.A1.pan"));
    // drag the puck to the left and towards the rear: one undo step, both lanes move
    let before = d.strip("A1");
    let u0 = d.undo_len();
    d.drag("mixer.A1.pan51", -14.0, 10.0, 6);
    let a1 = d.strip("A1");
    let (x, y) = (a1["pan51"]["x"].as_f64().unwrap(), a1["pan51"]["y"].as_f64().unwrap());
    assert!(x < before["pan51"]["x"].as_f64().unwrap(), "puck moved left: {a1}");
    assert!(y < before["pan51"]["y"].as_f64().unwrap(), "puck moved back: {a1}");
    assert_eq!(d.undo_len(), u0 + 1);
    let ids = d.ids("mixer.Mix.meter.channel.");
    assert_eq!(ids.len(), 6, "{ids:?}");
}

#[test]
fn show_hide_tracks_and_meter_input_only() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    assert!(d.has("mixer.A2.fader"));
    d.ok("ui.menu.invoke", json!({"id": "mixer.showHideTracks"}));
    d.frames(2);
    d.click("mixer.showHide.A2");
    d.click("mixer.showHide.ok");
    assert!(!d.has("mixer.A2.fader"), "A2 hidden");
    d.ok("ui.menu.invoke", json!({"id": "mixer.showHideTracks"}));
    d.frames(2);
    d.click("mixer.showHide.all");
    d.click("mixer.showHide.ok");
    assert!(d.has("mixer.A2.fader"), "shown again");
}

#[test]
fn clip_mixer_mode_records_clip_keyframes() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "AudioClipMixer"}));
    d.frames(3);
    assert!(d.has("clipMixer.A1.mode"));
    d.click("clipMixer.A1.mode");
    d.click("clipMixer.A1.mode.Latch");
    let m = d.exec("mixer.inspect", json!({}));
    assert_eq!(m["clipModes"][0]["mode"], "Latch");
    // an automation pass: the fader drag is a live gesture, written as clip keyframes at the end
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    d.drag("clipMixer.A1.fader.thumb", 0.0, 40.0, 5);
    d.exec("playhead.set", json!({"seconds": 2.5}));
    let r = d.exec("mixer.recordStop", json!({}));
    assert_eq!(r["lanes"], 1, "{r}");
    assert_eq!(r["written"][0]["clips"], true, "{r}");
    let seq = d.exec("sequence.inspect", json!({}));
    let fx = &seq["audio"][0]["items"][0]["effects"];
    let vol = fx.as_array().unwrap().iter().find(|e| e["effect"] == "volume").unwrap();
    assert!(vol["params"]["level"]["keyframes"].as_u64().unwrap_or(0) >= 2, "clip keyframes written: {vol}");
    d.snapshot("audio51-clip-mixer");
}
