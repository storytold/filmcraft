//! Undo and Redo change the tracks but not the source patching, which is editor state: a patch that names a track that
//! is gone must not be used, because edits are then refused, and a track added next gets the freed id. It must not be
//! forgotten either, because Redo brings the track back.

use filmcraft_project::TrackKind;
use serde_json::{Value, json};

use crate::Session;

fn setup() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name":"Patch test","width":1280,"height":720,"fps":24})).unwrap();
    s.execute("source.open", json!({"item":5})).unwrap();
    s
}

fn add(s: &mut Session, video: u64, audio: u64) {
    s.execute("sequence.addTracks", json!({"video": video, "audio": audio})).unwrap();
}

fn last(s: &Session, kind: TrackKind) -> u64 {
    s.active_sequence().unwrap().tracks(kind).last().unwrap().id.0
}

fn patch(s: &mut Session, track: u64, on: bool) {
    s.execute("timeline.setTargeting", json!({"track": track, "sourcePatch": on})).unwrap();
}

/// How many clips each video and each audio track holds.
fn clips(s: &Session) -> [Vec<usize>; 2] {
    let q = s.active_sequence().unwrap();
    [&q.video_tracks, &q.audio_tracks].map(|tracks| tracks.iter().map(|t| t.items.len()).collect())
}

fn overwrite(s: &mut Session) -> Value {
    s.execute("source.overwrite", json!({})).unwrap()
}

/// Whether the picture and the sound went to V1 and A1 and nowhere else.
fn on_first_tracks(s: &Session) -> bool {
    clips(s).iter().all(|kind| kind.iter().enumerate().all(|(n, count)| *count == usize::from(n == 0)))
}

#[test]
fn undo_of_add_tracks_leaves_the_source_on_the_first_tracks() {
    let mut s = setup();
    add(&mut s, 1, 1);
    let (v, a) = (last(&s, TrackKind::Video), last(&s, TrackKind::Audio));
    patch(&mut s, v, true);
    patch(&mut s, a, true);
    s.execute("edit.undo", json!({})).unwrap();
    overwrite(&mut s);
    assert!(on_first_tracks(&s), "{:?}", clips(&s));
}

#[test]
fn an_audio_track_added_after_the_undo_never_receives_the_picture() {
    let mut s = setup();
    add(&mut s, 1, 0);
    let v = last(&s, TrackKind::Video);
    patch(&mut s, v, true);
    s.execute("edit.undo", json!({})).unwrap();
    add(&mut s, 0, 1);
    assert_eq!(last(&s, TrackKind::Audio), v, "premise: the freed id is given out again");
    overwrite(&mut s);
    assert!(on_first_tracks(&s), "{:?}", clips(&s));
}

#[test]
fn redo_of_delete_tracks_leaves_the_source_on_the_first_tracks() {
    let mut s = setup();
    add(&mut s, 1, 1);
    let (v, a) = (last(&s, TrackKind::Video), last(&s, TrackKind::Audio));
    s.execute("sequence.deleteTracks", json!({"video": v, "audio": a})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    patch(&mut s, v, true);
    patch(&mut s, a, true);
    s.execute("edit.redo", json!({})).unwrap();
    let first = s.active_sequence().map(|q| (q.video_tracks[0].id, q.audio_tracks[0].id)).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest, tg.audio_dest), (Some(first.0), Some(first.1)));
}

#[test]
fn an_unpatched_source_stays_unpatched_through_undo() {
    let mut s = setup();
    let tg = s.targeting();
    patch(&mut s, tg.video_dest.unwrap().0, false);
    patch(&mut s, tg.audio_dest.unwrap().0, false);
    add(&mut s, 1, 1);
    s.execute("edit.undo", json!({})).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest, tg.audio_dest), (None, None));
}

#[test]
fn redo_gives_the_patch_back_even_after_targets_were_changed() {
    let mut s = setup();
    add(&mut s, 1, 1);
    let (v, a) = (last(&s, TrackKind::Video), last(&s, TrackKind::Audio));
    patch(&mut s, v, true);
    patch(&mut s, a, true);
    s.execute("edit.undo", json!({})).unwrap();
    let v1 = s.targeting().video_dest.unwrap().0;
    s.execute("timeline.setTargeting", json!({"track": v1, "targeted": false})).unwrap();
    s.execute("timeline.toggleAllAudioTargets", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest.map(|t| t.0), tg.audio_dest.map(|t| t.0)), (Some(v), Some(a)));
}

#[test]
fn the_source_toggles_keep_the_patch_while_the_sequence_has_no_tracks() {
    let mut s = setup();
    s.execute("file.newSequence", json!({"name":"No tracks","width":1280,"height":720,"fps":24,"video":0,"audio":0})).unwrap();
    add(&mut s, 1, 1);
    let (v, a) = (last(&s, TrackKind::Video), last(&s, TrackKind::Audio));
    patch(&mut s, v, true);
    patch(&mut s, a, true);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(clips(&s).iter().all(Vec::is_empty), "premise: no track is left");
    s.execute("timeline.toggleAllSourceVideo", json!({})).unwrap();
    s.execute("timeline.toggleAllSourceAudio", json!({})).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest, tg.audio_dest), (None, None));
    s.execute("edit.redo", json!({})).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest.map(|t| t.0), tg.audio_dest.map(|t| t.0)), (Some(v), Some(a)));
}

#[test]
fn the_patch_shown_after_an_undo_can_be_switched_off() {
    let mut s = setup();
    add(&mut s, 1, 1);
    let (v, a) = (last(&s, TrackKind::Video), last(&s, TrackKind::Audio));
    patch(&mut s, v, true);
    patch(&mut s, a, true);
    s.execute("edit.undo", json!({})).unwrap();
    let v1 = s.targeting().video_dest.unwrap().0;
    patch(&mut s, v1, false);
    s.execute("timeline.toggleAllSourceAudio", json!({})).unwrap();
    let tg = s.targeting();
    assert_eq!((tg.video_dest, tg.audio_dest), (None, None));
}

#[test]
fn delete_track_of_the_patched_track_leaves_the_source_on_the_first_track() {
    let mut s = setup();
    add(&mut s, 1, 0);
    let v = last(&s, TrackKind::Video);
    patch(&mut s, v, true);
    s.execute("sequence.deleteTrack", json!({"track": v})).unwrap();
    overwrite(&mut s);
    assert!(on_first_tracks(&s), "{:?}", clips(&s));
}
