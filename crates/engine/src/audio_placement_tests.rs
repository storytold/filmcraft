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

/// Generated OP1a with a different constant on each sound track. The deliberately
/// undecodable picture also exercises transcription's audio-only reopen.
pub(crate) fn mxf_pcm(path: &std::path::Path, layout: &[u32], bits: u32) {
    use craft_media::mxf::{FrameInfo, MxfWriter, PackageIds, Pattern, PictureCoding, PictureDesc, Rational, SoundDesc, WriterConfig, encode_pcm};
    let mut cfg = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("audio", "audio"));
    cfg.picture = Some(PictureDesc::new(PictureCoding::CinemaDng { linear_raw: true }, 64, 32));
    cfg.sound = layout.iter().map(|&channels| SoundDesc { sample_rate: 48_000, channels, bits }).collect();
    let mut w = MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).unwrap();
    w.push_picture(&[0; 64], FrameInfo::intra()).unwrap();
    for (i, &channels) in layout.iter().enumerate() {
        let planes = vec![vec![if i == 0 { 0.25 } else { -0.5 }; 1920]; channels as usize];
        w.push_sound(i, &encode_pcm(&planes, bits)).unwrap();
    }
    std::fs::write(path, w.finish().unwrap().into_inner()).unwrap();
}

#[test]
fn mxf_places_and_reopens_independent_linked_pcm_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.mxf");
    mxf_pcm(&file, &[1, 1], 16);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    let item = r["items"][0].as_u64().unwrap();
    s.execute("file.newSequence", json!({"name":"Mix", "fromItem":item, "video":1, "audio":1})).unwrap();
    let path = dir.path().join("mix.fcproj");
    s.execute("file.save", json!({"path":path})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    for s in [&s, &reopened] {
        let mut q = s.active_sequence().unwrap().clone();
        assert_eq!(q.audio_tracks.len(), 2);
        let link = q.video_tracks[0].items[0].link.unwrap();
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        for i in 0..2 {
            let a = &q.audio_tracks[i].items[0];
            assert_eq!(a.audio_stream, i);
            assert_eq!(a.link, Some(link));
            q.audio_tracks[0].muted = i != 0;
            q.audio_tracks[1].muted = i != 1;
            let mix = filmcraft_render::audio::mix_sequence(&s.project, &q, 0, 960, &provider);
            assert!(if i == 0 { mix.channels[0][480] > 0.1 } else { mix.channels[0][480] < -0.2 });
        }
    }
}

#[test]
fn mxf_clips_keep_their_own_track_through_interchange_documents() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.mxf");
    mxf_pcm(&file, &[1, 1], 16);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    s.execute("file.newSequence", json!({"name":"Mix", "fromItem":r["items"][0], "video":1, "audio":1})).unwrap();
    // which microphones are heard on each audio track on its own: 1, 2, both or neither
    let heard = |s: &Session| {
        let mut q = s.active_sequence().unwrap().clone();
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        (0..q.audio_tracks.len())
            .map(|i| {
                for (k, t) in q.audio_tracks.iter_mut().enumerate() {
                    t.muted = k != i;
                }
                let mix = filmcraft_render::audio::mix_sequence(&s.project, &q, 0, 960, &provider);
                // microphone 1 is positive and microphone 2 negative, at whatever level the track pans them
                let out = [mix.channels[0][480], mix.channels[1][480]];
                [out.iter().any(|&x| x > 0.1), out.iter().any(|&x| x < -0.2)]
            })
            .collect::<Vec<_>>()
    };
    let (first, second) = ([true, false], [false, true]);
    assert_eq!(heard(&s), [first, second]);
    let read_back = |s: &mut Session, extension: &str| {
        let path = dir.path().join(format!("mix.{extension}"));
        if extension == "aaf" {
            s.execute("file.exportAaf", json!({"path": path, "audio": "linked"})).unwrap();
        } else {
            s.execute("file.exportInterchange", json!({"path": path, "format": extension})).unwrap();
        }
        let mut back = Session::default();
        back.execute("file.import", json!({"paths": [path]})).unwrap();
        heard(&back)
    };
    for extension in ["xml", "fcpxml", "otio", "aaf"] {
        assert_eq!(read_back(&mut s, extension), [first, second], "{extension}");
    }
    // One microphone alone: no other clip of the file tells a reader that it is one channel of two.
    for (kept, mic) in [(0, first), (1, second)] {
        let mut project = (*s.project).clone();
        let sequence = project.sequence_mut(s.state.active_sequence.unwrap()).unwrap();
        sequence.audio_tracks[1 - kept].items.clear();
        let all = std::mem::replace(&mut s.project, std::sync::Arc::new(project));
        for extension in ["xml", "fcpxml", "otio", "aaf"] {
            let got = read_back(&mut s, extension);
            assert!(got.contains(&mic) && got.iter().all(|h| *h == mic || *h == [false, false]), "{extension} mic {kept}: {got:?}");
        }
        s.project = all;
    }
}

/// An audio-only MXF of two mono microphones, the first positive and the second negative. The
/// second stops after one 25 fps frame, the first runs for two.
fn mxf_uneven_pair(path: &std::path::Path) {
    use craft_media::mxf::{MxfWriter, PackageIds, Pattern, Rational, SoundDesc, WriterConfig, encode_pcm};
    let mut cfg = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("uneven", "uneven"));
    cfg.sound = (0..2).map(|_| SoundDesc { sample_rate: 48_000, channels: 1, bits: 16 }).collect();
    let mut w = MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).unwrap();
    for (i, level) in [0.25, -0.5].into_iter().enumerate() {
        w.push_sound(i, &encode_pcm(&[vec![level; 3840]], 16)).unwrap();
    }
    let mut bytes = w.finish().unwrap().into_inner();
    // the second track's last element gets a key that is no essence
    let key = bytes.windows(16).rposition(|w| w.starts_with(&[6, 14, 43, 52]) && w.ends_with(&[0x16, 2, 1, 2])).unwrap();
    bytes[key + 12] = 0x7f;
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn mxf_longer_track_is_heard_to_its_end_after_a_document_is_read_back_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.mxf");
    let aside = dir.path().join("aside.bin");
    mxf_uneven_pair(&file);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    s.execute("file.newSequence", json!({"name":"Mix", "fromItem":r["items"][0], "video":1, "audio":1})).unwrap();
    // The second microphone is the louder one: the mix of both is negative, and positive past its
    // end, where the first plays alone.
    let heard = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        [960, 2880].map(|at| {
            let level = filmcraft_render::audio::mix_sequence(&s.project, q, at, 16, &provider).channels[0][8];
            (level < -0.05, level > 0.05)
        })
    };
    let expected = [(true, false), (false, true)];
    assert_eq!(heard(&s), expected);
    let media = |s: &Session| s.project.items.values().find_map(|i| i.as_media().map(|m| m.info.duration)).unwrap();
    let length = media(&s);
    for format in ["xml", "fcpxml", "otio"] {
        let document = dir.path().join(format!("mix.{format}"));
        s.execute("file.exportInterchange", json!({"path": document, "format": format})).unwrap();
        // The media is there when the document is read, or turns up only afterwards.
        for offline in [false, true] {
            if offline {
                std::fs::rename(&file, &aside).unwrap();
            }
            let mut back = Session::default();
            back.execute("file.import", json!({"paths": [document]})).unwrap();
            if offline {
                std::fs::rename(&aside, &file).unwrap();
            }
            let project = dir.path().join(format!("{format}-{offline}.fcproj"));
            back.execute("file.save", json!({"path": project})).unwrap();
            let mut reopened = Session::default();
            reopened.execute("file.open", json!({"path": project})).unwrap();
            assert_eq!(heard(&reopened), expected, "{format}, offline {offline}");
            if !offline {
                assert_eq!(heard(&back), expected, "{format}");
                // (a file that was missing keeps the length the document gave)
                assert_eq!(media(&reopened), length, "{format}");
            }
        }
    }
    // The items Breakout to Mono makes read the tracks as one stream too.
    s.execute("clip.breakoutToMono", json!({"items": [r["items"][0]]})).unwrap();
    let first = s.state.project_selection[0];
    let project = dir.path().join("breakout.fcproj");
    s.execute("file.save", json!({"path": project})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project})).unwrap();
    for s in [&s, &reopened] {
        assert!(s.source(first).unwrap().audio(2880, 8, 48_000).unwrap().channels[0][4] > 0.2);
    }
}

/// A saved project from before the sound tracks were separate. Channel 2 of stream
/// zero used to mean the second mono track.
pub(crate) fn legacy_mxf(dir: &std::path::Path) -> (Session, ItemId) {
    let file = dir.join("legacy.mxf");
    mxf_pcm(&file, &[1, 1], 16);
    let (mut s, items, seq) = crate::media_test_util::session_with(&[&file]);
    let project = std::sync::Arc::make_mut(&mut s.project);
    let info = &mut project.item_mut(items[0]).unwrap().as_media_mut().unwrap().info;
    info.audio_streams.truncate(1);
    info.audio_streams[0].channels = 2;
    project.sequence_mut(seq).unwrap().audio_tracks[0].items[0].source_channels = vec![1];
    let path = dir.join("legacy.fcproj");
    s.execute("file.save", json!({"path":path})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    (reopened, items[0])
}

#[test]
fn mxf_preserves_old_channel_maps_with_and_without_proxies() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = legacy_mxf(dir.path());
    let second_channel = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        let mix = filmcraft_render::audio::mix_sequence(&s.project, q, 0, 960, &provider);
        assert!(mix.channels[0][480] < -0.2, "the second channel must come from the second sound track");
    };
    second_channel(&s);
    s.media.set_use_proxies(true);
    for (name, layout) in [("silent", &[][..]), ("split", &[1, 1][..]), ("wrong", &[1, 2][..])] {
        let proxy = dir.path().join(format!("{name}.mxf"));
        mxf_pcm(&proxy, layout, 24);
        let media = std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
        media.proxy = Some(filmcraft_project::MediaRef::File { path: proxy.to_string_lossy().into_owned() });
        let (src, path) = s.source_and_audio_path(item).unwrap();
        assert_eq!(path.ends_with(&format!("{name}.mxf")), name == "split", "{path}");
        assert_eq!(src.audio(0, 8, 48_000).unwrap().channels.len(), 2);
        second_channel(&s);
    }
}

#[test]
fn mxf_relink_checks_every_stream_when_metadata_must_match() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.mxf");
    let replacement = dir.path().join("replacement.mxf");
    for (layout, other) in [([1, 1], &[1][..]), ([1, 2], &[1, 1][..])] {
        mxf_pcm(&file, &layout, 16);
        mxf_pcm(&replacement, other, 16);
        let (mut s, items, _) = crate::media_test_util::session_with(&[&file]);
        let mut params = json!({"item": items[0].0, "path": replacement, "match":{"fileName":false, "clipId":false}});
        let err = s.execute("media.relink", params.clone()).unwrap_err();
        assert!(err.to_string().contains("audio channels differ"), "{err}");
        params["force"] = json!(true);
        s.execute("media.relink", params).unwrap();
    }
}

#[test]
fn mxf_proxy_must_supply_every_channel_of_the_second_stream() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("take.mxf");
    let proxy = dir.path().join("proxy.mxf");
    mxf_pcm(&original, &[1, 2], 16);
    mxf_pcm(&proxy, &[1, 1], 16);
    let (mut s, items, _) = crate::media_test_util::session_with(&[&original]);
    let media = std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap();
    media.proxy = Some(filmcraft_project::MediaRef::File { path: proxy.to_string_lossy().into_owned() });
    s.media.set_use_proxies(true);
    let (src, path) = s.source_and_audio_path(items[0]).unwrap();
    assert_eq!(std::path::Path::new(&path), original);
    assert_eq!(src.audio_stream(1, 0, 8, 48_000).unwrap().channels.len(), 2);
}

#[test]
fn mxf_proxy_keeps_stereo_for_a_missing_mov_original() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("take.mov");
    let proxy = dir.path().join("proxy.mxf");
    crate::media_test_util::make_movie_at(&original, filmcraft_media::DemoScene::Aurora, 64, 32, FrameRate::FPS_25, 1, 0);
    let (mut s, items, _) = crate::media_test_util::session_with(&[&original]);
    assert_eq!(s.source(items[0]).unwrap().info().audio().unwrap().channels, 2);
    mxf_pcm(&proxy, &[1, 1], 16);
    s.execute("media.attachProxies", json!({"item":items[0].0, "path":proxy})).unwrap();
    std::fs::remove_file(&original).unwrap();
    s.media.set_use_proxies(true);
    let (src, path) = s.source_and_audio_path(items[0]).unwrap();
    assert_eq!(std::path::Path::new(&path), proxy);
    let samples = src.audio(0, 8, 48_000).unwrap().channels;
    assert_eq!(samples.len(), 2);
    assert_eq!((samples[0][0], samples[1][0]), (0.25, -0.5));
}

#[test]
fn mxf_relink_from_mov_must_keep_the_third_stream() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("take.mov");
    let replacement = dir.path().join("take.mxf");
    crate::media_test_util::make_movie_at(&original, filmcraft_media::DemoScene::Aurora, 64, 32, FrameRate::FPS_25, 1, 0);
    let (mut s, items, _) = crate::media_test_util::session_with(&[&original]);
    // Model the stored metadata of a MOV with three mono sound tracks.
    let info = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).unwrap().as_media_mut().unwrap().info;
    info.audio_streams[0].channels = 1;
    info.audio_streams = vec![info.audio_streams[0].clone(); 3];
    mxf_pcm(&replacement, &[1, 1], 16);
    let mut params = json!({"item": items[0].0, "path": replacement, "match":{"extension":false, "clipId":false}});
    let err = s.execute("media.relink", params.clone()).unwrap_err();
    assert!(err.to_string().contains("audio channels differ"), "{err}");
    params["force"] = json!(true);
    s.execute("media.relink", params).unwrap();
}

/// The levels (loudest of both sides, signed) the active sequence plays with only audio track `track` unmuted.
fn track_level(s: &Session, track: usize) -> f32 {
    let mut q = s.active_sequence().unwrap().clone();
    for (i, t) in q.audio_tracks.iter_mut().enumerate() {
        t.muted = i != track;
    }
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let mix = filmcraft_render::audio::mix_sequence(&s.project, &q, 0, 960, &provider);
    mix.channels.iter().map(|c| c[480]).fold(0.0, |a: f32, b| if b.abs() > a.abs() { b } else { a })
}

/// A session with a generated two-mono-track MXF on the timeline: one clip per track.
fn split_mxf(dir: &std::path::Path) -> (Session, ItemId) {
    let file = dir.join("take.mxf");
    mxf_pcm(&file, &[1, 1], 16);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    s.execute("file.newSequence", json!({"name":"Mix", "fromItem":item.0, "video":1, "audio":1})).unwrap();
    (s, item)
}

#[test]
fn a_timeline_document_numbers_mxf_channels_across_the_tracks() {
    let dir = tempfile::tempdir().unwrap();
    mxf_pcm(&dir.path().join("take.mxf"), &[1, 1], 16);
    let xml = dir.path().join("cut.xml");
    std::fs::write(
        &xml,
        r#"<?xml version="1.0" encoding="UTF-8"?><xmeml version="5"><sequence id="s"><name>cut</name><duration>1</duration>
<rate><timebase>25</timebase></rate><media><audio><track><clipitem id="c"><name>take</name><duration>1</duration>
<rate><timebase>25</timebase></rate><start>0</start><end>1</end><in>0</in><out>1</out>
<file id="f"><name>take.mxf</name><pathurl>take.mxf</pathurl><media><audio><channelcount>2</channelcount></audio></media></file>
<sourcetrack><mediatype>audio</mediatype><trackindex>2</trackindex></sourcetrack></clipitem></track></audio></media></sequence></xmeml>"#,
    )
    .unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [xml]})).unwrap();
    assert!(s.active_sequence().is_some(), "{r}");
    assert!(track_level(&s, 0) < -0.2, "the clip asks for the second sound track");
    let path = dir.path().join("cut.fcproj");
    s.execute("file.save", json!({"path":path})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    assert!(track_level(&reopened, 0) < -0.2);
}

#[test]
fn one_stream_items_relink_to_a_multi_track_mxf_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.mxf");
    mxf_pcm(&file, &[1, 1], 16);
    // a placeholder (no container) and an item made from a stereo WAV, and a placeholder with no sound
    for (container, audio) in [("", true), ("WAV", true), ("", false)] {
        let mut s = Session::default();
        let offline = json!({"name":"take", "fileName":"take.mxf", "channels":2, "audio":audio, "fps":25, "width":64, "height":32, "seconds":0.04});
        let item = ItemId(s.execute("file.newOfflineFile", offline).unwrap()["item"].as_u64().unwrap());
        std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().info.container = container.into();
        s.execute("media.relink", json!({"item": item.0, "path": file})).unwrap();
        let info = &s.project.item(item).unwrap().as_media().unwrap().info;
        let channels: Vec<u32> = info.audio_streams.iter().map(|a| a.channels).collect();
        assert_eq!(channels, if audio { vec![2] } else { vec![1, 1] }, "{container:?}");
    }
}

#[test]
fn consolidating_and_ingest_transcoding_keep_every_audio_stream() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let dest = dir.path().join("Consolidated");
    let r = s.execute("file.projectManager", json!({"destination": dest, "mode": "consolidate", "wait": true})).unwrap();
    let mut copy = Session::default();
    copy.execute("file.open", json!({"path": r["project"]})).unwrap();
    assert!(track_level(&copy, 1) < -0.2, "the second microphone is in the copy");
    let ingest = &mut std::sync::Arc::make_mut(&mut s.project).settings.ingest;
    ingest.enabled = true;
    ingest.action = filmcraft_project::IngestAction::Transcode;
    let r = crate::proxies::ingest(&mut s, &[item]).unwrap();
    assert_eq!(r["job"], serde_json::Value::Null, "{r}");
    assert_eq!(r["notTranscoded"][0]["item"], json!(item.0), "{r}");
}

#[test]
fn extract_breakout_and_sync_use_every_mxf_track() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let clip = crate::sync::project_clip(&s.project, item).unwrap();
    let heard = crate::sync::clip_audio(&s, &clip).unwrap();
    assert!((heard[100] - (0.25 - 0.5) / 2.0).abs() < 0.01, "{}", heard[100]);

    let r = s.execute("clip.extractAudio", json!({"items":[item.0], "dir": dir.path()})).unwrap();
    let wav = ItemId(r["extracted"][0]["item"].as_u64().unwrap());
    let sound = s.source(wav).unwrap().audio(0, 8, 48_000).unwrap().channels;
    assert_eq!(sound.len(), 2);
    assert!(sound[0][4] > 0.2 && sound[1][4] < -0.4);

    let r = s.execute("clip.breakoutToMono", json!({"items":[item.0]})).unwrap();
    let mono: Vec<u64> = r["items"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    assert_eq!(mono.len(), 2, "{r}");
    s.execute("file.newSequence", json!({"name":"Second", "fromItem":mono[1], "video":1, "audio":1})).unwrap();
    assert_eq!(s.active_sequence().unwrap().audio_tracks.len(), 1);
    assert!(track_level(&s, 0) < -0.2);
}

#[test]
fn merged_and_multicam_sequences_carry_every_audio_stream() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let wav = dir.path().join("recorder.wav");
    crate::media_test_util::write_wav(&wav, 0.04);
    let r = s.execute("file.import", json!({"paths": [wav]})).unwrap();
    let items = json!([item.0, r["items"][0]]);
    for command in ["clip.mergeClips", "clip.createMulticam"] {
        s.execute(command, json!({"items": items, "method": "in"})).unwrap();
        let made = *s.state.project_selection.first().unwrap();
        let q = s.project.sequence(made).unwrap();
        let clips: Vec<(ItemId, usize)> = q.audio_tracks.iter().flat_map(|t| &t.items).map(|c| (c.item, c.audio_stream)).collect();
        assert_eq!(clips.len(), 3, "{command}");
        assert!(clips.contains(&(item, 0)) && clips.contains(&(item, 1)), "{command}: {clips:?}");
        if let Some(mc) = &q.multicam {
            assert_eq!(mc.cameras[0].audio_tracks.len(), 2);
        }
    }
}

#[test]
fn consolidate_duplicates_keeps_different_channel_layouts_apart() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _) = legacy_mxf(dir.path());
    s.execute("file.import", json!({"paths": [dir.path().join("legacy.mxf")]})).unwrap();
    let r = s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert_eq!(r["removed"], json!([]));
}

#[test]
fn flattening_a_multicam_clip_overwrites_no_other_sound() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let wav = dir.path().join("music.wav");
    crate::media_test_util::write_wav(&wav, 0.04);
    let music = ItemId(s.execute("file.import", json!({"paths": [wav]})).unwrap()["items"][0].as_u64().unwrap());
    s.execute("clip.createMulticam", json!({"items": [item.0], "method": "in"})).unwrap();
    let source = *s.state.project_selection.first().unwrap();

    // what A2 is like where the second microphone would go: (holds music, locked, muted)
    for (holds_music, locked, muted) in [(true, false, false), (false, false, false), (false, true, false), (false, false, true)] {
        let mut s = Session { project: s.project.clone(), ..Default::default() };
        let mut p = (*s.project).clone();
        let settings = p.sequence(source).unwrap().settings.clone();
        let rate = settings.frame_rate;
        let range = TimeRange::new(Tick::ZERO, rate.frame_duration());
        let cut = p.new_sequence("Cut", settings, 1, 2, None);
        let clip = p.make_track_item(source, TrackKind::Audio, Tick::ZERO, range, rate).unwrap();
        let other = p.make_track_item(music, TrackKind::Audio, Tick::ZERO, range, rate).unwrap();
        let (clip_id, other_id) = (clip.id, other.id);
        let q = p.sequence_mut(cut).unwrap();
        q.audio_tracks[0].items.push(clip);
        if holds_music {
            q.audio_tracks[1].items.push(other);
        }
        q.audio_tracks[1].locked = locked;
        q.audio_tracks[1].muted = muted;
        s.project = std::sync::Arc::new(p);
        s.state.active_sequence = Some(cut);

        s.execute("clip.multicamFlatten", json!({"clips": [clip_id.0]})).unwrap();

        let q = s.active_sequence().unwrap();
        let streams = |t: usize| q.audio_tracks[t].items.iter().filter(|c| c.item == item).map(|c| c.audio_stream).collect::<Vec<_>>();
        let second = if holds_music || locked || muted { 2 } else { 1 };
        assert_eq!(q.audio_tracks.len(), second + 1, "{holds_music} {locked} {muted}");
        assert_eq!(streams(0), vec![0]);
        assert_eq!(streams(second), vec![1]);
        assert!(!q.audio_tracks[second].muted);
        assert_eq!(q.audio_tracks[1].items.iter().any(|c| c.id == other_id), holds_music, "the music stays");
    }
}

#[test]
fn flattening_a_multicam_clip_keeps_each_track_soloed_like_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    s.execute("clip.createMulticam", json!({"items": [item.0], "method": "in"})).unwrap();
    let source = *s.state.project_selection.first().unwrap();

    // (A1 on Solo, A2 on Solo): A2 is empty where the second microphone would go
    for (own_solo, other_solo) in [(false, true), (true, false), (true, true), (false, false)] {
        let mut s = Session { project: s.project.clone(), ..Default::default() };
        let mut p = (*s.project).clone();
        let settings = p.sequence(source).unwrap().settings.clone();
        let rate = settings.frame_rate;
        let range = TimeRange::new(Tick::ZERO, rate.frame_duration());
        let cut = p.new_sequence("Cut", settings, 1, 2, None);
        let clip = p.make_track_item(source, TrackKind::Audio, Tick::ZERO, range, rate).unwrap();
        let clip_id = clip.id;
        let q = p.sequence_mut(cut).unwrap();
        q.audio_tracks[0].items.push(clip);
        q.audio_tracks[0].solo = own_solo;
        q.audio_tracks[1].solo = other_solo;
        s.project = std::sync::Arc::new(p);
        s.state.active_sequence = Some(cut);

        s.execute("clip.multicamFlatten", json!({"clips": [clip_id.0]})).unwrap();

        let q = s.active_sequence().unwrap();
        let second = if own_solo == other_solo { 1 } else { 2 };
        assert_eq!(q.audio_tracks.len(), second + 1, "{own_solo} {other_solo}");
        let streams = |t: usize| q.audio_tracks[t].items.iter().map(|c| c.audio_stream).collect::<Vec<_>>();
        assert_eq!(streams(0), vec![0]);
        assert_eq!(streams(second), vec![1]);
        assert_eq!(q.audio_tracks[second].solo, own_solo, "{own_solo} {other_solo}");
    }
}

#[test]
fn media_properties_list_every_mxf_track() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let items = s.execute("file.mediaProperties", json!({"items": [item.0]})).unwrap();
    let file = s.execute("file.mediaPropertiesFile", json!({"path": dir.path().join("take.mxf")})).unwrap();
    for v in [&items[0], &file] {
        let channels: Vec<u64> = v["audioStreams"].as_array().unwrap().iter().filter_map(|a| a["channels"].as_u64()).collect();
        assert_eq!(channels, [1, 1], "{v}");
    }
}

#[test]
fn modify_audio_channels_picks_any_mxf_track_and_placed_clips_keep_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let streams = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.audio_streams.len();
    let heard = |s: &Session| {
        assert!(track_level(s, 0) > 0.1, "the placed first microphone");
        assert!(track_level(s, 1) < -0.2, "the placed second microphone");
    };
    // one clip per track is what the item places anyway
    s.execute("clip.audioChannels", json!({"items": [item.0], "format": "mono"})).unwrap();
    assert_eq!(streams(&s), 2);
    assert!(s.execute("clip.audioChannels", json!({"items": [item.0], "clips": [[2]]})).is_err());
    // the clips already on the timeline still play stream 1 of the cached source
    heard(&s);

    s.execute("clip.audioChannels", json!({"items": [item.0], "clips": [[1]]})).unwrap();
    assert_eq!(streams(&s), 1);
    heard(&s);
    assert_eq!(s.undo().as_deref(), Some("Modify Audio Channels"));
    assert_eq!(streams(&s), 2);
    heard(&s);
    s.redo();
    heard(&s);

    let path = dir.path().join("mapped.fcproj");
    s.execute("file.save", json!({"path": path})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": path})).unwrap();
    heard(&reopened);
    reopened.execute("file.newSequence", json!({"name": "Second", "fromItem": item.0, "video": 1, "audio": 1})).unwrap();
    assert_eq!(reopened.active_sequence().unwrap().audio_tracks.len(), 1);
    assert!(track_level(&reopened, 0) < -0.2, "only the second microphone is placed");
}

#[test]
fn modify_audio_channels_on_a_timeline_clip_picks_any_mxf_track() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    let clip = |s: &Session, track: usize| s.active_sequence().unwrap().audio_tracks[track].items[0].clone();
    let first = clip(&s, 0).id;
    s.state.selection = vec![first];
    assert_eq!(crate::clip_ops::selected_clip_channels(&s), Some((2, vec![0])));

    // the other track's channel moves the clip there and leaves the item as it is
    s.execute("clip.audioChannels", json!({"clips": [first.0], "channels": [1]})).unwrap();
    assert_eq!((clip(&s, 0).audio_stream, clip(&s, 0).source_channels), (1, vec![0]));
    assert!(track_level(&s, 0) < -0.2);
    assert_eq!(crate::clip_ops::selected_clip_channels(&s), Some((2, vec![1])));

    // a pick across the tracks reads the item as one stream; the other clip keeps its microphone
    s.execute("clip.audioChannels", json!({"clips": [first.0], "channels": [0, 1]})).unwrap();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().info.audio_streams.len(), 1);
    assert_eq!((clip(&s, 0).audio_stream, clip(&s, 0).source_channels), (0, vec![0, 1]));
    assert_eq!((clip(&s, 1).audio_stream, clip(&s, 1).source_channels), (0, vec![1]));
    assert!(track_level(&s, 1) < -0.2);
}

#[test]
fn a_clip_copied_while_an_mxf_was_one_stream_pastes_on_its_track_after_undo() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, item) = split_mxf(dir.path());
    s.execute("clip.audioChannels", json!({"items": [item.0], "clips": [[1]]})).unwrap();
    let second = s.active_sequence().unwrap().audio_tracks[1].items[0].id;
    s.state.linked_selection = false;
    s.state.selection = vec![second];
    s.execute("edit.copy", json!({})).unwrap();
    s.undo();
    let mut clip = s.state.clipboard[0].2.clone();
    crate::clip_ops::fit_to_tracks(&s.project, &mut clip);
    assert_eq!((clip.audio_stream, clip.source_channels), (1, vec![0]));
}
