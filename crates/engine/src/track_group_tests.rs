//! Track groups (`timeline.groupTracks` / `timeline.ungroupTracks`): grouped tracks lock, mute,
//! solo, show and take a colour together; ungrouping one member parts the whole group; both undo;
//! a saved project keeps its groups.

use filmcraft_project::Track;
use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn audio(s: &Session, i: usize) -> Track {
    s.active_sequence().unwrap().audio_tracks[i].clone()
}

fn video(s: &Session, i: usize) -> Track {
    s.active_sequence().unwrap().video_tracks[i].clone()
}

#[test]
fn grouped_tracks_switch_together_and_ungroup_as_one() {
    let mut s = demo();
    s.execute("timeline.groupTracks", json!({"tracks": ["A1", "A2"]})).unwrap();
    assert!(audio(&s, 0).group.is_some() && audio(&s, 0).group == audio(&s, 1).group, "A1 and A2 share a group");
    assert!(video(&s, 0).group.is_none(), "V1 was not named");

    // a switch on one member reaches the whole group, and nothing outside it
    s.execute("timeline.setTrack", json!({"track": "A1", "muted": true, "locked": true})).unwrap();
    assert!(audio(&s, 1).muted && audio(&s, 1).locked, "A2 follows A1");
    assert!(!video(&s, 0).locked, "V1 is not in the group");
    // a name is the track's own
    s.execute("timeline.setTrack", json!({"track": "A2", "name": "Music"})).unwrap();
    assert_ne!(audio(&s, 0).name, "Music");

    // ungrouping one member parts all of them; undo puts the group back
    s.execute("timeline.ungroupTracks", json!({"tracks": ["A2"]})).unwrap();
    assert!(audio(&s, 0).group.is_none() && audio(&s, 1).group.is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(audio(&s, 0).group.is_some() && audio(&s, 0).group == audio(&s, 1).group);

    // and after ungrouping, a switch is the track's alone again
    s.execute("timeline.ungroupTracks", json!({"tracks": ["A1"]})).unwrap();
    s.execute("timeline.setTrack", json!({"track": "A1", "solo": true})).unwrap();
    assert!(!audio(&s, 1).solo);
}

#[test]
fn a_group_needs_two_tracks() {
    let mut s = demo();
    assert!(s.execute("timeline.groupTracks", json!({"tracks": ["A1"]})).is_err());
    assert!(s.execute("timeline.groupTracks", json!({"tracks": ["A1", "A1"]})).is_err(), "the same track twice is one track");
    assert!(audio(&s, 0).group.is_none());
}

#[test]
fn a_saved_project_keeps_its_groups() {
    let mut s = demo();
    s.execute("timeline.groupTracks", json!({"tracks": ["V1", "A1"]})).unwrap();
    let dir = crate::media_test_util::tmp_dir("track-groups");
    let path = dir.join("g.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": path})).unwrap();
    let mut back = Session::default();
    back.execute("file.open", json!({"path": path})).unwrap();
    assert!(video(&back, 0).group.is_some() && video(&back, 0).group == audio(&back, 0).group);
    let _ = std::fs::remove_dir_all(&dir);
}
