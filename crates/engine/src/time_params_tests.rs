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

/// `clip.setPosterFrame` with no `item` acts on the clip open in the Source monitor, with nothing
/// selected or with that clip selected. A wrong time is refused there too, and leaves the poster
/// and the undo history alone; no time (or `null`) is the Source playhead, and a valid one is used.
#[test]
fn a_wrong_time_is_refused_for_the_poster_of_the_open_source_clip() {
    let mut s = demo();
    let item = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).unwrap().id;
    let rate = s.project.item(item).unwrap().frame_rate();
    let poster = |s: &Session| crate::keyboard::poster_frame(s.project.item(item).unwrap());
    let mut wrong = Vec::new();
    for (selected, selection) in [("nothing selected", vec![]), ("the open clip selected", vec![item])] {
        s.execute("source.open", json!({"item": item.0})).unwrap();
        s.execute("source.setPlayhead", json!({"frame": 12})).unwrap();
        s.state.project_selection = selection;
        // a poster to keep, and a step to redo
        s.execute("clip.setPosterFrame", json!({"item": item.0, "time": rate.tick_of(5).0})).unwrap();
        s.execute("clip.setPosterFrame", json!({"item": item.0, "time": rate.tick_of(7).0})).unwrap();
        s.undo();
        let (project, undo, redo) = (s.project.clone(), s.history.undo.len(), s.history.redo.len());
        assert!(redo > 0 && poster(&s) == Some(rate.tick_of(5)));
        for p in [
            json!({"time": {"seconds": 1}}),
            json!({"time": "5"}),
            json!({"time": 1.5}),
            json!({"frame": "x"}),
            json!({"seconds": "x"}),
            json!({"timecode": "nope"}),
        ] {
            let r = s.execute("clip.setPosterFrame", p.clone());
            if !matches!(&r, Err(EngineError::BadParams { cmd, .. }) if cmd == "clip.setPosterFrame") {
                wrong.push(format!("{selected}, {p}: {r:?}"));
            }
            if poster(&s) != Some(rate.tick_of(5)) || *s.project != *project || (s.history.undo.len(), s.history.redo.len()) != (undo, redo) {
                wrong.push(format!("{selected}, {p}: the poster or the undo history changed"));
            }
        }
        for (p, frame) in [(json!({}), 12), (json!({"time": null}), 12), (json!({"time": rate.tick_of(20).0}), 20)] {
            s.execute("clip.setPosterFrame", p.clone()).unwrap();
            if poster(&s) != Some(rate.tick_of(frame)) {
                wrong.push(format!("{selected}, {p}: poster {:?}, not frame {frame}", poster(&s)));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A command that takes a time but has a way to run that doesn't use it (a cancelled gesture, a
/// discarded take, a layer added to a graphic, a range that isn't custom) still refuses a wrong one
/// and changes nothing. Every case is tried, and the ones that let it through are listed.
#[test]
fn a_wrong_time_is_refused_where_the_command_does_not_use_it() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let graphic = s.execute("graphics.newText", json!({"text": "Title", "time": 0})).unwrap()["clip"].clone();
    s.execute("audio.voiceover.start", json!({"track": "A1", "preroll": 0, "time": 0})).unwrap();
    let time = json!({"seconds": 10});
    let own_range = json!([{"startSeconds": 0, "endSeconds": 1}]);
    let rows = [
        ("mixer.release", json!({"strip": "A1", "cancel": true, "time": time})),
        ("clipMixer.release", json!({"track": "A1", "lane": "volume", "cancel": true, "time": time})),
        ("multicam.recordStop", json!({"time": time})),
        ("audio.voiceover.stop", json!({"discard": true, "time": time})),
        ("graphics.newText", json!({"clip": graphic, "time": time})),
        ("graphics.newVerticalText", json!({"clip": graphic, "time": time})),
        ("graphics.newShape", json!({"clip": graphic, "time": time})),
        ("graphics.newRectangle", json!({"clip": graphic, "time": time})),
        ("export.resolve", json!({"range": "entire", "startSeconds": "x"})),
        ("export.resolve", json!({"range": "inOut", "endSeconds": "x"})),
        ("export.resolve", json!({"range": {"startSeconds": 0, "endSeconds": 1}, "startSeconds": "x"})),
        ("export.queue.add", json!({"path": "a.wav", "format": "wav", "ranges": own_range, "startSeconds": "x"})),
    ];
    let mut passed = Vec::new();
    for (cmd, p) in rows {
        let project = s.project.clone();
        let r = s.execute(cmd, p.clone());
        // the error is about the time, not about something else the row got wrong
        let refused = matches!(&r, Err(e @ EngineError::BadParams { cmd: c, .. }) if c == cmd && e.to_string().contains("` must be "));
        if !refused || *s.project != *project {
            passed.push(format!("{cmd} {p}: {r:?}"));
        }
    }
    if !s.voiceover.recording() {
        passed.push("audio.voiceover.stop discarded the take".into());
    }
    if !s.export_queue.items.is_empty() {
        passed.push("export.queue.add queued an export".into());
    }
    assert!(passed.is_empty(), "a time in the wrong form passed: {passed:#?}");

    // `seconds` is the length of a new graphic, not a time, and a right or null time changes nothing
    for p in [json!({"clip": graphic, "seconds": 3, "time": 0}), json!({"clip": graphic, "time": null})] {
        assert_eq!(s.execute("graphics.newText", p).unwrap()["clip"], graphic);
    }
    s.execute("audio.voiceover.stop", json!({"discard": true, "time": null})).unwrap();
    assert!(!s.voiceover.recording());
    s.execute("multicam.recordStop", json!({})).unwrap();
    s.execute("export.resolve", json!({"range": "entire", "startSeconds": null})).unwrap();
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

/// A saved, empty sequence (24 fps, or 29.97 drop-frame) with a step to redo, and a clip of `fps`.
fn saved_empty_sequence(drop_frame: bool, fps: f64) -> (Session, u64) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Match", "fps": if drop_frame { 29.97 } else { 24.0 }})).unwrap();
    if drop_frame {
        s.execute("sequence.settings", json!({"dropFrame": true})).unwrap();
    }
    let clip = json!({"name": "C001", "audio": false, "fps": fps, "seconds": 100});
    let item = s.execute("file.newOfflineFile", clip).unwrap()["item"].as_u64().unwrap();
    s.execute("file.newBin", json!({"name": "Undone"})).unwrap();
    s.undo();
    s.saved_revision = s.revision;
    s.events.clear();
    (s, item)
}

/// `matchSequence` gives an empty sequence the clip's settings before the clip is placed. A wrong
/// time is refused before that, so a saved project stays saved: its content, revision, undo and
/// redo are as they were (rolling the settings back moved the revision on).
#[test]
fn a_wrong_time_is_refused_before_match_sequence_changes_the_settings() {
    let mut wrong = Vec::new();
    for (drop_frame, fps, list, params) in [
        (false, 25.0, false, json!({"time": {"seconds": 1}})),
        (false, 25.0, false, json!({"frame": 1.5})),
        (false, 25.0, false, json!({"seconds": "1"})),
        (false, 25.0, false, json!({"timecode": 5})),
        (false, 25.0, false, json!({"timecode": "nope"})),
        (false, 25.0, false, json!({"time": 0, "frame": "x"})),
        (false, 25.0, false, json!({"frame": -1})),
        (false, 25.0, true, json!({"time": {"seconds": 1}})),
        (false, 25.0, false, json!({"time": 0, "duration": {"seconds": "1"}})),
        (false, 25.0, false, json!({"time": 0, "sourceIn": "1"})),
        // a timecode at 29.97 drop-frame, and none at the 59.94 the sequence would take
        (true, 59.94, false, json!({"timecode": "00:01:00:02"})),
        (true, 59.94, false, json!({"time": 0, "duration": {"timecode": "00:01:00:02"}})),
    ] {
        let (mut s, item) = saved_empty_sequence(drop_frame, fps);
        let mut p = params;
        if list {
            p["items"] = json!([item, item]);
        } else {
            p["item"] = json!(item);
        }
        p["track"] = json!("V1");
        p["matchSequence"] = json!(true);
        let (project, revision, history) = (s.project.clone(), s.revision, (s.history.undo.len(), s.history.redo.len()));
        assert!(!s.is_dirty() && history.1 == 1);
        refused(&mut s, "timeline.place", p.clone());
        if s.revision != revision || s.is_dirty() || !s.events.is_empty() {
            wrong.push(format!("{p}: revision {revision} -> {}, dirty {}", s.revision, s.is_dirty()));
        }
        if *s.project != *project || (s.history.undo.len(), s.history.redo.len()) != history {
            wrong.push(format!("{p}: the project or its history changed"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// With `matchSequence`, a frame or a timecode counts at the rate the sequence takes from the clip.
#[test]
fn match_sequence_reads_the_time_at_the_clips_rate() {
    for (params, frame) in [
        (json!({"frame": 50}), 50),
        // no timecode in the 29.97 drop-frame the sequence has, and right at the clip's 25 fps
        (json!({"timecode": "00:01:00:00"}), 1500),
    ] {
        let (mut s, item) = saved_empty_sequence(true, 25.0);
        let (project, undo) = (s.project.clone(), s.history.undo.len());
        let mut p = params;
        p["item"] = json!(item);
        p["track"] = json!("V1");
        p["duration"] = json!({"timecode": "00:01:00:00"});
        p["matchSequence"] = json!(true);
        s.execute("timeline.place", p.clone()).unwrap_or_else(|e| panic!("{p}: {e}"));
        let q = s.active_sequence().unwrap();
        let rate = q.settings.frame_rate;
        assert_eq!(rate, filmcraft_time::FrameRate::new(25, 1), "{p}");
        let clip = &q.video_tracks[0].items[0];
        assert_eq!((clip.start, clip.duration), (rate.tick_of(frame), rate.tick_of(1500)), "{p}");
        assert_eq!(s.history.undo.len(), undo + 1, "{p}: one undo step");
        s.undo();
        assert_eq!(*s.project, *project, "{p}");
    }
}
