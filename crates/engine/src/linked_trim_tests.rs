//! Trimming and rate-stretching one side of a linked clip (#3300): `"linked": false` (Alt held
//! in the Timeline) edits only the given clip, while the default still edits its partners too.

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

fn linked_pair() -> (Session, ClipId, ClipId) {
    linked_pair_at(json!({"name": "Linked trim", "video": 1, "audio": 1}))
}

/// [`linked_pair`] in a sequence made with `settings`.
fn linked_pair_at(settings: serde_json::Value) -> (Session, ClipId, ClipId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", settings).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    s.execute("timeline.place", json!({"item": item.0, "frame": 0, "duration": s.sequence_rate().tick_of(48).0})).unwrap();
    let q = s.active_sequence().unwrap();
    let (video, sound) = (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id);
    assert!(q.find_item(video).unwrap().1.link.is_some(), "the pair is linked");
    (s, video, sound)
}

fn state(s: &Session, id: ClipId) -> (Tick, Tick, Tick) {
    let (_, it) = s.active_sequence().unwrap().find_item(id).unwrap();
    (it.start, it.duration, it.source_in)
}

#[test]
fn unlinked_trim_leaves_the_partner_alone() {
    for mode in ["regular", "ripple"] {
        for edge in ["in", "out"] {
            let (mut s, video, sound) = linked_pair();
            let (before_v, before_a) = (state(&s, video), state(&s, sound));
            let delta = if edge == "in" { 10 } else { -10 };
            s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "mode": mode, "deltaFrames": delta, "linked": false})).unwrap();
            assert_eq!(state(&s, video).1, before_v.1 - s.sequence_rate().tick_of(10), "{mode} {edge}: the video is trimmed");
            assert_eq!(state(&s, sound), before_a, "{mode} {edge}: the linked audio keeps its range");
            assert!(s.state.linked_selection, "the global toggle stays on");

            // without the flag, the partner follows as before
            let (mut s, video, sound) = linked_pair();
            s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "mode": mode, "deltaFrames": delta})).unwrap();
            assert_eq!(state(&s, video).1, before_v.1 - s.sequence_rate().tick_of(10));
            assert_eq!(state(&s, sound).1, before_a.1 - s.sequence_rate().tick_of(10), "{mode} {edge}: the linked audio follows");
        }
    }
}

#[test]
fn unlinked_rate_stretch_leaves_the_partner_alone() {
    let (mut s, video, sound) = linked_pair();
    let (before_v, before_a) = (state(&s, video), state(&s, sound));
    s.execute("timeline.rateStretch", json!({"clip": video.0, "edge": "out", "deltaFrames": 12, "linked": false})).unwrap();
    assert_eq!(state(&s, video).1, before_v.1 + s.sequence_rate().tick_of(12));
    assert_eq!(state(&s, sound), before_a, "the linked audio keeps its range");

    let (mut s, video, sound) = linked_pair();
    s.execute("timeline.rateStretch", json!({"clip": video.0, "edge": "out", "deltaFrames": 12})).unwrap();
    assert_eq!(state(&s, video).1, before_v.1 + s.sequence_rate().tick_of(12));
    assert_eq!(state(&s, sound).1, before_a.1 + s.sequence_rate().tick_of(12), "the linked audio follows");
}

/// A linked rate stretch by part of a frame (a tick delta from a script, from the picture or from its sound) moves the
/// picture's edge by whole frames, and the sound's edge by the same amount, also at a rate whose frame is no whole
/// number of ticks (13 fps), where a stretch of whole frames lands on a frame too; the sound alone keeps the exact delta.
#[test]
fn a_linked_rate_stretch_between_two_frames_keeps_the_picture_on_frames() {
    // each case: (stretched from the sound, a stretch of whole frames)
    let cases = [(false, false), (true, false), (false, true)];
    for fps in [23.976, 13.0] {
        for edge in ["in", "out"] {
            for (from_sound, whole) in cases {
                let (mut s, video, sound) = linked_pair_at(json!({"name": "Linked trim", "video": 1, "audio": 1, "fps": fps}));
                let rate = s.sequence_rate();
                // the In edge shortens the pair (it starts the sequence), the Out edge lengthens it
                let delta = if whole { rate.tick_of(13) } else { rate.tick_of(10) + Tick(rate.frame_duration().0 / 3) };
                let (v0, a0) = (state(&s, video), state(&s, sound));
                let clip = if from_sound { sound } else { video };
                s.execute("timeline.rateStretch", json!({"clip": clip.0, "edge": edge, "delta": delta.0})).unwrap();
                let from = if from_sound { "sound" } else { "picture" };
                let what = format!("{fps} fps, {edge} edge from the {from}, whole frames {whole}");
                let (v, a) = (state(&s, video), state(&s, sound));
                assert_ne!(v.1, v0.1, "{what}: the picture is stretched");
                assert_eq!((rate.snap(v.0), rate.snap(v.0 + v.1)), (v.0, v.0 + v.1), "{what}: the picture stays on frames");
                let moved = |x: (Tick, Tick, Tick), y: (Tick, Tick, Tick)| (x.0 - y.0, (x.0 + x.1) - (y.0 + y.1));
                assert_eq!(moved(a, a0), moved(v, v0), "{what}: the sound moves with the picture");
            }
        }
    }
    let (mut s, _, sound) = linked_pair();
    let part = Tick(s.sequence_rate().frame_duration().0 / 3);
    let before = state(&s, sound);
    s.execute("timeline.rateStretch", json!({"clip": sound.0, "edge": "out", "delta": part.0, "linked": false})).unwrap();
    assert_eq!(state(&s, sound).1, before.1 + part, "the sound alone stretches by part of a frame");
}

/// A sound trimmed apart from its picture (Alt) by part of a frame can stop a linked rate stretch at its one-frame
/// minimum, between two frames: the pair stops on the frame inside that limit, so the picture ends on a frame and the
/// sound keeps its offset from it.
#[test]
fn a_linked_rate_stretch_held_by_a_split_sound_stops_the_picture_on_a_frame() {
    let (mut s, video, sound) = linked_pair();
    let rate = s.sequence_rate();
    let part = Tick(rate.frame_duration().0 / 3);
    s.execute("timeline.trim", json!({"clip": sound.0, "edge": "out", "mode": "regular", "delta": -part.0, "linked": false})).unwrap();
    let end = |s: &Session, id: ClipId| state(s, id).0 + state(s, id).1;
    let offset = end(&s, video) - end(&s, sound);
    assert_ne!(rate.snap(end(&s, sound)), end(&s, sound), "premise: the sound ends between two frames");
    s.execute("timeline.rateStretch", json!({"clip": video.0, "edge": "out", "delta": -rate.tick_of(1000).0})).unwrap();
    let v = state(&s, video);
    assert!(v.1 < rate.tick_of(48), "the pair is squeezed");
    assert_eq!(rate.snap(v.0 + v.1), v.0 + v.1, "the picture ends on a frame");
    assert_eq!(end(&s, video) - end(&s, sound), offset, "the sound keeps its offset from the picture");
    assert!(state(&s, sound).1 >= rate.frame_duration(), "the sound keeps at least a frame");
}

/// Two pictures linked to each other (a picture-only selection linked) take one delta in a rate stretch, and at a rate
/// whose frame is no whole number of ticks (13 fps) a delta that puts one picture's edge on a frame can put the other's
/// a tick before one: the stretch stops at the frame where both pictures' edges are on frames.
#[test]
fn a_rate_stretch_of_two_linked_pictures_keeps_both_on_frames() {
    for (first, second) in [(55, 48), (48, 55)] {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("file.newSequence", json!({"name": "Two pictures", "video": 2, "audio": 1, "fps": 13.0})).unwrap();
        let rate = s.sequence_rate();
        let item = s.project.items.values().find(|i| i.has_video() && !i.has_audio() && i.as_media().is_some()).unwrap().id;
        let place = |s: &mut Session, track: &str, frames: i64| {
            s.execute("timeline.place", json!({"item": item.0, "track": track, "frame": 0, "duration": rate.tick_of(frames).0})).unwrap()["clips"][0]
                .as_u64()
                .map(ClipId)
                .unwrap()
        };
        let (a, b) = (place(&mut s, "V1", first), place(&mut s, "V2", second));
        s.execute("clip.link", json!({"clips": [a.0, b.0]})).unwrap();
        let delta = rate.tick_of(10) + Tick(rate.frame_duration().0 / 3);
        let (a0, b0) = (state(&s, a), state(&s, b));
        s.execute("timeline.rateStretch", json!({"clip": a.0, "edge": "out", "delta": delta.0})).unwrap();
        let what = format!("{first} and {second} frames");
        let (a1, b1) = (state(&s, a), state(&s, b));
        assert!(a1.1 > a0.1 && a1.1 - a0.1 <= delta, "{what}: the pictures are stretched, by no more than asked");
        assert_eq!(b1.1 - b0.1, a1.1 - a0.1, "{what}: both pictures take one delta");
        for (x, name) in [(a1, "first"), (b1, "second")] {
            assert_eq!(rate.snap(x.0 + x.1), x.0 + x.1, "{what}: the {name} picture ends on a frame");
        }
    }
}
