//! Select Forward / Select Backward (Edit menu): all clips and captions from or up to the
//! playhead.

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::{Tick, TimeRange};
use serde_json::json;

/// A 24 fps-style sequence with two adjacent 48-frame video clips, `[0, 48)` and `[48, 96)`, and
/// two captions, `[12, 48)` and `[60, 96)`.
fn setup() -> (Session, Vec<ClipId>, Vec<ClipId>, Tick) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).unwrap().id;
    s.execute("file.newSequence", json!({"name": "Select range", "video": 1, "audio": 0})).unwrap();
    let rate = s.sequence_rate();
    let mid = rate.tick_of(48);
    for frame in [0, 48] {
        s.execute("timeline.place", json!({"item": item.0, "frame": frame, "duration": mid.0})).unwrap();
    }
    let d36 = rate.tick_of(36).seconds();
    for (frame, text) in [(12, "A"), (60, "B")] {
        s.execute("captions.add", json!({"text": text, "frame": frame, "durationSeconds": d36})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let clips: Vec<ClipId> = q.video_tracks[0].items.iter().map(|i| i.id).collect();
    let caps: Vec<ClipId> = q.caption_tracks[0].captions.iter().map(|c| c.id).collect();
    assert_eq!((clips.len(), caps.len()), (2, 2));
    // the ranges the commands are judged against
    assert_eq!(q.find_item(clips[1]).unwrap().1.start, mid);
    assert_eq!(q.caption_tracks[0].captions[0].end(), mid);
    assert_eq!(q.caption_tracks[0].captions[1].start, rate.tick_of(60));
    (s, clips, caps, mid)
}

#[test]
fn select_forward_takes_what_starts_at_or_after_the_playhead() {
    let (mut s, clips, caps, mid) = setup();
    let rate = s.sequence_rate();
    // from the start: everything
    s.execute("edit.selectForward", json!({})).unwrap();
    assert_eq!(s.state.selection, clips);
    assert_eq!(s.state.caption_selection, caps);
    // from the middle: the second clip and caption only
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    let r = s.execute("edit.selectForward", json!({})).unwrap();
    assert_eq!(s.state.selection, vec![clips[1]], "{r}");
    assert_eq!(s.state.caption_selection, vec![caps[1]]);
    // from the end: nothing
    s.execute("playhead.set", json!({"time": rate.tick_of(96).0})).unwrap();
    let r = s.execute("edit.selectForward", json!({})).unwrap();
    assert_eq!(r, json!({"clips": 0, "captions": 0}));
    assert!(s.state.selection.is_empty());
    assert!(s.state.caption_selection.is_empty());
}

#[test]
fn select_backward_takes_what_ends_at_or_before_the_playhead() {
    let (mut s, clips, caps, mid) = setup();
    let rate = s.sequence_rate();
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    let r = s.execute("edit.selectBackward", json!({})).unwrap();
    assert_eq!(s.state.selection, vec![clips[0]], "{r}");
    assert_eq!(s.state.caption_selection, vec![caps[0]]);
    // from the end: everything; from the start: nothing
    s.execute("playhead.set", json!({"time": rate.tick_of(96).0})).unwrap();
    s.execute("edit.selectBackward", json!({})).unwrap();
    assert_eq!(s.state.selection, clips);
    assert_eq!(s.state.caption_selection, caps);
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    s.execute("edit.selectBackward", json!({})).unwrap();
    assert!(s.state.selection.is_empty());
    assert!(s.state.caption_selection.is_empty());
}

#[test]
fn both_replace_both_selections_and_clear_the_gap_selection() {
    let (mut s, clips, caps, mid) = setup();
    let rate = s.sequence_rate();
    // a stale selection of everything, plus a gap selection from an earlier click
    s.state.selection = clips.clone();
    s.state.caption_selection = caps.clone();
    let gap = s.active_sequence().unwrap().video_tracks[0].id;
    s.state.gap_selection = Some(crate::GapSelection { track: gap, range: TimeRange::from_bounds(mid, rate.tick_of(60)) });
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    s.execute("edit.selectForward", json!({})).unwrap();
    assert_eq!(s.state.selection, vec![clips[1]], "the stale selection is replaced");
    assert_eq!(s.state.caption_selection, vec![caps[1]]);
    assert!(s.state.gap_selection.is_none());
}

#[test]
fn an_explicit_time_overrides_the_playhead() {
    let (mut s, clips, caps, mid) = setup();
    s.execute("playhead.set", json!({"time": 0})).unwrap();
    // forward from the middle, without moving the playhead
    s.execute("edit.selectForward", json!({"time": mid.0})).unwrap();
    assert_eq!(s.state.selection, vec![clips[1]]);
    assert_eq!(s.state.caption_selection, vec![caps[1]]);
    // backward from the middle too
    s.execute("edit.selectBackward", json!({"time": mid.0})).unwrap();
    assert_eq!(s.state.selection, vec![clips[0]]);
    assert_eq!(s.state.caption_selection, vec![caps[0]]);
    // the playhead itself did not move
    assert_eq!(s.playhead(), filmcraft_time::Tick::ZERO);
}

/// Lock (or unlock) the track holding `clip`.
fn lock_track_of(s: &mut Session, clip: ClipId, locked: bool) {
    let id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
    let track = q.find_item(clip).unwrap().0;
    q.track_mut(track).unwrap().locked = locked;
}

/// Lock (or unlock) the first caption track.
fn lock_captions(s: &mut Session, locked: bool) {
    let id = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().caption_tracks[0].locked = locked;
}

/// The two directions, each with a time whose range holds nothing in the demo sequence.
fn directions_with_empty_ranges(s: &Session) -> [(&'static str, Tick); 2] {
    let past_end = s.active_sequence().unwrap().duration() + s.sequence_rate().tick_of(24);
    [("edit.selectForward", past_end), ("edit.selectBackward", Tick::ZERO)]
}

#[test]
fn both_directions_leave_trim_mode_even_for_an_empty_range() {
    for (cmd, empty) in directions_with_empty_ranges(&demo()) {
        let mut s = demo();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": "out", "kind": "roll"})).unwrap();
        s.state.trim_shift.out_shift = s.sequence_rate().tick_of(2);
        assert!(!s.state.edit_points.is_empty());
        let r = s.execute(cmd, json!({"time": empty.0})).unwrap();
        assert_eq!(r, json!({"clips": 0, "captions": 0}), "{cmd}: the range is empty");
        assert!(s.state.edit_points.is_empty(), "{cmd}: the stale edit point is gone");
        assert_eq!(s.state.trim_shift, Default::default(), "{cmd}: and its trim shift");
        assert!(!s.trim_play.active(), "{cmd}");
        // and with clips in the range too
        s.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": "out", "kind": "roll"})).unwrap();
        s.execute(cmd, json!({"time": if cmd == "edit.selectForward" { 0 } else { empty.0 }})).unwrap();
        assert!(s.state.edit_points.is_empty(), "{cmd}");
    }
}

#[test]
fn delete_after_an_empty_range_does_not_remove_an_old_transition() {
    for (cmd, empty) in directions_with_empty_ranges(&demo()) {
        let mut s = demo();
        let tid = transition_ids(&s)[0];
        s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
        s.execute(cmd, json!({"time": empty.0})).unwrap();
        assert!(s.state.transition_selection.is_empty(), "{cmd}: the stale transition selection clears");
        let before = (*s.project).clone();
        assert!(s.execute("edit.clear", json!({})).is_err(), "{cmd}: nothing is selected to delete");
        assert!(transition_ids(&s).contains(&tid), "{cmd}: the old transition stays");
        assert_eq!(*s.project, before, "{cmd}: nothing changed");
        // a range with clips in it replaces the transition selection as well
        s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
        s.execute(cmd, json!({"time": if cmd == "edit.selectForward" { 0 } else { empty.0 }})).unwrap();
        assert!(s.state.transition_selection.is_empty(), "{cmd}");
    }
}

#[test]
fn locked_tracks_keep_their_clips_and_captions_out_in_both_directions() {
    let (mut s, clips, caps, mid) = setup();
    let end = s.sequence_rate().tick_of(96);
    for (cmd, everything) in [("edit.selectForward", Tick::ZERO), ("edit.selectBackward", end)] {
        lock_track_of(&mut s, clips[0], true);
        s.execute(cmd, json!({"time": everything.0})).unwrap();
        assert!(s.state.selection.is_empty(), "{cmd}: a locked track's clips stay out");
        assert_eq!(s.state.caption_selection, caps, "{cmd}: unlocked captions still come");
        lock_captions(&mut s, true);
        let r = s.execute(cmd, json!({"time": everything.0})).unwrap();
        assert_eq!(r, json!({"clips": 0, "captions": 0}), "{cmd}: a locked caption track keeps its captions");
        lock_track_of(&mut s, clips[0], false);
        lock_captions(&mut s, false);
        s.execute(cmd, json!({"time": mid.0})).unwrap();
        assert_eq!(s.state.selection.len(), 1, "{cmd}: unlocked again, the half on its side comes");
    }
}

/// A sequence with a video and an audio track: two linked pairs, `[0, 48)` and `[48, 96)`.
fn paired() -> (Session, [(ClipId, ClipId); 2], Tick) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Select range pairs", "video": 1, "audio": 1})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    let mid = s.sequence_rate().tick_of(48);
    for frame in [0, 48] {
        s.execute("timeline.place", json!({"item": item.0, "frame": frame, "duration": mid.0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let pairs = [0, 1].map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id));
    assert!(q.find_item(pairs[0].0).unwrap().1.link.is_some(), "placed clips are linked");
    (s, pairs, mid)
}

fn sorted(mut v: Vec<ClipId>) -> Vec<ClipId> {
    v.sort();
    v
}

#[test]
fn a_group_reaching_across_the_playhead_comes_whole_in_both_directions() {
    let (mut s, [(v0, a0), (v1, a1)], mid) = paired();
    s.execute("timeline.select", json!({"clips": [v0.0, v1.0], "linked": false})).unwrap();
    s.execute("clip.group", json!({})).unwrap();
    for cmd in ["edit.selectForward", "edit.selectBackward"] {
        s.execute(cmd, json!({"time": mid.0})).unwrap();
        assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v0, a0, v1, a1]), "{cmd}: the group and its partners select together");
    }
    // a member on a locked track stays out, as the track's own clips do
    lock_track_of(&mut s, a0, true);
    for cmd in ["edit.selectForward", "edit.selectBackward"] {
        s.execute(cmd, json!({"time": mid.0})).unwrap();
        assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v0, v1]), "{cmd}: the locked audio stays out");
    }
}

#[test]
fn linked_partners_follow_linked_selection_in_both_directions() {
    let (mut s, [(v0, a0), (v1, a1)], mid) = paired();
    // v0's partner also links v1, so each side of the playhead has a partner on the other
    let id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
    let link = q.find_item(v0).unwrap().1.link;
    q.find_item_mut(v1).unwrap().1.link = link;
    q.find_item_mut(a1).unwrap().1.link = None;
    s.execute("edit.selectForward", json!({"time": mid.0})).unwrap();
    assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v0, a0, v1, a1]), "forward: v1 brings its partners");
    s.execute("edit.selectBackward", json!({"time": mid.0})).unwrap();
    assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v0, a0, v1]), "backward: v0 and a0 bring v1, not the unlinked a1");
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("edit.selectForward", json!({"time": mid.0})).unwrap();
    assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v1, a1]), "forward with Linked Selection off");
    s.execute("edit.selectBackward", json!({"time": mid.0})).unwrap();
    assert_eq!(sorted(s.state.selection.clone()), sorted(vec![v0, a0]), "backward with Linked Selection off");
}

#[test]
fn the_new_keys_reach_their_commands_in_every_built_in_keymap() {
    use crate::shortcuts::{BUILTIN_PRESETS, Chord, Platform};
    let s = Session::default();
    for name in BUILTIN_PRESETS {
        for p in [Platform::Mac, Platform::Windows, Platform::Linux] {
            let mut sc = s.shortcuts.clone();
            sc.bindings = sc.builtin_for(name, p).unwrap();
            assert!(sc.conflicts(p).is_empty(), "{name} {p:?}: {:?}", sc.conflicts(p));
            for (cmd, keys) in [("edit.selectForward", "Cmd+Alt+Shift+Down"), ("edit.selectBackward", "Cmd+Alt+Shift+Up")] {
                let chord = Chord::parse(keys).unwrap();
                for panel in [None, Some("Timeline")] {
                    let hit = sc.resolve(&chord, panel, p).map(|b| b.command.clone());
                    assert_eq!(hit.as_deref(), Some(cmd), "{name} {p:?} {panel:?}: {keys}");
                }
            }
        }
    }
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    assert!(!transition_ids(&s).is_empty(), "the demo sequence has a transition");
    s
}

fn transition_ids(s: &Session) -> Vec<u64> {
    s.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter().map(|x| x.id.0)).collect()
}

#[test]
fn empty_sequence_selects_nothing_and_a_cancelled_gap_selection_clears() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Empty", "video": 1, "audio": 0})).unwrap();
    let r = s.execute("edit.selectForward", json!({})).unwrap();
    assert_eq!(r, json!({"clips": 0, "captions": 0}));
    let r = s.execute("edit.selectBackward", json!({})).unwrap();
    assert_eq!(r, json!({"clips": 0, "captions": 0}));
}
