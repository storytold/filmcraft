//! Selecting a gap between clips and closing it with Delete / Backspace / Ripple Delete (#648, #668):
//! `timeline.selectGap` selects the empty time on one track, `edit.clear` and `edit.rippleDelete`
//! close it as one "Ripple Delete" undo step.

use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

use crate::{GapSelection, Session};

fn range(s: &Session, c: ClipId) -> (Tick, Tick) {
    s.active_sequence().unwrap().find_item(c).map(|(_, i)| (i.start, i.end())).unwrap()
}

/// Two 48-frame clips (pictures on V1, linked sounds on A1) placed at `frames`.
fn two_clips(s: &mut Session, frames: [i64; 2]) -> [(ClipId, ClipId); 2] {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Gaps", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for f in frames {
        s.execute("timeline.place", json!({"item": item.0, "frame": f, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
    }
    s.execute("edit.deselectAll", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    [0, 1].map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id))
}

#[test]
fn clicking_between_two_clips_selects_the_gap_and_delete_closes_it() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, sound2)] = two_clips(&mut s, [0, 96]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let (f48, f60, f96) = (f(48), f(60), f(96));
    s.execute("timeline.select", json!({"clips": [picture1.0]})).unwrap();
    let before = s.project.clone();

    let r = s.execute("timeline.selectGap", json!({"track": "V1", "time": f60.0})).unwrap();
    assert_eq!(r, json!({"track": s.active_sequence().unwrap().video_tracks[0].id.0, "start": f48.0, "end": f96.0}));
    assert!(s.state.selection.is_empty(), "the gap replaces the clip selection");
    assert!(s.is_enabled("edit.clear") && s.is_enabled("edit.rippleDelete"), "Delete and Ripple Delete apply to the gap");

    // Delete / Backspace
    s.execute("edit.clear", json!({})).unwrap();
    assert_eq!(range(&s, picture2), (f48, f96), "the next clip moves up into the gap");
    assert_eq!(range(&s, sound2), (f48, f96), "and its sound with it");
    assert_eq!(range(&s, picture1).0, Tick::ZERO, "the clip before stays");
    assert!(s.state.gap_selection.is_none(), "the gap is gone");
    s.active_sequence().unwrap().check().unwrap();

    assert_eq!(s.undo().as_deref(), Some("Ripple Delete"), "one undo step");
    assert_eq!(*s.project, *before);
}

#[test]
fn ripple_delete_closes_a_selected_gap_too() {
    let mut s = Session::default();
    let [_, (picture2, _)] = two_clips(&mut s, [0, 96]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    s.execute("timeline.selectGap", json!({"track": "A1", "frame": 50})).unwrap();
    s.execute("edit.rippleDelete", json!({})).unwrap();
    assert_eq!(range(&s, picture2).0, f(48));
}

#[test]
fn the_empty_time_before_the_first_clip_is_a_gap() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, _)] = two_clips(&mut s, [24, 72]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let r = s.execute("timeline.selectGap", json!({"track": "V1", "frame": 5})).unwrap();
    assert_eq!((r["start"].clone(), r["end"].clone()), (json!(0), json!(f(24).0)));
    s.execute("edit.clear", json!({})).unwrap();
    assert_eq!((range(&s, picture1).0, range(&s, picture2).0), (Tick::ZERO, f(48)));
}

#[test]
fn empty_time_after_the_last_clip_is_not_a_gap() {
    let mut s = Session::default();
    two_clips(&mut s, [0, 96]);
    assert!(s.execute("timeline.selectGap", json!({"track": "V1", "frame": 400})).is_err());
    assert!(s.execute("timeline.selectGap", json!({"track": "V1", "frame": 10})).is_err(), "inside a clip");
    assert!(s.state.gap_selection.is_none());
    assert!(!s.is_enabled("edit.clear"), "nothing to delete");
}

#[test]
fn selecting_a_clip_or_deselecting_all_drops_the_gap() {
    let mut s = Session::default();
    let [(picture1, _), _] = two_clips(&mut s, [0, 96]);
    s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).unwrap();
    s.execute("timeline.select", json!({"clips": [picture1.0]})).unwrap();
    assert!(s.state.gap_selection.is_none());
    s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    assert!(s.state.gap_selection.is_none());
}

/// An edit that fills the gap leaves no gap selected; Delete then removes nothing it should not.
#[test]
fn an_edit_that_changes_the_gap_drops_it() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, _)] = two_clips(&mut s, [0, 96]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).unwrap();
    s.execute("timeline.trim", json!({"clip": picture1.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
    assert!(s.state.gap_selection.is_none(), "the gap changed");
    assert!(s.execute("edit.clear", json!({})).is_err());
    assert_eq!(range(&s, picture2).0, f(96), "nothing moved");
}

/// A stale selection (set from outside, as the control channel can) is refused, not acted on.
#[test]
fn a_stale_gap_is_refused() {
    let mut s = Session::default();
    let [_, (picture2, _)] = two_clips(&mut s, [0, 96]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let track = s.active_sequence().unwrap().video_tracks[0].id;
    s.state.gap_selection = Some(GapSelection { track, range: filmcraft_time::TimeRange::from_bounds(f(10), f(20)) });
    assert!(s.execute("edit.clear", json!({})).is_err());
    assert!(s.state.gap_selection.is_none());
    assert_eq!(range(&s, picture2).0, f(96));
}

#[test]
fn a_gap_on_a_locked_track_cannot_be_selected_or_closed() {
    let mut s = Session::default();
    let [_, (picture2, _)] = two_clips(&mut s, [0, 96]);
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    assert!(s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).is_err());
    // Sequence ▸ Close Gap moved the other tracks while the locked one stayed put
    assert!(s.execute("sequence.closeGap", json!({"track": "V1", "frame": 60})).is_err());
    assert_eq!(range(&s, picture2).0, f(96));
    let sound2 = s.active_sequence().unwrap().audio_tracks[0].items[1].id;
    assert_eq!(range(&s, sound2).0, f(96), "the unlocked sound stays in sync");
}

#[test]
fn hostile_select_gap_parameters_are_errors() {
    let mut s = Session::default();
    assert!(s.execute("timeline.selectGap", json!({"track": "V1", "frame": 1})).is_err(), "no sequence");
    two_clips(&mut s, [0, 96]);
    for p in [
        json!({}),
        json!({"track": "V1"}),
        json!({"frame": 60}),
        json!({"track": "V99", "frame": 60}),
        json!({"track": 999_999, "frame": 60}),
        json!({"track": "V1", "time": i64::MAX}),
        json!({"track": "V1", "time": i64::MIN}),
        json!({"track": "V1", "frame": i64::MAX}),
        json!({"track": "V1", "seconds": f64::MAX}),
        json!({"track": [], "frame": "x"}),
    ] {
        let _ = s.execute("timeline.selectGap", p);
    }
    assert!(s.state.gap_selection.is_none());
}

#[test]
fn the_gap_selection_is_part_of_the_ui_state() {
    let mut s = Session::default();
    two_clips(&mut s, [0, 96]);
    s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).unwrap();
    let v = serde_json::to_value(&s.state).unwrap();
    let back: crate::EditorState = serde_json::from_value(v).unwrap();
    assert_eq!(back.gap_selection, s.state.gap_selection);
}

#[test]
fn close_gap_is_available_for_custom_shortcuts() {
    let mut s = Session::default();
    let rows = s.execute("shortcuts.list", json!({"query":"Close Gap"})).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], "sequence.closeGap");
    assert!(rows[0]["shortcuts"].as_array().unwrap().is_empty(), "no new default binding");
    s.execute("shortcuts.set", json!({"command":"sequence.closeGap","keys":"Alt+Shift+F8"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.closeGap").as_deref(), Some("Alt+Shift+F8"));
}

#[test]
fn close_gap_without_params_closes_selected_gap_in_one_undo_step() {
    let mut s = Session::default();
    let [(first, _), (second, sound)] = two_clips(&mut s, [0, 96]);
    let frame = s.sequence_rate().tick_of(48);
    s.execute("timeline.selectGap", json!({"track":"V1","frame":60})).unwrap();
    let before = serde_json::to_value(&s.project).unwrap();
    let undo = s.history.undo.len();
    assert_eq!(s.execute("sequence.closeGap", json!({})).unwrap(), serde_json::Value::Null);
    assert_eq!(range(&s, first).0, Tick::ZERO);
    assert_eq!(range(&s, second).0, frame);
    assert_eq!(range(&s, sound).0, frame);
    assert!(s.state.gap_selection.is_none());
    assert_eq!(s.history.undo.len(), undo + 1);
    let after = serde_json::to_value(&s.project).unwrap();
    s.undo();
    assert_eq!(serde_json::to_value(&s.project).unwrap(), before);
    s.redo();
    assert_eq!(serde_json::to_value(&s.project).unwrap(), after);
}

#[test]
fn close_gap_rejects_invalid_context_and_explicit_parameters_without_editing() {
    let mut s = Session::default();
    two_clips(&mut s, [0, 96]);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    s.execute("timeline.selectGap", json!({"track":"V1","frame":60})).unwrap();
    for params in [json!({"track":null}), json!({"track":false}), json!({"track":"V99","frame":60}), json!({"time":1})] {
        assert!(s.execute("sequence.closeGap", params).is_err(), "invalid explicit requests must not fall back to the selected gap");
        assert!(std::sync::Arc::ptr_eq(&before, &s.project));
        assert_eq!(s.history.undo.len(), undo);
    }
    let selected = s.state.gap_selection.unwrap();
    s.state.gap_selection.as_mut().unwrap().range.duration += Tick(1);
    assert!(s.execute("sequence.closeGap", json!({})).is_err(), "a stale span cannot close a different gap");
    assert!(s.state.gap_selection.is_none());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
    s.execute("timeline.setTrack", json!({"track":"V1","locked":true})).unwrap();
    s.state.gap_selection = Some(selected);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err(), "locking a selected gap must protect both picture and sound");
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

/// 48-frame clips (pictures on V1, linked sounds on A1) placed at `frames`, in that order.
fn clips_at(s: &mut Session, frames: &[i64]) -> Vec<(ClipId, ClipId)> {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Gaps", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for f in frames {
        s.execute("timeline.place", json!({"item": item.0, "frame": f, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
    }
    s.execute("edit.deselectAll", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    (0..frames.len()).map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id)).collect()
}

/// #1986: Sequence ▸ Close Gap with no gap selected closes every gap in the sequence, on picture and
/// sound alike, in one undo step (Premiere's Close Gap).
#[test]
fn close_gap_without_a_selected_gap_closes_every_gap_in_one_undo_step() {
    let mut s = Session::default();
    let clips = clips_at(&mut s, &[24, 96, 200]);
    let rate = s.sequence_rate();
    let at = |f: i64| rate.tick_of(f);
    let (zero, f48, f96) = (Tick::ZERO, at(48), at(96));
    let before = serde_json::to_value(&s.project).unwrap();
    let undo = s.history.undo.len();
    let r = s.execute("sequence.closeGap", json!({})).unwrap();
    assert_eq!(r["gaps"], json!(3), "the leading gap and the two between the clips: {r}");
    for ((picture, sound), start) in clips.iter().zip([zero, f48, f96]) {
        assert_eq!(range(&s, *picture).0, start);
        assert_eq!(range(&s, *sound).0, start, "sound stays with its picture");
    }
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    s.undo();
    assert_eq!(serde_json::to_value(&s.project).unwrap(), before);
}

/// With In and Out set, only the gaps that lie between them close.
#[test]
fn close_gap_without_a_selected_gap_only_closes_gaps_between_in_and_out() {
    let mut s = Session::default();
    let clips = clips_at(&mut s, &[0, 96, 200]);
    let rate = s.sequence_rate();
    let at = |f: i64| rate.tick_of(f);
    s.execute("markers.markIn", json!({"time": at(140).0})).unwrap();
    s.execute("markers.markOut", json!({"time": at(260).0})).unwrap();
    let r = s.execute("sequence.closeGap", json!({})).unwrap();
    assert_eq!(r["gaps"], json!(1), "{r}");
    assert_eq!(range(&s, clips[0].0).0, Tick::ZERO);
    assert_eq!(range(&s, clips[1].0).0, at(96), "the gap before In stays");
    assert_eq!(range(&s, clips[2].0).0, at(144), "the gap between In and Out closed");
}

/// Nothing to close, or a locked track that would be left behind: an error and no edit.
#[test]
fn close_gap_without_a_selected_gap_refuses_without_editing() {
    let mut s = Session::default();
    clips_at(&mut s, &[0, 48]);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err(), "no gaps");
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);

    let mut s = Session::default();
    clips_at(&mut s, &[0, 96]);
    s.execute("timeline.setTrack", json!({"track":"A1","locked":true})).unwrap();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err(), "A1 is locked and has a clip after the gap");
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

/// Continuous linked footage on V1/A1, with two internal gaps above it (#5326).
fn layered_clips(track: &str, fill_sound_gap: bool) -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Layers", "video": 3, "audio": 2})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    let dur = s.sequence_rate().tick_of(48).0;
    for (video, audio, frames) in [("V1", "A1", &[0, 48, 96, 144, 192, 240][..]), (track, "A2", &[24, 120, 216][..])] {
        for frame in frames {
            let p = json!({"item": item.0, "track": video, "audioTrack": audio, "frame": frame, "sourceIn": dur, "duration": dur});
            s.execute("timeline.place", p).unwrap();
        }
    }
    if fill_sound_gap {
        let p = json!({"item": item.0, "track": "A2", "frame": 72, "sourceIn": dur, "duration": dur});
        s.execute("timeline.place", p).unwrap();
    }
    s.execute("edit.deselectAll", json!({})).unwrap();
    s
}

#[test]
fn close_gap_packs_upper_clips_with_their_sound_above_continuous_footage() {
    for (track, index) in [("V2", 1), ("V3", 2)] {
        let mut s = layered_clips(track, false);
        let before = s.project.clone();
        let undo = s.history.undo.len();
        let rate = s.sequence_rate();
        let result = s.execute("sequence.closeGap", json!({})).unwrap();
        assert_eq!(result, json!({"gaps": 2, "closed": rate.tick_of(96).0}));
        let q = s.active_sequence().unwrap();
        let old = before.sequence(s.state.active_sequence.unwrap()).unwrap();
        assert_eq!(q.video_tracks[0], old.video_tracks[0]);
        assert_eq!(q.audio_tracks[0], old.audio_tracks[0]);
        for (n, frame) in [24, 72, 120].into_iter().enumerate() {
            let picture = &q.video_tracks[index].items[n];
            let sound = &q.audio_tracks[1].items[n];
            assert_eq!(picture.start, rate.tick_of(frame));
            assert!(picture.link.is_some());
            assert_eq!(picture.link, sound.link);
            assert_eq!(sound.start, picture.start);
        }
        assert_eq!(s.history.undo.len(), undo + 1);
        s.undo();
        assert_eq!(serde_json::to_value(&s.project).unwrap(), serde_json::to_value(&before).unwrap());
    }
}

fn place_overlay(s: &mut Session, frame: i64, frames: i64) {
    let item = s.active_sequence().unwrap().video_tracks[1].items[0].item;
    let duration = s.sequence_rate().tick_of(frames).0;
    s.execute("timeline.place", json!({"item": item.0, "track": "V3", "audio": false, "frame": frame, "duration": duration})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
}

#[test]
fn close_gap_shared_overlays_leave_staggered_shots_in_place() {
    let mut s = layered_clips("V2", false);
    for frame in [72, 168] {
        place_overlay(&mut s, frame, 48);
    }
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

#[test]
fn close_gap_shared_overlays_carry_a_stacked_title_with_its_shot_and_sound() {
    let mut s = layered_clips("V2", false);
    place_overlay(&mut s, 222, 24);
    let before = s.project.clone();
    let rate = s.sequence_rate();
    let result = s.execute("sequence.closeGap", json!({})).unwrap();
    assert_eq!(result, json!({"gaps": 2, "closed": rate.tick_of(96).0}));
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[1].items[2].start, rate.tick_of(120));
    assert_eq!(q.audio_tracks[1].items[2].start, rate.tick_of(120));
    assert_eq!(q.video_tracks[2].items[0].start, rate.tick_of(126));
    s.undo();
    assert_eq!(s.project.to_json(), before.to_json());
    s.redo();
    assert_eq!(s.active_sequence().unwrap().video_tracks[2].items[0].start, rate.tick_of(126));
}

#[test]
fn close_gap_does_not_open_a_gap_at_a_cut_across_the_background_end() {
    let mut s = layered_clips("V2", false);
    let rate = s.sequence_rate();
    s.edit_sequence("Cut to the foreground at frame 192", |q, _, _| {
        q.video_tracks[0].items.truncate(4);
        q.audio_tracks[0].items.truncate(4);
        q.video_tracks[1].items[2].start = rate.tick_of(168);
        q.audio_tracks[1].items[2].start = rate.tick_of(168);
        Ok(())
    })
    .unwrap();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

#[test]
fn close_gap_inside_the_marks_does_not_pull_a_later_title_onto_the_base() {
    let mut s = layered_clips("V2", false);
    s.edit_sequence("End the background at frame 192", |q, _, _| {
        for (i, len) in [4, 2].into_iter().enumerate() {
            q.video_tracks[i].items.truncate(len);
            q.audio_tracks[i].items.truncate(len);
        }
        Ok(())
    })
    .unwrap();
    place_overlay(&mut s, 192, 48);
    let rate = s.sequence_rate();
    s.execute("markers.markIn", json!({"time": 0})).unwrap();
    s.execute("markers.markOut", json!({"time": rate.tick_of(167).0})).unwrap();
    let before = s.project.clone();
    assert_eq!(s.execute("sequence.closeGap", json!({})).unwrap(), json!({"gaps": 1, "closed": rate.tick_of(48).0}));
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[1].items[1].start, rate.tick_of(72));
    assert_eq!(q.audio_tracks[1].items[1].start, rate.tick_of(72));
    assert_eq!(q.video_tracks[2].items[0].start, rate.tick_of(192));
    s.undo();
    assert_eq!(s.project.to_json(), before.to_json());
}

#[test]
fn close_gap_only_packs_upper_gaps_wholly_inside_the_marks() {
    let mut s = layered_clips("V2", false);
    let rate = s.sequence_rate();
    s.execute("markers.markIn", json!({"time": rate.tick_of(96).0})).unwrap();
    s.execute("markers.markOut", json!({"time": rate.tick_of(240).0})).unwrap();
    let result = s.execute("sequence.closeGap", json!({})).unwrap();
    assert_eq!(result["gaps"], json!(1));
    let q = s.active_sequence().unwrap();
    for track in [&q.video_tracks[1], &q.audio_tracks[1]] {
        assert_eq!(track.items[1].start, rate.tick_of(120));
        assert_eq!(track.items[2].start, track.items[1].end());
    }
}

#[test]
fn close_gap_refuses_to_pull_picture_away_from_its_sound() {
    let mut s = layered_clips("V2", true);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

#[test]
fn close_gap_refuses_to_move_a_split_edit_before_zero() {
    let mut s = layered_clips("V2", false);
    let rate = s.sequence_rate();
    s.edit_sequence("Early sound", |q, _, _| {
        // The second picture moves left 48 frames, but its sound starts at frame 24.
        q.video_tracks[1].items[0].link = None;
        let audio = &mut q.audio_tracks[1].items;
        audio.remove(0);
        audio[0].start = rate.tick_of(24);
        audio[0].duration = rate.tick_of(144);
        Ok(())
    })
    .unwrap();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    assert_eq!(s.history.undo.len(), undo);
}

#[test]
fn selected_upper_gap_still_respects_sync_lock() {
    let mut s = layered_clips("V2", false);
    s.execute("timeline.selectGap", json!({"track": "V2", "frame": 96})).unwrap();
    let before = s.project.clone();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    for track in ["V1", "A1"] {
        s.execute("timeline.setTrack", json!({"track": track, "syncLock": false})).unwrap();
    }
    s.execute("timeline.selectGap", json!({"track": "V2", "frame": 96})).unwrap();
    s.execute("sequence.closeGap", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let rate = s.sequence_rate();
    assert_eq!(q.video_tracks[0].items[3].start, rate.tick_of(144));
    assert_eq!(q.video_tracks[1].items[1].start, rate.tick_of(72));
    assert_eq!(q.audio_tracks[1].items[1].start, rate.tick_of(72));
    assert_eq!(q.video_tracks[1].items[2].start, rate.tick_of(168));
}

#[test]
fn close_gap_keeps_alternating_shots_and_caption_only_spans() {
    for caption in [false, true] {
        let mut s = Session::default();
        clips_at(&mut s, &[0, 96]);
        let rate = s.sequence_rate();
        let at = rate.tick_of(48);
        if caption {
            s.execute("captions.add", json!({"text": "Between shots", "seconds": at.seconds(), "durationSeconds": at.seconds()})).unwrap();
        } else {
            let item = s.active_sequence().unwrap().video_tracks[0].items[0].item;
            s.execute("timeline.place", json!({"item": item.0, "track": "new", "audio": false, "frame": 48, "duration": at.0})).unwrap();
        }
        s.execute("edit.deselectAll", json!({})).unwrap();
        let before = s.project.clone();
        assert!(s.execute("sequence.closeGap", json!({})).is_err());
        assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    }
}

#[test]
fn close_gap_leaves_unrelated_audio_in_place_and_honours_locks() {
    let mut s = layered_clips("V2", false);
    let rate = s.sequence_rate();
    let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
    for frame in [48, 144] {
        let track = if frame == 48 { "new" } else { "A3" };
        s.execute("timeline.place", json!({"item": item.0, "audioTrack": track, "video": false, "frame": frame, "duration": rate.tick_of(24).0})).unwrap();
    }
    s.execute("timeline.setTrack", json!({"track": "A2", "locked": true})).unwrap();
    let before = s.project.clone();
    assert!(s.execute("sequence.closeGap", json!({})).is_err());
    assert!(std::sync::Arc::ptr_eq(&before, &s.project));
    s.execute("timeline.setTrack", json!({"track": "A2", "locked": false})).unwrap();
    let cues = s.active_sequence().unwrap().audio_tracks[2].clone();
    assert_eq!(cues.items.len(), 2);
    s.execute("sequence.closeGap", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().audio_tracks[2], cues);
}

/// #2960, #3991: a sync-locked track with a clip across the gap (the demo project's music bed)
/// stopped the gap closing, yet Ripple Delete stayed enabled and did nothing visible. It is
/// greyed out with the reason, as in Premiere Pro, and works once that track's sync lock is off.
#[test]
fn a_gap_blocked_by_a_sync_locked_clip_greys_out_ripple_delete() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Gaps", "video": 2, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    // pictures only, so V2's clip brings no sound onto A1 under the gap
    let item = s.project.items.values().find(|i| i.has_video() && !i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    let dur = rate.tick_of(48).0;
    for (track, f) in [("V1", 0), ("V1", 96), ("V2", 24)] {
        s.execute("timeline.place", json!({"item": item.0, "track": track, "frame": f, "sourceIn": 0, "duration": dur})).unwrap();
    }
    s.execute("edit.deselectAll", json!({})).unwrap();
    s.execute("timeline.selectGap", json!({"track": "V1", "frame": 60})).unwrap();

    let why = crate::find_command("edit.rippleDelete").map(|c| (c.enabled)(&s)).unwrap().unwrap_err();
    assert!(why.contains("V2") && why.contains("sync"), "the reason names the track in the way: {why}");
    assert!(!s.is_enabled("edit.clear"), "Delete on the gap is greyed out too");

    s.execute("timeline.setTrack", json!({"track": "V2", "syncLock": false})).unwrap();
    assert!(s.is_enabled("edit.rippleDelete"));
    s.execute("edit.rippleDelete", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items[1].start, rate.tick_of(48), "the gap closed");
    assert_eq!(q.video_tracks[1].items[0].start, rate.tick_of(24), "V2, not sync-locked, stays put");
}
