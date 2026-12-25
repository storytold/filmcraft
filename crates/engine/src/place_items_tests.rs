//! `timeline.place` with `items` and `file.newSequence` with `fromItems`: several items back to
//! back, as one undo step.

use filmcraft_project::ItemId;
use serde_json::json;

use crate::Session;

/// A session on an empty sequence, and the ids of three media items with picture and sound.
fn three() -> (Session, Vec<ItemId>) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let items: Vec<ItemId> = s.project.items.values().filter(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).take(3).collect();
    assert!(items.len() >= 2, "the demo project has media to place");
    s.execute("file.newSequence", json!({"name": "Back to back", "video": 2, "audio": 2})).unwrap();
    (s, items)
}

fn ends(s: &Session) -> Vec<(i64, i64)> {
    let q = s.active_sequence().unwrap();
    q.video_tracks[0].items.iter().map(|i| (i.start.0, i.end().0)).collect()
}

/// Dragging several selected items placed them one by one, each one an undo step.
#[test]
fn items_land_back_to_back_in_one_undo_step() {
    let (mut s, items) = three();
    let steps = s.history.undo.len();
    let r = s.execute("timeline.place", json!({"items": items.iter().map(|i| i.0).collect::<Vec<_>>(), "time": 0})).unwrap();
    assert_eq!(r["placed"].as_array().unwrap().len(), items.len());
    let spans = ends(&s);
    assert_eq!(spans.len(), items.len());
    assert_eq!(spans[0].0, 0);
    for w in spans.windows(2) {
        assert_eq!(w[0].1, w[1].0, "each item starts where the one before ends");
    }
    assert_eq!(s.history.undo.len(), steps + 1, "one undo step for all of them");
    assert_eq!(s.history.undo.last().map(|u| u.0.as_str()), Some("Place Clips"));
    s.undo();
    assert!(ends(&s).is_empty(), "one undo takes them all off");
    s.redo();
    assert_eq!(ends(&s), spans);
}

/// One bad item in the list leaves the sequence and the history as they were.
#[test]
fn a_failing_item_places_nothing() {
    let (mut s, items) = three();
    let steps = s.history.undo.len();
    let list = vec![items[0].0, u64::MAX - 1];
    assert!(s.execute("timeline.place", json!({"items": list, "time": 0})).is_err());
    assert!(ends(&s).is_empty());
    assert_eq!(s.history.undo.len(), steps);
}

/// `items` is checked: not a list, empty, mixed with `item`, or with one item's range.
#[test]
fn items_are_checked() {
    let (mut s, items) = three();
    let one = items[0].0;
    for p in [
        json!({"items": one}),
        json!({"items": []}),
        json!({"items": ["x"]}),
        json!({"items": [one], "item": one}),
        json!({"items": [one], "duration": 5}),
        json!({"items": [one], "sourceIn": 5}),
    ] {
        assert!(s.execute("timeline.place", p.clone()).is_err(), "{p}");
    }
    assert!(ends(&s).is_empty());
}

/// A new sequence from several items is one undo step: the sequence and its clips go together.
#[test]
fn new_sequence_from_items_is_one_undo_step() {
    let (mut s, items) = three();
    let steps = s.history.undo.len();
    let sequences = s.project.sequences().count();
    s.execute("file.newSequence", json!({"fromItems": items.iter().map(|i| i.0).collect::<Vec<_>>()})).unwrap();
    assert_eq!(ends(&s).len(), items.len());
    assert_eq!(s.history.undo.len(), steps + 1);
    s.undo();
    assert_eq!(s.project.sequences().count(), sequences);
    assert!(s.execute("file.newSequence", json!({"fromItems": 3})).is_err());
}

/// New Sequence From Clip on a subclip makes the sequence its movie makes: a subclip has no picture
/// or rate of its own, also through a subclip of a subclip. The movie's sequence runs at the rate
/// the movie plays at, which Interpret Footage sets over the file's.
#[test]
fn a_new_sequence_from_a_subclip_takes_the_settings_of_its_movie() {
    let (mut s, media, direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    let file_rate = s.project.item(media).and_then(|i| i.as_media()).unwrap().info.frame_rate();
    let interpreted = filmcraft_time::FrameRate::FPS_30;
    assert!(![file_rate, filmcraft_time::FrameRate::default()].contains(&interpreted), "neither the file's rate nor a subclip's own");
    std::sync::Arc::make_mut(&mut s.project).item_mut(media).and_then(|i| i.as_media_mut()).unwrap().interpret.frame_rate = Some(interpreted);
    let settings = |s: &mut Session, item: ItemId| {
        let r = s.execute("file.newSequence", json!({"fromItem": item.0})).unwrap();
        let st = s.project.sequence(ItemId(r["sequence"].as_u64().unwrap())).unwrap().settings.clone();
        (st.width, st.height, st.frame_rate, st.par, st.sample_rate)
    };
    let movie = settings(&mut s, media);
    assert_eq!(movie.2, s.project.item_rate(media), "the movie's sequence runs at the rate the movie plays at");
    for item in [direct, nested] {
        assert_eq!(settings(&mut s, item), movie, "{item:?}");
    }
}

/// Times at the edge of the number range are refused or placed, never a panic, and a refusal
/// leaves the sequence and the history as they were.
#[test]
fn hostile_times_never_panic_and_leave_nothing_half_placed() {
    let (mut s, items) = three();
    let ids: Vec<u64> = items.iter().map(|i| i.0).collect();
    for t in [i64::MAX, i64::MAX - 5, i64::MIN, -1] {
        let steps = s.history.undo.len();
        let r = s.execute("timeline.place", json!({"items": ids, "time": t}));
        if r.is_err() {
            assert_eq!(s.history.undo.len(), steps, "{t}");
            assert!(ends(&s).is_empty(), "{t}");
        } else {
            assert_eq!(s.history.undo.len(), steps + 1, "{t}");
            s.undo();
        }
    }
    // zero-length and many items: capped, not unbounded
    let many = vec![items[0].0; 10_001];
    assert!(s.execute("timeline.place", json!({"items": many, "time": 0})).is_err());
    assert!(ends(&s).is_empty());
}

/// `"track":"new"` with `items` adds one track, and the whole list goes on it, in one undo step.
#[test]
fn items_on_a_new_track_share_that_one_track() {
    let (mut s, items) = three();
    let tracks = s.active_sequence().unwrap().video_tracks.len();
    let steps = s.history.undo.len();
    let list: Vec<u64> = items.iter().map(|i| i.0).collect();
    s.execute("timeline.place", json!({"items": list, "track": "new", "time": 0})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks.len(), tracks + 1, "one new video track, not one per item");
    assert_eq!(q.video_tracks[tracks].items.len(), items.len());
    assert_eq!(s.history.undo.len(), steps + 1);
    s.undo();
    assert_eq!(s.active_sequence().unwrap().video_tracks.len(), tracks, "undo removes the track too");
}

/// #4916: entries that leave their sound out share the one new video track and add no audio track; a
/// later entry that keeps its sound still gets the new audio track.
#[test]
fn entries_without_sound_leave_the_new_audio_track_to_a_later_one() {
    let (mut s, items) = three();
    let (video, audio) = s.active_sequence().map(|q| (q.video_tracks.len(), q.audio_tracks.len())).unwrap();
    let silent = |i: usize| json!({"item": items[i].0, "audio": false});
    s.execute("timeline.place", json!({"items": [silent(0), silent(1)], "track": "new", "audioTrack": "new", "time": 0})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (video + 1, audio), "one new video track, no audio track");
    assert_eq!(q.video_tracks[video].items.len(), 2);
    assert!(q.audio_tracks.iter().all(|t| t.items.is_empty()));
    s.undo();
    s.execute("timeline.place", json!({"items": [silent(0), items[1].0], "track": "new", "audioTrack": "new", "time": 0})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks.len(), video + 1);
    assert_eq!(q.video_tracks[video].items.len(), 2);
    assert!(q.audio_tracks.len() > audio, "the entry with sound adds the audio track");
    assert!(q.audio_tracks[..audio].iter().all(|t| t.items.is_empty()), "its sound is on the new track");
}

/// With the nest toggle off a sequence edits in as its clips: one with sound only adds no video track
/// (and one with a picture only no audio track), so the clip after it goes on the one new track.
#[test]
fn a_sequence_with_clips_of_one_kind_adds_no_empty_track() {
    for sound in [true, false] {
        let (mut s, items) = three();
        let edited = s.state.active_sequence.unwrap();
        s.execute("file.newSequence", json!({"name": "One kind", "video": 1, "audio": 1})).unwrap();
        let one_kind = s.state.active_sequence.unwrap();
        s.execute("timeline.place", json!({"item": items[0].0, "time": 0, "video": !sound, "audio": sound})).unwrap();
        s.execute("sequence.open", json!({"item": edited.0})).unwrap();
        s.execute("sequence.nestSequences", json!({"on": false})).unwrap();
        let before = s.active_sequence().unwrap().clone();
        let (nv, na) = (before.video_tracks.len(), before.audio_tracks.len());
        let filled = |s: &Session| {
            let q = s.active_sequence().unwrap();
            let counts = |tracks: &[filmcraft_project::Track]| tracks.iter().map(|t| t.items.len()).collect::<Vec<_>>();
            (counts(&q.video_tracks), counts(&q.audio_tracks))
        };
        // a clip with picture and sound after it: one new track of each kind
        s.execute("timeline.place", json!({"items": [one_kind.0, items[1].0], "track": "new", "audioTrack": "new", "time": 0})).unwrap();
        let (own, other) = (vec![0, 0, 2], vec![0, 0, 1]);
        assert_eq!(filled(&s), if sound { (other, own) } else { (own, other) }, "sound {sound}");
        s.undo();
        assert_eq!(*s.active_sequence().unwrap(), before);
        // alone: a new track of its kind only, or none when that kind goes on a track that exists
        s.execute("timeline.place", json!({"item": one_kind.0, "track": "new", "audioTrack": "new", "time": 0})).unwrap();
        let q = s.active_sequence().unwrap();
        assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (nv + usize::from(!sound), na + usize::from(sound)), "sound {sound}");
        s.undo();
        let tracks = if sound { json!({"track": "new", "audioTrack": "A2"}) } else { json!({"track": "V2", "audioTrack": "new"}) };
        let mut p = json!({"item": one_kind.0, "time": 0, "video": true, "audio": true});
        p.as_object_mut().unwrap().extend(tracks.as_object().unwrap().clone());
        // the kind it has must be given a track, as for a clip with one stream
        let unnamed = json!({"item": one_kind.0, (if sound { "track" } else { "audioTrack" }): "new", "time": 0});
        assert!(s.execute("timeline.place", unnamed).is_err(), "sound {sound}");
        assert_eq!(*s.active_sequence().unwrap(), before);
        // also when the kind it has nothing of has no destination of its own
        s.execute("timeline.setTargeting", json!({"track": if sound { "V1" } else { "A1" }, "sourcePatch": false})).unwrap();
        s.execute("timeline.place", p).unwrap();
        assert_eq!(filled(&s), if sound { (vec![0, 0], vec![0, 1]) } else { (vec![0, 1], vec![0, 0]) }, "sound {sound}");
    }
}

/// A list whose clips have nothing for the "new" track asked for is refused when their own kind is
/// given no track: it does not go on the patched track over what is there, as one item does not.
#[test]
fn a_new_track_nothing_goes_on_is_refused_and_not_replaced_by_the_patched_one() {
    let (mut s, _) = three();
    let sound = s.project.items.values().find(|i| i.as_media().is_some() && s.project.source_streams(i.id) == (false, true)).unwrap().id;
    let before = s.active_sequence().unwrap().clone();
    for p in [json!({"items": [sound.0, sound.0], "track": "new", "time": 0}), json!({"item": sound.0, "track": "new", "time": 0})] {
        assert!(s.execute("timeline.place", p.clone()).is_err(), "{p}");
        assert_eq!(*s.active_sequence().unwrap(), before, "{p}");
    }
}

/// A panic inside a group leaves the project, the history and its limit as they were.
#[test]
fn a_panic_in_a_group_rolls_back_and_keeps_the_history_limit() {
    let (mut s, items) = three();
    let (steps, limit) = (s.history.undo.len(), s.history.limit);
    let before = s.project.to_json();
    let one = items[0];
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = s.edit_group::<()>("Boom", |s| {
            s.execute("timeline.place", json!({"item": one.0, "time": 0}))?;
            panic!("inside the group");
        });
    }));
    assert!(outcome.is_err(), "the panic goes on");
    assert_eq!(s.history.limit, limit, "the history is not left unlimited");
    assert_eq!(s.history.undo.len(), steps);
    assert_eq!(s.project.to_json(), before);
}
