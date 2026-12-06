use std::io::Cursor;

use craft_audio::opus;
use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
use craft_video::vp9::{EncoderConfig, Vp9Encoder};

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
