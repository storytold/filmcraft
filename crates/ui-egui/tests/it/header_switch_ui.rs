//! The track header switches under a real pointer press, plain and with a modifier held.

use serde_json::{Value, json};

use crate::support::{Drive, Launch, builder, demo_session};

crate::support::driver!(Driver);

impl Driver {
    /// Presses the middle of the switch `id`.
    fn press_switch(&mut self, id: &str, modifiers: Value) {
        let [x, y, w, h] = self.expect_rect(id);
        self.ok("ui.click", json!({"x": x + w / 2.0, "y": y + h / 2.0, "modifiers": modifiers}));
        self.frames(4);
    }

    /// The mute of every audio track, as ones and noughts.
    fn mutes(&mut self) -> String {
        let tracks = &self.app().session.active_sequence().unwrap().audio_tracks;
        tracks.iter().map(|track| if track.muted { '1' } else { '0' }).collect()
    }
}

#[test]
fn an_alt_click_on_a_mute_leaves_only_that_track_audible_and_a_second_one_puts_the_mutes_back() {
    let mut d = Driver::open(demo_session(), builder());
    // a header of one line: on one of two, Mute takes no clicks yet (#6039)
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    d.press_switch("timeline.track.A1.muted", json!({}));
    let before = d.mutes();
    assert!(before.starts_with("10"), "premise: A1 is muted: {before}");

    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    let heard = d.mutes();
    assert_eq!(heard.matches('0').count(), 1, "only the clicked track is heard: {heard}");
    assert_eq!(heard.chars().nth(1), Some('0'), "{heard}");
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    assert_eq!(d.mutes(), before, "A1 is muted again");
}

/// A save under a new name renames the project without an undo step: what the Alt click kept is still this one's.
#[test]
fn a_second_alt_click_puts_the_mutes_back_after_save_as() {
    let mut d = Driver::open(demo_session(), builder());
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    d.press_switch("timeline.track.A1.muted", json!({}));
    let before = d.mutes();
    assert!(before.starts_with("10"), "premise: A1 is muted: {before}");
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    let (name, steps) = (d.app().session.project.name.clone(), d.app().session.history.undo.len());
    let path = std::env::temp_dir().join(format!("alt-click-save-as-{}.fcproj", std::process::id()));
    d.exec("file.saveAs", json!({"path": path.to_str().unwrap()}));
    std::fs::remove_file(&path).unwrap();
    assert_ne!(d.app().session.project.name, name, "premise: the project took the file's name");
    assert_eq!(d.app().session.history.undo.len(), steps, "premise: with no undo step");

    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    assert_eq!(d.mutes(), before, "A1 is muted again");
}

/// Undo brings back an earlier Alt click with what it kept: a second Alt click then restores the mutes from before
/// that click, not those of a later Alt click on the same track that was undone.
#[test]
fn after_undo_a_second_alt_click_restores_the_mutes_of_the_isolation_it_returned_to() {
    let mut d = Driver::open(demo_session(), builder());
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    d.press_switch("timeline.track.A1.muted", json!({}));
    let before = d.mutes();
    assert!(before.starts_with("10"), "premise: A1 is muted: {before}");
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    let isolated = d.mutes();
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    assert_eq!(d.mutes(), before);
    // A1 heard, then a second isolation of A2 that keeps those mutes
    d.press_switch("timeline.track.A1.muted", json!({}));
    assert_ne!(d.mutes(), before, "A1 is heard");
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    for _ in 0..3 {
        d.exec("edit.undo", json!({}));
    }
    d.frames(2);
    assert_eq!(d.mutes(), isolated, "undo is back at the first isolation");
    d.press_switch("timeline.track.A2.muted", json!({"alt": true}));
    assert_eq!(d.mutes(), before, "the mutes from before the first isolation come back");
}
