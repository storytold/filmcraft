//! Audio packets placed by container timestamps (#236).
//!
//! An AAC access unit decodes to 1024 samples, 21.33 ms at 48 kHz. Matroska stores timestamps in
//! whole milliseconds, and OBS's remux to MP4 carries that rounding into sample durations of 1008,
//! 1008, 1056… Placing each decoded packet at its own timestamp overwrote the end of one packet and
//! left a hole of silence after another: playback and export crackled throughout. The streams here
//! are AAC from our own encoder (and PCM, FLAC and Vorbis) muxed with such timestamps; read back
//! block by block, as playback reads them, they must be exactly the access units decoded back to
//! back.

use std::io::Cursor;
use std::sync::Arc;

use filmcraft_isobmff::{Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_matroska::{LacingMode, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_media::MediaSource;
use filmcraft_media::reader::MemReader;

use crate::audio::PacketDecoder;
use crate::tests::FetchingOnce;
use crate::{MkvSource, Mp4Source};

/// A second of a stereo tone (440 Hz left, 660 Hz right) encoded with our AAC encoder: the
/// AudioSpecificConfig and the access units.
fn aac(rate: u32) -> (Vec<u8>, Vec<Vec<u8>>) {
    let tone = |hz: f32| (0..rate as usize).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()).collect::<Vec<f32>>();
    let (l, r) = (tone(440.0), tone(660.0));
    let mut enc = craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(rate, 2, 160_000)).unwrap();
    let mut units = enc.encode(&[&l, &r]);
    units.extend(enc.flush());
    (enc.audio_specific_config(), units)
}

/// The access units decoded back to back.
fn continuous(asc: &[u8], rate: u32, units: &[Vec<u8>]) -> Vec<Vec<f32>> {
    let mut dec = PacketDecoder::aac(asc, rate).unwrap();
    let mut out = vec![Vec::new(), Vec::new()];
    for u in units {
        for (o, c) in out.iter_mut().zip(dec.decode(u, 0).unwrap()) {
            o.extend(c);
        }
    }
    out
}

/// Access unit `k`'s start to the nearest millisecond, as muxers stamp it.
fn stamp_ms(rate: u32, k: usize) -> i64 {
    (k as i64 * 1024 * 2000 + rate as i64) / (2 * rate as i64)
}

/// Matroska (1 ms timestamps), with the units after `gap` delayed by `gap_ms` (a real gap).
fn mkv(asc: &[u8], rate: u32, units: &[Vec<u8>], lacing: LacingMode, gap: usize, gap_ms: i64) -> Arc<[u8]> {
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_AAC");
    spec.codec_private = asc.to_vec();
    spec.audio = Some((rate as f64, 2, None));
    // an access unit's duration, rounded to the nanosecond; without it the writer laces nothing
    spec.default_duration_ns = Some((1024 * 1_000_000_000 + u64::from(rate) / 2) / u64::from(rate));
    let opts = MuxOptions { lacing, ..MuxOptions::default() };
    assert_eq!(opts.timestamp_scale, 1_000_000, "1 ms timestamps");
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], opts).unwrap();
    for (k, u) in units.iter().enumerate() {
        let ms = stamp_ms(rate, k) + if k >= gap { gap_ms } else { 0 };
        w.write_frame(0, ms * 1_000_000, true, u, None).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

/// MP4 as OBS remuxes Matroska: each millisecond timestamp rescaled to the sample rate, the
/// differences written as sample durations.
fn mp4_remuxed(asc: &[u8], rate: u32, units: &[Vec<u8>]) -> Arc<[u8]> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let t = w.add_track(TrackConfig::new(SampleEntry::aac(asc.to_vec(), 2, rate), rate)).unwrap();
    let at = |k: usize| (stamp_ms(rate, k) * rate as i64 + 500) / 1000;
    for (k, u) in units.iter().enumerate() {
        let duration = (at(k + 1) - at(k)) as u32;
        w.write_sample(t, WriteSample { data: u, duration, composition_offset: 0, is_sync: true }).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

/// `frames` samples per channel read in 512-sample blocks at `rate`, as playback reads them.
fn played(src: &dyn MediaSource, rate: u32, frames: usize) -> Vec<Vec<f32>> {
    let mut out = vec![Vec::new(), Vec::new()];
    let mut pos = 0;
    while pos < frames {
        let n = 512.min(frames - pos);
        let b = src.audio(pos as i64, n, rate).unwrap();
        for (o, c) in out.iter_mut().zip(&b.channels) {
            o.extend_from_slice(c);
        }
        pos += n;
    }
    out
}

/// Samples of `got` that differ from `want[k - shift]` (silence where that is out of range), and
/// the first few.
fn mismatches(got: &[Vec<f32>], want: &[Vec<f32>], shift: usize) -> (usize, Vec<(usize, usize)>) {
    let mut bad = Vec::new();
    for (c, (g, w)) in got.iter().zip(want).enumerate() {
        for (k, x) in g.iter().enumerate() {
            let expect = k.checked_sub(shift).and_then(|j| w.get(j)).copied().unwrap_or(0.0);
            if x.to_bits() != expect.to_bits() {
                bad.push((c, k));
            }
        }
    }
    (bad.len(), bad.into_iter().take(4).collect())
}

/// Runs of two or more exact zeros inside the signal: holes left between packets.
fn holes(got: &[Vec<f32>]) -> usize {
    got.iter().map(|c| c.windows(2).filter(|w| w[0] == 0.0 && w[1] == 0.0).count()).sum()
}

#[test]
fn matroska_millisecond_stamps_play_back_to_back() {
    for rate in [48_000, 44_100] {
        let (asc, units) = aac(rate);
        let want = continuous(&asc, rate, &units);
        let frames = units.len().saturating_sub(1) * 1024;
        for lacing in [LacingMode::None, LacingMode::Xiph] {
            let bytes = mkv(&asc, rate, &units, lacing, usize::MAX, 0);
            let laced = filmcraft_matroska::open(&bytes[..]).unwrap().tracks.iter().any(|t| t.samples.iter().any(|s| s.lace > 0));
            assert_eq!(laced, !matches!(lacing, LacingMode::None), "{rate} Hz, {lacing:?}: laced blocks");
            let src = MkvSource::open("tone.mkv", bytes.clone()).unwrap();
            let got = played(&src, rate, frames);
            let (n, first) = mismatches(&got, &want, 0);
            assert_eq!(n, 0, "{rate} Hz, {lacing:?}: {n} samples differ from the continuous decode, first (channel, sample) {first:?}");
            // random access (a fresh source, so a cold decoder primed with the packet before) gives
            // the same samples
            let src = MkvSource::open("tone.mkv", bytes).unwrap();
            for start in [30_011usize, 7_000] {
                let got = src.audio(start as i64, 4_800, rate).unwrap().channels;
                let at: Vec<Vec<f32>> = want.iter().map(|c| c[start..start + 4_800].to_vec()).collect();
                assert_eq!(mismatches(&got, &at, 0).0, 0, "{rate} Hz, {lacing:?}: seek to {start}");
            }
        }
    }
}

#[test]
fn obs_remuxed_mp4_plays_back_to_back() {
    for rate in [48_000, 44_100] {
        let (asc, units) = aac(rate);
        let want = continuous(&asc, rate, &units);
        let bytes = mp4_remuxed(&asc, rate, &units);
        let src = Mp4Source::open("tone.mp4", bytes).unwrap();
        let got = played(&src, rate, units.len().saturating_sub(1) * 1024);
        let (n, first) = mismatches(&got, &want, 0);
        assert_eq!(n, 0, "{rate} Hz: {n} samples differ from the continuous decode, first (channel, sample) {first:?}");
    }
}

#[test]
fn a_real_gap_stays_where_the_timestamps_put_it() {
    let rate = 48_000;
    let (asc, units) = aac(rate);
    let want = continuous(&asc, rate, &units);
    // 100 ms of the recording missing before unit 20: it plays as silence, and the units after it
    // keep their timestamps (to the millisecond)
    let src = MkvSource::open("gap.mkv", mkv(&asc, rate, &units, LacingMode::None, 20, 100)).unwrap();
    let shift = ((stamp_ms(rate, 20) + 100) * 48 - 20 * 1024) as usize;
    assert!((4_700..4_900).contains(&shift), "{shift}");
    let got = played(&src, rate, units.len().saturating_sub(1) * 1024 + shift);
    let before: Vec<Vec<f32>> = got.iter().map(|c| c[..20 * 1024].to_vec()).collect();
    assert_eq!(mismatches(&before, &want, 0).0, 0);
    assert!(got.iter().all(|c| c[20 * 1024..20 * 1024 + shift].iter().all(|x| *x == 0.0)), "the gap is silent");
    let after: Vec<Vec<f32>> = got.iter().map(|c| c[20 * 1024 + shift..].to_vec()).collect();
    let rest: Vec<Vec<f32>> = want.iter().map(|c| c[20 * 1024..].to_vec()).collect();
    let (n, first) = mismatches(&after, &rest, 0);
    assert_eq!(n, 0, "{n} samples after the gap differ, first {first:?}");
}

#[test]
fn playing_at_another_rate_leaves_no_holes() {
    // a 44.1 kHz recording in a 48 kHz sequence (export's default rate)
    let (asc, units) = aac(44_100);
    let src = MkvSource::open("tone.mkv", mkv(&asc, 44_100, &units, LacingMode::None, usize::MAX, 0)).unwrap();
    let frames = (units.len().saturating_sub(2) * 1024) * 48_000 / 44_100;
    let got = played(&src, 48_000, frames);
    // skip the encoder's priming (the first frame decodes to near-silence)
    let tail: Vec<Vec<f32>> = got.iter().map(|c| c[2048..].to_vec()).collect();
    assert_eq!(holes(&tail), 0);
}

/// A PCM block lasts its size, which millisecond stamps can't express either: ffmpeg writes 1024
/// sample frames per block, stamped 0, 21, 43, 64… ms at 48 kHz. Placed at its stamp, each block
/// overlapped the one before by 16 samples or left a hole of 32 after it.
#[test]
fn matroska_pcm_blocks_play_back_to_back() {
    let rate = 48_000u32;
    let frames = 47 * 1024;
    // stereo 16-bit; neighbouring samples differ, so a block out of place shows
    let pcm: Vec<u8> = (0..frames)
        .flat_map(|k| {
            let v = (k * 37 % 65_536) as u16 as i16;
            [v, v.wrapping_neg()]
        })
        .flat_map(i16::to_le_bytes)
        .collect();
    let cfg = filmcraft_isobmff::PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 2, sample_rate: f64::from(rate) };
    let want = crate::audio::decode_pcm(&pcm, &cfg);
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_PCM/INT/LIT");
    spec.audio = Some((f64::from(rate), 2, Some(16)));
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).unwrap();
    for (k, block) in pcm.chunks(1024 * 4).enumerate() {
        w.write_frame(0, stamp_ms(rate, k) * 1_000_000, true, block, None).unwrap();
    }
    let src = MkvSource::open("pcm.mkv", w.finish().unwrap().into_inner().into()).unwrap();
    let (n, first) = mismatches(&played(&src, rate, frames), &want, 0);
    assert_eq!(n, 0, "{n} samples differ from the blocks played back to back, first (channel, sample) {first:?}");
}

/// Sample frames in [`flac_mkv`]: 47 FLAC frames of 1024.
const FLAC_FRAMES: usize = 47 * 1024;

/// [`FLAC_FRAMES`] of stereo 16-bit FLAC from craft-audio's encoder in frames of 1024, muxed into
/// Matroska stamped to the millisecond as ffmpeg stamps them, and the frames decoded back to back.
fn flac_mkv(rate: u32) -> (Arc<[u8]>, Vec<Vec<f32>>) {
    use craft_audio::flac::{Encoder, EncoderConfig};
    // neighbouring samples differ, so a frame out of place shows
    let left: Vec<i32> = (0..FLAC_FRAMES).map(|k| i32::from((k * 37 % 65_536) as u16 as i16)).collect();
    let right: Vec<i32> = left.iter().map(|v| -v / 2).collect();
    let mut enc = Encoder::new(EncoderConfig { block_size: 1024, ..EncoderConfig::new(rate, 2, 16) }).unwrap();
    let units = enc.encode_frames(&[&left, &right]).unwrap();
    assert_eq!(enc.pending_samples(), 0);
    let info = enc.streaminfo();
    let mut dec = PacketDecoder::new(symphonia::core::codecs::CODEC_TYPE_FLAC, rate, Some(info.to_vec())).unwrap();
    let mut want = vec![Vec::new(), Vec::new()];
    for u in &units {
        for (o, c) in want.iter_mut().zip(dec.decode(u, 0).unwrap()) {
            o.extend(c);
        }
    }
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_FLAC");
    // `fLaC` and the STREAMINFO block, flagged as the last metadata block
    spec.codec_private = [b"fLaC".as_slice(), &[0x80, 0, 0, 34], &info].concat();
    spec.audio = Some((f64::from(rate), 2, Some(16)));
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).unwrap();
    for (k, u) in units.iter().enumerate() {
        w.write_frame(0, stamp_ms(rate, k) * 1_000_000, true, u, None).unwrap();
    }
    (w.finish().unwrap().into_inner().into(), want)
}

/// Bits packed from the least significant bit of each byte on, as Vorbis packs its headers and
/// packets (Vorbis I specification §2.1.4).
#[derive(Default)]
struct LsbBits(Vec<u8>, usize);

impl LsbBits {
    fn put(&mut self, v: u32, n: u32) -> &mut Self {
        for k in 0..n {
            if self.1.is_multiple_of(8) {
                self.0.push(0);
            }
            *self.0.last_mut().unwrap() |= ((v >> k & 1) as u8) << (self.1 % 8);
            self.1 += 1;
        }
        self
    }
}

#[derive(Clone, Copy)]
enum VorbisStamp {
    Delayed,
    Start,
    End,
    StartWithGap,
}

/// A stereo Vorbis stream at `rate` with headers of our own (Vorbis I specification §4.2): one
/// floor of type 1 and one residue whose values are ±1 from a two-entry codebook, so that each
/// packet decodes to noise of its own. Muxed into Matroska with a `TimestampScale` of `scale` ns
/// (1 ms, as muxers write it, unless a test needs coarser stamps), and the packets decoded back to
/// back. For #6838 generate 512/1024 blocks at 24 kHz with three runs of long blocks
/// reproducing the reported cadence, then long blocks to fill out the playback check.
fn vorbis_mkv(rate: u32, stamp: VorbisStamp, scale: u64) -> (Arc<[u8]>, Vec<Vec<f32>>) {
    let (sizes, count) = if rate == 24_000 { (0xA9, 104) } else { (0xB8, 47) };
    let vorbis_long = |k: usize| {
        if rate == 24_000 {
            matches!(k, 4..=6 | 12..=17 | 25..=26 | 30..)
        } else {
            // Short first, as libvorbis starts, and three short ones for a transient.
            k != 0 && !(20..23).contains(&k)
        }
    };
    // version 0, 2 channels, `rate`, no bitrates, block size exponents, the framing bit
    let id = [b"\x01vorbis".as_slice(), &[0; 4], &[2], &rate.to_le_bytes(), &[0; 12], &[sizes, 1]].concat();
    let comment = [b"\x03vorbis".as_slice(), &[0; 8], &[1]].concat();
    let mut s = LsbBits::default();
    // two codebooks of one dimension and two entries of one bit: the residue's class book, and its
    // values -1 and +1 (lookup type 1: minimum -1, delta 2, multiplicands 0 and 1 of one bit)
    s.put(1, 8);
    s.put(0x56_4342, 24).put(1, 16).put(2, 24).put(0, 2).put(0, 10).put(0, 4);
    s.put(0x56_4342, 24).put(1, 16).put(2, 24).put(0, 2).put(0, 10).put(1, 4);
    s.put(0xE280_0001, 32).put(0x62A0_0001, 32).put(0, 4).put(0, 1).put(0b10, 2);
    // one time placeholder; floor 1 with no partitions, multiplier 1 and 8 range bits
    s.put(0, 6).put(0, 16);
    s.put(0, 6).put(1, 16).put(0, 5).put(0, 2).put(8, 4);
    // residue 1 over bins 0 to 64 in partitions of 8, one class, codebook 1 on the first pass
    s.put(0, 6).put(1, 16).put(0, 24).put(64, 24).put(7, 24).put(0, 6).put(0, 8).put(1, 3).put(0, 1).put(1, 8);
    // mapping 0: one submap, no coupling, floor 0 and residue 0
    s.put(0, 6).put(0, 16).put(0, 4).put(0, 24);
    // mode 0 the short block, mode 1 the long one; the framing bit
    s.put(1, 6);
    for long in [0, 1] {
        s.put(long, 1).put(0, 32).put(0, 8);
    }
    s.put(1, 1);
    let setup = [b"\x05vorbis".as_slice(), &s.0].concat();
    let mut seed = 0x2545_F491u32;
    let mut noise = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let packets: Vec<Vec<u8>> = (0..count)
        .map(|k| {
            let mut p = LsbBits::default();
            // an audio packet, its mode, and for a long block whether its neighbours are long
            p.put(0, 1).put(u32::from(vorbis_long(k)), 1);
            if vorbis_long(k) {
                p.put(u32::from(k > 0 && vorbis_long(k - 1)), 1).put(u32::from(vorbis_long(k + 1)), 1);
            }
            // each channel's floor: in use, the amplitudes at its two posts
            for _ in 0..2 {
                p.put(1, 1).put(180 + noise(60), 8).put(180 + noise(60), 8);
            }
            // each partition: both channels' class (entry 0), then both channels' 8 values
            for _ in 0..8 {
                p.put(0, 2).put(noise(1 << 16), 16);
            }
            p.0
        })
        .collect();
    let mut dec = PacketDecoder::new(symphonia::core::codecs::CODEC_TYPE_VORBIS, rate, Some([id.as_slice(), &setup].concat())).unwrap();
    let mut want = vec![Vec::new(), Vec::new()];
    let mut stamps = Vec::new();
    for p in &packets {
        let start = want[0].len();
        for (o, c) in want.iter_mut().zip(dec.decode(p, 0).unwrap()) {
            o.extend(c);
        }
        stamps.push(if matches!(stamp, VorbisStamp::End) { want[0].len() } else { start } as i64);
    }
    assert!(want[0].len() > 40 * 1024 && want[0].iter().any(|x| x.abs() > 0.01), "the stream decodes");
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_VORBIS");
    // the three headers, Xiph-laced: their count less one and the sizes of the first two
    spec.codec_private = [&[2, id.len() as u8, comment.len() as u8], id.as_slice(), &comment, &setup].concat();
    spec.audio = Some((f64::from(rate), 2, None));
    // as ffmpeg muxes libvorbis: the first packet half its (short) block before the second, and that
    // half block as `CodecDelay`
    let ns = |samples: i64| (samples * 1_000_000_000 + i64::from(rate) / 2).div_euclid(i64::from(rate));
    if matches!(stamp, VorbisStamp::Delayed) {
        let half = 1 << ((sizes & 15) - 1);
        spec.codec_delay_ns = ns(half) as u64;
        stamps[0] = -half;
    }
    let mut opts = MuxOptions { timestamp_scale: scale, ..MuxOptions::default() };
    if rate == 24_000 {
        opts.doc_type = "webm".into();
        opts.lacing = LacingMode::None;
    }
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], opts).unwrap();
    for (k, (p, at)) in packets.iter().zip(stamps).enumerate() {
        let time = match stamp {
            VorbisStamp::End => ns(at) / 1_000_000 * 1_000_000,
            VorbisStamp::StartWithGap if k >= 4 => ns(at) + 100_000_000,
            _ => ns(at),
        };
        w.write_frame(0, time, true, p, None).unwrap();
    }
    (w.finish().unwrap().into_inner().into(), want)
}

/// A FLAC frame lasts the block size in its header, which millisecond stamps can't express either:
/// ffmpeg writes frames of 1024 samples, stamped 0, 21, 43, 64… ms at 48 kHz and 0, 23, 46, 70… ms
/// at 44.1 kHz. Placed at its stamp, each frame overlapped the one before or left a hole after it.
#[test]
fn matroska_flac_frames_play_back_to_back() {
    for rate in [48_000u32, 44_100] {
        let (mkv, want) = flac_mkv(rate);
        let src = MkvSource::open("flac.mkv", mkv).unwrap();
        let (n, first) = mismatches(&played(&src, rate, FLAC_FRAMES), &want, 0);
        assert_eq!(n, 0, "{rate} Hz: {n} samples differ from the frames decoded back to back, first (channel, sample) {first:?}");
    }
}

/// A Vorbis packet lasts a quarter of the previous packet's block and a quarter of its own, which
/// millisecond stamps can't express either: libvorbis's packets in ffmpeg's Matroska are stamped
/// -3, 0, 12, 33, 55… ms at 48 kHz. Placed at its stamp, a packet overlapped the one before or
/// left a hole after it (at 48 kHz, of 16 or 32 samples).
#[test]
fn matroska_vorbis_packets_play_back_to_back() {
    for rate in [48_000u32, 44_100, 96_000] {
        let (mkv, want) = vorbis_mkv(rate, VorbisStamp::Delayed, 1_000_000);
        let src = MkvSource::open("vorbis.mkv", mkv.clone()).unwrap();
        let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
        assert_eq!(n, 0, "{rate} Hz: {n} samples differ from the packets decoded back to back, first (channel, sample) {first:?}");
        // random access (a fresh source, so a cold decoder primed with the packet before) gives
        // the same samples, around the short blocks too
        let src = MkvSource::open("vorbis.mkv", mkv).unwrap();
        for start in [30_011usize, 19_000] {
            let got = src.audio(start as i64, 4_800, rate).unwrap().channels;
            let at: Vec<Vec<f32>> = want.iter().map(|c| c[start..start + 4_800].to_vec()).collect();
            assert_eq!(mismatches(&got, &at, 0).0, 0, "{rate} Hz: seek to {start}");
        }
    }
}

#[test]
fn webm_vorbis_end_stamps_play_back_to_back_across_block_changes() {
    let rate = 24_000;
    let (webm, want) = vorbis_mkv(rate, VorbisStamp::End, 1_000_000);
    let src = MkvSource::open("tone.webm", webm.clone()).unwrap();
    let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
    assert_eq!(n, 0, "{n} samples differ from the packets decoded back to back, first {first:?}");

    // Start cold in a long packet and read across the transition back to short blocks.
    let src = MkvSource::open("tone.webm", webm).unwrap();
    let start = 1_301;
    let got = src.audio(start as i64, 4_800, rate).unwrap().channels;
    let at: Vec<_> = want.iter().map(|c| c[start..start + 4_800].to_vec()).collect();
    assert_eq!(mismatches(&got, &at, 0).0, 0);
}

#[test]
fn webm_vorbis_start_stamps_keep_a_gap_at_a_block_change() {
    let rate = 24_000;
    let (webm, mut want) = vorbis_mkv(rate, VorbisStamp::StartWithGap, 1_000_000);
    let src = MkvSource::open("gap.webm", webm).unwrap();
    // After priming and three short packets (32 ms), the first change carries a 100 ms gap.
    for channel in &mut want {
        channel.splice(768..768, std::iter::repeat_n(0.0, 2_400));
    }
    let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
    assert_eq!(n, 0, "{n} samples differ across the gap, first {first:?}");
}

/// The first Vorbis packet returns nothing (Vorbis I specification §4.3.8), and a muxer may stamp
/// it where its output would begin: with the second packet, without a `CodecDelay`. Taken as half
/// its block long, it started the second packet 128 samples late at 96 kHz, where the two-tick
/// tolerance (193 samples) is more than half the short block.
#[test]
fn matroska_vorbis_first_packet_stamped_with_the_second() {
    for rate in [96_000u32, 48_000] {
        let (mkv, want) = vorbis_mkv(rate, VorbisStamp::Start, 1_000_000);
        let src = MkvSource::open("vorbis.mkv", mkv).unwrap();
        let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
        assert_eq!(n, 0, "{rate} Hz: {n} samples differ from the packets decoded back to back, first (channel, sample) {first:?}");
    }
}

/// ffmpeg's `CodecDelay`, half the first block, is stored to the nanosecond, but a `TimestampScale`
/// coarser than that half block rounds the first two stamps to one tick: with 10 ms ticks both are
/// 0 at 44.1, 48 and 96 kHz. Taken as a first packet stamped with the second, it stood for nothing,
/// and the second packet started 128 samples before zero: the track lost its first 128 samples and
/// played that much early. Without a `CodecDelay`, a first packet stamped with the second still
/// stands for nothing at that scale.
#[test]
fn matroska_vorbis_codec_delay_with_coarse_timestamps() {
    for (rate, half_block_before) in [(48_000u32, true), (44_100, true), (96_000, true), (48_000, false)] {
        let stamp = if half_block_before { VorbisStamp::Delayed } else { VorbisStamp::Start };
        let (mkv, want) = vorbis_mkv(rate, stamp, 10_000_000);
        let pts: Vec<i64> = filmcraft_matroska::open(&mkv[..]).unwrap().tracks[0].samples.iter().take(2).map(|s| s.pts).collect();
        assert_eq!(pts[0], pts[1], "{rate} Hz: the first two packets share a tick");
        let src = MkvSource::open("vorbis.mkv", mkv).unwrap();
        let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
        let delay = if half_block_before { "with" } else { "without" };
        assert_eq!(n, 0, "{rate} Hz {delay} a delay: {n} samples differ from the packets decoded back to back, first (channel, sample) {first:?}");
    }
}

/// A FLAC frame header still being fetched when the file opens fails the open, which the media pool
/// and the web import retry once the bytes are there, instead of leaving the frame after it at its
/// millisecond stamp for as long as the source stays open.
#[test]
fn matroska_flac_open_waits_for_a_frame_header_being_fetched() {
    let rate = 48_000;
    let (mkv, want) = flac_mkv(rate);
    let index = filmcraft_matroska::open(crate::Src(Arc::new(MemReader(mkv.clone())))).unwrap();
    let at = index.tracks[0].samples[10].offset;
    let reader = Arc::new(FetchingOnce::new(mkv, at));
    let _ = filmcraft_media::pending::take();
    assert!(MkvSource::open_reader("flac.mkv", reader.clone()).is_err(), "opened while a frame header was being fetched");
    assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
    let src = MkvSource::open_reader("flac.mkv", reader).unwrap();
    let (n, first) = mismatches(&played(&src, rate, FLAC_FRAMES), &want, 0);
    assert_eq!(n, 0, "{n} samples differ from the frames decoded back to back, first (channel, sample) {first:?}");
}

/// A Vorbis packet still being fetched when the file opens fails the open, which the media pool and
/// the web import retry once the bytes are there, instead of leaving the packets after it at their
/// millisecond stamps for as long as the source stays open.
#[test]
fn matroska_vorbis_open_waits_for_a_packet_being_fetched() {
    let rate = 48_000;
    let (mkv, want) = vorbis_mkv(rate, VorbisStamp::Delayed, 1_000_000);
    let at = filmcraft_matroska::open(&mkv[..]).unwrap().tracks[0].samples[10].offset;
    let reader = Arc::new(FetchingOnce::new(mkv, at));
    let _ = filmcraft_media::pending::take();
    assert!(MkvSource::open_reader("vorbis.mkv", reader.clone()).is_err(), "opened while a packet was being fetched");
    assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
    let src = MkvSource::open_reader("vorbis.mkv", reader).unwrap();
    let (n, first) = mismatches(&played(&src, rate, want[0].len()), &want, 0);
    assert_eq!(n, 0, "{n} samples differ from the packets decoded back to back, first (channel, sample) {first:?}");
}

/// #790: the encoder priming stored as `CodecDelay` (1024 samples: 21.333 ms at 48 kHz, 23.220 ms
/// at 44.1 kHz) is trimmed exactly. The demuxer takes it off the millisecond timestamps rounded to
/// whole milliseconds; starting the first packet there played the track 16 (48 kHz) or 10 (44.1 kHz)
/// samples late.
#[test]
fn matroska_codec_delay_is_trimmed_to_the_sample() {
    for rate in [48_000u32, 44_100] {
        let (asc, units) = aac(rate);
        let want = continuous(&asc, rate, &units);
        let delay_ns = (1024 * 1_000_000_000 + rate as i64 / 2) / rate as i64;
        let mut spec = TrackSpec::new(TrackKind::Audio, "A_AAC");
        spec.codec_private = asc.clone();
        spec.audio = Some((rate as f64, 2, None));
        spec.codec_delay_ns = delay_ns as u64;
        let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).unwrap();
        for (k, u) in units.iter().enumerate() {
            let start_ns = (k as i64 * 1024 * 1_000_000_000 + rate as i64 / 2) / rate as i64;
            w.write_frame(0, start_ns - delay_ns, true, u, None).unwrap();
        }
        let bytes: Arc<[u8]> = w.finish().unwrap().into_inner().into();
        let src = MkvSource::open("primed.mkv", bytes).unwrap();
        let frames = units.len().saturating_sub(2) * 1024;
        let got = played(&src, rate, frames);
        let trimmed: Vec<Vec<f32>> = want.iter().map(|c| c[1024..].to_vec()).collect();
        let (n, first) = mismatches(&got, &trimmed, 0);
        assert_eq!(n, 0, "{rate} Hz: {n} samples differ from the decode with the priming trimmed, first (channel, sample) {first:?}");
    }
}
