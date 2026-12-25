//! #855: a rolling edit on a linked A/V cut must move the sound cut with the picture.

use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;
use crate::rolls::RollLimits;

fn range(s: &Session, c: ClipId) -> (Tick, Tick) {
    s.active_sequence().unwrap().find_item(c).map(|(_, i)| (i.start, i.end())).unwrap()
}

fn source_in(s: &Session, c: ClipId) -> Tick {
    s.active_sequence().unwrap().find_item(c).unwrap().1.source_in
}

/// Two consecutive 48-frame A/V clips (picture on V1, linked sound on A1).
fn two_clips(s: &mut Session) -> [(ClipId, ClipId); 2] {
    in_a_row(s)
}

/// `N` consecutive 48-frame A/V clips (picture on V1, linked sound on A1).
fn in_a_row<const N: usize>(s: &mut Session) -> [(ClipId, ClipId); N] {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Roll", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for n in 0..N {
        s.execute("timeline.place", json!({"item": item.0, "frame": 48 * n, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    std::array::from_fn(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id))
}

/// Trims the Out of the sound `clip` alone (Alt held) a tenth of a frame earlier, so its end stands between two frames.
fn sound_out_between_frames(s: &mut Session, clip: ClipId) {
    let tenth = s.sequence_rate().frame_duration().0 / 10;
    s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "mode": "regular", "delta": -tenth, "linked": false})).unwrap();
}

/// #855: rolling the V1 cut +12 frames used to leave A1, so export played the second clip's audio
/// under the first clip's picture.
#[test]
fn roll_moves_linked_audio_cut() {
    let mut s = Session::default();
    let [(v0, a0), (v1, a1)] = two_clips(&mut s);
    assert!(s.state.linked_selection);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": 12})).unwrap();
    assert_eq!(r["linked"], json!(true), "{r}");
    assert_eq!(r["pairs"], json!(2), "{r}");
    assert_eq!(range(&s, v0), (f(0), f(60)));
    assert_eq!(range(&s, v1), (f(60), f(96)));
    assert_eq!(range(&s, a0), (f(0), f(60)), "linked sound must roll with the picture");
    assert_eq!(range(&s, a1), (f(60), f(96)));
}

/// The delta the Timeline previews while a cut is rolled is the one `timeline.roll` applies on
/// release: rolled far to the left, the cut stops where the right clip's media starts, 12 frames
/// before its In point.
#[test]
fn roll_delta_stops_at_the_start_of_the_media() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Roll", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for (frame, source_in) in [(0, 48), (48, 12)] {
        s.execute("timeline.place", json!({"item": item.0, "frame": frame, "sourceIn": f(source_in).0, "duration": f(48).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let (left, right) = (q.video_tracks[0].items[0].id, q.video_tracks[0].items[1].id);
    let far = Tick(-3600 * filmcraft_time::TICKS_PER_SECOND);
    let shown = crate::commands::roll_delta(&s, left, right, far).unwrap();
    assert_eq!(shown, -f(12), "clamped to the media before the right clip's In point");
    assert_eq!(crate::commands::roll_delta(&s, left, right, -f(5)).unwrap(), -f(5), "a roll within the media is not clamped");
    let r = s.execute("timeline.roll", json!({"left": left.0, "right": right.0, "delta": far.0})).unwrap();
    assert_eq!(r["delta"], json!(shown.0), "the preview and the roll agree");
    assert_eq!(range(&s, right), (f(36), f(96)));
}

/// A clip whose Out point is past the end of its media (the file became shorter) cannot roll by
/// a small amount: `edit::roll` would move its cut the other way. The roll moves nothing, and the
/// preview and the roll both report 0.
#[test]
fn roll_delta_is_zero_when_a_clip_cannot_roll_by_the_asked_amount() {
    let mut s = Session::default();
    let [(v0, _), (v1, a1)] = two_clips(&mut s);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let item = s.active_sequence().unwrap().find_item(v0).unwrap().1.item;
    match std::sync::Arc::make_mut(&mut s.project).items.get_mut(&item).map(|i| &mut i.kind) {
        Some(filmcraft_project::ItemKind::Media(m)) => m.info.duration = f(94),
        other => panic!("not media: {other:?}"),
    }
    for asked in [f(1), -f(1)] {
        assert_eq!(crate::commands::roll_delta(&s, v0, v1, asked).unwrap(), Tick::ZERO, "{asked:?}");
        let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "delta": asked.0})).unwrap();
        assert_eq!(r["delta"], json!(0), "{r}");
        assert_eq!(range(&s, v1), (f(48), f(96)), "the cut stays where it was");
        assert_eq!(range(&s, a1), (f(48), f(96)));
    }
    assert_eq!(crate::commands::roll_delta(&s, v0, v1, -f(5)).unwrap(), -f(5), "a roll back into the media applies");
    let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "delta": (-f(5)).0})).unwrap();
    assert_eq!(r["delta"], json!((-f(5)).0), "{r}");
    assert_eq!(range(&s, v1), (f(43), f(96)));
    assert_eq!(range(&s, a1), (f(43), f(96)));
}

/// One [`RollLimits`] answers for every cut of a sequence: the cuts that roll with each, and how far they can go.
#[test]
fn roll_limits_answer_for_every_cut_of_a_sequence() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Many cuts", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for n in 0..5 {
        s.execute("timeline.place", json!({"item": item.0, "frame": 24 * n, "sourceIn": rate.tick_of(24).0, "duration": rate.tick_of(24).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let cuts: Vec<(ClipId, ClipId)> = q.audio_tracks[0].items.windows(2).map(|w| (w[0].id, w[1].id)).collect();
    assert_eq!(cuts.len(), 4);
    let far = Tick(3600 * filmcraft_time::TICKS_PER_SECOND);
    for follow in [true, false] {
        let limits = RollLimits::new(q, follow);
        for &(left, right) in &cuts {
            let pairs = crate::commands::linked_roll_pairs(q, left, right, follow);
            assert_eq!((pairs.len() > 1, &limits.cuts(left, right)), (follow, &pairs), "the cuts that roll with this one");
            for toward in [-far, far] {
                let delta = limits.delta(&s, left, right, toward).unwrap();
                assert!(delta != Tick::ZERO && delta.abs() < far.abs(), "the cut has room to roll, and a limit: {delta:?}");
            }
        }
    }
}

/// Linked selection off (or unlinked clips) rolls only the given pair and says so.
#[test]
fn roll_without_linked_selection_leaves_audio() {
    let mut s = Session::default();
    let [(v0, a0), (v1, a1)] = two_clips(&mut s);
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": 12})).unwrap();
    assert_eq!(r["linked"], json!(false), "{r}: clips were not followed as a linked pair");
    assert_eq!(range(&s, v0), (f(0), f(60)));
    assert_eq!(range(&s, v1), (f(60), f(96)));
    assert_eq!(range(&s, a0), (f(0), f(48)), "unlinked A1 cut stays");
    assert_eq!(range(&s, a1), (f(48), f(96)));
}

/// #526/#558: reversed linked clips still keep the media on the unmoved timeline edges.
#[test]
fn roll_linked_reversed_clips_keeps_media_mapping() {
    let mut s = Session::default();
    let [(v0, a0), (v1, a1)] = two_clips(&mut s);
    s.execute("timeline.select", json!({"clips": [v0.0, a0.0, v1.0, a1.0]})).unwrap();
    s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let left_in = source_in(&s, v0);
    let right_in = source_in(&s, v1);
    s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": 12})).unwrap();
    assert_eq!(range(&s, v0), (f(0), f(60)));
    assert_eq!(range(&s, a0), (f(0), f(60)));
    assert_eq!(range(&s, v1), (f(60), f(96)));
    assert_eq!(range(&s, a1), (f(60), f(96)));
    // reversed left: source_in moves so the clip's In still shows the same media
    assert_eq!(source_in(&s, v0), left_in - f(12));
    assert_eq!(source_in(&s, a0), left_in - f(12));
    // reversed right: source_in stays so the clip's Out still shows the same media
    assert_eq!(source_in(&s, v1), right_in);
    assert_eq!(source_in(&s, a1), right_in);
}

/// A linked roll to its limit stops on a frame: with the sound's Out a tenth of a frame short of the picture's, the
/// sound's limit stands between two frames, and the roll stops on the frame inside it, the sound's cut on the picture's.
#[test]
fn a_linked_roll_to_its_limit_keeps_the_picture_on_frames() {
    for frames in [300, -300] {
        let mut s = Session::default();
        let [(v0, _), (v1, a1)] = two_clips(&mut s);
        sound_out_between_frames(&mut s, a1);
        let rate = s.sequence_rate();
        let frame = rate.frame_duration();
        let before = source_in(&s, v1);
        let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": frames})).unwrap();
        assert_eq!(r["pairs"], json!(2), "{r}");
        let delta = Tick(r["delta"].as_i64().unwrap());
        assert!(delta != Tick::ZERO, "{frames}: the cut has room to roll: {r}");
        assert_eq!(delta.0 % frame.0, 0, "{frames}: the roll moves whole frames: {r}");
        let cut = range(&s, v1).0;
        assert_eq!(rate.snap(cut), cut, "{frames}: the picture's cut stays on a frame");
        assert_eq!(range(&s, v0).1, cut, "{frames}: the left picture ends on the cut");
        assert_eq!(range(&s, a1).0, cut, "{frames}: the sound's cut stays on the picture's");
        assert_eq!(source_in(&s, v1) - before, delta, "{frames}: the right picture's In moves with the cut");
    }
}

/// A roll asked between two frames (a tick delta through the control protocol) moves a picture's cut by whole frames,
/// its linked sound with it, and the Timeline's preview agrees. A roll of sound alone keeps the delta asked, so a
/// sound cut can still stand between two frames.
#[test]
fn a_roll_between_two_frames_keeps_the_picture_on_frames() {
    let half = |s: &Session| Tick(s.sequence_rate().frame_duration().0 / 2);
    for sign in [1, -1] {
        let mut s = Session::default();
        let [(v0, a0), (v1, a1)] = two_clips(&mut s);
        let rate = s.sequence_rate();
        let frame = rate.frame_duration();
        let asked = Tick(sign * (rate.tick_of(3) + half(&s)).0);
        let shown = crate::commands::roll_delta(&s, v0, v1, asked).unwrap();
        let r = s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "delta": asked.0})).unwrap();
        assert_eq!(r["delta"], json!(shown.0), "{asked:?}: the preview and the roll agree");
        let delta = Tick(r["delta"].as_i64().unwrap());
        assert!(delta != Tick::ZERO && delta.abs() < asked.abs(), "{asked:?}: the roll stops on the frame before the delta: {r}");
        assert_eq!(delta.0 % frame.0, 0, "{asked:?}: the roll moves whole frames: {r}");
        let cut = range(&s, v1).0;
        assert_eq!(rate.snap(cut), cut, "{asked:?}: the picture's cut stays on a frame");
        assert_eq!((range(&s, v0).1, range(&s, a0).1, range(&s, a1).0), (cut, cut, cut), "{asked:?}: the sound's cut rolls with the picture's");
    }
    let mut s = Session::default();
    let [(v0, a0), (v1, a1)] = two_clips(&mut s);
    let (cut, half) = (range(&s, v1).0, half(&s));
    let r = s.execute("timeline.roll", json!({"left": a0.0, "right": a1.0, "delta": half.0, "followLinks": false})).unwrap();
    assert_eq!(r["delta"], json!(half.0), "{r}: sound alone rolls by the delta asked");
    assert_eq!(range(&s, a1).0, cut + half, "the sound's cut stands between two frames");
    assert_eq!((range(&s, v0).1, range(&s, v1).0), (cut, cut), "the picture's cut stays");
}

/// A linked slide stopped by a gap under one frame after its sound (the sound's Out trimmed apart with Alt) does not
/// move the picture by that gap: the slide moves whole frames, the sound with the picture, and the neighbours' cuts
/// stay on the grid.
#[test]
fn a_linked_slide_moves_the_picture_by_whole_frames() {
    for frames in [30, -30] {
        let mut s = Session::default();
        let [(v0, _), (v1, a1), (v2, _)] = in_a_row(&mut s);
        sound_out_between_frames(&mut s, a1);
        let rate = s.sequence_rate();
        let frame = rate.frame_duration();
        let (video, sound) = (range(&s, v1).0, range(&s, a1).0);
        s.execute("timeline.slide", json!({"clip": v1.0, "deltaFrames": frames})).unwrap();
        let moved = range(&s, v1).0 - video;
        assert_eq!(moved.0 % frame.0, 0, "{frames}: the picture slides by whole frames: {moved:?}");
        assert_eq!(range(&s, a1).0 - sound, moved, "{frames}: the sound slides with the picture");
        for edge in [range(&s, v0).1, range(&s, v1).0, range(&s, v1).1, range(&s, v2).0] {
            assert_eq!(rate.snap(edge), edge, "{frames}: every picture cut stays on a frame");
        }
    }
}

/// A slide asked between two frames (a tick delta through the control protocol) moves the picture by whole frames,
/// its linked sound with it.
#[test]
fn a_slide_between_two_frames_keeps_the_picture_on_frames() {
    for sign in [1, -1] {
        let mut s = Session::default();
        let [(v0, _), (v1, a1), (v2, _)] = in_a_row(&mut s);
        let rate = s.sequence_rate();
        let frame = rate.frame_duration();
        let asked = Tick(sign * (rate.tick_of(3).0 + frame.0 / 2));
        let (video, sound) = (range(&s, v1).0, range(&s, a1).0);
        s.execute("timeline.slide", json!({"clip": v1.0, "delta": asked.0})).unwrap();
        let moved = range(&s, v1).0 - video;
        assert!(moved != Tick::ZERO && moved.abs() < asked.abs(), "{asked:?}: the slide stops on the frame before the delta: {moved:?}");
        assert_eq!(moved.0 % frame.0, 0, "{asked:?}: the picture slides by whole frames: {moved:?}");
        assert_eq!(range(&s, a1).0 - sound, moved, "{asked:?}: the sound slides with the picture");
        for edge in [range(&s, v0).1, range(&s, v1).0, range(&s, v1).1, range(&s, v2).0] {
            assert_eq!(rate.snap(edge), edge, "{asked:?}: every picture cut stays on a frame");
        }
    }
}

/// 23 fps: a rate whose frames are not whole ticks (one frame length rounded to ticks, added to a frame, can end a
/// tick short of the next frame or past it).
fn at_23_fps() -> filmcraft_time::FrameRate {
    filmcraft_time::FrameRate::new(23, 1)
}

/// Three consecutive 23-frame A/V clips (picture on V1, linked sound on A1) in a 23 fps sequence.
fn three_at_23_fps(s: &mut Session) -> [(ClipId, ClipId); 3] {
    let rate = at_23_fps();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Roll", "video": 1, "audio": 1})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = rate;
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for n in 0..3 {
        s.execute("timeline.place", json!({"item": item.0, "frame": 23 * n, "sourceIn": rate.tick_of(23).0, "duration": rate.tick_of(23).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    std::array::from_fn(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id))
}

/// At a rate whose frames are not whole ticks (23 fps), a roll or slide of a picture by whole frames lands its cut on
/// the frame asked for, counted from where the cut stands: a frame length rounded to ticks, added to a frame, can end
/// one tick short of the next frame or past it.
#[test]
fn rolls_and_slides_land_on_frames_at_a_rate_whose_frames_are_not_whole_ticks() {
    let rate = at_23_fps();
    let three = three_at_23_fps;
    // the picture at the sequence start slides one frame later
    let mut s = Session::default();
    let [(v0, _), ..] = three(&mut s);
    s.execute("timeline.slide", json!({"clip": v0.0, "deltaFrames": 1})).unwrap();
    assert_eq!(range(&s, v0).0, rate.tick_of(1), "the picture at the start slides onto frame 1");
    for frames in [1, -1] {
        let mut s = Session::default();
        let [_, (v1, a1), _] = three(&mut s);
        s.execute("timeline.slide", json!({"clip": v1.0, "deltaFrames": frames})).unwrap();
        assert_eq!(range(&s, v1).0, rate.tick_of(23 + frames), "{frames}: the picture slides onto the frame asked for");
        assert_eq!(range(&s, a1).0, range(&s, v1).0, "{frames}: the sound slides with it");
        let mut s = Session::default();
        let [(v0, _), (v1, a1), _] = three(&mut s);
        s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": frames})).unwrap();
        assert_eq!(range(&s, v1).0, rate.tick_of(23 + frames), "{frames}: the cut rolls onto the frame asked for");
        assert_eq!(range(&s, a1).0, range(&s, v1).0, "{frames}: the sound's cut rolls with it");
    }
    // one frame later, then one frame back: at 23 fps frame 24 is a tick further from frame 23 than one frame length
    // rounded to ticks, and a request in frames still goes back to frame 23 (it applied nothing before)
    let there_and_back: [(&str, fn(&mut Session, ClipId, ClipId, i64)); 3] = [
        ("slide", |s, _, v1, f| {
            s.execute("timeline.slide", json!({"clip": v1.0, "deltaFrames": f})).unwrap();
        }),
        ("roll", |s, v0, v1, f| {
            s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": f})).unwrap();
        }),
        ("slide key", |s, _, v1, f| {
            s.state.selection = vec![v1];
            s.execute(if f > 0 { "timeline.slideRight" } else { "timeline.slideLeft" }, json!({})).unwrap();
        }),
    ];
    for (edit, run) in there_and_back {
        let mut s = Session::default();
        let [(v0, _), (v1, a1), _] = three(&mut s);
        run(&mut s, v0, v1, 1);
        assert_eq!(range(&s, v1).0, rate.tick_of(24), "{edit}: one frame later lands on frame 24");
        run(&mut s, v0, v1, -1);
        assert_eq!(range(&s, v1).0, rate.tick_of(23), "{edit}: one frame back lands on frame 23 again");
        assert_eq!(range(&s, a1).0, range(&s, v1).0, "{edit}: the sound stays with the picture");
    }
}

/// At 23 fps a picture whose two edges are not a whole number of seconds apart slides with both edges on frames: one
/// delta in ticks that lands its start on the frame asked for can end it a tick off a frame, and the cut after it
/// with it. Its linked sound keeps both cuts with the picture's.
#[test]
fn a_slide_at_a_rate_whose_frames_are_not_whole_ticks_keeps_both_picture_edges_on_frames() {
    let rate = at_23_fps();
    for frames in [1, -1, 5, -5] {
        let mut s = Session::default();
        let [(v0, a0), (v1, a1), (v2, a2)] = three_at_23_fps(&mut s);
        // the middle picture from frame 24 to frame 46: 22 frames, not a whole second
        s.execute("timeline.roll", json!({"left": v0.0, "right": v1.0, "deltaFrames": 1})).unwrap();
        let (start, end) = range(&s, v1);
        assert_eq!((start, end), (rate.tick_of(24), rate.tick_of(46)), "the middle picture spans frames 24 to 46");
        s.execute("timeline.slide", json!({"clip": v1.0, "deltaFrames": frames})).unwrap();
        assert_eq!(range(&s, v1).0, rate.tick_of(24 + frames), "{frames}: the picture's start lands on the frame asked for");
        assert_eq!(range(&s, v1).1, rate.tick_of(46 + frames), "{frames}: the picture's end lands on a frame, as many frames on");
        for edge in [range(&s, v0).1, range(&s, v2).0] {
            assert_eq!(rate.snap(edge), edge, "{frames}: the neighbours' cuts stay on frames");
        }
        assert_eq!((range(&s, a0).1, range(&s, a1).0), (range(&s, v0).1, range(&s, v1).0), "{frames}: the sound's first cut stays with the picture's");
        assert_eq!((range(&s, a1).1, range(&s, a2).0), (range(&s, v1).1, range(&s, v2).0), "{frames}: the sound's second cut stays with the picture's");
    }
}

/// At 23 fps a slide whose picture end needs a tick past its last frame length, against a limit with no tick to spare,
/// stops on the largest slide that lands both edges on frames, however many frames sooner that is: a picture from
/// frame 20 to frame 22 whose source Out is its media's end slides 1 frame of the 3 asked, as 3 and 2 frames would
/// each end it a tick past the media.
#[test]
fn a_slide_that_cannot_land_its_end_stops_on_the_largest_slide_that_can() {
    let rate = at_23_fps();
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slide"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "video": 1, "audio": 1})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = rate;
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 1, "fps": 23, "video": true, "audio": false})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let media_end = rate.tick_of(23);
    let r = s
        .execute(
            "timeline.place",
            json!({"item": item, "track": "V1", "time": rate.tick_of(20).0, "sourceIn": rate.tick_of(21).0, "duration": rate.tick_of(2).0}),
        )
        .unwrap();
    let v = ClipId(r["clips"][0].as_u64().unwrap());
    // the place gives whole frame lengths: the picture's source Out at the media's end makes it a tick shorter
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(v).unwrap().1.duration = media_end - rate.tick_of(21);
    assert_eq!(range(&s, v), (rate.tick_of(20), rate.tick_of(22)), "the picture spans frames 20 to 22");
    s.execute("timeline.slide", json!({"clip": v.0, "deltaFrames": 3})).unwrap();
    assert_eq!(range(&s, v), (rate.tick_of(21), rate.tick_of(23)), "the picture slides one frame, both edges on frames");
    assert_eq!(source_in(&s, v), rate.tick_of(21), "a slide keeps the media the picture shows");
}
