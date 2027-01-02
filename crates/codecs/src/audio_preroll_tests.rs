//! A failed pre-roll read on an audio seek is not cached (#5014).
//!
//! A non-sequential audio request resets the decoder and primes it with the packets before the
//! target. When one of those reads failed (an I/O error, or a web Blob read deferred with
//! [`filmcraft_media::pending`]), the target was decoded without its pre-roll and cached, so every
//! retry returned the same wrong samples. The read must be retried on the next request instead.

use std::io::{self, Cursor};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use filmcraft_isobmff::{Brand, CodecConfig, FourCc, Mp4Writer, OpusConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_media::reader::ByteReader;
use filmcraft_media::{MediaSource, pending};

use crate::{MkvSource, Mp4Source, OggSource};

const RATE: u32 = 48_000;
/// The packet a request at [`START`] (or [`MP3_START`]) decodes first; the packet before it is its
/// pre-roll.
pub(crate) const TARGET: usize = 20;
const START: i64 = TARGET as i64 * 1024 + 100;
/// The same place in a stream of MPEG audio Layer III frames (1152 samples each).
const MP3_START: i64 = TARGET as i64 * 1152 + 100;
/// A request inside that frame only: the frames after a concealed one are primed by that one, not
/// by the clean history a seek gives them, so only the target frame is compared.
pub(crate) const MP3_REQUEST: (i64, usize) = (MP3_START, 900);
const FRAMES: usize = 4096;

/// A second of a stereo tone encoded with our AAC encoder: the AudioSpecificConfig and the units.
fn aac() -> (Vec<u8>, Vec<Vec<u8>>) {
    let tone = |hz: f32| (0..RATE as usize).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect::<Vec<f32>>();
    let (l, r) = (tone(440.0), tone(660.0));
    let mut enc = craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(RATE, 2, 160_000)).unwrap();
    let mut units = enc.encode(&[&l, &r]);
    units.extend(enc.flush());
    (enc.audio_specific_config(), units)
}

fn mp4(asc: &[u8], units: &[Vec<u8>]) -> Arc<[u8]> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let t = w.add_track(TrackConfig::new(SampleEntry::aac(asc.to_vec(), 2, RATE), RATE)).unwrap();
    for u in units {
        w.write_sample(t, WriteSample { data: u, duration: 1024, composition_offset: 0, is_sync: true }).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

fn mkv(asc: &[u8], units: &[Vec<u8>]) -> Arc<[u8]> {
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_AAC");
    spec.codec_private = asc.to_vec();
    spec.audio = Some((RATE as f64, 2, None));
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).unwrap();
    for (k, u) in units.iter().enumerate() {
        let ns = (k as i64 * 1024 * 1_000_000_000) / RATE as i64;
        w.write_frame(0, ns, true, u, None).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

/// Serves `data`, but once armed fails the first read that touches byte `at`, once.
struct FailOnce {
    data: Arc<[u8]>,
    at: u64,
    defer: bool,
    armed: AtomicBool,
}

impl ByteReader for FailOnce {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if (offset..offset + buf.len() as u64).contains(&self.at) && self.armed.swap(false, Ordering::SeqCst) {
            return Err(if self.defer { pending::would_block() } else { io::Error::other("read failed once") });
        }
        let s = offset as usize;
        buf.copy_from_slice(self.data.get(s..s + buf.len()).ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

/// The request, retried while it was deferred (as export does).
fn request(src: &dyn MediaSource, start: i64, frames: usize) -> Vec<Vec<f32>> {
    for _ in 0..8 {
        let r = src.audio(start, frames, RATE);
        if !pending::take() {
            return r.unwrap().channels;
        }
    }
    panic!("the request stayed deferred");
}

fn differing(a: &[Vec<f32>], b: &[Vec<f32>]) -> usize {
    assert_eq!(a.len(), b.len(), "channel counts differ: {} vs {}", a.len(), b.len());
    a.iter()
        .zip(b)
        .enumerate()
        .map(|(ch, (x, y))| {
            assert_eq!(x.len(), y.len(), "channel {ch} sample counts differ: {} vs {}", x.len(), y.len());
            x.iter().zip(y).filter(|(p, q)| p.to_bits() != q.to_bits()).count()
        })
        .sum()
}

/// Whether a failed read of the packet whose first bytes are `pre` (the one before the packet a
/// request at `start` for `frames` samples decodes first) is retried, not cached.
pub(crate) fn check(container: &str, bytes: Arc<[u8]>, pre: &[u8], (start, frames): (i64, usize), open: impl Fn(Arc<dyn ByteReader>) -> Box<dyn MediaSource>) {
    let at = bytes.windows(pre.len()).position(|w| w == pre).expect("the pre-roll packet is stored whole") as u64;
    let clean: Arc<dyn ByteReader> = Arc::new(FailOnce { data: bytes.clone(), at, defer: false, armed: AtomicBool::new(false) });
    let want = request(open(clean).as_ref(), start, frames);
    for defer in [false, true] {
        let reader = Arc::new(FailOnce { data: bytes.clone(), at, defer, armed: AtomicBool::new(false) });
        let src = open(reader.clone());
        reader.armed.store(true, Ordering::SeqCst);
        let first = request(src.as_ref(), start, frames);
        assert!(!reader.armed.load(Ordering::SeqCst), "{container}: the pre-roll read was made");
        // a deferred read is retried within `request`; an I/O error is concealed for this request
        if defer {
            let n = differing(&first, &want);
            assert_eq!(n, 0, "{container}, deferred: {n} samples differ from a clean source after the retry");
        }
        let n = differing(&request(src.as_ref(), start, frames), &want);
        assert_eq!(n, 0, "{container}, deferred {defer}: {n} samples differ when asked again");
    }
}

#[test]
fn failed_preroll_read_is_retried_not_cached() {
    let (asc, units) = aac();
    let pre = &units[TARGET - 1];
    check("mp4", mp4(&asc, &units), pre, (START, FRAMES), |r| Box::new(Mp4Source::open_reader("tone.mp4", r).unwrap()));
    check("mkv", mkv(&asc, &units), pre, (START, FRAMES), |r| Box::new(MkvSource::open_reader("tone.mkv", r).unwrap()));
}

/// A second of stereo noise as MPEG audio Layer III frames. Noise fills each frame's bits, so a
/// frame borrows from the one before it at most (the bit reservoir) and decodes right only after
/// that one.
pub(crate) fn mp3_frames() -> Vec<Vec<u8>> {
    let noise = |seed| filmcraft_testkit::cuts::noise(RATE as usize, seed).into_iter().map(|v| v * 0.5).collect::<Vec<f32>>();
    let (l, r) = (noise(5), noise(9));
    let mut enc = craft_audio::mp3::Encoder::new(craft_audio::mp3::Config::cbr(RATE, 2, 128)).unwrap();
    let mut stream = enc.encode(&[&l, &r]);
    stream.extend(enc.flush());
    let mut frames = Vec::new();
    let mut rest = &stream[..];
    while let Some(n) = craft_media::mpegts::frame_bytes(&craft_media::mpegts::Codec::MpegAudio, rest) {
        let (frame, tail) = rest.split_at(n.min(rest.len()));
        frames.push(frame.to_vec());
        rest = tail;
    }
    assert!(frames.len() > TARGET + 8, "{} frames", frames.len());
    frames
}

fn avi_mp3(frames: &[Vec<u8>]) -> Arc<[u8]> {
    use craft_media::avi::{AudioSpec, AudioTiming, AviWriter, MuxOptions, StreamSpec, WaveFormat};
    let mut spec = AudioSpec::pcm(RATE, 2, 0);
    spec.format =
        WaveFormat { format_tag: 0x55, channels: 2, sample_rate: RATE, avg_bytes_per_sec: 16_000, block_align: 1, bits_per_sample: 0, extra: vec![0; 12] };
    spec.timing = AudioTiming::Packets { samples_per_packet: 1152 };
    let mut w = AviWriter::new(Cursor::new(Vec::new()), vec![StreamSpec::Audio(spec)], MuxOptions::default()).unwrap();
    for f in frames {
        w.write_chunk(0, f, true).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

#[test]
fn failed_preroll_read_is_retried_not_cached_in_avi() {
    let frames = mp3_frames();
    check("avi", avi_mp3(&frames), &frames[TARGET - 1], MP3_REQUEST, |r| Box::new(crate::AviSource::open_reader("tone.avi", r).unwrap()));
}

const OPUS_PACKETS: usize = 80;
const OPUS_PKT_SAMPLES: i64 = 960;
const OPUS_TARGET: usize = 24;
const OPUS_BLOCKED: usize = 16;
const OPUS_START: i64 = OPUS_TARGET as i64 * OPUS_PKT_SAMPLES;
const OPUS_FRAMES: usize = 48_000;
const OPUS_WARM: i64 = 60;

fn opus_packets(n: usize) -> Vec<Vec<u8>> {
    let noise = filmcraft_testkit::cuts::noise(n * 120, 6);
    noise
        .chunks(120)
        .map(|c| {
            let mut p = vec![0xF8];
            p.extend(c.iter().map(|v| (v * 127.0 + 128.0) as u8));
            p
        })
        .collect()
}

fn opus_config() -> OpusConfig {
    OpusConfig { output_channels: 1, pre_skip: 0, input_sample_rate: RATE, output_gain: 0, channel_mapping_family: 0, channel_mapping: Vec::new() }
}

fn opus_mp4(pkts: &[Vec<u8>]) -> Arc<[u8]> {
    let mut w = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let entry = SampleEntry::audio(FourCc(*b"Opus"), CodecConfig::Opus(opus_config()), 1, f64::from(RATE), 16);
    let t = w.add_track(TrackConfig::new(entry, RATE)).unwrap();
    for p in pkts {
        w.write_sample(t, WriteSample { data: p, duration: OPUS_PKT_SAMPLES as u32, composition_offset: 0, is_sync: true }).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

fn opus_mkv(pkts: &[Vec<u8>]) -> Arc<[u8]> {
    let mut spec = TrackSpec::new(TrackKind::Audio, "A_OPUS");
    spec.codec_private = opus_config().opus_head();
    spec.audio = Some((f64::from(RATE), 1, None));
    spec.seek_pre_roll_ns = 80_000_000;
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).unwrap();
    for (k, p) in pkts.iter().enumerate() {
        w.write_frame(0, k as i64 * 20_000_000, true, p, None).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

fn ogg_page(out: &mut Vec<u8>, flags: u8, granule: i64, seq: u32, packets: &[&[u8]]) {
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&9u32.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(packets.len() as u8);
    out.extend(packets.iter().map(|p| p.len() as u8));
    for p in packets {
        out.extend_from_slice(p);
    }
    let sum = ogg_crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
}

fn opus_ogg(pkts: &[Vec<u8>]) -> Arc<[u8]> {
    let head = opus_config().opus_head();
    let mut f = Vec::new();
    ogg_page(&mut f, 0x02, 0, 0, &[&head]);
    ogg_page(&mut f, 0, 0, 1, &[b"OpusTags\0\0\0\0\0\0\0\0"]);
    let mut done = 0;
    for (seq, chunk) in (2u32..).zip(pkts.chunks(3)) {
        done += chunk.len();
        let refs: Vec<&[u8]> = chunk.iter().map(Vec::as_slice).collect();
        ogg_page(&mut f, if done == pkts.len() { 0x04 } else { 0 }, done as i64 * OPUS_PKT_SAMPLES, seq, &refs);
    }
    f.into()
}

/// Serves `data`, failing every read touching byte `at` while armed (unlike `FailOnce`, stays armed
/// for the whole request so retry amplification is observable).
struct PendingGate {
    data: Arc<[u8]>,
    at: u64,
    defer: bool,
    armed: AtomicBool,
    reads: AtomicUsize,
}

impl ByteReader for PendingGate {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if (offset..offset + buf.len() as u64).contains(&self.at) && self.armed.load(Ordering::SeqCst) {
            return Err(if self.defer { pending::would_block() } else { io::Error::other("read failed") });
        }
        let s = offset as usize;
        buf.copy_from_slice(self.data.get(s..s + buf.len()).ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

fn check_opus_preroll(container: &str, bytes: Arc<[u8]>, pkts: &[Vec<u8>], open: impl Fn(Arc<dyn ByteReader>) -> Box<dyn MediaSource>) {
    let blocked = &pkts[OPUS_BLOCKED];
    let at = bytes.windows(blocked.len()).position(|w| w == &blocked[..]).expect("the pre-roll packet is stored whole") as u64;
    let clean: Arc<dyn ByteReader> = Arc::new(PendingGate { data: bytes.clone(), at, defer: false, armed: AtomicBool::new(false), reads: AtomicUsize::new(0) });
    let clean_src = open(clean);
    let want = clean_src.audio(OPUS_START, OPUS_FRAMES, RATE).unwrap().channels;
    let want_after_warm = clean_src.audio((OPUS_WARM + 1) * OPUS_PKT_SAMPLES, OPUS_PKT_SAMPLES as usize, RATE).unwrap().channels;
    assert!(want.iter().flatten().any(|v| v.abs() > 1e-4), "{container}: clean Opus signal is silent");
    let _ = pending::take();

    // Deferred pre-roll read stops the request immediately instead of re-priming every packet.
    let reader = Arc::new(PendingGate { data: bytes.clone(), at, defer: true, armed: AtomicBool::new(false), reads: AtomicUsize::new(0) });
    let src = open(reader.clone());
    // Leave packet `OPUS_WARM + 1` uncached despite the 2-sample look-ahead in MP4 and MKV.
    src.audio(OPUS_WARM * OPUS_PKT_SAMPLES, OPUS_PKT_SAMPLES as usize - 2, RATE).unwrap();
    reader.armed.store(true, Ordering::SeqCst);
    reader.reads.store(0, Ordering::SeqCst);
    let first = src.audio(OPUS_START, OPUS_FRAMES, RATE);
    assert!(first.is_err(), "{container}: deferred pre-roll read must stop the request");
    assert!(pending::take(), "{container}: pending flag must be set");
    let reads = reader.reads.load(Ordering::SeqCst);
    assert!((1..=10).contains(&reads), "{container}: expected at most 10 reads before stopping on deferred pre-roll, got {reads}");
    reader.armed.store(false, Ordering::SeqCst);
    let after_warm = src.audio((OPUS_WARM + 1) * OPUS_PKT_SAMPLES, OPUS_PKT_SAMPLES as usize, RATE).unwrap().channels;
    assert!(!pending::take(), "{container}: unexpected pending flag after disarming");
    assert_eq!(differing(&after_warm, &want_after_warm), 0, "{container}: decoder position was not invalidated across reset");
    let recovered = src.audio(OPUS_START, OPUS_FRAMES, RATE).unwrap().channels;
    assert!(!pending::take(), "{container}: unexpected pending flag on retry");
    assert_eq!(differing(&recovered, &want), 0, "{container}: recovered samples differ from clean source");

    // Ordinary I/O error on pre-roll keeps concealment for this request without caching.
    let io_reader = Arc::new(PendingGate { data: bytes, at, defer: false, armed: AtomicBool::new(false), reads: AtomicUsize::new(0) });
    let io_src = open(io_reader.clone());
    io_reader.armed.store(true, Ordering::SeqCst);
    let concealed = io_src.audio(OPUS_START, 4 * OPUS_PKT_SAMPLES as usize, RATE);
    assert!(concealed.is_ok(), "{container}: ordinary I/O error on pre-roll should conceal");
    assert!(!pending::take(), "{container}: ordinary I/O error must not set pending");
    io_reader.armed.store(false, Ordering::SeqCst);
    let retried = io_src.audio(OPUS_START, OPUS_FRAMES, RATE).unwrap().channels;
    assert!(!pending::take(), "{container}: unexpected pending flag after I/O retry");
    assert_eq!(differing(&retried, &want), 0, "{container}: samples after I/O retry differ from clean source");
}

#[test]
fn deferred_opus_preroll_stops_request_and_recovers() {
    let pkts = opus_packets(OPUS_PACKETS);
    check_opus_preroll("mp4", opus_mp4(&pkts), &pkts, |r| Box::new(Mp4Source::open_reader("tone.mp4", r).unwrap()));
    check_opus_preroll("mkv", opus_mkv(&pkts), &pkts, |r| Box::new(MkvSource::open_reader("tone.mkv", r).unwrap()));
    check_opus_preroll("ogg", opus_ogg(&pkts), &pkts, |r| Box::new(OggSource::open_reader("tone.ogg", r).unwrap()));
}

#[test]
fn read_preroll_preserves_existing_pending_on_io_error() {
    let _ = pending::take();
    pending::mark();
    let r = crate::audio::read_preroll::<()>(|| Err(crate::CodecError::Container("io".into())));
    assert!(matches!(r, Ok(None)));
    assert!(pending::take());
}

/// A web probe tells a file that keeps loading from a stalled one by what the last deferral
/// reported, so a read made after an earlier deferral must not wipe that.
#[test]
fn read_preroll_keeps_what_the_last_deferral_reported() {
    let reported = || (pending::is_set(), pending::available_bytes(), pending::requested_chunk());
    let deferred = |available, chunk| crate::CodecError::Container(pending::would_block_with_request(available, chunk).to_string());
    let _ = deferred(42, 7);
    assert!(matches!(crate::audio::read_preroll(|| Ok(1)), Ok(Some(1))));
    assert_eq!(reported(), (true, Some(42), Some(7)), "a read that worked");
    assert!(matches!(crate::audio::read_preroll::<()>(|| Err(crate::CodecError::Container("io".into()))), Ok(None)));
    assert_eq!(reported(), (true, Some(42), Some(7)), "a read that failed");
    assert!(crate::audio::read_preroll::<()>(|| Err(deferred(50, 9))).is_err());
    assert_eq!(reported(), (true, Some(50), Some(9)), "a read deferred itself");
    assert!(pending::take());
}
