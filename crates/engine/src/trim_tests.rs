//! Trim Monitor + dynamic (J/K/L) trimming, driven by an exact simulated clock.

use super::*;
use serde_json::json;

/// Two adjacent linked A/V clips with handles on both sides of their cut.
fn linked_cut() -> (Session, [(ClipId, ClipId); 2]) {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Linked trim", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    for n in 0..2 {
        s.execute("timeline.place", json!({"item": item.0, "frame": 48 * n, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let clips = [0, 1].map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id));
    (s, clips)
}

#[test]
fn shortened_fades_leave_the_neighbour_or_gap_visible_and_undo_together() {
    use filmcraft_project::{Transition, TransitionId};
    use filmcraft_render::{RenderOptions, plan};

    for ripple in [true, false] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Fade routing", "width": 64, "height": 36, "fps": 24, "video": 1, "audio": 1})).unwrap();
        let rate = s.sequence_rate();
        for (frame, color) in [(0, "#ff0000"), (8, "#00ff00")] {
            let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": color})).unwrap()["item"].as_u64().unwrap();
            s.execute("timeline.place", json!({"item": matte, "track": "V1", "frame": frame, "duration": rate.tick_of(8).0})).unwrap();
        }
        let track = &s.active_sequence().unwrap().video_tracks[0];
        let (track, red, green) = (track.id, track.items[0].id, track.items[1].id);
        s.edit_sequence("Add fade", |seq, ctx, _| {
            filmcraft_edit::add_transition(
                seq,
                track,
                Transition {
                    id: TransitionId(0),
                    effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
                    start: Tick::ZERO,
                    duration: rate.tick_of(6),
                    from: None,
                    to: Some(red),
                    align: Default::default(),
                    reverse: false,
                },
                ctx,
            )?;
            Ok(())
        })
        .unwrap();

        let rgb = |s: &Session, frame| -> [u8; 3] {
            let plan = plan::plan_frame(
                &s.project,
                s.state.active_sequence.unwrap(),
                rate.tick_of(frame),
                RenderOptions::default(),
                plan::DeviceCaps::ALL,
                &s.media.provider(s.project.clone(), s.services.clone()),
            );
            let image = plan::execute_cpu(&plan);
            let center = 4 * (image.w * (image.h / 2) + image.w / 2);
            image.over_black_rgba8()[center..center + 3].try_into().unwrap()
        };
        let green_rgb = rgb(&s, 8);
        assert!(green_rgb[1] > 200 && green_rgb[0] < 10, "the neighbour must render green: {green_rgb:?}");
        let before = s.project.clone();
        let undo = s.history.undo.len();
        if ripple {
            s.execute("timeline.trim", json!({"clip": red.0, "edge": "out", "mode": "ripple", "deltaFrames": -5})).unwrap();
        } else {
            s.execute("timeline.rateStretch", json!({"clip": red.0, "edge": "out", "deltaFrames": -5})).unwrap();
        }
        let seq = s.active_sequence().unwrap();
        assert_eq!(seq.find_item(red).unwrap().1.end(), rate.tick_of(3));
        assert_eq!(seq.find_item(green).unwrap().1.start, rate.tick_of(if ripple { 3 } else { 8 }));
        assert_eq!(rgb(&s, 3), if ripple { green_rgb } else { [0; 3] }, "first frame outside the shortened clip, ripple={ripple}");
        assert_eq!(s.history.undo.len(), undo + 1);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project, before);
    }
}

/// #3085: selecting either side of a picture cut also selects its linked sound edge.
#[test]
fn linked_edit_point_selection_and_shift_toggle() {
    for kind in ["trim", "ripple", "roll"] {
        for edge in ["in", "out"] {
            let (mut s, clips) = linked_cut();
            let (video, audio) = clips[usize::from(edge == "in")];
            let p = json!({"clip": video.0, "edge": edge, "kind": kind});
            s.execute("trim.selectEditPoint", p.clone()).unwrap();
            assert_eq!(s.state.edit_points.iter().map(|e| e.clip).collect::<Vec<_>>(), vec![video, audio], "{kind} {edge}");
            s.execute("trim.selectEditPoint", json!({"clip": audio.0, "edge": edge, "kind": kind, "add": true})).unwrap();
            assert!(s.state.edit_points.is_empty(), "Shift-click removes the linked group");
            s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
            s.execute("trim.selectEditPoint", p).unwrap();
            assert_eq!(s.state.edit_points.len(), 1);
        }
    }
}

/// #3085: Trim Monitor rolls picture and sound once, with one undo/redo step.
#[test]
fn trim_mode_roll_moves_linked_audio_once() {
    for edge in ["in", "out"] {
        let (mut s, clips) = linked_cut();
        let selected = clips[usize::from(edge == "in")].0;
        s.execute("trim.selectEditPoint", json!({"clip": selected.0, "edge": edge, "kind": "roll"})).unwrap();
        let before = s.project.clone();
        let undo = s.history.undo.len();
        s.execute("trim.nudge", json!({"frames": 3})).unwrap();
        let q = s.active_sequence().unwrap();
        for clip in [clips[0].0, clips[0].1] {
            assert_eq!(q.find_item(clip).unwrap().1.end(), s.sequence_rate().tick_of(51));
        }
        for clip in [clips[1].0, clips[1].1] {
            assert_eq!(q.find_item(clip).unwrap().1.start, s.sequence_rate().tick_of(51));
        }
        assert_eq!(s.history.undo.len(), undo + 1);
        let after = s.project.clone();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(*s.project, *before);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(*s.project, *after);
    }
}

/// Explicitly selected partners must not run the same linked trim twice, including ripple shifts.
#[test]
fn selected_linked_regular_and_ripple_edges_move_once() {
    for kind in ["trim", "ripple"] {
        for out in [false, true] {
            let (mut s, clips) = linked_cut();
            let pair = clips[usize::from(!out)];
            s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
            for (n, clip) in [pair.0, pair.1].into_iter().enumerate() {
                s.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": if out { "out" } else { "in" }, "kind": kind, "add": n != 0})).unwrap();
            }
            s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
            let before = s.project.clone();
            s.execute("trim.nudge", json!({"frames": if out { -3 } else { 3 }})).unwrap();
            let q = s.active_sequence().unwrap();
            let f = |n| s.sequence_rate().tick_of(n);
            for clip in [pair.0, pair.1] {
                let it = q.find_item(clip).unwrap().1;
                let expected = if out {
                    (0, 45)
                } else if kind == "ripple" {
                    (48, 93)
                } else {
                    (51, 96)
                };
                assert_eq!((it.start, it.end()), (f(expected.0), f(expected.1)), "{kind} out={out}");
            }
            if out {
                for clip in [clips[1].0, clips[1].1] {
                    assert_eq!(q.find_item(clip).unwrap().1.start, f(if kind == "ripple" { 45 } else { 48 }), "{kind}");
                }
            }
            let after = s.project.clone();
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(*s.project, *before);
            s.execute("edit.redo", json!({})).unwrap();
            assert_eq!(*s.project, *after);
        }
    }
}

/// Nearest-edge selection follows links even when only the video track is targeted, without
/// duplicating the sound when it is targeted too. Dynamic trimming uses the same grouped edit.
#[test]
fn nearest_linked_roll_and_dynamic_trim() {
    let (mut s, clips) = linked_cut();
    let rate = s.sequence_rate();
    s.execute("timeline.setTargeting", json!({"track": "A1", "targeted": false})).unwrap();
    s.execute("playhead.set", json!({"frame": 48})).unwrap();
    s.execute("trim.selectNearest", json!({"kind": "roll"})).unwrap();
    assert_eq!(s.state.edit_points.len(), 2);
    assert!(s.state.edit_points.iter().any(|e| e.clip == clips[0].1));
    s.execute("timeline.setTargeting", json!({"track": "A1", "targeted": true})).unwrap();
    s.execute("trim.selectNearest", json!({"kind": "roll"})).unwrap();
    assert_eq!(s.state.edit_points.len(), 2);
    let before = s.project.clone();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.0})).unwrap();
    s.execute("trim.shuttleStop", json!({"clock": 0.25})).unwrap();
    let expected = rate.tick_of(48 + frames(&s, 0.25));
    for clip in [clips[0].0, clips[0].1] {
        assert_eq!(s.active_sequence().unwrap().find_item(clip).unwrap().1.end(), expected);
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
}

/// The shorter audio handle limits the picture too; separately applying the two cuts desyncs them.
#[test]
fn linked_trim_roll_uses_the_shortest_handle() {
    let (mut s, clips) = linked_cut();
    let rate = s.sequence_rate();
    s.edit_sequence("Short audio handle", |q, _, _| {
        q.find_item_mut(clips[1].1).unwrap().1.source_in = rate.tick_of(2);
        Ok(())
    })
    .unwrap();
    s.execute("trim.selectEditPoint", json!({"clip": clips[0].0.0, "edge": "out", "kind": "roll"})).unwrap();
    s.execute("trim.nudge", json!({"frames": -10})).unwrap();
    for clip in [clips[0].0, clips[0].1] {
        assert_eq!(s.active_sequence().unwrap().find_item(clip).unwrap().1.end(), rate.tick_of(46));
    }
}

/// Locked partners are neither selected nor changed; directly trimming a locked primary fails.
#[test]
fn linked_trim_respects_locked_tracks() {
    for kind in ["trim", "ripple", "roll"] {
        let (mut s, clips) = linked_cut();
        s.execute("timeline.setTrack", json!({"track": "A1", "locked": true})).unwrap();
        s.execute("trim.selectEditPoint", json!({"clip": clips[0].0.0, "edge": "out", "kind": kind})).unwrap();
        assert_eq!(s.state.edit_points.len(), 1);
        let audio = s.active_sequence().unwrap().audio_tracks[0].clone();
        s.execute("trim.nudge", json!({"frames": -3})).unwrap();
        assert_eq!(s.active_sequence().unwrap().audio_tracks[0], audio);
        s.execute("trim.selectEditPoint", json!({"clip": clips[0].1.0, "edge": "out", "kind": kind})).unwrap();
        let before = s.project.clone();
        assert!(s.execute("trim.nudge", json!({"frames": -3})).is_err());
        assert_eq!(*s.project, *before);
    }
}

/// A split audio cut stays separate from a picture roll; linked selection off also edits one cut.
#[test]
fn split_or_disabled_linked_roll_leaves_audio_alone() {
    for split in [false, true] {
        let (mut s, clips) = linked_cut();
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        if split {
            s.execute("timeline.roll", json!({"left": clips[0].1.0, "right": clips[1].1.0, "deltaFrames": -4})).unwrap();
            s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
        }
        let audio = s.active_sequence().unwrap().audio_tracks[0].clone();
        s.execute("trim.selectEditPoint", json!({"clip": clips[0].0.0, "edge": "out", "kind": "roll"})).unwrap();
        assert_eq!(s.state.edit_points.len(), 1);
        s.execute("trim.nudge", json!({"frames": 3})).unwrap();
        assert_eq!(s.active_sequence().unwrap().audio_tracks[0], audio);
        assert_eq!(s.active_sequence().unwrap().find_item(clips[0].0).unwrap().1.end(), s.sequence_rate().tick_of(51));
    }
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    for t in ["V2", "V3", "A2", "A3"] {
        let _ = s.execute("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    s
}

/// V1 clips as (id, start, end).
fn v1(s: &Session) -> Vec<(u64, Tick, Tick)> {
    s.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| (i.id.0, i.start, i.end())).collect()
}

/// Whole frames covered by `secs` of real time at the sequence rate.
fn frames(s: &Session, secs: f64) -> i64 {
    s.sequence_rate().frame_at(Tick::from_seconds_f64(secs))
}

/// Select the cut between V1 clips 0 and 1 as `kind` (roll / ripple out of clip 0).
fn select_first_cut(s: &mut Session, kind: &str) -> (u64, Tick) {
    let c = v1(s);
    s.execute("trim.selectEditPoint", json!({"clip": c[0].0, "edge": "out", "kind": kind})).unwrap();
    (c[0].0, c[0].2)
}

#[test]
fn dynamic_roll_forward_is_one_undo_step() {
    let mut s = demo();
    let (left, cut) = select_first_cut(&mut s, "roll");
    let rate = s.sequence_rate();
    let undo0 = s.history.undo.len();
    let journal0 = s.journal.len();
    let dur0 = s.active_sequence().unwrap().duration();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 10.0})).unwrap();
    // live: the cut moves with the clock, no history yet
    s.execute("trim.tick", json!({"clock": 10.5})).unwrap();
    let mid = v1(&s).into_iter().find(|c| c.0 == left).unwrap();
    assert_eq!(mid.2, cut + rate.tick_of(frames(&s, 0.5)), "half a second of roll");
    assert_eq!(s.playhead(), mid.2, "the Program monitor follows the edit");
    assert_eq!(s.history.undo.len(), undo0, "no undo step while trimming");
    let info = s.execute("trim.monitor", json!({})).unwrap();
    assert_eq!(info["dynamic"]["offsetFrames"], json!(frames(&s, 0.5)), "{info}");
    assert_eq!(info["outShift"], json!(frames(&s, 0.5)));
    assert_eq!(info["inShift"], json!(frames(&s, 0.5)), "roll moves both sides");
    // K commits
    let r = s.execute("trim.shuttleStop", json!({"clock": 11.0})).unwrap();
    assert_eq!(r["committed"], json!(true), "{r}");
    assert_eq!(r["offsetFrames"], json!(frames(&s, 1.0)));
    let after = v1(&s).into_iter().find(|c| c.0 == left).unwrap();
    assert_eq!(after.2, cut + rate.tick_of(frames(&s, 1.0)));
    assert_eq!(s.active_sequence().unwrap().duration(), dur0, "roll keeps the duration");
    assert_eq!(s.history.undo.len(), undo0 + 1, "exactly one undo step");
    assert_eq!(s.history.undo.last().unwrap().0, "Dynamic Rolling Edit");
    assert!(
        s.journal[journal0..].iter().all(|(id, _)| id.starts_with("trim.")),
        "live updates are not journaled as separate edits: {:?}",
        &s.journal[journal0..]
    );
    assert!(s.trim_play.dynamic.is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut, "undo restores the cut in one step");
}

#[test]
fn pressing_l_again_doubles_speed_and_j_reverses() {
    let mut s = demo();
    let (left, cut) = select_first_cut(&mut s, "roll");
    let rate = s.sequence_rate();
    let r = s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.0})).unwrap();
    assert_eq!(r["speed"], json!(1.0));
    let r = s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.5})).unwrap();
    assert_eq!(r["speed"], json!(2.0));
    // 0.5 s at 1× + 0.5 s at 2×
    let a = frames(&s, 0.5);
    s.execute("trim.tick", json!({"clock": 1.0})).unwrap();
    let expect = a + frames(&s, 1.0);
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut + rate.tick_of(expect));
    // J: reverse at 1×
    let r = s.execute("trim.shuttle", json!({"direction": "reverse", "clock": 1.0})).unwrap();
    assert_eq!(r["speed"], json!(-1.0));
    s.execute("trim.tick", json!({"clock": 1.25})).unwrap();
    let back = expect - frames(&s, 0.25);
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut + rate.tick_of(back));
    // slow (Shift+J / Shift+L) = quarter speed
    let r = s.execute("trim.shuttle", json!({"direction": "forward", "slow": true, "clock": 1.25})).unwrap();
    assert_eq!(r["speed"], json!(0.25));
    let r = s.execute("trim.shuttleStop", json!({"clock": 2.25})).unwrap();
    assert_eq!(r["offsetFrames"], json!(back + frames(&s, 0.25)));
    assert_eq!(s.history.undo.last().unwrap().0, "Dynamic Rolling Edit");
}

#[test]
fn dynamic_ripple_backward_shortens_and_stops_at_a_limit() {
    let mut s = demo();
    let (clip, end0) = select_first_cut(&mut s, "ripple");
    let rate = s.sequence_rate();
    let start0 = v1(&s)[0].1;
    let v1_end = |s: &Session| v1(s).last().unwrap().2;
    let dur0 = v1_end(&s);
    s.execute("trim.shuttle", json!({"direction": "reverse", "clock": 0.0})).unwrap();
    s.execute("trim.tick", json!({"clock": 0.25})).unwrap();
    let n = frames(&s, 0.25);
    assert_eq!(v1(&s)[0].2, end0 - rate.tick_of(n));
    assert_eq!(v1_end(&s), dur0 - rate.tick_of(n), "ripple pulls later material in");
    // keep going for a minute: the clip can't get shorter than one frame
    s.execute("trim.tick", json!({"clock": 600.0})).unwrap();
    let info = s.execute("trim.monitor", json!({})).unwrap();
    assert_eq!(info["dynamic"]["atLimit"], json!(true), "{info}");
    assert_eq!(info["dynamic"]["speed"], json!(0.0));
    let c = v1(&s).into_iter().find(|c| c.0 == clip).unwrap();
    assert_eq!(c.2 - c.1, rate.frame_duration(), "held at the one-frame limit");
    assert_eq!(c.1, start0);
    let r = s.execute("trim.shuttleStop", json!({})).unwrap();
    assert_eq!(r["label"], json!("Dynamic Ripple Trim"));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1_end(&s), dur0);
}

/// Each trim's undo step records its trim kind's id, which gives its History icon: from a Trim
/// Monitor nudge, a dynamic trim and a direct `timeline.trim`.
#[test]
fn trim_steps_record_their_trim_kind() {
    let last = |s: &Session| s.history.undo.last().and_then(|h| h.2.clone());
    for (kind, origin) in [("ripple", crate::trim::RIPPLE_TRIM_ORIGIN), ("roll", "timeline.roll"), ("trim", "timeline.trim")] {
        let mut s = demo();
        select_first_cut(&mut s, kind);
        s.execute("trim.nudge", json!({"frames": -2})).unwrap();
        assert_eq!(last(&s).as_deref(), Some(origin), "{kind} nudge");
        s.execute("trim.shuttle", json!({"direction": "reverse", "clock": 0.0})).unwrap();
        s.execute("trim.tick", json!({"clock": 0.25})).unwrap();
        assert_eq!(s.execute("trim.shuttleStop", json!({})).unwrap()["committed"], json!(true));
        assert_eq!(last(&s).as_deref(), Some(origin), "{kind} dynamic trim");
    }
    let mut s = demo();
    let clip = v1(&s)[0].0;
    s.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "ripple", "deltaFrames": -2})).unwrap();
    assert_eq!(last(&s).as_deref(), Some(crate::trim::RIPPLE_TRIM_ORIGIN), "a ripple drag");
    assert_eq!(s.command_origin, None, "the ripple id is not left behind");
    s.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "regular", "deltaFrames": -2})).unwrap();
    assert_eq!(last(&s).as_deref(), Some("timeline.trim"), "a regular drag");
}

#[test]
fn another_command_commits_first_and_cancel_restores() {
    let mut s = demo();
    let (left, cut) = select_first_cut(&mut s, "roll");
    let undo0 = s.history.undo.len();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.0})).unwrap();
    s.execute("trim.tick", json!({"clock": 0.5})).unwrap();
    // Undo mid-trim: the dynamic trim is committed, then undone as a single step
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.trim_play.dynamic.is_none());
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut);
    assert_eq!(s.history.undo.len(), undo0);
    assert_eq!(s.history.redo.last().unwrap().0, "Dynamic Rolling Edit");
    // Esc cancels without an undo step (and restores the counters)
    let shift0 = s.execute("trim.monitor", json!({})).unwrap()["outShift"].clone();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.0})).unwrap();
    s.execute("trim.tick", json!({"clock": 0.5})).unwrap();
    assert_ne!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut);
    s.execute("trim.cancelDynamic", json!({})).unwrap();
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == left).unwrap().2, cut);
    assert_eq!(s.history.undo.len(), undo0);
    assert_eq!(s.execute("trim.monitor", json!({})).unwrap()["outShift"], shift0);
    // K with nothing moved commits nothing
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.0})).unwrap();
    let r = s.execute("trim.shuttleStop", json!({"clock": 0.0})).unwrap();
    assert_eq!(r["committed"], json!(false));
    assert_eq!(s.history.undo.len(), undo0);
}

#[test]
fn play_around_loops_preroll_to_postroll() {
    let mut s = demo();
    let (_, cut) = select_first_cut(&mut s, "roll");
    let rate = s.sequence_rate();
    s.execute("prefs.set", json!({"values": {"playback.prerollSeconds": 1.0, "playback.postrollSeconds": 0.5}})).unwrap();
    let r = s.execute("trim.playAround", json!({"clock": 100.0})).unwrap();
    let start = rate.snap(cut - Tick::from_seconds_f64(1.0));
    let end = rate.snap(cut + Tick::from_seconds_f64(0.5));
    assert_eq!(r["start"], json!(start.0));
    assert_eq!(r["end"], json!(end.0));
    assert_eq!(s.playhead(), start);
    s.execute("trim.tick", json!({"clock": 101.0})).unwrap();
    assert_eq!(s.playhead(), rate.snap(start + Tick::from_seconds_f64(1.0)));
    // loops: 1.5 s later we're back at the start + (elapsed mod length)
    let len = (end - start).seconds();
    let el = 1.75 % len;
    s.execute("trim.tick", json!({"clock": 101.75})).unwrap();
    assert_eq!(s.playhead(), rate.snap(start + Tick::from_seconds_f64(el)));
    // trim buttons keep the loop running; other commands stop it
    s.execute("trim.forward", json!({})).unwrap();
    assert!(s.trim_play.around.is_some());
    s.execute("markers.add", json!({})).unwrap();
    assert!(s.trim_play.around.is_none());
    // playhead mode
    s.execute("prefs.set", json!({"key": "trim.playheadDeterminesLoop", "value": true})).unwrap();
    s.execute("playhead.set", json!({"time": (cut + rate.tick_of(48)).0})).unwrap();
    let r = s.execute("trim.playAround", json!({"clock": 0.0, "loop": false})).unwrap();
    assert_eq!(r["start"], json!(rate.snap(cut + rate.tick_of(48) - Tick::from_seconds_f64(1.0)).0));
    s.execute("trim.tick", json!({"clock": 5.0})).unwrap();
    assert!(s.trim_play.around.is_none(), "one-shot play-around stops at the postroll");
}

#[test]
fn trim_monitor_sides_and_shift_counters() {
    let mut s = demo();
    let c = v1(&s);
    s.execute("trim.selectEditPoint", json!({"clip": c[1].0, "edge": "in", "kind": "ripple"})).unwrap();
    let info = s.execute("trim.monitor", json!({})).unwrap();
    assert_eq!(info["outgoing"]["clip"], json!(c[0].0), "{info}");
    assert_eq!(info["incoming"]["clip"], json!(c[1].0));
    assert_eq!(info["outgoing"]["time"], json!((c[0].2 - s.sequence_rate().frame_duration()).0), "outgoing shows its last frame");
    assert_eq!(info["incoming"]["time"], json!(c[1].1));
    assert_eq!(info["edge"], json!("in"));
    s.execute("prefs.set", json!({"key": "trim.largeTrimOffset", "value": 3})).unwrap();
    s.execute("trim.forwardMany", json!({})).unwrap();
    s.execute("trim.forward", json!({})).unwrap();
    let info = s.execute("trim.monitor", json!({})).unwrap();
    assert_eq!(info["inShift"], json!(4), "large offset 3 + 1: {info}");
    assert_eq!(info["outShift"], json!(0), "a ripple In trim leaves the outgoing side alone");
    // a new selection starts new counters
    s.execute("trim.selectEditPoint", json!({"clip": c[1].0, "edge": "in", "kind": "roll"})).unwrap();
    assert_eq!(s.execute("trim.monitor", json!({})).unwrap()["inShift"], json!(0));
    // Apply Default Transitions to Selection at the edit point
    let r = s.execute("trim.applyDefaultTransition", json!({})).unwrap();
    assert_eq!(r["transitions"].as_array().unwrap().len(), 2, "picture and linked sound: {r}");
    let seq = s.execute("sequence.inspect", json!({})).unwrap();
    assert!(!seq["video"][0]["transitions"].as_array().unwrap().is_empty());
    assert!(!seq["audio"][0]["transitions"].as_array().unwrap().is_empty());
}

#[test]
fn extend_to_playhead_moves_each_unequal_out_point_to_the_playhead() {
    let mut s = demo();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let rate = s.sequence_rate();
    let q = s.active_sequence().unwrap();
    // a clip on V1 and the overlay on V2 that overlap in time but end at different frames
    let mut found = None;
    for a in &q.video_tracks[0].items {
        for b in &q.video_tracks[1].items {
            let (lo, hi) = (a.start.max(b.start), a.end().min(b.end()));
            if found.is_none() && a.end() != b.end() && hi - lo > rate.tick_of(2) {
                found = Some((a.id, b.id, lo + rate.tick_of(1)));
            }
        }
    }
    let (a, b, ph) = found.expect("demo has overlapping clips on V1 and V2 with different ends");
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.selectEditPoint", json!({"clip": a.0, "edge": "out", "kind": "trim"})).unwrap();
    s.execute("trim.selectEditPoint", json!({"clip": b.0, "edge": "out", "kind": "trim", "add": true})).unwrap();
    s.execute("trim.extendToPlayhead", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.find_item(a).unwrap().1.end(), ph);
    assert_eq!(q.find_item(b).unwrap().1.end(), ph);
}

/// #914: Trim by Frames on two selected edit points is one undo (and redo) step.
#[test]
fn multipoint_trim_by_frames_is_one_undo_step() {
    let mut s = demo();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let c = v1(&s);
    let (a, b) = (c[0], c[1]);
    s.execute("trim.selectEditPoint", json!({"clip": a.0, "edge": "out", "kind": "trim"})).unwrap();
    s.execute("trim.selectEditPoint", json!({"clip": b.0, "edge": "out", "kind": "trim", "add": true})).unwrap();
    let undo0 = s.history.undo.len();
    let d = s.sequence_rate().tick_of(-1);
    s.execute("trim.nudge", json!({"frames": -1})).unwrap();
    let q = s.active_sequence().unwrap();
    let a1 = q.find_item(ClipId(a.0)).unwrap().1.end();
    let b1 = q.find_item(ClipId(b.0)).unwrap().1.end();
    assert_eq!(a1, a.2 + d);
    assert_eq!(b1, b.2 + d);
    assert_eq!(s.history.undo.len(), undo0 + 1, "one undo step for both clips");
    s.execute("edit.undo", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.find_item(ClipId(a.0)).unwrap().1.end(), a.2);
    assert_eq!(q.find_item(ClipId(b.0)).unwrap().1.end(), b.2);
    s.execute("edit.redo", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.find_item(ClipId(a.0)).unwrap().1.end(), a1);
    assert_eq!(q.find_item(ClipId(b.0)).unwrap().1.end(), b1);
}

/// #653: the delta the Timeline previews while an edge is dragged is the one `timeline.trim`
/// applies on release: dragging the last clip's Out edge far past the end of its media stops at
/// the media's end instead of following the pointer.
#[test]
fn trim_delta_stops_at_the_end_of_the_media() {
    let mut s = demo();
    let last = *v1(&s).last().unwrap();
    let clip = ClipId(last.0);
    let far = Tick(3600 * filmcraft_time::TICKS_PER_SECOND);
    let shown = commands::trim_delta(&s, clip, filmcraft_edit::Edge::Out, filmcraft_edit::TrimMode::Regular, far).unwrap();
    assert!(Tick::ZERO < shown && shown < far, "clamped to the media left after the clip: {shown:?}");
    let r = s.execute("timeline.trim", json!({"clip": last.0, "edge": "out", "mode": "regular", "delta": far.0})).unwrap();
    assert_eq!(r["delta"], json!(shown.0), "the preview and the trim agree");
    let small = s.sequence_rate().frame_duration();
    let back = commands::trim_delta(&s, clip, filmcraft_edit::Edge::Out, filmcraft_edit::TrimMode::Regular, -small).unwrap();
    assert_eq!(back, -small, "a trim within the media is not clamped");
}

/// An overwrite trim of a selection answers with the delta it gave the clip that was dragged: here that clip stops where
/// the next selected clip begins, so the reply is its room, not the delta asked for.
#[test]
fn an_overwrite_trim_of_a_selection_answers_with_the_lead_clips_delta() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Overwrite reply"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 0, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 10, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = |f: i64| s.sequence_rate().tick_of(f).0;
    let (second, two, one) = (frame(25), frame(50), frame(25));
    for at in [0, second, two] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "time": at, "sourceIn": 0, "duration": one})).unwrap();
    }
    let ids: Vec<u64> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id.0).collect();
    let (a, c) = (ids[0], ids[2]);
    let r = s.execute("timeline.trim", json!({"clip": a, "edge": "out", "mode": "regular", "overwrite": true, "deltaFrames": 40, "clips": [a, c]})).unwrap();
    let q = s.active_sequence().unwrap();
    let end_a = q.find_item(filmcraft_project::ClipId(a)).unwrap().1.end();
    assert_eq!(end_a.0, two, "the dragged clip stops where the other selected clip begins");
    assert_eq!(r["delta"], json!(second), "and the reply is the delta it got, not the 40 frames asked for");
}

/// An overwrite trim never changes one clip of the set to make room for another: a clip shorter than a frame that ends
/// where the next selected clip begins is not grown over it to reach a whole frame.
#[test]
fn an_overwrite_trim_never_cuts_one_clip_of_the_set_for_another() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Set boundary"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 0, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 10, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    for at in [0, frame * 10] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "time": at, "sourceIn": 0, "duration": frame * 10})).unwrap();
    }
    let seq_id = s.state.active_sequence.unwrap();
    let (a, b) = {
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
        let items = &mut q.video_tracks[0].items;
        // the first clip: less than a frame long, ending where the second begins
        items[0].start = filmcraft_time::Tick(frame * 10 - frame / 2);
        items[0].duration = filmcraft_time::Tick(frame / 2);
        (items[0].id, items[1].id)
    };
    let before = s.active_sequence().unwrap().find_item(b).unwrap().1.clone();
    let (_, q) = commands::overwrite_trim_preview(&s, &[a, b], &[], a, filmcraft_edit::Edge::Out, filmcraft_time::Tick(frame * 3)).unwrap();
    let after = q.find_item(b).unwrap().1;
    assert_eq!((after.start, after.source_in), (before.start, before.source_in), "the second clip of the set keeps its head: only its own Out edge moves");
}

/// A link is trimmed as one: where the picture's growth to a frame would cut another clip of the set, its sound is left
/// as it is too.
#[test]
fn an_overwrite_trim_keeps_a_link_together_when_one_side_may_not_grow() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Linked boundary"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 10, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    for at in [0, frame * 10] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "time": at, "sourceIn": 0, "duration": frame * 10})).unwrap();
    }
    let seq_id = s.state.active_sequence.unwrap();
    let (a, sound, b) = {
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
        let items = &mut q.video_tracks[0].items;
        // the picture: less than a frame long, ending where the second picture of the set begins
        items[0].start = filmcraft_time::Tick(frame * 10 - frame / 2);
        items[0].duration = filmcraft_time::Tick(frame / 2);
        items[0].link = Some(7);
        let mut sound = items[0].clone();
        let (a, b) = (items[0].id, items[1].id);
        // its sound, as long and with room after it
        sound.id = ClipId(9_000_001);
        q.audio_tracks[0].items.push(sound.clone());
        (a, sound, b)
    };
    let (_, q) = commands::overwrite_trim_preview(&s, &[a, sound.id, b], &[], a, filmcraft_edit::Edge::Out, filmcraft_time::Tick(frame * 3)).unwrap();
    let after = q.find_item(sound.id).unwrap().1;
    assert_eq!((after.start, after.duration), (sound.start, sound.duration), "the sound stays with its picture");
    assert_eq!(q.find_item(a).unwrap().1.duration, filmcraft_time::Tick(frame / 2), "and the picture is left as it was");
}

/// The delta given back is the one the trim made: a clip shorter than a frame, in a trim that lengthens, grows to a whole
/// frame where that fits, and the answer is that growth.
#[test]
fn an_overwrite_trim_answers_with_the_growth_it_made() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Delta"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 0, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 10, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    for at in [0, frame * 10] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "time": at, "sourceIn": 0, "duration": frame * 10})).unwrap();
    }
    let seq_id = s.state.active_sequence.unwrap();
    let (a, b) = {
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
        let items = &mut q.video_tracks[0].items;
        // half a frame long, with half a frame of room before the second clip of the set
        items[0].start = filmcraft_time::Tick(frame * 9);
        items[0].duration = filmcraft_time::Tick(frame / 2);
        (items[0].id, items[1].id)
    };
    let (d, q) = commands::overwrite_trim_preview(&s, &[a, b], &[], a, filmcraft_edit::Edge::Out, filmcraft_time::Tick(frame * 3)).unwrap();
    let grown = q.find_item(a).unwrap().1.duration - filmcraft_time::Tick(frame / 2);
    assert!(grown > filmcraft_time::Tick::ZERO, "premise: the clip grew");
    assert_eq!(d, grown, "the answer is the growth made");
}

/// A session with two ten-frame pictures on V1 that share a cut at frame 10, the first cut down to its last half frame
/// (as a change of frame rate can leave it), and the second as long as `second` ticks: the ids and one frame.
fn half_frame_before_a_cut(second: impl Fn(i64) -> i64) -> (Session, ClipId, ClipId, i64) {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Half a frame"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 10, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    for at in [0, frame * 10] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "time": at, "sourceIn": 0, "duration": frame * 10})).unwrap();
    }
    let seq_id = s.state.active_sequence.unwrap();
    let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap().video_tracks[0].items;
    items[0].start = filmcraft_time::Tick(frame * 10 - frame / 2);
    items[0].duration = filmcraft_time::Tick(frame / 2);
    items[1].duration = filmcraft_time::Tick(second(frame));
    let (a, b) = (items[0].id, items[1].id);
    (s, a, b, frame)
}

/// Linked partners move by the same amount or not at all: a picture that alone would grow to a whole frame, into room
/// that is free, does not leave its sound behind. A pull that takes both sides as far moves both.
#[test]
fn an_overwrite_trim_leaves_a_link_whose_sides_would_move_apart() {
    let (mut s, a, b, frame) = half_frame_before_a_cut(|frame| frame * 10);
    let seq_id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
    // half a frame of room after the picture; its sound is a whole number of frames long and has room for more
    let picture = &mut q.video_tracks[0].items[0];
    picture.start = filmcraft_time::Tick(frame * 9);
    picture.link = Some(7);
    let mut sound = picture.clone();
    sound.id = ClipId(9_000_001);
    sound.start = filmcraft_time::Tick(frame * 5);
    sound.duration = filmcraft_time::Tick(frame * 4 + frame / 2);
    q.audio_tracks[0].items.push(sound.clone());
    let before = s.active_sequence().unwrap().clone();
    // by a quarter of a frame the picture alone would grow by half a frame, to a whole one; by three frames both sides
    // grow by the half frame there is up to the second clip
    for (pull, by) in [(frame / 4, 0), (frame * 3, frame / 2)] {
        let (d, q) = commands::overwrite_trim_preview(&s, &[a, sound.id, b], &[], a, filmcraft_edit::Edge::Out, filmcraft_time::Tick(pull)).unwrap();
        let moved = |id: ClipId| q.find_item(id).unwrap().1.end() - before.find_item(id).unwrap().1.end();
        let by = filmcraft_time::Tick(by);
        assert_eq!((moved(a), moved(sound.id)), (by, by), "pulled by {pull}: both sides alike");
        assert_eq!(d, by, "pulled by {pull}: the reply is what the picture did");
    }
}

/// Two clips of one link on the same track: neither is cut or removed to make room for the other.
#[test]
fn an_overwrite_trim_never_cuts_one_clip_of_a_link_for_another() {
    // the second clip long, and so short that the first one's growth to a frame would take it whole
    for second in [10.0, 0.5] {
        let (mut s, a, b, frame) = half_frame_before_a_cut(|frame| (frame as f64 * second) as i64);
        let seq_id = s.state.active_sequence.unwrap();
        for i in &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap().video_tracks[0].items {
            i.link = Some(7);
        }
        let before = s.active_sequence().unwrap().clone();
        for lead in [a, b] {
            let set = [lead, if lead == a { b } else { a }];
            let (d, q) = commands::overwrite_trim_preview(&s, &set, &[], lead, filmcraft_edit::Edge::Out, filmcraft_time::Tick(frame * 3)).unwrap();
            let span = |q: &filmcraft_project::Sequence, id: ClipId| q.find_item(id).map(|(_, i)| (i.start, i.duration, i.source_in));
            assert_eq!((span(&q, a), span(&q, b)), (span(&before, a), span(&before, b)), "{second} frames, lead {lead:?}: the link stays as it was");
            assert_eq!(d, filmcraft_time::Tick::ZERO, "{second} frames, lead {lead:?}");
        }
    }
}

/// A clip named in `keep` is neither trimmed nor gone over: the edge stops where it begins, and a clip that would have to
/// grow over it to reach a whole frame stays as it is.
#[test]
fn an_overwrite_trim_never_goes_over_a_kept_clip() {
    let (mut s, a, b, frame) = half_frame_before_a_cut(|frame| frame * 10);
    let span = |q: &filmcraft_project::Sequence, id: ClipId| q.find_item(id).map(|(_, i)| (i.start, i.duration, i.source_in));
    let before = s.active_sequence().unwrap().clone();
    let trim = |keep: &[u64]| json!({"clip": a.0, "edge": "out", "overwrite": true, "deltaFrames": 3, "clips": [a.0], "keep": keep});
    let r = s.execute("timeline.trim", trim(&[b.0])).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!((span(q, a), span(q, b)), (span(&before, a), span(&before, b)), "no room for a whole frame");
    assert_eq!(r["delta"], json!(0));
    // two frames of room
    let seq_id = s.state.active_sequence.unwrap();
    let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap().video_tracks[0].items;
    items[0].start = filmcraft_time::Tick(frame * 7);
    items[0].duration = filmcraft_time::Tick(frame);
    let r = s.execute("timeline.trim", trim(&[b.0])).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!((q.find_item(a).unwrap().1.end().0, span(q, b)), (frame * 10, span(&before, b)), "the edge stops where the kept clip begins");
    assert_eq!(r["delta"], json!(frame * 2));
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("timeline.trim", trim(&[])).unwrap();
    assert_eq!(s.active_sequence().unwrap().find_item(b).unwrap().1.start.0, frame * 11, "without `keep` it goes over the clip");
}

/// A shorter clip leaves the cut it shared, so the edit takes the transition across it away: the preview has to say so
/// before the release does it.
#[test]
fn an_overwrite_trim_preview_has_the_transitions_the_edit_leaves() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let ids = |q: &filmcraft_project::Sequence| q.all_tracks().flat_map(|t| &t.transitions).map(|t| (t.id, t.start, t.end())).collect::<Vec<_>>();
    let before = s.active_sequence().unwrap().clone();
    let (across, clip) =
        before.all_tracks().flat_map(|t| &t.transitions).find_map(|t| t.to.and(t.from).map(|from| (t.id, from))).expect("a transition across a cut");
    let shorter = -s.sequence_rate().tick_of(5);
    let (_, shown) = commands::overwrite_trim_preview(&s, &[clip], &[], clip, filmcraft_edit::Edge::Out, shorter).unwrap();
    s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "delta": shorter.0, "overwrite": true, "clips": [clip.0]})).unwrap();
    let after = ids(s.active_sequence().unwrap());
    assert!(!after.iter().any(|t| t.0 == across), "premise: the edit takes the transition away");
    assert_eq!(ids(&shown), after);
}

/// The active sequence, to change in place before a trim.
fn sequence_mut(s: &mut Session) -> &mut filmcraft_project::Sequence {
    let seq_id = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap()
}

/// Two pictures on V1, `first` and `second` as (start, length) in half frames, each starting ten frames into its media,
/// and a third clip like the first on A1, linked to nothing.
fn two_pictures_and_a_sound(first: (i64, i64), second: (i64, i64)) -> (Session, ClipId, ClipId, ClipId, i64) {
    let (mut s, a, b, frame) = half_frame_before_a_cut(|frame| frame * 10);
    let q = sequence_mut(&mut s);
    for (item, (start, length)) in q.video_tracks[0].items.iter_mut().zip([first, second]) {
        item.start = filmcraft_time::Tick(start * frame / 2);
        item.duration = filmcraft_time::Tick(length * frame / 2);
        item.source_in = filmcraft_time::Tick(frame * 10);
    }
    let mut sound = q.video_tracks[0].items[0].clone();
    sound.id = ClipId(9_000_001);
    q.audio_tracks[0].items.push(sound.clone());
    (s, a, b, sound.id, frame)
}

/// A clip shorter than a frame has nothing to give: with one in the set, a trim that shortens moves no clip. It never
/// turns round and grows the others over the clips beside them.
#[test]
fn a_clip_shorter_than_a_frame_never_turns_a_trim_round() {
    for (edge, name, by) in [(filmcraft_edit::Edge::Out, "out", -5), (filmcraft_edit::Edge::In, "in", 5)] {
        let (mut s, a, b, sound, frame) = two_pictures_and_a_sound((0, 20), (20, 20));
        let short = &mut sequence_mut(&mut s).audio_tracks[0].items[0];
        short.duration = filmcraft_time::Tick(frame / 2);
        short.source_in = filmcraft_time::Tick::ZERO;
        let before = s.active_sequence().unwrap().clone();
        let picture = if name == "out" { a } else { b };
        let (d, shown) = commands::overwrite_trim_preview(&s, &[picture, sound], &[], picture, edge, filmcraft_time::Tick(by * frame)).unwrap();
        assert_eq!(d, filmcraft_time::Tick::ZERO, "{name}");
        assert_eq!(shown, before, "{name}: no clip of the set or beside it changes");
        for params in [
            json!({"clip": picture.0, "edge": name, "deltaFrames": by, "overwrite": true, "clips": [picture.0, sound.0]}),
            json!({"clip": sound.0, "edge": name, "deltaFrames": by}),
        ] {
            let r = s.execute("timeline.trim", params.clone()).unwrap();
            assert_eq!(r["delta"], json!(0), "{params}");
            assert_eq!(s.active_sequence().unwrap(), &before, "{params}");
        }
    }
}

/// Either edge stops at a clip of the set, or at one of `keep`, on its side of the track.
#[test]
fn an_overwrite_trim_stops_at_a_selected_or_kept_clip_on_both_sides() {
    use filmcraft_edit::Edge;
    for edge in [Edge::Out, Edge::In] {
        for kept in [false, true] {
            // two frames between the pictures
            let (s, a, b, _, frame) = two_pictures_and_a_sound((10, 16), (30, 20));
            let (lead, other, by) = if edge == Edge::Out { (a, b, 1) } else { (b, a, -1) };
            let before = s.active_sequence().unwrap().find_item(other).unwrap().1.clone();
            let (clips, keep) = if kept { (vec![lead], vec![other]) } else { (vec![lead, other], vec![]) };
            let (d, q) = commands::overwrite_trim_preview(&s, &clips, &keep, lead, edge, filmcraft_time::Tick(by * 5 * frame)).unwrap();
            assert_eq!(d.0, by * 2 * frame, "{edge:?}, kept {kept}");
            let after = q.find_item(other).unwrap().1;
            if kept {
                assert_eq!(after, &before, "{edge:?}");
            } else if edge == Edge::Out {
                assert_eq!((after.start, after.source_in), (before.start, before.source_in), "its head stays");
            } else {
                assert_eq!(after.end(), before.end(), "its tail stays");
            }
        }
    }
}

/// A clip on a locked track stays, and takes no room from its linked partner: the picture of a locked sound moves by the
/// whole delta even where the sound touches another clip of the set.
#[test]
fn a_locked_partner_takes_no_room_from_an_overwrite_trim() {
    let (mut s, a, _, sound, frame) = two_pictures_and_a_sound((0, 20), (20, 20));
    let q = sequence_mut(&mut s);
    q.video_tracks[0].items[0].link = Some(7);
    let track = &mut q.audio_tracks[0];
    track.items[0].link = Some(7);
    let mut next = track.items[0].clone();
    next.id = ClipId(9_000_002);
    next.link = None;
    next.start = track.items[0].end();
    track.items.push(next.clone());
    track.locked = true;
    let before = s.active_sequence().unwrap().clone();
    let three = filmcraft_time::Tick(frame * 3);
    let (d, q) = commands::overwrite_trim_preview(&s, &[a, sound, next.id], &[], a, filmcraft_edit::Edge::Out, three).unwrap();
    assert_eq!(d, three);
    assert_eq!(q.find_item(a).unwrap().1.end(), before.find_item(a).unwrap().1.end() + three);
    assert_eq!(q.audio_tracks, before.audio_tracks, "nothing on the locked track changes");
}

/// A picture that stops at another clip of the set stops on a frame, also where that clip begins between two frames.
#[test]
fn an_overwrite_trim_stops_a_picture_on_a_whole_frame() {
    // two and a half frames between the pictures
    let (s, a, b, _, frame) = two_pictures_and_a_sound((0, 20), (25, 20));
    let (d, _) = commands::overwrite_trim_preview(&s, &[a, b], &[], a, filmcraft_edit::Edge::Out, filmcraft_time::Tick(frame * 5)).unwrap();
    assert_eq!(d.0, frame * 2);
}

/// An edge that lies between two frames goes all the way up to a kept clip, and pulling it further never moves it back.
#[test]
fn an_overwrite_trim_takes_an_edge_between_two_frames_up_to_a_kept_clip() {
    use filmcraft_edit::Edge;
    use filmcraft_time::Tick;
    // the grabbed edge at a half frame, the kept clip a frame and a half away on a whole frame, or two frames away at a
    // half frame: `room` quarters of a frame
    let cases = [(Edge::Out, (0, 21), (24, 20), 6), (Edge::In, (0, 20), (23, 20), 6), (Edge::Out, (0, 21), (25, 20), 8), (Edge::In, (0, 21), (25, 20), 8)];
    for (edge, first, second, room) in cases {
        let (s, a, b, _, frame) = two_pictures_and_a_sound(first, second);
        let (lead, kept, sign) = if edge == Edge::Out { (a, b, 1) } else { (b, a, -1) };
        // the pull and the move, in quarters of a frame
        for pull in [4, 5, 6, 7, 8, 9, 10, 40] {
            let moved = room.min(pull);
            let quarters = |n: i64| Tick(sign * n * frame / 4);
            let (d, q) = commands::overwrite_trim_preview(&s, &[lead], &[kept], lead, edge, quarters(pull)).unwrap();
            assert_eq!(d, quarters(moved), "{edge:?}, room {room}, pulled by {pull}");
            assert_eq!(q.find_item(kept).unwrap().1, s.active_sequence().unwrap().find_item(kept).unwrap().1, "{edge:?}, pulled by {pull}");
        }
    }
}

/// The result of a trim of a set does not depend on the order its clips are named in: a link held by another clip of the set
/// goes as far as it may, also where a clip named after it runs out of media and shortens the trim.
#[test]
fn an_overwrite_trim_of_a_set_does_not_depend_on_its_order() {
    use filmcraft_edit::Edge;
    use filmcraft_time::Tick;
    for (edge, first, second) in [(Edge::Out, (0, 20), (25, 20)), (Edge::In, (15, 20), (40, 20))] {
        // two and a half frames between the pictures
        let (mut s, a, b, sound, frame) = two_pictures_and_a_sound(first, second);
        let quarters = |n: i64| Tick(n * frame / 4);
        let (held, lead, sign) = if edge == Edge::Out { (a, b, 1) } else { (b, a, -1) };
        // ten seconds of media at 25 frames a second, `left` of it past the edge
        let source_in = |length: Tick, left: Tick| if edge == Edge::Out { Tick(frame * 250) - length - left } else { left };
        let q = sequence_mut(&mut s);
        for (id, left) in [(held, 9), (lead, 10)] {
            let item = q.video_tracks[0].items.iter_mut().find(|i| i.id == id).unwrap();
            item.source_in = source_in(item.duration, quarters(left));
        }
        let picture = q.video_tracks[0].items.iter_mut().find(|i| i.id == held).unwrap();
        picture.link = Some(7);
        let mut partner = picture.clone();
        partner.id = sound;
        partner.source_in = source_in(partner.duration, quarters(80));
        q.audio_tracks[0].items = vec![partner];
        let before = s.active_sequence().unwrap().clone();
        for set in [[held, sound, lead], [lead, held, sound], [sound, lead, held]] {
            let (d, q) = commands::overwrite_trim_preview(&s, &set, &[], lead, edge, quarters(20 * sign)).unwrap();
            assert_eq!(d, quarters(10 * sign), "{edge:?}, {set:?}");
            for (id, by) in [(held, 8), (sound, 8), (lead, 10)] {
                let mut want = before.find_item(id).unwrap().1.clone();
                filmcraft_edit::move_edge(&mut want, edge, quarters(by * sign), true);
                assert_eq!(q.find_item(id).unwrap().1, &want, "{edge:?}, {set:?}, {id:?}");
            }
        }
    }
}

/// A `clips` or `keep` that cannot be read, or that names a clip the sequence does not have, refuses the trim: it never
/// goes over a clip the caller meant to protect.
#[test]
fn an_overwrite_trim_refuses_a_set_it_cannot_read() {
    let (mut s, a, b, _, _) = two_pictures_and_a_sound((0, 20), (20, 20));
    let before = s.active_sequence().unwrap().clone();
    let no_clip = 987_654_321;
    for (name, value) in [
        ("keep", json!(b.0)),
        ("keep", json!([b.0.to_string()])),
        ("keep", json!([b.0, no_clip])),
        ("keep", json!([a.0])),
        ("clips", json!(a.0)),
        ("clips", json!([a.0, b.0.to_string()])),
        ("clips", json!([a.0, no_clip])),
    ] {
        let mut params = json!({"clip": a.0, "edge": "out", "overwrite": true, "deltaFrames": 3});
        params[name] = value;
        assert!(s.execute("timeline.trim", params.clone()).is_err(), "{params}");
        assert_eq!(s.active_sequence().unwrap(), &before, "{params}");
    }
}

/// A clip named in `keep` is not trimmed, even as the linked partner of the clip that is.
#[test]
fn an_overwrite_trim_leaves_a_kept_partner_as_it_is() {
    let (mut s, a, _, sound, frame) = two_pictures_and_a_sound((0, 20), (20, 20));
    let q = sequence_mut(&mut s);
    q.video_tracks[0].items[0].link = Some(7);
    q.audio_tracks[0].items[0].link = Some(7);
    let before = s.active_sequence().unwrap().find_item(sound).unwrap().1.clone();
    for clips in [None, Some(json!([a.0, sound.0]))] {
        let mut params = json!({"clip": a.0, "edge": "out", "overwrite": true, "deltaFrames": -3, "keep": [sound.0]});
        if let Some(clips) = clips {
            params["clips"] = clips;
        }
        let r = s.execute("timeline.trim", params.clone()).unwrap();
        assert_eq!(r["delta"], json!(-3 * frame), "{params}");
        assert_eq!(s.active_sequence().unwrap().find_item(sound).unwrap().1, &before, "{params}");
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// A clip that another of the set holds in place does not stop the others at the end of its own media, which it does not
/// reach. One with room left does: all stop with it.
#[test]
fn an_overwrite_trim_counts_only_the_media_a_clip_can_reach() {
    use filmcraft_edit::Edge;
    use filmcraft_time::Tick;
    // quarters of a frame: between the two clips, the media the held one has left (less than none: it plays past the
    // end of its media), and how far each of them goes when the other is pulled by five frames
    let cases = [(0, 0, 0, 20), (0, 8, 0, 20), (0, -8, 0, 20), (8, 8, 8, 20), (10, 9, 8, 20), (12, 8, 8, 8)];
    for (edge, name) in [(Edge::Out, "out"), (Edge::In, "in")] {
        for linked in [false, true] {
            for (gap, left, held_by, lead_by) in cases {
                let (mut s, a, b, sound, frame) = two_pictures_and_a_sound((40, 20), (60, 20));
                let quarters = |n: i64| Tick(n * frame / 4);
                let (held, lead, sign) = if edge == Edge::Out { (a, b, 1) } else { (b, a, -1) };
                let q = sequence_mut(&mut s);
                // the grabbed edges stay on a frame
                match edge {
                    Edge::Out => q.video_tracks[0].items[1].start += quarters(gap),
                    Edge::In => q.video_tracks[0].items[0].start -= quarters(gap),
                }
                let item = q.video_tracks[0].items.iter_mut().find(|i| i.id == held).unwrap();
                // ten seconds of media at 25 frames a second
                item.source_in = if edge == Edge::Out { Tick(frame * 250) - item.duration - quarters(left) } else { quarters(left) };
                let mut set = vec![lead, held];
                if linked {
                    item.link = Some(7);
                    // its sound has no clip of the set beside it
                    let mut partner = item.clone();
                    partner.id = sound;
                    q.audio_tracks[0].items = vec![partner];
                    set.push(sound);
                } else {
                    q.audio_tracks[0].items.clear();
                }
                let before = s.active_sequence().unwrap().clone();
                let case = format!("{name}, linked {linked}, {gap} between, {left} left");
                let by = quarters(20 * sign);
                let (d, shown) = commands::overwrite_trim_preview(&s, &set, &[], lead, edge, by).unwrap();
                let ids: Vec<u64> = set.iter().map(|c| c.0).collect();
                let r = s.execute("timeline.trim", json!({"clip": lead.0, "edge": name, "delta": by.0, "overwrite": true, "clips": ids})).unwrap();
                assert_eq!((d, &r["delta"]), (quarters(lead_by * sign), &json!(d.0)), "{case}");
                for q in [&shown, s.active_sequence().unwrap()] {
                    for (n, id) in set.iter().enumerate() {
                        let mut want = before.find_item(*id).unwrap().1.clone();
                        filmcraft_edit::move_edge(&mut want, edge, quarters(sign * if n == 0 { lead_by } else { held_by }), true);
                        assert_eq!(q.find_item(*id).unwrap().1, &want, "{case}, clip {n}");
                    }
                }
            }
        }
    }
}
