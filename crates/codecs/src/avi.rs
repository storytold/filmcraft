//! AVI media source (`filmcraft-avi` demux, GOP-aware video via [`crate::gop`]).
//!
//! Video: Motion JPEG (frames without their own Huffman tables get the standard ones), H.264 and
//! HEVC (Annex B byte streams, our decoders), and uncompressed RGB / YUV ([`RawFormat`]). A frame
//! slot with an empty chunk (a "drop frame") repeats the picture before it. MPEG-4 Part 2
//! (DivX / Xvid) and DV have no decoder yet: their streams are listed and report the codec. The
//! pixel aspect is the frame aspect ratio of the stream's OpenDML video properties header
//! (`vprp`), where the file has one; without it pixels are square.
//!
//! Audio: the codec craft-media names for the format tag ([`craft_media::avi::Stream::codec_params`]).
//! PCM (integer and float) straight from the chunks; MPEG audio (MP3, MP2) and AC-3 frames,
//! which AVI chunks need not follow, are found again across chunk boundaries
//! ([`craft_media::mpegts::frame_bytes`]) and decoded as packets; AAC raw, an access unit a chunk
//! (configured by the AudioSpecificConfig after the format header), or in ADTS frames, one a chunk
//! or found again like MPEG audio's when the chunks hold them otherwise. Raw AAC that may hold
//! several access units a chunk is refused: only their bitstream says where each one ends.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use craft_audio::aac::AdtsHeader;
use craft_media::avi::{AviFile, BitmapInfo, Stream, StreamKind, WaveFormat};
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_isobmff::{PcmConfig, SampleEntry};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource, VideoStreamInfo};
use filmcraft_time::{FrameRate, Tick};

use crate::audio::{FixedFrames, PacketDecoder, adts_split, decode_pcm};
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

/// Appends the `len` bytes at `from` in chunk `k` of stream `s` to `stream`, the chunks read at open
/// ([`crate::audio::read_preroll`]) as the one stream they hold. A chunk that can't be read stands in as zeros,
/// which start no frame, so every byte after it keeps its place. Whether it was read.
fn extend_at_open(stream: &mut Vec<u8>, file: &AviFile, bytes: &crate::Src, s: usize, (k, from, len): Piece) -> crate::Result<bool> {
    let read = crate::audio::read_preroll(|| file.read_chunk_range(bytes, s, k, from, len).map_err(|e| CodecError::Container(e.to_string())))?;
    let ok = read.is_some();
    stream.extend(read.unwrap_or_else(|| vec![0; len]));
    Ok(ok)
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
    /// AAC: raw access units, decoded with `asc`, one a chunk, or ADTS frames, which name their
    /// configuration themselves (`asc` is the first one's), one a chunk or, with `scan`, found
    /// wherever they lie in the chunks ([`split_frames`]) with that much of [`scan_budget`] left. Each
    /// unit decodes to `frame` samples at `rate`, the output rate (twice the core's for HE-AAC);
    /// `channels` is what `asc` decodes to.
    Aac {
        asc: Vec<u8>,
        adts: bool,
        scan: Option<u64>,
        rate: u32,
        channels: u32,
        frame: i64,
    },
    Unsupported(String),
}

impl ACodec {
    /// The decoder for the packets of a framed or AAC stream that plays at `rate`.
    fn decoder(&self, rate: u32) -> crate::Result<PacketDecoder> {
        match self {
            ACodec::Framed { ts: craft_media::mpegts::Codec::Ac3, .. } => PacketDecoder::ac3(),
            ACodec::Framed { layer, .. } => PacketDecoder::mpeg_audio(*layer, rate),
            ACodec::Aac { asc, .. } => PacketDecoder::aac(asc, rate),
            ACodec::Pcm(_) | ACodec::Unsupported(_) => Err(CodecError::Decode("no audio decoder".into())),
        }
    }

    /// Decode packet `data`, which starts at sample `ts`.
    fn decode(&self, d: &mut PacketDecoder, data: &[u8], ts: u64) -> crate::Result<Vec<Vec<f32>>> {
        match self {
            ACodec::Aac { adts: true, .. } => d.decode_adts(data, ts),
            _ => d.decode(data, ts),
        }
    }
}

/// The decoder for audio stream `s`, whose format header (with its rate and channels bounded) is
/// `w`, and its label.
fn audio_codec(file: &AviFile, bytes: &crate::Src, s: usize, st: &Stream, w: &WaveFormat) -> crate::Result<(ACodec, String)> {
    use craft_media::CodecId as Id;
    let p = st.codec_params();
    Ok(match (p.codec, p.pcm) {
        (Id::Pcm, Some(f)) if matches!((f.float, f.bits), (false, 8 | 16 | 24 | 32) | (true, 32 | 64)) => {
            let cfg = PcmConfig {
                bits: f.bits,
                float: f.float,
                big_endian: f.big_endian,
                signed: f.signed,
                channels: u32::from(w.channels.max(1)),
                sample_rate: f64::from(w.sample_rate),
            };
            (ACodec::Pcm(cfg), format!("PCM {}-bit{}", f.bits, if f.float { " float" } else { "" }))
        }
        (Id::Mp3, _) => (ACodec::Framed { ts: craft_media::mpegts::Codec::MpegAudio, layer: 3 }, "MP3".into()),
        (Id::Mp2, _) => (ACodec::Framed { ts: craft_media::mpegts::Codec::MpegAudio, layer: 2 }, "MPEG Audio".into()),
        (Id::Ac3, _) => (ACodec::Framed { ts: craft_media::mpegts::Codec::Ac3, layer: 0 }, "AC-3".into()),
        (Id::Aac, _) => aac_codec(file, bytes, s, st, &p.extradata, w)?,
        _ => unsupported(format!("audio format 0x{:04X}", w.format_tag)),
    })
}

/// A stream listed as `name`, whose reads are refused.
fn unsupported(name: String) -> (ACodec, String) {
    (ACodec::Unsupported(name.clone()), name)
}

/// An ADTS stream whose frames can't all be found at open: refused, not played short.
fn past_scan() -> (ACodec, String) {
    unsupported("AAC (unsupported: frames past the scan limit)".into())
}

/// An ADTS stream with frames of several raw data blocks. The decoder takes one a packet, so such a
/// frame would play silent: refused, not played with gaps.
fn several_blocks() -> (ACodec, String) {
    unsupported("AAC (unsupported: several raw data blocks a frame)".into())
}

/// Bytes of an ADTS header with its CRC.
const ADTS_HEADER_MAX: usize = 9;

/// The ADTS header `b` starts with. The parser is given no more than a header: its cost grows with
/// the zeros at the end of what it is given.
fn adts_header(b: &[u8]) -> Option<AdtsHeader> {
    AdtsHeader::parse(b.get(..ADTS_HEADER_MAX).unwrap_or(b)).ok()
}

/// What a chunk counts for in [`scan_budget`] before its header is read: that header, and what is
/// kept of the chunk while frames are looked for. At most four times the bytes an indexed chunk with
/// a frame in it takes in its file, so a stream of those goes past the budget here only when its
/// index lists chunks over and over, or when it has millions. Without an index, so does a file of
/// little but frames under 15 bytes, as silence is.
const ADTS_CHUNK_COST: usize = 96;

/// What looking for the end of a frame counts for in [`scan_budget`]: a read elsewhere in the file
/// takes far longer than its few bytes, and a hostile chunk can look like a header at every few.
const ADTS_END_COST: usize = 1 << 10;

/// Most bytes at the start of an AAC stream read at open to tell how it is stored: eight of the
/// largest access units.
const AAC_PROBE_BYTES: usize = 8 * crate::audio::MAX_AAC_PROBE_UNIT;

/// A chunk at the start of a stream, read at open ([`extend_at_open`]): where it starts in the
/// bytes read, its size, and whether it was read.
struct Probed {
    at: usize,
    size: usize,
    read: bool,
}

/// Where the bytes [`aac_codec`] reads at open, `stream`, may end once the first eight chunks are
/// read (`None` before): past the last one's header, and past every ADTS frame that starts where
/// one of them does, so that HE-AAC's SBR data, late in a frame, is seen.
fn probe_end(probed: &[Probed], stream: &[u8]) -> Option<usize> {
    let last = probed.get(7)?;
    let frames = probed.iter().take(8).filter(|c| c.size > 0).filter_map(|c| {
        let h = adts_header(stream.get(c.at..)?)?;
        Some(c.at.saturating_add(h.frame_length))
    });
    Some(frames.fold(last.at + ADTS_HEADER_MAX, usize::max))
}

/// Most access units looked at for HE-AAC's SBR data: each is decoded, and a hostile chunk can hold
/// thousands.
const AAC_PROBE_UNITS: usize = 32;

/// The access units of the ADTS frames that start in `chunks`, whose bytes are in `stream`, up to
/// [`AAC_PROBE_UNITS`]. Bytes that start no frame are skipped, as [`split_frames`] does. A chunk that
/// starts with no frame goes on from the ones before it, which can end in it; one that does counts
/// wherever those end, as a damaged header can name any length.
fn adts_units<'a>(chunks: &[Probed], stream: &'a [u8]) -> Vec<&'a [u8]> {
    let header = |at: usize| adts_header(stream.get(at..)?);
    let (mut units, mut next) = (Vec::new(), 0);
    for c in chunks {
        let end = c.at.saturating_add(c.size).min(stream.len());
        let mut pos = if header(c.at).is_some() { c.at } else { c.at.max(next) };
        while pos < end && units.len() < AAC_PROBE_UNITS {
            let Some(h) = header(pos) else {
                pos += 1;
                continue;
            };
            next = pos.saturating_add(h.frame_length);
            let frame = stream.get(pos..next.min(stream.len())).unwrap_or_default();
            units.extend(adts_split(frame).map(|(_, unit)| unit));
            pos = next;
        }
    }
    units
}

/// AAC stream `s` as our decoder plays it, and its label. ADTS frames name their configuration in
/// their headers. Otherwise it is `config`, the bytes after the format header `w`, when that
/// describes the stream `w` declares: its core rate or twice that (HE-AAC), and its channels (or
/// one, the mono core of parametric stereo). craft-media hands on the fields of a
/// WAVE_FORMAT_EXTENSIBLE or HEAACWAVEINFO header ahead of the configuration, and those can read as
/// another configuration, which decodes to noise. Unsupported: a stream with no configuration our
/// decoder reads, and raw access units that may lie several to a chunk ([`several_units_a_chunk`]),
/// which only their bitstream could tell apart; played as one a chunk, they would be cut short.
fn aac_codec(file: &AviFile, bytes: &crate::Src, s: usize, st: &Stream, config: &[u8], w: &WaveFormat) -> crate::Result<(ACodec, String)> {
    // The first eight chunks tell ADTS frames from raw access units (an empty or damaged chunk
    // before the first frame hides none) and HE-AAC with implicit signalling from AAC-LC. They are
    // read as the one stream they hold: a frame, its header too, can run on into the chunks after
    // the one it starts in, which are read as far as [`probe_end`] says.
    let mut stream = Vec::new();
    let mut probed: Vec<Probed> = Vec::new();
    for (k, c) in st.chunks.iter().enumerate() {
        let room = AAC_PROBE_BYTES.saturating_sub(stream.len());
        if room == 0 || probe_end(&probed, &stream).is_some_and(|end| stream.len() >= end) {
            break;
        }
        let (at, size) = (stream.len(), c.size as usize);
        let read = extend_at_open(&mut stream, file, bytes, s, (k, 0, size.min(room)))?;
        probed.push(Probed { at, size, read });
    }
    let first = &probed[..probed.len().min(8)];
    // where a chunk starts, the stream from there on (an empty chunk starts no frame), and the
    // bytes of the chunk itself
    let head = |c: &Probed| stream.get(c.at..).filter(|_| c.size > 0).unwrap_or_default();
    let own = |c: &Probed| head(c).get(..c.size).unwrap_or(head(c));
    let framed = first.iter().find_map(|c| adts_split(head(c))).map(|(asc, _)| asc);
    // ADTS frames none of which the decoder takes are no raw access units either
    if framed.is_none() && first.iter().any(|c| adts_header(head(c)).is_some_and(|h| h.raw_data_blocks != 1)) {
        return Ok(several_blocks());
    }
    let adts = framed.is_some();
    let asc = framed.unwrap_or_else(|| config.to_vec());
    // SBR data in any of these access units makes the stream HE-AAC, not only in a chunk's first
    let units: Vec<&[u8]> = if adts { adts_units(first, &stream) } else { first.iter().filter(|c| c.read).map(own).collect() };
    let unreadable = || unsupported("AAC (unsupported)".into());
    let (Some(rate), Ok(cfg), Some(channels)) =
        (crate::audio::aac_output_rate(&asc, units), craft_audio::aac::AudioSpecificConfig::parse(&asc), crate::audio::aac_channels(&asc))
    else {
        return Ok(unreadable());
    };
    let declared = (w.sample_rate == cfg.sample_rate || cfg.sample_rate.checked_mul(2) == Some(w.sample_rate))
        && (u32::from(w.channels) == channels || (channels == 1 && w.channels == 2));
    if !adts && !declared {
        return Ok(unreadable());
    }
    let Some(frame) = crate::audio::fixed_packet_samples(FixedFrames::Aac(&asc), &[], rate) else { return Ok(unreadable()) };
    if !adts && several_units_a_chunk(st, rate, frame, channels) {
        return Ok(unsupported("AAC (unsupported: several access units a chunk)".into()));
    }
    // ADTS frames say where they end: each is found, unless every chunk holds one
    let budget = Cell::new(scan_budget(bytes));
    let scan = if adts {
        match found_while_loading(bytes, || one_adts_frame_a_chunk(file, bytes, s, st, &budget))? {
            Some(one) => (!one).then(|| budget.get()),
            None => return Ok(past_scan()),
        }
    } else {
        None
    };
    let Ok((rate, channels)) = filmcraft_media::bounded_audio_dimensions(rate, channels) else { return Ok(unreadable()) };
    let label = if crate::audio::decodes_sbr(cfg.sample_rate, rate) { "HE-AAC" } else { "AAC" };
    Ok((ACodec::Aac { asc, adts, scan, rate, channels, frame }, label.into()))
}

/// Whether each chunk of ADTS stream `s` is one packet: the one frame it starts with, padded or not,
/// or a frame lost (the chunk empty, damaged, cut short or unreadable), whose place it keeps. So it
/// is unless the stream holds a whole frame anywhere else. Every chunk's header is read, as the
/// first chunks don't tell how many frames a later one holds. `None` when that takes more than
/// `budget`: those headers and the search for the frames count towards the one limit, and what they
/// leave of it is there for [`split_frames`].
pub(crate) fn one_adts_frame_a_chunk(file: &AviFile, bytes: &crate::Src, s: usize, st: &Stream, budget: &Cell<u64>) -> crate::Result<Option<bool>> {
    /// A chunk that holds bytes: its index, where it starts in the one stream they make, its size,
    /// and where its first bytes lie in `firsts`.
    struct Held {
        k: usize,
        at: usize,
        size: usize,
        first: usize,
    }
    let spend = |n: usize| budget.get().checked_sub(n as u64).map(|left| budget.set(left)).is_some();
    let holding = || st.chunks.iter().enumerate().filter(|(_, c)| c.size > 0);
    let held = holding().count();
    if !spend(held.saturating_mul(ADTS_CHUNK_COST)) {
        return Ok(None);
    }
    // `firsts` has a header's worth of each chunk, one read a chunk: a shorter chunk is there whole,
    // so what follows it there is what follows it in the stream
    let (mut chunks, mut firsts, mut total) = (Vec::with_capacity(held), Vec::new(), 0usize);
    for (k, c) in holding() {
        let size = c.size as usize;
        chunks.push(Held { k, at: total, size, first: firsts.len() });
        extend_at_open(&mut firsts, file, bytes, s, (k, 0, size.min(ADTS_HEADER_MAX)))?;
        total = total.saturating_add(size);
    }
    // a header's worth of the stream from the start of its `i`th chunk
    let first = |i: usize| chunks.get(i).and_then(|c| firsts.get(c.first..firsts.len().min(c.first + ADTS_HEADER_MAX))).unwrap_or_default();
    // `len` bytes of that chunk `from` bytes into it, then a header's worth of what follows the chunk
    let read = |i: usize, from: usize, len: usize| -> crate::Result<Vec<u8>> {
        let mut out = Vec::new();
        if let Some(c) = chunks.get(i) {
            extend_at_open(&mut out, file, bytes, s, (c.k, from, len))?;
        }
        out.extend_from_slice(first(i + 1));
        Ok(out)
    };
    // the header each chunk starts with, and where the chunks that start with one start
    let heads: Vec<Option<AdtsHeader>> = (0..chunks.len()).map(|i| adts_header(first(i))).collect();
    let starts: Vec<usize> = chunks.iter().zip(&heads).filter(|(_, h)| h.is_some()).map(|(c, _)| c.at).collect();
    // Whether the bytes from `pos` to `end` are a whole frame, not one that lost its end or bytes
    // that only look like a header: no chunk it runs on into starts a frame of its own, the one it
    // ends in is not lost (all zeros), and what follows it is another frame, or nothing but that
    // chunk's padding. `None` past the budget.
    let whole = |pos: usize, end: usize| -> crate::Result<Option<bool>> {
        if !spend(ADTS_END_COST) {
            return Ok(None);
        }
        let own = starts.get(starts.partition_point(|&at| at <= pos)).is_some_and(|&at| at < end);
        // the chunk that holds its last byte
        let i = chunks.partition_point(|c| c.at.saturating_add(c.size) < end);
        let Some(c) = chunks.get(i).filter(|_| !own) else { return Ok(Some(false)) };
        let left = c.at.saturating_add(c.size) - end;
        let after = read(i, end - c.at, left.min(ADTS_HEADER_MAX))?;
        let padding = if adts_header(&after).is_some() { 0 } else { left };
        if after.iter().take(padding.min(ADTS_HEADER_MAX)).any(|&b| b != 0) {
            return Ok(Some(false));
        }
        let from = c.at.max(pos);
        if !spend(end - from + padding) {
            return Ok(None);
        }
        let last = read(i, from - c.at, end - from + padding)?;
        let (frame, after) = last.split_at_checked(end - from).unwrap_or_default();
        Ok(Some(frame.iter().any(|&b| b != 0) && after.iter().take(padding).all(|&b| b == 0)))
    };
    for (i, (c, head)) in chunks.iter().zip(&heads).enumerate() {
        // the frame the chunk starts with, when it holds all of it, is its packet: the decoder takes
        // one access unit a packet, so the scan is left to refuse a frame of several
        let own = match head {
            Some(h) if h.frame_length <= c.size && h.raw_data_blocks != 1 => return Ok(Some(false)),
            Some(h) if h.frame_length <= c.size => h.frame_length,
            _ => 0,
        };
        let left = c.size - own;
        if left == 0 {
            continue;
        }
        if !spend(left.saturating_add(ADTS_HEADER_MAX)) {
            return Ok(None);
        }
        let rest = read(i, own, left)?;
        for from in 0..left {
            let Some(h) = adts_header(rest.get(from..).unwrap_or_default()) else { continue };
            // a header right where the chunk's own frame ends is another frame's, whole or not
            let pos = c.at.saturating_add(own + from);
            let found = if own > 0 && from == 0 { Some(true) } else { whole(pos, pos.saturating_add(h.frame_length))? };
            let Some(another) = found else { return Ok(None) };
            if another {
                return Ok(Some(false));
            }
        }
    }
    Ok(Some(true))
}

/// What `find` reads from all over the file at open to time a stream; `None` when it finds none, or
/// met bytes still being fetched in a file larger than [`MAX_FRAMED_AUDIO_SCAN_BYTES`]. Such a
/// reader (the web app's) keeps only part of a large file, so an open that waits for all of it,
/// retried each time from the start, never ends: the picture would not open either.
fn found_while_loading<T>(bytes: &crate::Src, find: impl FnOnce() -> crate::Result<Option<T>>) -> crate::Result<Option<T>> {
    let earlier = filmcraft_media::pending::is_set();
    match find() {
        Err(_) if bytes.0.len() > MAX_FRAMED_AUDIO_SCAN_BYTES && filmcraft_media::pending::is_set() => {
            // this open does not wait for them
            if !earlier {
                filmcraft_media::pending::take();
            }
            Ok(None)
        }
        found => found,
    }
}

/// Whether the chunks of raw AAC stream `st` may hold more than one access unit of `frame` samples
/// at `rate` (of a configuration of `channels` channels), as the index and the stream header tell
/// without a chunk read: the header times each chunk as two units or more (with `dwSampleSize` 0
/// each chunk is one block of `dwScale / dwRate` seconds), or a chunk is larger than one unit can be.
fn several_units_a_chunk(st: &Stream, rate: u32, frame: i64, channels: u32) -> bool {
    // two units, give or take a sample of the header's rounding
    let timed = st.sample_size == 0 && st.rate > 0 && i128::from(st.scale) * i128::from(rate) >= (2 * i128::from(frame) - 1) * i128::from(st.rate);
    let largest = crate::audio::max_aac_unit(channels as usize);
    timed || st.chunks.iter().any(|c| c.size as usize > largest)
}

/// One piece a chunk: each chunk is a packet.
fn whole_chunks(st: &Stream) -> (Vec<Piece>, Vec<usize>) {
    let pieces: Vec<Piece> = st.chunks.iter().enumerate().map(|(k, c)| (k, 0, c.size as usize)).collect();
    let first = (0..pieces.len()).collect();
    (pieces, first)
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

struct AviAudio {
    stream: usize,
    codec: ACodec,
    /// The pieces of packet `k` are `pieces[first[k]..first[k + 1]]`.
    pieces: Vec<Piece>,
    first: Vec<usize>,
    /// Packet start positions in sample frames.
    starts: Vec<i64>,
    state: Mutex<AudioState>,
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

/// Most bytes of chunks read at open to find the frames of a framed audio stream ([`scan_budget`]).
const MAX_FRAMED_AUDIO_SCAN_BYTES: u64 = 256 << 20;

/// Most bytes of chunks scanned for frames at open. AVI indexes can reference the same physical
/// chunk repeatedly: this bounds the scan by both the source itself and a practical absolute limit
/// before those repeated reads are issued.
fn scan_budget(bytes: &crate::Src) -> u64 {
    bytes.0.len().saturating_mul(4).min(MAX_FRAMED_AUDIO_SCAN_BYTES)
}

/// [`split_frames`]: the pieces of each packet (frame), where they start in `pieces`, the samples
/// each decodes to, and the first frame's header.
type FramedPackets = (Vec<Piece>, Vec<usize>, Vec<u32>, Option<craft_media::mpegts::FrameInfo>);

/// The packets of a framed audio stream (MPEG audio, AC-3, ADTS): every frame header found in the
/// stream of chunks, and the samples each frame decodes to. Bytes that start no frame are skipped
/// (resynchronisation), and so are bytes that only look like a header, one whose rate or length
/// can't be read (damaged bytes can name a reserved rate). `None` when the chunks hold more than
/// `budget` bytes. ADTS chunks are read as [`extend_at_open`] does, so one still being fetched fails
/// the scan.
fn split_frames(file: &AviFile, bytes: &crate::Src, s: usize, ts: &craft_media::mpegts::Codec, budget: u64) -> crate::Result<Option<FramedPackets>> {
    let Some(st) = file.streams.get(s) else { return Ok(Some(Default::default())) };
    // chunk start positions in the concatenated stream
    let mut at = Vec::with_capacity(st.chunks.len());
    let mut total = 0usize;
    for c in &st.chunks {
        at.push(total);
        total = total.saturating_add(c.size as usize);
        if total as u64 > budget {
            return Ok(None);
        }
    }
    let locate = |pos: usize| -> Option<(usize, usize)> {
        let k = at.partition_point(|&a| a <= pos).checked_sub(1)?;
        Some((k, pos - at.get(k)?))
    };
    let (mut pieces, mut first, mut samples) = (Vec::new(), Vec::new(), Vec::new());
    let mut info = None;
    // a sliding window over the chunks: `win` holds the stream from `base`
    let (mut win, mut base, mut next) = (Vec::<u8>::new(), 0usize, 0usize);
    let mut pos = 0usize;
    while pos < total {
        // keep at least a header's worth (and the frame, when we know its length) in the window
        while win.len() < (pos - base) + 4096 && next < st.chunks.len() {
            if matches!(ts, craft_media::mpegts::Codec::AacAdts) {
                extend_at_open(&mut win, file, bytes, s, (next, 0, st.chunks.get(next).map_or(0, |c| c.size as usize)))?;
            } else {
                // MPEG audio and AC-3 open without a chunk that isn't there. Their frames mostly are
                // of one size, a chunk each, so those after it still land on chunks, in their time.
                win.extend(file.read_chunk(bytes, s, next).unwrap_or_default());
            }
            next += 1;
        }
        let Some(here) = win.get(pos - base..) else { break };
        match craft_media::mpegts::frame_bytes(ts, here).zip(craft_media::mpegts::frame_info(ts, here)) {
            Some((n, fi)) if pos + n <= total => {
                if info.is_none() {
                    info = Some(fi);
                }
                let k = fi.samples;
                first.push(pieces.len());
                let mut p = pos;
                while p < pos + n {
                    let Some((c, off)) = locate(p) else { break };
                    let len = (st.chunks.get(c).map_or(0, |ch| ch.size as usize) - off).min(pos + n - p);
                    if len == 0 {
                        break;
                    }
                    pieces.push((c, off, len));
                    p += len;
                }
                samples.push(k);
                pos += n;
            }
            _ if here.len() < 8 && next >= st.chunks.len() => break,
            _ => pos += 1,
        }
        // Drop what is behind, once it is at least half the window: draining a few KiB at a time
        // from one huge chunk would move the rest of it again every time.
        if pos - base > 1 << 16 && (pos - base) * 2 >= win.len() {
            let cut = pos - base;
            win.drain(..cut.min(win.len()));
            base += cut;
        }
    }
    Ok(Some((pieces, first, samples, info)))
}

/// Packet start positions: each packet starts where the ones before it, `lengths` long, end.
fn running_starts(lengths: impl IntoIterator<Item = i64>) -> Vec<i64> {
    lengths
        .into_iter()
        .scan(0i64, |t, k| {
            let start = *t;
            *t = t.saturating_add(k);
            Some(start)
        })
        .collect()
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
            let (mut codec, mut label) = audio_codec(&file, &bytes, s, st, &w)?;
            let (mut sample_rate, mut channels) = (sample_rate, channels);
            let (pieces, first, starts) = match &codec {
                ACodec::Pcm(cfg) => {
                    let block = usize::from(w.block_align.max(1)).max((usize::from(cfg.bits).div_ceil(8)) * channels as usize);
                    let (pieces, first) = whole_chunks(st);
                    (pieces, first, running_starts(st.chunks.iter().map(|c| (c.size as usize / block) as i64)))
                }
                ACodec::Framed { ts, .. } => {
                    let (pieces, first, samples, info) = split_frames(&file, &bytes, s, ts, scan_budget(&bytes))?.unwrap_or_default();
                    if let Some(i) = info {
                        sample_rate = i.sample_rate.max(1);
                        channels = i.channels.max(1);
                    }
                    (pieces, first, running_starts(samples.iter().map(|&k| i64::from(k))))
                }
                ACodec::Aac { rate, channels: n, frame, scan: None, .. } => {
                    (sample_rate, channels) = (*rate, *n);
                    let (pieces, first) = whole_chunks(st);
                    (pieces, first, running_starts(st.chunks.iter().map(|_| *frame)))
                }
                ACodec::Aac { rate, channels: n, frame, scan: Some(budget), .. } => {
                    (sample_rate, channels) = (*rate, *n);
                    match found_while_loading(&bytes, || split_frames(&file, &bytes, s, &craft_media::mpegts::Codec::AacAdts, *budget))? {
                        // one raw data block a frame (1024 samples at the core rate), each a unit of `frame`
                        Some((pieces, first, samples, _)) if samples.iter().all(|&k| k == 1024) => {
                            (pieces, first, running_starts(samples.iter().map(|_| *frame)))
                        }
                        Some(_) => {
                            (codec, label) = several_blocks();
                            Default::default()
                        }
                        // its frames cannot all be found: refused rather than played short
                        None => {
                            (codec, label) = past_scan();
                            Default::default()
                        }
                    }
                }
                ACodec::Unsupported(_) => Default::default(),
            };
            // a stream that starts late (dwStart, in scale / rate units)
            let delay = (i128::from(st.start) * i128::from(st.scale) * i128::from(sample_rate) / i128::from(st.rate.max(1))) as i64;
            let starts: Vec<i64> = starts.into_iter().map(|s: i64| s.saturating_add(delay)).collect();
            audio_streams.push(AudioStreamInfo {
                sample_rate,
                channels,
                codec: label,
                bits_per_sample: (w.bits_per_sample > 0).then_some(u32::from(w.bits_per_sample)),
            });
            let state = Mutex::new(AudioState { decoder: None, packets: HashMap::new(), order: Vec::new(), last_decoded: None, bytes: 0 });
            audios.push(AviAudio { stream: s, codec, pieces, first, starts, state });
        }
        // the longer of the picture and the sound
        let vdur = if vslots > 0 { rate.tick_of(vslots) } else { Tick::ZERO };
        let adur = audios
            .iter()
            .zip(&audio_streams)
            .filter_map(|(a, i)| {
                let last = a.starts.last()?;
                let tail = match &a.codec {
                    // every access unit is as long, the last too, even when it is the only one
                    ACodec::Aac { frame, .. } => *frame,
                    // otherwise the last packet is taken to last as long as the one before it
                    _ => a.starts.len().checked_sub(2).and_then(|k| a.starts.get(k)).map_or(0, |p| last - p),
                };
                Some(Tick::from_rational(last.saturating_add(tail), 1, i64::from(i.sample_rate)))
            })
            .max()
            .unwrap_or_default();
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

    /// The bytes of audio packet `k`.
    fn packet(&self, a: &AviAudio, k: usize) -> crate::Result<Vec<u8>> {
        let (from, to) = (
            a.first.get(k).copied().ok_or_else(|| CodecError::Container("audio packet out of range".into()))?,
            a.first.get(k + 1).copied().unwrap_or(a.pieces.len()),
        );
        let mut out = Vec::new();
        for &(c, off, len) in a.pieces.get(from..to).unwrap_or_default() {
            // only the piece: a packet that is a small part of one big chunk must not read the whole chunk
            let piece = self
                .file
                .read_chunk_range(&self.bytes, a.stream, c, off, len)
                .map_err(|_| CodecError::Container("audio chunk shorter than its index".into()))?;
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
            codec @ (ACodec::Framed { .. } | ACodec::Aac { .. }) => {
                if st.decoder.is_none() {
                    st.decoder = Some(codec.decoder(ainfo.sample_rate)?);
                }
                let d = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
                // non-sequential access: reset and prime with the packet before (MPEG audio's bit
                // reservoir, the overlap of AAC's transform)
                if st.last_decoded.is_none_or(|l| l + 1 != i) {
                    st.last_decoded = None;
                    d.reset();
                    if let Some(j) = i.checked_sub(1) {
                        match crate::audio::read_preroll(|| self.packet(a, j))? {
                            Some(prev) => {
                                if let Err(e) = codec.decode(d, &prev, 0) {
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
                let start = a.starts.get(i).copied().unwrap_or(0).max(0) as u64;
                let r = codec.decode(d, &data, start);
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
        let mut st = a.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = a.starts.partition_point(|&x| x <= s0).saturating_sub(1);
        while let Some(&pk_start) = a.starts.get(i) {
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
