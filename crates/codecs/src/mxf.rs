//! MXF media source (`craft_media::mxf` demux, GOP-aware video via [`crate::gop`]).
//!
//! - Video: H.264 / AVC-Intra (Annex B byte stream, our decoder), MPEG-2 (D-10 / IMX, XDCAM HD /
//!   HD422; our decoder), VC-3 (DNxHD/DNxHR) and ProRes through the decoder factories. Other
//!   codings (JPEG 2000, DV, MPEG-4 visual…) are identified and reported as unsupported; the file
//!   still opens so its audio can be used.
//! - Presentation order: the index table's temporal offsets; for AVC whose index marks B pictures
//!   but carries no temporal offsets, the picture order counts of the slice headers (8.2.1).
//! - Audio: every PCM sound track (Broadcast Wave / AES3, ST 382; ST 331 AES3 elements in D-10)
//!   at the first track's sample rate is a stream. A saved item or a timeline document can ask for
//!   one stream with every track's channels instead: each track is then read to its own end, except
//!   for older projects, which keep their combined channels cut to the shortest track.
//! - Start timecode: the material package's timecode track.
//! - CinemaDNG (CinemaDNG Image Data Format Specification §7: one frame-wrapped DNG dataset per
//!   edit unit): each picture is developed on its own by `filmcraft-dng` (through
//!   `filmcraft_media::still::dng`, as DNG stills and CinemaDNG folders are) into scene-linear
//!   Rec. 709 float frames; size and pixel format come from the first DNG, not the descriptor.

use std::sync::Arc;

use craft_media::mxf::{Codec, MxfFile, Timecode, TrackKind};
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_isobmff::{FourCc, SampleEntry};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource, VideoStreamInfo};
use filmcraft_time::{FrameRate, Tick};

use crate::gop::{GopCache, VideoSamples};
use crate::video::VideoDecoder;
use crate::{CodecError, make_video_decoder};

pub fn sniff(head: &[u8]) -> bool {
    craft_media::mxf::sniff(head)
}

/// The field order declared in a ProRes picture's frame header. A picture still being fetched
/// (`WouldBlock`) fails the open; one that can't be read says nothing.
fn prores_field_order(file: &MxfFile, bytes: &crate::Src, track: usize) -> crate::Result<Option<filmcraft_media::FieldOrder>> {
    if file.tracks[track].samples.first().is_some_and(|s| u64::from(s.size) > crate::MAX_SAMPLE_BYTES) {
        return Ok(None);
    }
    let sample = match file.read_sample(bytes, track, 0) {
        Err(craft_media::mxf::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => return Err(CodecError::Container(e.to_string())),
        Ok(sample) => sample,
        Err(_) => return Ok(None),
    };
    let Ok(header) = craft_video::prores::probe(&sample) else { return Ok(None) };
    Ok(Some(match header.interlace {
        craft_video::prores::Interlace::Progressive => filmcraft_media::FieldOrder::Progressive,
        craft_video::prores::Interlace::TopFieldFirst => filmcraft_media::FieldOrder::UpperFirst,
        craft_video::prores::Interlace::BottomFieldFirst => filmcraft_media::FieldOrder::LowerFirst,
    }))
}

/// The field order declared in a DNx frame header. A picture still being fetched (`WouldBlock`)
/// fails the open; one that can't be read says nothing. A frame-coded interlaced picture does not
/// declare which field is first.
fn dnx_field_order(file: &MxfFile, bytes: &crate::Src, track: usize) -> crate::Result<Option<filmcraft_media::FieldOrder>> {
    if file.tracks[track].samples.first().is_some_and(|s| u64::from(s.size) > crate::MAX_SAMPLE_BYTES) {
        return Ok(None);
    }
    let sample = match file.read_sample(bytes, track, 0) {
        Err(craft_media::mxf::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => return Err(CodecError::Container(e.to_string())),
        Ok(sample) => sample,
        Err(_) => return Ok(None),
    };
    let Ok(header) = craft_video::dnx::probe(&sample) else { return Ok(None) };
    Ok(match (header.interlaced, header.frame_encoding, header.field) {
        (false, _, _) => Some(filmcraft_media::FieldOrder::Progressive),
        (true, _, craft_video::dnx::FieldCode::Field1) => Some(filmcraft_media::FieldOrder::UpperFirst),
        (true, false, craft_video::dnx::FieldCode::Field2) => Some(filmcraft_media::FieldOrder::LowerFirst),
        (true, _, craft_video::dnx::FieldCode::Field2) => Some(filmcraft_media::FieldOrder::UpperFirst),
        (true, _, craft_video::dnx::FieldCode::Frame) => None,
    })
}

/// CinemaDNG pictures of an MXF file.
struct DngPictures {
    /// Developed pictures by (stored index, reduced-resolution level).
    cache: filmcraft_media::FrameCache<(usize, u8)>,
    settings: filmcraft_media::raw::RawSettings,
    /// The first picture's as-shot white balance (temperature, tint).
    as_shot: Option<(f64, f64)>,
}

pub struct MxfSource {
    info: MediaInfo,
    bytes: crate::Src,
    file: MxfFile,
    vtrack: Option<usize>,
    /// Presentation position of each stored picture (overrides the container's when the order
    /// comes from the bitstream).
    vpts: Vec<i64>,
    /// Display position → stored picture.
    vorder: Vec<usize>,
    /// First presented display position, and the number presented.
    vfirst: i64,
    vcount: i64,
    video: GopCache,
    /// Why the video cannot be decoded (no decoder for the coding).
    unsupported: Option<String>,
    /// MPEG-2: the first sequence header (primes decoders that start without one).
    mpeg2_header: Vec<u8>,
    /// CinemaDNG: every picture is intra coded and developed on its own, outside the GOP cache.
    dng: Option<DngPictures>,
    /// In file order: track, first stored sample frame, presented frames.
    atracks: Vec<(usize, u64, u64)>,
}

/// Picture order counts of AVC access units (Annex B), in stored order, as presentation
/// positions: the rank of (IDR period, POC) (8.2.1.1, picture order count type 0; types 1 and 2
/// never reorder for the streams written by AVC encoders we have seen, so they keep stored order).
///
/// `heads` is consumed one access unit at a time, so a long stream need not hold every head at once.
pub fn avc_presentation_order<H: AsRef<[u8]>>(heads: impl IntoIterator<Item = H>) -> Option<Vec<i64>> {
    use craft_video::h264::decode::params::{Pps, Sps};
    use craft_video::h264::decode::slice::{NalHeader, SliceHeader};
    use filmcraft_bitstream::{annexb_nals, unescape_rbsp};
    let mut spss: Vec<Option<Sps>> = vec![None; 32];
    let mut ppss: Vec<Option<Pps>> = vec![None; 256];
    let (mut prev_msb, mut prev_lsb) = (0i64, 0i64);
    let mut period = 0i64;
    let mut keys: Vec<(i64, i64)> = Vec::new();
    for (i, h) in heads.into_iter().enumerate() {
        let mut key = None;
        for nal in annexb_nals(h.as_ref()) {
            let hdr = match NalHeader::parse(nal[0]) {
                Ok(hdr) => hdr,
                Err(e) => {
                    log::debug!("access unit {i}: skipping NAL with bad header: {e:?}");
                    continue;
                }
            };
            let rbsp = unescape_rbsp(&nal[1..]);
            match hdr.nal_unit_type {
                7 => {
                    let sps = Sps::parse(&rbsp).ok()?;
                    let id = sps.id as usize;
                    *spss.get_mut(id)? = Some(sps);
                }
                8 => {
                    let pps = Pps::parse(&rbsp, &spss).ok()?;
                    let id = pps.id as usize;
                    *ppss.get_mut(id)? = Some(pps);
                }
                1 | 5 => {
                    let mut sps_of = None;
                    let (sh, _, _) = SliceHeader::parse(&rbsp, hdr, |id| {
                        let pps = ppss.get(id as usize).and_then(Option::as_ref).ok_or(craft_video::h264::decode::Error::MissingParameterSet("PPS".into()))?;
                        let sps = spss
                            .get(pps.sps_id as usize)
                            .and_then(Option::as_ref)
                            .ok_or(craft_video::h264::decode::Error::MissingParameterSet("SPS".into()))?;
                        sps_of = Some(sps);
                        Ok((pps, sps))
                    })
                    .ok()?;
                    let sps = sps_of?;
                    if sh.idr {
                        if i > 0 {
                            period += 1;
                        }
                        prev_msb = 0;
                        prev_lsb = 0;
                    }
                    let poc = match sps.pic_order_cnt_type {
                        0 => {
                            let max = 1i64 << sps.log2_max_poc_lsb;
                            let lsb = sh.pic_order_cnt_lsb as i64;
                            let msb = if lsb < prev_lsb && prev_lsb - lsb >= max / 2 {
                                prev_msb + max
                            } else if lsb > prev_lsb && lsb - prev_lsb > max / 2 {
                                prev_msb - max
                            } else {
                                prev_msb
                            };
                            let top = msb + lsb;
                            let poc = if sh.field_pic { top } else { top.min(top + sh.delta_pic_order_cnt_bottom as i64) };
                            if hdr.nal_ref_idc != 0 {
                                prev_msb = msb;
                                prev_lsb = lsb;
                            }
                            poc
                        }
                        _ => i as i64,
                    };
                    if sh.has_mmco5() {
                        // memory_management_control_operation 5: later pictures start a new period
                        period += 1;
                        prev_msb = 0;
                        prev_lsb = 0;
                        key = Some((period - 1, poc));
                    } else {
                        key = Some((period, poc));
                    }
                    break;
                }
                _ => {}
            }
        }
        keys.push(key?);
    }
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&i| (keys[i], i));
    let mut pts = vec![0i64; keys.len()];
    for (rank, &i) in order.iter().enumerate() {
        pts[i] = rank as i64;
    }
    Some(pts)
}

/// ProRes FourCC from the RDD 44 coding label profile byte.
fn prores_fourcc(profile: Option<u8>) -> FourCc {
    FourCc(match profile {
        Some(1) => *b"apco",
        Some(2) => *b"apcs",
        Some(4) => *b"apch",
        Some(5) => *b"ap4h",
        Some(6) => *b"ap4x",
        _ => *b"apcn",
    })
}

fn prores_name(profile: Option<u8>) -> &'static str {
    match profile {
        Some(1) => "Apple ProRes 422 Proxy",
        Some(2) => "Apple ProRes 422 LT",
        Some(3) => "Apple ProRes 422",
        Some(4) => "Apple ProRes 422 HQ",
        Some(5) => "Apple ProRes 4444",
        Some(6) => "Apple ProRes 4444 XQ",
        _ => "Apple ProRes",
    }
}

/// The start timecode as a frame count at `rate` (the media's frame rate).
fn start_frames(tc: &Timecode, rate: FrameRate) -> i64 {
    let base = tc.rounded_base.max(1) as i64;
    // the real rate of the timecode: the media rate when it rounds to the base
    let (num, den) = if (rate.as_f64().round() as i64) == base {
        (rate.num, rate.den)
    } else if tc.drop_frame {
        (base * 1000, 1001)
    } else {
        (base, 1)
    };
    // frames at the tc rate → frames at `rate` (exact when they are the same rate)
    let n = tc.start as i128 * rate.num as i128 * den as i128;
    let d = num as i128 * rate.den as i128;
    ((n + d / 2) / d) as i64
}

/// [`avc_presentation_order`] over the first `cap` bytes of every picture, read lazily one at a
/// time. A failed read is an error; `Ok(None)` means only that a slice header was unreadable.
/// The picture order of an AVC track that has B pictures, read from its slice headers: `None`
/// when the stream stores its pictures in display order.
fn avc_picture_order(name: &str, r: &dyn filmcraft_media::ByteReader, t: &craft_media::mxf::EssenceTrack) -> crate::Result<Option<Vec<i64>>> {
    // Only the slice headers are needed. The first picture of a stream has its parameter sets and
    // SEI in front of the slice, so read a short head of every picture first and the long one only
    // if some slice header does not fit.
    let order = match avc_order_from_samples(r, &t.samples, AVC_ORDER_HEAD)? {
        Some(o) => Some(o),
        None if t.samples.iter().all(|s| s.size as usize <= AVC_ORDER_HEAD) => None,
        None => avc_order_from_samples(r, &t.samples, AVC_ORDER_HEAD_MAX)?,
    };
    if order.is_none() {
        log::warn!("{name}: B pictures without temporal offsets and unreadable picture order: using stored order");
    }
    Ok(order)
}

fn avc_order_from_samples(r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample], cap: usize) -> crate::Result<Option<Vec<i64>>> {
    let mut failed = None;
    let heads = samples.iter().map_while(|s| match filmcraft_media::reader::read_range(r, s.offset, (s.size as usize).min(cap)) {
        Ok(h) => Some(h),
        Err(e) => {
            failed = Some(CodecError::Container(format!("MXF: reading the picture at offset {}: {e}", s.offset)));
            None
        }
    });
    let order = avc_presentation_order(heads);
    match failed {
        Some(e) => Err(e),
        None => Ok(order),
    }
}

/// ITU-T H.273 `Unspecified`.
const UNSPECIFIED: u8 = 2;

/// The colour the first picture's own bitstream describes, which fills in what the picture
/// descriptor's labels leave out: the ProRes frame header, the VC-3 header's colour volume (a
/// BT.2020 one; its zero value, BT.709, is what headers without the field carry too), the MPEG-2
/// sequence display extension, or the SPS VUI in front of an AVC picture. `None` for other codecs
/// and for a picture that says nothing or can't be read.
///
/// The flag is set for RGB VC-3: the decoder makes Y'CbCr from it with the matrix given here
/// (BT.2020 or BT.709 by colour volume, [`crate::video::dnx_to_video_frame`]), so that matrix
/// describes the samples and no label may replace it.
fn bitstream_color(
    file: &MxfFile,
    bytes: &crate::Src,
    track: usize,
    mpeg: Option<&craft_video::mpeg2::SequenceInfo>,
) -> Option<(crate::stream_color::ColorCodes, bool)> {
    use crate::stream_color::ColorCodes;
    use craft_video::dnx::ColorVolume;
    let codec = &file.tracks.get(track)?.codec;
    // the ProRes header parser wants the whole frame, and an AVC SPS can follow long SEI
    let first = || file.read_sample(bytes, track, 0).ok();
    let codes = match codec {
        Codec::Mpeg2 => {
            let (primaries, transfer, matrix) = mpeg?.colour?;
            ColorCodes { primaries, transfer, matrix, full_range: None }
        }
        Codec::ProRes { .. } => {
            let c = craft_video::prores::probe(&first()?).ok()?.color;
            ColorCodes { primaries: c.primaries, transfer: c.transfer, matrix: c.matrix, full_range: None }
        }
        Codec::Vc3 => {
            let h = craft_video::dnx::probe(&first()?).ok()?;
            let rgb = h.rgb_planes();
            let codes = match h.color_volume {
                ColorVolume::Bt2020Ncl => ColorCodes { primaries: 9, transfer: UNSPECIFIED, matrix: 9, full_range: None },
                ColorVolume::Bt2020Cl => ColorCodes { primaries: 9, transfer: UNSPECIFIED, matrix: 10, full_range: None },
                _ if rgb => ColorCodes { primaries: UNSPECIFIED, transfer: UNSPECIFIED, matrix: 1, full_range: None },
                _ => return None,
            };
            return Some((codes, rgb));
        }
        Codec::Avc { .. } => crate::stream_color::from_avc_access_unit(&first()?)?,
        _ => return None,
    };
    Some((codes, false))
}

/// The colour of an MXF picture track: the descriptor's labels and range win, what they leave out
/// comes from the first picture's own description (`picture`, see [`bitstream_color`]), and the
/// rest defaults by frame size. The flag says whether anything in the file describes it.
fn picture_color(
    p: &craft_media::mxf::PictureInfo,
    picture: Option<(crate::stream_color::ColorCodes, bool)>,
    w: u32,
    h: u32,
) -> (filmcraft_color::ColorInfo, filmcraft_color::ColorAssumed, bool) {
    let (primaries, transfer, matrix) = p.color_codes();
    let rgb_matrix = picture.is_some_and(|(_, fixed)| fixed);
    let stream = picture.map(|(codes, _)| codes);
    let labels = crate::stream_color::ColorCodes {
        primaries: primaries.unwrap_or(UNSPECIFIED),
        transfer: transfer.unwrap_or(UNSPECIFIED),
        matrix: if rgb_matrix { UNSPECIFIED } else { matrix.unwrap_or(UNSPECIFIED) },
        // black and white reference levels say full range; without them the descriptor says
        // nothing, and a bitstream that signals full range is believed
        full_range: p.full_range().then_some(true),
    };
    let described = p.full_range() || primaries.or(transfer).or(matrix).is_some() || stream.is_some();
    let sources: Vec<_> = [Some(labels), stream].into_iter().flatten().collect();
    (crate::stream_color::resolve(w, h, &sources), crate::stream_color::assumed(&sources), described)
}

/// Bytes read from the front of every picture to find its slice header when the index has no
/// temporal offsets (`avc_presentation_order`), and the longer read for pictures where that is
/// not enough.
const AVC_ORDER_HEAD: usize = 2 << 10;
const AVC_ORDER_HEAD_MAX: usize = 16 << 10;

/// The first DNG's developed size, pixel format and as-shot white balance (or why it failed).
type DngProbe = Result<(u32, u32, String, Option<(f64, f64)>), MediaError>;

/// CinemaDNG: the first DNG's developed size, pixel format and as-shot white balance (the RGBA
/// descriptor describes the decoded picture, but nothing checks it does).
fn probe_cinema_dng(file: &MxfFile, bytes: &crate::Src, track: usize, name: &str) -> DngProbe {
    let s = file.read_sample(bytes, track, 0).map_err(|e| MediaError::Decode(e.to_string()))?;
    let (w, h, pf, _) = filmcraft_media::still::dng::probe(name, &s)?;
    Ok((w, h, pf, filmcraft_media::still::dng::as_shot(&s)))
}

/// CinemaDNG: the codec name for the probe result, setting up the developed-picture cache, or
/// the reason the track cannot be played.
fn cinema_dng_codec(probe: Option<&DngProbe>, dng: &mut Option<DngPictures>, unsupported: &mut Option<String>) -> String {
    match probe {
        Some(Ok((_, _, _, as_shot))) => {
            *dng = Some(DngPictures { cache: filmcraft_media::FrameCache::new(256 << 20), settings: Default::default(), as_shot: *as_shot });
            filmcraft_media::still::dng::MXF_CODEC.into()
        }
        Some(Err(e)) => {
            *unsupported = Some(format!("CinemaDNG in MXF: {e}"));
            "CinemaDNG (unsupported)".into()
        }
        None => "CinemaDNG".into(),
    }
}

/// The PCM sound tracks of the MXF file that share the first track's sample rate.
fn mxf_audio(file: &MxfFile, atracks: &[usize]) -> crate::Result<(Vec<AudioStreamInfo>, u64, Vec<(usize, u64, u64)>)> {
    // Each eligible sound track is one stream, with its own end and all its channels.
    let mut audio_streams = Vec::new();
    let mut sound = Vec::new();
    let mut aframes = 0;
    if let Some(&a0) = atracks.first() {
        let si0 = file.tracks[a0].sound.clone().unwrap_or_default();
        let rate = si0.sample_rate;
        let sr = if rate.is_valid() { (rate.num as f64 / rate.den as f64).round() as u32 } else { 48_000 };
        let mut channels: u32 = 0;
        for &ai in atracks {
            let t = &file.tracks[ai];
            let Some(si) = t.sound.as_ref() else { continue };
            if si.sample_rate != rate {
                continue;
            }
            let (n, d) = t.samples_per_edit_unit();
            let first = (t.first_edit_unit() as i128 * n as i128 / d.max(1) as i128) as u64;
            let stored = t.stored_sample_frames().saturating_sub(first);
            let presented = t.duration.map_or(stored, |du| ((du as i128 * n as i128 / d.max(1) as i128) as u64).min(stored));
            let next = channels.checked_add(si.channels.max(1)).ok_or_else(|| CodecError::Unsupported("MXF: combined audio channel count overflows".into()))?;
            if next > filmcraft_media::MAX_AUDIO_CHANNELS {
                return Err(CodecError::Unsupported(format!("MXF: combined audio exceeds {} channels", filmcraft_media::MAX_AUDIO_CHANNELS)));
            }
            channels = next;
            if sound.len() >= filmcraft_media::MAX_AUDIO_STREAMS {
                return Err(CodecError::Unsupported("MXF: too many audio streams".into()));
            }
            let Ok((sample_rate, channels)) = filmcraft_media::bounded_audio_dimensions(sr, si.channels.max(1)) else { continue };
            sound.push((ai, first, presented));
            audio_streams.push(AudioStreamInfo { sample_rate, channels, codec: t.codec.name().into(), bits_per_sample: Some(si.bits) });
            aframes = aframes.max(presented);
        }
    }
    Ok((audio_streams, aframes, sound))
}

impl MxfSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    /// Open from a random-access reader: only the KLV headers, metadata and index are read now.
    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let bytes = crate::Src(reader);
        let file = craft_media::mxf::open(&bytes).map_err(|e| match e {
            craft_media::mxf::Error::Unsupported(s) => CodecError::Unsupported(format!("MXF: {s}")),
            other => CodecError::Container(other.to_string()),
        })?;
        for w in &file.warnings {
            log::warn!("{name}: {w}");
        }
        let vtrack = file.track_of_kind(TrackKind::Picture);
        let atracks: Vec<usize> = file
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == TrackKind::Sound && !t.chunks.is_empty() && t.sound_format != craft_media::mxf::SoundFormat::Other)
            .map(|(i, _)| i)
            .collect();
        if vtrack.is_none() && atracks.is_empty() {
            return Err(CodecError::Unsupported("MXF: no playable picture or PCM sound tracks".into()));
        }
        // Video
        let mut video = None;
        let mut unsupported = None;
        let (mut vpts, mut vorder, mut vfirst, mut vcount) = (Vec::new(), Vec::new(), 0, 0);
        let mut explicit_color = None;
        let mut mpeg2_header = Vec::new();
        let mut dng = None;
        if let Some(vi) = vtrack {
            let t = &file.tracks[vi];
            let p = t.picture.clone().unwrap_or_default();
            vpts = t.samples.iter().map(|s| s.pts).collect();
            vorder = t.display_order.clone();
            if t.needs_reorder
                && matches!(t.codec, Codec::Avc { .. })
                && let Some(pts) = avc_picture_order(name, &*bytes.0, t)?
            {
                vorder = vec![0; pts.len()];
                for (s, &d) in pts.iter().enumerate() {
                    vorder[d as usize] = s;
                }
                vpts = pts;
            }
            vfirst = t.first_edit_unit().min(vorder.len() as i64);
            let avail = vorder.len() as i64 - vfirst;
            vcount = t.duration.map_or(avail, |d| d.min(avail)).max(0);
            let rate = if t.edit_rate.is_valid() { FrameRate::new(t.edit_rate.num as i64, t.edit_rate.den as i64) } else { FrameRate::FPS_25 };
            // MPEG-2 (D-10 / IMX, XDCAM): the sequence header of the first picture. A picture still being fetched
            // (`WouldBlock`) fails the open, so that it is opened again once the bytes are there, instead of
            // opening without its codec, size and field order. One that can't be read says nothing.
            let first_picture = if t.codec == Codec::Mpeg2 && t.samples.first().is_some_and(|s| u64::from(s.size) > crate::MAX_SAMPLE_BYTES) {
                None
            } else {
                match (t.codec == Codec::Mpeg2).then(|| file.read_sample(&bytes, vi, 0)) {
                    Some(Err(craft_media::mxf::Error::Io(e))) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        return Err(CodecError::Container(e.to_string()));
                    }
                    Some(r) => r.ok(),
                    None => None,
                }
            };
            let mpeg = first_picture
                .and_then(|s| Some((craft_video::mpeg2::probe(&s)?, craft_video::mpeg2::scan_access_unit(&s), crate::video::mpeg2_sequence_header(&s)?)));
            let dng_probe = (t.codec == Codec::CinemaDng).then(|| probe_cinema_dng(&file, &bytes, vi, name));
            let (w, h) = match (&mpeg, &dng_probe) {
                (Some((info, _, _)), _) => (info.width, info.height),
                (None, Some(Ok((w, h, _, _)))) => (*w, *h),
                _ => (p.frame_width(), p.frame_height()),
            };
            let par = if dng_probe.is_some() {
                // DNG DefaultScale is not applied: pixels are shown square
                (1, 1)
            } else if p.aspect_ratio.is_valid() && w > 0 && h > 0 {
                pixel_aspect((p.aspect_ratio.num as u64, p.aspect_ratio.den as u64), (w, h))
            } else {
                (1, 1)
            };
            let codec = match t.codec {
                Codec::Vc3 => file
                    .read_sample(&bytes, vi, 0)
                    .ok()
                    .and_then(|f| craft_video::dnx::probe(&f).ok())
                    .map(|h| craft_video::dnx::cid_name(h.cid))
                    .unwrap_or_else(|| "DNxHD/DNxHR".into()),
                Codec::ProRes { profile } => prores_name(profile).into(),
                c @ Codec::Avc { .. } => c.name().into(),
                Codec::Mpeg2 if mpeg.is_some() => mpeg.as_ref().map(|m| m.0.codec_name()).unwrap_or_default(),
                Codec::CinemaDng => cinema_dng_codec(dng_probe.as_ref(), &mut dng, &mut unsupported),
                other => {
                    let why = format!("{} video in MXF (FilmCraft has no {} decoder)", other.name(), other.name());
                    unsupported = Some(why);
                    format!("{} (unsupported)", other.name())
                }
            };
            let chroma = match (p.horizontal_subsampling, p.vertical_subsampling) {
                (2, 2) => "4:2:0",
                (2, 1) => "4:2:2",
                (1, 1) => "4:4:4",
                _ => "",
            };
            let mut pixel_format = if p.component_depth > 0 && !chroma.is_empty() { format!("YUV {chroma} {}-bit", p.component_depth) } else { String::new() };
            let mut field_order = None;
            if let Some((info, au, header)) = &mpeg {
                let fo = au.pictures.first().and_then(|(ph, pce)| {
                    let pce = pce.as_ref()?;
                    let _ = ph;
                    (!pce.progressive_frame).then_some(if pce.picture_structure == 2 || (pce.picture_structure == 3 && !pce.top_field_first) {
                        craft_video::mpeg2::FieldOrder::BottomFirst
                    } else {
                        craft_video::mpeg2::FieldOrder::TopFirst
                    })
                });
                pixel_format = crate::video::mpeg2_pixel_format(info, fo);
                // only a picture with a coding extension declares its scan
                let declared = au.pictures.first().is_some_and(|(_, pce)| pce.is_some());
                field_order = declared.then(|| crate::video::mpeg2_field_order(fo));
                mpeg2_header = header.clone();
            }
            if field_order.is_none() && matches!(t.codec, Codec::ProRes { .. }) {
                field_order = prores_field_order(&file, &bytes, vi)?;
            } else if field_order.is_none() && matches!(t.codec, Codec::Vc3) {
                field_order = dnx_field_order(&file, &bytes, vi)?;
            }
            // CinemaDNG (developed: `dng` is set exactly when the probe succeeded)
            let (color, assumed) = if let Some(Ok((_, _, pf, _))) = &dng_probe {
                pixel_format = pf.clone();
                (filmcraft_media::still::dng::LINEAR_709, filmcraft_color::ColorAssumed::ALL)
            } else {
                let picture = bitstream_color(&file, &bytes, vi, mpeg.as_ref().map(|m| &m.0));
                let (color, assumed, described) = picture_color(&p, picture, w, h);
                // frames get the same colour as the stream info, unless nothing in the file describes it
                if described {
                    explicit_color = Some(color);
                }
                (color, assumed)
            };
            let secs = vcount as f64 / rate.as_f64().max(1e-9);
            let bytes_total: u64 = t.samples.iter().map(|s| s.size as u64).sum();
            video = Some(VideoStreamInfo {
                width: w,
                height: h,
                frame_rate: rate,
                par,
                codec,
                pixel_format,
                color,
                has_alpha: p.alpha_depth > 0,
                bitrate: (secs > 0.0).then(|| (bytes_total as f64 * 8.0 / (t.samples.len().max(1) as f64 / rate.as_f64().max(1e-9))) as u64),
                hdr: None,
                color_assumed: Some(assumed),
                dolby_vision: None,
                dolby_vision_switches: false,
                field_order,
            });
        }
        let (audio_streams, aframes, sound) = mxf_audio(&file, &atracks)?;
        let duration = match (&video, audio_streams.first()) {
            (Some(v), _) => v.frame_rate.tick_of(vcount),
            (None, Some(a)) => Tick::from_units(aframes as i64, a.sample_rate as i64),
            _ => Tick::ZERO,
        };
        let mut info = MediaInfo {
            name: name.to_string(),
            kind: if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly },
            duration,
            video,
            audio_streams,
            container: format!("MXF {}", file.operational_pattern.name()),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: Some(bytes.0.len()),
        };
        info.start_timecode = file.timecode.as_ref().map(|tc| start_frames(tc, info.frame_rate()));
        info.drop_frame_timecode = file.timecode.as_ref().is_some_and(|tc| tc.drop_frame) && info.frame_rate().supports_drop_frame();
        Ok(Self {
            info,
            bytes,
            vtrack,
            vpts,
            vorder,
            vfirst,
            vcount,
            video: GopCache::new(explicit_color),
            unsupported,
            mpeg2_header,
            dng,
            atracks: sound,
            file,
        })
    }

    /// CinemaDNG: develop the picture shown at display position `d` at reduced-resolution `level`.
    fn dng_frame(&self, track: usize, dng: &DngPictures, d: i64, level: u8) -> Result<Arc<VideoFrame>, MediaError> {
        let stored = usize::try_from(d).ok().and_then(|d| self.vorder.get(d).copied()).ok_or(MediaError::Decode("MXF: picture out of range".into()))?;
        if let Some(f) = dng.cache.get(&(stored, level)) {
            return Ok(f);
        }
        let bytes = self.file.read_sample(&self.bytes, track, stored).map_err(|e| MediaError::Decode(e.to_string()))?;
        let frame = Arc::new(filmcraft_media::still::dng::decode_with(&self.info.name, &bytes, &dng.settings, level)?.frame);
        dng.cache.insert((stored, level), frame.clone());
        Ok(frame)
    }

    /// The demuxed file (tracks, partitions, index, timecode).
    pub fn file(&self) -> &MxfFile {
        &self.file
    }
}

pub(crate) fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// The MXF picture track as a [`VideoSamples`] table (pts in display positions).
struct MxfVideo<'a> {
    src: &'a MxfSource,
    track: usize,
}

impl VideoSamples for MxfVideo<'_> {
    fn count(&self) -> usize {
        self.src.vpts.len()
    }
    fn pts(&self, i: usize) -> i64 {
        self.src.vpts[i]
    }
    fn sync_before(&self, i: usize) -> usize {
        // a leading picture of an open GOP (stored after its random-access picture, shown
        // before it) is predicted from the previous GOP too
        let track = &self.src.file.tracks[self.track];
        let pts = &self.src.vpts;
        crate::gop::open_gop_sync(i, |i| track.sync_before(i), |i, key| matches!((pts.get(i), pts.get(key)), (Some(a), Some(b)) if a < b))
    }
    fn sample_at(&self, t: i64) -> Option<usize> {
        usize::try_from(t).ok().and_then(|t| self.src.vorder.get(t).copied())
    }
    fn read(&self, i: usize) -> crate::Result<Vec<u8>> {
        self.src.file.read_sample(&self.src.bytes, self.track, i).map_err(|e| CodecError::Container(e.to_string()))
    }
    fn make_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(make_video_decoder)
    }
    fn make_exact_decoder(&self) -> crate::Result<Box<dyn VideoDecoder>> {
        self.decoder(crate::exact_video_decoder)
    }
}

impl MxfVideo<'_> {
    /// The track's decoder, with `registered` making the ones that go through the registered
    /// factories ([`make_video_decoder`], or [`crate::exact_video_decoder`] for exact pictures).
    fn decoder(&self, registered: fn(&SampleEntry) -> crate::Result<Box<dyn VideoDecoder>>) -> crate::Result<Box<dyn VideoDecoder>> {
        if let Some(why) = &self.src.unsupported {
            return Err(CodecError::Unsupported(why.clone()));
        }
        let t = &self.src.file.tracks[self.track];
        let v = self.src.info.video.as_ref().ok_or_else(|| CodecError::Unsupported("no video track".into()))?;
        let (w, h) = (v.width.min(u16::MAX as u32) as u16, v.height.min(u16::MAX as u32) as u16);
        match t.codec {
            Codec::Avc { .. } => Ok(Box::new(crate::video::H264Decoder::annexb())),
            Codec::Mpeg2 => Ok(Box::new(crate::video::Mpeg2Decoder::new(self.src.mpeg2_header.clone()))),
            Codec::Vc3 => registered(&SampleEntry::dnx(FourCc(*b"AVdh"), w, h)),
            Codec::ProRes { profile } => registered(&SampleEntry::prores(prores_fourcc(profile), w, h)),
            other => Err(CodecError::Unsupported(format!("{} video in MXF", other.name()))),
        }
    }
}

impl MediaSource for MxfSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        let ti = self.vtrack.ok_or(MediaError::NoStream("video"))?;
        if let Some(why) = &self.unsupported {
            return Err(MediaError::Unsupported(why.clone()));
        }
        if self.vcount == 0 {
            return Err(MediaError::Decode("MXF: no pictures".into()));
        }
        let rate = self.info.frame_rate();
        let f = rate.frame_at(req.time.max(Tick::ZERO)).clamp(0, self.vcount - 1);
        if let Some(dng) = &self.dng {
            return self.dng_frame(ti, dng, self.vfirst + f, filmcraft_media::raw::scale_level(req.scale));
        }
        let late = filmcraft_media::cancel::catch_up().map(|m| self.vfirst + rate.frame_at(req.time - m));
        let frame = self.video.frame_late(&MxfVideo { src: self, track: ti }, self.vfirst + f, late)?;
        Ok(frame)
    }

    fn frame_read_without_restart(&self, req: FrameRequest) -> bool {
        let Some(ti) = self.vtrack else { return false };
        if self.dng.is_some() {
            return true;
        }
        if self.unsupported.is_some() || self.vcount == 0 {
            return false;
        }
        let rate = self.info.frame_rate();
        let f = rate.frame_at(req.time.max(Tick::ZERO)).clamp(0, self.vcount - 1);
        self.video.has_cached(&MxfVideo { src: self, track: ti }, self.vfirst + f)
    }

    fn restore_audio_layout(&mut self, saved: &MediaInfo) {
        // Before #397, clips mapped channel numbers into a single stream, cut to the
        // shortest track. A change of bit depth in a proxy does not change that mapping.
        let [old] = saved.audio_streams.as_slice() else { return };
        let streams = &mut self.info.audio_streams;
        if streams.len() < 2 || old.channels != streams.iter().map(|s| s.channels).sum::<u32>() {
            return;
        }
        streams.truncate(1);
        streams[0].channels = old.channels;
        let rate = streams[0].sample_rate;
        // Only an MXF item saved without the mark is one of those. An item made from anything else
        // (a document, an offline placeholder, a WAV) keeps each track to its own end.
        if !saved.container.starts_with("MXF ") || reads_all_tracks(saved) {
            mark_all_tracks(&mut self.info);
        } else if self.info.video.is_none() {
            let end = self.atracks.iter().map(|t| t.2).min().unwrap_or_default();
            self.info.duration = Tick::from_units(end as i64, rate as i64);
        }
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        self.audio_stream(0, start, frames, sample_rate)
    }

    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let ainfo = self.info.audio_streams.get(stream).ok_or(MediaError::NoStream("audio"))?;
        let tracks = if self.info.audio_streams.len() == 1 { &self.atracks[..] } else { &self.atracks[stream..=stream] };
        // Only the combined stream of an older project ends every track where the shortest does.
        let common = (!reads_all_tracks(&self.info)).then(|| tracks.iter().map(|t| t.2).min().unwrap_or_default());
        let src_rate = ainfo.sample_rate;
        let ch = ainfo.channels.max(1) as usize;
        let exact = src_rate == sample_rate;
        let source_frames = if exact { frames } else { filmcraft_media::resample_source_frames(frames, src_rate, sample_rate)? };
        let need =
            if exact { source_frames } else { source_frames.checked_add(2).ok_or_else(|| MediaError::Decode("audio source window overflows".into()))? };
        filmcraft_media::validate_audio_buffer_shape(ch, need)?;
        filmcraft_media::validate_audio_buffer_shape(ch, frames)?;
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        let ratio = src_rate as f64 / sample_rate as f64;
        let s0 = if exact { start } else { (start as f64 * ratio).floor() as i64 };
        let need_i64 = i64::try_from(need).unwrap_or(i64::MAX);
        // clip the request to each track's presented range [0, end)
        let a = s0.max(0);
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need]; ch];
        let mut c0 = 0;
        for &(ti, first, presented) in tracks {
            let b = s0.saturating_add(need_i64).min(i64::try_from(common.unwrap_or(presented)).unwrap_or(i64::MAX));
            if b > a {
                let pcm =
                    self.file.read_pcm(&self.bytes, ti, first.saturating_add(a as u64), (b - a) as usize).map_err(|e| MediaError::Decode(e.to_string()))?;
                for (k, p) in pcm.into_iter().enumerate() {
                    if let Some(dst) = src.get_mut(c0 + k) {
                        let at = (a - s0) as usize;
                        dst[at..at + p.len()].copy_from_slice(&p);
                    }
                }
            }
            c0 += self.file.tracks[ti].sound.as_ref().map_or(1, |s| s.channels.max(1) as usize);
        }
        if exact {
            out.channels = src;
            return Ok(out);
        }
        filmcraft_media::resample_window_into(&src, s0, src_rate, start, sample_rate, &mut out.channels);
        Ok(out)
    }

    fn raw_info(&self) -> Option<filmcraft_media::raw::RawInfo> {
        self.dng.as_ref().map(|d| filmcraft_media::raw::RawInfo { as_shot: d.as_shot, settings: d.settings })
    }

    fn with_raw_settings(&self, settings: &filmcraft_media::raw::RawSettings) -> Option<SharedSource> {
        self.dng.as_ref()?;
        // a fresh source over the same reader (the index and metadata are read again)
        let mut s = match MxfSource::open_reader(&self.info.name, self.bytes.0.clone()) {
            Ok(s) => s,
            Err(e) => {
                // only the variant: the media name and the error text can repeat input
                let category = match e {
                    CodecError::Unsupported(_) => "unsupported",
                    CodecError::Decode(_) => "decode",
                    CodecError::Container(_) => "container",
                    CodecError::Cancelled => "cancelled",
                };
                log::debug!("MXF reopening for raw settings failed: {category}");
                return None;
            }
        };
        s.restore_audio_layout(&self.info);
        s.dng.as_mut()?.settings = *settings;
        Some(Arc::new(s))
    }
}

/// Ends the codec name of an MXF audio stream that holds every sound track, each read to its own
/// end. It is saved with the item, which tells it apart from the combined stream of an older
/// project, cut to the shortest track.
const ALL_TRACKS: &str = " (all tracks)";

/// Whether `info` is an MXF's one stream of every sound track, each to its own end.
pub fn reads_all_tracks(info: &MediaInfo) -> bool {
    info.container.starts_with("MXF ") && matches!(info.audio_streams.as_slice(), [a] if a.codec.ends_with(ALL_TRACKS))
}

/// Mark the one audio stream of an MXF's `info` as holding every sound track to its own end
/// ([`reads_all_tracks`]). Other files, and an MXF with several streams, stay as they are.
pub fn mark_all_tracks(info: &mut MediaInfo) {
    if info.container.starts_with("MXF ")
        && let [a] = info.audio_streams.as_mut_slice()
        && !a.codec.ends_with(ALL_TRACKS)
    {
        a.codec.push_str(ALL_TRACKS);
    }
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(&bytes[..bytes.len().min(70_000)]) {
        return None;
    }
    Some(MxfSource::open(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// [`filmcraft_media::ReaderOpener`] for MXF.
pub fn reader_opener(name: &str, head: &[u8], reader: &filmcraft_media::SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !sniff(head) {
        return None;
    }
    Some(MxfSource::open_reader(name, reader.clone()).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// The pixel aspect ratio that makes a `w` x `h` picture display at `display` (in lowest terms),
/// or square pixels when the ratio does not fit 32 bits (a crafted descriptor).
fn pixel_aspect(display: (u64, u64), (w, h): (u32, u32)) -> (u32, u32) {
    let n = display.0.saturating_mul(u64::from(h));
    let d = display.1.saturating_mul(u64::from(w));
    let g = gcd(n, d).max(1);
    match (u32::try_from(n / g), u32::try_from(d / g)) {
        (Ok(n), Ok(d)) if n > 0 && d > 0 => (n, d),
        _ => (1, 1),
    }
}

#[cfg(test)]
mod pixel_aspect_tests {
    use super::pixel_aspect;

    #[test]
    fn a_ratio_beyond_32_bits_is_square_not_zero() {
        // 1x65536 with an aspect of 65536/1 reduces to 2^32 : 1, which used to wrap its numerator to 0
        assert_eq!(pixel_aspect((65536, 1), (1, 65536)), (1, 1));
        // 3x64 with an aspect of 2147483647/1 reduces to a numerator above u32::MAX, which used to be cut
        assert_eq!(pixel_aspect((2_147_483_647, 1), (3, 64)), (1, 1));
        // a ratio that fits is kept in lowest terms: 16:9 shown on 1440x1080 is 4:3 pixels
        assert_eq!(pixel_aspect((16, 9), (1440, 1080)), (4, 3));
        // whatever the descriptor says, both sides are never zero
        for display in [(1u64 << 32, 1), (u64::MAX, u64::MAX - 1), (1, 1 << 40)] {
            let (n, d) = pixel_aspect(display, (u32::MAX, 1));
            assert!(n > 0 && d > 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise, so a coded frame is longer than a short head read.
    fn noise<'a>(planes: impl IntoIterator<Item = &'a mut Vec<u16>>) {
        let mut seed = 1u32;
        for v in planes.into_iter().flat_map(|p| p.iter_mut()) {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v = 64 + (seed >> 22) as u16 % 876;
        }
    }

    /// One ProRes 422 frame whose header says BT.2020 HLG.
    fn prores_hlg() -> (craft_media::mxf::PictureCoding, Vec<u8>) {
        use craft_video::prores::{ChromaFormat, ColorInfo, Encoder, EncoderConfig, Frame, Profile};
        let hlg = ColorInfo { primaries: 9, transfer: 18, matrix: 9 };
        let mut frame = Frame::new(512, 256, ChromaFormat::Yuv422, 10, false).unwrap();
        frame.color = hlg;
        noise([&mut frame.y, &mut frame.cb, &mut frame.cr]);
        let data =
            Encoder::with_config(EncoderConfig { color: hlg, threads: false, ..EncoderConfig::new(Profile::Standard, 512, 256) }).encode(&frame).unwrap();
        (craft_media::mxf::PictureCoding::ProRes { profile: 3 }, data)
    }

    /// One H.264 IDR picture whose SPS says BT.2020 HLG, behind 8 KiB of SEI.
    fn avc_hlg_after_long_sei() -> (craft_media::mxf::PictureCoding, Vec<u8>) {
        use craft_video::h264::{ColorConfig, Encoder, EncoderConfig, YuvFrame};
        let cfg = EncoderConfig {
            color: ColorConfig { primaries: 9, transfer: 18, matrix: 9, full_range: false },
            intra_only: true,
            bframes: 0,
            aud: false,
            threads: 1,
            ..EncoderConfig::new(128, 64, 25, 1)
        };
        let (y, c) = (vec![128u8; 128 * 64], vec![128u8; 64 * 32]);
        let mut enc = Encoder::new(cfg).unwrap();
        let mut packets = enc.encode(&YuvFrame { y: &y, u: &c, v: &c, y_stride: 128, uv_stride: 64 }, 0).unwrap();
        packets.extend(enc.flush());
        // user data unregistered (payload type 5): a 16-byte UUID and 8000 bytes, then the RBSP stop bit
        let size = 16 + 8000;
        let mut sei = vec![0, 0, 0, 1, 0x06, 5];
        sei.extend(std::iter::repeat_n(0xFF, size / 255));
        sei.push((size % 255) as u8);
        sei.extend(std::iter::repeat_n(0x55, size));
        sei.push(0x80);
        sei.extend(&packets[0].data);
        (craft_media::mxf::PictureCoding::Avc { profile_idc: 100, intra: true }, sei)
    }

    /// One RGB DNxHR 444 frame with the default BT.709 colour volume.
    fn dnxhr_rgb_709() -> (craft_media::mxf::PictureCoding, Vec<u8>) {
        use craft_video::dnx::{ChromaFormat, Encoder, Frame, Profile};
        let mut frame = Frame::new(256, 128, ChromaFormat::Yuv444, 10, false);
        frame.rgb = true;
        noise([&mut frame.y, &mut frame.cb, &mut frame.cr]);
        let data = Encoder::new(Profile::R444, 256, 128).unwrap().encode(&frame).unwrap();
        (craft_media::mxf::PictureCoding::Vc3 { cid: 1270 }, data)
    }

    /// A one-picture MXF of `essence` with the descriptor labels `color` writes, and those of
    /// `drop` (local tags) renamed to a tag no reader knows.
    fn mxf_of((coding, data): (craft_media::mxf::PictureCoding, Vec<u8>), color: craft_media::mxf::ColorSpace, drop: &[u16]) -> Vec<u8> {
        use craft_media::mxf::{FrameInfo, MxfWriter, PackageIds, Pattern, PictureDesc, Rational, WriterConfig};
        assert!(data.len() > 4 << 10, "{} bytes", data.len());
        let (w, h) = match coding {
            craft_media::mxf::PictureCoding::ProRes { .. } => (512, 256),
            craft_media::mxf::PictureCoding::Avc { .. } => (128, 64),
            _ => (256, 128),
        };
        let mut cfg = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("colour", "colour"));
        cfg.picture = Some(PictureDesc { color, ..PictureDesc::new(coding, w, h) });
        let mut w = MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).unwrap();
        w.push_picture(&data, FrameInfo::intra()).unwrap();
        let mut bytes = w.finish().unwrap().into_inner();
        for tag in drop {
            // local tag, 16-byte length, then the label; in every copy of the header metadata
            let item = [tag.to_be_bytes(), [0x00, 0x10]].concat();
            let at: Vec<usize> = bytes.windows(4).enumerate().filter(|(_, x)| *x == item.as_slice()).map(|(i, _)| i).collect();
            assert!(!at.is_empty(), "no {tag:04x} label");
            for i in at {
                bytes[i..i + 2].copy_from_slice(&0x7FFFu16.to_be_bytes());
            }
        }
        bytes
    }

    /// The descriptor's colour labels win over the picture's own colour description, and what
    /// they leave out comes from the picture, in the stream info and in decoded frames alike.
    /// RGB VC-3 is made Y'CbCr with the matrix of its colour volume, so that matrix stays.
    #[test]
    fn descriptor_labels_then_bitstream_colour() {
        use craft_media::mxf::ColorSpace;
        use filmcraft_color::{Matrix, Primaries, Transfer};
        const PRIMARIES: u16 = 0x3219;
        const TRANSFER: u16 = 0x3210;
        const EQUATIONS: u16 = 0x321A;
        let hlg = (Primaries::Bt2020, Transfer::Hlg, Matrix::Bt2020Ncl);
        let rows = [
            ("ProRes, HLG transfer label only", prores_hlg(), ColorSpace::Rec2020Hlg, &[PRIMARIES, EQUATIONS][..], hlg),
            ("ProRes, no labels", prores_hlg(), ColorSpace::Rec2020Hlg, &[PRIMARIES, TRANSFER, EQUATIONS][..], hlg),
            ("ProRes, Rec. 709 labels", prores_hlg(), ColorSpace::Rec709, &[][..], (Primaries::Bt709, Transfer::Bt709, Matrix::Bt709)),
            ("AVC, no labels, SPS after long SEI", avc_hlg_after_long_sei(), ColorSpace::Rec2020Hlg, &[PRIMARIES, TRANSFER, EQUATIONS][..], hlg),
            ("RGB DNxHR 444, BT.2020 labels", dnxhr_rgb_709(), ColorSpace::Rec2020Hlg, &[][..], (Primaries::Bt2020, Transfer::Hlg, Matrix::Bt709)),
        ];
        let mut wrong = Vec::new();
        for (name, essence, labels, drop, want) in rows {
            let src = MxfSource::open("colour.mxf", mxf_of(essence, labels, drop).into()).unwrap();
            let v = src.info().video.as_ref().unwrap();
            let f = src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
            let info = (v.color.primaries, v.color.transfer, v.color.matrix);
            let frame = (f.color.primaries, f.color.transfer, f.color.matrix);
            if info != want || frame != want || v.color_assumed != Some(filmcraft_color::ColorAssumed::default()) {
                wrong.push(format!("{name}: want {want:?}, stream info {info:?} (assumed {:?}), decoded frame {frame:?}", v.color_assumed));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn timecode_frames_at_the_media_rate() {
        let tc = Timecode { start: 90_000, rounded_base: 25, drop_frame: false };
        assert_eq!(start_frames(&tc, FrameRate::FPS_25), 90_000);
        // 50p media with a 25 fps timecode track
        assert_eq!(start_frames(&tc, FrameRate::FPS_50), 180_000);
        // 29.97 DF: the frame count is already at 29.97
        let df = Timecode { start: 107_892, rounded_base: 30, drop_frame: true };
        assert_eq!(start_frames(&df, FrameRate::FPS_29_97), 107_892);
        // audio-only media (default 23.976): one hour of DF timecode is one real hour minus 3.6 s
        let f = start_frames(&df, FrameRate::FPS_23_976);
        let secs = f as f64 * 1001.0 / 24000.0;
        assert!((secs - 107_892.0 * 1001.0 / 30000.0).abs() < 0.05, "{secs}");
    }

    /// Two edit units of our own PCM, with one distinctive level per channel.
    fn op1a_pcm(layout: &[u32]) -> Vec<u8> {
        use craft_media::mxf::{MxfWriter, PackageIds, Pattern, Rational, SoundDesc, WriterConfig, encode_pcm};
        let mut cfg = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("sound", "sound"));
        cfg.sound = layout.iter().map(|&channels| SoundDesc { sample_rate: 48_000, channels, bits: 16 }).collect();
        let mut w = MxfWriter::new(std::io::Cursor::new(Vec::new()), cfg).unwrap();
        for (i, &channels) in layout.iter().enumerate() {
            let planes: Vec<_> = (0..channels).map(|c| vec![if i == 0 && c == 0 { 0.25 } else { -0.5 }; 3840]).collect();
            w.push_sound(i, &encode_pcm(&planes, 16)).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn mxf_selects_tracks_without_splitting_stereo_or_changing_legacy_tails() {
        let stereo = MxfSource::open("stereo.mxf", op1a_pcm(&[2]).into()).unwrap();
        assert_eq!(stereo.info().audio_streams.len(), 1);
        let both = stereo.audio(17, 8, 48_000).unwrap().channels;
        assert_eq!(both.len(), 2);
        assert!(both[0][0] > 0.2 && both[1][0] < -0.4);

        let mut bytes = op1a_pcm(&[1, 1]);
        // Omit the second sound track's last element by giving its KLV a non-essence key.
        let key = bytes.windows(16).rposition(|w| w.starts_with(&[6, 14, 43, 52]) && w.ends_with(&[0x16, 2, 1, 2])).unwrap();
        bytes[key + 12] = 0x7f;
        let mut src = MxfSource::open("pair.mxf", bytes.into()).unwrap();
        assert_eq!(src.info().audio_streams.len(), 2);
        for (i, expected) in both.iter().enumerate() {
            assert_eq!(src.audio_stream(i, 17, 8, 48_000).unwrap().channels.as_slice(), std::slice::from_ref(expected));
        }
        assert_eq!(src.audio(1919, 2, 48_000).unwrap().channels[0], [0.25, 0.25]);
        assert_eq!(src.audio_stream(1, 1919, 2, 48_000).unwrap().channels[0], [-0.5, 0.0]);
        let full = src.info.duration;
        src.restore_audio_layout(stereo.info());
        assert_eq!(src.info.duration, full.mul_ratio(1, 2));
        assert_eq!(src.audio(17, 8, 48_000).unwrap().channels, both);
        assert!(src.audio_stream(1, 0, 8, 48_000).is_err());
        assert_eq!(src.audio(1919, 2, 48_000).unwrap().channels[0], [0.25, 0.0]);
        // The final resampled frame blends towards silence on both channels.
        let tail = src.audio(3839, 2, 96_000).unwrap().channels;
        assert_eq!(tail[0], [0.125, 0.0]);
        assert_eq!(tail[1], [-0.25, 0.0]);
    }

    /// The one stream a timeline document reads keeps the longer track past the end of the shorter,
    /// and so does a source opened from what was saved of it.
    #[test]
    fn mxf_combined_stream_of_all_tracks_reads_each_to_its_own_end() {
        let mut bytes = op1a_pcm(&[1, 1]);
        let key = bytes.windows(16).rposition(|w| w.starts_with(&[6, 14, 43, 52]) && w.ends_with(&[0x16, 2, 1, 2])).unwrap();
        bytes[key + 12] = 0x7f;
        let bytes: Arc<[u8]> = bytes.into();
        let mut saved = MxfSource::open("pair.mxf", bytes.clone()).unwrap().info().clone();
        let full = saved.duration;
        saved.audio_streams.truncate(1);
        saved.audio_streams[0].channels = 2;
        mark_all_tracks(&mut saved);
        for _ in 0..2 {
            let mut src = MxfSource::open("pair.mxf", bytes.clone()).unwrap();
            src.restore_audio_layout(&saved);
            assert_eq!(src.info().audio_streams.len(), 1);
            assert_eq!(src.info().duration, full);
            assert_eq!(src.audio(1919, 2, 48_000).unwrap().channels, [[0.25, 0.25], [-0.5, 0.0]]);
            saved = src.info().clone();
        }
    }

    #[test]
    fn mxf_too_many_mono_tracks_do_not_silently_truncate() {
        let layout = vec![1; filmcraft_media::MAX_AUDIO_CHANNELS as usize + 1];
        assert!(matches!(MxfSource::open("wide.mxf", op1a_pcm(&layout).into()), Err(CodecError::Unsupported(_))));
    }

    struct Failing;
    impl filmcraft_media::ByteReader for Failing {
        fn len(&self) -> u64 {
            1 << 20
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("disk gone"))
        }
    }

    #[test]
    fn failed_picture_head_read_is_an_error() {
        let samples = [craft_media::mxf::Sample { offset: 0, size: 100, pts: 0, key: true, b_picture: false }];
        let e = avc_order_from_samples(&Failing, &samples, AVC_ORDER_HEAD).unwrap_err();
        assert!(matches!(e, CodecError::Container(ref m) if m.contains("disk gone")), "{e}");
    }

    /// An MPEG-2 file whose first picture is still being fetched fails the open (the caller opens it again
    /// once the bytes are there), instead of opening unsupported and without a field order.
    #[test]
    fn mpeg2_mxf_waits_for_its_first_picture() {
        use filmcraft_media::FieldOrder;
        let Some(bytes) = crate::tests::required_fixture(
            "mxf_mpeg2_fetch.mxf",
            &["-f", "lavfi", "-i", "testsrc2=size=352x288:rate=25", "-t", "1", "-c:v", "mpeg2video", "-bf", "2", "-an"],
        ) else {
            return;
        };
        let whole = MxfSource::open("x.mxf", bytes.clone()).expect("open");
        let info = whole.info().video.as_ref().expect("video");
        assert!(info.codec.starts_with("MPEG-2"), "{}", info.codec);
        let vi = whole.file().track_of_kind(TrackKind::Picture).expect("a picture track");
        let at = whole.file().tracks[vi].samples[0].offset;

        let reader = Arc::new(crate::tests::FetchingOnce::new(bytes, at));
        let _ = filmcraft_media::pending::take();
        assert!(MxfSource::open_reader("x.mxf", reader.clone()).is_err(), "opened while its first picture was being fetched");
        assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
        let source = MxfSource::open_reader("x.mxf", reader).expect("open");
        let video = source.info().video.as_ref().expect("video");
        assert!(video.codec.starts_with("MPEG-2") && !video.codec.contains("unsupported"), "{}", video.codec);
        assert_eq!(video.field_order, Some(FieldOrder::Progressive));
    }
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    /// Resampled audio must not depend on where a read starts (#4673): 24-bit PCM at 48 kHz read
    /// at 47 kHz, from an OP-Atom file written here.
    #[test]
    fn resampled_audio_does_not_depend_on_the_read_cuts() {
        let samples: Vec<i32> =
            filmcraft_testkit::cuts::signs(filmcraft_testkit::cuts::SOURCE_SAMPLES, 4).into_iter().map(|v| (v * 8_000_000.0) as i32).collect();
        let opts = craft_media::mxf::OpAtomPcm {
            sample_rate: 48_000,
            bits: 24,
            channels: 1,
            edit_rate: None,
            ids: craft_media::mxf::PackageIds::from_seed("cuts", "cuts"),
            timecode: None,
        };
        let bytes = craft_media::mxf::write_opatom_pcm(&opts, &samples).unwrap();
        let src = MxfSource::open("cuts.mxf", bytes.into()).unwrap();
        filmcraft_testkit::cuts::assert_cut_independent("MXF 24-bit 48 kHz at 1999 Hz", 1_000, filmcraft_testkit::cuts::FRAMES, |s, n| {
            src.audio(s, n, filmcraft_testkit::cuts::RATE).unwrap().channels
        });
    }
}
