use super::*;
use filmcraft_project::{ClipId, ItemId, ItemKind, marked_end};
use filmcraft_time::{Tick, TimeRange};
use serde_json::json;

fn setup() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name":"Source test","width":1280,"height":720,"fps":24})).unwrap();
    s.execute("source.open", json!({"item":5})).unwrap();
    s
}
fn counts(s: &Session) -> (usize, usize) {
    let q = s.active_sequence().unwrap();
    (q.video_tracks.iter().map(|t| t.items.len()).sum(), q.audio_tracks.iter().map(|t| t.items.len()).sum())
}

#[test]
fn unmarked_source_defaults_to_full_span_without_writing_marks() {
    let s = setup();
    let view = clip_ops::source_view(&s, ItemId(5)).unwrap();
    assert_eq!(view.selected_range(), TimeRange::from_bounds(view.start, view.end));
    assert!(view.mark_in.is_none() && view.mark_out.is_none());
}

#[test]
fn marked_range_places_video_audio_or_linked_both_as_one_undo_step() {
    for (video, audio, expected) in [(true, false, (1, 0)), (false, true, (0, 1)), (true, true, (1, 1))] {
        let mut s = setup();
        let start = Tick::from_seconds_f64(1.0);
        let out = Tick::from_seconds_f64(3.0);
        s.execute("project.setMarks", json!({"item":5,"in":start.0,"out":out.0})).unwrap();
        let view = clip_ops::source_view(&s, ItemId(5)).unwrap();
        let range = view.selected_range();
        assert_eq!(range.end(), out + view.rate.frame_duration());
        let before = s.project.to_json();
        s.execute(
            "timeline.place",
            json!({"item":5,"track":"V1","audioTrack":"A1","time":0,"sourceIn":range.start.0,"duration":range.duration.0,"video":video,"audio":audio}),
        )
        .unwrap();
        assert_eq!(counts(&s), expected);
        let q = s.active_sequence().unwrap();
        for clip in q.all_tracks().flat_map(|t| t.items.iter()) {
            assert_eq!(clip.source_in, start);
            assert_eq!(clip.duration, q.settings.frame_rate.snap_nearest(range.duration));
        }
        if video && audio {
            assert!(q.video_tracks[0].items[0].link.is_some());
            assert_eq!(q.video_tracks[0].items[0].link, q.audio_tracks[0].items[0].link);
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), before);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(counts(&s), expected);
    }
}

/// `sourceIn` and `duration` accept the same time objects as `time`, and mean the same range as
/// the equivalent ticks.
#[test]
fn place_source_range_in_seconds_equals_ticks() {
    let place = |source_in: serde_json::Value, duration: serde_json::Value| {
        let mut s = setup();
        s.execute("timeline.place", json!({"item":5,"track":"V1","time":0,"sourceIn":source_in,"duration":duration,"audio":false})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
        (clip.source_in, clip.duration)
    };
    let (sin, dur) = (Tick::from_seconds_f64(1.0), Tick::from_seconds_f64(2.0));
    let by_ticks = place(json!(sin.0), json!(dur.0));
    assert_eq!(by_ticks.0, sin);
    assert_eq!(place(json!({"seconds": 1.0}), json!({"seconds": 2.0})), by_ticks);
    assert_eq!(place(json!({"seconds": 1.0}), json!(dur.0)), by_ticks);
    assert_eq!(place(json!(sin.0), json!({"seconds": 2.0})), by_ticks);
}

/// `frame` and `timecode` objects read against the rate of the thing they measure: `sourceIn` the
/// item's, `duration` the sequence's.
#[test]
fn place_source_range_in_frames_and_timecode_equals_ticks() {
    let place = |source_in: serde_json::Value, duration: serde_json::Value| {
        let mut s = setup();
        s.execute("timeline.place", json!({"item":5,"track":"V1","time":0,"sourceIn":source_in,"duration":duration,"audio":false})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
        (clip.source_in, clip.duration)
    };
    let s = setup();
    let item_rate = s.project.item(ItemId(5)).unwrap().frame_rate();
    let seq_rate = s.sequence_rate();
    let (sin, dur) = (item_rate.tick_of(12), seq_rate.tick_of(48));
    let by_ticks = place(json!(sin.0), json!(dur.0));
    assert_eq!(by_ticks.0, sin);
    assert_eq!(place(json!({"frame": 12}), json!({"frame": 48})), by_ticks);
    assert_eq!(place(json!({"time": sin.0}), json!({"time": dur.0})), by_ticks);
    assert_eq!(place(json!(sin.0), json!({"timecode": "00:00:02:00"})), by_ticks, "48 frames at 24 fps");
}

/// A `sourceIn` or `duration` that is neither ticks nor a time object (or is negative) is refused
/// before anything changes, also when `track` or `audioTrack` is `"new"`: no new track, the same
/// revision, and the redo history intact.
#[test]
fn place_malformed_source_range_is_refused_before_any_change() {
    for (key, bad) in [
        ("sourceIn", json!("1s")),
        ("sourceIn", json!({"seconds": "x"})),
        ("sourceIn", json!({})),
        ("sourceIn", json!({"bogus": 1})),
        ("sourceIn", json!(1.5)),
        ("sourceIn", json!(true)),
        ("sourceIn", json!(-1)),
        ("sourceIn", json!({"seconds": -1.0})),
        ("duration", json!("2s")),
        ("duration", json!({"seconds": "x"})),
        ("duration", json!({"timecode": "nope"})),
        ("duration", json!([1])),
        ("duration", json!(-1)),
        ("duration", json!({"frame": -24})),
    ] {
        // a placement undone: the redo history holds something worth keeping
        let mut s = setup();
        s.execute("timeline.place", json!({"item":5,"track":"V1","time":0})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
        assert!(redo >= 1);
        let before = s.project.to_json();
        let (nv, na) = (s.active_sequence().unwrap().video_tracks.len(), s.active_sequence().unwrap().audio_tracks.len());
        let revision = s.revision;

        for tracks in [
            json!({"track":"V1","audio":false}),
            json!({"track":"new","audio":false}),
            json!({"audioTrack":"new","video":false}),
            json!({"track":"new","audioTrack":"new"}),
        ] {
            let mut p = json!({"item":5,"time":0});
            for (k, v) in tracks.as_object().into_iter().flatten() {
                p[k.as_str()] = v.clone();
            }
            p[key] = bad.clone();
            assert!(s.execute("timeline.place", p).is_err(), "{key} = {bad} with {tracks}");
            let q = s.active_sequence().unwrap();
            assert_eq!((q.video_tracks.len(), q.audio_tracks.len()), (nv, na), "{key} = {bad} with {tracks}: no track added");
            assert_eq!(counts(&s), (0, 0));
            assert_eq!(s.project.to_json(), before, "{key} = {bad} with {tracks}");
            assert_eq!(s.revision, revision, "{key} = {bad} with {tracks}: revision");
            assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo), "{key} = {bad} with {tracks}: history");
        }
    }
}

/// Parameters that are wrong in other ways (stream flags, a negative `time`, a track that does not
/// exist) are refused before the `"new"` track is added as well.
#[test]
fn place_on_new_track_with_other_bad_params_changes_nothing() {
    let mut s = setup();
    s.execute("timeline.place", json!({"item":5,"track":"V1","time":0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
    let before = s.project.to_json();
    let revision = s.revision;
    for params in [
        json!({"item":5,"track":"new","audioTrack":"new","time":0,"video":"yes"}),
        json!({"item":5,"track":"new","audioTrack":"new","time":0,"audio":2}),
        json!({"item":5,"track":"new","audioTrack":"new","time":0,"video":false,"audio":false}),
        json!({"item":5,"track":"new","audioTrack":"new","time":-1}),
        json!({"item":5,"track":"new","audioTrack":"A99","time":0}),
        json!({"item":5,"track":"V99","audioTrack":"new","time":0}),
        json!({"item":999_999,"track":"new","time":0}),
    ] {
        assert!(s.execute("timeline.place", params.clone()).is_err(), "{params}");
        assert_eq!(s.project.to_json(), before, "{params}");
        assert_eq!(s.revision, revision, "{params}: revision");
        assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo), "{params}: history");
    }
}

/// A placement that only fails after the new track was added (a track of the wrong kind) is rolled
/// back whole: the project, the undo history and the redo history are as before.
#[test]
fn place_on_new_track_rolls_back_a_late_failure() {
    let mut s = setup();
    s.execute("timeline.place", json!({"item":5,"track":"V1","time":0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let (undo, redo) = (s.history.undo.len(), s.history.redo.len());
    let before = s.project.to_json();
    // `audioTrack` names a video track: only known once the tracks exist
    assert!(s.execute("timeline.place", json!({"item":5,"track":"new","audioTrack":"V1","time":0})).is_err());
    assert_eq!(s.project.to_json(), before);
    assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo, redo));
}

#[test]
fn invalid_stream_choices_and_locked_destinations_do_not_mutate_project() {
    let mut s = setup();
    let before = s.project.to_json();
    for params in [json!({"video":false,"audio":false}), json!({"video":"yes"}), json!({"audio":2})] {
        let mut p = json!({"item":5,"track":"V1","audioTrack":"A1","time":0});
        for (k, v) in params.as_object().unwrap() {
            p[k] = v.clone();
        }
        assert!(s.execute("timeline.place", p).is_err());
        assert_eq!(s.project.to_json(), before);
    }
    let id = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().audio_tracks[0].locked = true;
    let locked = s.project.to_json();
    assert!(s.execute("timeline.place", json!({"item":5,"track":"V1","audioTrack":"A1","time":0,"video":true,"audio":true})).is_err());
    assert_eq!(s.project.to_json(), locked);
}

#[test]
fn audio_only_source_drops_only_sound() {
    let mut s = setup();
    s.execute("timeline.place", json!({"item":11,"track":"A2","time":0,"video":false,"audio":true})).unwrap();
    assert_eq!(counts(&s), (0, 1));
    assert_eq!(s.active_sequence().unwrap().audio_tracks[1].items.len(), 1);
}

fn subclip_session(video: bool, audio: bool) -> (Session, ItemId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name":"Subclip test","fps":24})).unwrap();
    let parent =
        s.execute("file.newOfflineFile", json!({"name":"Parent","video":video,"audio":audio,"fps":24,"seconds":10})).unwrap()["item"].as_u64().unwrap();
    let sub = s.execute("clip.makeSubclip", json!({"item":parent,"startFrame":10,"endFrame":60})).unwrap()["item"].as_u64().unwrap();
    (s, ItemId(sub))
}

/// A subclip's `sourceIn` frame / timecode counts frames of the parent media (24 fps here), not
/// the subclip's own default rate (23.976), the same as the Source monitor's marks.
#[test]
fn place_subclip_source_in_frames_use_the_parent_media_rate() {
    let (mut s, sub) = subclip_session(true, false);
    let ItemKind::Subclip { parent, .. } = s.project.item(sub).unwrap().kind else { panic!("expected a subclip") };
    let want = s.project.item(parent).unwrap().frame_rate().tick_of(25);
    s.execute("timeline.place", json!({"item":sub.0,"track":"V1","time":0,"sourceIn":{"frame":25}})).unwrap();
    s.execute("timeline.place", json!({"item":sub.0,"track":"V1","time":want.0 * 10,"sourceIn":{"timecode":"00:00:01:01"}})).unwrap();
    let items = &s.active_sequence().unwrap().video_tracks[0].items;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|c| c.source_in == want), "{:?} != {want:?}", items.iter().map(|c| c.source_in).collect::<Vec<_>>());
}

fn assert_subclip_placement(s: &Session, item: ItemId, expected: (usize, usize)) {
    assert_eq!(counts(s), expected);
    let q = s.active_sequence().unwrap();
    let ItemKind::Subclip { range, .. } = &s.project.item(item).unwrap().kind else { panic!("expected a subclip") };
    for clip in q.all_tracks().flat_map(|t| t.items.iter()) {
        assert_eq!(clip.item, item);
        assert_eq!(clip.source_in, range.start);
        assert_eq!(clip.duration, q.settings.frame_rate.snap_nearest(range.duration));
    }
    if expected == (1, 1) {
        let video = &q.video_tracks[0].items[0];
        let audio = &q.audio_tracks[0].items[0];
        assert!(video.link.is_some());
        assert_eq!(video.link, audio.link);
    }
}

#[test]
fn subclip_placement_keeps_parent_streams_range_and_history() {
    for (video, audio, expected) in [(true, true, (1, 1)), (false, true, (0, 1)), (true, false, (1, 0))] {
        let (mut s, sub) = subclip_session(video, audio);
        let before = s.project.to_json();
        s.execute("timeline.place", json!({"item":sub.0,"track":"V1","audioTrack":"A1","time":0,"video":true,"audio":true})).unwrap();
        assert_subclip_placement(&s, sub, expected);
        let placed = s.project.to_json();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), before);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), placed);
        s.project = std::sync::Arc::new(Project::from_json(&placed).unwrap());
        assert_subclip_placement(&s, sub, expected);
    }
}

#[test]
fn subclip_audio_can_be_placed_on_an_audio_track() {
    for video in [false, true] {
        let (mut s, sub) = subclip_session(video, true);
        s.execute("timeline.place", json!({"item":sub.0,"track":"A1","time":0,"video":false,"audio":true})).unwrap();
        assert_subclip_placement(&s, sub, (0, 1));
    }
    let (mut s, sub) = subclip_session(true, false);
    let before = s.project.to_json();
    assert!(s.execute("timeline.place", json!({"item":sub.0,"track":"A1","time":0,"video":false,"audio":true})).is_err());
    assert_eq!(s.project.to_json(), before);
}

#[test]
fn source_insert_and_overwrite_keep_subclip_sound() {
    for command in ["source.insert", "source.overwrite"] {
        for (video, audio, expected) in [(true, true, (1, 1)), (false, true, (0, 1)), (true, false, (1, 0))] {
            let (mut s, sub) = subclip_session(video, audio);
            s.execute("source.open", json!({"item":sub.0})).unwrap();
            s.execute(command, json!({})).unwrap();
            assert_subclip_placement(&s, sub, expected);
        }
    }
}

#[test]
fn subclip_placement_can_add_tracks_for_parent_streams() {
    for (video, audio, expected) in [(true, true, (1, 1)), (false, true, (0, 1)), (true, false, (1, 0))] {
        let (mut s, sub) = subclip_session(video, audio);
        let before = s.project.to_json();
        s.execute("timeline.place", json!({"item":sub.0,"track":"new","audioTrack":"new","time":0})).unwrap();
        assert_eq!(counts(&s), expected);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), before);
    }
}

#[test]
fn subclip_placement_keeps_parent_channel_map_and_all_audio_streams() {
    let (mut s, sub) = subclip_session(true, true);
    let parent = s.project.resolve_media(sub).unwrap().0;
    let m = std::sync::Arc::make_mut(&mut s.project).item_mut(parent).unwrap().as_media_mut().unwrap();
    m.info.audio_streams.push(m.info.audio_streams[0].clone());
    m.interpret.audio_channels = Some(filmcraft_project::AudioChannelMap { format: filmcraft_project::AudioChannels::Mono, clips: vec![vec![1], vec![0]] });
    s.execute("timeline.place", json!({"item":sub.0,"track":"V1","audioTrack":"A1","time":0})).unwrap();
    assert_eq!(counts(&s), (1, 3));
    let q = s.active_sequence().unwrap();
    let link = q.video_tracks[0].items[0].link;
    assert!(link.is_some());
    for (index, (stream, channels)) in [(0, vec![1]), (0, vec![0]), (1, vec![])].into_iter().enumerate() {
        let clip = &q.audio_tracks[index].items[0];
        assert_eq!(clip.item, sub);
        assert_eq!(clip.audio_stream, stream);
        assert_eq!(clip.source_channels, channels);
        assert_eq!(clip.link, link);
    }
}

#[test]
fn malformed_source_spans_are_bounded() {
    let s = setup();
    let mut view = clip_ops::source_view(&s, ItemId(5)).unwrap();
    view.mark_in = Some(Tick::MAX);
    view.mark_out = Some(Tick::ZERO);
    let range = view.selected_range();
    assert_eq!(range.start, view.end);
    assert_eq!(range.duration, Tick::ZERO);
    view.end = Tick::ZERO;
    view.start = Tick::from_seconds_f64(1.0);
    assert_eq!(view.selected_range().duration, Tick::ZERO);
}

/// #1101: a placement that starts between frames must not run past `time + duration`, and the
/// frame count `sequence.inspect` reports is the one export renders.
#[test]
fn sub_frame_place_ends_at_requested_end_and_inspect_matches_export_frames() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name":"f","width":640,"height":360,"fps":24,"video":1,"audio":2})).unwrap();
    let rate = s.sequence_rate();
    let fd = rate.frame_duration().0;
    let end = rate.tick_of(120).0;
    s.execute("timeline.place", json!({"item":5,"track":"V1","audioTrack":"A1","frame":0,"sourceIn":0,"duration":end})).unwrap();
    // a third of a frame after frame 60, ending exactly on frame 120
    let at = rate.tick_of(60).0 + fd / 3;
    let placed = s.execute("timeline.place", json!({"item":5,"track":"A2","time":at,"sourceIn":0,"duration":end - at})).unwrap();
    let clip = placed["clips"][0].as_u64().unwrap();
    let js = s.execute("sequence.inspect", json!({})).unwrap();
    let c = js["audio"][1]["items"].as_array().unwrap().iter().find(|c| c["clip"] == clip).unwrap().clone();
    assert!(c["end"].as_i64().unwrap() <= end, "clip runs past the requested end: {c}");
    assert_eq!(rate.snap(Tick(c["start"].as_i64().unwrap())).0, c["start"].as_i64().unwrap(), "clip starts between frames: {c}");
    assert_eq!(js["duration"], end);
    let frames = s.execute("export.resolve", json!({})).unwrap()["frames"].clone();
    assert_eq!(js["durationFrames"], frames);
    assert_eq!(frames, 120);
}

/// A sequence that ends between frames (a clip moved to a sub-frame time) still reports the
/// frame count export renders, the partial last frame included.
#[test]
fn inspect_duration_frames_counts_a_partial_last_frame_like_export() {
    let mut s = setup();
    let rate = s.sequence_rate();
    let placed = s.execute("timeline.place", json!({"item":5,"track":"V1","audioTrack":"A1","frame":0,"sourceIn":0,"duration":rate.tick_of(48).0})).unwrap();
    let clips: Vec<u64> = placed["clips"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
    let tracks = s.active_sequence().map(|q| (q.video_tracks[0].id.0, q.audio_tracks[0].id.0)).unwrap();
    let t = rate.frame_duration().0 / 3;
    s.execute("timeline.move", json!({"moves":[{"clip":clips[0],"track":tracks.0,"time":t},{"clip":clips[1],"track":tracks.1,"time":t}]})).unwrap();
    let js = s.execute("sequence.inspect", json!({})).unwrap();
    let frames = s.execute("export.resolve", json!({})).unwrap()["frames"].clone();
    assert_eq!(js["durationFrames"], frames);
    assert_eq!(frames, 49);
}

/// Video and audio tracks of the active sequence that hold a clip.
fn filled_tracks(s: &Session) -> (usize, usize) {
    let q = s.active_sequence().unwrap();
    (q.video_tracks.iter().filter(|t| !t.items.is_empty()).count(), q.audio_tracks.iter().filter(|t| !t.items.is_empty()).count())
}

/// #1887: the Timeline's drop preview draws `placement_lanes` tracks, so they must be the tracks
/// `timeline.place` fills, for every way an item can spread over several tracks.
#[test]
fn placement_lanes_are_the_tracks_a_placement_fills() {
    let full = |s: &Session, item: ItemId| TimeRange::new(Tick::ZERO, s.project.item(item).unwrap().duration());
    // picture and sound, either one alone
    for (video, audio) in [(true, true), (true, false), (false, true)] {
        let mut s = setup();
        let lanes = s.placement_lanes(ItemId(5), full(&s, ItemId(5)), video, audio);
        s.execute("timeline.place", json!({"item":5,"track":"V1","audioTrack":"A1","time":0,"video":video,"audio":audio})).unwrap();
        assert_eq!(lanes, filled_tracks(&s), "video {video}, audio {audio}");
    }
    // Modify ▸ Audio Channels with two clips, and a second container audio stream: three audio tracks
    let mut s = setup();
    let m = std::sync::Arc::make_mut(&mut s.project).item_mut(ItemId(5)).unwrap().as_media_mut().unwrap();
    m.info.audio_streams.push(m.info.audio_streams[0].clone());
    m.interpret.audio_channels = Some(filmcraft_project::AudioChannelMap { format: filmcraft_project::AudioChannels::Mono, clips: vec![vec![1], vec![0]] });
    let lanes = s.placement_lanes(ItemId(5), full(&s, ItemId(5)), true, true);
    assert_eq!(lanes, (1, 3));
    s.execute("timeline.place", json!({"item":5,"track":"V1","audioTrack":"A1","time":0})).unwrap();
    assert_eq!(lanes, filled_tracks(&s));
    // the nest toggle off: a sequence edits in as its clips, one track per source track with clips
    let mut s = setup();
    let active = s.state.active_sequence;
    let demo = s.project.items.values().find(|i| i.as_sequence().is_some() && Some(i.id) != active).map(|i| i.id).unwrap();
    s.execute("sequence.nestSequences", json!({"on": false})).unwrap();
    let lanes = s.placement_lanes(demo, full(&s, demo), true, true);
    assert!(lanes.0 > 1 && lanes.1 > 0, "the demo sequence spans several tracks: {lanes:?}");
    s.execute("timeline.place", json!({"item":demo.0,"track":"V1","audioTrack":"A1","time":0})).unwrap();
    assert_eq!(lanes, filled_tracks(&s));
    // nested, the same sequence is one clip per kind
    let mut s = setup();
    let lanes = s.placement_lanes(demo, full(&s, demo), true, true);
    s.execute("timeline.place", json!({"item":demo.0,"track":"V1","audioTrack":"A1","time":0})).unwrap();
    assert_eq!(lanes, filled_tracks(&s));
    assert_eq!(lanes, (1, 1));
}

/// Three-point editing: a Program Out with no In back-times Insert and Overwrite, so the source
/// range ends at the end of the Out frame instead of starting at the playhead. An edit longer than
/// the time before the Out starts at the sequence start, never before it.
#[test]
fn program_out_alone_back_times_the_source_range() {
    for command in ["source.insert", "source.overwrite"] {
        for out in [200, 5] {
            let mut s = Session::default();
            s.execute("file.openDemoProject", json!({})).unwrap();
            s.execute("source.open", json!({"item": 9})).unwrap();
            s.execute("markers.markIn", json!({"frame": 30, "target": "source"})).unwrap();
            s.execute("markers.markOut", json!({"frame": 50, "target": "source"})).unwrap();
            s.execute("markers.markOut", json!({"frame": out, "target": "program"})).unwrap();
            s.execute("playhead.set", json!({"frame": 102})).unwrap();
            let playhead = s.playhead();
            let q = s.active_sequence().unwrap();
            assert_eq!(q.mark_in, None);
            let end = marked_end(q.mark_out, q.settings.frame_rate).unwrap();
            let v = s.execute(command, json!({})).unwrap();
            let ids: Vec<ClipId> = v["clips"].as_array().unwrap().iter().map(|id| ClipId(id.as_u64().unwrap())).collect();
            assert!(!ids.is_empty());
            let q = s.active_sequence().unwrap();
            for id in &ids {
                let (_, clip) = q.find_item(*id).unwrap();
                assert_ne!(clip.start, playhead, "{command}, Out {out}: the Out mark is used, not the playhead");
                if clip.duration < end {
                    assert_eq!(clip.end(), end, "{command}, Out {out}: the source range ends at the end of the Out frame");
                } else {
                    assert_eq!(clip.start, Tick::ZERO, "{command}, Out {out}: a back-timed edit starts no earlier than the sequence");
                }
            }
        }
    }
}

/// A Program Out alone back-times a split edit by the channel the edit places that reaches
/// furthest: with sound running past the picture, the sound ends at the end of the Out frame, and
/// with sound not patched the picture does.
#[test]
fn program_out_alone_back_times_by_the_channels_placed() {
    for sound_patched in [true, false] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Test"})).unwrap();
        let bars = s.execute("file.newBarsAndTone", json!({"seconds": 20.0})).unwrap()["item"].as_u64().unwrap();
        s.execute("source.open", json!({"item": bars})).unwrap();
        let r = s.sequence_rate();
        s.execute("project.setMarks", json!({"item": bars, "in": r.tick_of(48).0, "out": r.tick_of(95).0})).unwrap();
        // L-cut: the sound runs on past the picture's Out
        s.execute("markers.markSplitAudioOut", json!({"target": "source", "time": r.tick_of(120).0})).unwrap();
        s.execute("markers.markOut", json!({"frame": 300, "target": "program"})).unwrap();
        s.execute("playhead.set", json!({"frame": 0})).unwrap();
        if !sound_patched {
            s.execute("timeline.toggleAllSourceAudio", json!({})).unwrap();
        }
        let q = s.active_sequence().unwrap();
        let end = marked_end(q.mark_out, q.settings.frame_rate).unwrap();
        s.execute("source.overwrite", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        let v = q.video_tracks[0].items.first().unwrap();
        let a = q.audio_tracks[0].items.first();
        assert_eq!(a.is_some(), sound_patched);
        if let Some(a) = a {
            assert!(a.end() > v.end(), "the sound runs past the picture");
            assert_eq!(a.end(), end, "the sound ends at the end of the Out frame");
        } else {
            assert_eq!(v.end(), end, "with sound not patched the picture ends at the end of the Out frame");
        }
    }
}

/// Three-point editing: with the Program In and Out set, Insert and Overwrite of a source without an
/// Out fill just the marked span, from the source In or the source start. The cut after the Out
/// stays as it was, or with Insert moves by the marked span.
#[test]
fn program_in_and_out_limit_a_source_edit_without_an_out() {
    let forest = ItemId(9);
    for command in ["source.insert", "source.overwrite"] {
        for source_in in [None, Some(5)] {
            let mut s = Session::default();
            s.execute("file.openDemoProject", json!({})).unwrap();
            let src_in = source_in.map(|f| s.project.item_rate(forest).tick_of(f));
            if let Some(t) = src_in {
                s.execute("project.setMarks", json!({"item": forest.0, "in": t.0})).unwrap();
            }
            s.execute("source.open", json!({"item": forest.0})).unwrap();
            s.execute("markers.markIn", json!({"frame": 10, "target": "program"})).unwrap();
            s.execute("markers.markOut", json!({"frame": 20, "target": "program"})).unwrap();
            let q = s.active_sequence().unwrap();
            let at = q.mark_in.unwrap();
            let end = marked_end(q.mark_out, q.settings.frame_rate).unwrap();
            let later: Vec<_> =
                q.all_tracks().flat_map(|t| t.items.iter().filter(|c| c.start >= end).map(|c| (t.id, c.id, c.start, c.duration, c.source_in))).collect();
            let v = s.execute(command, json!({})).unwrap();
            let ids: Vec<ClipId> = v["clips"].as_array().unwrap().iter().map(|id| ClipId(id.as_u64().unwrap())).collect();
            assert!(!ids.is_empty());
            let q = s.active_sequence().unwrap();
            let mut lanes = Vec::new();
            for id in &ids {
                let (track, clip) = q.find_item(*id).unwrap();
                assert_eq!((clip.start, clip.end()), (at, end), "{command} {source_in:?}");
                assert_eq!(clip.source_in, src_in.unwrap_or(Tick::ZERO), "{command} {source_in:?}");
                assert!(clip.duration < s.project.item(forest).unwrap().duration());
                lanes.push(track);
            }
            let shift = if command == "source.insert" { end - at } else { Tick::ZERO };
            let moved: Vec<_> = later.iter().filter(|l| lanes.contains(&l.0)).collect();
            assert!(!moved.is_empty());
            for (track, id, start, duration, sin) in moved {
                let (now_track, clip) = q.find_item(*id).unwrap();
                assert_eq!(now_track, *track);
                assert_eq!((clip.start, clip.duration, clip.source_in), (*start + shift, *duration, *sin), "{command} {source_in:?}");
            }
        }
    }
}

/// A source with split points keeps its own ranges inside a marked span: no channel shrinks to a single frame.
#[test]
fn program_in_and_out_leave_a_source_with_split_points_its_ranges() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Test"})).unwrap();
    let bars = s.execute("file.newBarsAndTone", json!({"seconds": 20.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("source.open", json!({"item": bars})).unwrap();
    let r = s.sequence_rate();
    s.execute("markers.markSplitAudioIn", json!({"target": "source", "time": r.tick_of(48).0})).unwrap();
    s.execute("markers.markIn", json!({"frame": 10, "target": "program"})).unwrap();
    s.execute("markers.markOut", json!({"frame": 20, "target": "program"})).unwrap();
    s.execute("source.overwrite", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    let picture = q.video_tracks[0].items.first().unwrap();
    let sound = q.audio_tracks[0].items.first().unwrap();
    for clip in [picture, sound] {
        assert!(clip.duration > r.frame_duration(), "{:?}", clip.duration);
    }
}
