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

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

/// The bytes of a video properties header read: its fields up to `dwFrameHeightInLines`.
const VPRP_BYTES: u64 = 32;

/// A chunk of a RIFF list: (id, data offset, data size).
type Chunk = ([u8; 4], u64, u64);

/// The chunks of the RIFF list body `[from, to)`, read one 8-byte header at a time, as the demuxer
/// walks them: a size is cut to the list's end, every step moves at least 8 bytes on, and a header
/// that does not read ends the walk with its error.
fn riff_chunks(r: &dyn filmcraft_media::reader::ByteReader, from: u64, to: u64) -> impl Iterator<Item = std::io::Result<Chunk>> + '_ {
    let mut at = Some(from);
    std::iter::from_fn(move || {
        let here = at.take().filter(|a| a.checked_add(8).is_some_and(|e| e <= to))?;
        let mut h = [0u8; 8];
        if let Err(e) = r.read_at(here, &mut h) {
            return Some(Err(e));
        }
        let [a, b, c, d, s0, s1, s2, s3] = h;
        let data = here.saturating_add(8);
        let size = u64::from(u32::from_le_bytes([s0, s1, s2, s3])).min(to.saturating_sub(data));
        // chunks are padded to an even size
        at = data.checked_add(size + (size & 1));
        Some(Ok(([a, b, c, d], data, size)))
    })
}

/// The first chunk of `[from, to)` that `f` turns into something.
fn find_chunk<T>(
    r: &dyn filmcraft_media::reader::ByteReader,
    from: u64,
    to: u64,
    mut f: impl FnMut(Chunk) -> std::io::Result<Option<T>>,
) -> std::io::Result<Option<T>> {
    for c in riff_chunks(r, from, to) {
        if let Some(t) = f(c?)? {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// The body `[from, to)` of chunk `c` when it is a `container` (`RIFF` or `LIST`) of type `kind`.
fn body_of(r: &dyn filmcraft_media::reader::ByteReader, (id, data, size): Chunk, container: &[u8; 4], kind: &[u8; 4]) -> std::io::Result<Option<(u64, u64)>> {
    if id != *container || size < 4 {
        return Ok(None);
    }
    let mut t = [0u8; 4];
    r.read_at(data, &mut t)?;
    Ok((t == *kind).then(|| (data.saturating_add(4), data.saturating_add(size))))
}

/// The OpenDML video properties header (`vprp`) of stream `stream`: a chunk of the stream's `strl`
/// list, the `stream`-th in the `hdrl` header list (the order the demuxer numbers the streams in),
/// in the first `RIFF AVI ` form that has one, found as the demuxer finds it. On the way only chunk
/// headers are read, none that the demuxer did not read to open the file: padding and the index
/// space writers reserve are skipped, not read. A read still being fetched (`WouldBlock`) is the
/// error, so that the open is tried again once the bytes are there instead of keeping square
/// pixels; any other failed read means there is no header.
fn video_properties(r: &dyn filmcraft_media::reader::ByteReader, stream: usize) -> std::io::Result<Option<Vec<u8>>> {
    let find = || -> std::io::Result<Option<Vec<u8>>> {
        let hdrl = find_chunk(r, 0, r.len(), |c| match body_of(r, c, b"RIFF", b"AVI ")? {
            Some((from, to)) => find_chunk(r, from, to, |c| body_of(r, c, b"LIST", b"hdrl")),
            None => Ok(None),
        })?;
        let Some((from, to)) = hdrl else { return Ok(None) };
        let mut strls = 0usize;
        let strl = find_chunk(r, from, to, |c| {
            let Some(body) = body_of(r, c, b"LIST", b"strl")? else { return Ok(None) };
            strls += 1;
            Ok((strls > stream).then_some(body))
        })?;
        let Some((from, to)) = strl else { return Ok(None) };
        find_chunk(r, from, to, |(id, data, size)| {
            if id != *b"vprp" {
                return Ok(None);
            }
            filmcraft_media::reader::read_range(r, data, usize::try_from(size.min(VPRP_BYTES)).unwrap_or(0)).map(Some)
        })
    };
    match find() {
        Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => Ok(None),
        found => found,
    }
}

/// Whether a failed read is of bytes still being fetched (`WouldBlock`): nothing made without them
/// is kept, and the read is tried again once they are there.
fn deferred(e: &craft_media::avi::Error) -> bool {
    matches!(e, craft_media::avi::Error::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// A chunk read at open: `None` when it fails, but a read still being fetched fails the open,
/// which is tried again once the bytes are there ([`deferred`]).
fn read_at_open(read: Result<Vec<u8>, craft_media::avi::Error>) -> crate::Result<Option<Vec<u8>>> {
    match read {
        Ok(b) => Ok(Some(b)),
        Err(e) if deferred(&e) => Err(CodecError::Container(e.to_string())),
        Err(_) => Ok(None),
    }
}

/// Appends the first `len` bytes of chunk `k` of stream `s` to `stream`, the chunks read at open
/// ([`read_at_open`]) as the one stream they hold. A chunk that can't be read stands in as zeros,
/// which start no frame, so every byte after it keeps its place. Whether it was read.
fn extend_at_open(stream: &mut Vec<u8>, file: &AviFile, bytes: &crate::Src, s: usize, k: usize, len: usize) -> crate::Result<bool> {
    let read = read_at_open(file.read_chunk_range(bytes, s, k, 0, len))?;
    let ok = read.is_some();
    stream.extend(read.unwrap_or_else(|| vec![0; len]));
    Ok(ok)
}

/// The pixel aspect a video properties header declares (OpenDML AVI File Format Extensions 1.02,
/// `VideoPropHeader`): `dwFrameAspectRatio` (bytes 20..24) is the frame's display width : height
/// as two 16-bit halves, width in the high one (`0x00040003` is 4:3), for a frame of
/// `dwFrameWidthInPixels` × `dwFrameHeightInLines` (bytes 24..32; the picture's `width` ×
/// `height` where those are 0). `None` when it says nothing usable.
fn vprp_par(vprp: &[u8], width: u32, height: u32) -> Option<(u32, u32)> {
    let le32 = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(vprp.get(at..at + 4)?.try_into().ok()?)) };
    let aspect = le32(20)?;
    let (x, y) = (u64::from(aspect >> 16), u64::from(aspect & 0xffff));
    let w = le32(24).filter(|v| *v > 0).unwrap_or(width);
    let h = le32(28).filter(|v| *v > 0).unwrap_or(height);
    // pixel width : height = (x / y) / (w / h)
    let (n, d) = (x * u64::from(h), y * u64::from(w));
    if n == 0 || d == 0 {
        return None;
    }
    let g = crate::mxf::gcd(n, d);
    Some((u32::try_from(n / g).ok()?, u32::try_from(d / g).ok()?))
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
    /// wherever they lie in the chunks ([`split_frames`]). Each unit decodes to `frame` samples at
    /// `rate`, the output rate (twice the core's for HE-AAC); `channels` is what `asc` decodes to.
    Aac {
        asc: Vec<u8>,
        adts: bool,
        scan: bool,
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

/// Bytes of an ADTS header with its CRC.
const ADTS_HEADER_MAX: usize = 9;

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
    // before the first frame hides none), HE-AAC with implicit signalling from AAC-LC, and whether
    // ADTS frames lie one a chunk. They are read as the one stream they hold: a frame, its header
    // too, can run on into the chunks after the one it starts in, so past them the chunks the last
    // one's header may run on into are read as well.
    let mut stream = Vec::new();
    let mut probed: Vec<Probed> = Vec::new();
    for (k, c) in st.chunks.iter().enumerate() {
        let room = AAC_PROBE_BYTES.saturating_sub(stream.len());
        if room == 0 || probed.get(7).is_some_and(|last| stream.len() >= last.at + ADTS_HEADER_MAX) {
            break;
        }
        let (at, size) = (stream.len(), c.size as usize);
        let read = extend_at_open(&mut stream, file, bytes, s, k, size.min(room))?;
        probed.push(Probed { at, size, read });
    }
    let first = &probed[..probed.len().min(8)];
    // where a chunk starts, the stream from there on (an empty chunk starts no frame), and the
    // bytes of the chunk itself
    let head = |c: &Probed| stream.get(c.at..).filter(|_| c.size > 0).unwrap_or_default();
    let own = |c: &Probed| head(c).get(..c.size).unwrap_or(head(c));
    let framed = first.iter().find_map(|c| adts_split(head(c))).map(|(asc, _)| asc);
    let adts = framed.is_some();
    let asc = framed.unwrap_or_else(|| config.to_vec());
    let payloads = first.iter().filter(|c| c.read).filter_map(|c| if adts { adts_split(head(c)).map(|(_, p)| p) } else { Some(own(c)) });
    let unreadable = || unsupported("AAC (unsupported)".into());
    let (Some(rate), Ok(cfg), Some(channels)) =
        (crate::audio::aac_output_rate(&asc, payloads), craft_audio::aac::AudioSpecificConfig::parse(&asc), crate::audio::aac_channels(&asc))
    else {
        return Ok(unreadable());
    };
    let declared = (w.sample_rate == cfg.sample_rate || cfg.sample_rate.checked_mul(2) == Some(w.sample_rate))
        && (u32::from(w.channels) == channels || (channels == 1 && w.channels == 2));
    if !adts && !declared {
        return Ok(unreadable());
    }
    let Some(frame) = crate::audio::fixed_packet_samples(FixedFrames::Aac(&asc), &[], rate) else { return Ok(unreadable()) };
    let several = several_units_a_chunk(st, rate, frame, channels, if adts { ADTS_HEADER_MAX } else { 0 });
    if several && !adts {
        return Ok(unsupported("AAC (unsupported: several access units a chunk)".into()));
    }
    // ADTS frames say where they end: each is found, unless the header times every chunk as one
    // frame and the first chunks hold one each
    let scan = adts && (several || st.sample_size != 0 || !first.iter().all(|c| one_adts_frame(head(c), c.size)));
    let Ok((rate, channels)) = filmcraft_media::bounded_audio_dimensions(rate, channels) else { return Ok(unreadable()) };
    let label = if crate::audio::decodes_sbr(cfg.sample_rate, rate) { "HE-AAC" } else { "AAC" };
    Ok((ACodec::Aac { asc, adts, scan, rate, channels, frame }, label.into()))
}

/// Whether a chunk of `size` bytes from whose start the stream reads `head` fits one ADTS frame a
/// chunk: it is one frame of one access unit, or it starts no frame (empty or damaged: its frame
/// lost). A header the chunk cuts short is read on into the chunks after it, so a frame they share
/// is not taken for a lost one.
fn one_adts_frame(head: &[u8], size: usize) -> bool {
    craft_audio::aac::AdtsHeader::parse(head).ok().is_none_or(|h| h.raw_data_blocks == 1 && h.frame_length == size)
}

/// Whether the chunks of AAC stream `st` may hold more than one access unit of `frame` samples at
/// `rate` (of a configuration of `channels` channels, each unit after `header` bytes of its own),
/// as the index and the stream header tell without a chunk read: the header times each chunk as
/// two units or more (with `dwSampleSize` 0 each chunk is one block of `dwScale / dwRate`
/// seconds), or a chunk is larger than one unit can be.
fn several_units_a_chunk(st: &Stream, rate: u32, frame: i64, channels: u32, header: usize) -> bool {
    // two units, give or take a sample of the header's rounding
    let timed = st.sample_size == 0 && st.rate > 0 && i128::from(st.scale) * i128::from(rate) >= (2 * i128::from(frame) - 1) * i128::from(st.rate);
    let largest = crate::audio::max_aac_unit(channels as usize).saturating_add(header);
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

/// Most bytes of chunks read at open to find the frames of a framed audio stream.
const MAX_FRAMED_AUDIO_SCAN_BYTES: u64 = 256 << 20;

/// [`split_frames`]: the pieces of each packet (frame), where they start in `pieces`, the samples
/// each decodes to, and the first frame's header.
type FramedPackets = (Vec<Piece>, Vec<usize>, Vec<u32>, Option<craft_media::mpegts::FrameInfo>);

/// The packets of a framed audio stream (MPEG audio, AC-3, ADTS): every frame header found in the
/// stream of chunks, and the samples each frame decodes to. Bytes that start no frame are skipped
/// (resynchronisation), and so are the zeros a chunk that can't be read stands in as
/// ([`extend_at_open`]). `None` when the chunks hold more bytes than are scanned at open; a chunk
/// still being fetched fails it.
fn split_frames(file: &AviFile, bytes: &crate::Src, s: usize, ts: &craft_media::mpegts::Codec) -> crate::Result<Option<FramedPackets>> {
    let Some(st) = file.streams.get(s) else { return Ok(Some(Default::default())) };
    // AVI indexes can reference the same physical chunk repeatedly. Keep header scanning bounded
    // by both the source itself and a practical absolute limit before issuing those repeated reads.
    let budget = bytes.0.len().saturating_mul(4).min(MAX_FRAMED_AUDIO_SCAN_BYTES);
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
            extend_at_open(&mut win, file, bytes, s, next, st.chunks.get(next).map_or(0, |c| c.size as usize))?;
            next += 1;
        }
        let Some(here) = win.get(pos - base..) else { break };
        match craft_media::mpegts::frame_bytes(ts, here) {
            Some(n) if pos + n <= total => {
                let fi = craft_media::mpegts::frame_info(ts, here);
                if info.is_none() {
                    info = fi;
                }
                let k = fi.map_or(0, |f| f.samples);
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
            let vprp = match vstream {
                Some(i) => video_properties(&*bytes.0, i).map_err(|e| CodecError::Container(e.to_string()))?,
                None => None,
            };
            let par = vprp.and_then(|p| vprp_par(&p, w, h)).unwrap_or((1, 1));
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
            let Ok((sample_rate, channels)) = filmcraft_media::bounded_audio_dimensions(w.sample_rate, u32::from(w.channels)) else { continue };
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
                    let (pieces, first, samples, info) = split_frames(&file, &bytes, s, ts)?.unwrap_or_default();
                    if let Some(i) = info {
                        sample_rate = i.sample_rate.max(1);
                        channels = i.channels.max(1);
                    }
                    (pieces, first, running_starts(samples.iter().map(|&k| i64::from(k))))
                }
                ACodec::Aac { rate, channels: n, frame, scan: false, .. } => {
                    (sample_rate, channels) = (*rate, *n);
                    let (pieces, first) = whole_chunks(st);
                    (pieces, first, running_starts(st.chunks.iter().map(|_| *frame)))
                }
                ACodec::Aac { rate, channels: n, frame, scan: true, .. } => {
                    (sample_rate, channels) = (*rate, *n);
                    match split_frames(&file, &bytes, s, &craft_media::mpegts::Codec::AacAdts)? {
                        // each raw data block of a frame (1024 samples at the core rate) is a unit of `frame`
                        Some((pieces, first, samples, _)) => (pieces, first, running_starts(samples.iter().map(|&k| i64::from(k / 1024) * frame))),
                        // its frames cannot all be found: refused rather than played short
                        None => {
                            (codec, label) = unsupported("AAC (unsupported: ADTS frames past the scan limit)".into());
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
                Some(Tick::from_rational(last + tail, 1, i64::from(i.sample_rate)))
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

    /// The bytes of audio packet `k`; a read still being fetched fails as [`deferred`].
    fn packet(&self, a: &AviAudio, k: usize) -> std::result::Result<Vec<u8>, craft_media::avi::Error> {
        let (from, to) = (
            a.first.get(k).copied().ok_or_else(|| craft_media::avi::Error::Invalid("audio packet out of range".into()))?,
            a.first.get(k + 1).copied().unwrap_or(a.pieces.len()),
        );
        let mut out = Vec::new();
        for &(c, off, len) in a.pieces.get(from..to).unwrap_or_default() {
            // only the piece: a packet that is a small part of one big chunk must not read the whole chunk
            out.extend_from_slice(&self.file.read_chunk_range(&self.bytes, a.stream, c, off, len)?);
        }
        Ok(out)
    }

    fn audio_packet(&self, a: &AviAudio, st: &mut AudioState, ainfo: &AudioStreamInfo, i: usize) -> crate::Result<Arc<Vec<Vec<f32>>>> {
        if let Some(p) = st.packets.get(&i) {
            return Ok(p.clone());
        }
        let data = self.packet(a, i).map_err(|e| CodecError::Container(e.to_string()))?;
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
                    // read before the reset: a packet before still being fetched fails this one
                    // too, as decoding without it would cache a wrong start; a damaged one is passed over
                    let prev = match i.checked_sub(1).map(|j| self.packet(a, j)) {
                        Some(Err(e)) if deferred(&e) => return Err(CodecError::Container(e.to_string())),
                        prev => prev.and_then(|r| r.ok()),
                    };
                    d.reset();
                    if let Some(prev) = prev {
                        let _ = codec.decode(d, &prev, 0);
                    }
                }
                let start = a.starts.get(i).copied().unwrap_or(0).max(0) as u64;
                let r = codec.decode(d, &data, start);
                st.last_decoded = Some(i);
                r.unwrap_or_default()
            }
        };
        let p = Arc::new(decoded);
        crate::audio::cache_packet(&mut st.packets, &mut st.order, &mut st.bytes, i, &p);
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
        let v = self.src.info.video.as_ref().ok_or_else(|| CodecError::Unsupported("no video stream".into()))?;
        let (w, h) = (v.width.min(u32::from(u16::MAX)) as u16, v.height.min(u32::from(u16::MAX)) as u16);
        match &self.src.vcodec {
            VCodec::Jpeg => make_video_decoder(&SampleEntry::jpeg(w, h)),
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
        let le = |v: &mut [u8], at: usize, x: u32| v[at..at + 4].copy_from_slice(&x.to_le_bytes());
        let mut avih = vec![0u8; 56];
        le(&mut avih, 0, 33_367);
        le(&mut avih, 12, 0x10);
        le(&mut avih, 24, 1);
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
        le(&mut vprp, 20, 0x0004_0003);
        le(&mut vprp, 24, 720);
        le(&mut vprp, 28, 480);
        le(&mut vprp, 32, 1);
        let mut strl = chunk(b"strh", &strh);
        strl.extend(chunk(b"strf", &strf));
        let vprp_in_strl = strl.len() + 8;
        strl.extend(chunk(b"vprp", &vprp));
        let mut hdrl = chunk(b"avih", &avih);
        if reserved > 0 {
            hdrl.extend(chunk(b"JUNK", &vec![0; reserved]));
        }
        let strl_in_hdrl = hdrl.len() + 12;
        hdrl.extend(list(b"strl", &strl));
        // the picture is not decoded to open the file
        let movi = chunk(b"00dc", &[0xff, 0xd8, 0xff, 0xd9]);
        let mut index = b"00dc".to_vec();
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
