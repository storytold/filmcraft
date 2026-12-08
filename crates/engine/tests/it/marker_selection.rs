//! The selected sequence marker: Clear Selected Marker clears the marker a press picked, wherever the playhead is, and
//! the marker at the playhead when none is picked.

use filmcraft_engine::Session;
use filmcraft_time::Tick;
use serde_json::{Value, json};

/// A session with a sequence and markers at frames 30 and 90, the playhead at 0; their ids.
fn two_markers() -> (Session, u64, u64) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({})).unwrap();
    let first = s.execute("markers.add", json!({"frame": 30})).unwrap()["marker"].as_u64().unwrap();
    let second = s.execute("markers.add", json!({"frame": 90})).unwrap()["marker"].as_u64().unwrap();
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    (s, first, second)
}

fn ids(s: &Session) -> Vec<u64> {
    s.active_sequence().unwrap().markers.iter().map(|m| m.id.0).collect()
}

#[test]
fn clear_selected_marker_clears_the_selected_one_away_from_the_playhead() {
    let (mut s, first, second) = two_markers();
    s.execute("markers.select", json!({"marker": second})).unwrap();
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert_eq!(ids(&s), vec![first], "the selected marker went, the playhead's stayed");
    assert_eq!(s.playhead(), Tick::ZERO, "the playhead did not move");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(ids(&s).len(), 2, "one undo brings it back");
}

#[test]
fn a_named_marker_wins_over_the_selected_one() {
    let (mut s, first, second) = two_markers();
    s.execute("markers.select", json!({"marker": second})).unwrap();
    s.execute("markers.clearCurrent", json!({"marker": first})).unwrap();
    assert_eq!(ids(&s), vec![second], "the named marker went");
}

#[test]
fn with_nothing_selected_the_marker_at_the_playhead_is_cleared() {
    let (mut s, _, second) = two_markers();
    s.execute("markers.goNext", json!({})).unwrap();
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert_eq!(ids(&s), vec![second], "the marker the playhead went to went");
}

#[test]
fn go_to_next_marker_lets_go_of_the_selection() {
    let (mut s, _, second) = two_markers();
    let third = s.execute("markers.add", json!({"frame": 150})).unwrap()["marker"].as_u64().unwrap();
    s.execute("markers.select", json!({"marker": third})).unwrap();
    s.execute("markers.goNext", json!({})).unwrap();
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert_eq!(ids(&s), vec![second, third], "the marker the playhead went to went, not the earlier selection");
}

#[test]
fn a_selection_of_a_marker_that_is_gone_falls_back_to_the_playhead() {
    let (mut s, _, second) = two_markers();
    s.execute("markers.select", json!({"marker": second})).unwrap();
    s.execute("markers.delete", json!({"marker": second})).unwrap();
    s.execute("playhead.set", json!({"frame": 30})).unwrap();
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert!(ids(&s).is_empty(), "the playhead's marker went: {:?}", ids(&s));
}

#[test]
fn selecting_a_marker_that_is_not_there_is_an_error() {
    let (mut s, _, _) = two_markers();
    assert!(s.execute("markers.select", json!({"marker": 999_999})).is_err());
    assert!(s.execute("markers.select", json!({"marker": "x"})).is_err());
    assert_eq!(s.execute("markers.select", json!({"marker": Value::Null})).unwrap()["marker"], Value::Null);
}

/// Go to Next Marker with no marker after the playhead still lets go of the selection: Clear Selected Marker then
/// clears the marker at the playhead.
#[test]
fn go_to_next_marker_at_the_last_marker_lets_go_of_the_selection() {
    let (mut s, first, _) = two_markers();
    s.execute("playhead.set", json!({"frame": 90})).unwrap();
    s.execute("markers.select", json!({"marker": first})).unwrap();
    s.execute("markers.goNext", json!({})).unwrap();
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert_eq!(ids(&s), vec![first], "the marker at the playhead went, not the one selected before");
}

/// A selected marker taken back by undo is forgotten, so a new marker that gets its id is not taken for it.
#[test]
fn an_undone_selected_marker_does_not_select_the_marker_that_reuses_its_id() {
    let (mut s, first, second) = two_markers();
    let third = s.execute("markers.add", json!({"frame": 150})).unwrap()["marker"].as_u64().unwrap();
    s.execute("markers.select", json!({"marker": third})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 30})).unwrap();
    let reused = s.execute("markers.add", json!({"frame": 200})).unwrap()["marker"].as_u64().unwrap();
    assert_eq!(reused, third, "the undo gave the id back, so the new marker reuses it");
    s.execute("markers.clearCurrent", json!({})).unwrap();
    assert!(ids(&s).contains(&reused), "the new marker stays");
    assert!(!ids(&s).contains(&first), "the marker at the playhead went");
    assert!(ids(&s).contains(&second));
}
