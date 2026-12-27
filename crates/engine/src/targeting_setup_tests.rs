//! Source patching and track targeting by the tracks' places, so a setup can go to another sequence or project.

use serde_json::json;

use crate::{Session, TargetingSetup};

/// The setup of the open sequence.
fn open_setup(s: &Session) -> Option<TargetingSetup> {
    s.state.active_sequence.and_then(|id| s.targeting_setup(id))
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn a_sequence_nobody_set_up_has_no_setup_to_keep() {
    assert_eq!(open_setup(&demo()), None);
    // nothing open: nothing to keep and nothing to give it to
    let mut empty = Session::default();
    assert_eq!(open_setup(&empty), None);
    assert!(!empty.apply_targeting_setup(&TargetingSetup::default()));
}

#[test]
fn a_setup_goes_to_another_session_by_the_places_of_the_tracks() {
    let mut a = demo();
    a.execute("timeline.setTargeting", json!({"track": "V2", "sourcePatch": true})).unwrap();
    a.execute("timeline.setTargeting", json!({"track": "A1", "sourcePatch": false})).unwrap();
    a.execute("timeline.setTargeting", json!({"track": "A2", "targeted": false})).unwrap();
    let setup = open_setup(&a).expect("the user set it");
    assert_eq!((setup.video_dest, setup.audio_dest), (Some(1), None));
    assert!(!setup.video_untargeted.contains(&1) && setup.audio_untargeted.contains(&1));

    let mut b = demo();
    assert!(b.apply_targeting_setup(&setup));
    assert_eq!(open_setup(&b), Some(setup), "the same places");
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
        TargetingSetup { video_dest: Some(video_count + 5), audio_dest: None, video_untargeted: vec![0, video_count + 5], audio_untargeted: vec![usize::MAX] };
    let others: Vec<_> = seq.all_tracks().map(|t| t.id).filter(|id| *id != first_video).collect();
    assert!(s.apply_targeting_setup(&setup));
    let tg = s.targeting();
    assert_eq!(tg.video_dest, Some(first_video), "a patch to a missing track goes to the first one");
    assert_eq!(tg.audio_dest, None, "an unpatched source stays unpatched");
    assert_eq!(tg.targeted, others, "places with no track are passed over");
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
    assert_eq!(open_setup(&s).unwrap().video_dest, Some(0));
}

#[test]
fn a_sequence_without_video_or_audio_tracks_neither_takes_nor_gives_a_setup() {
    let setup = TargetingSetup { video_dest: Some(0), audio_dest: None, video_untargeted: vec![0], audio_untargeted: vec![0] };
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
    assert_eq!(open_setup(&s), None);
}

/// A setup says which tracks were switched off, so a track it never knew stays targeted, as on any sequence.
#[test]
fn tracks_the_setup_never_knew_are_targeted() {
    let mut small = demo();
    small.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
    small.execute("timeline.setTargeting", json!({"track": "A1", "sourcePatch": false})).unwrap();
    let mut s = demo();
    assert!(s.apply_targeting_setup(&open_setup(&small).unwrap()));
    let seq = s.active_sequence().unwrap();
    assert!(seq.video_tracks.len() > 1 && seq.audio_tracks.len() > 1, "premise: more tracks than the setup saw");
    assert!(seq.all_tracks().all(|t| s.targeting().targeted.contains(&t.id)));
}

/// A setup that gives a sequence what it has anyway leaves it as nobody set it up: a track added later is targeted.
#[test]
fn a_setup_that_changes_nothing_does_not_set_the_sequence_up() {
    let mut a = demo();
    a.execute("timeline.setTargeting", json!({"track": "V1", "sourcePatch": true})).unwrap();
    let mut s = demo();
    s.apply_targeting_setup(&open_setup(&a).unwrap());
    s.execute("sequence.addTracks", json!({"video": 1, "audio": 1})).unwrap();
    let seq = s.active_sequence().unwrap();
    assert!(seq.all_tracks().all(|t| s.targeting().targeted.contains(&t.id)));
}

#[test]
fn a_track_switched_off_in_the_setup_stays_off() {
    let mut small = demo();
    small.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
    small.execute("timeline.setTargeting", json!({"track": "A1", "targeted": false})).unwrap();
    let mut s = demo();
    assert!(s.apply_targeting_setup(&open_setup(&small).unwrap()));
    let seq = s.active_sequence().unwrap();
    let off = seq.audio_tracks[0].id;
    assert!(seq.all_tracks().all(|t| s.targeting().targeted.contains(&t.id) != (t.id == off)));
}
