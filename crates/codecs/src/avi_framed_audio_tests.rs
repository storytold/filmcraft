//! MP3, MP2 and AC-3 in AVI: frames found again when a chunk is still loading or cannot be read
//! (#7075).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_media::reader::{ByteReader, MemReader};
use filmcraft_media::{MediaSource, pending};

use crate::avi::AviSource;
use crate::tests::fixture_path;

const RATE: u32 = 48_000;
const KEEP_AT_OPEN: usize = 10;
const HOLE: usize = 20;

/// Serves the file, except audio chunks from `from` until `ready` is set (`WouldBlock`) or
/// forever (`refuse`). Header and index stay readable so the file can open.
struct ChunkGate {
    bytes: Arc<[u8]>,
    ranges: Vec<(u64, u64)>,
    ready: AtomicBool,
    refuse: bool,
}

impl ChunkGate {
    fn pending_after(bytes: Arc<[u8]>, ranges: Vec<(u64, u64)>) -> Self {
        Self { bytes, ranges, ready: AtomicBool::new(false), refuse: false }
    }

    fn refuse(bytes: Arc<[u8]>, ranges: Vec<(u64, u64)>) -> Self {
        Self { bytes, ranges, ready: AtomicBool::new(false), refuse: true }
    }

    fn load(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }
}

impl ByteReader for ChunkGate {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let end = offset.saturating_add(buf.len() as u64);
        let blocked = self.ranges.iter().any(|&(a, b)| offset < b && end > a);
        if blocked && (self.refuse || !self.ready.load(Ordering::SeqCst)) {
            return Err(if self.refuse { std::io::Error::other("audio chunk unreadable") } else { pending::would_block() });
        }
        MemReader(self.bytes.clone()).read_at(offset, buf)
    }
}

fn avi(name: &str, codec: &str, extra: &[&str]) -> Option<Arc<[u8]>> {
    let mut args = vec!["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2", "-c:a", codec];
    args.extend_from_slice(extra);
    args.extend(["-f", "avi"]);
    let path = fixture_path(name, &args)?;
    Some(std::fs::read(&path).ok()?.into())
}

fn audio_chunk_ranges(bytes: &Arc<[u8]>) -> Vec<(u64, u64)> {
    let file = craft_media::avi::open(bytes.as_ref()).expect("avi index");
    let stream = file.streams.iter().find(|s| s.kind == craft_media::avi::StreamKind::Audio).expect("audio");
    stream.chunks.iter().map(|c| (c.offset, c.offset + u64::from(c.size))).collect()
}

fn stream_rate(src: &dyn MediaSource) -> u32 {
    src.info().audio_streams.first().map(|a| a.sample_rate).unwrap_or(RATE)
}

fn decode_all(src: &dyn MediaSource) -> Vec<f32> {
    let rate = stream_rate(src);
    let n = src.info().duration.to_units_floor(rate as i64).max(0) as usize;
    let mut out = Vec::new();
    let mut at = 0i64;
    while (at as usize) < n {
        let want = (n - at as usize).min(4_800);
        let _ = pending::take();
        match src.audio(at, want, rate) {
            Ok(buf) => {
                out.extend_from_slice(&buf.channels[0]);
                at += want as i64;
            }
            Err(_) if pending::take() => continue,
            Err(e) => panic!("audio at {at}: {e}"),
        }
    }
    out
}

fn matching_frames(got: &[f32], whole: &[f32], samples: usize) -> usize {
    let n = got.len().min(whole.len()) / samples;
    (0..n)
        .filter(|&k| {
            let a = k * samples;
            got[a..a + samples].iter().zip(&whole[a..a + samples]).all(|(x, y)| (x - y).abs() < 1e-4)
        })
        .count()
}

fn open_whole(bytes: Arc<[u8]>) -> AviSource {
    AviSource::open("whole.avi", bytes).expect("open whole")
}

#[test]
fn later_mp3_chunks_still_loading_at_open_play_once_they_arrive() {
    let Some(bytes) = avi("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"]) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    assert!(ranges.len() > KEEP_AT_OPEN + 5, "need later chunks, got {}", ranges.len());
    let whole = open_whole(bytes.clone());
    let whole_pcm = decode_all(&whole);
    let gate = Arc::new(ChunkGate::pending_after(bytes, ranges[KEEP_AT_OPEN..].to_vec()));
    let _ = pending::take();
    let src = AviSource::open_reader("loading.avi", gate.clone()).expect("open while later chunks load");
    let _ = pending::take();
    let loaded_later = {
        gate.load();
        decode_all(&src)
    };
    let frames = matching_frames(&loaded_later, &whole_pcm, 1152);
    let expect = whole_pcm.len() / 1152;
    assert_eq!(frames, expect, "frames that match the whole file after the rest loaded: {frames} of {expect}");
    let secs = src.info().duration.seconds();
    let whole_secs = whole.info().duration.seconds();
    assert!((secs - whole_secs).abs() < 0.05, "length {secs} vs whole {whole_secs}");
}

#[test]
fn opening_does_not_need_every_mp3_chunk() {
    let Some(bytes) = avi("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"]) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    let gate = Arc::new(ChunkGate::pending_after(bytes, ranges[KEEP_AT_OPEN..].to_vec()));
    let src = AviSource::open_reader("loading.avi", gate.clone()).expect("open without later chunks");
    let _ = pending::take();
    let _ = pending::take();
    let start = src.audio(0, 1_152, RATE).expect("the first frames play while later chunks are still loading").channels[0].clone();
    assert!(start.iter().any(|s| s.abs() > 0.01), "the first frames play while later chunks are still loading");
    assert!((src.info().duration.seconds() - 2.0).abs() < 0.1, "length while loading: {}", src.info().duration.seconds());
}

fn unreadable_chunk_keeps_later_frames(name: &str, codec: &str, extra: &[&str], samples: usize) {
    let Some(bytes) = avi(name, codec, extra) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    assert!(ranges.len() > HOLE + 2, "{name}: need a chunk after {HOLE}");
    let whole = open_whole(bytes.clone());
    let whole_pcm = decode_all(&whole);
    let gate = Arc::new(ChunkGate::refuse(bytes, vec![ranges[HOLE]]));
    let src = AviSource::open_reader("hole.avi", gate).expect("open with one unreadable chunk");
    let got = decode_all(&src);
    let n = whole_pcm.len().min(got.len()) / samples;
    let mut bad = Vec::new();
    for k in 0..n {
        // The hole and a few frames after it: a frame that ran into the hole, and MP3's bit
        // reservoir, which needs the packets before the one being decoded.
        if k + 1 >= HOLE && k <= HOLE + 8 {
            continue;
        }
        let a = k * samples;
        let ok = got[a..a + samples].iter().zip(&whole_pcm[a..a + samples]).all(|(x, y)| (x - y).abs() < 1e-3);
        if !ok {
            bad.push(k);
        }
    }
    assert!(bad.is_empty(), "{name}: frames that should match the whole file differ: {bad:?} of {n}");
}

#[test]
fn unreadable_chunk_in_fixed_size_mp3_keeps_the_other_frames() {
    unreadable_chunk_keeps_later_frames("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"], 1152);
}

#[test]
fn unreadable_chunk_in_padded_mp3_keeps_the_other_frames() {
    unreadable_chunk_keeps_later_frames("avi_framed_mp3_cbr44.avi", "libmp3lame", &["-b:a", "128k", "-ar", "44100"], 1152);
}

#[test]
fn unreadable_chunk_in_vbr_mp3_keeps_the_other_frames() {
    unreadable_chunk_keeps_later_frames("avi_framed_mp3_vbr.avi", "libmp3lame", &["-q:a", "4"], 1152);
}

#[test]
fn unreadable_chunk_in_ac3_keeps_the_other_frames() {
    unreadable_chunk_keeps_later_frames("avi_framed_ac3.avi", "ac3", &["-b:a", "192k"], 1536);
}

#[test]
fn unreadable_chunk_in_mp2_keeps_the_other_frames() {
    unreadable_chunk_keeps_later_frames("avi_framed_mp2.avi", "mp2", &["-b:a", "192k"], 1152);
}

#[test]
fn last_unreadable_mp3_chunk_keeps_the_earlier_frames() {
    let Some(bytes) = avi("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"]) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    let last = ranges.len().saturating_sub(1);
    assert!(last > 2, "need a last chunk");
    let whole = open_whole(bytes.clone());
    let whole_pcm = decode_all(&whole);
    let src = AviSource::open_reader("hole.avi", Arc::new(ChunkGate::refuse(bytes, vec![ranges[last]]))).expect("open");
    let got = decode_all(&src);
    let samples = 1152;
    let n = whole_pcm.len().min(got.len()) / samples;
    let matched = matching_frames(&got[..n.saturating_sub(1) * samples], &whole_pcm, samples);
    assert_eq!(matched, n.saturating_sub(1), "frames before a missing last chunk: {matched} of {}", n.saturating_sub(1));
}

#[test]
fn consecutive_unreadable_mp3_chunks_keep_the_other_frames() {
    let Some(bytes) = avi("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"]) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    assert!(ranges.len() > HOLE + 4, "need chunks after the hole");
    let whole = open_whole(bytes.clone());
    let whole_pcm = decode_all(&whole);
    let src = AviSource::open_reader("holes.avi", Arc::new(ChunkGate::refuse(bytes, vec![ranges[HOLE], ranges[HOLE + 1]]))).expect("open");
    let got = decode_all(&src);
    let samples = 1152;
    let n = whole_pcm.len().min(got.len()) / samples;
    let mut bad = Vec::new();
    for k in 0..n {
        if k + 1 >= HOLE && k <= HOLE + 10 {
            continue;
        }
        let a = k * samples;
        let ok = got[a..a + samples].iter().zip(&whole_pcm[a..a + samples]).all(|(x, y)| (x - y).abs() < 1e-3);
        if !ok {
            bad.push(k);
        }
    }
    assert!(bad.is_empty(), "frames that should match after two missing chunks: {bad:?} of {n}");
}

#[test]
fn first_unreadable_mp3_chunk_still_finds_later_frames() {
    let Some(bytes) = avi("avi_framed_mp3_cbr48.avi", "libmp3lame", &["-b:a", "128k"]) else { return };
    let ranges = audio_chunk_ranges(&bytes);
    let whole = open_whole(bytes.clone());
    let whole_pcm = decode_all(&whole);
    let src = AviSource::open_reader("hole.avi", Arc::new(ChunkGate::refuse(bytes, vec![ranges[0]]))).expect("open");
    assert_eq!(src.info().audio_streams[0].sample_rate, 48_000);
    let got = decode_all(&src);
    let samples = 1152;
    let n = whole_pcm.len().min(got.len()) / samples;
    let matched = (9..n)
        .filter(|&k| {
            let a = k * samples;
            got[a..a + samples].iter().zip(&whole_pcm[a..a + samples]).all(|(x, y)| (x - y).abs() < 1e-3)
        })
        .count();
    assert!(matched + 9 == n, "later frames after a missing first chunk: {matched} of {}", n.saturating_sub(9));
}
