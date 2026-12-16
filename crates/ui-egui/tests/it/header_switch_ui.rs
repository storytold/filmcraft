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

    /// `switch` of every video track and of every audio track, as ones and noughts.
    fn states(&mut self, switch: fn(&filmcraft_project::Track) -> bool) -> (String, String) {
        let seq = self.app().session.active_sequence().unwrap();
        let of = |tracks: &[filmcraft_project::Track]| tracks.iter().map(|track| if switch(track) { '1' } else { '0' }).collect();
        (of(&seq.video_tracks), of(&seq.audio_tracks))
    }
}

/// Shift on an eye or a mute gives every track of that kind the clicked value, and a second one gives them all back;
/// the other kind keeps its own.
#[test]
fn shift_on_an_eye_or_a_mute_reaches_every_track_of_its_kind() {
    let mut d = Driver::open(demo_session(), builder());
    // a header of one line: on one of two, Mute takes no clicks yet (#6039)
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    let shift = || json!({"shift": true});
    let eyes = |d: &mut Driver| d.states(|t| t.enabled);
    let mutes = |d: &mut Driver| d.states(|t| t.muted);
    let (on, heard) = (eyes(&mut d), mutes(&mut d));
    assert!(on.0.len() > 1 && on.0.chars().all(|c| c == '1'), "premise: {on:?}");
    assert!(heard.1.len() > 1 && heard.1.chars().all(|c| c == '0'), "premise: {heard:?}");

    d.press_switch("timeline.track.V1.enabled", shift());
    let off = eyes(&mut d);
    assert!(off.0.chars().all(|c| c == '0'), "every video track hidden: {off:?}");
    assert_eq!(mutes(&mut d), heard, "no audio track changed");
    d.press_switch("timeline.track.V1.enabled", shift());
    assert_eq!(eyes(&mut d), on);

    d.press_switch("timeline.track.A1.muted", shift());
    let muted = mutes(&mut d);
    assert!(muted.1.chars().all(|c| c == '1'), "every audio track muted: {muted:?}");
    assert_eq!(eyes(&mut d), on, "no video track changed");
    d.press_switch("timeline.track.A1.muted", shift());
    assert_eq!(mutes(&mut d), heard);
}

/// Shift on a track's lock or on its target button reaches every track of its kind and no other.
#[test]
fn shift_on_a_lock_or_a_target_button_reaches_every_track_of_its_kind() {
    let mut d = Driver::open(demo_session(), builder());
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    let shift = || json!({"shift": true});
    let locks = |d: &mut Driver| d.states(|t| t.locked);
    // how many video and audio tracks are targeted
    let targets = |d: &mut Driver| {
        let targeted = d.app().session.targeting().targeted;
        let seq = d.app().session.active_sequence().unwrap();
        let of = |tracks: &[filmcraft_project::Track]| tracks.iter().filter(|t| targeted.contains(&t.id)).count();
        (of(&seq.video_tracks), of(&seq.audio_tracks))
    };
    let seq = d.app().session.active_sequence().unwrap();
    let (video, audio) = (seq.video_tracks.len(), seq.audio_tracks.len());
    assert!(video > 1 && audio > 1, "premise: {video} {audio}");

    for (track, kind) in [("V1", 0), ("A1", 1)] {
        let unlocked = locks(&mut d);
        d.press_switch(&format!("timeline.track.{track}.locked"), shift());
        let (v, a) = locks(&mut d);
        let (all, other) = if kind == 0 { (v, a == unlocked.1) } else { (a, v == unlocked.0) };
        assert!(all.chars().all(|c| c == '1') && other, "{track}: {all}");
        d.press_switch(&format!("timeline.track.{track}.locked"), shift());
        assert_eq!(locks(&mut d), unlocked);

        let before = targets(&mut d);
        d.press_switch(&format!("timeline.track.{track}.target"), shift());
        let first = targets(&mut d);
        d.press_switch(&format!("timeline.track.{track}.target"), shift());
        let second = targets(&mut d);
        let (reached, kept, every) =
            if kind == 0 { ([first.0, second.0], [first.1, second.1], video) } else { ([first.1, second.1], [first.0, second.0], audio) };
        assert!(reached == [0, every] || reached == [every, 0], "{track}: all off then all on, or the other way: {reached:?}");
        assert_eq!(kept, [if kind == 0 { before.1 } else { before.0 }; 2], "{track}: the other kind keeps its own");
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

/// Cmd-click on one track's switch and then on another's sets both and every track between them to what the first
/// Cmd-click set, as one undo step; the next Cmd-click starts a new range, and a click without Cmd forgets the first
/// track.
#[test]
fn cmd_on_two_switches_sets_them_and_every_track_between() {
    // tall enough that the third audio track's header is in view
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)));
    d.app().ui.timeline.audio_track_h = 32.0;
    d.frames(5);
    let cmd = || json!({"command": true});
    let mutes = |d: &mut Driver| d.states(|t| t.muted).1;
    let eyes = |d: &mut Driver| d.states(|t| t.enabled).0;
    assert_eq!(mutes(&mut d), "000", "premise: three heard audio tracks");
    assert_eq!(eyes(&mut d), "111", "premise: three shown video tracks");
    let undo_len = |d: &mut Driver| d.app().session.history.undo.len();

    d.press_switch("timeline.track.A1.muted", cmd());
    assert_eq!(mutes(&mut d), "100", "the first Cmd-click switches its own track");
    let undo = undo_len(&mut d);
    d.press_switch("timeline.track.A3.muted", cmd());
    assert_eq!(mutes(&mut d), "111", "the second mutes the tracks from the first to it");
    assert_eq!(undo_len(&mut d), undo + 1, "the range is one undo step");

    // from the bottom up, and back to heard: the first Cmd-click's value is the range's
    d.press_switch("timeline.track.A3.muted", cmd());
    d.press_switch("timeline.track.A1.muted", cmd());
    assert_eq!(mutes(&mut d), "000");

    d.press_switch("timeline.track.V3.enabled", cmd());
    d.press_switch("timeline.track.V1.enabled", cmd());
    assert_eq!(eyes(&mut d), "000", "the eyes too");
    assert_eq!(mutes(&mut d), "000", "and no other kind of switch");

    // a click without Cmd in between: the next Cmd-click starts again
    d.press_switch("timeline.track.A1.muted", cmd());
    d.press_switch("timeline.track.A1.muted", json!({}));
    d.press_switch("timeline.track.A3.muted", cmd());
    assert_eq!(mutes(&mut d), "001", "{}", mutes(&mut d));
}
