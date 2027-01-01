//! The Slip Monitor's preview (`timeline.slipPreview`, [`crate::slip::preview`]): it shows what
//! `timeline.slip` with the same delta commits, frame for frame, never edits the project, and keeps
//! linked picture and sound in sync at unequal media limits (#529).

use filmcraft_project::TrackItem;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;

fn clip(s: &Session, id: u64) -> TrackItem {
    s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(id)).unwrap().1.clone()
}

/// A 25 fps sequence with `fps` media of `seconds`; returns the session and the media item.
fn session(fps: u32, seconds: u32) -> (Session, u64) {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": seconds, "fps": fps, "video": true, "audio": true})).unwrap();
    (s, r["item"].as_u64().unwrap())
}

fn frame(s: &Session) -> i64 {
    s.sequence_rate().tick_of(1).0
}

/// The #529 split edit: a linked pair at source In 20 frames, 60 long, the picture lengthened by
/// 10 frames on its own, so it has 10 frames of tail handle and the sound 20 (4 s media).
fn split_edit() -> (Session, u64, u64) {
    let (mut s, item) = session(25, 4);
    let fr = frame(&s);
    let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr * 20, "duration": fr * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": v, "edge": "out", "deltaFrames": 10})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    (s, v, a)
}

fn preview(s: &mut Session, clip: u64, frames: i64) -> Value {
    s.execute("timeline.slipPreview", json!({"clip": clip, "deltaFrames": frames})).unwrap()
}

fn source_ins(v: &Value) -> Vec<(u64, i64)> {
    let mut out: Vec<(u64, i64)> = v["clips"].as_array().unwrap().iter().map(|c| (c["clip"].as_u64().unwrap(), c["sourceIn"].as_i64().unwrap())).collect();
    out.sort();
    out
}

#[test]
fn the_preview_is_what_the_slip_commits_for_every_delta() {
    let (mut s, v, a) = split_edit();
    for frames in (-40..=40).step_by(3) {
        for dragged in [v, a] {
            let p = preview(&mut s, dragged, frames);
            s.execute("timeline.slip", json!({"clip": dragged, "deltaFrames": frames})).unwrap();
            let committed = {
                let mut c = vec![(v, clip(&s, v).source_in.0), (a, clip(&s, a).source_in.0)];
                c.sort();
                c
            };
            assert_eq!(source_ins(&p), committed, "slip of {frames} frames dragging {dragged}");
            // the frames shown are the committed clip's first and last
            let pic = clip(&s, v);
            let fd = Tick(frame(&s));
            assert_eq!(p["in"]["mediaTime"].as_i64(), Some(pic.source_time_at(pic.start).0));
            assert_eq!(p["out"]["mediaTime"].as_i64(), Some(pic.source_time_at(pic.end() - fd).0));
            if frames != 0 {
                s.execute("edit.undo", json!({})).unwrap();
            }
        }
    }
}

#[test]
fn linked_picture_and_sound_stop_together_at_the_shorter_handle() {
    let (mut s, v, a) = split_edit();
    let fr = frame(&s);
    // the picture has 10 frames of tail handle: a 30 frame slip later stops both at 10
    let p = preview(&mut s, a, 30);
    assert_eq!(source_ins(&p), vec![(v, fr * 30), (a, fr * 30)]);
    assert_eq!(p["atLimit"], json!(true));
    assert_eq!(p["offsetFrames"], json!(10));
    assert_eq!(p["requested"], json!(fr * 30));
    // the head has 20 frames for both
    let p = preview(&mut s, v, -25);
    assert_eq!(source_ins(&p), vec![(v, 0), (a, 0)]);
    assert_eq!(p["offsetFrames"], json!(-20));
    let p = preview(&mut s, v, 5);
    assert_eq!(p["atLimit"], json!(false));
    assert_eq!(p["offsetFrames"], json!(5));
}

#[test]
fn the_preview_changes_nothing_and_makes_no_undo_step() {
    let (mut s, v, a) = split_edit();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    let revision = s.revision;
    for frames in [-100, -3, 0, 7, 100] {
        preview(&mut s, v, frames);
        preview(&mut s, a, frames);
    }
    assert_eq!(*s.project, *before);
    assert_eq!(s.history.undo.len(), undo);
    assert_eq!(s.revision, revision);
}

#[test]
fn the_neighbours_are_the_touching_clips_and_do_not_move() {
    let (mut s, item) = session(25, 20);
    let fr = frame(&s);
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let place = |s: &mut Session, time: i64, source_in: i64| {
        let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "time": fr * time, "sourceIn": fr * source_in, "duration": fr * 25})).unwrap();
        r["clips"][0].as_u64().unwrap()
    };
    let a = place(&mut s, 0, 100);
    let b = place(&mut s, 25, 200);
    let c = place(&mut s, 50, 300);
    let lone = place(&mut s, 100, 50); // after a gap
    let p0 = preview(&mut s, b, 0);
    for frames in [-30, -1, 1, 30] {
        let p = preview(&mut s, b, frames);
        assert_eq!(p["previous"]["clip"].as_u64(), Some(a));
        assert_eq!(p["next"]["clip"].as_u64(), Some(c));
        // the previous clip's last frame and the next one's first, whatever the slip
        assert_eq!(p["previous"], p0["previous"]);
        assert_eq!(p["next"], p0["next"]);
        assert_eq!(p["previous"]["mediaTime"].as_i64(), Some(fr * (100 + 24)));
        assert_eq!(p["next"]["mediaTime"].as_i64(), Some(fr * 300));
        assert_eq!(p["in"]["mediaTime"].as_i64(), Some(fr * (200 + frames)));
        assert_eq!(p["out"]["mediaTime"].as_i64(), Some(fr * (200 + 24 + frames)));
        // the slipped clip keeps its place and length
        assert_eq!(p["in"]["time"].as_i64(), Some(fr * 25));
        assert_eq!(p["out"]["time"].as_i64(), Some(fr * 49));
    }
    // the first clip has nothing before it, the one after a gap nothing on either side
    assert!(preview(&mut s, a, 5)["previous"].is_null());
    let p = preview(&mut s, lone, 5);
    assert!(p["previous"].is_null() && p["next"].is_null());
    assert!(p["in"].is_object() && p["out"].is_object());
}

#[test]
fn slipping_the_sound_shows_its_linked_picture() {
    let (mut s, v, a) = split_edit();
    let p = preview(&mut s, a, 4);
    assert_eq!(p["clip"].as_u64(), Some(a));
    assert_eq!(p["shown"].as_u64(), Some(v));
    assert_eq!(p["video"], json!(true));
    assert_eq!(p["in"]["video"], json!(true));
}

#[test]
fn sound_only_clips_preview_without_pictures() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Sound", "seconds": 4, "video": false, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = frame(&s);
    let r = s.execute("timeline.place", json!({"item": item, "track": "A1", "time": 0, "sourceIn": fr * 10, "duration": fr * 25})).unwrap();
    let a = r["clips"][0].as_u64().unwrap();
    let p = preview(&mut s, a, 3);
    assert_eq!(p["video"], json!(false));
    assert_eq!(p["in"]["video"], json!(false));
    assert_eq!(p["offsetFrames"], json!(3));
    s.execute("timeline.slip", json!({"clip": a, "deltaFrames": 3})).unwrap();
    assert_eq!(source_ins(&p), vec![(a, clip(&s, a).source_in.0)]);
}

#[test]
fn speed_reverse_and_other_media_rates_show_the_committed_frames() {
    // 30 fps media in a 25 fps sequence, at 200 %, then reversed
    for reverse in [false, true] {
        let (mut s, item) = session(30, 20);
        let fr = frame(&s);
        let r = s
            .execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr * 100, "duration": fr * 50}))
            .unwrap();
        let v = r["clips"][0].as_u64().unwrap();
        s.execute("timeline.select", json!({"clips": [v]})).unwrap();
        s.execute("clip.speedDuration", json!({"speed": 200, "reverse": reverse, "ripple": false})).unwrap();
        for frames in [-7, 0, 13] {
            let p = preview(&mut s, v, frames);
            s.execute("timeline.slip", json!({"clip": v, "deltaFrames": frames})).unwrap();
            let it = clip(&s, v);
            let fd = Tick(fr);
            assert_eq!(p["in"]["mediaTime"].as_i64(), Some(it.source_time_at(it.start).0), "reverse {reverse}, {frames} frames");
            assert_eq!(p["out"]["mediaTime"].as_i64(), Some(it.source_time_at(it.end() - fd).0), "reverse {reverse}, {frames} frames");
            assert_eq!(p["offsetFrames"], json!(frames));
            // the media frame on the media's own 30 fps grid
            let rate30 = filmcraft_time::FrameRate::new(30, 1);
            assert_eq!(p["in"]["mediaFrame"].as_i64(), Some(rate30.frame_at(it.source_time_at(it.start))));
            if frames != 0 {
                s.execute("edit.undo", json!({})).unwrap();
            }
        }
    }
}

#[test]
fn the_source_timecodes_follow_the_slip() {
    let (mut s, v, _) = split_edit();
    // source In frame 20 + 5 = 00:00:01:00; the picture is 70 frames long, so its Out frame is
    // 20 + 69 + 5 = 94 = 00:00:03:19
    let p = preview(&mut s, v, 5);
    assert_eq!(p["in"]["sourceTimecode"], json!("00:00:01:00"));
    assert_eq!(p["out"]["sourceTimecode"], json!("00:00:03:19"));
}

/// A drop-frame source shows its timecode drop-frame: past a minute, the labels skip ;00 and ;01
/// the way the media's own timecode does (#4090).
#[test]
fn a_drop_frame_source_shows_drop_frame_timecodes() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 29.97, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r =
        s.execute("file.newOfflineFile", json!({"name": "DF", "fps": 29.97, "timecode": "00:00:59;28", "seconds": 10, "video": true, "audio": false})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let second = s.sequence_rate().tick_of(30).0;
    let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "audio": false, "time": 0, "sourceIn": 0, "duration": second})).unwrap();
    let clip = r["clips"][0].as_u64().unwrap();
    // media frames 2 and 31: the first frames of the minute's ;02 and of the next second
    let p = preview(&mut s, clip, 2);
    assert_eq!((&p["in"]["mediaFrame"], &p["out"]["mediaFrame"]), (&json!(2), &json!(31)), "the premise: {p}");
    assert_eq!((&p["in"]["sourceTimecode"], &p["out"]["sourceTimecode"]), (&json!("00;01;00;02"), &json!("00;01;01;01")));
}

/// A subclip has no frames or timecode of its own: slipping a clip of one shows the media frames
/// and timecodes a clip of its movie shows at the same media times, also through a subclip of a
/// subclip.
#[test]
fn a_subclip_clip_slips_with_the_frames_and_timecodes_of_its_movie() {
    let (mut s, media, direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    // a start timecode, so a side that leaves it out reads another time
    s.execute("clip.modifyTimecode", json!({"item": media.0, "timecode": "01:00:00:00"})).unwrap();
    let rate = s.project.item_rate(media);
    assert_ne!(rate, filmcraft_time::FrameRate::default(), "the movie carries a rate of its own");
    // the same 20 media frames from frame 30 of each item, each on a track of its own with nothing beside it
    let clips: Vec<u64> = [(media, "V1"), (direct, "V2"), (nested, "V3")]
        .into_iter()
        .map(|(item, track)| {
            let p = json!({"item": item.0, "track": track, "audio": false, "time": 0, "sourceIn": rate.tick_of(30).0, "duration": rate.tick_of(20).0});
            s.execute("timeline.place", p).unwrap()["clips"][0].as_u64().unwrap()
        })
        .collect();
    let shown = |s: &mut Session, clip: u64| {
        let p = preview(s, clip, 5);
        ["in", "out"].map(|side| (p[side]["mediaFrame"].clone(), p[side]["sourceTimecode"].clone()))
    };
    let movie = shown(&mut s, clips[0]);
    for clip in &clips[1..] {
        assert_eq!(shown(&mut s, *clip), movie, "clip {clip}");
    }
}

#[test]
fn hostile_slip_preview_params_are_errors_or_clamped_never_panics() {
    let (mut s, v, a) = split_edit();
    assert!(s.execute("timeline.slipPreview", json!({})).is_err());
    assert!(s.execute("timeline.slipPreview", json!({"clip": 999_999, "delta": 5})).is_err());
    assert!(s.execute("timeline.slipPreview", json!({"clip": "V1", "delta": 5})).is_err());
    let fr = frame(&s);
    for d in [json!({"delta": i64::MAX}), json!({"delta": i64::MIN}), json!({"deltaFrames": i64::MAX}), json!({"deltaFrames": i64::MIN}), json!({"delta": "x"})]
    {
        let mut p = d.clone();
        p["clip"] = json!(v);
        let r = s.execute("timeline.slipPreview", p).unwrap();
        let ins = source_ins(&r);
        // clamped at one end of the media or not moved, in sync
        assert_eq!(ins[0].1, ins[1].1, "{d}");
        assert!([0, fr * 20, fr * 30].contains(&ins[0].1), "{d}: {ins:?}");
    }
    let _ = a;
}

/// Both clips' source Ins, sorted by clip id as [`source_ins`] gives a preview's.
fn committed(s: &Session, v: u64, a: u64) -> Vec<(u64, i64)> {
    let mut c = vec![(v, clip(s, v).source_in.0), (a, clip(s, a).source_in.0)];
    c.sort();
    c
}

/// A slip by part of a frame (ticks from a script, or sound with linked picture slipped between
/// frames) keeps the picture's source In on its frames and the sound in sync with it; sound with no
/// picture still slips by exactly the delta asked.
#[test]
fn a_slip_by_part_of_a_frame_keeps_the_linked_picture_on_its_frames() {
    let (mut s, v, a) = split_edit();
    let fr = frame(&s);
    for (dragged, delta) in [(a, fr / 2), (v, 1000), (a, -fr / 3), (v, fr + fr / 3), (a, -(2 * fr - fr / 4))] {
        let (v0, a0) = (clip(&s, v).source_in.0, clip(&s, a).source_in.0);
        let p = s.execute("timeline.slipPreview", json!({"clip": dragged, "delta": delta})).unwrap();
        s.execute("timeline.slip", json!({"clip": dragged, "delta": delta})).unwrap();
        let (dv, da) = (clip(&s, v).source_in.0 - v0, clip(&s, a).source_in.0 - a0);
        assert_eq!(dv % fr, 0, "the picture slips by whole frames: {delta} ticks on clip {dragged} moved it {dv}");
        assert_eq!(da, dv, "the sound stays in sync with its picture: {delta} ticks on clip {dragged}");
        assert!((dv - delta).abs() <= fr / 2, "the whole frame nearest the request: {delta} ticks gave {dv}");
        assert_eq!(source_ins(&p), committed(&s, v, a), "the preview shows what the slip commits: {delta} ticks on clip {dragged}");
        assert_eq!(p["atLimit"], json!(false), "the media has room for {delta} ticks: {p}");
    }
    // sound with no picture slips between frames
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Sound", "seconds": 4, "video": false, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let r = s.execute("timeline.place", json!({"item": item, "track": "A1", "time": 0, "sourceIn": fr * 10, "duration": fr * 25})).unwrap();
    let sound = r["clips"][0].as_u64().unwrap();
    let before = clip(&s, sound).source_in.0;
    s.execute("timeline.slip", json!({"clip": sound, "delta": fr / 2 + 7})).unwrap();
    assert_eq!(clip(&s, sound).source_in.0 - before, fr / 2 + 7, "sound alone slips by the exact delta");
}

/// A linked slip held back by the end of the media stops on a whole frame of the picture, the sound
/// with it, even when the media ends between two sequence frames and the sound's Out was trimmed
/// between frames on its own.
#[test]
fn a_linked_slip_held_at_the_media_end_stops_on_a_whole_frame() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    // 4.1 s of 30 fps media: its end falls halfway between two 25 fps frames
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4.1, "fps": 30, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = frame(&s);
    let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr * 20, "duration": fr * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    // the sound's Out a tenth of a frame earlier, on its own
    s.execute("timeline.trim", json!({"clip": a, "edge": "out", "mode": "regular", "delta": -fr / 10, "linked": false})).unwrap();
    assert_ne!(clip(&s, a).duration, clip(&s, v).duration, "the sound was trimmed between frames");
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    for frames in [5000, -5000] {
        let (v0, a0) = (clip(&s, v).source_in.0, clip(&s, a).source_in.0);
        let p = preview(&mut s, v, frames);
        s.execute("timeline.slip", json!({"clip": v, "deltaFrames": frames})).unwrap();
        let (dv, da) = (clip(&s, v).source_in.0 - v0, clip(&s, a).source_in.0 - a0);
        assert_ne!(dv, 0, "{frames} frames: the picture slips up to the media's end");
        assert_eq!(dv % fr, 0, "{frames} frames: the picture stops on a whole frame, moved {dv}");
        assert_eq!(da, dv, "{frames} frames: the sound stops with its picture");
        assert_eq!(p["atLimit"], json!(true), "{frames} frames: {p}");
        assert_eq!(source_ins(&p), committed(&s, v, a), "{frames} frames: the preview shows what the slip commits");
        // held at the media's end: not one more whole frame of media is left that way
        let again = preview(&mut s, v, frames.signum());
        assert_eq!(again["delta"], json!(0), "{frames} frames: {again}");
    }
}

/// A keyboard slip of a linked pair whose sound plays at another speed, held back by the end of
/// the media (which ends between two sequence frames): the picture stops on a whole frame and the
/// sound moves the same distance in the sequence, so the pair stays in sync.
#[test]
fn a_keyboard_slip_at_the_media_end_keeps_a_pair_at_two_speeds_in_sync() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4.1, "fps": 30, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = frame(&s);
    let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr * 20, "duration": fr * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("clip.speedDuration", json!({"clips": [a], "speed": 30})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    let speed = clip(&s, a).speed;
    assert!((speed - 0.3).abs() < 1e-9, "the sound plays at 30%: {speed}");
    s.state.selection = vec![filmcraft_project::ClipId(v)];
    let mut held = false;
    for _ in 0..8 {
        let (v0, a0) = (clip(&s, v).source_in.0, clip(&s, a).source_in.0);
        s.execute("timeline.slipLeft5", json!({})).unwrap();
        let (dv, da) = (clip(&s, v).source_in.0 - v0, clip(&s, a).source_in.0 - a0);
        held |= dv != 5 * fr;
        assert_eq!(dv % fr, 0, "the picture slips by whole frames: {dv}");
        let sound_moved = da as f64 / speed;
        assert!((sound_moved - dv as f64).abs() <= 2.0, "the sound moves as far as its picture in the sequence: picture {dv}, sound {sound_moved}");
    }
    assert!(held, "the slip reaches the end of the media");
}

/// A picture on a locked track stays where it is, so it does not hold the slip of its unlocked
/// linked sound to whole frames: the sound slips by the delta asked.
#[test]
fn a_locked_picture_does_not_hold_its_sound_to_frames() {
    let (mut s, v, a) = split_edit();
    let fr = frame(&s);
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let (v0, a0) = (clip(&s, v).source_in.0, clip(&s, a).source_in.0);
    s.execute("timeline.slip", json!({"clip": a, "delta": fr / 3})).unwrap();
    assert_eq!(clip(&s, a).source_in.0 - a0, fr / 3, "the sound slips by the delta asked");
    assert_eq!(clip(&s, v).source_in.0, v0, "the locked picture stays");
}

/// A linked pair in a 23 fps sequence (a rate whose frames are not whole ticks), the picture's
/// source In on sequence frame `frame` and the sound's at `sound_in`, unlinked edits off afterwards.
fn pair_at_23_fps(frame: i64, sound_in: Tick) -> (Session, u64, u64) {
    let rate = filmcraft_time::FrameRate::new(23, 1);
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = rate;
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 8, "fps": 23, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let r = s
        .execute(
            "timeline.place",
            json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": rate.tick_of(frame).0, "duration": rate.tick_of(46).0}),
        )
        .unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    // the sound's source In on its own
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.slip", json!({"clip": a, "delta": (sound_in - clip(&s, a).source_in).0})).unwrap();
    assert_eq!(clip(&s, a).source_in, sound_in, "the sound slipped on its own");
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    (s, v, a)
}

/// At a rate whose frames are not whole ticks, a linked slip lands the picture's source In on the
/// frame counted from where it stands, the sound moving with it: whole frame lengths rounded to
/// ticks, from frame 24, end a tick off frame 23 or frame 25. A slip held back by the sound's head
/// stops on the frame inside the limit, not a tick before it. The preview shows the same.
#[test]
fn a_linked_slip_at_a_rate_whose_frames_are_not_whole_ticks_lands_the_picture_on_frames() {
    let rate = filmcraft_time::FrameRate::new(23, 1);
    let cases = [
        // (picture source In frame, sound source In, frames asked, picture source In frame after)
        (24, rate.tick_of(24), -1, 23),
        (24, rate.tick_of(24), 1, 25),
        // the sound has a frame and a half of head: the slip stops on frame 24, one frame back
        (25, Tick(rate.tick_of(3).0 / 2), -5, 24),
    ];
    for (from, sound_in, frames, to) in cases {
        let (mut s, v, a) = pair_at_23_fps(from, sound_in);
        let (v0, a0) = (clip(&s, v).source_in, clip(&s, a).source_in);
        let p = preview(&mut s, v, frames);
        s.execute("timeline.slip", json!({"clip": v, "deltaFrames": frames})).unwrap();
        let (vin, ain) = (clip(&s, v).source_in, clip(&s, a).source_in);
        assert_eq!(vin, rate.tick_of(to), "{frames} frames from frame {from}: the picture's source In lands on frame {to}");
        assert_eq!(ain - a0, vin - v0, "{frames} frames from frame {from}: the sound moves with its picture");
        assert_eq!(source_ins(&p), committed(&s, v, a), "{frames} frames from frame {from}: the preview shows what the slip commits");
    }
}

/// A long slip at 23 fps held back by the sound lands the picture's source In exactly on the frame inside the limit:
/// the whole-frame delta is applied as it is, not rebuilt from a scale, whose floating-point round trip can add a tick
/// to a delta of hours. Picture from frame 444, a request of 5531463460173913 ticks, the sound with room for
/// 3209414850792608: the picture slips 3209414850782608 ticks, onto frame 291042.
#[test]
fn a_long_slip_held_back_by_its_sound_lands_the_picture_exactly_on_a_frame() {
    let rate = filmcraft_time::FrameRate::new(23, 1);
    let (pic_in, ask, sound_room) = (rate.tick_of(444), Tick(5_531_463_460_173_913), Tick(3_209_414_850_792_608));
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = rate;
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 30000, "fps": 23, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let media_end = Tick(30000 * filmcraft_time::TICKS_PER_SECOND);
    let used = rate.tick_of(46);
    let r = s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": pic_in.0, "duration": used.0})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    assert!(media_end - used - pic_in >= ask, "the picture has media for the whole request");
    // the sound's source In on its own, with `sound_room` of media after it
    let sound_in = media_end - used - sound_room;
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.slip", json!({"clip": a, "delta": (sound_in - clip(&s, a).source_in).0})).unwrap();
    assert_eq!(clip(&s, a).source_in, sound_in, "the sound slipped on its own");
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    let p = s.execute("timeline.slipPreview", json!({"clip": v, "delta": ask.0})).unwrap();
    s.execute("timeline.slip", json!({"clip": v, "delta": ask.0})).unwrap();
    let vin = clip(&s, v).source_in;
    assert_eq!(vin - pic_in, Tick(3_209_414_850_782_608), "the picture slips to the last frame inside the sound's limit");
    assert_eq!(vin, rate.tick_of(291_042), "the picture's source In lands on frame 291042");
    assert_eq!(clip(&s, a).source_in - sound_in, vin - pic_in, "the sound moves with its picture");
    assert_eq!(source_ins(&p), committed(&s, v, a), "the preview shows what the slip commits");
}
