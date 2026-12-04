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

#[test]
fn mixed_items_wait_for_the_matching_stream_before_creating_a_new_track() {
    for new_video in [true, false] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"video": if new_video {1} else {2}, "audio": if new_video {2} else {1}})).unwrap();
        let mut items = Vec::new();
        for (name, video) in [("first", !new_video), ("second", new_video)] {
            s.execute("file.newOfflineFile", json!({"name": name, "video": video, "audio": !video, "seconds": 2})).unwrap();
            items.push(s.project.items.values().find(|i| i.name == name).unwrap().id.0);
        }
        let before = s.project.clone();
        let history = s.history.undo.len();
        let p = if new_video {
            json!({"items": items, "track": "new", "audioTrack": "A2", "time": 0})
        } else {
            json!({"items": items, "track": "V2", "audioTrack": "new", "time": 0})
        };
        s.execute("timeline.place", p).unwrap();
        let q = s.active_sequence().unwrap();
        assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (2, 2));
        let mut clips: Vec<_> = q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| &t.items).collect();
        clips.sort_by_key(|c| c.start);
        assert_eq!(clips.len(), 2);
        assert_eq!((clips[0].name.as_str(), clips[1].name.as_str()), ("first", "second"));
        assert_eq!(clips[0].end(), clips[1].start);
        assert_eq!(s.history.undo.len(), history + 1);
        s.undo();
        assert_eq!(s.project, before);
    }
}

#[test]
fn mixed_batch_can_use_default_audio_after_creating_its_video_track() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
    let mut items = Vec::new();
    for (name, video) in [("Picture", true), ("Sound", false)] {
        s.execute("file.newOfflineFile", json!({"name": name, "video": video, "audio": !video, "seconds": 2})).unwrap();
        items.push(s.project.items.values().find(|i| i.name == name).unwrap().id.0);
    }
    s.execute("timeline.place", json!({"items": items, "track": "new", "time": 0})).unwrap();
    let sequence = s.active_sequence().unwrap();
    assert_eq!(sequence.video_tracks.len(), 2);
    assert_eq!(sequence.video_tracks[1].items[0].end(), sequence.audio_tracks[0].items[0].start);
}

#[test]
fn expanded_sequence_batch_preview_ends_where_the_last_copied_clip_ends() {
    use filmcraft_time::Tick;

    let (mut s, items) = three();
    let dest = s.state.active_sequence.unwrap();
    s.execute("file.newSequence", json!({"name": "Source with a caption tail"})).unwrap();
    let source = s.state.active_sequence.unwrap();
    let picture_end = s.sequence_rate().snap_nearest(Tick::from_seconds_f64(2.0));
    s.execute("timeline.place", json!({"item": items[0].0, "duration": picture_end.0, "time": 0})).unwrap();
    s.execute("captions.add", json!({"text": "Caption tail", "seconds": 5, "durationSeconds": 3})).unwrap();
    s.state.active_sequence = Some(dest);
    s.state.sequences_as_clips = true;
    let item = s.project.item(source).unwrap();
    let end = s.project_drop_end(item, Tick::ZERO, true, true);
    assert!(item.duration() > picture_end, "the caption extends past the source picture");
    assert_eq!(end, picture_end);
    s.execute("timeline.place", json!({"items": [source.0, items[1].0], "time": 0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items[1].start, end);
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
