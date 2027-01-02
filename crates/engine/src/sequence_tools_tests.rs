//! Sequence / Markers menu commands (`sequence_tools`).

use super::*;
use filmcraft_project::{AudioChannels, Label, MarkerKind, TrackKind};
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// An empty 23.976 sequence and a 20 s Bars and Tone item (video + audio).
fn fresh() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Test"})).unwrap();
    let item = s.execute("file.newBarsAndTone", json!({"seconds": 20.0})).unwrap()["item"].as_u64().unwrap();
    (s, item)
}

fn f(s: &Session, frames: i64) -> Tick {
    s.sequence_rate().tick_of(frames)
}

fn place(s: &mut Session, item: u64, track: &str, at: i64, source_in: i64, frames: i64) -> Vec<u64> {
    let (sin, dur) = (f(s, source_in), f(s, frames));
    let at = f(s, at);
    let audio = track.replace('V', "A");
    let r =
        s.execute("timeline.place", json!({"item": item, "track": track, "audioTrack": audio, "time": at.0, "sourceIn": sin.0, "duration": dur.0})).unwrap();
    r["clips"].as_array().unwrap().iter().map(|c| c.as_u64().unwrap()).collect()
}

fn ids() -> Vec<&'static str> {
    command_specs().iter().map(|c| c.id).collect()
}

#[test]
fn commands_are_registered_in_premiere_menu_order() {
    let s = Session::default();
    let all = ids();
    let after = |a: &str, b: &str| all.iter().position(|x| *x == a).unwrap() + 1 == all.iter().position(|x| *x == b).unwrap();
    assert!(after("sequence.matchFrame", "sequence.reverseMatchFrame"));
    assert!(after("sequence.closeGap", "sequence.goToNextGap"));
    assert!(after("sequence.addTracks", "sequence.deleteTracks"));
    assert!(after("markers.markSelection", "markers.markSplitVideoIn"));
    assert!(after("markers.goToOut", "markers.goToSplitVideoIn"));
    assert!(after("markers.add", "markers.addRange"));
    let gap = find_command("sequence.goToPrevGap").unwrap();
    assert_eq!(gap.menu, &["Sequence", "Go to Gap"]);
    assert_eq!(gap.label, "Previous in Sequence");
    assert_eq!(find_command("markers.clearAll").unwrap().label, "Clear Markers");
    assert_eq!(s.shortcuts.primary("sequence.reverseMatchFrame").as_deref(), Some("Shift+R"));
    assert_eq!(s.shortcuts.primary("sequence.goToNextGap").as_deref(), Some("Shift+;"));
    assert_eq!(s.shortcuts.primary("sequence.makeSubsequence").as_deref(), Some("Shift+U"));
    assert_eq!(s.shortcuts.primary("markers.addRangeInOut").as_deref(), Some("Ctrl+M"));
    // every id is unique
    let mut sorted = all.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), all.len());
}

#[test]
fn go_to_gap_in_sequence_and_in_track() {
    let (mut s, bars) = fresh();
    let matte = s.execute("file.newColorMatte", json!({"seconds": 20.0})).unwrap()["item"].as_u64().unwrap();
    place(&mut s, bars, "V1", 0, 0, 48); // V1/A1 0–48
    place(&mut s, bars, "V1", 96, 0, 48); // V1/A1 96–144
    s.execute("timeline.place", json!({"item": matte, "track": "V2", "frame": 48, "duration": f(&s, 24).0})).unwrap(); // V2 48–72
    // sequence: empty everywhere only in 72–96; V1: 48–96
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    let r = s.execute("sequence.goToNextGap", json!({})).unwrap();
    assert_eq!(r["time"], json!(f(&s, 72).0));
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("sequence.goToNextGapInTrack", json!({"track": "V1"})).unwrap();
    assert_eq!(s.playhead(), f(&s, 48));
    // V2 has a leading gap from 0 and nothing after its clip
    s.execute("playhead.set", json!({"frame": 100})).unwrap();
    s.execute("sequence.goToPrevGapInTrack", json!({"track": "V2"})).unwrap();
    assert_eq!(s.playhead(), Tick::ZERO);
    s.execute("playhead.set", json!({"frame": 120})).unwrap();
    s.execute("sequence.goToPrevGap", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 72));
    // no further gap: the playhead stays
    let r = s.execute("sequence.goToNextGap", json!({})).unwrap();
    assert!(r["time"].is_null());
    assert_eq!(s.playhead(), f(&s, 72));
    // in track defaults to the targeted tracks
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("sequence.goToNextGapInTrack", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 48));
}

#[test]
fn reverse_match_frame_finds_the_source_frame() {
    let (mut s, bars) = fresh();
    place(&mut s, bars, "V1", 0, 0, 48); // media 0–48
    place(&mut s, bars, "V1", 96, 72, 48); // media 72–120 at 96
    assert!(s.execute("sequence.reverseMatchFrame", json!({})).is_err(), "needs a source clip");
    s.execute("source.open", json!({"item": bars})).unwrap();
    s.execute("source.setPlayhead", json!({"frame": 84})).unwrap();
    let r = s.execute("sequence.reverseMatchFrame", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 108), "{r}");
    s.execute("source.setPlayhead", json!({"frame": 10})).unwrap();
    s.execute("sequence.reverseMatchFrame", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 10));
    s.execute("source.setPlayhead", json!({"frame": 60})).unwrap();
    assert!(s.execute("sequence.reverseMatchFrame", json!({})).is_err(), "frame 60 is not in the sequence");
    // match frame (F) and reverse match frame (Shift+R) are inverses
    s.execute("playhead.set", json!({"frame": 130})).unwrap();
    s.execute("sequence.matchFrame", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("sequence.reverseMatchFrame", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 130));
}

#[test]
fn through_edits_show_and_join() {
    let mut s = demo();
    let before = s.active_sequence().unwrap().clone();
    assert!(s.execute("sequence.throughEdits", json!({})).unwrap().as_array().unwrap().is_empty());
    s.execute("playhead.set", json!({"frame": 30})).unwrap();
    s.execute("sequence.addEditAllTracks", json!({})).unwrap();
    let te = s.execute("sequence.throughEdits", json!({})).unwrap();
    let n = te.as_array().unwrap().len();
    assert!(n >= 2, "V1 and A1 (and the music) get through edits: {te}");
    assert!(te.as_array().unwrap().iter().all(|e| e["time"] == json!(f(&s, 30).0)));
    assert_eq!(s.execute("sequence.showThroughEdits", json!({})).unwrap()["showThroughEdits"], json!(true));
    // join only the V1 one (and its linked audio)
    let v1 = te.as_array().unwrap().iter().find(|e| e["track"] == json!(before.video_tracks[0].id.0)).unwrap()["right"].as_u64().unwrap();
    let r = s.execute("sequence.joinThroughEdits", json!({"clips": [v1]})).unwrap();
    assert_eq!(r["joined"], json!(2), "V1 + linked A1");
    assert_eq!(s.execute("sequence.throughEdits", json!({})).unwrap().as_array().unwrap().len(), n - 2);
    s.execute("sequence.joinThroughEdits", json!({"all": true})).unwrap();
    let q = s.active_sequence().unwrap();
    for (a, b) in q.all_tracks().zip(before.all_tracks()) {
        assert_eq!(a.items, b.items, "{}", a.name);
    }
    assert!(s.execute("sequence.joinThroughEdits", json!({"all": true})).is_err(), "nothing left to join");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.execute("sequence.throughEdits", json!({})).unwrap().as_array().unwrap().len(), n - 2);
}

/// The demo project with a new empty sequence active, and its first two movie items.
fn demo_with_empty_sequence() -> (Session, u64, u64) {
    let mut s = demo();
    let mut movies: Vec<u64> = s
        .project
        .items
        .values()
        .filter(|i| i.as_media().is_some_and(|m| m.info.kind == filmcraft_media::MediaKind::Movie && m.info.video.is_some()))
        .map(|i| i.id.0)
        .collect();
    movies.sort();
    s.execute("file.newSequence", json!({"name": "Duplicates"})).unwrap();
    (s, movies[0], movies[1])
}

/// The video clip on video track `track` (0 = V1) that starts at `frame`.
fn video_clip_at(s: &Session, track: usize, frame: i64) -> u64 {
    let start = f(s, frame);
    s.active_sequence().unwrap().video_tracks[track].items.iter().find(|c| c.start == start).unwrap().id.0
}

fn clip_duration(s: &Session, clip: u64) -> Tick {
    s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.duration
}

/// `sequence.duplicateFrames` as (clip, color, [(start frame, end frame)]).
fn duplicates(s: &mut Session) -> Vec<(u64, u64, Vec<(i64, i64)>)> {
    let frame = f(s, 1).0;
    let r = s.execute("sequence.duplicateFrames", json!({})).unwrap();
    r.as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let ranges = d["ranges"].as_array().unwrap().iter().map(|r| (r["start"].as_i64().unwrap() / frame, r["end"].as_i64().unwrap() / frame)).collect();
            (d["clip"].as_u64().unwrap(), d["color"].as_u64().unwrap(), ranges)
        })
        .collect()
}

#[test]
fn duplicate_frame_markers_cover_the_repeated_frames() {
    let (mut s, forest, other) = demo_with_empty_sequence();
    assert_eq!(s.execute("sequence.showDuplicateFrameMarkers", json!({})).unwrap()["showDuplicateFrameMarkers"], json!(true));
    assert_eq!(s.execute("sequence.showDuplicateFrameMarkers", json!({"on": false})).unwrap()["showDuplicateFrameMarkers"], json!(false));
    // media frames 0–48 at 0, media frames 24–72 at 100: frames 24–48 are shown twice
    place(&mut s, forest, "V1", 0, 0, 48);
    place(&mut s, forest, "V1", 100, 24, 48);
    // another master clip, used once
    place(&mut s, other, "V2", 0, 0, 48);
    // a generator used twice has no markers
    let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 64, "color": "#ff0000"})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V2", "frame": 200, "duration": f(&s, 24).0})).unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V2", "frame": 300, "duration": f(&s, 24).0})).unwrap();
    let (a, b) = (video_clip_at(&s, 0, 0), video_clip_at(&s, 0, 100));
    assert_eq!(duplicates(&mut s), [(a, 0, vec![(24, 48)]), (b, 0, vec![(100, 124)])]);
    // the second master clip used again (frames 40–60 twice) takes the next color
    place(&mut s, other, "V2", 400, 40, 20);
    place(&mut s, other, "V3", 400, 40, 20);
    let (c, d, e) = (video_clip_at(&s, 1, 0), video_clip_at(&s, 1, 400), video_clip_at(&s, 2, 400));
    assert_eq!(
        duplicates(&mut s),
        [(a, 0, vec![(24, 48)]), (c, 1, vec![(40, 48)]), (b, 0, vec![(100, 124)]), (d, 1, vec![(400, 420)]), (e, 1, vec![(400, 420)])]
    );
    // clips that only touch in the media share no frame
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    place(&mut s, forest, "V3", 500, 72, 24);
    assert_eq!(duplicates(&mut s), [(a, 0, vec![(24, 48)]), (b, 0, vec![(100, 124)])]);
}

/// Only master clips with duplicate frames take a color: a master clip used once ahead of a
/// duplicated one leaves the first color to the duplicated one.
#[test]
fn duplicate_frame_markers_color_only_master_clips_with_duplicates() {
    let (mut s, forest, other) = demo_with_empty_sequence();
    place(&mut s, other, "V1", 0, 0, 48);
    place(&mut s, forest, "V1", 100, 0, 24);
    place(&mut s, forest, "V1", 200, 0, 24);
    let (a, b) = (video_clip_at(&s, 0, 100), video_clip_at(&s, 0, 200));
    assert_eq!(duplicates(&mut s), [(a, 0, vec![(100, 124)]), (b, 0, vec![(200, 224)])]);
}

#[test]
fn duplicate_frame_markers_follow_speed_reverse_and_holds() {
    let (mut s, forest, _) = demo_with_empty_sequence();
    place(&mut s, forest, "V1", 0, 0, 48);
    // at 200 % from media frame 24, timeline frames 100–112 show media frames 24, 26 … 46
    place(&mut s, forest, "V2", 100, 24, 24);
    let (a, b) = (video_clip_at(&s, 0, 0), video_clip_at(&s, 1, 100));
    let set = |s: &mut Session, clip: u64, change: fn(&mut filmcraft_project::TrackItem)| {
        s.edit_sequence("test", |q, _, _| {
            change(q.find_item_mut(ClipId(clip)).unwrap().1);
            Ok(())
        })
        .unwrap();
    };
    set(&mut s, b, |it| it.speed = 2.0);
    let every_other: Vec<(i64, i64)> = (24..48).step_by(2).map(|f| (f, f + 1)).collect();
    assert_eq!(duplicates(&mut s), [(a, 0, every_other), (b, 0, vec![(100, 112)])]);
    // reversed, 100 %: timeline frames 0–48 show media frames 47 down to 0, so 0–24 shows 24–48
    set(&mut s, b, |it| it.speed = 1.0);
    set(&mut s, a, |it| it.reverse = true);
    assert_eq!(duplicates(&mut s), [(a, 0, vec![(0, 24)]), (b, 0, vec![(100, 124)])]);
    // a frame hold and Time Remapping keyframes take a clip out of the comparison
    set(&mut s, a, |it| it.frame_hold = Some(it.source_in));
    assert!(duplicates(&mut s).is_empty());
    set(&mut s, a, |it| it.frame_hold = None);
    assert_eq!(duplicates(&mut s).len(), 2);
    // a clip longer than the comparison limit is skipped instead of walked frame by frame
    let dur = clip_duration(&s, a);
    set(&mut s, a, |it| it.duration = Tick(i64::MAX / 4));
    assert!(duplicates(&mut s).is_empty());
    s.edit_sequence("test", |q, _, _| {
        q.find_item_mut(ClipId(a)).unwrap().1.duration = dur;
        Ok(())
    })
    .unwrap();
    assert_eq!(duplicates(&mut s).len(), 2);
    set(&mut s, b, |it| {
        let p = it
            .effect_mut("time_remap")
            .unwrap()
            .params
            .entry("speed".into())
            .or_insert_with(|| filmcraft_project::Param::new(filmcraft_project::ParamValue::Float(100.0)));
        p.keyframes.push(filmcraft_project::Keyframe::new(Tick::ZERO, filmcraft_project::ParamValue::Float(100.0)));
        p.keyframes.push(filmcraft_project::Keyframe::new(Tick(1), filmcraft_project::ParamValue::Float(50.0)));
    });
    assert!(duplicates(&mut s).is_empty());
    // parameters of the wrong type are ignored: `on` that is not a boolean toggles
    s.state.show_duplicate_frame_markers = false;
    for p in [json!({"on": "yes"}), json!({"on": [1]}), json!(null), json!(7)] {
        let on = s.state.show_duplicate_frame_markers;
        assert_eq!(s.execute("sequence.showDuplicateFrameMarkers", p).unwrap()["showDuplicateFrameMarkers"], json!(!on));
    }
    assert!(s.execute("sequence.duplicateFrames", json!({"clips": "x", "ranges": -1})).is_ok());
    // without a sequence there is nothing to list
    s.state.active_sequence = None;
    assert!(s.execute("sequence.duplicateFrames", json!({})).is_err());
}

/// A clip at 200 % skips every other media frame: clips are compared by the frames they show,
/// not by the media between their In and Out.
#[test]
fn duplicate_frame_markers_compare_the_frames_a_fast_clip_shows() {
    let (mut s, forest, _) = demo_with_empty_sequence();
    assert_eq!(s.active_sequence().unwrap().settings.frame_rate, s.project.item(ItemId(forest)).unwrap().as_media().unwrap().frame_rate());
    // media frames 0, 2, 4 … 46 and 1, 3, 5 … 47: no frame in common
    place(&mut s, forest, "V1", 0, 0, 24);
    place(&mut s, forest, "V2", 0, 1, 24);
    let (even, odd) = (video_clip_at(&s, 0, 0), video_clip_at(&s, 1, 0));
    for c in [even, odd] {
        s.edit_sequence("test", |q, _, _| {
            q.find_item_mut(ClipId(c)).unwrap().1.speed = 2.0;
            Ok(())
        })
        .unwrap();
    }
    assert!(duplicates(&mut s).is_empty());
    // media frames 0 and 1 at 100 %: the even clip shows frame 0 at timeline frame 0
    place(&mut s, forest, "V3", 100, 0, 2);
    let slow = video_clip_at(&s, 2, 100);
    assert_eq!(duplicates(&mut s), [(even, 0, vec![(0, 1)]), (odd, 0, vec![(0, 1)]), (slow, 0, vec![(100, 102)])]);
}

/// `cut: [left, right]` (the timeline's edit point menu, #219) joins exactly that cut and its
/// linked partner, even when one of its pieces is also part of another through edit.
#[test]
fn join_one_through_edit_by_its_cut() {
    let mut s = demo();
    let v1 = s.active_sequence().unwrap().video_tracks[0].id.0;
    for frame in [30, 40] {
        s.execute("playhead.set", json!({"frame": frame})).unwrap();
        s.execute("sequence.addEditAllTracks", json!({})).unwrap();
    }
    let te = s.execute("sequence.throughEdits", json!({})).unwrap();
    let on_v1: Vec<&Value> = te.as_array().unwrap().iter().filter(|e| e["track"] == json!(v1)).collect();
    assert_eq!(on_v1.len(), 2);
    // the second cut: its left piece is also the right piece of the first one
    let (second, first) = (on_v1[1], on_v1[0]);
    assert_eq!(second["left"], first["right"]);
    let n = te.as_array().unwrap().len();
    let r = s.execute("sequence.joinThroughEdits", json!({"cut": [second["left"], second["right"]]})).unwrap();
    assert_eq!(r["joined"], json!(2), "V1 + linked A1");
    let te = s.execute("sequence.throughEdits", json!({})).unwrap();
    assert_eq!(te.as_array().unwrap().len(), n - 2);
    assert!(te.as_array().unwrap().iter().any(|e| e["left"] == first["left"] && e["right"] == first["right"]), "the first cut stays");
}

#[test]
fn join_by_cut_rejects_hostile_parameters() {
    let mut s = demo();
    let items = s.active_sequence().unwrap().video_tracks[0].items.clone();
    let before = s.active_sequence().unwrap().clone();
    for cut in [json!([]), json!([1]), json!([1, 2, 3]), json!("x"), json!([-1, 2]), json!([u64::MAX, 0]), json!([items[0].id.0, items[1].id.0])] {
        assert!(s.execute("sequence.joinThroughEdits", json!({"cut": cut})).is_err(), "{cut}");
    }
    assert_eq!(s.active_sequence().unwrap(), &before, "nothing changed");
}

#[test]
fn make_subsequence_from_in_out_and_from_selection() {
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let orig = s.active_sequence().unwrap().clone();
    assert!(s.execute("sequence.makeSubsequence", json!({})).is_err(), "needs In/Out or a selection");
    s.execute("markers.markIn", json!({"frame": 30})).unwrap();
    s.execute("markers.markOut", json!({"frame": 77})).unwrap();
    let r = s.execute("sequence.makeSubsequence", json!({})).unwrap();
    let sub = ItemId(r["sequence"].as_u64().unwrap());
    assert_eq!(r["name"], json!("Main Edit_Sub_01"));
    assert_eq!(s.state.active_sequence, Some(seq), "the original stays open");
    assert_eq!(s.state.project_selection, vec![sub]);
    let q = s.project.sequence(sub).unwrap();
    q.check().unwrap();
    assert_eq!(q.duration(), f(&s, 48));
    assert_eq!(q.video_tracks.len(), orig.video_tracks.len());
    // same frames at the same relative times
    for (nt, ot) in q.all_tracks().zip(orig.all_tracks()) {
        for it in &nt.items {
            let t = it.start + Tick(1);
            let o = ot.item_at(t + f(&s, 30)).expect("source clip");
            assert_eq!(it.item, o.item);
            assert_eq!(it.source_time_at(t), o.source_time_at(t + f(&s, 30)));
        }
    }
    // ids are fresh, links stay pairwise
    let all: Vec<_> = q.all_tracks().flat_map(|t| t.items.iter().map(|i| i.id)).collect();
    assert!(all.iter().all(|c| orig.find_item(*c).is_none()));
    for (a, b) in s.active_sequence().unwrap().all_tracks().zip(orig.all_tracks()) {
        assert_eq!(a, b, "source sequence untouched");
    }
    // from a selection (no In/Out): the clips, starting at 0
    s.execute("markers.clearInOut", json!({})).unwrap();
    let c = orig.video_tracks[0].items[2].clone();
    s.execute("timeline.select", json!({"clips": [c.id.0]})).unwrap();
    let r = s.execute("sequence.makeSubsequence", json!({"name": "Shot 3"})).unwrap();
    let q = s.project.sequence(ItemId(r["sequence"].as_u64().unwrap())).unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 1);
    assert_eq!(q.video_tracks[0].items[0].start, Tick::ZERO);
    assert_eq!(q.video_tracks[0].items[0].duration, c.duration);
    assert_eq!(q.audio_tracks[0].items.len(), 1, "linked audio comes along");
    assert_eq!(s.project.item(ItemId(r["sequence"].as_u64().unwrap())).unwrap().name, "Shot 3");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.items.values().all(|i| i.name != "Shot 3"));
}

/// Sequence ▸ Add Tracks…: where the new tracks go, what they are, and what the amounts may be.
/// Premiere Pro 26.5.2: Placement is "Before First Track" or after one of the tracks (after the
/// last by default); a track added after Video 1 is the new Video 2, and what was on Video 2 is
/// then on Video 3; audio tracks are Standard, 5.1, Adaptive or Mono, submix tracks Stereo, 5.1,
/// Adaptive or Mono.
#[test]
fn add_tracks_places_and_types_them() {
    let mut s = demo();
    let names = |s: &Session, kind: TrackKind| s.active_sequence().unwrap().tracks(kind).iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let before = s.active_sequence().unwrap().clone();
    assert_eq!(names(&s, TrackKind::Video), ["Video 1", "Video 2", "Video 3"]);
    let on_v2 = before.video_tracks[1].items[0].id;

    // without a place: after the last track (and one video track when nothing is said, as before)
    let r = s.execute("sequence.addTracks", json!({})).unwrap();
    assert_eq!((r["video"].as_array().unwrap().len(), r["audio"].as_array().unwrap().len(), r["submix"].as_array().unwrap().len()), (1, 0, 0));
    assert_eq!(names(&s, TrackKind::Video), ["Video 1", "Video 2", "Video 3", "Video 4"]);
    assert_eq!(s.active_sequence().unwrap().video_tracks[3].id.0, r["video"][0].as_u64().unwrap());
    s.execute("edit.undo", json!({})).unwrap();

    // after Video 1: two new empty tracks there, the tracks above move up and are numbered again
    s.execute("sequence.addTracks", json!({"video": 2, "videoAfter": "V1"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(names(&s, TrackKind::Video), ["Video 1", "Video 2", "Video 3", "Video 4", "Video 5"]);
    assert!(q.video_tracks[1].items.is_empty() && q.video_tracks[2].items.is_empty());
    assert_eq!(q.video_tracks[3].id, before.video_tracks[1].id);
    assert_eq!(q.video_tracks[3].items[0].id, on_v2, "what was on Video 2 is on Video 4");
    assert_eq!(q.audio_tracks.len(), before.audio_tracks.len(), "no audio track was asked for");
    // one undo step
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.active_sequence().unwrap(), before);

    // before the first track; a name the user gave is kept, default names follow their place
    s.edit_sequence("Rename Track", |q, _, _| {
        q.audio_tracks[1].name = "Music".into();
        Ok(())
    })
    .unwrap();
    s.execute("sequence.addTracks", json!({"video": 0, "audio": 1, "audioAfter": "first", "audioType": "mono"})).unwrap();
    assert_eq!(names(&s, TrackKind::Audio), ["Audio 1", "Audio 2", "Music", "Audio 4"]);
    let q = s.active_sequence().unwrap();
    assert_eq!(q.audio_tracks[0].channels, AudioChannels::Mono);
    assert_eq!(q.audio_tracks[1].id, before.audio_tracks[0].id);
    // a number counts the tracks before the new ones; "Standard" is a stereo track
    for (ty, want) in [("standard", AudioChannels::Stereo), ("5.1", AudioChannels::Surround51), ("adaptive", AudioChannels::Adaptive)] {
        let r = s.execute("sequence.addTracks", json!({"video": 0, "audio": 1, "audioAfter": 2, "audioType": ty})).unwrap();
        let q = s.active_sequence().unwrap();
        assert_eq!((q.audio_tracks[2].id.0, q.audio_tracks[2].channels), (r["audio"][0].as_u64().unwrap(), want), "{ty}");
    }

    // submix tracks: stereo unless said, placed among the submix tracks
    assert!(before.submix_tracks.is_empty());
    s.execute("sequence.addTracks", json!({"video": 0, "submix": 2})).unwrap();
    s.execute("sequence.addTracks", json!({"video": 0, "submix": 1, "submixAfter": "S1", "submixType": "5.1"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(
        q.submix_tracks.iter().map(|t| (t.name.as_str(), t.channels)).collect::<Vec<_>>(),
        [("Submix 1", AudioChannels::Stereo), ("Submix 2", AudioChannels::Surround51), ("Submix 3", AudioChannels::Stereo)]
    );
    // all three kinds at once are one undo step
    let before = s.active_sequence().unwrap().clone();
    let r = s.execute("sequence.addTracks", json!({"video": 1, "audio": 1, "submix": 1})).unwrap();
    assert_eq!((r["video"].as_array().unwrap().len(), r["audio"].as_array().unwrap().len(), r["submix"].as_array().unwrap().len()), (1, 1, 1));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.active_sequence().unwrap(), before);
}

/// Amounts and places come from a dialog, a script or the control channel: a wrong one is an
/// error that changes nothing, and no amount can make the sequence grow without bound.
#[test]
fn add_tracks_refuses_what_it_cannot_do() {
    let mut s = demo();
    let before = s.active_sequence().unwrap().clone();
    for bad in [
        json!({"video": 0}),
        json!({"video": 100}),
        json!({"video": u64::MAX}),
        json!({"video": 0, "audio": 1_000_000}),
        json!({"video": "many"}),
        json!({"video": 1, "videoAfter": "V9"}),
        json!({"video": 1, "videoAfter": "A1"}),
        json!({"video": 1, "videoAfter": 4}),
        json!({"video": 1, "videoAfter": "top"}),
        json!({"video": 0, "audio": 1, "audioAfter": "V1"}),
        json!({"video": 0, "audio": 1, "audioType": "quad"}),
        json!({"video": 0, "submix": 1, "submixAfter": "S1"}),
        json!({"video": 0, "submix": 1, "submixType": "standard-ish"}),
    ] {
        let r = s.execute("sequence.addTracks", bad.clone());
        assert!(r.is_err(), "{bad} was accepted: {r:?}");
        assert_eq!(*s.active_sequence().unwrap(), before, "{bad} changed the sequence");
    }
    // 99 at a time, and a sequence stops at 999 tracks of a kind
    for _ in 0..10 {
        s.execute("sequence.addTracks", json!({"video": 99})).unwrap();
    }
    assert_eq!(s.active_sequence().unwrap().video_tracks.len(), 3 + 990);
    assert!(s.execute("sequence.addTracks", json!({"video": 7})).is_err());
    s.execute("sequence.addTracks", json!({"video": 6})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks.len(), 999);
}

#[test]
fn delete_tracks_empty_and_specific() {
    let mut s = demo();
    let q = s.active_sequence().unwrap().clone();
    let empty_v = q.video_tracks.iter().filter(|t| t.items.is_empty()).count();
    let empty_a = q.audio_tracks.iter().filter(|t| t.items.is_empty()).count();
    assert!(empty_v > 0 && empty_a > 0, "demo has empty tracks");
    let r = s.execute("sequence.deleteTracks", json!({"video": "empty", "audio": "empty"})).unwrap();
    assert_eq!(r["deleted"], json!(empty_v + empty_a));
    let q2 = s.active_sequence().unwrap();
    assert!(q2.all_tracks().all(|t| !t.items.is_empty()));
    assert!(s.execute("sequence.deleteTracks", json!({"video": "empty"})).is_err(), "nothing left to delete");
    // a specific track; its clips go with it
    s.execute("sequence.deleteTracks", json!({"video": "V2"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks.len(), q.video_tracks.len() - empty_v - 1);
    assert!(s.execute("sequence.deleteTracks", json!({"video": "A1"})).is_err(), "kind must match");
    // the last track of a kind stays
    let r = s.execute("sequence.deleteTracks", json!({"video": "V1"}));
    assert!(r.is_err(), "{r:?}");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap(), &q);
}

#[test]
fn delete_tracks_removes_caption_tracks() {
    let mut s = demo();
    let before = s.active_sequence().unwrap().clone();
    let n0 = before.caption_tracks.len();
    for _ in 0..3 {
        s.execute("captions.newTrack", json!({"format": "Subtitle"})).unwrap();
    }
    // new tracks are inserted on top: C1 gets a caption, C2 and C3 stay empty
    let cap = s.execute("captions.add", json!({"track": "C1", "text": "Hi", "seconds": 1.0})).unwrap()["caption"].as_u64().unwrap();
    s.execute("captions.select", json!({"captions": [cap]})).unwrap();
    let empty = s.active_sequence().unwrap().caption_tracks.iter().filter(|t| t.captions.is_empty()).count();
    assert!(empty >= 2);
    let r = s.execute("sequence.deleteTracks", json!({"captions": "empty"})).unwrap();
    assert_eq!(r["deleted"], json!(empty));
    let q = s.active_sequence().unwrap();
    assert!(q.caption_tracks.iter().all(|t| !t.captions.is_empty()));
    assert_eq!(q.video_tracks.len(), before.video_tracks.len(), "video tracks untouched");
    assert!(s.execute("sequence.deleteTracks", json!({"captions": "empty"})).is_err(), "nothing left to delete");
    // unknown names, ids and value types are errors, not panics
    for bad in [json!("C99"), json!("C0"), json!("Cx"), json!(999_999), json!(true), json!(["C1"])] {
        assert!(s.execute("sequence.deleteTracks", json!({"captions": bad})).is_err(), "{bad}");
    }
    // a specific track (with its captions); the last caption track may go too
    let left = s.active_sequence().unwrap().caption_tracks.len();
    for _ in 0..left {
        s.execute("sequence.deleteTracks", json!({"captions": "C1"})).unwrap();
    }
    assert!(s.active_sequence().unwrap().caption_tracks.is_empty());
    assert!(s.state.caption_selection.is_empty(), "selection of deleted captions cleared");
    for _ in 0..left + 1 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(s.active_sequence().unwrap().caption_tracks.len(), n0 + 3);
}

#[test]
fn split_points_on_the_sequence() {
    let (mut s, bars) = fresh();
    place(&mut s, bars, "V1", 0, 0, 240);
    s.execute("markers.markIn", json!({"frame": 10})).unwrap();
    s.execute("markers.markOut", json!({"frame": 100})).unwrap();
    assert!(!s.is_enabled("markers.goToSplitVideoIn"), "no split yet");
    s.execute("markers.markSplitAudioIn", json!({"frame": 20})).unwrap();
    s.execute("markers.markSplitVideoOut", json!({"frame": 90})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.split.audio_in, Some(f(&s, 20)));
    assert_eq!(q.split.video_out, Some(f(&s, 90)));
    // go to: split points, or the ordinary In/Out for the other channel
    s.execute("markers.goToSplitAudioIn", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 20));
    s.execute("markers.goToSplitVideoIn", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 10));
    s.execute("markers.goToSplitVideoOut", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 90));
    s.execute("markers.goToSplitAudioOut", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 100));
    // a split Out before a split In clears the In of that channel
    s.execute("markers.markSplitAudioOut", json!({"frame": 15})).unwrap();
    assert_eq!(s.active_sequence().unwrap().split.audio_in, None);
    // Mark In replaces the In splits; Clear In and Out clears everything
    s.execute("markers.markSplitAudioIn", json!({"frame": 5})).unwrap();
    s.execute("markers.markIn", json!({"frame": 12})).unwrap();
    let sp = s.active_sequence().unwrap().split;
    assert_eq!((sp.video_in, sp.audio_in), (None, None));
    assert!(sp.video_out.is_some());
    s.execute("markers.clearInOut", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().split.is_empty());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.active_sequence().unwrap().split.is_empty(), "split points are undoable");
}

#[test]
fn source_split_points_make_l_and_j_cuts() {
    let (mut s, bars) = fresh();
    s.execute("source.open", json!({"item": bars})).unwrap();
    let r = s.sequence_rate();
    s.execute("project.setMarks", json!({"item": bars, "in": r.tick_of(48).0, "out": r.tick_of(95).0})).unwrap();
    // J-cut: audio starts 12 frames before the picture
    s.execute("markers.markSplitAudioIn", json!({"target": "source", "time": r.tick_of(36).0})).unwrap();
    assert_eq!(s.project.item(ItemId(bars)).unwrap().split.audio_in, Some(r.tick_of(36)));
    s.execute("markers.goToSplitAudioIn", json!({"target": "source"})).unwrap();
    assert_eq!(s.state.source_playhead, r.tick_of(36));
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let v = &q.video_tracks[0].items[0];
    let a = &q.audio_tracks[0].items[0];
    assert_eq!((v.start, v.duration, v.source_in), (r.tick_of(12), r.tick_of(48), r.tick_of(48)));
    assert_eq!((a.start, a.duration, a.source_in), (Tick::ZERO, r.tick_of(60), r.tick_of(36)));
    assert_eq!(v.link, a.link, "still linked");
    assert_eq!(v.source_time_at(r.tick_of(30)), a.source_time_at(r.tick_of(30)), "in sync");
    assert_eq!(s.playhead(), r.tick_of(60));
    // an ordinary In clears the source split In
    s.execute("markers.markIn", json!({"target": "source", "time": r.tick_of(40).0})).unwrap();
    assert!(s.project.item(ItemId(bars)).unwrap().split.audio_in.is_none());
}

/// An L-cut's sound runs on past its picture, and the playhead lands where the sound ends, the
/// end of the edit.
#[test]
fn an_l_cut_moves_the_playhead_to_the_end_of_its_sound() {
    let (mut s, bars) = fresh();
    s.execute("source.open", json!({"item": bars})).unwrap();
    let r = s.sequence_rate();
    s.execute("project.setMarks", json!({"item": bars, "in": r.tick_of(48).0, "out": r.tick_of(95).0})).unwrap();
    s.execute("markers.markSplitAudioOut", json!({"target": "source", "time": r.tick_of(107).0})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let (v, a) = (&q.video_tracks[0].items[0], &q.audio_tracks[0].items[0]);
    assert!(a.end() > v.end(), "the sound runs past the picture");
    assert_eq!(s.playhead(), a.end(), "the playhead lands where the sound ends");
}

/// A split Out point takes in its whole frame: a subclip's is a frame of its movie, so its split
/// ranges are the ones its movie gives for the same points, also through a subclip of a subclip.
#[test]
fn a_subclip_split_points_give_the_ranges_its_movie_gives() {
    let (mut s, media, direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    let rate = s.project.item_rate(media);
    assert_ne!(rate, filmcraft_time::FrameRate::default(), "the movie carries a rate of its own");
    let full = TimeRange::from_bounds(rate.tick_of(10), rate.tick_of(90));
    let ranges = |s: &mut Session, item: ItemId| {
        s.execute("source.open", json!({"item": item.0})).unwrap();
        for (side, frame) in [("VideoIn", 20), ("VideoOut", 60), ("AudioIn", 14), ("AudioOut", 70)] {
            s.execute(&format!("markers.markSplit{side}"), json!({"target": "source", "time": rate.tick_of(frame).0})).unwrap();
        }
        crate::sequence_tools::split_source_ranges(s, item, full).unwrap()
    };
    let movie = ranges(&mut s, media);
    for item in [direct, nested] {
        assert_eq!(ranges(&mut s, item), movie, "{item:?}");
    }
}

/// Split points that give picture and sound one range place that range, not the one the ordinary
/// In and Out give, and the playhead lands at its end: here both split Ins on one frame and a
/// split Video Out on the subclip's last frame, which ends picture where sound ends.
#[test]
fn split_points_that_give_both_channels_one_range_place_that_range() {
    let (mut s, _, subclip, _) = crate::media_test_util::subclip_chain(10, 90);
    let rate = s.project.item_rate(subclip);
    s.execute("source.open", json!({"item": subclip.0})).unwrap();
    for (side, frame) in [("VideoIn", 20), ("AudioIn", 20), ("VideoOut", 89)] {
        s.execute(&format!("markers.markSplit{side}"), json!({"target": "source", "time": rate.tick_of(frame).0})).unwrap();
    }
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let (v, a) = (&q.video_tracks[0].items[0], &q.audio_tracks[0].items[0]);
    assert_eq!(v.source_in, rate.tick_of(20), "picture starts at its split In");
    assert_eq!((a.start, a.source_in, a.duration), (v.start, v.source_in, v.duration), "sound runs with picture");
    let (_, _, range) = s.project.resolve_media(subclip).unwrap();
    assert_eq!(Some(v.source_in + v.duration), range.map(|r| r.end()), "picture runs through the frame of its split Out");
    assert_eq!(s.playhead(), v.start + v.duration, "the playhead lands at the end of the edit");
}

/// A split point the Source monitor doesn't show refuses the edit, whether picture and sound take
/// one range or two: past a subclip that restricts trims there is no frame of it to place. The
/// same point on a subclip that doesn't restrict trims is a frame of its movie, and places.
#[test]
fn split_points_the_source_monitor_does_not_show_refuse_the_edit() {
    // both split Ins past the subclip's end (one range), and the Video In alone there (two)
    for sides in [&["VideoIn", "AudioIn"][..], &["VideoIn"]] {
        for restrict in [true, false] {
            let (mut s, media, _, _) = crate::media_test_util::subclip_chain(10, 90);
            let r = s.execute("clip.makeSubclip", json!({"item": media.0, "startFrame": 10, "endFrame": 90, "restrictTrims": restrict})).unwrap();
            let subclip = ItemId(r["item"].as_u64().unwrap());
            let rate = s.project.item_rate(subclip);
            let past = rate.tick_of(95);
            let (_, movie, range) = s.project.resolve_media(subclip).unwrap();
            assert!(range.is_some_and(|r| past >= r.end()) && past < movie.duration(), "past the subclip's end, inside its movie");
            s.execute("source.open", json!({"item": subclip.0})).unwrap();
            for side in sides {
                s.execute(&format!("markers.markSplit{side}"), json!({"target": "source", "time": past.0})).unwrap();
            }
            s.execute("playhead.set", json!({"frame": 0})).unwrap();
            let edit = s.execute("source.overwrite", json!({}));
            let picture = s.active_sequence().unwrap().video_tracks.iter().flat_map(|t| &t.items).map(|v| v.source_in).next();
            if restrict {
                assert!(edit.is_err() && picture.is_none(), "{sides:?}: a subclip that restricts trims shows no frame past its range");
            } else {
                edit.unwrap();
                assert_eq!(picture, Some(past), "{sides:?}: a subclip that doesn't restrict trims shows its movie past its range");
            }
        }
    }
}

/// A split edit shorter than a sequence frame still moves the playhead to the end of what it
/// placed, whether picture and sound take one range or two: else the next edit at the playhead
/// would replace it.
#[test]
fn a_split_edit_shorter_than_a_sequence_frame_moves_the_playhead_past_it() {
    // both split Ins on the subclip's last frame (one range), and the Audio In a frame earlier (two)
    for audio_back in [0, 1] {
        let (mut s, media, subclip, _) = crate::media_test_util::subclip_chain(10, 90);
        std::sync::Arc::make_mut(&mut s.project).item_mut(media).and_then(|i| i.as_media_mut()).unwrap().interpret.frame_rate =
            Some(filmcraft_time::FrameRate::FPS_119_88);
        let (rate, fd) = (s.project.item_rate(subclip), s.sequence_rate().frame_duration());
        assert_eq!(s.sequence_rate().snap_nearest(Tick(2 * rate.frame_duration().0)), Tick::ZERO, "two movie frames round to no sequence frame");
        let (_, _, range) = s.project.resolve_media(subclip).unwrap();
        let last = range.unwrap().end() - rate.frame_duration();
        s.execute("source.open", json!({"item": subclip.0})).unwrap();
        s.execute("markers.markSplitVideoIn", json!({"target": "source", "time": last.0})).unwrap();
        s.execute("markers.markSplitAudioIn", json!({"target": "source", "time": last.0 - audio_back * rate.frame_duration().0})).unwrap();
        s.execute("playhead.set", json!({"frame": 0})).unwrap();
        let at = s.playhead();
        s.execute("source.overwrite", json!({})).unwrap();
        let end = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).map(|i| i.end()).max().unwrap();
        assert!(s.playhead() > at, "audio {audio_back} frame(s) back: the playhead moves on from the edit");
        assert!((s.playhead() - end).0.abs() * 2 <= fd.0, "audio {audio_back} frame(s) back: it lands on the frame nearest the end of the edit");
    }
}

/// #920: Source Mark In/Out and Mark Split honour `frame` / `seconds` / `timecode`, not only `time`.
#[test]
fn source_mark_in_out_and_split_honour_frame_seconds_and_timecode() {
    let (mut s, bars) = fresh();
    s.execute("source.open", json!({"item": bars})).unwrap();
    s.execute("source.setPlayhead", json!({"frame": 0})).unwrap();
    let r = s.project.item(ItemId(bars)).unwrap().frame_rate();
    assert_eq!(s.state.source_playhead, Tick::ZERO);
    s.execute("markers.markIn", json!({"target": "source", "frame": 24})).unwrap();
    let m = s.project.item(ItemId(bars)).unwrap().as_media().unwrap();
    assert_eq!(m.mark_in, Some(r.tick_of(24)), "frame:24 marks source frame 24, not the playhead");
    s.execute("markers.markOut", json!({"target": "source", "seconds": 2.0})).unwrap();
    let m = s.project.item(ItemId(bars)).unwrap().as_media().unwrap();
    assert_eq!(m.mark_out, Some(Tick::from_seconds_f64(2.0)));
    s.execute("markers.markSplitVideoIn", json!({"target": "source", "timecode": "00:00:01:00"})).unwrap();
    assert_eq!(s.project.item(ItemId(bars)).unwrap().split.video_in, Some(r.tick_of(r.as_f64().round() as i64)));
    s.execute("markers.markSplitAudioOut", json!({"target": "source", "frame": 48})).unwrap();
    assert_eq!(s.project.item(ItemId(bars)).unwrap().split.audio_out, Some(r.tick_of(48)));
}

#[test]
fn range_and_chapter_markers() {
    let mut s = demo();
    s.execute("playhead.set", json!({"frame": 24})).unwrap();
    let id = s.execute("markers.addRange", json!({})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!((m.start, m.duration), (f(&s, 24), f(&s, 24)), "one second");
    s.execute("markers.addRange", json!({"durationFrames": 10, "color": "Rose"})).unwrap();
    assert!(!s.is_enabled("markers.addRangeInOut"));
    s.execute("markers.markIn", json!({"frame": 48})).unwrap();
    s.execute("markers.markOut", json!({"frame": 71})).unwrap();
    let id = s.execute("markers.addRangeInOut", json!({"name": "Scene"})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!((m.start, m.duration, m.name.as_str()), (f(&s, 48), f(&s, 24), "Scene"));
    let id = s.execute("markers.addChapter", json!({"frame": 100})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!((m.kind, m.name.as_str(), m.start), (MarkerKind::Chapter, "Chapter 1", f(&s, 100)));
    // colour filter + Show All Marker Colors
    assert!(!s.is_enabled("markers.showAllMarkerColors"));
    s.execute("markers.filterColors", json!({"color": "Rose", "visible": false})).unwrap();
    assert_eq!(s.state.hidden_marker_colors, vec![Label::Rose]);
    s.execute("markers.showAllMarkerColors", json!({})).unwrap();
    assert!(s.state.hidden_marker_colors.is_empty());
    assert!(s.execute("markers.filterColors", json!({"hidden": ["Nope"]})).is_err());
    s.execute("markers.clearAll", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().markers.is_empty());
}

#[test]
fn marker_commands_leave_hidden_colours_alone_and_adding_shows_them_again() {
    let mut s = demo();
    s.execute("markers.clearAll", json!({})).unwrap();
    for (frame, color) in [(10, "Green"), (20, "Rose"), (30, "Green")] {
        s.execute("markers.add", json!({"frame": frame, "color": color})).unwrap();
    }
    let colors = |s: &Session| s.active_sequence().unwrap().markers.iter().map(|m| m.color).collect::<Vec<_>>();
    s.execute("markers.filterColors", json!({"color": "Rose", "visible": false})).unwrap();
    // Go to Next / Previous Marker step over it
    s.execute("playhead.set", json!({"frame": 10})).unwrap();
    s.execute("markers.goNext", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 30));
    s.execute("markers.goPrev", json!({})).unwrap();
    assert_eq!(s.playhead(), f(&s, 10));
    // Clear Selected Marker on its frame leaves it, and a hidden marker is still in the project
    s.execute("playhead.set", json!({"frame": 20})).unwrap();
    assert_eq!(s.execute("markers.clearCurrent", json!({})).unwrap(), json!({"cleared": 0, "hidden": 1}));
    assert_eq!(colors(&s), [Label::Green, Label::Rose, Label::Green]);
    // Clear Markers clears the shown ones only, in one undo step, and reports what it kept
    assert_eq!(s.execute("markers.clearAll", json!({})).unwrap(), json!({"cleared": 2, "hidden": 1}));
    assert_eq!(colors(&s), [Label::Rose]);
    assert_eq!(s.execute("edit.undo", json!({})).unwrap()["undone"], "Clear All Markers");
    assert_eq!(colors(&s).len(), 3);
    // every way of adding a marker in a hidden colour shows that colour again
    for (cmd, params) in [
        ("markers.add", json!({"frame": 40, "color": "Rose"})),
        ("markers.addRange", json!({"color": "Rose"})),
        ("markers.addChapter", json!({"frame": 50, "color": "Rose"})),
        ("markers.addFlashCue", json!({"frame": 55, "color": "Rose"})),
    ] {
        s.execute("markers.filterColors", json!({"color": "Rose", "visible": false})).unwrap();
        s.execute(cmd, params).unwrap();
        assert!(s.state.hidden_marker_colors.is_empty(), "{cmd}");
    }
    // a custom colour is filtered on its own: hiding it leaves its preset alone
    s.execute("markers.add", json!({"frame": 60, "color": "#123456"})).unwrap();
    let custom = s.active_sequence().unwrap().markers.iter().find(|m| m.custom_color.is_some()).unwrap().clone();
    s.execute("markers.filterColors", json!({"color": "#123456", "visible": false})).unwrap();
    assert!(!s.state.marker_shown(&custom));
    s.execute("markers.add", json!({"frame": 70, "color": "#123456"})).unwrap();
    assert!(s.state.marker_shown(&custom));
    // Undoing an add in a hidden colour removes the marker but leaves the colour shown: the
    // filter is view state and is not part of undo history.
    s.execute("markers.filterColors", json!({"color": "Rose", "visible": false})).unwrap();
    let id = s.execute("markers.add", json!({"frame": 80, "color": "Rose"})).unwrap()["marker"].as_u64().unwrap();
    assert!(s.state.hidden_marker_colors.is_empty());
    assert_eq!(s.execute("edit.undo", json!({})).unwrap()["undone"], "Add Marker");
    assert!(s.active_sequence().unwrap().markers.iter().all(|m| m.id.0 != id));
    assert!(s.state.hidden_marker_colors.is_empty(), "the colour stays shown after undoing the add");
}

#[test]
fn clearing_when_every_marker_is_hidden_changes_nothing_and_adds_no_undo_step() {
    let mut s = demo();
    s.execute("markers.clearAll", json!({})).unwrap();
    for frame in [10, 20] {
        s.execute("markers.add", json!({"frame": frame, "color": "Rose"})).unwrap();
    }
    s.execute("markers.filterColors", json!({"color": "Rose", "visible": false})).unwrap();
    s.execute("playhead.set", json!({"frame": 10})).unwrap();
    assert_eq!(s.execute("markers.clearCurrent", json!({})).unwrap(), json!({"cleared": 0, "hidden": 1}));
    assert_eq!(s.execute("markers.clearAll", json!({})).unwrap(), json!({"cleared": 0, "hidden": 2}));
    assert_eq!(s.active_sequence().unwrap().markers.len(), 2);
    // Neither no-op added an undo step: the last step is still adding the second marker.
    assert_eq!(s.execute("edit.undo", json!({})).unwrap()["undone"], "Add Marker");
    assert_eq!(s.active_sequence().unwrap().markers.len(), 1);
    assert!(s.state.hidden_marker_colors.contains(&Label::Rose), "undo leaves the filter alone");
}

#[test]
fn unknown_marker_colours_are_rejected_not_stored_as_green() {
    // Unknown names and non-string values must not silently become Green.
    let mut s = demo();
    let before = s.project.to_json();
    for cmd in ["markers.add", "markers.addRange", "markers.addChapter", "markers.addFlashCue"] {
        for color in [json!("White"), json!("NotAColor"), json!(3)] {
            let err = s.execute(cmd, json!({"frame": 10, "color": color})).unwrap_err().to_string();
            assert!(err.contains("Rose"), "{cmd}: the error lists the accepted names: {err}");
            assert_eq!(s.project.to_json(), before, "{cmd} {color} must not add a marker");
        }
    }
    let id = s.execute("markers.add", json!({"frame": 10, "color": "rose"})).unwrap()["marker"].as_u64().unwrap();
    let colour = |s: &Session| s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().color;
    assert_eq!(colour(&s), Label::Rose);
    assert!(s.execute("markers.edit", json!({"marker": id, "color": "NotAColor"})).is_err());
    assert_eq!(colour(&s), Label::Rose, "a bad colour leaves the marker unchanged");
    s.execute("markers.edit", json!({"marker": id, "color": "Teal"})).unwrap();
    assert_eq!(colour(&s), Label::Teal);
}

#[test]
fn edit_marker_sets_every_field_in_one_undo_step_and_rejects_hostile_values() {
    // #2416: the Edit Marker dialog's OK is one `markers.edit`
    let mut s = demo();
    let id = s.execute("markers.add", json!({"frame": 10})).unwrap()["marker"].as_u64().unwrap();
    let marker = |s: &Session| s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    let before = s.project.to_json();
    for p in [
        json!({"marker": id, "durationFrames": -1}),
        json!({"marker": id, "durationFrames": 10_000_001}),
        json!({"marker": id, "durationFrames": i64::MAX}),
        json!({"marker": id, "durationFrames": "12"}),
        json!({"marker": id, "durationFrames": 1.5}),
        json!({"marker": id, "kind": "nope"}),
        json!({"marker": id + 1000, "name": "x"}),
    ] {
        assert!(s.execute("markers.edit", p.clone()).is_err(), "{p} must be rejected");
        assert_eq!(s.project.to_json(), before, "{p} must leave the project unchanged");
    }
    s.execute("markers.edit", json!({"marker": id, "name": "Intro", "comment": "tighten", "color": "Blue", "durationFrames": 48, "kind": "chapter"})).unwrap();
    let m = marker(&s);
    assert_eq!((m.name.as_str(), m.comment.as_str(), m.color, m.kind), ("Intro", "tighten", Label::Blue, MarkerKind::Chapter));
    assert_eq!(m.duration, s.sequence_rate().tick_of(48));
    s.undo();
    assert_eq!(s.project.to_json(), before, "one undo restores the marker");
    // a null duration is "unchanged", like a missing one
    s.execute("markers.edit", json!({"marker": id, "durationFrames": null, "name": "n"})).unwrap();
    assert_eq!(marker(&s).name, "n");
}

#[test]
fn add_marker_rejects_bad_duration_frames() {
    let mut s = demo();
    let before = s.project.to_json();
    for p in [json!({"durationFrames": -1}), json!({"durationFrames": 5.5}), json!({"durationFrames": 10_000_001}), json!({"durationFrames": "10"})] {
        let err = s.execute("markers.add", p.clone()).unwrap_err().to_string();
        assert!(err.contains("durationFrames must be a whole number from 0 to 10000000"), "{p} was refused for the wrong reason: {err}");
        assert_eq!(s.project.to_json(), before, "{p} must leave the project unchanged");
    }
    let id = s.execute("markers.add", json!({"frame": 10, "durationFrames": 10})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!(m.duration, s.sequence_rate().tick_of(10));
    // absent and null stay "no duration"
    let id = s.execute("markers.add", json!({"frame": 20})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!(m.duration, Tick::ZERO);
    let id = s.execute("markers.add", json!({"frame": 30, "durationFrames": null})).unwrap()["marker"].as_u64().unwrap();
    let m = s.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone();
    assert_eq!(m.duration, Tick::ZERO);
}

#[test]
fn edit_marker_holds_source_markers_to_the_same_rules() {
    // #2470 review: a Source marker's edit went around the `kind` and duration checks
    let (mut s, bars) = fresh();
    s.execute("source.open", json!({"item": bars})).unwrap();
    let id = s.execute("markers.add", json!({"target": "source", "frame": 10})).unwrap()["marker"].as_u64().unwrap();
    let before = s.project.to_json();
    for p in [
        json!({"target": "source", "marker": id, "kind": 42, "name": "x"}),
        json!({"target": "source", "marker": id, "kind": "nope"}),
        json!({"target": "source", "marker": id, "durationFrames": 10_000_001}),
        json!({"target": "program", "marker": id, "kind": 42, "name": "x"}),
    ] {
        assert!(s.execute("markers.edit", p.clone()).is_err(), "{p} must be rejected");
        assert_eq!(s.project.to_json(), before, "{p} must leave the project unchanged");
    }
    s.execute("markers.edit", json!({"target": "source", "marker": id, "kind": "chapter", "durationFrames": null})).unwrap();
    let item = s.project.item(ItemId(bars)).unwrap();
    let m = item.as_media().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap();
    assert_eq!(m.kind, MarkerKind::Chapter);
}

#[test]
fn ripple_sequence_markers_follow_ripple_edits() {
    let mut s = demo();
    s.execute("markers.clearAll", json!({})).unwrap();
    let mk = |s: &mut Session, frame: i64| {
        s.execute("markers.add", json!({"frame": frame})).unwrap()["marker"].as_u64().unwrap();
    };
    mk(&mut s, 30);
    mk(&mut s, 200);
    let starts = |s: &Session| s.active_sequence().unwrap().markers.iter().map(|m| m.start).collect::<Vec<_>>();
    // off: extract leaves markers alone
    s.execute("markers.markIn", json!({"frame": 24})).unwrap();
    s.execute("markers.markOut", json!({"frame": 47})).unwrap();
    s.execute("sequence.extract", json!({})).unwrap();
    assert_eq!(starts(&s), vec![f(&s, 30), f(&s, 200)]);
    s.execute("edit.undo", json!({})).unwrap();
    // on: the marker inside goes, the later one moves left
    assert_eq!(s.execute("markers.rippleSequenceMarkers", json!({})).unwrap()["rippleSequenceMarkers"], json!(true));
    s.execute("sequence.extract", json!({})).unwrap();
    assert_eq!(starts(&s), vec![f(&s, 176)]);
    s.execute("edit.undo", json!({})).unwrap();
    // insert from the source pushes later markers right
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].item;
    s.execute("source.open", json!({"item": item.0})).unwrap();
    let r = s.sequence_rate();
    s.execute("project.setMarks", json!({"item": item.0, "in": r.tick_of(0).0, "out": r.tick_of(11).0})).unwrap();
    s.execute("markers.clearInOut", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 100})).unwrap();
    s.execute("source.insert", json!({})).unwrap();
    assert_eq!(starts(&s), vec![f(&s, 30), f(&s, 212)]);
    // ripple trim of the first clip's out point moves the later markers
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("timeline.setTrack", json!({"track": "A2", "syncLock": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": first.id.0, "edge": "out", "mode": "ripple", "deltaFrames": -6})).unwrap();
    let st = starts(&s);
    assert_eq!(st.last(), Some(&f(&s, 206)), "{st:?}");
}

#[test]
fn copy_paste_includes_sequence_markers() {
    let mut s = demo();
    s.execute("markers.clearAll", json!({})).unwrap();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("markers.add", json!({"frame": 10, "name": "a"})).unwrap();
    s.execute("timeline.select", json!({"clips": [first.id.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 500})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().markers.len(), 1, "off: markers stay behind");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("markers.copyPasteIncludesSequenceMarkers", json!({"on": true})).unwrap();
    s.execute("timeline.select", json!({"clips": [first.id.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("playhead.set", json!({"frame": 500})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let ms = &s.active_sequence().unwrap().markers;
    assert_eq!(ms.len(), 2);
    assert_eq!(ms[1].start, f(&s, 510));
    assert_eq!(ms[1].name, "a");
    assert_ne!(ms[0].id, ms[1].id);
}

#[test]
fn selection_follows_playhead() {
    let mut s = demo();
    s.execute("sequence.selectionFollowsPlayhead", json!({"on": true})).unwrap();
    s.execute("playhead.set", json!({"frame": 10})).unwrap();
    let q = s.active_sequence().unwrap();
    let v = q.video_tracks[0].item_at(f(&s, 10)).unwrap().id;
    let a = q.audio_tracks[0].item_at(f(&s, 10)).unwrap().id;
    assert!(s.state.selection.contains(&v) && s.state.selection.contains(&a), "{:?}", s.state.selection);
    s.execute("playhead.nextEdit", json!({})).unwrap();
    assert!(!s.state.selection.contains(&v), "moves on with the playhead");
    s.execute("sequence.selectionFollowsPlayhead", json!({})).unwrap();
    let sel = s.state.selection.clone();
    s.execute("playhead.set", json!({"frame": 10})).unwrap();
    assert_eq!(s.state.selection, sel, "off again");
}

/// #208: with no In / Out mark, Go to In / Go to Out move to the start / end of the sequence
/// (they did nothing); with marks they go to them.
#[test]
fn go_to_in_out_without_marks_go_to_the_sequence_ends() {
    let mut s = demo();
    let end = s.active_sequence().unwrap().duration();
    let mid = filmcraft_time::Tick(end.0 / 2);
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    s.execute("markers.goToIn", json!({})).unwrap();
    assert_eq!(s.playhead(), filmcraft_time::Tick::ZERO, "the start");
    s.execute("markers.goToOut", json!({})).unwrap();
    assert_eq!(s.playhead(), end, "the end");
    // with marks, the marks
    let at = filmcraft_time::Tick(end.0 / 4);
    s.execute("playhead.set", json!({"time": at.0})).unwrap();
    s.execute("markers.markIn", json!({})).unwrap();
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    s.execute("markers.goToIn", json!({})).unwrap();
    assert_eq!(s.playhead(), s.active_sequence().unwrap().mark_in.unwrap());
}

/// #483: media dropped in the empty space past the last track goes on a new track (with
/// `"new"`), one undo step; a placement that fails leaves no new track behind.
#[test]
fn place_on_new_tracks_adds_them_in_one_undo_step() {
    let (mut s, item) = fresh();
    let before = s.active_sequence().unwrap().clone();
    let (nv, na) = (before.video_tracks.len(), before.audio_tracks.len());
    let undo = s.history.undo.len();
    let r = s.execute("timeline.place", json!({"item": item, "track": "new", "audioTrack": "new", "time": 0})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (nv + 1, na + 1));
    let clips: Vec<ClipId> = r["clips"].as_array().unwrap().iter().map(|c| ClipId(c.as_u64().unwrap())).collect();
    assert_eq!(clips.len(), 2);
    assert_eq!(q.video_tracks[nv].items.iter().map(|i| i.id).collect::<Vec<_>>(), [clips[0]], "the picture is on the new top video track");
    assert_eq!(q.audio_tracks[na].items.iter().map(|i| i.id).collect::<Vec<_>>(), [clips[1]], "the sound is on the new last audio track");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.active_sequence().unwrap(), before);

    // only the picture gets a new track; the sound follows the given track
    s.execute("timeline.place", json!({"item": item, "track": "new", "audioTrack": "A1", "time": 0})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (nv + 1, na));
    assert_eq!((q.video_tracks[nv].items.len(), q.audio_tracks[0].items.len()), (1, 1));
    s.execute("edit.undo", json!({})).unwrap();

    // a placement that fails after the tracks were added: nothing changes
    assert!(s.execute("timeline.place", json!({"item": item, "track": "new", "audioTrack": "A99", "time": 0})).is_err());
    assert_eq!(*s.active_sequence().unwrap(), before);
    assert_eq!(s.history.undo.len(), undo);
}

/// #1104: a clip dragged into the empty space past the last track moves onto a new track (with
/// `"new"`), one undo step; a move that fails leaves no new track behind.
#[test]
fn move_to_new_track_adds_it_in_one_undo_step() {
    let (mut s, item) = fresh();
    let clips = place(&mut s, item, "V1", 0, 0, 10);
    let before = s.active_sequence().unwrap().clone();
    let nv = before.video_tracks.len();
    let undo = s.history.undo.len();
    s.execute("timeline.move", json!({"moves": [{"clip": clips[0], "track": "new", "time": 0}], "linked": false})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks.len(), nv + 1);
    assert_eq!(q.video_tracks[nv].items.iter().map(|i| i.id.0).collect::<Vec<_>>(), [clips[0]], "the clip is on the new top video track");
    assert!(q.video_tracks[0].items.is_empty());
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.active_sequence().unwrap(), before);

    assert!(s.execute("timeline.move", json!({"moves": [{"clip": 999_999, "track": "new", "time": 0}]})).is_err());
    assert_eq!(*s.active_sequence().unwrap(), before);
    assert_eq!(s.history.undo.len(), undo);
}

/// Lift and Extract put what they take off the timeline on the clipboard, cut at the In and Out
/// points, from the targeted tracks only, with the sequence markers in the range when Copy Paste
/// Includes Sequence Markers is on (#3019).
#[test]
fn lift_and_extract_put_the_range_on_the_clipboard() {
    for cmd in ["sequence.lift", "sequence.extract"] {
        let (mut s, item) = fresh();
        place(&mut s, item, "V1", 0, 0, 48);
        place(&mut s, item, "V2", 0, 0, 48);
        for t in ["V2", "A2"] {
            s.execute("timeline.setTargeting", json!({"track": t, "targeted": false})).unwrap();
        }
        s.execute("markers.copyPasteIncludesSequenceMarkers", json!({"on": true})).unwrap();
        s.execute("markers.add", json!({"frame": 15, "name": "inside"})).unwrap();
        s.execute("markers.add", json!({"frame": 30, "name": "after"})).unwrap();
        s.execute("markers.markIn", json!({"frame": 12})).unwrap();
        s.execute("markers.markOut", json!({"frame": 23})).unwrap();
        assert_eq!(s.execute(cmd, json!({})).unwrap()["copied"], json!(2), "{cmd}: the V1 and A1 pieces");
        s.execute("playhead.set", json!({"frame": 100})).unwrap();
        s.execute("edit.paste", json!({})).unwrap_or_else(|e| panic!("{cmd} then edit.paste: {e:?}"));
        let q = s.active_sequence().unwrap();
        let at = f(&s, 100);
        let pasted: Vec<_> = [&q.video_tracks[0], &q.audio_tracks[0]]
            .iter()
            .map(|t| t.items.iter().find(|i| i.start == at).unwrap_or_else(|| panic!("{cmd}: nothing pasted on {}", t.name)))
            .collect();
        for p in &pasted {
            assert_eq!((p.duration, p.source_in), (f(&s, 12), f(&s, 12)), "{cmd}: the pasted piece is frames 12-23 of the media");
        }
        assert!(pasted[0].link.is_some() && pasted[0].link == pasted[1].link, "{cmd}: the pasted video and audio stay linked");
        for t in [&q.video_tracks[1], &q.audio_tracks[1]] {
            assert!(t.items.iter().all(|i| i.start != at), "{cmd}: nothing from the untargeted {} is pasted", t.name);
        }
        let pasted_markers: Vec<_> = q.markers.iter().filter(|m| m.start >= at).map(|m| (m.start, m.name.as_str())).collect();
        assert_eq!(pasted_markers, vec![(f(&s, 103), "inside")], "{cmd}: only the marker inside the range comes along");
    }
}

/// Over a range with no clips on the targeted tracks, Lift and Extract copy nothing and Paste still
/// brings back what was copied before (#3019).
#[test]
fn lift_and_extract_over_no_clips_keep_the_clipboard() {
    for cmd in ["sequence.lift", "sequence.extract"] {
        let (mut s, item) = fresh();
        let clips = place(&mut s, item, "V1", 0, 0, 48);
        s.execute("timeline.select", json!({"clips": clips})).unwrap();
        s.execute("edit.copy", json!({})).unwrap();
        for t in ["V1", "A1"] {
            s.execute("timeline.setTargeting", json!({"track": t, "targeted": false})).unwrap();
        }
        s.execute("markers.markIn", json!({"frame": 12})).unwrap();
        s.execute("markers.markOut", json!({"frame": 23})).unwrap();
        assert_eq!(s.execute(cmd, json!({})).unwrap()["copied"], json!(0), "{cmd}");
        s.execute("playhead.set", json!({"frame": 100})).unwrap();
        s.execute("edit.paste", json!({})).unwrap_or_else(|e| panic!("{cmd} then edit.paste: {e:?}"));
        let q = s.active_sequence().unwrap();
        let pasted = q.video_tracks[0].items.iter().find(|i| i.start == f(&s, 100)).map(|i| i.duration);
        assert_eq!(pasted, Some(f(&s, 48)), "{cmd}: the earlier copy is pasted");
    }
}

/// The Timeline's clip menu offered Reveal Nested Sequence on plain clips and Join Through Edits
/// with no through edits; both failed when chosen. They are enabled when there is something to
/// reveal or join.
#[test]
fn reveal_nested_and_join_through_edits_are_enabled_only_when_they_can_act() {
    let mut s = demo();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [first.0]})).unwrap();
    s.execute("playhead.set", json!({"frame": 5})).unwrap();
    assert!(!s.is_enabled("sequence.revealNested"), "a plain clip, nothing nested under the playhead");
    assert!(!s.is_enabled("sequence.joinThroughEdits"), "the demo has no through edits");
    // a nested clip to reveal
    s.execute("clip.nest", json!({"name": "Nest"})).unwrap();
    let nest = s.active_sequence().unwrap().all_tracks().flat_map(|t| &t.items).find(|i| s.project.sequence(i.item).is_some()).map(|i| i.id).unwrap();
    s.execute("timeline.select", json!({"clips": [nest.0]})).unwrap();
    assert!(s.is_enabled("sequence.revealNested"));
    s.execute("sequence.revealNested", json!({})).unwrap();
    // a through edit to join
    let mut s = demo();
    s.execute("playhead.set", json!({"frame": 30})).unwrap();
    s.execute("sequence.addEditAllTracks", json!({})).unwrap();
    assert!(s.is_enabled("sequence.joinThroughEdits"));
    s.execute("edit.deselectAll", json!({})).unwrap();
    s.execute("sequence.joinThroughEdits", json!({})).unwrap();
    assert!(!s.is_enabled("sequence.joinThroughEdits"), "all joined");
}
