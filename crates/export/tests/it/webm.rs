use std::io::Cursor;
use std::sync::Arc;

use craft_audio::opus;
use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
use craft_video::vp9::{EncoderConfig, Vp9Encoder};
use filmcraft_export::{AudioSettings, ExportSettings, Format, Progress, export};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaSource};
use filmcraft_project::TrackKind as ProjectTrackKind;
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings};
use filmcraft_render::SourceMap;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

#[test]
fn shared_vp9_and_opus_packets_can_be_written_as_webm() {
    let (width, height) = (64, 48);
    let mut video = Vp9Encoder::new(EncoderConfig { width, height, ..EncoderConfig::default() });
    let mut audio = opus::Encoder::new(2, 96_000).unwrap();
    let mut video_track = TrackSpec::new(TrackKind::Video, "V_VP9");
    video_track.video_size = Some((width, height));
    let mut audio_track = TrackSpec::new(TrackKind::Audio, "A_OPUS");
    audio_track.audio = Some((48_000.0, 2, None));
    audio_track.codec_private = audio.opus_head();
    audio_track.codec_delay_ns = u64::from(audio.pre_skip()) * 1_000_000_000 / 48_000;
    audio_track.seek_pre_roll_ns = 80_000_000;
    let opts = MuxOptions { doc_type: "webm".into(), ..MuxOptions::default() };
    let mut mux = MkvWriter::new(Cursor::new(Vec::new()), vec![video_track, audio_track], opts).unwrap();

    let y = vec![80; (width * height) as usize];
    let chroma = vec![128; (width * height / 4) as usize];
    let frame = video.encode_frame(&y, &chroma, &chroma, true);
    assert!(!frame.is_empty());
    mux.write_frame(0, 0, frame.key, &frame.data, Some(33_333_333)).unwrap();
    let packet = audio.encode_float(&[0.0; 1920]).unwrap();
    assert!(!packet.is_empty());
    mux.write_frame(1, 0, true, &packet, Some(20_000_000)).unwrap();
    let webm = mux.finish().unwrap().into_inner();

    let parsed = craft_media::matroska::open(webm.as_slice()).unwrap();
    assert!(matches!(parsed.tracks[0].codec, craft_media::matroska::Codec::Vp9 { .. }));
    assert!(matches!(parsed.tracks[1].codec, craft_media::matroska::Codec::Opus { .. }));
    assert_eq!(parsed.read_sample(webm.as_slice(), 0, 0).unwrap(), frame.data);
    assert_eq!(parsed.read_sample(webm.as_slice(), 1, 0).unwrap(), packet);
}

/// A `w`×`h` 24 fps sequence with a colour matte and a 440 Hz tone, for one second.
fn matte_and_tone(w: u32, h: u32) -> (Arc<Project>, filmcraft_project::ItemId, SourceMap) {
    let mut p = Project::new("m");
    let r = FrameRate::FPS_24;
    let dur = Tick(2 * TICKS_PER_SECOND);
    let mut m = SourceMap::default();
    let mut add = |p: &mut Project, g: GeneratorSource| {
        let info = g.info().clone();
        let id = p.add_item(
            &info.name.clone(),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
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
        m.0.insert(id, Arc::new(g) as Arc<dyn MediaSource>);
        id
    };
    let v = add(&mut p, GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 1.0, 1.0] }, w, h, r, dur));
    let a = add(&mut p, GeneratorSource::new(Generator::Tone { hz: 440.0, db: -6.0 }, w, h, r, dur));
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: r, ..Default::default() }, 1, 1, None);
    let vi = p.make_track_item(v, ProjectTrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(vi);
    let ai = p.make_track_item(a, ProjectTrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(ai);
    (Arc::new(p), seq, m)
}

/// Export `range` of the matte-and-tone sequence as WebM and return the file bytes. `label`
/// keeps the scratch directory of parallel tests apart.
fn export_webm(p: &Arc<Project>, seq: filmcraft_project::ItemId, sources: &SourceMap, range: TimeRange, label: &str) -> (Vec<u8>, u64) {
    let dir = filmcraft_testkit::fixtures::workspace_root().join("target").join("export-tests").join(format!("webm-it-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.webm").to_string_lossy().to_string();
    let settings = ExportSettings { format: Format::Vp9, path: path.clone(), range: Some(range), ..Default::default() };
    let report = export(p, seq, &settings, sources, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (bytes, report.bytes)
}

/// Decode the Opus track of a WebM file to planar f32 at 48 kHz, the `OpusHead` pre-skip
/// trimmed, so sample `n` is source sample `n`.
fn decode_webm_audio(bytes: &[u8]) -> Vec<Vec<f32>> {
    let webm = craft_media::matroska::open(bytes).unwrap();
    let track = webm.tracks.iter().position(|t| t.kind == TrackKind::Audio).expect("an audio track");
    let mut dec = opus::Decoder::new(&webm.tracks[track].codec_private).unwrap();
    dec.set_trim_pre_skip(true);
    let mut out = vec![Vec::new(); dec.channels()];
    for i in 0..webm.tracks[track].samples.len() {
        let packet = webm.read_sample(bytes, track, i).unwrap();
        for (dst, src) in out.iter_mut().zip(dec.decode(Some(&packet)).unwrap()) {
            dst.extend(src);
        }
    }
    out
}

/// The `DiscardPadding` (ns) on the last audio packet of a WebM file.
fn last_audio_discard_ns(bytes: &[u8]) -> i64 {
    let webm = craft_media::matroska::open(bytes).unwrap();
    let track = webm.tracks.iter().position(|t| t.kind == TrackKind::Audio).expect("an audio track");
    let mut last = None;
    for packet in craft_media::matroska::Demuxer::from_slice(bytes).unwrap() {
        let packet = packet.unwrap();
        if packet.track == track {
            last = packet.discard_padding_ns;
        }
    }
    last.expect("the last audio packet carries DiscardPadding")
}

/// How many samples a `DiscardPadding` of `ns` nanoseconds trims at 48 kHz.
fn discard_samples(ns: i64) -> usize {
    assert!(ns >= 0, "the final packet's padding is positive, got {ns}");
    ((ns as u64 * 48_000 + 500_000_000) / 1_000_000_000) as usize
}

/// Assert `tail`, the last samples of a decoded export starting at source sample `first`, is
/// the 440 Hz tone the source plays there: not silence, and not an earlier part of the tone.
fn assert_source_tail(tail: &[f32], first: usize) {
    let rms = (tail.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / tail.len() as f64).sqrt();
    assert!(rms > 0.05, "the tail is silent (rms {rms})");
    let expected: Vec<f64> = (first..first + tail.len()).map(|n| ((440.0 * n as f64 / 48_000.0).fract() * std::f64::consts::TAU).sin()).collect();
    let mean_a = tail.iter().map(|&s| f64::from(s)).sum::<f64>() / tail.len() as f64;
    let mean_b = expected.iter().sum::<f64>() / expected.len() as f64;
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (&a, &b) in tail.iter().zip(&expected) {
        let (a, b) = (f64::from(a) - mean_a, b - mean_b);
        ab += a * b;
        aa += a * a;
        bb += b * b;
    }
    let corr = if aa == 0.0 || bb == 0.0 { 0.0 } else { ab / (aa * bb).sqrt() };
    assert!(corr > 0.9, "the tail is not the source tone at sample {first} (correlation {corr})");
}

/// The export path itself (not just the shared encoders) writes a WebM with a VP9 video track
/// and an Opus audio track, and the tail of the audio is a whole Opus frame whose block says how
/// much of it is real.
#[test]
fn a_webm_export_writes_vp9_video_and_opus_audio_tracks() {
    let (p, seq, sources) = matte_and_tone(64, 48);
    let range = TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(6));
    let (bytes, written) = export_webm(&p, seq, &sources, range, "tracks");
    assert_eq!(written, bytes.len() as u64);

    let webm = craft_media::matroska::open(bytes.as_slice()).unwrap();
    assert_eq!(webm.tracks.len(), 2, "video and audio");
    assert!(matches!(webm.tracks[0].codec, craft_media::matroska::Codec::Vp9 { .. }));
    assert!(matches!(webm.tracks[1].codec, craft_media::matroska::Codec::Opus { .. }));
    let audio = &webm.tracks[1];
    let info = audio.audio.as_ref().expect("the Opus track carries an Audio element");
    assert_eq!((info.sampling_frequency, info.channels), (48_000.0, 2));

    // Opus packets are 20 ms frames; the last one is padded, and its block duration says how
    // much of it is real audio (the range does not end on a frame boundary).
    let last = audio.samples.last().expect("the audio track has samples");
    let frame_ms = 20;
    assert!(last.duration < frame_ms, "a partial tail declares less than a whole Opus frame, got {} ms", last.duration);
    let total_samples = range.duration.to_units_floor(48_000).max(0) as usize;
    assert_ne!(total_samples % 960, 0, "the range ends inside an Opus frame");
    let audio_end_ms = last.pts + last.duration as i64;
    let range_ms = range.duration.to_units_floor(1000).max(0);
    assert!((audio_end_ms - range_ms).abs() <= frame_ms as i64, "the audio track ends {audio_end_ms} ms into a {range_ms} ms range");

    // A range that ends inside a frame still decodes to the last source samples, and the final
    // packet's DiscardPadding trims exactly the zero padding after them.
    let decoded = decode_webm_audio(&bytes);
    let discard_ns = last_audio_discard_ns(&bytes);
    assert!(discard_ns > 0, "the padded final packet carries DiscardPadding");
    assert_eq!(
        decoded[0].len() - discard_samples(discard_ns),
        total_samples,
        "audible samples after DiscardPadding: {} decoded - {} discarded != {total_samples} source samples",
        decoded[0].len(),
        discard_samples(discard_ns)
    );
    assert_source_tail(&decoded[0][total_samples - 960..total_samples], total_samples - 960);
}

/// A saved 5.1 layout is not refused: the export mixes it down to the stereo Opus carries, so the
/// track and its decoded audio are stereo, while the saved settings keep 5.1 for other formats.
#[test]
fn a_webm_export_mixes_a_saved_51_layout_down_to_stereo() {
    let (p, seq, sources) = matte_and_tone(64, 48);
    let range = TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(6));
    let dir = filmcraft_testkit::fixtures::workspace_root().join("target").join("export-tests").join(format!("webm-it-{}-51", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.webm").to_string_lossy().to_string();
    let settings = ExportSettings {
        format: Format::Vp9,
        path: path.clone(),
        range: Some(range),
        audio: AudioSettings { channels: 6, ..Default::default() },
        ..Default::default()
    };
    export(&p, seq, &settings, &sources, &Progress::default()).unwrap();
    assert_eq!(settings.audio.channels, 6, "the export does not rewrite the saved layout");
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let webm = craft_media::matroska::open(bytes.as_slice()).unwrap();
    let audio = webm.tracks.iter().find(|t| t.kind == TrackKind::Audio).expect("an audio track");
    let info = audio.audio.as_ref().expect("the Opus track carries an Audio element");
    assert_eq!(info.channels, 2, "WebM's Opus track is stereo");
    let decoded = decode_webm_audio(&bytes);
    assert_eq!(decoded.len(), 2, "the mix is stereo");
    assert!(decoded.iter().all(|ch| ch.iter().any(|s| s.abs() > 0.01)), "the tone is in both channels");
}

/// The encoder lookahead is pushed out at the end: a range whose audio length is an exact Opus
/// frame multiple (so no leftover is padded) still decodes to its last source samples.
#[test]
fn a_webm_export_keeps_the_audio_tail_on_an_exact_frame_multiple() {
    let (p, seq, sources) = matte_and_tone(64, 48);
    // 12 frames at 24 fps = 0.5 s = 24000 samples at 48 kHz = exactly 25 Opus frames.
    let range = TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(12));
    let total_samples = range.duration.to_units_floor(48_000) as usize;
    assert_eq!(total_samples % 960, 0, "the range is an exact Opus frame multiple");
    let (bytes, _) = export_webm(&p, seq, &sources, range, "exact");
    let decoded = decode_webm_audio(&bytes);
    let discard_ns = last_audio_discard_ns(&bytes);
    assert!(discard_ns > 0, "the flushed final packet carries DiscardPadding");
    for (ch, samples) in decoded.iter().enumerate() {
        assert!(samples.len() >= total_samples, "channel {ch}: the last source samples are still inside the encoder: {} < {total_samples}", samples.len());
        assert_eq!(
            samples.len() - discard_samples(discard_ns),
            total_samples,
            "channel {ch}: audible samples after DiscardPadding: {} decoded - {} discarded != {total_samples} source samples",
            samples.len(),
            discard_samples(discard_ns)
        );
        assert_source_tail(&samples[total_samples - 960..total_samples], total_samples - 960);
    }
}

/// The muxer stores each block at `pts + CodecDelay` (the Opus pre-skip) and the demuxer
/// subtracts it again. The first packet is written at `-CodecDelay`: it lands at stored
/// timestamp 0, and the first source sample (after the decoder discards the pre-skip) presents
/// at 0 rather than at +delay.
#[test]
fn the_first_webm_audio_packet_is_stored_at_zero() {
    let (p, seq, sources) = matte_and_tone(64, 48);
    let range = TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(2));
    let (bytes, _) = export_webm(&p, seq, &sources, range, "delay");
    let webm = craft_media::matroska::open(bytes.as_slice()).unwrap();
    let audio = webm.tracks.iter().find(|t| t.kind == TrackKind::Audio).expect("an audio track");
    let delay_ticks = (audio.codec_delay_ns as i64 + 500_000) / 1_000_000;
    assert!(delay_ticks > 0, "the Opus track declares its pre-skip as CodecDelay");
    let first = audio.samples.first().expect("the audio track has samples");
    assert_eq!(first.pts, -delay_ticks, "the demuxed first packet is at -CodecDelay, so it is stored at 0");
    assert_eq!(first.pts + delay_ticks, 0, "the first source sample presents at 0");
}
