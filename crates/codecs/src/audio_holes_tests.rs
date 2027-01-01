//! Sound that does not decode plays as silence, and a request that watches
//! ([`filmcraft_media::stand_in`]) hears of it.

use std::ops::Range;

use filmcraft_media::{MediaSource, stand_in};

use crate::audio_preroll_tests::{aac, avi_mp3, mp3_frames, mp4, mp4_timed};
use crate::{AviSource, Mp4Source};

/// `packets` with those in `which` made undecodable at their length, their first `keep` bytes kept.
pub(crate) fn damaged(packets: &[Vec<u8>], which: Range<usize>, keep: usize) -> Vec<Vec<u8>> {
    let mut out = packets.to_vec();
    for p in &mut out[which] {
        p[keep..].fill(0xFF);
    }
    out
}

/// Whether a watched request for the sound of packets `packets`, `len` samples each, was told of a
/// stand-in. It is answered either way.
pub(crate) fn hears(src: &dyn MediaSource, packets: Range<usize>, len: usize) -> bool {
    let (sound, note) = stand_in::watch(|| src.audio((packets.start * len) as i64, packets.len() * len, 48_000));
    assert_eq!(sound.unwrap().frames(), packets.len() * len);
    note.is_some()
}

/// The first packet is priming and the last can be cut short where a recording stopped: neither is
/// a hole in the sound. Nor does a request beside the hole hear of it, or one asked again miss it.
pub(crate) fn check(name: &str, count: usize, len: usize, open: impl Fn(Range<usize>) -> Box<dyn MediaSource>) {
    let whole = 0..count - 1;
    assert!(!hears(&*open(0..0), whole.clone(), len), "{name}: whole");
    assert!(!hears(&*open(0..1), whole.clone(), len), "{name}: the first packet");
    assert!(!hears(&*open(count - 1..count), 0..count, len), "{name}: the last packet");
    let src = open(10..11);
    assert!(hears(&*src, whole, len), "{name}: a packet between");
    assert!(hears(&*src, 10..11, len), "{name}: asked again");
    assert!(!hears(&*src, 4..10, len), "{name}: the packets before it");
    assert!(!hears(&*src, 12..14, len), "{name}: the packets after it");
}

#[test]
fn an_undecodable_packet_is_noted() {
    let (asc, units) = aac();
    check("mp4", units.len(), 1024, |bad| Box::new(Mp4Source::open("tone.mp4", mp4(&asc, &damaged(&units, bad, 0))).unwrap()));
    let frames = mp3_frames();
    check("avi", frames.len(), 1152, |bad| Box::new(AviSource::open("tone.avi", avi_mp3(&damaged(&frames, bad, 4))).unwrap()));
}

/// An MP4 track counts time in units of its own, milliseconds for one: a request from anywhere in the
/// packet hears of it, and one that starts right after it does not.
#[test]
fn a_hole_is_as_long_as_its_packet_in_any_timescale() {
    let (asc, units) = aac();
    for timescale in [1_000, 48_000, 90_000] {
        let src = Mp4Source::open("tone.mp4", mp4_timed(&asc, &damaged(&units, 10..11, 0), timescale)).unwrap();
        for (from, heard) in [(0, true), (100, true), (1_000, true), (1_024, false)] {
            let (sound, note) = stand_in::watch(|| src.audio(10 * 1024 + from, 20, 48_000));
            assert_eq!(note.is_some(), heard, "timescale {timescale}, {from} samples in");
            assert_eq!(sound.unwrap().channels[0].iter().all(|&v| v == 0.0), heard, "timescale {timescale}, {from} samples in");
        }
    }
}

/// A packet without data never had any sound: nothing was lost.
#[test]
fn an_empty_packet_is_not_noted() {
    let (asc, mut units) = aac();
    units[10].clear();
    let src = Mp4Source::open("tone.mp4", mp4(&asc, &units)).unwrap();
    assert!(!hears(&src, 0..units.len(), 1024));
}

/// Layer III frames keep part of their data in frames before them, more than the one a seek decodes
/// first. Undamaged sound cut out of a longer stream, or read from anywhere on, loses nothing to
/// that.
#[test]
fn sound_that_starts_within_its_stream_is_not_noted() {
    // quiet stretches save up data for the loud ones after them
    let mut noise = filmcraft_testkit::cuts::noise(48_000, 5);
    for (i, v) in noise.iter_mut().enumerate() {
        *v *= if i / 4_000 % 2 == 0 { 0.0 } else { 0.5 };
    }
    let mut enc = craft_audio::mp3::Encoder::new(craft_audio::mp3::Config::cbr(48_000, 1, 32)).unwrap();
    let mut stream = enc.encode(&[&noise]);
    stream.extend(enc.flush());
    let mut frames = Vec::new();
    let mut rest = &stream[..];
    while let Some(n) = craft_media::mpegts::frame_bytes(&craft_media::mpegts::Codec::MpegAudio, rest) {
        let (frame, tail) = rest.split_at(n.min(rest.len()));
        frames.push(frame.to_vec());
        rest = tail;
    }
    // after the header: 9 bits of how many bytes back a frame's data begins
    let back = |f: &Vec<u8>| usize::from(f[4]) << 1 | usize::from(f[5] >> 7);
    assert!(frames.iter().any(|f| back(f) > 2 * f.len()), "the premise: data from more than the frame before");
    for cut in 0..frames.len() - 2 {
        let kept = &frames[cut..];
        let src = AviSource::open("cut.avi", avi_mp3(kept)).unwrap();
        assert!(!hears(&src, 0..kept.len(), 1152), "cut at {cut}");
        let src = AviSource::open("whole.avi", avi_mp3(&frames)).unwrap();
        assert!(!hears(&src, cut..frames.len(), 1152), "read from {cut}");
    }
}
