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

/// A movie with a mono PCM track, 0.1 s long and of one level, for each `(sample rate, level)`.
fn pcm_movie(tracks: &[(u32, i16)]) -> Vec<u8> {
    use filmcraft_isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    for &(rate, value) in tracks {
        let entry = SampleEntry::pcm(PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: rate as f64 });
        let track = mux.add_track(TrackConfig::new(entry, rate)).unwrap();
        let data: Vec<u8> = (0..rate / 10).flat_map(|_| value.to_le_bytes()).collect();
        mux.write_sample(track, WriteSample { data: &data, duration: rate / 10, composition_offset: 0, is_sync: true }).unwrap();
    }
    mux.finish().unwrap().into_inner()
}

/// #823: a container with two PCM tracks imports both streams, and overwrite places linked clips.
#[test]
fn import_keeps_every_audio_stream_and_places_linked_clips() {
    let bytes = pcm_movie(&[(48_000, 8192), (24_000, -16384)]);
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

/// A clip of the second audio stream of its file, replaced by a file with one, plays that one; replaced together with the
/// linked clip of the first stream, the two don't play it twice.
#[test]
fn a_replaced_clip_plays_an_audio_stream_that_the_new_file_has() {
    let mut s = Session::default();
    let mut import = |name: &str, tracks: &[(u32, i16)]| crate::commands::import_bytes(&mut s, name, pcm_movie(tracks).into(), None).unwrap().0;
    let two = import("/two-audio.mov", &[(48_000, 0), (24_000, -16384)]);
    let one = import("/one-audio.mov", &[(48_000, 4096)]);
    let level = |s: &Session| {
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        let mix = filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, 4_800, &provider);
        mix.channels[0].iter().fold(0f32, |loudest, x| loudest.max(x.abs()))
    };
    s.execute("file.newSequence", json!({"name": "New file", "fromItem": one})).unwrap();
    let new_file = level(&s);
    assert!(new_file > 0.0);
    s.execute("file.newSequence", json!({"name": "Old file", "fromItem": two})).unwrap();
    let clips = |s: &Session| s.active_sequence().unwrap().audio_tracks.iter().flat_map(|t| t.items.clone()).collect::<Vec<_>>();
    let [first, second] = [0, 1].map(|n| clips(&s)[n].id);
    // the clip of the first stream stays, is replaced too, and is replaced while it is not heard
    for (linked, off, on_track) in [(false, false, false), (true, false, false), (true, true, false), (true, false, true)] {
        s.state.linked_selection = linked;
        s.edit_sequence("Off", |q, _, _| {
            q.find_item_mut(first).unwrap().1.enabled = !off;
            q.audio_tracks[0].muted = on_track;
            Ok(())
        })
        .unwrap();
        s.execute("clip.replaceFromBin", json!({"clips": [second.0], "item": one})).unwrap();
        let case = format!("linked selection {linked}, the first clip off: {off}, its track muted: {on_track}");
        assert_eq!(clips(&s).iter().map(|c| c.item.0 == one).collect::<Vec<_>>(), [linked, true], "{case}");
        assert!((level(&s) - new_file).abs() < 1e-4, "{case}: {} instead of {new_file}", level(&s));
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
    }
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

#[test]
fn consecutive_linked_clips_both_play_the_replacement() {
    let mut s = Session::default();
    let mut import = |name: &str, tracks: &[(u32, i16)]| crate::commands::import_bytes(&mut s, name, pcm_movie(tracks).into(), None).unwrap().0;
    let two = import("/two.mov", &[(48_000, 0), (48_000, -8192)]);
    let one = import("/one.mov", &[(48_000, 4096)]);
    s.execute("file.newSequence", json!({"name": "Cut", "fromItem": two})).unwrap();
    s.state.linked_selection = true;
    // Start with either a valid stream or two clips that both need the fallback.
    for first_stream in [0, 1] {
        let second = s
            .edit_sequence("Stagger the linked clips", |q, _, _| {
                let first = &mut q.audio_tracks[0].items[0];
                first.audio_stream = first_stream;
                let cut = first.end();
                let second = &mut q.audio_tracks[1].items[0];
                second.start = cut;
                Ok(second.id)
            })
            .unwrap();
        s.execute("clip.replaceFromBin", json!({"clips": [second.0], "item": one})).unwrap();
        let q = s.active_sequence().unwrap();
        for track in &q.audio_tracks[..2] {
            let clip = &track.items[0];
            assert_eq!((clip.item.0, clip.audio_stream), (one, 0));
        }
        s.execute("edit.undo", json!({})).unwrap();
        let original = s.active_sequence().unwrap().find_item(second).unwrap().1;
        assert_eq!((original.item.0, original.audio_stream), (two, 1));
    }
}
