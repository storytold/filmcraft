//! `timeline.place` with `items` and `file.newSequence` with `fromItems`: several items back to
//! back, as one undo step.

use filmcraft_project::ItemId;
use filmcraft_time::{FrameRate, Tick};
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

/// #7135: the clip a new sequence is made from goes in from its In mark to its Out mark, as the
/// clips after it do; without marks it goes in whole. A nested sequence keeps to its own marks.
#[test]
fn a_new_sequence_takes_the_marked_part_of_every_clip() {
    let (mut s, items) = three();
    let placed = |s: &Session| -> Vec<(Tick, Tick, Tick)> {
        let q = s.active_sequence().unwrap();
        let tracks = [&q.video_tracks[0].items, &q.audio_tracks[0].items];
        let [v, a] = tracks.map(|t| t.iter().map(|c| (c.start, c.source_in, c.duration)).collect::<Vec<_>>());
        assert_eq!(v, a, "picture and sound cover the same time");
        v
    };
    s.execute("file.newSequence", json!({"fromItem": items[0].0})).unwrap();
    let whole = s.sequence_rate().snap_nearest(s.project.item(items[0]).unwrap().duration());
    assert_eq!(placed(&s), [(Tick::ZERO, Tick::ZERO, whole)]);

    let mut marked = Vec::new();
    for item in &items[..2] {
        let rate = s.project.item_rate(*item);
        let (first, last) = (rate.tick_of(24), rate.tick_of(47));
        s.execute("project.setMarks", json!({"item": item.0, "in": first.0, "out": last.0})).unwrap();
        // the Out mark's own frame belongs to the range
        marked.push((first, last + rate.frame_duration() - first));
    }
    for params in [json!({"fromItem": items[0].0}), json!({"fromItems": [items[0].0, items[1].0]})] {
        s.execute("file.newSequence", params.clone()).unwrap();
        let rate = s.sequence_rate();
        let clips = placed(&s);
        assert_eq!(clips.len(), if params.get("fromItems").is_some() { 2 } else { 1 }, "{params}");
        let mut at = Tick::ZERO;
        for ((start, source_in, duration), (first, length)) in clips.into_iter().zip(&marked) {
            assert_eq!((start, source_in), (at, *first), "{params}");
            assert_eq!(duration, rate.snap_nearest(*length), "{params}");
            assert!(duration < whole, "{params}");
            at = start + duration;
        }
    }

    // a nested sequence goes in from its own In mark to its Out mark
    let nested = s.state.active_sequence.unwrap();
    let rate = s.sequence_rate();
    let (first, last) = (rate.tick_of(6), rate.tick_of(17));
    s.execute("project.setMarks", json!({"item": nested.0, "in": first.0, "out": last.0})).unwrap();
    s.execute("file.newSequence", json!({"fromItem": nested.0})).unwrap();
    assert_ne!(s.state.active_sequence, Some(nested));
    let length = s.sequence_rate().snap_nearest(last + rate.frame_duration() - first);
    assert_eq!(placed(&s), [(Tick::ZERO, first, length)]);
}

/// A still lasts Still Image Default Duration in a new sequence, whether it is the first clip or a later one, also
/// where that is shorter than a frame at the still's own rate.
#[test]
fn a_still_is_as_long_first_in_a_new_sequence_as_after_another_clip() {
    let (mut s, items) = three();
    let (movie, still) = (items[0], items[1]);
    let media = std::sync::Arc::make_mut(&mut s.project).item_mut(still).unwrap().as_media_mut().unwrap();
    media.info.kind = filmcraft_media::MediaKind::Still;
    media.info.audio_streams.clear();
    media.info.video.as_mut().unwrap().frame_rate = FrameRate::new(25, 1);
    s.prefs.timeline.still_image_unit = "frames".into();
    s.prefs.timeline.still_image_duration = 1.0;
    for list in [vec![still.0], vec![movie.0, still.0]] {
        s.execute("file.newSequence", json!({"fromItems": list, "fps": 50})).unwrap();
        let q = s.active_sequence().unwrap();
        let clip = q.video_tracks[0].items.last().unwrap();
        assert_eq!(clip.item, still);
        assert_eq!(clip.duration, FrameRate::new(50, 1).frame_duration(), "{list:?}: one frame of the sequence");
    }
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
