//! Time parameters (`time` ticks, `frame`, `seconds`, `timecode`, and their prefixed forms such as
//! `startSeconds`): one given in the wrong form is a parameter error of the command, never
//! skipped in favour of the playhead (#4008).

use serde_json::{Value, json};

use crate::{EngineError, Session};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Times", "fps": 24})).unwrap();
    s
}

fn refused(s: &mut Session, cmd: &str, p: Value) -> String {
    let e = s.execute(cmd, p.clone()).unwrap_err();
    assert!(matches!(&e, EngineError::BadParams { cmd: c, .. } if c == cmd), "{cmd} {p}: {e:?}");
    e.to_string()
}

/// `timeline.place {time: {"seconds": 10}}` put the clip on the playhead, over the clip there.
#[test]
fn a_time_object_is_refused_and_the_clip_under_the_playhead_stays() {
    let mut s = demo();
    let items: Vec<u64> = s.project.items.values().filter(|i| i.has_video() && i.as_media().is_some()).map(|i| i.id.0).take(2).collect();
    s.execute("timeline.place", json!({"item": items[0], "track": "V1", "seconds": 0})).unwrap();
    let before = s.project.to_json();
    let e = refused(&mut s, "timeline.place", json!({"item": items[1], "track": "V1", "time": {"seconds": 10}}));
    assert!(e.contains("`time` must be integer ticks") && e.contains("`seconds`"), "{e}");
    assert_eq!(s.project.to_json(), before, "the clip at frame 0 is still there");
    s.execute("timeline.place", json!({"item": items[1], "track": "V1", "seconds": 10})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), 2);
}

/// Every command that reads its time through the shared parser refuses a wrong form, and a wrong
/// key next to a right one; `null` still means not given.
#[test]
fn every_time_key_in_the_wrong_form_is_refused() {
    let mut s = demo();
    for p in [
        json!({"time": "5"}),
        json!({"time": 1.5}),
        json!({"time": {"seconds": 1}}),
        json!({"frame": 24.0}),
        json!({"frame": "24"}),
        json!({"seconds": "1"}),
        json!({"timecode": 5}),
        json!({"timecode": "00:00:xx:00"}),
        json!({"time": 0, "frame": "x"}),
    ] {
        refused(&mut s, "playhead.set", p);
        assert_eq!(s.playhead().0, 0);
    }
    s.execute("playhead.set", json!({"time": null, "frame": 24})).unwrap();
    assert_eq!(s.playhead(), s.sequence_rate().tick_of(24));

    let markers = s.active_sequence().unwrap().markers.len();
    refused(&mut s, "markers.add", json!({"time": {"seconds": 1}}));
    assert_eq!(s.active_sequence().unwrap().markers.len(), markers);

    let e = refused(&mut s, "export.resolve", json!({"range": "custom", "startSeconds": "x", "endSeconds": 1}));
    assert!(e.contains("`startSeconds` must be a number") && e.contains("`startTimecode`"), "{e}");
}

/// The engine doesn't undo what a failed command did before it failed, so a command that edits
/// before it places reads its time first: a wrong form leaves no caption track, Lumetri effect,
/// imported file or placed template behind.
#[test]
fn a_wrong_time_is_refused_before_the_command_edits_anything() {
    let png = crate::media_test_util::tmp_dir("time-params").join("layer.png");
    image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 120, 200, 255])).save(&png).unwrap();
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.caption_tracks.is_empty(), "captions.add makes a track first");
    let clip = q.video_tracks[0].items.iter().find(|i| !i.effects.iter().any(|e| e.effect == "lumetri")).unwrap().id.0;
    let template = s.execute("graphics.template.list", json!({"source": "builtin"})).unwrap()[0]["id"].clone();
    // (command, parameters with a time in the wrong form, what it made before it read the time)
    let rows = [
        ("captions.add", json!({"text": "x", "time": {"seconds": 1}}), "a caption track"),
        ("lumetri.applyMatch", json!({"clip": clip, "referenceTime": {"seconds": 1}}), "a Lumetri effect"),
        ("graphics.newFromFile", json!({"path": png.to_string_lossy(), "time": {"seconds": 1}}), "an imported item"),
        ("graphics.template.apply", json!({"template": template, "time": {"seconds": 1}}), "a placed template"),
    ];
    let left: Vec<String> = rows
        .into_iter()
        .filter_map(|(cmd, p, made)| {
            let before = s.project.to_json();
            refused(&mut s, cmd, p);
            (s.project.to_json() != before).then(|| format!("{cmd} left {made} behind"))
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A time key is checked also where another parameter picks the time: the `keys` of a track
/// keyframe, the In mark of a punch-in, and the end a stopped take keeps when its save failed.
/// Every case is tried, and the ones that let a wrong time through are listed.
#[test]
fn a_wrong_time_is_refused_where_another_parameter_picks_the_time() {
    let mut s = demo();
    let bad_time = json!({"seconds": 10});
    let rate = s.sequence_rate();
    let is_refused = |s: &mut Session, cmd: &str, p: Value| matches!(s.execute(cmd, p), Err(EngineError::BadParams { cmd: c, .. }) if c == cmd);
    let mut passed = Vec::new();

    let before = s.project.to_json();
    if !is_refused(&mut s, "mixer.setKeyframe", json!({"strip": "A1", "keys": [[0, -6.0]], "time": bad_time})) || s.project.to_json() != before {
        passed.push("mixer.setKeyframe with `keys`");
    }

    s.execute("markers.markIn", json!({"time": rate.tick_of(24).0})).unwrap();
    s.execute("markers.markOut", json!({"time": rate.tick_of(48).0})).unwrap();
    if !is_refused(&mut s, "audio.voiceover.start", json!({"track": "A1", "preroll": 0, "time": bad_time})) || s.voiceover.recording() {
        passed.push("audio.voiceover.start between In and Out marks");
        s.execute("audio.voiceover.stop", json!({"discard": true})).unwrap();
    }
    s.execute("markers.clearIn", json!({})).unwrap();
    s.execute("markers.clearOut", json!({})).unwrap();

    // a stop whose save fails keeps the take; the retry still reads its time
    let blocked = crate::media_test_util::tmp_dir("time-params-vo").join("not-a-dir");
    std::fs::write(&blocked, b"x").unwrap();
    s.execute("audio.voiceover.start", json!({"track": "A1", "preroll": 0, "time": 0})).unwrap();
    assert!(s.execute("audio.voiceover.stop", json!({"time": rate.tick_of(24).0, "dir": blocked})).is_err());
    assert!(s.voiceover.recording());
    std::fs::remove_file(&blocked).unwrap();
    if !is_refused(&mut s, "audio.voiceover.stop", json!({"time": bad_time, "dir": blocked})) || !s.voiceover.recording() {
        passed.push("audio.voiceover.stop retried after a failed save");
    }
    assert!(passed.is_empty(), "a time in the wrong form passed: {passed:?}");
}

/// Frame Hold Options' `sourceTimecode` reads its timecode against the clip, not the sequence: in a
/// drop-frame sequence, a non-drop clip's 00:01:00:00 (a label drop-frame skips) is a valid hold.
/// Its time keys keep their form in every mode, also one that does not read them (`in`).
#[test]
fn a_source_timecode_is_read_against_the_clip_not_the_sequence() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Drop-frame", "fps": 29.97})).unwrap();
    s.execute("sequence.settings", json!({"dropFrame": true})).unwrap();
    let item = s.execute("file.newOfflineFile", json!({"name": "B001", "audio": false, "fps": 29.97, "seconds": 120})).unwrap()["item"].clone();
    let clip = s.execute("timeline.place", json!({"item": item, "track": "V1", "time": 0})).unwrap()["clips"][0].clone();
    // the other time keys keep their form there, and a `timecode` that is not text is refused
    let hold = json!({"clips": [clip.clone()], "holdOn": "sourceTimecode"});
    let passed: Vec<String> = [
        json!({"time": 0, "timecode": 5}),
        json!({"timecode": "00:01:00:00", "frame": "x"}),
        json!({"timecode": "00:01:00:00", "seconds": "x"}),
        json!({"holdOn": "in", "time": {"seconds": "x"}}),
    ]
    .into_iter()
    .filter_map(|extra| {
        let mut p = hold.clone();
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        (!matches!(s.execute("clip.frameHoldOptions", p), Err(EngineError::BadParams { .. }))).then(|| extra.to_string())
    })
    .collect();
    assert!(passed.is_empty(), "a time in the wrong form passed: {passed:?}");
    s.execute("clip.frameHoldOptions", json!({"clips": [clip.clone()], "holdOn": "in", "time": null})).unwrap();
    assert!(s.execute("playhead.set", json!({"timecode": "00:01:00:00"})).is_err(), "not a drop-frame label");
    let r = s.execute("clip.frameHoldOptions", json!({"clips": [clip], "holdOn": "sourceTimecode", "timecode": "00:01:00:00"})).unwrap();
    let rate = s.project.item(crate::ItemId(item.as_u64().unwrap())).unwrap().frame_rate();
    assert_eq!(r["clips"][0]["hold"], json!(rate.tick_of(1800).0));
}
