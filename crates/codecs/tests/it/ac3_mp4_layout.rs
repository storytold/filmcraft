//! MP4 AC-3 / E-AC-3 channel layout against ffmpeg (#1701). ISO-BMFF mandates a stereo channel
//! count in the sample entry for both codecs; the real layout is in the `dac3` / `dec3` descriptor.
//! Each channel carries a distinct tone, so a dropped centre/surround sample fails the oracle.

use crate::common;

use std::fs;
use std::io::Cursor;
use std::sync::Arc;

use common::*;
use filmcraft_isobmff::{Brand, CodecConfig, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_media::MediaSource;

const RATE: u32 = 48_000;

fn test_file(ff: &std::path::Path, codec: &str) -> std::path::PathBuf {
    fixture(
        ff,
        &format!("layout_51_{codec}.mp4"),
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25*sin(2*PI*300*t)|0.25*sin(2*PI*400*t)|0.25*sin(2*PI*500*t)|0.25*sin(2*PI*60*t)|0.25*sin(2*PI*700*t)|0.25*sin(2*PI*800*t):s=48000:d=0.5:c=5.1",
            "-c:a",
            codec,
            "-b:a",
            "384k",
        ],
    )
    .unwrap_or_else(|| panic!("ffmpeg can't encode {codec}"))
}

fn rewrap(path: &std::path::Path, codec: &str) -> Vec<u8> {
    let data = fs::read(path).unwrap();
    let file = filmcraft_isobmff::open(data.as_slice()).unwrap();
    let track = file.tracks.iter().find(|t| t.kind == filmcraft_isobmff::TrackKind::Audio).unwrap();
    let mut entry = track.entries[0].clone();
    entry.audio.as_mut().unwrap().channels = 2;
    if codec == "fallback"
        && let CodecConfig::Ac3 { dac3 } = &mut entry.codec
    {
        dac3.clear();
    }
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let ti = mux.add_track(TrackConfig::new(entry, track.timescale)).unwrap();
    for s in &track.samples {
        let au = data[s.offset as usize..s.offset as usize + s.size as usize].to_vec();
        mux.write_sample(ti, WriteSample { data: &au, duration: s.duration, composition_offset: 0, is_sync: true }).unwrap();
    }
    mux.finish().unwrap().into_inner()
}

#[test]
fn ac3_and_eac3_mp4_report_and_decode_all_six_channels() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for codec in ["ac3", "eac3"] {
        let path = test_file(&ff, codec);
        let data = bytes(&path);
        let source = filmcraft_codecs::open_bytes(&format!("{codec}.mp4"), data.clone()).unwrap();
        let info = source.info().audio().unwrap();
        assert_eq!(info.sample_rate, RATE, "{codec} sample rate");
        assert_eq!(info.channels, 6, "{codec} channels");
        let want = ffmpeg_audio_f32(&ff, &path, &[]);
        let ours = source.audio(0, want.len() / 6, RATE).unwrap().channels;
        assert_eq!(ours.len(), 6, "{codec} decoded channels");
        // Skip decoder warm-up, then require a strong oracle match in every channel (including
        // centre/dialogue, LFE and both surrounds).
        for (c, channel) in ours.iter().enumerate() {
            let (mut signal, mut error) = (0.0_f64, 0.0_f64);
            for i in 1024..channel.len().saturating_sub(1024) {
                let reference = f64::from(want[i * 6 + c]);
                signal += reference * reference;
                error += (f64::from(channel[i]) - reference).powi(2);
            }
            let snr = 10.0 * (signal / error.max(1e-30)).log10();
            assert!(snr > 20.0, "{codec} channel {c}: {snr:.1} dB");
        }
    }
}

#[test]
fn descriptor_layout_survives_the_mandated_stereo_entry() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let out = rewrap(&test_file(&ff, "ac3"), "ac3");
    let src = filmcraft_codecs::open_bytes("rewrapped-ac3.mp4", out.into()).unwrap();
    assert_eq!(src.info().audio().unwrap().channels, 6);
}

#[test]
fn missing_descriptor_falls_back_to_a_primary_frame() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let out = rewrap(&test_file(&ff, "ac3"), "fallback");
    let src = filmcraft_codecs::open_bytes("fallback-ac3.mp4", out.into()).unwrap();
    assert_eq!(src.info().audio().unwrap().channels, 6);
}

/// A damaged `stsz` can give a track's first packet up to 4 GiB. Without a descriptor, the open
/// reads that packet's syncframe header for the layout: it asks for one syncframe at the largest
/// (4096 bytes, E-AC-3), not for everything up to the end of the file.
#[test]
fn a_first_packet_sized_past_the_file_is_probed_from_one_syncframe() {
    const MAX_SYNCFRAME: usize = 4096;
    // an AC-3 syncframe (ATSC A/52 §5.4): sync word, CRC, 48 kHz at 384 kb/s (1536 bytes), bsid
    // 8, then 3/2 channels with LFE (5.1) where the sample entry says stereo
    let mut frame = vec![0u8; 1536];
    frame[..7].copy_from_slice(&[0x0B, 0x77, 0, 0, 0x1C, 0x40, 0xE1]);
    let header = craft_audio::ac3::parse_header(&frame).unwrap();
    let entry = SampleEntry::audio(FourCc(*b"ac-3"), CodecConfig::Ac3 { dac3: Vec::new() }, 2, f64::from(RATE), 16);
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    // a second track between the packets puts each packet in a chunk of its own: the packets after
    // the damaged one keep their place in the file, so the track still plays
    let tracks = [0, 1].map(|_| mux.add_track(TrackConfig::new(entry.clone(), RATE)).unwrap());
    for k in 0..4 {
        // packets of differing sizes, so that `stsz` lists each one
        for &t in &tracks {
            mux.write_sample(t, WriteSample { data: &frame[..frame.len() - k], duration: 1536, composition_offset: 0, is_sync: true }).unwrap();
        }
    }
    let mut file = mux.finish().unwrap().into_inner();
    let first = filmcraft_isobmff::open(file.as_slice()).unwrap().tracks[0].samples[0].offset;
    assert!(file.len() as u64 - first > MAX_SYNCFRAME as u64, "the file must go on past one syncframe after the first packet");
    // the first track's `stsz`: version and flags, sample size 0 (a table follows), sample count,
    // then the first packet's size
    let at = file.windows(4).position(|x| x == b"stsz").unwrap() + 16;
    file[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let reader = Arc::new(RecordingReader::new(file.into()));
    let src = filmcraft_codecs::Mp4Source::open_reader("damaged-stsz.mp4", reader.clone()).unwrap();
    let audio = &src.info().audio_streams[0];
    assert_eq!((audio.sample_rate, audio.channels), (header.sample_rate, header.channels() as u32), "the layout the first syncframe states");
    let probe = reader.reads().into_iter().filter(|&(offset, _)| offset == first).map(|(_, n)| n).max();
    assert!(probe.is_some_and(|n| n <= MAX_SYNCFRAME), "the read of the first packet: {probe:?} bytes");
}
