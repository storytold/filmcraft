//! Multi-clip audio placement: `audio_placement_specs` and dynamic audio track allocation.

use filmcraft_media::MediaSource;
use filmcraft_project::{AudioChannels, ItemId, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use serde_json::json;

use crate::Session;
use crate::commands::{AudioPlacementSpec, audio_placement_specs, ensure_audio_tracks};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn active(s: &Session) -> ItemId {
    s.state.active_sequence.expect("demo session has an active sequence")
}

#[test]
fn specs_always_place_one_clip_on_the_destination() {
    assert_eq!(audio_placement_specs(&[], 1), vec![AudioPlacementSpec { track_offset: 0, audio_stream: 0, source_channels: None }]);
    assert_eq!(audio_placement_specs(&[vec![0, 1]], 1).len(), 1);
}

#[test]
fn specs_put_further_clips_on_the_tracks_below() {
    let specs = audio_placement_specs(&[vec![0], vec![1], vec![2, 3]], 1);
    let got: Vec<(usize, Option<Vec<u16>>)> = specs.into_iter().map(|s| (s.track_offset, s.source_channels)).collect();
    assert_eq!(got, vec![(0, None), (1, Some(vec![1])), (2, Some(vec![2, 3]))]);
}

#[test]
fn specs_are_capped_for_hostile_channel_maps() {
    let clips = vec![vec![0u16]; 100_000];
    assert!(audio_placement_specs(&clips, usize::MAX).len() <= crate::sequence_tools::MAX_TRACKS);
}

#[test]
fn specs_append_container_streams_after_channel_map_clips() {
    let specs = audio_placement_specs(&[vec![1], vec![0]], 3);
    assert_eq!(
        specs.iter().map(|s| (s.track_offset, s.audio_stream, s.source_channels.clone())).collect::<Vec<_>>(),
        vec![(0, 0, None), (1, 0, Some(vec![0])), (2, 1, None), (3, 2, None)]
    );
    assert_eq!(audio_placement_specs(&[], 0).len(), 1);
}

#[test]
fn placing_media_with_two_streams_expands_tracks_and_keeps_stream_indices() {
    let mut s = Session::default();
    let mut p = (*s.project).clone();
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Two streams", Default::default(), 1, 1, None);
    let source = filmcraft_media::generators::GeneratorSource::new(filmcraft_media::Generator::BarsAndTone, 32, 32, rate, rate.tick_of(24));
    let mut info = source.info().clone();
    info.audio_streams.push(info.audio_streams[0].clone());
    let item = p.add_item(
        "two streams",
        filmcraft_project::Label::Iris,
        filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::Generator(filmcraft_media::Generator::BarsAndTone),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let (vdest, adest) = {
        let q = p.sequence(seq).unwrap();
        (q.video_tracks[0].id, q.audio_tracks[0].id)
    };
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(seq);
    let ids = crate::commands::place_item(
        &mut s,
        crate::commands::ItemPlacement {
            item,
            range: TimeRange::new(Tick::ZERO, rate.tick_of(24)),
            at: Tick::ZERO,
            vdest: Some(vdest),
            adest: Some(adest),
            insert: false,
            label: "test",
            audio_split: None,
        },
    )
    .unwrap();
    assert_eq!(ids.len(), 3);
    let q = s.project.sequence(seq).unwrap();
    assert_eq!(q.audio_tracks.len(), 2);
    let (a, b) = (&q.audio_tracks[0].items[0], &q.audio_tracks[1].items[0]);
    assert_eq!((a.audio_stream, b.audio_stream), (0, 1));
    assert_eq!(a.link, b.link);
    assert!(a.link.is_some());
    assert_ne!(a.id, b.id);
    assert_eq!(a.source_in, b.source_in);
    assert_eq!(a.start, b.start);
}

#[test]
fn clip_peaks_measure_the_stream_the_clip_plays() {
    let mut s = Session::default();
    let mut p = (*s.project).clone();
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("Two streams", Default::default(), 1, 1, None);
    let source = filmcraft_media::generators::GeneratorSource::new(filmcraft_media::Generator::BarsAndTone, 32, 32, rate, rate.tick_of(24));
    let mut info = source.info().clone();
    info.audio_streams.push(info.audio_streams[0].clone());
    let item = p.add_item(
        "two streams",
        filmcraft_project::Label::Iris,
        filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::Generator(filmcraft_media::Generator::BarsAndTone),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let (vdest, adest) = {
        let q = p.sequence(seq).unwrap();
        (q.video_tracks[0].id, q.audio_tracks[0].id)
    };
    s.project = std::sync::Arc::new(p);
    s.state.active_sequence = Some(seq);
    let ids = crate::commands::place_item(
        &mut s,
        crate::commands::ItemPlacement {
            item,
            range: TimeRange::new(Tick::ZERO, rate.tick_of(24)),
            at: Tick::ZERO,
            vdest: Some(vdest),
            adest: Some(adest),
            insert: false,
            label: "test",
            audio_split: None,
        },
    )
    .unwrap();
    let q = s.project.sequence(seq).unwrap();
    let (a, b) = (q.audio_tracks[0].items[0].id, q.audio_tracks[1].items[0].id);
    assert!(ids.contains(&a) && ids.contains(&b));
    let peaks = crate::mixer::clip_peaks(&s, &[a, b]);
    let db = |c: filmcraft_project::ClipId| peaks.iter().find(|(id, _)| *id == c).map(|(_, d)| *d).unwrap();
    // The generator only has stream 0, so the clip playing stream 1 is silent, not a copy of stream 0.
    assert!(db(a) > -30.0, "{peaks:?}");
    assert!(db(b) < -100.0, "{peaks:?}");
}

#[test]
fn missing_audio_tracks_are_cloned_from_the_destination() {
    let s = demo();
    let seq = active(&s);
    let mut p = (*s.project).clone();
    let have = p.sequence(seq).map(|q| q.audio_tracks.len()).unwrap_or(0);
    assert!(have >= 1);
    if let Some(t) = p.sequence_mut(seq).and_then(|q| q.audio_tracks.get_mut(0)) {
        t.channels = AudioChannels::Mono;
        t.volume_db = -3.0;
        t.locked = true;
    }
    let ids = ensure_audio_tracks(&mut p, seq, 0, have + 3, "test").unwrap();
    assert_eq!(ids.len(), have + 3);
    let q = p.sequence(seq).unwrap();
    for t in &q.audio_tracks[have..] {
        assert_eq!(t.kind, TrackKind::Audio);
        assert_eq!(t.channels, AudioChannels::Mono);
        assert_eq!(t.volume_db, -3.0);
        assert!(t.items.is_empty() && !t.locked);
    }
    let mut unique = ids.clone();
    unique.sort_by_key(|t| t.0);
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "track ids are unique");
    // enough tracks already: nothing is added
    let again = ensure_audio_tracks(&mut p, seq, 0, have + 3, "test").unwrap();
    assert_eq!(again, ids);
}

/// #823: a container with two PCM tracks imports both streams, and overwrite places linked clips.
#[test]
fn import_keeps_every_audio_stream_and_places_linked_clips() {
    use filmcraft_isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    for (rate, value) in [(48_000u32, 8192i16), (24_000, -16384)] {
        let entry = SampleEntry::pcm(PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: rate as f64 });
        let track = mux.add_track(TrackConfig::new(entry, rate)).unwrap();
        let data: Vec<u8> = (0..rate / 10).flat_map(|_| value.to_le_bytes()).collect();
        mux.write_sample(track, WriteSample { data: &data, duration: rate / 10, composition_offset: 0, is_sync: true }).unwrap();
    }
    let bytes = mux.finish().unwrap().into_inner();
    let mut s = Session::default();
    let item = crate::commands::import_bytes(&mut s, "/two-audio.mov", bytes.into(), None).unwrap();
    let streams = s.project.item(item).unwrap().as_media().unwrap().info.audio_streams.len();
    assert_eq!(streams, 2);
    s.execute("file.newSequence", json!({"name": "S", "fromItem": item.0, "video": 1, "audio": 1})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let q = s.project.sequence(seq).unwrap();
    assert_eq!(q.audio_tracks.len(), 2);
    let (a, b) = (&q.audio_tracks[0].items[0], &q.audio_tracks[1].items[0]);
    assert_eq!((a.audio_stream, b.audio_stream), (0, 1));
    assert_eq!(a.link, b.link);
    assert!(a.link.is_some());
}

#[test]
fn hostile_track_counts_are_an_error_not_a_crash() {
    let s = demo();
    let seq = active(&s);
    let mut p = (*s.project).clone();
    assert!(ensure_audio_tracks(&mut p, seq, usize::MAX, usize::MAX, "test").is_err());
    assert!(ensure_audio_tracks(&mut p, seq, 0, 1_000_000, "test").is_err());
    assert!(ensure_audio_tracks(&mut p, ItemId(u64::MAX), 0, 1, "test").is_err());
}

/// A sound placed to the end of its media holds all of it: it ends on the first frame at or after the media's end,
/// with less than a frame of silence, never on the frame before, which cuts the last milliseconds off.
fn assert_holds_its_media_to_the_end(it: &filmcraft_project::TrackItem, media: Tick, rate: FrameRate) {
    assert!(it.source_out() >= media, "the clip ends at {:?} and cuts the end off its media, {media:?}", it.source_out());
    assert!(it.source_out() - media < rate.frame_duration(), "less than a frame of silence: {:?} for {media:?}", it.source_out());
    assert_eq!(rate.snap(it.end()), it.end(), "a placed clip ends on a frame");
}

/// A sound whose length is not a whole number of frames (the score: 60 s at 23.976) is placed whole. A trim of its Out
/// edge stops at the media end and replies with how far the edge moved.
#[test]
fn placed_sound_keeps_its_end_and_trim_replies_the_delta_it_applied() {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let media = s.project.item(music).unwrap().duration();
    assert_ne!(rate.snap(media), media, "fixture: the score is not a whole number of frames long");
    let placed = s.execute("timeline.place", json!({"item": music.0, "track": "A1", "time": 0})).unwrap();
    let clip = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    let get = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_holds_its_media_to_the_end(&get(&s), media, rate);
    for delta in [Tick(-1_234_567_891), rate.tick_of(2)] {
        let before = get(&s);
        let r = s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "mode": "regular", "delta": delta.0})).unwrap();
        let after = get(&s);
        assert_eq!(Tick(r["delta"].as_i64().unwrap()), after.end() - before.end(), "trim by {delta:?}: the reply is the move made");
        assert!(after.source_out() <= media, "trim by {delta:?} ends at {:?}, past {media:?}", after.source_out());
    }
}

/// A sound clip that ends one rounded-up frame past the end of its media: a trim of
/// its Out edge pulls the edge back to the media end, further than the delta asked for, and the
/// reply names that move, not the delta asked for.
#[test]
fn trim_of_a_sound_past_its_media_replies_the_move_it_made() {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let media = s.project.item(music).unwrap().duration();
    let placed = s.execute("timeline.place", json!({"item": music.0, "track": "A1", "time": 0})).unwrap();
    let clip = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    let seq = active(&s);
    let (_, it) = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap();
    it.duration = rate.snap_nearest(media);
    let get = |s: &Session| s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert!(get(&s).source_out() > media, "fixture: the clip ends past its media");
    let before = get(&s);
    let r = s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "mode": "regular", "delta": -1_234_567_891})).unwrap();
    let after = get(&s);
    assert_eq!(after.source_out(), media, "the trim pulls the edge back to the media end");
    assert_eq!(Tick(r["delta"].as_i64().unwrap()), after.end() - before.end(), "the reply is the move made");
}

/// A subclip's source In is in its media's time, so the media left after the In is counted to the media's end: a
/// sound subclip that runs to the end of the score (not a whole number of frames) also keeps its end when placed.
#[test]
fn placed_sound_subclip_keeps_its_end() {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let media = s.project.item(music).unwrap().duration();
    let start = Tick(filmcraft_time::TICKS_PER_SECOND);
    let r = s.execute("clip.makeSubclip", json!({"item": music.0, "start": start.0, "end": media.0})).unwrap();
    let sub = ItemId(r["item"].as_u64().unwrap());
    let placed = s.execute("timeline.place", json!({"item": sub.0, "track": "A1", "time": 0})).unwrap();
    let clip = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_eq!(it.source_in, start, "the clip starts at the subclip's In");
    assert_holds_its_media_to_the_end(&it, media, rate);
}

/// Places the score (a sound alone, not a whole number of frames long) at 0 in a 23.976 sequence
/// with V1 and A1 targeted, with `extra` added to the call, and checks its one clip holds the media to
/// its end: a video track targeted or named places no picture for a sound.
fn assert_placed_sound_keeps_its_end(extra: serde_json::Value) {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let media = s.project.item(music).unwrap().duration();
    assert_ne!(rate.snap(media), media, "fixture: the score is not a whole number of frames long");
    let mut p = json!({"item": music.0, "time": 0});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let placed = s.execute("timeline.place", p).unwrap();
    let clips = placed["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 1, "only the sound is placed");
    let clip = filmcraft_project::ClipId(clips[0].as_u64().unwrap());
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_holds_its_media_to_the_end(&it, media, rate);
}

/// With the default targeting (V1 and A1) and no track named, a sound alone keeps its end.
#[test]
fn placed_sound_with_default_targeting_keeps_its_end() {
    assert_placed_sound_keeps_its_end(json!({}));
}

/// With `track` V1 and `audioTrack` A1 (what a Project-panel drag sends), a sound alone keeps
/// its end.
#[test]
fn placed_sound_on_v1_and_a1_keeps_its_end() {
    assert_placed_sound_keeps_its_end(json!({"track": "V1", "audioTrack": "A1"}));
}

/// A nested subclip's parent is itself a subclip, whose duration is its own length, not where its
/// media ends: the room is counted to the root media's end, so a sound subclip of a subclip that
/// runs to the end of the score also keeps its end when placed.
#[test]
fn placed_sound_nested_subclip_keeps_its_end() {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let media = s.project.item(music).unwrap().duration();
    let second = filmcraft_time::TICKS_PER_SECOND;
    let r = s.execute("clip.makeSubclip", json!({"item": music.0, "start": 20 * second, "end": media.0})).unwrap();
    let parent = ItemId(r["item"].as_u64().unwrap());
    let it = s.project.item(parent).unwrap();
    let (label, filmcraft_project::ItemKind::Subclip { restrict_trims, .. }) = (it.label, it.kind.clone()) else { panic!("Make Subclip makes a subclip") };
    // a child In whose remaining length is nearer to the frame before the media's end
    let start = (0..100)
        .map(|n| Tick(25 * second + n * second / 100))
        .find(|&t| rate.snap_nearest(media - t) < media - t)
        .expect("fixture: some child In leaves a length that rounds down inside the media");
    let range = TimeRange::from_bounds(start, media);
    let kind = filmcraft_project::ItemKind::Subclip { parent, range, restrict_trims };
    let nested = std::sync::Arc::make_mut(&mut s.project).add_item("Nested", label, kind, None);
    let placed = s.execute("timeline.place", json!({"item": nested.0, "track": "A1", "time": 0})).unwrap();
    let clip = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    assert_eq!(it.source_in, start, "the clip starts at the nested subclip's In");
    assert_holds_its_media_to_the_end(&it, media, rate);
}

/// A session at 25 fps with two sounds alone, each 30.4 frames long: rounded to the nearest frame, both lose their end.
fn two_sounds_between_frames() -> (Session, Vec<ItemId>, Tick) {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Sounds", "fps": 25, "video": 1, "audio": 2})).unwrap();
    let mut items = Vec::new();
    for name in ["One", "Two"] {
        let made = s.execute("file.newOfflineFile", json!({"name": name, "video": false, "audio": true, "fps": 1000, "seconds": 1.216})).unwrap();
        items.push(ItemId(made["item"].as_u64().unwrap()));
    }
    let media = s.project.item(items[0]).unwrap().duration();
    let rate = s.sequence_rate();
    assert!(rate.snap_nearest(media) < media, "fixture: the length rounds down to a frame, {media:?}");
    (s, items, media)
}

fn sounds(s: &Session, track: usize) -> Vec<filmcraft_project::TrackItem> {
    s.active_sequence().unwrap().audio_tracks[track].items.clone()
}

/// Sounds placed together follow one another with their ends whole: none starts inside the one before.
#[test]
fn sounds_placed_back_to_back_keep_their_ends() {
    let (mut s, items, media) = two_sounds_between_frames();
    let rate = s.sequence_rate();
    s.execute("timeline.place", json!({"items": items.iter().map(|i| i.0).collect::<Vec<_>>(), "track": "A1", "time": 0})).unwrap();
    let placed = sounds(&s, 0);
    assert_eq!(placed.len(), 2);
    placed.iter().for_each(|it| assert_holds_its_media_to_the_end(it, media, rate));
    assert_eq!(placed[1].start, placed[0].end(), "back to back");
}

/// An Out mark inside the media is not rounded up: what follows it was not asked for by a whole frame more.
#[test]
fn a_marked_sound_still_goes_to_the_nearest_frame() {
    let (mut s, items, _) = two_sounds_between_frames();
    let rate = s.sequence_rate();
    let asked = rate.tick_of(10) + Tick(rate.frame_duration().0 / 3);
    s.execute("timeline.place", json!({"item": items[0].0, "track": "A1", "time": 0, "sourceIn": 0, "duration": asked.0})).unwrap();
    assert_eq!(sounds(&s, 0)[0].duration, rate.tick_of(10));
}

/// Links the sound of [`two_sounds_between_frames`] on A1, which ends past its media, with `other`, a sound on A2 that
/// ends on the same frame and has media left.
fn link_to_a_placed_sound() -> (Session, filmcraft_project::ClipId, filmcraft_project::ClipId) {
    let (mut s, items, _) = two_sounds_between_frames();
    let placed = s.execute("timeline.place", json!({"item": items[0].0, "track": "A1", "time": 0})).unwrap();
    let sound = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    let made = s.execute("file.newOfflineFile", json!({"name": "Long", "video": false, "audio": true, "fps": 1000, "seconds": 2})).unwrap();
    let end = s.active_sequence().unwrap().find_item(sound).unwrap().1.duration;
    let placed = s.execute("timeline.place", json!({"item": made["item"], "track": "A2", "time": 0, "sourceIn": 0, "duration": end.0})).unwrap();
    let other = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    s.execute("clip.link", json!({"clips": [sound.0, other.0]})).unwrap();
    (s, sound, other)
}

fn end_of(s: &Session, clip: filmcraft_project::ClipId) -> Tick {
    s.active_sequence().unwrap().find_item(clip).unwrap().1.end()
}

/// An Out trim that pulls a sound back to its media's end, further than asked, takes its linked sounds with it: they
/// still end together, and `trim_delta` (the engine's answer to what a trim would do) and the reply name that move,
/// whichever of them is trimmed.
#[test]
fn linked_sounds_are_pulled_back_to_the_media_end_together() {
    for (mode, trim_mode) in [("regular", filmcraft_edit::TrimMode::Regular), ("ripple", filmcraft_edit::TrimMode::Ripple)] {
        for (trim_the_placed, tenths) in [(true, 1), (false, 1), (true, -1), (false, -1)] {
            let (mut s, sound, other) = link_to_a_placed_sound();
            let clip = if trim_the_placed { sound } else { other };
            let before = end_of(&s, clip);
            let delta = Tick(s.sequence_rate().frame_duration().0 / 10 * tenths);
            let answered = crate::commands::trim_delta(&s, clip, filmcraft_edit::Edge::Out, trim_mode, delta).unwrap();
            let r = s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "mode": mode, "delta": delta.0})).unwrap();
            let made = end_of(&s, clip) - before;
            assert!(made < Tick::ZERO, "fixture: the edge is pulled back");
            assert_eq!(end_of(&s, sound), end_of(&s, other), "{mode}, {trim_the_placed}, {tenths}: linked sounds end together");
            assert_eq!(Tick(r["delta"].as_i64().unwrap()), made, "{mode}: the reply is the move made");
            assert_eq!(answered, made, "{mode}: `trim_delta` answers the move made");
        }
    }
}
