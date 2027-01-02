//! Clips of one frame rate in a sequence of another: selecting them by rate.

use filmcraft_project::ClipId;
use serde_json::{Value, json};

use crate::Session;

fn id(v: &Value) -> u64 {
    v.as_u64().expect("an id")
}

fn sequence(s: &mut Session, name: &str, fps: u32) -> u64 {
    let r = s.execute("file.newSequence", json!({"name": name, "fps": fps, "width": 64, "height": 36})).expect("sequence");
    id(&r["sequence"])
}

/// Bars and tone made at the active sequence's rate: picture and linked sound.
fn bars(s: &mut Session) -> u64 {
    id(&s.execute("file.newBarsAndTone", json!({"seconds": 2})).expect("bars")["item"])
}

/// The video clip and every clip made with it.
fn place(s: &mut Session, item: u64, track: &str, seconds: u32) -> (ClipId, Vec<ClipId>) {
    let r = s.execute("timeline.place", json!({"item": item, "track": track, "seconds": seconds})).expect("place");
    let all: Vec<ClipId> = r["clips"].as_array().expect("clips").iter().map(|c| ClipId(id(c))).collect();
    (all[0], all)
}

struct Film {
    thirty: [ClipId; 2],
    /// The linked sound of the first 30 fps clip.
    thirty_sound: ClipId,
    same: ClipId,
    fifty: ClipId,
    nest: ClipId,
}

/// A 25 fps sequence: on V1 two clips of 30 fps, one of 25, one of 50 and the nested 30 fps sequence the first were
/// made for.
fn film() -> (Session, Film) {
    let mut s = Session::default();
    let nest_sequence = sequence(&mut s, "Thirty", 30);
    let thirty = bars(&mut s);
    place(&mut s, thirty, "V1", 0);
    sequence(&mut s, "Fifty", 50);
    let fifty = bars(&mut s);
    sequence(&mut s, "Main", 25);
    let same = bars(&mut s);
    let (first, with_sound) = place(&mut s, thirty, "V1", 0);
    let (second, _) = place(&mut s, thirty, "V1", 2);
    let (same, _) = place(&mut s, same, "V1", 8);
    let (fifty, _) = place(&mut s, fifty, "V1", 10);
    let (nest, _) = place(&mut s, nest_sequence, "V1", 12);
    s.state.selection.clear();
    let thirty_sound = with_sound[1];
    (s, Film { thirty: [first, second], thirty_sound, same, fifty, nest })
}

fn ids(v: &Value) -> Vec<u64> {
    let mut out: Vec<u64> = v.as_array().expect("a list").iter().map(id).collect();
    out.sort_unstable();
    out
}

fn sorted(clips: &[ClipId]) -> Vec<u64> {
    let mut out: Vec<u64> = clips.iter().map(|c| c.0).collect();
    out.sort_unstable();
    out
}

#[test]
fn clips_are_selected_by_their_frame_rate_with_their_linked_sound() {
    let (mut s, f) = film();
    let revision = s.revision;
    let r = s.execute("sequence.selectByFrameRate", json!({"rates": ["30"]})).expect("select");
    // the two clips and the nest run at 30 fps
    assert_eq!(ids(&r["clips"]), sorted(&[f.thirty[0], f.thirty[1], f.nest]));
    assert!(s.state.selection.contains(&f.thirty_sound), "linked sound is selected too");
    assert!(!s.state.selection.contains(&f.same) && !s.state.selection.contains(&f.fifty));
    assert_eq!(s.revision, revision, "selecting changes nothing in the project");
    let r = s.execute("sequence.selectByFrameRate", json!({"rates": ["30", "50"]})).expect("select");
    assert_eq!(ids(&r["clips"]), sorted(&[f.thirty[0], f.thirty[1], f.nest, f.fifty]));
}

#[test]
fn without_rates_the_command_only_lists_them() {
    let (mut s, f) = film();
    s.state.selection = vec![f.same];
    let r = s.execute("sequence.selectByFrameRate", json!({})).expect("list");
    assert_eq!(s.state.selection, vec![f.same]);
    let listed: Vec<(&str, u64)> = r["rates"].as_array().expect("rates").iter().map(|g| (g["rate"].as_str().expect("rate"), id(&g["clips"]))).collect();
    // the rate with most clips first; the sequence's own rate is not listed
    assert_eq!(listed, [("30", 3), ("50", 1)]);
    assert!(s.execute("sequence.selectByFrameRate", json!({"rates": "30"})).is_err());
}

#[test]
fn clips_on_a_locked_track_are_left_out_and_counted() {
    let (mut s, f) = film();
    let thirty = s.active_sequence().and_then(|q| q.find_item(f.thirty[0])).map(|(_, i)| i.item.0).expect("item");
    let (upper, _) = place(&mut s, thirty, "V2", 0);
    s.execute("timeline.setTrack", json!({"track": "V2", "locked": true})).expect("lock");
    let r = s.execute("sequence.selectByFrameRate", json!({"rates": ["30"]})).expect("select");
    assert_eq!(id(&r["lockedLeftOut"]), 1);
    assert!(!s.state.selection.contains(&upper) && s.state.selection.contains(&f.thirty[0]));
}

/// The clips replace whatever was selected, so that Delete afterwards does not also remove a selected caption.
#[test]
fn selecting_by_rate_replaces_a_caption_selection() {
    let (mut s, _) = film();
    s.execute("captions.add", json!({"seconds": 0, "durationSeconds": 1.0, "text": "Keep me"})).expect("caption");
    assert!(!s.state.caption_selection.is_empty(), "a new caption is selected");
    s.execute("sequence.selectByFrameRate", json!({"rates": ["30"]})).expect("select");
    assert!(s.state.caption_selection.is_empty());
}
