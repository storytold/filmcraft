//! Matroska/WebM media source (`filmcraft-matroska` demux, GOP-aware video via [`crate::gop`]).
//!
//! Video codecs are mapped onto ISO-BMFF sample entries so the same decoder factories serve both
//! containers (H.264, HEVC, VP9, AV1, ProRes, MJPEG). Audio: AAC and Opus
//! via our decoders, PCM directly, MP3/FLAC/Vorbis via the bootstrap decoders.
//!
//! Opus (`A_OPUS`): `CodecPrivate` is the `OpusHead`; output is always 48 kHz. The demuxer
//! subtracts `CodecDelay` from timestamps, so the pre-skip samples land before zero and are never
//! read; random access decodes `SeekPreRoll` (at least [`crate::audio::OPUS_PRE_ROLL`]) of preceding
//! packets before the target. Packet starts are accumulated from TOC durations (see [`opus_starts`]).
//!
//! AAC, MPEG audio and AC-3 packets each decode to a fixed number of samples, a PCM block lasts its
//! size in sample frames, a FLAC frame the block size in its header and a Vorbis packet a number
//! that follows from its block size and the previous packet's, which millisecond timestamps can't
//! express: their packets run on from one another (see [`audio_starts`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use craft_media::dolby_vision::DolbyVisionSummary;
use filmcraft_color::{ColorInfo, Transfer};
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_isobmff::{AvcConfig, CodecConfig, FourCc, HevcConfig, PcmConfig, SampleEntry, VpcConfig};
use filmcraft_matroska::{Codec, MkvFile, TrackKind};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource, VideoStreamInfo};
use filmcraft_time::{FrameRate, Tick};

use crate::audio::{PacketDecoder, decode_pcm};
use crate::gop::{GopCache, VideoSamples};
use crate::stream_color::ColorCodes;
use crate::video::VideoDecoder;
use crate::{CodecError, make_video_decoder};

pub fn sniff(b: &[u8]) -> bool {
    b.len() >= 4 && b[..4] == [0x1A, 0x45, 0xDF, 0xA3]
}

struct AudioState {
    decoder: Option<PacketDecoder>,
    packets: HashMap<usize, Arc<Vec<Vec<f32>>>>,
    order: Vec<usize>,
    last_decoded: Option<usize>,
    /// Bytes of the decoded packets held in `packets`.
    bytes: usize,
}

/// One playable audio track with its own decoder state and timing tables.
struct MkvAudio {
    /// Index into `MkvFile::tracks`.
    track: usize,
    state: Mutex<AudioState>,
    /// Packet start positions in source sample frames.
    starts: Vec<i64>,
    /// Decoder pre-roll after a seek, in source sample frames (0: prime with one packet).
    preroll: i64,
}

pub struct MkvSource {
    info: MediaInfo,
    bytes: crate::Src,
    file: Arc<MkvFile>,
    vtrack: Option<usize>,
    /// Video codec as an ISO-BMFF sample entry (for the decoder factories).
    ventry: Option<SampleEntry>,
    video: GopCache,
    /// Look frames up by the start of their frame: the video track's timestamp unit is half a frame
    /// or longer and its samples sit on the nominal frame grid ([`crate::gop::snap_coarse_units`]).
    snap: bool,
    /// The alpha layer of a VP8 / VP9 track with `AlphaMode` 1 (WebM transparency, #402).
    alpha: Option<Arc<crate::webm_alpha::AlphaLayer>>,
    /// The playable audio tracks in file order: `info.audio_streams[k]` describes `audios[k]`.
    audios: Vec<MkvAudio>,
}

/// Audio packet start positions in source sample frames.
///
/// Block timestamps are quantised to `TimestampScale` (usually 1 ms), so they are only accurate to a
/// tick: a 1024-sample AAC frame at 48 kHz lasts 21.33 ms. Packets that all decode to the same
/// length (AAC, MPEG audio, AC-3, E-AC-3) therefore run on from one another, resynchronising to the
/// timestamp only across gaps of more than half a packet (and more than two ticks); see
/// [`crate::audio::contiguous_starts`]. PCM blocks last their size in sample frames, and FLAC frames
/// the block size in their header (RFC 9639 §9.1); they run on the same way, resynchronising across
/// gaps of more than two ticks (ffmpeg writes PCM and FLAC in blocks of 1024 samples, stamped 0, 21,
/// 43… ms at 48 kHz). A Vorbis packet lasts a quarter of the previous packet's block and a quarter
/// of its own, the block size of its mode (see [`vorbis_packet_samples`]); Vorbis packets run on the
/// same way, resynchronising across gaps of more than two ticks (ffmpeg stamps libvorbis's packets
/// -3, 0, 12, 33, 55… ms at 48 kHz). Opus packets: [`opus_starts`]. Other codecs start at their
/// timestamps. Timestamps are taken with the exact `CodecDelay` off (see [`stamp_to_samples`]).
///
/// `channels` is the stream's channel count, as [`MkvSource::audio_packet`] decodes PCM with it.
///
/// Packet I/O errors on the Opus and first-packet sizing paths fail the open. Fails also while a
/// FLAC frame header or the start of a Vorbis packet is still being fetched (a `WouldBlock` read,
/// see [`filmcraft_media::pending`]), so that opening fails and is retried.
fn audio_starts(file: &MkvFile, bytes: &crate::Src, ti: usize, rate: i64, channels: u32) -> crate::Result<Vec<i64>> {
    use crate::audio::{FixedFrames, PacketTime, contiguous_starts, fixed_packet_samples};
    let Some(t) = file.tracks.get(ti) else { return Ok(Vec::new()) };
    if let Some(h) = opus_head(&t.codec) {
        return opus_starts(file, bytes, ti, &h, rate);
    }
    let at = stamp_to_samples(t, rate, codec_delay_samples(t, rate));
    if let Codec::Pcm { bits, .. } = t.codec {
        // whole sample frames, as `decode_pcm` reads them; zero bits leave every block at its stamp
        let frame_bytes = u64::from(bits.div_ceil(8)) * u64::from(channels.max(1));
        let packets = t.samples.iter().enumerate().map(|(i, s)| PacketTime {
            stamp: at(s.pts),
            stamped: own_stamp(s),
            samples: t.sample_size(i).and_then(|n| n.checked_div(frame_bytes)).and_then(|k| i64::try_from(k).ok()),
        });
        return Ok(contiguous_starts(packets, stamp_tolerance(t, rate)));
    }
    if let Codec::Flac { .. } = t.codec {
        // only the frame headers are read. A frame whose header does not read has no known length: like
        // any frame it starts where the frame before it ends (FLAC frames follow one another), and the
        // frame after it starts at its stamp. Every frame of a track without a STREAMINFO at `rate`
        // starts at its stamp. A header still being fetched (`WouldBlock`) fails the open instead, so
        // that it is opened again once the bytes are there.
        let flac = craft_audio::TrackDecoder::new(&t.codec_params(), &[]).ok();
        let flac = flac.filter(|d| d.flac_stream_info().is_some_and(|s| i64::from(s.sample_rate) == rate));
        let frames = |i: usize| {
            let Some(d) = &flac else { return Ok(None) };
            crate::unless_fetching(sample_head(file, bytes, ti, i, FLAC_HEADER_BYTES)).map(|head| head.flatten().and_then(|h| d.flac_packet_frames(&h)))
        };
        let packets = t.samples.iter().enumerate().map(|(i, s)| -> crate::Result<PacketTime> {
            Ok(PacketTime { stamp: at(s.pts), stamped: own_stamp(s), samples: frames(i)?.and_then(|k| i64::try_from(k).ok()) })
        });
        return Ok(contiguous_starts(packets.collect::<crate::Result<Vec<_>>>()?, stamp_tolerance(t, rate)));
    }
    if let Codec::Vorbis { headers } = &t.codec {
        // only the first byte of each packet is read, the one that holds its mode. A packet whose
        // mode does not read has no known length, nor has the packet after it (its length depends
        // on this one's block): the two packets after it start at their stamps. Every packet of a
        // track whose setup header does not read, or whose rate is not `rate`, starts at its stamp.
        // A packet still being fetched (`WouldBlock`) fails the open instead, so that it is opened
        // again once the bytes are there.
        let modes = match headers.as_slice() {
            [id, _, setup] => craft_media::ogg::VorbisInfo::parse(id)
                .filter(|info| i64::from(info.sample_rate) == rate)
                .and_then(|_| craft_media::ogg::VorbisModes::parse(id, setup)),
            _ => None,
        };
        let block = |i: usize| {
            let Some(m) = &modes else { return Ok(None) };
            crate::unless_fetching(sample_head(file, bytes, ti, i, 1)).map(|head| head.flatten().and_then(|h| h.first().and_then(|&first| m.blocksize(first))))
        };
        let blocks = (0..t.samples.len()).map(block).collect::<crate::Result<Vec<_>>>()?;
        let mut packets: Vec<PacketTime> =
            t.samples.iter().zip(vorbis_packet_samples(blocks)).map(|(s, n)| PacketTime { stamp: at(s.pts), stamped: own_stamp(s), samples: n }).collect();
        vorbis_first_packet(&mut packets, t.codec_delay_ns > 0);
        return Ok(contiguous_starts(packets, stamp_tolerance(t, rate)));
    }
    // An empty track has no first sample: no frame size to read from it. A failed read is not
    // hidden: an I/O error fails the whole open (the caller cannot open without this stream),
    // while an empty or unsupported track falls back to its timestamps.
    let first = || -> crate::Result<Vec<u8>> {
        match file.read_sample(bytes, ti, 0) {
            Ok(v) => Ok(v),
            Err(filmcraft_matroska::Error::NoSuchSample(0) | filmcraft_matroska::Error::Unsupported(_)) => Ok(Vec::new()),
            Err(e) => Err(CodecError::Container(e.to_string())),
        }
    };
    let out_rate = u32::try_from(rate).unwrap_or(0);
    let frame = match &t.codec {
        Codec::Aac { asc } => fixed_packet_samples(FixedFrames::Aac(asc), &[], out_rate),
        Codec::Mp3 | Codec::Mp2 | Codec::Mp1 => fixed_packet_samples(FixedFrames::MpegAudio, &first()?, out_rate),
        Codec::Ac3 => fixed_packet_samples(FixedFrames::Ac3, &first()?, out_rate),
        Codec::Eac3 => fixed_packet_samples(FixedFrames::Eac3, &first()?, out_rate),
        _ => None,
    };
    let Some(frame) = frame else {
        return Ok(t.samples.iter().map(|s| at(s.pts)).collect());
    };
    let packets = t.samples.iter().map(|s| PacketTime { stamp: at(s.pts), stamped: own_stamp(s), samples: Some(frame) });
    Ok(contiguous_starts(packets, (frame / 2).max(stamp_tolerance(t, rate))))
}

/// The samples each Vorbis packet stands for, from the packets' block sizes in stream order (Vorbis
/// I specification §4.3.8): a quarter of the previous packet's block plus a quarter of its own. The
/// first packet returns nothing, but stands for half its block, as if the block before it were as
/// long: ffmpeg stamps it that much before the second, and stores that half block as the track's
/// `CodecDelay` (on a track without a delay, a first packet stamped with the second stands for
/// nothing: see [`vorbis_first_packet`]). A packet whose block size is unknown has no known length,
/// nor has the packet after it.
fn vorbis_packet_samples(blocks: impl IntoIterator<Item = Option<u32>>) -> impl Iterator<Item = Option<i64>> {
    let mut prev: Option<Option<u32>> = None;
    blocks.into_iter().map(move |block| {
        let n = prev.unwrap_or(block).zip(block).map(|(a, b)| i64::from(a / 4 + b / 4));
        prev = Some(block);
        n
    })
}

/// How long the first Vorbis packet stands for is up to the muxer, as it returns nothing (Vorbis I
/// specification §4.3.8): ffmpeg stamps it half its block before the second packet and stores that
/// half block as `CodecDelay`, a muxer that stamps each packet where its output begins stamps it
/// with the second, without a delay. On a track without a `CodecDelay`, its length becomes nothing
/// when the second packet's own stamp is nearer the first's than half a block after it, so that the
/// second packet starts where the first is stamped; it stays half its block otherwise (also when the
/// second packet has no stamp of its own). The two-tick tolerance alone can't tell the two apart:
/// at 96 kHz it is 193 samples, more than half a short block of 256. On a track with a `CodecDelay`
/// (`delayed`) it stays half its block: the delay is stored to the nanosecond, but a `TimestampScale`
/// coarser than that can round both stamps to one tick (10 ms ticks stamp both at 0 at 48 kHz), and
/// with no length for the first packet the second started its half block (128 samples) before zero,
/// where they were never played.
fn vorbis_first_packet(packets: &mut [crate::audio::PacketTime], delayed: bool) {
    if !delayed
        && let [first, second, ..] = packets
        && second.stamped
        && let Some(half) = first.samples
        && second.stamp.abs_diff(first.stamp) < second.stamp.abs_diff(first.stamp.saturating_add(half))
    {
        first.samples = Some(0);
    }
}

/// Sample-exact Opus packet start positions (48 kHz frames, pre-skip removed).
///
/// Starts are accumulated from each packet's TOC duration, resynchronising to the timestamp only
/// across real gaps (more than two ticks off). Pre-skip is the exact `CodecDelay` (or the header's
/// pre-skip when it is absent).
fn opus_starts(file: &MkvFile, bytes: &crate::Src, ti: usize, head: &craft_audio::opus::OpusHead, rate: i64) -> crate::Result<Vec<i64>> {
    let Some(t) = file.tracks.get(ti) else { return Ok(Vec::new()) };
    let skip = if t.codec_delay_ns > 0 { codec_delay_samples(t, rate) } else { head.pre_skip as i64 };
    let at = stamp_to_samples(t, rate, skip);
    let mut start = crate::audio::contiguous_start(stamp_tolerance(t, rate));
    t.samples
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let samples = match file.read_sample(bytes, ti, i) {
                Ok(p) => crate::audio::opus_packet_samples(&p).map(|k| k as i64),
                // A compressed or encrypted audio track cannot be read; its timestamps still say
                // where packets start, and a valid video track must still open.
                Err(filmcraft_matroska::Error::Unsupported(_)) => None,
                Err(e) => return Err(CodecError::Container(e.to_string())),
            };
            Ok(start(crate::audio::PacketTime { stamp: at(s.pts), stamped: own_stamp(s), samples }))
        })
        .collect()
}

/// A block timestamp (with the demuxer's rounded `CodecDelay` taken off) as a position in sample
/// frames at `rate`, `skip` frames of priming removed (#790). The demuxer's rounding is undone first:
/// `CodecDelay` is rarely a whole number of ticks (1024 AAC samples at 48 kHz are 21.333 ms, 256
/// AC-3 samples at 44.1 kHz 5.805 ms), so starting the first packet at the rounded delay played the
/// whole track up to 16 samples late.
fn stamp_to_samples(t: &filmcraft_matroska::Track, rate: i64, skip: i64) -> impl Fn(i64) -> i64 {
    let (n, d) = tb(t);
    let delay_ticks = codec_delay_ticks(t);
    move |pts: i64| {
        let ticks = pts.saturating_add(delay_ticks) as i128;
        let at = ticks.checked_mul(n as i128).and_then(|x| x.checked_mul(rate as i128)).map_or(ticks.signum() * i128::MAX, |x| x / d as i128);
        i64::try_from(at).unwrap_or(if at < 0 { i64::MIN } else { i64::MAX }).saturating_sub(skip)
    }
}

/// `CodecDelay` in sample frames at `rate`, rounded to the nearest (the element holds whole
/// nanoseconds: 1024 samples at 48 kHz are stored as 21 333 333 ns).
fn codec_delay_samples(t: &filmcraft_matroska::Track, rate: i64) -> i64 {
    let ns = (t.codec_delay_ns as i128).saturating_mul(rate.max(0) as i128);
    i64::try_from(ns.saturating_add(500_000_000) / 1_000_000_000).unwrap_or(i64::MAX)
}

/// `CodecDelay` in timestamp ticks, rounded as the demuxer rounds it (half away from zero) before
/// subtracting it from every timestamp of the track.
fn codec_delay_ticks(t: &filmcraft_matroska::Track) -> i64 {
    let (n, d) = tb(t);
    let scale_ns = (n as i128 * 1_000_000_000 / d as i128).max(1);
    i64::try_from((t.codec_delay_ns as i128 + scale_ns / 2) / scale_ns).unwrap_or(i64::MAX)
}

/// The stream description of an audio track, `None` when its advertised sample rate or channel
/// count is out of range (see [`filmcraft_media::bounded_audio_dimensions`]).
fn audio_info(t: &filmcraft_matroska::Track) -> Option<AudioStreamInfo> {
    let a = t.audio.clone().unwrap_or_default();
    let mut rate = a.output_sampling_frequency.unwrap_or(a.sampling_frequency).round().max(1.0) as u32;
    let mut channels = (a.channels as u32).max(1);
    if let Some(h) = opus_head(&t.codec) {
        rate = crate::audio::OPUS_RATE;
        channels = h.channels as u32;
    }
    let (rate, channels) = filmcraft_media::bounded_audio_dimensions(rate, channels).ok()?;
    // an audio codec without a decoder plays silent: say so in the media info, as MPEG / MXF do (#1422)
    let codec = if audio_decodable(&t.codec) { codec_label(&t.codec) } else { format!("{} (unsupported)", codec_label(&t.codec)) };
    Some(AudioStreamInfo { sample_rate: rate, channels, codec, bits_per_sample: a.bit_depth.map(|b| b as u32) })
}

/// The track timestamp that media time zero stands for (#715): the earliest start among the
/// playable tracks. Block timestamps count from the start of the Segment, and a remux that keeps
/// its source's timestamps (`ffmpeg -copyts`, a cut from a recording) starts its first picture
/// seconds in; taken as media time, that repeated the opening picture until then. An audio track
/// starts where its first packet does before `CodecDelay` was taken off (the delay only hides
/// priming), and never before zero.
fn media_origin(file: &MkvFile, vtrack: Option<usize>, atracks: &[usize]) -> i64 {
    let start = |i: usize| {
        let t = file.tracks.get(i)?;
        let first = t.samples.iter().map(|s| s.pts).min()?;
        Some(if t.kind == TrackKind::Audio { first.saturating_add(codec_delay_ticks(t)).max(0) } else { first })
    };
    vtrack.into_iter().chain(atracks.iter().copied()).filter_map(start).min().unwrap_or(0).max(0)
}

/// Move every track back by `origin` timestamp ticks, so the streams keep their relative timing
/// (a delay between picture and sound survives).
fn rebase(file: &mut MkvFile, origin: i64) {
    if origin <= 0 {
        return;
    }
    for s in file.tracks.iter_mut().flat_map(|t| t.samples.iter_mut()) {
        s.pts = s.pts.saturating_sub(origin);
    }
}

/// End of the last sample of track `i`, in its timebase.
fn track_end(file: &MkvFile, i: usize) -> Option<(i64, &filmcraft_matroska::Track)> {
    let t = file.tracks.get(i)?;
    Some((t.samples.iter().map(|s| s.pts.saturating_add(i64::try_from(s.duration).unwrap_or(i64::MAX))).max().unwrap_or(0), t))
}

/// Two timestamp ticks in sample frames at `rate`, plus one: how far a packet's Matroska timestamp
/// can be from its exact start.
fn stamp_tolerance(t: &filmcraft_matroska::Track, rate: i64) -> i64 {
    let (n, d) = tb(t);
    i64::try_from(2 * n as i128 * rate as i128 / d as i128).unwrap_or(i64::MAX).saturating_add(1)
}

/// Whether a sample's timestamp is its own: frames after the first in a laced block without a
/// duration repeat the block's timestamp.
fn own_stamp(s: &filmcraft_matroska::Sample) -> bool {
    s.lace == 0 || s.duration > 0
}

/// The longest FLAC frame header with its CRC-8 (RFC 9639 §9.1): four fixed bytes, a coded number
/// of up to seven, an uncommon block size and an uncommon sample rate of up to two each, and the CRC.
const FLAC_HEADER_BYTES: usize = 16;

/// The first `n` bytes of sample `i` of track `ti` as [`MkvFile::read_sample`] returns it (all of
/// it when it is shorter), without reading the rest; `None` when there is no such sample or its
/// frames can't be read in place, the reader's error when the read fails.
fn sample_head(file: &MkvFile, bytes: &crate::Src, ti: usize, i: usize, n: usize) -> std::io::Result<Option<Vec<u8>>> {
    let Some(t) = file.tracks.get(ti) else { return Ok(None) };
    let Some(s) = t.samples.get(i) else { return Ok(None) };
    if !t.frames_readable() {
        return Ok(None);
    }
    let mut head = t.frame_prefix(u64::from(s.size));
    let at = head.len();
    head.resize(at + n.saturating_sub(at).min(s.size as usize), 0);
    bytes.0.read_at(s.offset, &mut head[at..])?;
    Ok(Some(head))
}

/// The parsed `OpusHead` of an `A_OPUS` track.
fn opus_head(c: &Codec) -> Option<craft_audio::opus::OpusHead> {
    match c {
        Codec::Opus { head } => craft_audio::opus::OpusHead::parse(head).ok(),
        _ => None,
    }
}

/// Seconds per track timestamp unit as a rational.
fn tb(t: &filmcraft_matroska::Track) -> (i64, i64) {
    (t.timebase.0.max(1) as i64, t.timebase.1.max(1) as i64)
}

fn to_tick(t: &filmcraft_matroska::Track, pts: i64) -> Tick {
    let (n, d) = tb(t);
    Tick::from_rational(pts, n, d)
}

/// A time as the track timestamp to look a frame up by: rounded to the nearest tick, as muxers
/// round frame times to `TimestampScale` (usually 1 ms). Flooring skipped every frame whose
/// timestamp was rounded up (every third frame at 30 fps). See [`crate::gop::lookup_time`] for
/// `snap`, timestamp units as long as a frame.
fn from_tick(t: &filmcraft_matroska::Track, rate: FrameRate, time: Tick, snap: bool) -> i64 {
    let (n, d) = tb(t);
    crate::gop::lookup_time(time, n, d, rate, snap)
}

/// VP9 configuration from the Matroska `CodecPrivate` feature list (ID / length / value triples:
/// 1 profile, 2 level, 3 bit depth, 4 chroma subsampling) and the track's `Colour`.
fn vp9_config(private: &[u8], v: Option<&filmcraft_matroska::VideoInfo>) -> VpcConfig {
    let features = filmcraft_matroska::vp9_features(private);
    let mut c = VpcConfig {
        profile: features.profile,
        level: features.level,
        bit_depth: features.bit_depth,
        chroma_subsampling: features.chroma_subsampling,
        colour_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        ..Default::default()
    };
    if let Some(col) = v.and_then(|v| v.color.as_ref()) {
        if let Some(t) = col.transfer_characteristics {
            c.transfer_characteristics = t as u8;
        }
        if let Some(pr) = col.primaries {
            c.colour_primaries = pr as u8;
        }
        if let Some(m) = col.matrix_coefficients {
            c.matrix_coefficients = m as u8;
        }
        c.full_range = col.full_range();
    }
    c
}

/// The CodecID of video described as QuickTime files describe it.
const QUICKTIME: &str = "V_QUICKTIME";

fn sample_entry(c: &Codec, private: &[u8], v: Option<&filmcraft_matroska::VideoInfo>, w: u16, h: u16) -> Option<SampleEntry> {
    Some(match c {
        Codec::Vp8 => SampleEntry::video(FourCc(*b"vp08"), CodecConfig::Unknown { fourcc: FourCc(*b"vp08"), raw: Vec::new() }, w, h),
        Codec::Vp9 { private } => SampleEntry::video(FourCc(*b"vp09"), CodecConfig::Vp9(vp9_config(private, v)), w, h),
        Codec::Av1 { av1c } => SampleEntry::video(FourCc(*b"av01"), CodecConfig::Av1(filmcraft_isobmff::Av1Config::parse(av1c).unwrap_or_default()), w, h),
        Codec::Apv { apvc } => SampleEntry::apv(filmcraft_isobmff::ApvConfig::parse(apvc).unwrap_or_default(), w, h),
        Codec::Avc { avcc } => SampleEntry::avc(AvcConfig::parse(avcc).ok()?, w, h),
        Codec::Hevc { hvcc } => SampleEntry::hevc(HevcConfig::parse(hvcc).ok()?, w, h),
        Codec::ProRes { fourcc } => SampleEntry::prores(FourCc(fourcc.unwrap_or(*b"apcn")), w, h),
        Codec::Mjpeg => SampleEntry::jpeg(w, h),
        // the sample description of a QuickTime file: what ffmpeg writes for DNxHR, Cinepak and Hap
        Codec::Other(id) if id == QUICKTIME => SampleEntry::from_quicktime_private(private, w, h).ok()?,
        // MPEG-1/2 video: the factory finds `mp2v` (CodecPrivate holds the sequence header)
        Codec::Other(id) if id == "V_MPEG2" || id == "V_MPEG1" => {
            SampleEntry::video(FourCc(*b"mp2v"), CodecConfig::Unknown { fourcc: FourCc(*b"mp2v"), raw: private.to_vec() }, w, h)
        }
        _ => return None,
    })
}

/// HDR static metadata from the Matroska `Colour` element.
fn hdr_metadata(c: &filmcraft_matroska::Color) -> Option<filmcraft_color::HdrMetadata> {
    if c.mastering.is_none() && c.max_cll.is_none() && c.max_fall.is_none() {
        return None;
    }
    let nz = |v: f64| (v > 0.0).then_some(v as f32);
    Some(filmcraft_color::HdrMetadata {
        mastering_max_nits: c.mastering.as_ref().and_then(|m| nz(m.luminance_max)),
        mastering_min_nits: c.mastering.as_ref().map(|m| m.luminance_min as f32),
        max_cll: c.max_cll.and_then(|v| nz(v as f64)),
        max_fall: c.max_fall.and_then(|v| nz(v as f64)),
    })
}

/// Colour of a video track: the `Colour` element wins; what it leaves unspecified, or all of it
/// when there is none, comes from the stream's own description (the SPS VUI in an `avcC` /
/// `hvcC`, the sequence header in an `av1C`, or either in the first block, read with `first_sample`:
/// [`crate::stream_color::stated_by_stream`]), then from the base layer that the Dolby Vision record
/// `dolby_vision` names; the rest defaults by frame size, as the second value says. The flag says
/// whether `Colour` or the record signals anything that overrides the decoder.
fn color_of(
    v: &filmcraft_matroska::VideoInfo,
    w: u32,
    h: u32,
    entry: Option<&filmcraft_isobmff::SampleEntry>,
    dolby_vision: Option<DolbyVisionSummary>,
    first_sample_size: u64,
    first_sample: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> crate::Result<(ColorInfo, filmcraft_color::ColorAssumed, bool)> {
    // H.273 code points; `Range`: 1 broadcast (limited), 2 full, 0 / 3 not signalled here
    let code = |c: Option<u64>| c.unwrap_or(2);
    let container = v.color.as_ref().map(|col| {
        let range = match col.range {
            Some(1) => Some(false),
            Some(2) => Some(true),
            _ => None,
        };
        ColorCodes::from_wide(code(col.primaries), code(col.transfer_characteristics), code(col.matrix_coefficients), range)
    });
    let explicit = container
        .is_some_and(|c| crate::stream_color::matrix_from_code(c.matrix).is_some() || Transfer::from_code(c.transfer).is_some() || c.full_range == Some(true));
    let stream = match entry.map(|e| &e.codec) {
        Some(codec) => crate::stream_color::stated_by_stream(
            codec,
            container,
            crate::stream_color::from_codec_config(codec),
            dolby_vision,
            first_sample_size,
            first_sample,
        )?,
        None => None,
    };
    let mut sources: Vec<ColorCodes> = [container, stream].into_iter().flatten().collect();
    let explicit = crate::stream_color::add_base_layer(&mut sources, dolby_vision) || explicit;
    Ok((crate::stream_color::resolve(w, h, &sources), crate::stream_color::assumed(&sources), explicit))
}

/// The name of video track `t`'s codec. A `V_QUICKTIME` track is named by its sample description, as the same
/// video in a MOV is.
fn video_label(t: &filmcraft_matroska::Track, entry: Option<&SampleEntry>) -> String {
    match (&t.codec, entry) {
        (Codec::Other(id), Some(e)) if id == QUICKTIME => crate::mp4::codec_label(&e.codec),
        (c, _) => codec_label(c),
    }
}

fn codec_label(c: &Codec) -> String {
    match c {
        Codec::Avc { .. } => "H.264".into(),
        Codec::Hevc { .. } => "HEVC".into(),
        Codec::Vp8 => "VP8".into(),
        Codec::Vp9 { .. } => "VP9".into(),
        Codec::Av1 { .. } => "AV1".into(),
        Codec::Apv { apvc } => match filmcraft_isobmff::ApvConfig::parse(apvc).ok().and_then(|a| craft_video::apv::Profile::from_idc(a.profile_idc)) {
            Some(p) => p.name().into(),
            None => "APV".into(),
        },
        Codec::ProRes { .. } => "Apple ProRes".into(),
        Codec::Mjpeg => "Motion JPEG".into(),
        Codec::Aac { .. } => "AAC".into(),
        Codec::Opus { .. } => "Opus".into(),
        Codec::Vorbis { .. } => "Vorbis".into(),
        Codec::Flac { .. } => "FLAC".into(),
        Codec::Pcm { bits, float, .. } => format!("PCM {bits}-bit{}", if *float { " float" } else { "" }),
        Codec::Mp3 => "MP3".into(),
        Codec::Mp2 | Codec::Mp1 => "MPEG Audio".into(),
        Codec::Other(id) if id == "V_MPEG2" => "MPEG-2 Video".into(),
        Codec::Other(id) if id == "V_MPEG1" => "MPEG-1 Video".into(),
        Codec::Other(id) if id.starts_with("A_DTS") => "DTS".into(),
        Codec::Other(id) if id == "A_TRUEHD" => "Dolby TrueHD".into(),
        other => other.name().to_string(),
    }
}

/// Whether the audio of codec `c` decodes: PCM directly, the rest through
/// [`MkvSource::audio_decoder`] (keep the two in step).
fn audio_decodable(c: &Codec) -> bool {
    match c {
        Codec::Pcm { .. } | Codec::Aac { .. } | Codec::Opus { .. } | Codec::Mp3 | Codec::Mp2 | Codec::Mp1 | Codec::Ac3 | Codec::Eac3 | Codec::Flac { .. } => {
            true
        }
        Codec::Vorbis { headers } => headers.len() == 3,
        _ => false,
    }
}

impl MkvSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    /// Open from a random-access reader: only the index is read now, samples on demand.
    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let bytes = crate::Src(reader);
        let mut file = filmcraft_matroska::open(&bytes).map_err(|e| CodecError::Container(e.to_string()))?;
        let vtrack = file.tracks.iter().position(|t| t.kind == TrackKind::Video && !t.samples.is_empty());
        // every audio track is a stream (the track count comes from the file: capped)
        let atracks: Vec<usize> = file
            .tracks
            .iter()
            .enumerate()
            // A track whose advertised dimensions are refused is no stream at all, so `atracks[k]` and
            // `info.audio_streams[k]` stay the same track.
            .filter(|(_, t)| t.kind == TrackKind::Audio && !t.samples.is_empty() && audio_info(t).is_some())
            .map(|(i, _)| i)
            .take(filmcraft_media::MAX_AUDIO_STREAMS)
            .collect();
        if vtrack.is_none() && atracks.is_empty() {
            return Err(CodecError::Unsupported("no playable tracks".into()));
        }
        let main = vtrack.or(atracks.first().copied());
        // The Segment's end (`Info/Duration` or the last sample), in Segment time.
        let segment_end = match file.duration_ns() {
            Some(ns) => Tick::from_rational(i64::try_from(ns).unwrap_or(i64::MAX), 1, 1_000_000_000),
            None => main.and_then(|i| track_end(&file, i)).map(|(end, t)| to_tick(t, end)).unwrap_or_default(),
        };
        // Media time zero is the first picture (or sound): the streams start at their common origin.
        let origin = media_origin(&file, vtrack, &atracks);
        rebase(&mut file, origin);
        // `Info/Duration` is the Segment's end: the media lasts from the origin to there (never less
        // than its main track's samples).
        let duration = match main.and_then(|i| track_end(&file, i)) {
            Some((end, t)) if origin > 0 => {
                let (n, d) = tb(t);
                (segment_end - Tick::from_rational(origin, n, d)).max(to_tick(t, end))
            }
            _ => segment_end,
        };
        let mut explicit_color = None;
        let mut ventry = None;
        // display rotation from the track's Projection (portrait phone video is stored landscape)
        let rotation = vtrack.and_then(|i| file.tracks[i].video.as_ref()).and_then(|v| v.display_rotation()).unwrap_or(0);
        let video = vtrack.map(|i| -> crate::Result<VideoStreamInfo> {
            let t = &file.tracks[i];
            let v = t.video.clone().unwrap_or_default();
            let (w, h) = (v.pixel_width, v.pixel_height);
            let rate = match t.default_duration_ns {
                Some(ns) if ns > 0 => FrameRate::from_f64(1e9 / ns as f64),
                _ => {
                    // blocks are stored in decode order: with B-frames, neighbours in the file are
                    // up to a few frames apart, so step between presentation times (#923)
                    let mut pts: Vec<i64> = t.samples.iter().take(241).map(|s| s.pts).collect();
                    pts.sort_unstable();
                    let mut d: Vec<i64> = pts.windows(2).map(|p| p[1].saturating_sub(p[0])).filter(|d| *d > 0).collect();
                    d.sort_unstable();
                    let (n, dd) = tb(t);
                    let step = d.get(d.len() / 2).copied().unwrap_or(1).max(1) as f64 * n as f64 / dd as f64;
                    FrameRate::from_f64(1.0 / step)
                }
            };
            ventry = sample_entry(&t.codec, &t.codec_private, t.video.as_ref(), w as u16, h as u16);
            // as the decoder gets it: lacing split, stripped headers put back
            let first_sample_size = t.sample_size(0).unwrap_or(0);
            let first_sample = || {
                file.read_sample(&bytes, i, 0).map_err(|e| match e {
                    filmcraft_matroska::Error::Io(e) => e,
                    e => std::io::Error::other(e.to_string()),
                })
            };
            let (color, assumed, explicit) = color_of(&v, w, h, ventry.as_ref(), t.dolby_vision, first_sample_size, first_sample)?;
            if explicit {
                explicit_color = Some(color);
            }
            let secs = duration.seconds();
            let bitrate = (secs > 0.0).then(|| (t.samples.iter().map(|s| s.size as u64).sum::<u64>() as f64 * 8.0 / secs) as u64);
            let ((w, h), par) = if rotation % 2 == 1 { ((h, w), (v.pixel_aspect().1, v.pixel_aspect().0)) } else { ((w, h), v.pixel_aspect()) };
            let mut info = VideoStreamInfo {
                width: w,
                height: h,
                frame_rate: rate,
                par,
                codec: video_label(t, ventry.as_ref()),
                pixel_format: String::new(),
                color,
                has_alpha: v.alpha_mode != 0,
                bitrate,
                hdr: v.color.as_ref().and_then(hdr_metadata),
                color_assumed: Some(assumed),
                // the track played's own, not the first video track's: a file can declare video
                // tracks that hold no blocks
                dolby_vision: t.dolby_vision,
                dolby_vision_switches: false,
            };
            // as for a MOV, a first frame over the size limit is damage and is not read
            if ventry.as_ref().is_some_and(|e| matches!(e.codec, CodecConfig::Dnx { .. }))
                && first_sample_size <= crate::MAX_SAMPLE_BYTES
                && let Some(d) = crate::unless_fetching(first_sample())?
            {
                crate::mp4::describe_dnx(&mut info, &d);
            }
            Ok(info)
        });
        let video = video.transpose()?;
        let audio_streams: Vec<AudioStreamInfo> = atracks.iter().filter_map(|&i| file.tracks.get(i)).filter_map(audio_info).collect();
        let info = MediaInfo {
            name: name.to_string(),
            kind: if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly },
            duration,
            video,
            audio_streams,
            container: if file.is_webm() { "WebM".into() } else { "Matroska".into() },
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: Some(bytes.0.len()),
        };
        // `info.audio_streams[k]` was made from `atracks[k]`, so the two stay index-aligned
        let mut audios = Vec::new();
        for (&i, ainfo) in atracks.iter().zip(&info.audio_streams) {
            let Some(t) = file.tracks.get(i) else { continue };
            let rate = ainfo.sample_rate as i64;
            // a FLAC frame header or the start of a Vorbis packet still being fetched fails the
            // open, to be retried; any other `audio_starts` error (Opus packet or first-packet
            // sizing read) likewise fails the open
            let starts = audio_starts(&file, &bytes, i, rate, ainfo.channels)?;
            let preroll = match t.codec {
                Codec::Opus { .. } => {
                    let container = (t.seek_pre_roll_ns as u128 * rate as u128).div_ceil(1_000_000_000) as i64;
                    container.max(crate::audio::OPUS_PRE_ROLL as i64 * rate / 48_000)
                }
                _ => 0,
            };
            let state = Mutex::new(AudioState { decoder: None, packets: HashMap::new(), order: Vec::new(), last_decoded: None, bytes: 0 });
            audios.push(MkvAudio { track: i, state, starts, preroll });
        }
        let file = Arc::new(file);
        let alpha = vtrack.and_then(|i| crate::webm_alpha::AlphaLayer::new(bytes.clone(), file.clone(), i)).map(Arc::new);
        let snap = vtrack.zip(info.video.as_ref()).is_some_and(|(i, v)| {
            let t = &file.tracks[i];
            let (n, d) = tb(t);
            crate::gop::snap_coarse_units(t.samples.iter().map(|s| s.pts), n, d, v.frame_rate)
        });
        Ok(Self { info, bytes, file, vtrack, ventry, video: GopCache::new(explicit_color).with_rotation(rotation), snap, alpha, audios })
    }

    fn read(&self, track: usize, i: usize) -> crate::Result<Vec<u8>> {
        self.file.read_sample(&self.bytes, track, i).map_err(|e| CodecError::Container(e.to_string()))
    }

    /// Whether sample `i` of a VP8 track is a hidden frame (`show_frame` 0, RFC 6386 9.1): only the
    /// first byte of the frame is read.
    fn vp8_hidden(&self, track: usize, i: usize) -> bool {
        let Some(t) = self.file.tracks.get(track) else { return false };
        let Some(s) = t.samples.get(i) else { return false };
        let first = match t.frame_prefix(u64::from(s.size)).first() {
            Some(&b) => Some(b),
            None => {
                let mut b = [0u8; 1];
                (s.size > 0 && self.bytes.0.read_at(s.offset, &mut b).is_ok()).then_some(b[0])
            }
        };
        first.is_some_and(|b| b & 0x10 == 0)
    }

    fn audio_decoder(&self, c: &Codec, rate: u32) -> crate::Result<PacketDecoder> {
        use symphonia::core::codecs::{CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_VORBIS};
        match c {
            Codec::Aac { asc } => PacketDecoder::aac(asc, rate),
            Codec::Opus { head } => PacketDecoder::opus(craft_audio::opus::OpusHead::parse(head).map_err(|e| CodecError::Unsupported(format!("Opus: {e}")))?),
            Codec::Mp3 => PacketDecoder::new(CODEC_TYPE_MP3, rate, None),
            Codec::Mp2 => PacketDecoder::mpeg_audio(2, rate),
            Codec::Mp1 => PacketDecoder::mpeg_audio(1, rate),
            Codec::Ac3 | Codec::Eac3 => PacketDecoder::ac3(),
            // symphonia wants the STREAMINFO block body: skip `fLaC` + the 4-byte block header.
            Codec::Flac { private } => PacketDecoder::new(CODEC_TYPE_FLAC, rate, private.get(8..42).map(<[u8]>::to_vec)),
            Codec::Vorbis { headers } if headers.len() == 3 => {
                let mut extra = headers[0].clone();
                extra.extend_from_slice(&headers[2]);
                PacketDecoder::new(CODEC_TYPE_VORBIS, rate, Some(extra))
            }
            other => Err(CodecError::Unsupported(format!("{} audio (FilmCraft has no decoder for it)", codec_label(other)))),
        }
    }

    /// Decoded packet `i` of audio stream `a` (`ainfo` is its `AudioStreamInfo`; `st` its decoder state).
    fn audio_packet(&self, a: &MkvAudio, ainfo: &AudioStreamInfo, st: &mut AudioState, i: usize) -> crate::Result<Arc<Vec<Vec<f32>>>> {
        if let Some(p) = st.packets.get(&i) {
            return Ok(p.clone());
        }
        let ti = a.track;
        let track = self.file.tracks.get(ti).ok_or_else(|| CodecError::Unsupported("no audio track".into()))?;
        let pk_start = a.starts.get(i).copied().ok_or_else(|| CodecError::Container("audio packet out of range".into()))?;
        let data = self.read(ti, i)?;
        // false when an ordinary I/O pre-roll read failed: the packet is concealed for this request
        // without caching, while a deferred web read stops the request immediately (#5014)
        let mut primed = true;
        let decoded = match &track.codec {
            Codec::Pcm { float, big_endian, bits } => {
                let cfg = PcmConfig {
                    bits: *bits,
                    float: *float,
                    big_endian: *big_endian,
                    signed: *bits > 8,
                    channels: ainfo.channels,
                    sample_rate: ainfo.sample_rate as f64,
                };
                decode_pcm(&data, &cfg)
            }
            c => {
                if st.decoder.is_none() {
                    st.decoder = Some(self.audio_decoder(c, ainfo.sample_rate)?);
                }
                // Non-sequential access: reset and prime with the preceding packets (codec pre-roll:
                // one packet, or `SeekPreRoll` worth for Opus).
                if st.last_decoded.is_none_or(|l| l + 1 != i) {
                    st.last_decoded = None;
                    let d = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
                    d.reset();
                    let from = if a.preroll > 0 {
                        a.starts.partition_point(|&x| x <= pk_start.saturating_sub(a.preroll)).saturating_sub(1)
                    } else {
                        i.saturating_sub(1)
                    };
                    for j in from..i {
                        match crate::audio::read_preroll(|| self.read(ti, j))? {
                            Some(prev) => {
                                if let Err(e) = d.decode(&prev, 0) {
                                    log::debug!("track {ti}: audio priming packet {j} failed: {e:?}");
                                }
                            }
                            None => {
                                log::debug!("track {ti}: audio priming packet {j} unreadable");
                                primed = false;
                            }
                        }
                    }
                }
                let r = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?.decode(&data, pk_start.max(0) as u64);
                match r {
                    Ok(samples) => {
                        st.last_decoded = primed.then_some(i);
                        samples
                    }
                    Err(_) => {
                        // The failed packet may have advanced the decoder: forget the position so
                        // the next request resets and primes again instead of decoding on from a
                        // half-consumed state.
                        st.last_decoded = None;
                        return Err(CodecError::Decode("failed to decode audio packet".into()));
                    }
                }
            }
        };
        let p = Arc::new(decoded);
        if primed {
            crate::audio::cache_packet(&mut st.packets, &mut st.order, &mut st.bytes, i, &p);
        }
        Ok(p)
    }
}

/// The Matroska video track as a [`VideoSamples`] table.
struct MkvVideo<'a> {
    src: &'a MkvSource,
    track: usize,
}

impl VideoSamples for MkvVideo<'_> {
    fn count(&self) -> usize {
        self.src.file.tracks[self.track].samples.len()
    }
    fn pts(&self, i: usize) -> i64 {
        self.src.file.tracks[self.track].samples[i].pts
    }
    fn sync_before(&self, i: usize) -> usize {
        self.src.file.tracks[self.track].sync_sample_before(i)
    }
    fn sample_at(&self, t: i64) -> Option<usize> {
        let track = &self.src.file.tracks[self.track];
        let i = track.sample_at_pts(t)?;
        if !matches!(track.codec, Codec::Vp8) {
            return Some(i);
        }
        // VP8 has no superframes: an encoder stores a hidden (altref) frame as a block of its own
        // with the time of the frame that follows it, which vpxenc moves 1 ms later. The hidden
        // frame shows nothing, so its time asks for that next shown frame (as decoders that pass
        // the two on as one packet show it).
        let mut k = i;
        while k + 1 < track.samples.len() && k < i + 8 && self.src.vp8_hidden(self.track, k) {
            k += 1;
        }
        Some(k)
    }
    fn read(&self, i: usize) -> crate::Result<Vec<u8>> {
        self.src.read(self.track, i)
    }
    fn sample_size(&self, i: usize) -> Option<u64> {
        // the size `read` returns: the stored size plus the header-stripping or ProRes prefix
        self.src.file.tracks.get(self.track)?.sample_size(i)
    }
    fn make_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(make_video_decoder)
    }
    fn make_exact_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(crate::exact_video_decoder)
    }
}

impl MkvVideo<'_> {
    /// The track's decoder, with `registered` making the colour decoder from the registered
    /// factories ([`make_video_decoder`], or [`crate::exact_video_decoder`] for exact pictures).
    fn decoder(&self, registered: fn(&SampleEntry) -> crate::Result<Box<dyn VideoDecoder>>) -> crate::Result<Box<dyn VideoDecoder>> {
        let Some(e) = &self.src.ventry else {
            return Err(CodecError::Unsupported(format!("no decoder for {} video", codec_label(&self.src.file.tracks[self.track].codec))));
        };
        let color = registered(e)?;
        let Some(layer) = &self.src.alpha else { return Ok(color) };
        // the alpha layer always goes through our own decoder (it is luma only)
        match crate::software_video_decoder(e) {
            Ok(alpha) => {
                let tolerance = color.tolerance();
                let both: Box<dyn VideoDecoder> = Box::new(crate::webm_alpha::AlphaDecoder::new(color, alpha, layer.clone()));
                // the colour planes are still the registered decoder's
                Ok(if tolerance { Box::new(crate::video::WithTolerance(both)) } else { both })
            }
            Err(_) => Ok(color),
        }
    }
}

impl MediaSource for MkvSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        let ti = self.vtrack.ok_or(MediaError::NoStream("video"))?;
        let t = req.time.max(Tick::ZERO);
        let rate = self.info.video.as_ref().map(|v| v.frame_rate).unwrap_or_default();
        let target = from_tick(&self.file.tracks[ti], rate, t, self.snap);
        let late = filmcraft_media::cancel::catch_up().map(|m| from_tick(&self.file.tracks[ti], rate, t - m, self.snap));
        Ok(self.video.frame_late(&MkvVideo { src: self, track: ti }, target, late)?)
    }

    /// The frame as decoded, with the track's display rotation left to the caller (#3467).
    fn video_frame_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8), MediaError> {
        let ti = self.vtrack.ok_or(MediaError::NoStream("video"))?;
        let t = req.time.max(Tick::ZERO);
        let rate = self.info.video.as_ref().map(|v| v.frame_rate).unwrap_or_default();
        let target = from_tick(&self.file.tracks[ti], rate, t, self.snap);
        let late = filmcraft_media::cancel::catch_up().map(|m| from_tick(&self.file.tracks[ti], rate, t - m, self.snap));
        Ok(self.video.frame_late_unturned(&MkvVideo { src: self, track: ti }, target, late)?)
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        self.audio_stream(0, start, frames, sample_rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let a = self.audios.get(stream).ok_or(MediaError::NoStream("audio"))?;
        let n_packets = self.file.tracks.get(a.track).ok_or(MediaError::NoStream("audio"))?.samples.len();
        let ainfo = self.info.audio_streams.get(stream).ok_or(MediaError::NoStream("audio"))?;
        let src_rate = ainfo.sample_rate;
        let ch = ainfo.channels.max(1) as usize;
        let source_frames = filmcraft_media::resample_source_frames(frames, src_rate, sample_rate)?;
        let need = source_frames.checked_add(2).ok_or_else(|| MediaError::Decode("audio source window overflows".into()))?;
        filmcraft_media::validate_audio_buffer_shape(ch, need)?;
        filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
        let ratio = src_rate as f64 / sample_rate as f64;
        let s0 = (start as f64 * ratio).floor() as i64;
        let need_i64 = i64::try_from(need).unwrap_or(i64::MAX);
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need]; ch];
        let mut st = a.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = a.starts.partition_point(|&x| x <= s0).saturating_sub(1);
        while i < n_packets {
            let Some(&pk_start) = a.starts.get(i) else { break };
            if pk_start >= s0.saturating_add(need_i64) {
                break;
            }
            let pk = self.audio_packet(a, ainfo, &mut st, i)?;
            for (c, dst) in src.iter_mut().enumerate() {
                let Some(chan) = pk.get(c.min(pk.len().saturating_sub(1))) else { continue };
                for (k, v) in chan.iter().enumerate() {
                    let pos = pk_start + k as i64 - s0;
                    if pos >= 0 && (pos as usize) < dst.len() {
                        dst[pos as usize] = *v;
                    }
                }
            }
            i += 1;
        }
        drop(st);
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        filmcraft_media::resample_window_into(&src, s0, src_rate, start, sample_rate, &mut out.channels);
        Ok(out)
    }
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(&bytes) {
        return None;
    }
    Some(MkvSource::open(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// [`filmcraft_media::ReaderOpener`] for Matroska/WebM.
pub fn reader_opener(name: &str, head: &[u8], reader: &filmcraft_media::SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(head) {
        return None;
    }
    Some(MkvSource::open_reader(name, reader.clone()).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

#[cfg(test)]
mod multi_audio_tests {
    use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
    use filmcraft_media::MediaSource;

    #[test]
    fn every_audio_track_is_inspected_and_decoded_independently() {
        let tracks: Vec<TrackSpec> = [(48_000.0, "first"), (24_000.0, "second")]
            .into_iter()
            .map(|(rate, name)| {
                let mut t = TrackSpec::new(TrackKind::Audio, "A_PCM/INT/LIT");
                t.audio = Some((rate, 1, Some(16)));
                t.name = Some(name.into());
                t
            })
            .collect();
        let mut writer = MkvWriter::new(std::io::Cursor::new(Vec::new()), tracks, MuxOptions::default()).unwrap();
        for (stream, value) in [(0, 8192i16), (1, -16384)] {
            let data: Vec<u8> = (0..100).flat_map(|_| value.to_le_bytes()).collect();
            writer.write_frame(stream, 0, true, &data, Some(4_000_000)).unwrap();
        }
        let source = super::MkvSource::open("two.mkv", writer.finish().unwrap().into_inner().into()).unwrap();
        assert_eq!(source.info().audio_streams.iter().map(|a| a.sample_rate).collect::<Vec<_>>(), vec![48_000, 24_000]);
        let primary = source.audio(0, 50, 48_000).unwrap();
        let secondary = source.audio_stream(1, 0, 50, 48_000).unwrap();
        assert!((primary.channels[0][20] - 0.25).abs() < 0.001);
        assert!((secondary.channels[0][20] + 0.5).abs() < 0.001);
        assert!(source.audio_stream(2, 0, 50, 48_000).is_err());
    }

    /// Resampled audio must not depend on where a read starts (#4673).
    #[test]
    fn resampled_audio_does_not_depend_on_the_read_cuts() {
        // 32-bit float samples: a coarser source (16-bit) hides a one-ulp change of a weight
        let mut t = TrackSpec::new(TrackKind::Audio, "A_PCM/FLOAT/IEEE");
        t.audio = Some((48_000.0, 1, Some(32)));
        let mut writer = MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![t], MuxOptions::default()).unwrap();
        let signs = filmcraft_testkit::cuts::signs(filmcraft_testkit::cuts::SOURCE_SAMPLES, 1);
        for (k, second) in signs.chunks(48_000).enumerate() {
            let pcm: Vec<u8> = second.iter().flat_map(|v| v.to_le_bytes()).collect();
            let ns = i64::try_from(k).unwrap() * 1_000_000_000;
            writer.write_frame(0, ns, true, &pcm, Some(1_000_000_000)).unwrap();
        }
        let source = super::MkvSource::open("tone.mkv", writer.finish().unwrap().into_inner().into()).unwrap();
        filmcraft_testkit::cuts::assert_cut_independent("mkv 48 kHz at 1999 Hz", 1_000, filmcraft_testkit::cuts::FRAMES, |s, n| {
            source.audio(s, n, filmcraft_testkit::cuts::RATE).unwrap().channels
        });
    }
}

#[cfg(test)]
mod origin_tests {
    use filmcraft_frame::PixelData;
    use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
    use filmcraft_media::{FrameRequest, MediaSource};
    use filmcraft_time::Tick;

    /// A flat grey Motion-JPEG picture: its level says which frame it is.
    fn picture(k: u8) -> Vec<u8> {
        let img = image::GrayImage::from_pixel(16, 16, image::Luma([20 + 20 * k]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).encode_image(&img).unwrap();
        out
    }

    /// Video taken from a QuickTime file (`V_QUICKTIME`) decodes and is named as in a MOV. It failed with
    /// "no decoder for V_QUICKTIME video".
    #[test]
    fn a_quicktime_description_picks_the_decoder_a_mov_does() {
        let mut v = TrackSpec::new(TrackKind::Video, "V_QUICKTIME");
        v.video_size = Some((16, 16));
        v.default_duration_ns = Some(40_000_000);
        // as ffmpeg writes it: the size, the FourCC and fixed fields of zeros
        v.codec_private = [&90u32.to_be_bytes(), b"jpeg".as_slice(), &[0; 82]].concat();
        let mut w = MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![v], MuxOptions::default()).unwrap();
        w.write_frame(0, 0, true, &picture(5), None).unwrap();
        let src = super::MkvSource::open("quicktime.mkv", w.finish().unwrap().into_inner().into()).unwrap();
        assert_eq!(src.info().video.as_ref().map(|v| v.codec.as_str()), Some("mjpeg"), "its name in a MOV");
        let f = src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        assert_eq!((f.width, f.height), (16, 16));
    }

    /// #715: a remux that keeps its source's timestamps (first picture at 1.48 s, sound 0.2 s after
    /// it) starts at its first picture, lasts as long as its pictures, and keeps the sound's delay.
    /// It repeated picture 0 until 1.48 s, and the clip ran to the Segment's absolute end.
    #[test]
    fn timestamp_preserving_remux_starts_at_the_first_picture() {
        let mut v = TrackSpec::new(TrackKind::Video, "V_MJPEG");
        v.video_size = Some((16, 16));
        v.default_duration_ns = Some(40_000_000);
        let mut a = TrackSpec::new(TrackKind::Audio, "A_PCM/INT/LIT");
        a.audio = Some((48_000.0, 1, Some(16)));
        let mut w = MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![v, a], MuxOptions::default()).unwrap();
        for k in 0..10u8 {
            let pts = 1_480_000_000 + i64::from(k) * 40_000_000;
            w.write_frame(0, pts, true, &picture(k), None).unwrap();
            if k == 5 {
                let pcm: Vec<u8> = (0..960).flat_map(|_| 16_384i16.to_le_bytes()).collect();
                w.write_frame(1, 1_680_000_000, true, &pcm, Some(20_000_000)).unwrap();
            }
        }
        let src = super::MkvSource::open("shifted.mkv", w.finish().unwrap().into_inner().into()).unwrap();
        assert_eq!(src.info().duration, Tick::from_rational(10, 1, 25), "ten pictures at 25 fps");
        let level = |k: i64| {
            let f = src.video_frame(FrameRequest::full(Tick::from_rational(k, 1, 25))).unwrap();
            let PixelData::Rgba8(px) = &f.data else { panic!("MJPEG decodes to RGBA8") };
            px[0]
        };
        let seen: Vec<u8> = (0..10).map(level).collect();
        assert!(seen.windows(2).all(|p| p[0] < p[1]), "one picture per frame, in order: {seen:?}");
        let sound = src.audio(0, 48_000 * 2 / 5, 48_000).unwrap();
        assert!(sound.channels[0][9_590].abs() < 0.001, "silent before the delay");
        assert!((sound.channels[0][9_610] - 0.5).abs() < 0.001, "sound 0.2 s after the first picture");
    }
}

#[cfg(test)]
mod vp9_feature_compat_tests {
    use std::sync::Arc;

    #[test]
    fn codec_private_keeps_defaults_after_a_truncated_feature() {
        let config = super::vp9_config(&[1, 1, 2, 3, 1, 10, 4, 2, 9], None);
        assert_eq!((config.profile, config.level, config.bit_depth, config.chroma_subsampling), (2, 0, 10, 0));
    }

    /// A Matroska file of one audio track with one sample, and the offset of that sample's data.
    fn audio_mkv(codec: &str, head: &[u8], data: &[u8]) -> (Arc<[u8]>, u64) {
        use std::io;

        use craft_media::matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};

        let mut track = TrackSpec::new(TrackKind::Audio, codec);
        track.codec_private = head.to_vec();
        track.audio = Some((48_000.0, 1, None));
        let mut w = MkvWriter::new(io::Cursor::new(Vec::new()), vec![track], MuxOptions::default()).unwrap();
        w.write_frame(0, 0, true, data, Some(10_000_000)).unwrap();
        let bytes: Arc<[u8]> = w.finish().unwrap().into_inner().into();
        let offset = filmcraft_matroska::open(&bytes[..]).unwrap().tracks[0].samples[0].offset;
        (bytes, offset)
    }

    /// Reads `data`, failing a read that starts at `fail_on`.
    struct FailingReader {
        data: Arc<[u8]>,
        fail_on: Option<u64>,
    }
    impl filmcraft_media::ByteReader for FailingReader {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if self.fail_on == Some(off) {
                return Err(std::io::Error::other("injected read failure"));
            }
            let s = usize::try_from(off).map_err(|_| std::io::Error::from(std::io::ErrorKind::UnexpectedEof))?;
            let slice = self.data.get(s..s + buf.len()).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::UnexpectedEof))?;
            buf.copy_from_slice(slice);
            Ok(())
        }
    }

    #[test]
    fn opus_open_propagates_packet_read_error() {
        let (bytes, packet) = audio_mkv("A_OPUS", b"OpusHead\x01\x01\x00\x00\x80\xbb\x00\x00\x00\x00\x00", &[0x00, 0x00]);
        let failing = Arc::new(FailingReader { data: bytes, fail_on: Some(packet) });
        let err = super::MkvSource::open_reader("fail.webm", failing).err().expect("open must fail when the Opus packet read fails");
        assert!(matches!(err, crate::CodecError::Container(_)), "expected Container error, got {err:?}");
    }

    #[test]
    fn mp3_open_propagates_first_packet_read_error() {
        // A valid MPEG-1 Layer III header (128 kbit/s, 44.1 kHz): a frame size is asked of it.
        let (bytes, packet) = audio_mkv("A_MPEG/L3", &[], &[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0, 0]);
        let failing = Arc::new(FailingReader { data: bytes, fail_on: Some(packet) });
        let err = super::MkvSource::open_reader("fail.mkv", failing).err().expect("open must fail when the MP3 packet read fails");
        assert!(matches!(err, crate::CodecError::Container(_)), "expected Container error, got {err:?}");
    }

    /// A packet decode failure after successful progress is returned to the caller, not
    /// cached as silence: the decoder position is forgotten, and the retry decodes from
    /// reset state like a fresh source would.
    #[test]
    fn a_failed_packet_is_returned_not_cached_and_retries_from_reset() {
        use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
        use filmcraft_media::MediaSource as _;

        let head = b"OpusHead\x01\x01\x00\x00\x80\xbb\x00\x00\x00\x00\x00";
        let mut data = vec![0xF8];
        data.extend(filmcraft_testkit::cuts::noise(120, 6).iter().map(|v| (v * 127.0 + 128.0) as u8));
        let mut track = TrackSpec::new(TrackKind::Audio, "A_OPUS");
        track.codec_private = head.to_vec();
        track.audio = Some((48_000.0, 1, None));
        let mut w = MkvWriter::new(std::io::Cursor::new(Vec::new()), vec![track], MuxOptions::default()).unwrap();
        for k in 0..2 {
            w.write_frame(0, k * 20_000_000, true, &data, Some(20_000_000)).unwrap();
        }
        let bytes: Arc<[u8]> = w.finish().unwrap().into_inner().into();
        let src = super::MkvSource::open("fail-once.mkv", bytes.clone()).unwrap();
        // Packet 0 decodes first, so the decoder has progress (and a position) to lose.
        src.audio(0, 480, 48_000).unwrap();
        {
            let mut st = src.audios[0].state.lock().unwrap();
            assert_eq!(st.last_decoded, Some(0));
            st.decoder.as_mut().expect("decoder after packet 0").fail_next_decode();
        }
        assert!(src.audio(960, 480, 48_000).is_err(), "the decode failure must reach the caller");
        {
            let st = src.audios[0].state.lock().unwrap();
            assert!(!st.packets.contains_key(&1), "the failed packet must not be cached");
            assert_eq!(st.last_decoded, None, "the decoder position must be forgotten for the retry");
        }
        let retried = src.audio(960, 480, 48_000).unwrap();
        let fresh = super::MkvSource::open("fresh.mkv", bytes).unwrap().audio(960, 480, 48_000).unwrap();
        assert_eq!(retried.channels, fresh.channels, "the retry decodes from reset state, like a fresh source");
    }
}
