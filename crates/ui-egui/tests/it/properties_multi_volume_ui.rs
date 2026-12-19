//! #3710: with several audio clips selected, the Properties panel's Level and Pan change every one
//! of them by the same amount (each keeps its own value), and a drag is one undo step.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_project::ClipId;
use serde_json::json;

driver!(Driver);

const LEVEL: &str = "properties.volume.level.value";
const PAN: &str = "properties.panner.balance.value";

impl Driver {
    /// The demo with its first audio clip cut in three at −6, 0 and +3 dB, the Properties panel
    /// shown; the three clips and where the first starts.
    fn three_clips() -> (Self, [u64; 3], i64) {
        let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1100.0)));
        let (first, start, end) = {
            let seq = d.harness.state().session.active_sequence().unwrap();
            let it = &seq.audio_tracks[0].items[0];
            (it.id.0, it.start.0, it.end().0)
        };
        let third = (end - start) / 3;
        d.exec("timeline.razor", json!({"clip": first, "time": start + third}));
        let second = d.a1()[1];
        d.exec("timeline.razor", json!({"clip": second, "time": start + 2 * third}));
        let ids = [d.a1()[0], d.a1()[1], d.a1()[2]];
        for (id, level) in ids.iter().zip([-6.0, 0.0, 3.0]) {
            d.set(*id, "volume", "level", level);
        }
        d.ok("ui.panel.show", json!({"panel": "Properties"}));
        d.frames(3);
        (d, ids, start)
    }
    fn a1(&self) -> Vec<u64> {
        self.harness.state().session.active_sequence().unwrap().audio_tracks[0].items.iter().map(|i| i.id.0).collect()
    }
    fn a1_start(&self, clip: u64) -> i64 {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.start.0
    }
    /// A Level keyframe of `clip` at sequence time `time`.
    fn key_level(&mut self, clip: u64, time: i64, value: f64) {
        self.exec("effects.setParam", json!({"clip": clip, "effect": "volume", "param": "level", "value": value, "keyframe": true, "time": time}));
    }
    fn level_keys(&self, clip: u64) -> Vec<f64> {
        let seq = self.harness.state().session.active_sequence().unwrap();
        let level = seq.find_item(ClipId(clip)).unwrap().1.effect("volume").unwrap().param("level").unwrap();
        level.keyframes.iter().filter_map(|k| k.value.as_f64()).collect()
    }
    fn set(&mut self, clip: u64, effect: &str, param: &str, value: f64) {
        self.exec("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": value}));
    }
    fn values(&self, clips: &[u64], effect: &str, param: &str) -> Vec<f64> {
        let seq = self.harness.state().session.active_sequence().unwrap();
        clips.iter().map(|c| seq.find_item(ClipId(*c)).unwrap().1.effect(effect).unwrap().param(param).unwrap().value.as_f64().unwrap()).collect()
    }
    fn levels(&self, clips: &[u64]) -> Vec<f64> {
        self.values(clips, "volume", "level")
    }
    fn pans(&self, clips: &[u64]) -> Vec<f64> {
        self.values(clips, "panner", "balance")
    }
    fn select(&mut self, clips: &[u64]) {
        self.exec("timeline.select", json!({"clips": clips}));
        self.frames(3);
        // the Audio section's last row can sit below the fold
        self.ok("ui.scroll", json!({"id": "panel.Properties", "dy": -2000.0}));
        self.frames(3);
    }
    /// The panel says how many clips Level and Pan change.
    fn group_says(&mut self, n: usize) -> bool {
        self.frames(2);
        let shown = self.ok("ui.elements", json!({"prefix": "properties.audioGroup"}));
        shown.to_string().contains(&format!("all {n} selected"))
    }
    fn centre(&mut self, id: &str) -> (f64, f64) {
        self.frames(2);
        let r = self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    fn drag(&mut self, id: &str, by: f64) {
        let (x, y) = self.centre(id);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + by, "y": y}, "steps": 12}));
        self.frames(3);
    }
    /// Type `text` into the Level and confirm it.
    fn type_level(&mut self, text: &str) {
        self.centre(LEVEL);
        self.ok("ui.click", json!({"id": LEVEL}));
        self.frames(3);
        self.ok("ui.type", json!({"text": text}));
        self.ok("ui.key", json!({"key": "Enter"}));
        self.frames(3);
    }
}

#[test]
fn properties_level_and_pan_change_every_selected_audio_clip() {
    let (mut d, ids, _) = Driver::three_clips();
    d.select(&ids);
    assert!(d.group_says(3), "the panel says the Level changes every selected audio clip");
    let steps = |d: &Driver| d.harness.state().session.history.undo.len();

    let base = steps(&d);
    d.drag(LEVEL, -40.0);
    let after = d.levels(&ids);
    let delta = after[0] + 6.0;
    assert!(delta < -0.5, "the drag lowered the Level: {after:?}");
    for (a, b) in after.iter().zip([-6.0, 0.0, 3.0]) {
        assert!((a - b - delta).abs() < 1e-9, "every clip moved by the same amount: {after:?}");
    }
    assert_eq!(steps(&d), base + 1, "the drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.levels(&ids), [-6.0, 0.0, 3.0]);

    // the shown clip already at full right: a Pan drag to the right still moves the others
    d.set(ids[0], "panner", "balance", 100.0);
    d.select(&ids);
    d.drag(PAN, 60.0);
    let pans = d.pans(&ids);
    assert_eq!(pans[0], 100.0, "the shown clip stays at its bound");
    assert!(pans[1] > 20.0 && pans[1] == pans[2], "the others keep moving right: {pans:?}");
}

/// The shown clip reaches its bound in the middle of a drag: the drag goes on, and turning back
/// returns every clip to where it was.
#[test]
fn a_drag_past_a_bound_and_back_keeps_the_differences() {
    let (mut d, ids, _) = Driver::three_clips();
    d.set(ids[0], "panner", "balance", 90.0);
    d.select(&ids);
    let (x, y) = d.centre(PAN);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 70.0, "y": y}, "steps": 12, "hold": true}));
    d.frames(3);
    let far = d.pans(&ids);
    assert_eq!(far[0], 100.0, "{far:?}");
    assert!(far[1] > 20.0 && far[1] == far[2], "the others go on past the shown clip's bound: {far:?}");
    for by in [50.0, 20.0, 10.0] {
        d.ok("ui.move", json!({"x": x + by, "y": y}));
        d.frames(2);
    }
    let back = d.pans(&ids);
    assert!(back[0] < 100.0 && (back[0] - back[1] - 90.0).abs() < 1e-9, "the differences are back: {back:?}");
    d.ok("ui.release", json!({"button": "left", "x": x + 10.0, "y": y}));
    d.frames(2);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.pans(&ids), [90.0, 0.0, 0.0], "one undo step");
}

/// Edits made while a drag is held stay: the drag changes only the values it drags, and takes nothing else back
/// (#3738 review). A marker from the keyboard, and one clip's Pan and a new Level keyframe over the control channel.
#[test]
fn edits_made_during_a_drag_stay() {
    let (mut d, ids, _) = Driver::three_clips();
    let markers = |d: &Driver| d.harness.state().session.active_sequence().unwrap().markers.len();
    // the third clip's Level has keyframes: they move with the drag too
    let third = d.a1_start(ids[2]);
    d.key_level(ids[2], third, 1.0);
    d.key_level(ids[2], third + 254_016_000_000 / 2, 2.0);
    d.select(&ids);
    let before = markers(&d);
    let (x, y) = d.centre(LEVEL);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x - 30.0, "y": y}, "steps": 6, "hold": true}));
    d.frames(2);
    assert!(d.levels(&ids)[0] < -6.5, "the drag runs: {:?}", d.levels(&ids));

    d.ok("ui.key", json!({"key": "M"}));
    d.frames(2);
    assert_eq!(markers(&d), before + 1, "M adds a marker while the drag is held");
    d.set(ids[1], "panner", "balance", 25.0);
    d.key_level(ids[2], third + 254_016_000_000 / 4, -20.0);
    for by in [40.0, 50.0] {
        d.ok("ui.move", json!({"x": x - by, "y": y}));
        d.frames(2);
    }
    d.ok("ui.release", json!({"button": "left", "x": x - 50.0, "y": y}));
    d.frames(2);

    assert_eq!(markers(&d), before + 1, "the marker stays");
    assert_eq!(d.pans(&ids), [0.0, 25.0, 0.0], "so does the other clip's Pan");
    let levels = d.levels(&ids);
    let moved = levels[0] + 6.0;
    assert!(moved < -1.5, "the drag went on after the edits: {levels:?}");
    assert!((levels[1] - moved).abs() < 1e-9, "the same amount for every clip: {levels:?}");
    let keys = d.level_keys(ids[2]);
    assert_eq!(keys.len(), 3, "the new keyframe stays: {keys:?}");
    assert!((keys[0] - 1.0 - moved).abs() < 1e-9 && (keys[2] - 2.0 - moved).abs() < 1e-9, "the keyframes move by it too: {keys:?}");
    assert_eq!(keys[1], -20.0, "a keyframe made during the drag keeps its own value");
}

/// The Audio section shows a clip its Level changes: not a selected clip on a locked track (whose
/// value would stay put, so typing the same value again moved the others again), and also with a
/// video selected that has no audio of its own in the selection.
#[test]
fn properties_level_shows_a_clip_it_changes() {
    let (mut d, ids, start) = Driver::three_clips();
    // the first clip on a track of its own, locked; it is selected first, so it would be the one shown
    d.exec("timeline.move", json!({"moves": [{"clip": ids[0], "track": "new", "time": start}], "linked": false}));
    let locked = d.harness.state().session.active_sequence().unwrap().audio_tracks.len();
    d.exec("timeline.setTrack", json!({"track": format!("A{locked}"), "locked": true}));
    d.select(&ids);
    assert!(d.group_says(2), "two clips change");
    // typed twice: the shown clip moves to the typed value, so the second time changes nothing
    d.type_level("-10");
    d.type_level("-10");
    assert_eq!(d.levels(&ids), [-6.0, -10.0, -7.0], "the locked clip stays, the others move once by the same amount");

    // linked selection off, a video and the two unlocked audio clips: the Audio section is there
    d.exec("sequence.linkedSelection", json!({"on": false}));
    let video = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.select(&[video, ids[1], ids[2]]);
    assert!(d.group_says(2), "the Audio section with a video selected");
}
