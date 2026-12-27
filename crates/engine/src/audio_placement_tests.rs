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

/// A session with the score alone on A1 of a new sequence, whole, and its clip.
fn placed_score() -> (Session, filmcraft_project::ClipId, ItemId) {
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Score", "fps": 23.976, "video": 1, "audio": 1})).unwrap();
    let music = s.project.items.values().find(|i| i.name == "Ambient_Score.wav").map(|i| i.id).unwrap();
    let placed = s.execute("timeline.place", json!({"item": music.0, "track": "A1", "time": 0})).unwrap();
    let clip = filmcraft_project::ClipId(placed["clips"][0].as_u64().unwrap());
    (s, clip, music)
}

fn duration_of(s: &Session, clip: filmcraft_project::ClipId) -> Tick {
    s.active_sequence().unwrap().find_item(clip).unwrap().1.duration
}

/// The loudest sample of the active sequence's mix from `from` seconds for `secs`.
fn loudest(s: &Session, from: f64, secs: f64) -> f32 {
    let sources = s.media.provider(s.project.clone(), s.services.clone());
    let seq = s.active_sequence().unwrap();
    let rate = f64::from(seq.settings.sample_rate);
    let mix = filmcraft_render::audio::mix_sequence(&s.project, seq, (from * rate) as i64, (secs * rate) as usize, &sources);
    mix.channels.iter().flatten().fold(0.0, |peak, v| peak.max(v.abs()))
}

/// With Extend Audio With Silence the end of a sound goes past the end of its file in every way an edge is dragged, as
/// far as asked, the preview says the same, one undo takes it back, and without it the file's end is the limit.
#[test]
fn a_sound_is_made_longer_than_its_file_with_silence() {
    let second = Tick(filmcraft_time::TICKS_PER_SECOND);
    let (mut s, clip, _) = placed_score();
    let whole = duration_of(&s, clip);
    let more = Tick(5 * second.0);
    for params in [json!({"mode": "regular"}), json!({"mode": "ripple"})] {
        let mut p = json!({"clip": clip.0, "edge": "out", "delta": more.0});
        p.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
        s.extend_audio = false;
        s.execute("timeline.trim", p.clone()).unwrap();
        assert!(duration_of(&s, clip) <= whole, "{params}: off, the file's end is the limit");
        for by_switch in [true, false] {
            s.extend_audio = by_switch;
            let before = duration_of(&s, clip);
            if !by_switch {
                p["silence"] = json!(true);
            }
            let r = s.execute("timeline.trim", p.clone()).unwrap();
            assert_eq!(r["delta"], json!(more.0), "{params}, switch {by_switch}");
            assert_eq!(duration_of(&s, clip), before + more);
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(duration_of(&s, clip), before, "one undo takes it back");
        }
    }
    s.extend_audio = true;
    use filmcraft_edit::{Edge, TrimMode};
    assert_eq!(crate::commands::trim_delta(&s, clip, Edge::Out, TrimMode::Regular, more).unwrap(), more, "the drag shows it");
    let refused = s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "delta": more.0, "silence": false})).unwrap();
    assert!(refused["delta"].as_i64().unwrap() <= 0, "`silence` false wins over the switch");
}

/// Only sound alone goes on in silence: a picture stops its linked sound at the file's end, the sound without its
/// picture goes on, and a reversed sound stops where its media starts.
#[test]
fn only_the_end_of_sound_alone_goes_on_in_silence() {
    let more = Tick(30 * filmcraft_time::TICKS_PER_SECOND);
    let mut s = demo();
    s.execute("file.newSequence", json!({"name": "Linked", "video": 1, "audio": 1})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    s.execute("timeline.place", json!({"item": item.0, "frame": 0})).unwrap();
    s.extend_audio = true;
    let q = s.active_sequence().unwrap();
    let (video, audio) = (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id);
    let (picture, sound) = (duration_of(&s, video), duration_of(&s, audio));
    s.execute("timeline.trim", json!({"clip": audio.0, "edge": "out", "delta": more.0})).unwrap();
    assert!(duration_of(&s, video) <= picture && duration_of(&s, audio) <= sound, "together they stop at the file's end");
    let before = duration_of(&s, audio);
    s.execute("timeline.trim", json!({"clip": audio.0, "edge": "out", "delta": more.0, "linked": false})).unwrap();
    assert_eq!(duration_of(&s, audio), before + more, "the sound alone goes on");
    assert!(duration_of(&s, video) <= picture);

    let (mut s, clip, _) = placed_score();
    let seq = active(&s);
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1.reverse = true;
    s.extend_audio = true;
    let before = duration_of(&s, clip);
    s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "delta": more.0})).unwrap();
    assert!(duration_of(&s, clip) <= before, "a reversed sound ends at its media's start");
}

/// The part past the file's end is silent, at any speed, and a reverb rings out in it.
#[test]
fn the_longer_part_is_silent_and_a_reverb_rings_out_in_it() {
    for (speed, keep_pitch) in [(1.0, false), (2.0, false), (2.0, true)] {
        let (mut s, clip, music) = placed_score();
        let seq = active(&s);
        let media = s.project.item(music).unwrap().duration();
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        // the whole score at this speed, then five seconds after it
        (it.speed, it.maintain_pitch) = (speed, keep_pitch);
        it.duration = Tick((media.0 as f64 / speed) as i64);
        s.extend_audio = true;
        s.execute("timeline.trim", json!({"clip": clip.0, "edge": "out", "delta": 5 * filmcraft_time::TICKS_PER_SECOND})).unwrap();
        let end = media.seconds() / speed;
        assert!(loudest(&s, end / 2.0, 1.0) > 0.001, "speed {speed}: the score sounds");
        assert_eq!(loudest(&s, end + 0.1, 4.5), 0.0, "speed {speed}, pitch {keep_pitch}: silence after the file");
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": "studio_reverb"})).unwrap();
        assert!(loudest(&s, end + 0.1, 0.5) > 0.0, "speed {speed}, pitch {keep_pitch}: the reverb rings out");
    }
}
