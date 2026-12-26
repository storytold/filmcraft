//! Source patching and track targeting by the tracks' places, so a setup can go to another sequence or project.

use serde_json::json;

use crate::{Session, TargetingSetup};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn a_sequence_nobody_set_up_has_no_setup_to_keep() {
    assert_eq!(demo().targeting_setup(), None);
    // nothing open: nothing to keep and nothing to give it to
    let mut empty = Session::default();
    assert_eq!(empty.targeting_setup(), None);
    assert!(!empty.apply_targeting_setup(&TargetingSetup::default()));
}

#[test]
fn a_setup_goes_to_another_session_by_the_places_of_the_tracks() {
    let mut a = demo();
    a.execute("timeline.setTargeting", json!({"track": "V2", "sourcePatch": true})).unwrap();
    a.execute("timeline.setTargeting", json!({"track": "A1", "sourcePatch": false})).unwrap();
    a.execute("timeline.setTargeting", json!({"track": "A2", "targeted": false})).unwrap();
    let setup = a.targeting_setup().expect("the user set it");
    assert_eq!((setup.video_dest, setup.audio_dest), (Some(1), None));
    assert!(setup.video_targeted.contains(&1) && !setup.audio_targeted.contains(&1));

    let mut b = demo();
    assert!(b.apply_targeting_setup(&setup));
    assert_eq!(b.targeting_setup(), Some(setup), "the same places");
}

#[test]
fn a_sequence_the_user_already_set_up_keeps_its_own() {
    let mut s = demo();
    s.execute("timeline.setTargeting", json!({"track": "V2", "sourcePatch": true})).unwrap();
    let own = s.targeting();
    assert!(!s.apply_targeting_setup(&TargetingSetup { video_dest: Some(0), ..Default::default() }));
    assert_eq!(s.targeting(), own);
}

#[test]
fn a_setup_naming_tracks_the_sequence_does_not_have_is_brought_into_it() {
    let mut s = demo();
    let seq = s.active_sequence().unwrap();
    let (first_video, video_count) = (seq.video_tracks[0].id, seq.video_tracks.len());
    let setup =
        TargetingSetup { video_dest: Some(video_count + 5), audio_dest: None, video_targeted: vec![0, video_count + 5], audio_targeted: vec![usize::MAX] };
    assert!(s.apply_targeting_setup(&setup));
    let tg = s.targeting();
    assert_eq!(tg.video_dest, Some(first_video), "a patch to a missing track goes to the first one");
    assert_eq!(tg.audio_dest, None, "an unpatched source stays unpatched");
    assert_eq!(tg.targeted, vec![first_video], "places with no track are left out");
}

#[test]
fn a_patch_to_a_track_that_undo_took_away_is_not_kept_as_unpatched() {
    let mut s = demo();
    let before = s.active_sequence().unwrap().video_tracks.len();
    s.execute("sequence.addTracks", json!({"video": 1, "audio": 0})).unwrap();
    let added = s.active_sequence().unwrap().video_tracks[before].id;
    s.execute("timeline.setTargeting", json!({"track": added.0, "sourcePatch": true})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().video_tracks.iter().all(|t| t.id != added), "premise: the track is gone");
    assert_eq!(s.targeting_setup().unwrap().video_dest, Some(0));
}

#[test]
fn a_sequence_without_video_or_audio_tracks_neither_takes_nor_gives_a_setup() {
    let setup = TargetingSetup { video_dest: Some(0), audio_dest: Some(0), video_targeted: vec![0], audio_targeted: vec![0] };
    for tracks in [json!({"video": 0, "audio": 0}), json!({"audio": 0}), json!({"video": 0})] {
        let mut s = demo();
        s.execute("file.newSequence", tracks.clone()).unwrap();
        assert!(!s.apply_targeting_setup(&setup), "{tracks}");
        // so a track added now is patched and targeted as on any sequence nobody set up
        s.execute("sequence.addTracks", json!({"video": 1, "audio": 1})).unwrap();
        let seq = s.active_sequence().unwrap();
        assert!(seq.all_tracks().all(|t| s.targeting().targeted.contains(&t.id)), "{tracks}");
    }
    // a switch there says nothing about the kind the sequence lacks
    let mut s = demo();
    s.execute("file.newSequence", json!({"video": 0})).unwrap();
    s.execute("timeline.setTargeting", json!({"track": "A1", "targeted": false})).unwrap();
    assert_eq!(s.targeting_setup(), None);
}
