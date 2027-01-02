//! AVI media source (`filmcraft-avi` demux, GOP-aware video via [`crate::gop`]).
//!
//! Video: Motion JPEG (frames without their own Huffman tables get the standard ones), H.264 and
//! HEVC (Annex B byte streams, our decoders), and uncompressed RGB / YUV ([`RawFormat`]). A frame
//! slot with an empty chunk (a "drop frame") repeats the picture before it. MPEG-4 Part 2
//! (DivX / Xvid) and DV have no decoder yet: their streams are listed and report the codec. The
//! pixel aspect is the frame aspect ratio of the stream's OpenDML video properties header
//! (`vprp`), where the file has one; without it pixels are square.
//!
//! Audio: PCM (integer and float) straight from the chunks; MPEG audio (MP3, MP2) and AC-3 frames,
//! which AVI chunks need not follow, are found again across chunk boundaries
//! ([`craft_media::mpegts::frame_bytes`]) and decoded as packets. A chunk still loading stops that
//! scan until a later read; a chunk that cannot be read keeps its size, so later frames stay at
//! their bytes and, from the stream header's chunk time, at their original times.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use craft_media::avi::{AviFile, BitmapInfo, StreamKind, WaveFormat};
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_isobmff::{PcmConfig, SampleEntry};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource, VideoStreamInfo};
use filmcraft_time::{FrameRate, Tick};

use crate::audio::{PacketDecoder, decode_pcm};
use crate::gop::{GopCache, VideoSamples};
use crate::video::{RawFormat, RawVideoDecoder, VideoDecoder};
use crate::{CodecError, make_video_decoder};

pub fn sniff(b: &[u8]) -> bool {
    craft_media::avi::sniff(b)
}

#[derive(Clone, Debug, PartialEq)]
enum VCodec {
    Jpeg,
    H264,
    Hevc,
    Raw(RawFormat),
    /// No decoder: the codec's name.
    Unsupported(String),
}

fn fourcc_text(f: [u8; 4]) -> String {
    let t: String = f.iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect();
    t.trim_end_matches('?').to_string()
}

/// The decoder for a video stream and its label.
fn video_codec(b: &BitmapInfo) -> (VCodec, String) {
    if let Some(raw) = RawFormat::from_avi(b.compression, b.bit_count) {
        return (VCodec::Raw(raw), raw.label().into());
    }
    let mut f = b.compression;
    f.make_ascii_uppercase();
    match &f {
        b"MJPG" | b"AVRN" | b"LJPG" | b"JPGL" | b"DMB1" | b"JPEG" | b"MJPA" => (VCodec::Jpeg, "Motion JPEG".into()),
        b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => (VCodec::H264, "H.264".into()),
        b"HEVC" | b"H265" | b"HEV1" | b"HVC1" | b"X265" => (VCodec::Hevc, "HEVC".into()),
        b"DIVX" | b"DX50" | b"XVID" | b"FMP4" | b"MP4V" | b"M4S2" | b"3IV2" | b"DIV3" | b"MP43" | b"MP42" => {
            (VCodec::Unsupported("MPEG-4 Part 2 (DivX / Xvid)".into()), "MPEG-4 Part 2 (DivX / Xvid)".into())
        }
        b"DVSD" | b"DV25" | b"DV50" | b"DVHD" | b"DVSL" | b"CDVC" | b"DVCP" | b"DVPP" => (VCodec::Unsupported("DV".into()), "DV".into()),
        _ => {
            let name = fourcc_text(b.compression);
            (VCodec::Unsupported(format!("\"{name}\"")), name)
        }
    }
}

/// One picture of the video stream: its frame slot (in `scale / rate` units) and chunk.
#[derive(Clone, Copy, Debug)]
struct VFrame {
    pts: i64,
    chunk: usize,
    key: bool,
}

#[derive(Clone, Debug)]
enum ACodec {
    Pcm(PcmConfig),
    /// MPEG audio (layer 1-3) or AC-3 frames, found again across chunks.
    Framed {
        ts: craft_media::mpegts::Codec,
        layer: u8,
    },
    Unsupported(String),
}

fn audio_codec(w: &WaveFormat) -> (ACodec, String) {
    let pcm = |float: bool| {
        let bits = w.bits_per_sample;
        let cfg = PcmConfig { bits, float, big_endian: false, signed: bits > 8, channels: u32::from(w.channels.max(1)), sample_rate: f64::from(w.sample_rate) };
        (ACodec::Pcm(cfg), format!("PCM {bits}-bit{}", if float { " float" } else { "" }))
    };
    match w.format_tag {
        1 if matches!(w.bits_per_sample, 8 | 16 | 24 | 32) => pcm(false),
        3 if matches!(w.bits_per_sample, 32 | 64) => pcm(true),
        0x55 => (ACodec::Framed { ts: craft_media::mpegts::Codec::MpegAudio, layer: 3 }, "MP3".into()),
        0x50 => (ACodec::Framed { ts: craft_media::mpegts::Codec::MpegAudio, layer: 2 }, "MPEG Audio".into()),
        0x2000 => (ACodec::Framed { ts: craft_media::mpegts::Codec::Ac3, layer: 0 }, "AC-3".into()),
        tag => {
            let name = format!("audio format 0x{tag:04X}");
            (ACodec::Unsupported(name.clone()), name)
        }
    }
}

/// A slice of a chunk: (chunk, offset in it, length).
type Piece = (usize, usize, usize);

struct AudioState {
    decoder: Option<PacketDecoder>,
    packets: HashMap<usize, Arc<Vec<Vec<f32>>>>,
    order: Vec<usize>,
    last_decoded: Option<usize>,
    /// Bytes of the decoded packets held in `packets`.
    bytes: usize,
}

/// Packet table of a PCM stream, filled at open from the chunk sizes.
struct PcmIndex {
    pieces: Vec<Piece>,
    first: Vec<usize>,
    starts: Vec<i64>,
}

struct AviAudio {
    stream: usize,
    codec: ACodec,
    pcm: Option<PcmIndex>,
    /// Framed streams keep the scan so a chunk still loading at open can be added later.
    framed: Option<Mutex<FramedScan>>,
    /// `dwStart` in sample frames.
    delay: i64,
    state: Mutex<AudioState>,
}

impl AviAudio {
    fn starts(&self) -> Vec<i64> {
        if let Some(pcm) = &self.pcm {
            return pcm.starts.clone();
        }
        if let Some(framed) = &self.framed {
            let scan = framed.lock().unwrap_or_else(|e| e.into_inner());
            return scan.starts.iter().map(|&s| s.saturating_add(self.delay)).collect();
        }
        Vec::new()
    }

    fn packet_table(&self) -> (Vec<Piece>, Vec<usize>) {
        if let Some(pcm) = &self.pcm {
            return (pcm.pieces.clone(), pcm.first.clone());
        }
        if let Some(framed) = &self.framed {
            let scan = framed.lock().unwrap_or_else(|e| e.into_inner());
            return (scan.pieces.clone(), scan.first.clone());
        }
        (Vec::new(), Vec::new())
    }
}

pub struct AviSource {
    info: MediaInfo,
    bytes: crate::Src,
    file: AviFile,
    vstream: Option<usize>,
    vcodec: VCodec,
    /// Pictures in stored (decode) order.
    vframes: Vec<VFrame>,
    /// `vframes` indices in presentation order (H.264 with B-frames is stored in decode order),
    /// and their presentation times.
    vorder: Vec<usize>,
    vorder_pts: Vec<i64>,
    /// Frame slots of the video stream (where the last picture ends).
    vslots: i64,
    rate: FrameRate,
    bottom_up: bool,
    video: GopCache,
    audios: Vec<AviAudio>,
}

/// Whether an Annex B access unit holds an H.264 IDR or HEVC IRAP picture.
fn random_access(data: &[u8], hevc: bool) -> bool {
    filmcraft_bitstream::annexb_nals(data).iter().any(|n| match n.first() {
        Some(h) if hevc => (16..=23).contains(&((h >> 1) & 0x3F)),
        Some(h) => h & 0x1F == 5,
        None => false,
    })
}

/// The packets of a framed audio stream: every frame header found in the stream of chunks, and
/// the samples each frame decodes to. Bytes that start no frame are skipped (resynchronisation).
const MAX_FRAMED_AUDIO_SCAN_BYTES: u64 = 256 << 20;

fn avi_would_block(e: &craft_media::avi::Error) -> bool {
    matches!(e, craft_media::avi::Error::Io(err) if err.kind() == std::io::ErrorKind::WouldBlock)
}

/// Samples the stream header times one audio chunk as (`rate / scale` chunks a second).
fn chunk_samples(sample_rate: u32, scale: u32, rate: u32) -> i64 {
    if rate == 0 {
        return 0;
    }
    i64::try_from(i128::from(sample_rate).saturating_mul(i128::from(scale)) / i128::from(rate)).unwrap_or(0)
}

fn stream_duration(st: &craft_media::avi::Stream) -> Tick {
    if st.rate == 0 { Tick::ZERO } else { Tick::from_rational(i64::from(st.length), i64::from(st.scale), i64::from(st.rate)) }
}

/// Incremental scan of MPEG audio or AC-3 frames across an AVI stream's chunks.
///
/// A chunk still being fetched stops the scan without dropping later frames: the next audio
/// read continues from here. A chunk that cannot be read keeps its size as zeros, so frames
/// wholly in later readable chunks stay at their byte offsets, and the stream header's chunk
/// timing keeps those frames at their original times.
struct FramedScan {
    stream: usize,
    ts: craft_media::mpegts::Codec,
    at: Vec<usize>,
    sizes: Vec<usize>,
    total: usize,
    win: Vec<u8>,
    base: usize,
    next: usize,
    pos: usize,
    pieces: Vec<Piece>,
    first: Vec<usize>,
    starts: Vec<i64>,
    info: Option<craft_media::mpegts::FrameInfo>,
    clock: i64,
    missing: Vec<bool>,
    gap_accounted: usize,
    chunk_samples: i64,
    done: bool,
    over_budget: bool,
}

impl FramedScan {
    fn new(file: &AviFile, bytes: &crate::Src, s: usize, ts: craft_media::mpegts::Codec, sample_rate: u32) -> Self {
        let empty = Self {
            stream: s,
            ts: ts.clone(),
            at: Vec::new(),
            sizes: Vec::new(),
            total: 0,
            win: Vec::new(),
            base: 0,
            next: 0,
            pos: 0,
            pieces: Vec::new(),
            first: Vec::new(),
            starts: Vec::new(),
            info: None,
            clock: 0,
            missing: Vec::new(),
            gap_accounted: 0,
            chunk_samples: 0,
            done: true,
            over_budget: false,
        };
        let Some(st) = file.streams.get(s) else { return empty };
        // AVI indexes can reference the same physical chunk repeatedly. Keep header scanning bounded
        // by both the source itself and a practical absolute limit before issuing those repeated reads.
        let budget = bytes.0.len().saturating_mul(4).min(MAX_FRAMED_AUDIO_SCAN_BYTES);
        let mut at = Vec::with_capacity(st.chunks.len());
        let mut sizes = Vec::with_capacity(st.chunks.len());
        let mut total = 0usize;
        for c in &st.chunks {
            at.push(total);
            sizes.push(c.size as usize);
            total = total.saturating_add(c.size as usize);
            if total as u64 > budget {
                return Self { over_budget: true, ..empty };
            }
        }
        Self {
            stream: s,
            ts,
            missing: vec![false; st.chunks.len()],
            chunk_samples: chunk_samples(sample_rate, st.scale, st.rate),
            at,
            sizes,
            total,
            done: total == 0,
            over_budget: false,
            ..empty
        }
    }

    fn locate(&self, pos: usize) -> Option<(usize, usize)> {
        let k = self.at.partition_point(|&a| a <= pos).checked_sub(1)?;
        Some((k, pos - self.at.get(k)?))
    }

    fn account_gaps(&mut self, new_pos: usize) {
        while self.gap_accounted < self.missing.len() {
            let k = self.gap_accounted;
            let end = self.at.get(k).copied().unwrap_or(0).saturating_add(self.sizes.get(k).copied().unwrap_or(0));
            if new_pos < end {
                break;
            }
            if self.missing.get(k).copied().unwrap_or(false) {
                self.clock = self.clock.saturating_add(self.chunk_samples);
            }
            self.gap_accounted += 1;
        }
    }

    fn overlaps_missing(&self, from: usize, to: usize) -> bool {
        let Some((mut c, _)) = self.locate(from) else { return true };
        while c < self.sizes.len() {
            let start = self.at.get(c).copied().unwrap_or(0);
            if start >= to {
                break;
            }
            if self.missing.get(c).copied().unwrap_or(false) {
                return true;
            }
            c += 1;
        }
        false
    }

    fn header_matches(&self, here: &[u8]) -> bool {
        let Some(known) = self.info else { return true };
        craft_media::mpegts::frame_info(&self.ts, here).is_some_and(|f| f.sample_rate == known.sample_rate && f.channels == known.channels)
    }

    /// Fill the window, stopping at a chunk that is still loading. `Ok(false)` means pending.
    fn fill(&mut self, file: &AviFile, bytes: &crate::Src) -> crate::Result<bool> {
        while self.win.len() < (self.pos.saturating_sub(self.base)) + 4096 && self.next < self.sizes.len() {
            match file.read_chunk(bytes, self.stream, self.next) {
                Ok(data) => {
                    if let Some(m) = self.missing.get_mut(self.next) {
                        *m = false;
                    }
                    self.win.extend(data);
                    self.next += 1;
                }
                Err(e) if avi_would_block(&e) => return Ok(false),
                Err(_) => {
                    if let Some(m) = self.missing.get_mut(self.next) {
                        *m = true;
                    }
                    let n = self.sizes.get(self.next).copied().unwrap_or(0);
                    self.win.resize(self.win.len().saturating_add(n), 0);
                    self.next += 1;
                }
            }
        }
        Ok(true)
    }

    fn push_frame(&mut self, pos: usize, n: usize, samples: u32) {
        self.account_gaps(pos);
        self.first.push(self.pieces.len());
        let mut p = pos;
        let end = pos.saturating_add(n);
        while p < end {
            let Some((c, off)) = self.locate(p) else { break };
            let len = (self.sizes.get(c).copied().unwrap_or(0).saturating_sub(off)).min(end - p);
            if len == 0 {
                break;
            }
            self.pieces.push((c, off, len));
            p += len;
        }
        self.starts.push(self.clock);
        self.clock = self.clock.saturating_add(i64::from(samples));
    }

    /// Scan until the stream ends or a chunk is still loading. `Ok(false)` means pending.
    fn advance(&mut self, file: &AviFile, bytes: &crate::Src) -> crate::Result<bool> {
        if self.done || self.over_budget {
            self.done = true;
            return Ok(true);
        }
        while self.pos < self.total {
            let filled = self.fill(file, bytes)?;
            let Some(here) = self.win.get(self.pos.saturating_sub(self.base)..) else {
                if !filled || self.next < self.sizes.len() {
                    return Ok(false);
                }
                break;
            };
            if here.len() < 8 && self.next < self.sizes.len() {
                return Ok(false);
            }
            if !filled && here.len() < 8 {
                return Ok(false);
            }
            match craft_media::mpegts::frame_bytes(&self.ts, here) {
                Some(n) if !filled && here.len() < n => return Ok(false),
                Some(n) if n > 0 && self.pos + n <= self.total && !self.overlaps_missing(self.pos, self.pos + n) && self.header_matches(here) => {
                    let fi = craft_media::mpegts::frame_info(&self.ts, here);
                    if self.info.is_none() {
                        self.info = fi;
                        if let Some(f) = fi
                            && f.sample_rate > 0
                            && self.chunk_samples == 0
                        {
                            // Header gave no chunk time: one typical frame is the fallback gap.
                            self.chunk_samples = i64::from(f.samples);
                        }
                    }
                    let k = fi.map_or(0, |f| f.samples);
                    self.push_frame(self.pos, n, k);
                    self.pos += n;
                }
                _ if here.len() < 8 && self.next >= self.sizes.len() => break,
                _ => {
                    self.pos += 1;
                    self.account_gaps(self.pos);
                }
            }
            if self.pos.saturating_sub(self.base) > 1 << 16 && (self.pos.saturating_sub(self.base)) * 2 >= self.win.len() {
                let cut = self.pos.saturating_sub(self.base);
                self.win.drain(..cut.min(self.win.len()));
                self.base += cut;
            }
        }
        self.account_gaps(self.total);
        self.done = true;
        Ok(true)
    }
}

impl AviSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    /// Open from a random-access reader: the index now, frames and audio on demand.
    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let bytes = crate::Src(reader);
        let file = craft_media::avi::open(&bytes).map_err(|e| CodecError::Container(e.to_string()))?;
        // A video stream that declares frames but whose chunks a damaged file lost is still the
        // file's video when no other has pictures: its frames say so, rather than the file passing
        // for audio only.
        let video = |has: fn(&craft_media::avi::Stream) -> bool| file.streams.iter().position(|s| s.kind == StreamKind::Video && s.video.is_some() && has(s));
        let vstream = video(|s| !s.chunks.is_empty()).or_else(|| video(|s| s.length > 0));
        let pictures = vstream.and_then(|i| file.streams.get(i)).is_some_and(|s| !s.chunks.is_empty());
        let astreams: Vec<usize> = file
            .streams
            .iter()
            .enumerate()
            .filter(|(_, s)| s.kind == StreamKind::Audio && s.audio.is_some() && !s.chunks.is_empty())
            .map(|(i, _)| i)
            .take(filmcraft_media::MAX_AUDIO_STREAMS)
            .collect();
        if !pictures && astreams.is_empty() {
            return Err(CodecError::Unsupported("no playable streams".into()));
        }
        // video: frame slots, pictures and key frames
        let (mut vcodec, mut vframes, mut vslots, mut rate, mut bottom_up, mut video) =
            (VCodec::Unsupported(String::new()), Vec::new(), 0i64, FrameRate::new(25, 1), false, None);
        if let Some(vs) = vstream.and_then(|i| file.streams.get(i)) {
            let b = vs.video.clone().unwrap_or_default();
            let (codec, label) = video_codec(&b);
            rate = FrameRate::new(i64::from(vs.rate), i64::from(vs.scale));
            bottom_up = b.height > 0;
            let (w, h) = (b.width.unsigned_abs(), b.height.unsigned_abs());
            for (k, c) in vs.chunks.iter().enumerate() {
                if c.size == 0 {
                    continue;
                }
                let key = match &codec {
                    VCodec::H264 | VCodec::Hevc if !vs.keyframes_known => {
                        file.read_chunk(&bytes, vstream.unwrap_or(0), k).is_ok_and(|d| random_access(&d, codec == VCodec::Hevc))
                    }
                    VCodec::H264 | VCodec::Hevc => c.key,
                    _ => true,
                };
                vframes.push(VFrame { pts: i64::from(vs.start) + k as i64, chunk: k, key });
            }
            vslots = i64::from(vs.start) + vs.chunks.len() as i64;
            // AVI has no timestamps: H.264 with B-frames is stored in decode order, and the
            // presentation order comes from the pictures' order counts. A first look at the start
            // of the stream decides whether it reorders at all (reading every frame's header is the
            // cost of a reordering stream only).
            if codec == VCodec::H264
                && let Some(si) = vstream
            {
                // read one picture's head at a time: collecting them all would hold 8 KiB per indexed frame
                let heads = |n: usize| {
                    vframes.iter().take(n).map(|f| {
                        file.streams
                            .get(si)
                            .and_then(|s| s.chunks.get(f.chunk))
                            .and_then(|c| filmcraft_media::reader::read_range(&*bytes.0, c.offset, (c.size as usize).min(8 << 10)).ok())
                            .unwrap_or_default()
                    })
                };
                let reorders = |p: &[i64]| p.windows(2).any(|w| w[1] < w[0]);
                if crate::mxf::avc_presentation_order(heads(300)).is_some_and(|p| reorders(&p))
                    && let Some(ranks) = crate::mxf::avc_presentation_order(heads(vframes.len()))
                {
                    // the pictures keep the slots they occupy (empty drop-frame chunks between them
                    // stay), shown in their presentation order
                    let mut slots: Vec<i64> = vframes.iter().map(|f| f.pts).collect();
                    slots.sort_unstable();
                    for (f, r) in vframes.iter_mut().zip(ranks) {
                        if let Some(&p) = usize::try_from(r).ok().and_then(|r| slots.get(r)) {
                            f.pts = p;
                        }
                    }
                }
            }
            let secs = vslots as f64 / rate.as_f64().max(1e-9);
            // The rate the pictures play at: a writer that kept a fine time base (ffmpeg copying an
            // MP4's 1/600) fills the slots between pictures with empty chunks, every 20th slot
            // holding a picture at 30 fps. A regular spacing makes the rate; slots stay the units.
            let shown = if vframes.len() > 1 {
                let mut gaps: Vec<i64> = vframes.windows(2).map(|w| w[1].chunk as i64 - w[0].chunk as i64).filter(|g| *g > 0).take(1000).collect();
                gaps.sort_unstable();
                let gap = gaps.get(gaps.len() / 2).copied().unwrap_or(1).max(1);
                let regular = gaps.iter().filter(|g| **g == gap).count() * 10 >= gaps.len() * 9;
                if gap > 1 && regular { FrameRate::new(i64::from(vs.rate), i64::from(vs.scale).saturating_mul(gap)) } else { rate }
            } else {
                rate
            };
            let bitrate = (secs > 0.0).then(|| (vs.chunks.iter().map(|c| u64::from(c.size)).sum::<u64>() as f64 * 8.0 / secs) as u64);
            // Preserve pending reads so the media pool retries before caching square pixels.
            let par = vs.pixel_aspect_ratio(&bytes).map_err(|e| CodecError::Container(e.to_string()))?.unwrap_or((1, 1));
            video = Some(VideoStreamInfo {
                width: w,
                height: h,
                frame_rate: shown,
                par,
                codec: label,
                pixel_format: String::new(),
                color: crate::stream_color::resolve(w, h, &[]),
                has_alpha: false,
                bitrate,
                hdr: None,
                color_assumed: Some(crate::stream_color::assumed(&[])),
                dolby_vision: None,
                dolby_vision_switches: false,
            });
            vcodec = codec;
        }
        // audio: packets and their start positions
        let mut audios = Vec::new();
        let mut audio_streams = Vec::new();
        let mut framed_header_adur = Tick::ZERO;
        for &s in &astreams {
            let Some(st) = file.streams.get(s) else { continue };
            let mut w = st.audio.clone().unwrap_or_default();
            let (sample_rate, channels) = match filmcraft_media::bounded_audio_dimensions(w.sample_rate, u32::from(w.channels)) {
                Ok(dims) => dims,
                Err(e) => {
                    log::debug!("skipping audio stream {s}: {e:?}");
                    continue;
                }
            };
            w.sample_rate = sample_rate;
            w.channels = u16::try_from(channels).unwrap_or(u16::MAX);
            let (codec, label) = audio_codec(&w);
            let (mut sample_rate, mut channels) = (sample_rate, channels);
            let delay = (i128::from(st.start) * i128::from(st.scale) * i128::from(sample_rate) / i128::from(st.rate.max(1))) as i64;
            let (pcm, framed, header_adur) = match &codec {
                ACodec::Pcm(cfg) => {
                    let block = usize::from(w.block_align.max(1)).max((usize::from(cfg.bits).div_ceil(8)) * channels as usize);
                    let mut t = 0i64;
                    let mut starts = Vec::with_capacity(st.chunks.len());
                    for c in &st.chunks {
                        starts.push(t.saturating_add(delay));
                        t = t.saturating_add((c.size as usize / block) as i64);
                    }
                    let pieces: Vec<Piece> = st.chunks.iter().enumerate().map(|(k, c)| (k, 0, c.size as usize)).collect();
                    let first = (0..pieces.len()).collect();
                    (Some(PcmIndex { pieces, first, starts }), None, None)
                }
                ACodec::Framed { ts, .. } => {
                    let mut scan = FramedScan::new(&file, &bytes, s, ts.clone(), sample_rate);
                    // A pending chunk stops the scan: opening must not wait for every audio chunk.
                    let _ = scan.advance(&file, &bytes);
                    if let Some(i) = scan.info {
                        sample_rate = i.sample_rate.max(1);
                        channels = i.channels.max(1);
                    }
                    let header = (!scan.done).then(|| stream_duration(st));
                    (None, Some(Mutex::new(scan)), header)
                }
                ACodec::Unsupported(_) => (None, None, None),
            };
            let delay = (i128::from(st.start) * i128::from(st.scale) * i128::from(sample_rate) / i128::from(st.rate.max(1))) as i64;
            audio_streams.push(AudioStreamInfo {
                sample_rate,
                channels,
                codec: label,
                bits_per_sample: (w.bits_per_sample > 0).then_some(u32::from(w.bits_per_sample)),
            });
            let state = Mutex::new(AudioState { decoder: None, packets: HashMap::new(), order: Vec::new(), last_decoded: None, bytes: 0 });
            audios.push(AviAudio { stream: s, codec, pcm, framed, delay, state });
            if let Some(d) = header_adur {
                framed_header_adur = framed_header_adur.max(d);
            }
        }
        // the longer of the picture and the sound
        let vdur = if vslots > 0 { rate.tick_of(vslots) } else { Tick::ZERO };
        let adur = audios
            .iter()
            .zip(&audio_streams)
            .filter_map(|(a, i)| {
                let starts = a.starts();
                let last = starts.last()?;
                let tail = starts.len().checked_sub(2).and_then(|k| starts.get(k)).map_or(0, |p| last - p);
                Some(Tick::from_rational(last + tail, 1, i64::from(i.sample_rate)))
            })
            .max()
            .unwrap_or_default()
            .max(framed_header_adur);
        let info = MediaInfo {
            name: name.to_string(),
            kind: if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly },
            duration: vdur.max(adur),
            video,
            audio_streams,
            container: "AVI".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: Some(bytes.0.len()),
        };
        let mut vorder: Vec<usize> = (0..vframes.len()).collect();
        vorder.sort_by_key(|&i| vframes.get(i).map_or(0, |f| f.pts));
        let vorder_pts = vorder.iter().map(|&i| vframes.get(i).map_or(0, |f| f.pts)).collect();
        Ok(Self { info, bytes, file, vstream, vcodec, vframes, vorder, vorder_pts, vslots, rate, bottom_up, video: GopCache::new(None), audios })
    }

    fn read(&self, stream: usize, chunk: usize) -> crate::Result<Vec<u8>> {
        self.file.read_chunk(&self.bytes, stream, chunk).map_err(|e| CodecError::Container(e.to_string()))
    }

    /// Continue a framed scan until it finishes, a chunk is still loading, or `need` packets exist
    /// past `sample`.
    fn ensure_framed(&self, a: &AviAudio, sample: i64) -> crate::Result<()> {
        let Some(framed) = &a.framed else { return Ok(()) };
        let mut scan = framed.lock().unwrap_or_else(|e| e.into_inner());
        let need = sample.saturating_sub(a.delay);
        if scan.done || scan.clock > need {
            return Ok(());
        }
        if !scan.advance(&self.file, &self.bytes)? && scan.clock <= need {
            return Err(CodecError::Container("media data is still loading".into()));
        }
        Ok(())
    }

    /// The bytes of audio packet `k`.
    fn packet(&self, a: &AviAudio, k: usize) -> crate::Result<Vec<u8>> {
        let (pieces, first) = a.packet_table();
        let (from, to) = (
            first.get(k).copied().ok_or_else(|| CodecError::Container("audio packet out of range".into()))?,
            first.get(k + 1).copied().unwrap_or(pieces.len()),
        );
        let mut out = Vec::new();
        for &(c, off, len) in pieces.get(from..to).unwrap_or_default() {
            // only the piece: a packet that is a small part of one big chunk must not read the whole chunk
            let piece = self.file.read_chunk_range(&self.bytes, a.stream, c, off, len).map_err(|e| {
                if avi_would_block(&e) { CodecError::Container(e.to_string()) } else { CodecError::Container("audio chunk shorter than its index".into()) }
            })?;
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }

    fn audio_packet(&self, a: &AviAudio, st: &mut AudioState, ainfo: &AudioStreamInfo, i: usize) -> crate::Result<Arc<Vec<Vec<f32>>>> {
        if let Some(p) = st.packets.get(&i) {
            return Ok(p.clone());
        }
        let data = self.packet(a, i)?;
        // false when an ordinary I/O pre-roll read failed: the packet is concealed for this request
        // without caching, while a deferred web read stops the request immediately (#5014)
        let mut primed = true;
        let decoded = match &a.codec {
            ACodec::Pcm(cfg) => decode_pcm(&data, cfg),
            ACodec::Unsupported(name) => return Err(CodecError::Unsupported(name.clone())),
            ACodec::Framed { ts, layer } => {
                if st.decoder.is_none() {
                    st.decoder = Some(match ts {
                        craft_media::mpegts::Codec::Ac3 => PacketDecoder::ac3()?,
                        _ => PacketDecoder::mpeg_audio(*layer, ainfo.sample_rate)?,
                    });
                }
                let d = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
                // non-sequential access: reset and prime with the packet before (the bit reservoir)
                if st.last_decoded.is_none_or(|l| l + 1 != i) {
                    st.last_decoded = None;
                    d.reset();
                    if let Some(j) = i.checked_sub(1) {
                        match crate::audio::read_preroll(|| self.packet(a, j))? {
                            Some(prev) => {
                                if let Err(e) = d.decode(&prev, 0) {
                                    log::debug!("audio stream {}: priming packet {j} failed: {e:?}", a.stream);
                                }
                            }
                            None => {
                                log::debug!("audio stream {}: priming packet {j} unreadable", a.stream);
                                primed = false;
                            }
                        }
                    }
                }
                let start = a.starts().get(i).copied().unwrap_or(0).max(0) as u64;
                let r = d.decode(&data, start);
                st.last_decoded = primed.then_some(i);
                r.unwrap_or_default()
            }
        };
        let p = Arc::new(decoded);
        if primed {
            crate::audio::cache_packet(&mut st.packets, &mut st.order, &mut st.bytes, i, &p);
        }
        Ok(p)
    }
}

/// The video stream as a [`VideoSamples`] table.
struct AviVideo<'a> {
    src: &'a AviSource,
    stream: usize,
}

impl VideoSamples for AviVideo<'_> {
    fn count(&self) -> usize {
        self.src.vframes.len()
    }
    fn pts(&self, i: usize) -> i64 {
        self.src.vframes.get(i).map_or(0, |f| f.pts)
    }
    fn sync_before(&self, i: usize) -> usize {
        let i = i.min(self.src.vframes.len().saturating_sub(1));
        self.src.vframes.get(..=i).and_then(|f| f.iter().rposition(|f| f.key)).unwrap_or(0)
    }
    fn sample_at(&self, t: i64) -> Option<usize> {
        // the picture shown in slot `t`: the last one at or before it (empty chunks repeat it)
        if t >= self.src.vslots {
            return None;
        }
        let k = self.src.vorder_pts.partition_point(|&p| p <= t).checked_sub(1)?;
        self.src.vorder.get(k).copied()
    }
    fn read(&self, i: usize) -> crate::Result<Vec<u8>> {
        let f = self.src.vframes.get(i).ok_or_else(|| CodecError::Container("frame out of range".into()))?;
        self.src.read(self.stream, f.chunk)
    }
    fn make_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(make_video_decoder)
    }
    fn make_exact_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(crate::exact_video_decoder)
    }
}

impl AviVideo<'_> {
    /// The stream's decoder, with `registered` making the one that goes through the registered
    /// factories ([`make_video_decoder`], or [`crate::exact_video_decoder`] for exact pictures).
    fn decoder(&self, registered: fn(&SampleEntry) -> crate::Result<Box<dyn VideoDecoder>>) -> crate::Result<Box<dyn VideoDecoder>> {
        let v = self.src.info.video.as_ref().ok_or_else(|| CodecError::Unsupported("no video stream".into()))?;
        let (w, h) = (v.width.min(u32::from(u16::MAX)) as u16, v.height.min(u32::from(u16::MAX)) as u16);
        match &self.src.vcodec {
            VCodec::Jpeg => registered(&SampleEntry::jpeg(w, h)),
            VCodec::H264 => Ok(Box::new(crate::video::H264Decoder::annexb())),
            VCodec::Hevc => Ok(Box::new(crate::video::HevcDecoder::annexb())),
            VCodec::Raw(f) => Ok(Box::new(RawVideoDecoder::new(*f, v.width, v.height, self.src.bottom_up)?)),
            VCodec::Unsupported(name) => Err(CodecError::Unsupported(format!("no decoder for {name} video"))),
        }
    }
}

impl MediaSource for AviSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        let s = self.vstream.ok_or(MediaError::NoStream("video"))?;
        if self.vframes.is_empty() {
            return Err(MediaError::Decode("the video stream's frames are missing (a damaged file)".into()));
        }
        let t = req.time.max(Tick::ZERO);
        let slot = |t: Tick| self.rate.frame_at(t);
        let late = filmcraft_media::cancel::catch_up().map(|m| slot(t - m));
        Ok(self.video.frame_late(&AviVideo { src: self, stream: s }, slot(t), late)?)
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        self.audio_stream(0, start, frames, sample_rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let a = self.audios.get(stream).ok_or(MediaError::NoStream("audio"))?;
        let ainfo = self.info.audio_streams.get(stream).ok_or(MediaError::NoStream("audio"))?;
        if let ACodec::Unsupported(name) = &a.codec {
            return Err(MediaError::Unsupported(format!("{name} audio")));
        }
        let ch = ainfo.channels.max(1) as usize;
        let source_frames = filmcraft_media::resample_source_frames(frames, ainfo.sample_rate, sample_rate)?;
        let need = source_frames.checked_add(2).ok_or_else(|| MediaError::Decode("audio source window overflows".into()))?;
        filmcraft_media::validate_audio_buffer_shape(ch, need)?;
        filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
        let ratio = f64::from(ainfo.sample_rate) / f64::from(sample_rate);
        let s0 = (start as f64 * ratio).floor() as i64;
        let need_i64 = i64::try_from(need).unwrap_or(i64::MAX);
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need]; ch];
        self.ensure_framed(a, s0.saturating_add(need_i64))?;
        let starts = a.starts();
        let mut st = a.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = starts.partition_point(|&x| x <= s0).saturating_sub(1);
        while let Some(&pk_start) = starts.get(i) {
            if pk_start >= s0.saturating_add(need_i64) {
                break;
            }
            let pk = self.audio_packet(a, &mut st, ainfo, i)?;
            for (c, dst) in src.iter_mut().enumerate() {
                let Some(chan) = pk.get(c.min(pk.len().saturating_sub(1))) else { continue };
                for (k, v) in chan.iter().enumerate() {
                    let pos = pk_start + k as i64 - s0;
                    if let Some(d) = usize::try_from(pos).ok().and_then(|p| dst.get_mut(p)) {
                        *d = *v;
                    }
                }
            }
            i += 1;
        }
        drop(st);
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        filmcraft_media::resample_window_into(&src, s0, ainfo.sample_rate, start, sample_rate, &mut out.channels);
        Ok(out)
    }
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(&bytes) {
        return None;
    }
    Some(AviSource::open(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// [`filmcraft_media::ReaderOpener`] for AVI.
pub fn reader_opener(name: &str, head: &[u8], reader: &filmcraft_media::SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(head) {
        return None;
    }
    Some(AviSource::open_reader(name, reader.clone()).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    pub(super) fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
        if data.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    pub(super) fn list(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut d = kind.to_vec();
        d.extend_from_slice(body);
        chunk(b"LIST", &d)
    }

    /// An audio-only AVI of 32-bit float mono samples at 48 kHz in blocks of 1000 frames.
    fn float_avi(samples: &[f32]) -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[12..16].copy_from_slice(&0x10u32.to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        let mut strh = vec![0u8; 56];
        strh[..4].copy_from_slice(b"auds");
        strh[20..24].copy_from_slice(&4u32.to_le_bytes());
        strh[24..28].copy_from_slice(&192_000u32.to_le_bytes());
        strh[32..36].copy_from_slice(&(samples.len() as u32).to_le_bytes());
        strh[44..48].copy_from_slice(&4u32.to_le_bytes());
        let mut strf = vec![0u8; 18];
        strf[..2].copy_from_slice(&3u16.to_le_bytes());
        strf[2..4].copy_from_slice(&1u16.to_le_bytes());
        strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        strf[8..12].copy_from_slice(&192_000u32.to_le_bytes());
        strf[12..14].copy_from_slice(&4u16.to_le_bytes());
        strf[14..16].copy_from_slice(&32u16.to_le_bytes());
        let mut strl = chunk(b"strh", &strh);
        strl.extend(chunk(b"strf", &strf));
        let mut hdrl = chunk(b"avih", &avih);
        hdrl.extend(list(b"strl", &strl));
        let mut movi = Vec::new();
        let mut index = Vec::new();
        for block in samples.chunks(1000) {
            let data: Vec<u8> = block.iter().flat_map(|v| v.to_le_bytes()).collect();
            index.extend_from_slice(b"00wb");
            index.extend_from_slice(&0x10u32.to_le_bytes());
            index.extend_from_slice(&(movi.len() as u32 + 4).to_le_bytes());
            index.extend_from_slice(&(data.len() as u32).to_le_bytes());
            movi.extend(chunk(b"00wb", &data));
        }
        let mut riff = b"AVI ".to_vec();
        riff.extend(list(b"hdrl", &hdrl));
        riff.extend(list(b"movi", &movi));
        riff.extend(chunk(b"idx1", &index));
        chunk(b"RIFF", &riff)
    }

    /// Resampled audio must not depend on where a read starts (#4673).
    #[test]
    fn resampled_audio_does_not_depend_on_the_read_cuts() {
        let bytes = float_avi(&filmcraft_testkit::cuts::signs(filmcraft_testkit::cuts::SOURCE_SAMPLES, 5));
        let src = AviSource::open("cuts.avi", bytes.into()).unwrap();
        filmcraft_testkit::cuts::assert_cut_independent("AVI float 48 kHz at 1999 Hz", 1_000, filmcraft_testkit::cuts::FRAMES, |s, n| {
            src.audio(s, n, filmcraft_testkit::cuts::RATE).unwrap().channels
        });
    }
}

#[cfg(test)]
mod aspect_tests {
    use super::cut_tests::{chunk, list};
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A one-frame 720 x 480 Motion JPEG AVI whose video properties header declares a 4:3 frame,
    /// with `before` padding chunks ahead of its `hdrl` list and `reserved` bytes of padding in
    /// `hdrl` ahead of the stream's `strl` list. Also gives the offset of the header's frame aspect.
    fn avi_4x3(before: usize, reserved: usize) -> (Vec<u8>, u64) {
        video_avi(before, reserved, false, Some(0x0004_0003))
    }

    fn video_avi(before: usize, reserved: usize, empty_first: bool, aspect: Option<u32>) -> (Vec<u8>, u64) {
        let le = |v: &mut [u8], at: usize, x: u32| v[at..at + 4].copy_from_slice(&x.to_le_bytes());
        let mut avih = vec![0u8; 56];
        le(&mut avih, 0, 33_367);
        le(&mut avih, 12, 0x10);
        le(&mut avih, 24, if empty_first { 2 } else { 1 });
        le(&mut avih, 32, 720);
        le(&mut avih, 36, 480);
        let mut strh = vec![0u8; 56];
        strh[..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"MJPG");
        le(&mut strh, 20, 1001);
        le(&mut strh, 24, 30_000);
        le(&mut strh, 32, 1);
        let mut strf = vec![0u8; 40];
        le(&mut strf, 0, 40);
        le(&mut strf, 4, 720);
        le(&mut strf, 8, 480);
        strf[12..14].copy_from_slice(&1u16.to_le_bytes());
        strf[14..16].copy_from_slice(&24u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"MJPG");
        // OpenDML VideoPropHeader with one field description
        let mut vprp = vec![0u8; 68];
        le(&mut vprp, 8, 30);
        le(&mut vprp, 12, 720);
        le(&mut vprp, 16, 525);
        le(&mut vprp, 20, aspect.unwrap_or_default());
        le(&mut vprp, 24, 720);
        le(&mut vprp, 28, 480);
        le(&mut vprp, 32, 1);
        let mut strl = chunk(b"strh", &strh);
        strl.extend(chunk(b"strf", &strf));
        let vprp_in_strl = strl.len() + 8;

        let mut hdrl = chunk(b"avih", &avih);
        if reserved > 0 {
            hdrl.extend(chunk(b"JUNK", &vec![0; reserved]));
        }
        if empty_first {
            // A declared video stream with a different display aspect but no pictures.
            let mut empty = strl.clone();
            let mut wide = vprp.clone();
            le(&mut wide, 20, 0x0010_0009);
            empty.extend(chunk(b"vprp", &wide));
            hdrl.extend(list(b"strl", &empty));
        }
        if aspect.is_some() {
            strl.extend(chunk(b"vprp", &vprp));
        }
        let strl_in_hdrl = hdrl.len() + 12;
        hdrl.extend(list(b"strl", &strl));
        // the picture is not decoded to open the file
        let picture = if empty_first { b"01dc" } else { b"00dc" };
        let movi = chunk(picture, &[0xff, 0xd8, 0xff, 0xd9]);
        let mut index = picture.to_vec();
        index.extend_from_slice(&0x10u32.to_le_bytes());
        index.extend_from_slice(&4u32.to_le_bytes());
        index.extend_from_slice(&4u32.to_le_bytes());
        let mut riff = b"AVI ".to_vec();
        for _ in 0..before {
            riff.extend(chunk(b"JUNK", &[0; 4]));
        }
        let hdrl_in_file = 8 + riff.len() + 12;
        riff.extend(list(b"hdrl", &hdrl));
        riff.extend(list(b"movi", &movi));
        riff.extend(chunk(b"idx1", &index));
        (chunk(b"RIFF", &riff), (hdrl_in_file + strl_in_hdrl + vprp_in_strl + 20) as u64)
    }

    fn par(src: &AviSource) -> (u32, u32) {
        src.info().video.as_ref().unwrap().par
    }

    /// The video properties header is found wherever the demuxer finds the stream: past more
    /// chunks ahead of `hdrl` than a short walk looks at, and past index space reserved in `hdrl`
    /// beyond the first MiB (#5708).
    #[test]
    fn pixel_aspect_is_read_wherever_the_demuxer_finds_the_stream() {
        for (before, reserved) in [(0, 0), (20, 0), (0, (1 << 20) + 4096)] {
            let (avi, _) = avi_4x3(before, reserved);
            let src = AviSource::open("aspect.avi", avi.into()).unwrap();
            assert_eq!(par(&src), (8, 9), "{before} chunks ahead of hdrl, {reserved} bytes reserved in it");
        }
    }

    #[test]
    fn pixel_aspect_belongs_to_the_stream_with_pictures() {
        for (aspect, expected) in [(Some(0x0004_0003), (8, 9)), (None, (1, 1)), (Some(0x0004_0000), (1, 1)), (Some(3), (1, 1))] {
            let (avi, _) = video_avi(0, 0, true, aspect);
            let src = AviSource::open("streams.avi", avi.into()).unwrap();
            assert_eq!(par(&src), expected, "second stream aspect {aspect:?}");
        }
    }

    /// Defers the first read that covers byte `at`, as a web file whose bytes are still being
    /// fetched.
    struct Fetching {
        bytes: Arc<[u8]>,
        at: u64,
        fetched: AtomicBool,
    }

    impl filmcraft_media::reader::ByteReader for Fetching {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if (offset..offset + buf.len() as u64).contains(&self.at) && !self.fetched.swap(true, Ordering::Relaxed) {
                return Err(filmcraft_media::pending::would_block());
            }
            filmcraft_media::reader::MemReader(self.bytes.clone()).read_at(offset, buf)
        }
    }

    /// A video properties header still being fetched fails the open, which the media pool retries
    /// once the bytes are there, instead of opening with square pixels that the pool keeps.
    #[test]
    fn pixel_aspect_waits_for_a_header_being_fetched() {
        let (avi, at) = avi_4x3(0, 0);
        let reader = Arc::new(Fetching { bytes: avi.into(), at, fetched: AtomicBool::new(false) });
        let _ = filmcraft_media::pending::take();
        assert!(AviSource::open_reader("aspect.avi", reader.clone()).is_err(), "opened while its video properties were being fetched");
        assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
        let src = AviSource::open_reader("aspect.avi", reader).unwrap();
        assert_eq!(par(&src), (8, 9));
    }
}
