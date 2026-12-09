//! Headless UI test of deleting caption tracks: the caption track header's right-click menu
//! (Delete Caption Track / Delete Empty Caption Tracks) and the Caption Tracks section of
//! Sequence ▸ Delete Tracks….

use crate::support::{Drive, Launch, driver};
use serde_json::json;

driver!(Driver);

impl Driver {
    /// Caption track names top first, with their caption counts.
    fn caption_tracks(&mut self) -> Vec<(String, usize)> {
        let r = self.exec("captions.list", json!({}));
        r["tracks"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap().to_string(), t["captions"].as_array().unwrap().len())).collect()
    }

    fn right_click_menu(&mut self, track: &str, item: &str) {
        self.ok("ui.click", json!({"id": format!("timeline.captionTrack.{track}"), "button": "right"}));
        self.frames(3);
        self.ok("ui.click", json!({"id": format!("timeline.captionTrack.{track}.menu.{item}")}));
        self.frames(3);
    }
}

fn setup() -> Driver {
    let mut d = Driver::demo();
    // start from no caption tracks, then add four (each goes on top): Keep (with a caption), E1–E3 empty
    while !d.caption_tracks().is_empty() {
        d.exec("captions.deleteTrack", json!({"track": "C1"}));
    }
    for name in ["E3", "E2", "Keep", "E1"] {
        d.exec("captions.newTrack", json!({"format": "Subtitle", "name": name}));
    }
    d.exec("captions.add", json!({"track": "C2", "text": "Hello", "seconds": 1.0}));
    d.frames(3);
    assert_eq!(d.caption_tracks(), [("E1".into(), 0), ("Keep".into(), 1), ("E2".into(), 0), ("E3".into(), 0)]);
    d
}

#[test]
fn header_menu_deletes_one_or_all_empty_caption_tracks() {
    let mut d = setup();
    d.right_click_menu("C1", "delete");
    assert_eq!(d.caption_tracks(), [("Keep".into(), 1), ("E2".into(), 0), ("E3".into(), 0)]);
    // from the non-empty track's menu: only the empty ones go
    d.right_click_menu("C1", "deleteEmpty");
    assert_eq!(d.caption_tracks(), [("Keep".into(), 1)]);
    // the last caption track can be deleted too, captions and all; undo brings it back
    d.right_click_menu("C1", "delete");
    assert!(d.caption_tracks().is_empty());
    assert!(d.ids("timeline.captionTrack.").is_empty(), "no caption rows left");
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.caption_tracks(), [("Keep".into(), 1)]);
}

#[test]
fn delete_tracks_dialog_has_a_caption_section() {
    let mut d = setup();
    d.ok("ui.menu.invoke", json!({"command": "sequence.deleteTracks", "params": {}}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "captions", "value": true}));
    // one specific track: C3 (E2)
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "captions.target", "value": "C3"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "deleteTracks.ok"}));
    d.frames(3);
    assert_eq!(d.caption_tracks(), [("E1".into(), 0), ("Keep".into(), 1), ("E3".into(), 0)]);
    // All Empty Tracks (the default choice)
    d.ok("ui.menu.invoke", json!({"command": "sequence.deleteTracks", "params": {}}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "captions", "value": true}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "deleteTracks.ok"}));
    d.frames(3);
    assert_eq!(d.caption_tracks(), [("Keep".into(), 1)]);
    d.exec("captions.deleteTrack", json!({"track": "C1"}));
    d.ok("ui.menu.invoke", json!({"command": "sequence.deleteTracks", "params": {}}));
    d.frames(3);
    assert!(d.ids("deleteTracks.captions").is_empty(), "no caption section without caption tracks");
}

/// Delete Tracks deletes from the sequence whose tracks it lists: with another sequence made active
/// while it is open, OK deletes nothing in either and says why.
#[test]
fn delete_tracks_refuses_after_the_active_sequence_changed() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"command": "sequence.deleteTracks", "params": {}}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "video", "value": true}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "video.target", "value": "V1"}));
    d.frames(2);
    let first = d.app().session.state.active_sequence;
    d.exec("file.newSequence", json!({"name": "Other"}));
    d.frames(2);
    assert_ne!(d.app().session.state.active_sequence, first);
    let tracks = |d: &mut Driver| {
        let p = &d.app().session.project;
        p.sequences().filter_map(|i| p.sequence(i.id)).map(|q| q.video_tracks.len()).collect::<Vec<_>>()
    };
    let before = tracks(&mut d);
    d.ok("ui.click", json!({"id": "deleteTracks.ok"}));
    d.frames(3);
    assert_eq!(tracks(&mut d), before, "no sequence lost a track");
    assert!(!d.ids("deleteTracks.ok").is_empty(), "the form stays open with the reason");
}
