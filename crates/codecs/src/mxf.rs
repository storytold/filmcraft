//! MXF media source (`craft_media::mxf` demux, GOP-aware video via [`crate::gop`]).
//!
//! - Video: H.264 / AVC-Intra (Annex B byte stream, our decoder), MPEG-2 (D-10 / IMX, XDCAM HD /
//!   HD422; our decoder), VC-3 (DNxHD/DNxHR) and ProRes through the decoder factories. Other
//!   codings (JPEG 2000, DV, MPEG-4 visual…) are identified and reported as unsupported; the file
//!   still opens so its audio can be used.
//! - Presentation order: the index table's temporal offsets; for AVC whose index marks B pictures
//!   but carries no temporal offsets, the picture order counts of the slice headers (8.2.1); for
//!   MPEG-2 whose index offsets are missing or inconsistent, the picture headers' temporal
//!   references.
//! - Audio: every PCM sound track (Broadcast Wave / AES3, ST 382; ST 331 AES3 elements in D-10)
//!   is presented as one multichannel stream, sample-exact.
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
    /// Sound tracks combined into one stream: (track, first stored sample frame).
    atracks: Vec<(usize, u64)>,
    /// Presented sample frames.
    aframes: u64,
    /// Media time the first-key floor left out at the front ([`MediaSource::dropped_lead_in`]).
    lead_in: Tick,
    /// The first display position before the floor, and whether older builds showed this track's
    /// pictures in stored order from there: an MPEG-2 track whose order now comes from its picture
    /// headers ([`MediaSource::picture_time_from_earlier_reading`]).
    earlier_reading: (i64, bool),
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
/// time, and from the same reads whether the first key picture is an IDR picture
/// ([`first_slice_is_idr`]). A failed read is an error; a `None` order means only that a slice
/// header was unreadable.
fn avc_order_from_samples(
    r: &dyn filmcraft_media::ByteReader,
    samples: &[craft_media::mxf::Sample],
    cap: usize,
) -> crate::Result<(Option<Vec<i64>>, Option<bool>)> {
    let mut failed = None;
    let mut key_idr = None;
    let mut key_seen = false;
    let heads = samples.iter().map_while(|s| match filmcraft_media::reader::read_range(r, s.offset, (s.size as usize).min(cap)) {
        Ok(h) => {
            if s.key && !key_seen {
                key_seen = true;
                key_idr = first_slice_is_idr(&h);
            }
            Some(h)
        }
        Err(e) => {
            failed = Some(CodecError::Container(format!("MXF: reading the picture at offset {}: {e}", s.offset)));
            None
        }
    });
    let order = avc_presentation_order(heads);
    match failed {
        Some(e) => Err(e),
        None => Ok((order, key_idr)),
    }
}

/// Reorder an AVC track with B pictures but no temporal offsets from its slice headers. Only
/// the slice headers are needed. The first picture of a stream has its parameter sets and SEI
/// in front of the slice, so a short head of every picture is read first and the long one only
/// if some slice header does not fit. `Some` when the order came from the bitstream, with
/// whether its first key picture is an IDR picture (see [`first_slice_is_idr`]); `None` when
/// the stored order stays.
fn apply_avc_bitstream_order(
    name: &str,
    r: &dyn filmcraft_media::ByteReader,
    t: &craft_media::mxf::EssenceTrack,
    vorder: &mut Vec<usize>,
    vpts: &mut Vec<i64>,
) -> crate::Result<Option<Option<bool>>> {
    if !(t.needs_reorder && matches!(t.codec, Codec::Avc { .. })) {
        return Ok(None);
    }
    let (order, key_idr) = match avc_order_from_samples(r, &t.samples, AVC_ORDER_HEAD)? {
        (Some(o), k) => (Some(o), k),
        (None, _) if t.samples.iter().all(|s| s.size as usize <= AVC_ORDER_HEAD) => (None, None),
        (None, _) => avc_order_from_samples(r, &t.samples, AVC_ORDER_HEAD_MAX)?,
    };
    let Some(pts) = order else {
        log::warn!("{name}: B pictures without temporal offsets and unreadable picture order: using stored order");
        return Ok(None);
    };
    *vorder = vec![0; pts.len()];
    for (s, &d) in pts.iter().enumerate() {
        if let Some(slot) = vorder.get_mut(d as usize) {
            *slot = s;
        }
    }
    *vpts = pts;
    Ok(Some(key_idr))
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

/// Presentation positions of MPEG-2 access units in stored order, from the picture headers:
/// a picture's `temporal_reference` counts display order within its GOP, and GOPs present in
/// the order their first pictures are stored. A GOP opens at its GOP header, or, in a stream
/// that omits them, at an I picture whose reference restarts the count. Pictures that share
/// a reference (the two fields of one frame) keep their stored order between themselves.
///
/// Without GOP headers, an I picture opens a GOP when its reference is not above the highest
/// one seen in the current GOP: within a GOP every anchor picture (I or P) presents after all
/// pictures stored before it, so only a restarted count goes back. The second field of a frame
/// stored as its own access unit shares the first field's reference and never opens a GOP.
///
/// References count modulo 1024: a P picture's is read as the first value at or above the highest
/// so far, a B picture's as the first value at or below the anchor stored before it, and an I
/// picture's as the value nearest the highest so far, so a count that runs on past 1023 keeps
/// counting. When a GOP runs so long that a picture reads as a reference another picture of the
/// GOP already holds (other than the two fields of one frame), the references have wrapped past
/// what they can tell apart: `None`, and the stream keeps its stored order.
///
/// `heads` is consumed one access unit at a time. Each must
/// reach the end of its first picture's coding extension, which alone says whether the picture is
/// a field (MPEG-1 has none: the first slice's start code). `None` when a head has no picture
/// header or stops short of this, or when references wrap as above.
pub fn mpeg2_presentation_order<H: AsRef<[u8]>>(heads: impl IntoIterator<Item = H>) -> Option<Vec<i64>> {
    let pictures: Option<Vec<StoredPicture>> = heads.into_iter().map(|h| StoredPicture::read(h.as_ref())).collect();
    mpeg2_order_of(&pictures?)
}

/// [`mpeg2_presentation_order`] of pictures already read from their heads, in stored order.
fn mpeg2_order_of(read: &[StoredPicture]) -> Option<Vec<i64>> {
    let mut pictures: Vec<StoredPicture> = Vec::with_capacity(read.len());
    // Field pictures, and how many of them complete the one stored just before.
    let (mut fields, mut seconds) = (0usize, 0usize);
    let mut whole_pairs = false;
    for &p in read {
        let mut p = StoredPicture { second_field: false, ..p };
        if p.structure != 3 {
            fields += 1;
            // a field sample that holds more than one picture holds the whole pair
            whole_pairs |= p.whole_frame;
            p.second_field = pictures.last().is_some_and(|first| p.completes(first));
            seconds += usize::from(p.second_field);
        }
        pictures.push(p);
    }
    // A track stores its fields one per access unit or in whole pairs, and a head may end before a
    // pair's second field. Stored one by one, about every other field completes the one before; in
    // whole pairs that is a coincidence (two GOPs meeting on the same reference).
    if whole_pairs || seconds * 4 < fields {
        pictures.iter_mut().for_each(|p| p.second_field = false);
    }

    let mut keys: Vec<(i64, i64)> = Vec::with_capacity(pictures.len());
    let mut gop = 0i64;
    let mut max_reference: Option<i64> = None;
    // The anchor (I or P picture) stored last in this GOP: the B pictures stored after it present
    // before it, and after the anchor stored before it.
    let mut anchor: Option<i64> = None;
    // How much of each reference this GOP holds: a frame takes all of it, a field half.
    let mut taken: std::collections::HashMap<i64, u8> = std::collections::HashMap::new();
    for p in &pictures {
        let unwrapped = match (max_reference, anchor) {
            (None, _) => p.reference,
            // a P picture presents after every picture stored before it, however many B pictures follow
            (Some(m), _) if p.coding_type == craft_video::mpeg2::PictureType::P => m + (p.reference - m).rem_euclid(1024),
            // a B picture presents before the anchor stored before it, however far back its reference is
            (Some(_), Some(a)) if p.coding_type == craft_video::mpeg2::PictureType::B => a - (a - p.reference).rem_euclid(1024),
            (Some(m), _) => m + (p.reference - m + 512).rem_euclid(1024) - 512,
        };
        let intra = matches!(p.coding_type, craft_video::mpeg2::PictureType::I | craft_video::mpeg2::PictureType::D);
        let opens = if p.gop_header { !keys.is_empty() } else { !p.second_field && intra && max_reference.is_some_and(|m| unwrapped <= m) };
        let key = if opens {
            gop += 1;
            max_reference = None;
            anchor = None;
            taken.clear();
            p.reference
        } else {
            unwrapped
        };
        // only a frame's second field may share a reference with the picture before it
        let share = taken.entry(key).or_insert(0);
        if *share > 0 && !p.second_field {
            return None;
        }
        *share += if p.whole_frame { 2 } else { 1 };
        if *share > 2 {
            return None;
        }
        max_reference = Some(max_reference.map_or(key, |m| m.max(key)));
        if p.coding_type != craft_video::mpeg2::PictureType::B {
            anchor = Some(key);
        }
        keys.push((gop, key));
    }
    let mut stored_by_key: Vec<usize> = (0..keys.len()).collect();
    stored_by_key.sort_by_key(|&s| keys[s]);
    let mut pts = vec![0i64; keys.len()];
    for (d, s) in stored_by_key.into_iter().enumerate() {
        pts[s] = d as i64;
    }
    Some(pts)
}

/// What [`mpeg2_presentation_order`] keeps of one access unit: its first picture's headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StoredPicture {
    reference: i64,
    coding_type: craft_video::mpeg2::PictureType,
    structure: u8,
    gop_header: bool,
    second_field: bool,
    /// The sample holds a whole frame: a frame picture or both fields of one.
    whole_frame: bool,
    /// The `closed_gop` flag of the GOP header in front of the picture; `None` without one. The
    /// leading B pictures of a closed GOP predict only from its first I picture, so they decode
    /// without the GOP before it. That holds when `broken_link` is set too: the flag only warns
    /// that a forward reference may be missing, and a closed GOP has none.
    closed_gop: Option<bool>,
}

impl StoredPicture {
    /// The first picture's headers in one access-unit head; `None` when it has no picture header
    /// or stops before the end of its coding extension (see [`mpeg2_presentation_order`]).
    fn read(h: &[u8]) -> Option<Self> {
        let au = craft_video::mpeg2::scan_access_unit(h);
        let (picture, extension) = au.pictures.first()?;
        // picture_structure: 1 top field, 2 bottom field, 3 frame (also MPEG-1, which has no extension)
        let structure = match extension {
            Some(e) => e.picture_structure,
            None if first_picture_headers_end(h) => 3,
            None => return None,
        };
        Some(StoredPicture {
            reference: picture.temporal_reference as i64,
            coding_type: picture.coding_type,
            structure,
            gop_header: au.gop.is_some(),
            closed_gop: au.gop.as_ref().map(|g| g.closed_gop),
            second_field: false,
            // a frame picture, or a sample that holds both fields of a frame
            whole_frame: structure == 3 || au.pictures.len() > 1,
        })
    }

    /// Whether this field picture can be the second field of the frame `first` begins. A GOP header
    /// never stands between the two, and their coding types pair as ISO/IEC 13818-2 allows: an I
    /// first field takes an I or P second field, a P one a P, and a B one a B. An I field after a P
    /// field opens the next GOP instead; a pair never spans two GOPs.
    fn completes(&self, first: &Self) -> bool {
        use craft_video::mpeg2::PictureType::{B, I, P};
        let types = matches!((first.coding_type, self.coding_type), (I, I | P) | (P, P) | (B, B));
        !first.second_field && !self.gop_header && first.reference == self.reference && first.structure + self.structure == 3 && types
    }
}

/// Whether `head` goes past the headers of its first picture: a start code other than an
/// extension or user data follows the picture header.
fn first_picture_headers_end(head: &[u8]) -> bool {
    use craft_video::mpeg2::headers;
    headers::start_codes(head).iter().skip_while(|c| c.1 != headers::PICTURE_START).skip(1).any(|c| c.1 != headers::EXTENSION && c.1 != headers::USER_DATA)
}

/// [`mpeg2_presentation_order`] over the first `cap` bytes of every picture, read lazily one
/// at a time. A failed read is an error; `Ok(None)` means only that a picture's headers were
/// unreadable or went past `cap`.
#[cfg(test)]
fn mpeg2_order_from_samples(r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample], cap: usize) -> crate::Result<Option<Vec<i64>>> {
    mpeg2_order_pass(r, samples, cap, &mut Vec::new())
}

/// One pass of [`mpeg2_order_from_samples`] that goes on from `pictures`, the pictures an
/// earlier pass at the same `cap` already read. A failed read is an error and leaves in
/// `pictures` every picture read before it, so a deferred read (bytes still loading) resumes
/// there instead of reading the whole track again.
fn mpeg2_order_pass(
    r: &dyn filmcraft_media::ByteReader,
    samples: &[craft_media::mxf::Sample],
    cap: usize,
    pictures: &mut Vec<StoredPicture>,
) -> crate::Result<Option<Vec<i64>>> {
    for s in samples.iter().skip(pictures.len()) {
        let head = filmcraft_media::reader::read_range(r, s.offset, (s.size as usize).min(cap))
            .map_err(|e| CodecError::Container(format!("MXF: reading the picture at offset {}: {e}", s.offset)))?;
        match StoredPicture::read(&head) {
            Some(p) => pictures.push(p),
            None => return Ok(None),
        }
    }
    Ok(mpeg2_order_of(pictures))
}

/// Bytes read from the front of every picture to find its picture header and picture coding
/// extension when the index has no usable temporal offsets (`mpeg2_presentation_order`), and the
/// longer read for pictures where that is not enough.
const MPEG2_ORDER_HEAD: usize = 2 << 10;
const MPEG2_ORDER_HEAD_MAX: usize = 16 << 10;

/// How far [`mpeg2_bitstream_order`] has got through a track: the head length it reads and the
/// pictures read so far, in stored order.
#[derive(Clone, Debug)]
struct Mpeg2Scan {
    cap: usize,
    pictures: Vec<StoredPicture>,
    /// The order, once the scan has finished.
    done: Option<Option<Vec<i64>>>,
}

impl Default for Mpeg2Scan {
    fn default() -> Self {
        Self { cap: MPEG2_ORDER_HEAD, pictures: Vec::new(), done: None }
    }
}

/// Presentation positions for an MPEG-2 track whose index carries no usable
/// temporal offsets, from the picture headers' temporal references
/// ([`mpeg2_presentation_order`]). `Ok(None)` when the headers cannot be read
/// or their references wrap: the caller keeps stored order. The short head is tried first, the long one
/// only when some picture's header and coding extension do not fit in it. The scan goes on from
/// `scan` and leaves its progress there when a read fails.
fn mpeg2_bitstream_order(r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample], scan: &mut Mpeg2Scan) -> crate::Result<Option<Vec<i64>>> {
    if let Some(done) = &scan.done {
        return Ok(done.clone());
    }
    if scan.cap == MPEG2_ORDER_HEAD {
        match mpeg2_order_pass(r, samples, MPEG2_ORDER_HEAD, &mut scan.pictures)? {
            Some(o) => {
                scan.done = Some(Some(o.clone()));
                return Ok(Some(o));
            }
            None if samples.iter().all(|s| s.size as usize <= MPEG2_ORDER_HEAD) => {
                scan.done = Some(None);
                return Ok(None);
            }
            None => *scan = Mpeg2Scan { cap: MPEG2_ORDER_HEAD_MAX, ..Mpeg2Scan::default() },
        }
    }
    let order = mpeg2_order_pass(r, samples, scan.cap, &mut scan.pictures)?;
    scan.done = Some(order.clone());
    Ok(order)
}

/// Which bytes and track an [`Mpeg2Scan`] belongs to: the name the file was opened under, the
/// bytes its reader reads ([`filmcraft_media::ByteReader::source_id`]), what the reader says of
/// them, and a digest of the track's index (every picture's offset and size).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mpeg2ScanKey {
    name: String,
    source: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
    index: u64,
}

impl Mpeg2ScanKey {
    /// `None` when the reader can't name its bytes: another reader with the same name, length and
    /// layout may read other bytes, so no scan is carried to or from it.
    fn of(name: &str, r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample]) -> Option<Self> {
        use std::hash::{Hash, Hasher};
        let source = r.source_id()?;
        let mut h = std::hash::DefaultHasher::new();
        samples.len().hash(&mut h);
        samples.iter().for_each(|s| (s.offset, s.size).hash(&mut h));
        Some(Self { name: name.to_owned(), source, len: r.len(), modified: r.modified(), index: h.finish() })
    }

    fn same_file(&self, name: &str, r: &dyn filmcraft_media::ByteReader) -> bool {
        self.name == name && Some(self.source) == r.source_id()
    }
}

/// Scans kept between attempts to open a file whose bytes are still loading (FilmCraft Web reads
/// files through a bounded chunk cache, and an open that meets bytes not fetched yet fails and is
/// retried). A scan of every picture header can need more of the file than that cache holds, so
/// each attempt goes on from where the last one stopped instead of starting over (and never
/// finishing). A finished scan stays until the open that asked for it ends without a deferred
/// read, so a deferred read after the scan does not cost it either. Least recently used first.
static MPEG2_SCANS: std::sync::Mutex<Vec<(Mpeg2ScanKey, Mpeg2Scan)>> = std::sync::Mutex::new(Vec::new());
/// Files whose scans [`MPEG2_SCANS`] keeps at once.
const MPEG2_SCANS_KEPT: usize = 4;

fn mpeg2_scans() -> std::sync::MutexGuard<'static, Vec<(Mpeg2ScanKey, Mpeg2Scan)>> {
    MPEG2_SCANS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Take the kept scan of `key` out of [`MPEG2_SCANS`], or a new one.
fn take_mpeg2_scan(key: &Mpeg2ScanKey) -> Mpeg2Scan {
    let mut scans = mpeg2_scans();
    match scans.iter().position(|(k, _)| k == key) {
        Some(i) => scans.remove(i).1,
        None => Mpeg2Scan::default(),
    }
}

/// Keep `scan` for `key`, the most recently used, dropping the least recently used past the bound.
fn keep_mpeg2_scan(key: Mpeg2ScanKey, scan: Mpeg2Scan) {
    let mut scans = mpeg2_scans();
    scans.retain(|(k, _)| *k != key);
    scans.push((key, scan));
    let over = scans.len().saturating_sub(MPEG2_SCANS_KEPT);
    scans.drain(..over);
}

/// Forget the scans kept for the file `name` read by `r`: its open has ended.
fn release_mpeg2_scans(name: &str, r: &dyn filmcraft_media::ByteReader) {
    mpeg2_scans().retain(|(k, _)| !k.same_file(name, r));
}

/// Whether a scan kept from an earlier attempt still matches the file: the last picture it read
/// reads the same now. The index digest in the key already covers every picture's place and
/// size; this catches a file rewritten in place with the same layout. A failed read is an error.
fn mpeg2_scan_still_matches(r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample], scan: &Mpeg2Scan) -> crate::Result<bool> {
    let Some((last, read)) = scan.pictures.len().checked_sub(1).and_then(|i| Some((samples.get(i)?, scan.pictures.get(i)?))) else {
        return Ok(true);
    };
    let head = filmcraft_media::reader::read_range(r, last.offset, (last.size as usize).min(scan.cap))
        .map_err(|e| CodecError::Container(format!("MXF: reading the picture at offset {}: {e}", last.offset)))?;
    Ok(StoredPicture::read(&head).as_ref() == Some(read))
}

/// A track's presentation order read from its picture headers ([`mpeg2_bitstream_order`]), and
/// what the same reads say of the GOP its first key picture opens.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mpeg2Order {
    /// Presentation position of each stored picture.
    pts: Vec<i64>,
    /// Whether that GOP is closed ([`StoredPicture::closed_gop`]); `None` when the key picture has no
    /// GOP header or none was read, and the floor stays conservative.
    key_gop_closed: Option<bool>,
}

impl Mpeg2Order {
    fn of(pts: Vec<i64>, samples: &[craft_media::mxf::Sample], pictures: &[StoredPicture]) -> Self {
        let key_gop_closed = samples.iter().position(|s| s.key).and_then(|k| pictures.get(k)).and_then(|p| p.closed_gop);
        Self { pts, key_gop_closed }
    }
}

/// The order of the GOPs `pictures` (a scan that stopped at a picture it could not read) holds
/// whole, and stored order from the GOP it stopped in: every GOP before the last GOP header read
/// is complete, and B pictures never present outside their GOP. `None` when no GOP header past
/// the first was read.
fn mpeg2_partial_order(pictures: &[StoredPicture], stored: usize) -> Option<Vec<i64>> {
    let whole = pictures.iter().rposition(|p| p.gop_header).filter(|&g| g > 0)?;
    let mut pts = mpeg2_order_of(pictures.get(..whole)?)?;
    pts.extend(whole as i64..stored as i64);
    Some(pts)
}

/// [`mpeg2_bitstream_order`] that goes on from the scan an earlier attempt to open the same bytes
/// left in [`MPEG2_SCANS`] when one of its reads was deferred, and leaves its own there for the
/// next attempt. A picture that can't be read means stored order from its GOP on
/// ([`mpeg2_partial_order`]): it fails when it is decoded, and the rest of the file, its sound
/// too, still opens, with the GOPs read before it in order and the first key picture's floor where
/// a complete reading puts it. Only a deferred read (bytes still loading) is an error, for the
/// caller to retry, and the retry goes on from where this attempt stopped.
fn mpeg2_readable_order(name: &str, r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample]) -> crate::Result<Option<Mpeg2Order>> {
    let key = Mpeg2ScanKey::of(name, r, samples);
    let mut scan = key.as_ref().map_or_else(Mpeg2Scan::default, take_mpeg2_scan);
    let order = match mpeg2_scan_still_matches(r, samples, &scan) {
        Ok(true) => mpeg2_bitstream_order(r, samples, &mut scan),
        Ok(false) => {
            scan = Mpeg2Scan::default();
            mpeg2_bitstream_order(r, samples, &mut scan)
        }
        Err(e) => {
            // what was read before can't be checked: read again from the start
            scan = Mpeg2Scan::default();
            Err(e)
        }
    };
    let deferred = order.is_err() && filmcraft_media::pending::is_set();
    let result = match order {
        Ok(pts) => Ok(pts.map(|pts| Mpeg2Order::of(pts, samples, &scan.pictures))),
        Err(e) if deferred => Err(e),
        Err(e) => {
            log::warn!("{name}: {e}: using stored order from that picture's GOP");
            Ok(mpeg2_partial_order(&scan.pictures, samples.len()).map(|pts| Mpeg2Order::of(pts, samples, &scan.pictures)))
        }
    };
    if let Some(key) = key
        && (result.is_ok() && scan.done.is_some() || deferred)
    {
        keep_mpeg2_scan(key, scan);
    }
    result
}

/// Apply [`mpeg2_bitstream_order`] to a track being opened: when its index
/// carries no usable temporal offsets, the presentation order comes from the
/// picture headers instead (#5004). An excerpt cut with `ffmpeg -c copy`
/// keeps offsets that reach past the cut; the demuxer counts the table
/// inconsistent and hands back stored order. Updates `vorder`/`vpts` in
/// place. `Some` when the order now comes from the bitstream, with whether
/// the first key picture's GOP is closed, read by the same scan
/// ([`Mpeg2Order::key_gop_closed`]); `None` when stored order stays.
fn apply_mpeg2_bitstream_order(
    name: &str,
    reader: &dyn filmcraft_media::ByteReader,
    track: &craft_media::mxf::EssenceTrack,
    vorder: &mut Vec<usize>,
    vpts: &mut Vec<i64>,
) -> crate::Result<Option<Option<bool>>> {
    if track.temporal_offsets || !matches!(track.codec, Codec::Mpeg2) {
        return Ok(None);
    }
    match mpeg2_readable_order(name, reader, &track.samples)? {
        Some(order) => {
            *vorder = vec![0; order.pts.len()];
            for (s, &d) in order.pts.iter().enumerate() {
                if let Some(slot) = usize::try_from(d).ok().and_then(|d| vorder.get_mut(d)) {
                    *slot = s;
                }
            }
            *vpts = order.pts;
            Ok(Some(order.key_gop_closed))
        }
        None => {
            log::warn!("{name}: no usable temporal offsets and no usable temporal references: using stored order");
            Ok(None)
        }
    }
}

/// Whether the first slice NAL unit (type 1 or 5) in an Annex B head is an IDR slice (type 5).
/// Nothing after an IDR picture in decoding order predicts from anything before it, so the
/// leading pictures of a track whose first key picture is one decode, and the floor does not
/// apply (as for a closed MPEG-2 GOP). A non-IDR I picture (an open GOP, a recovery point) is
/// `Some(false)`; `None` when the head has no slice NAL unit, and the caller floors as before.
fn first_slice_is_idr(head: &[u8]) -> Option<bool> {
    filmcraft_bitstream::annexb_nals(head).into_iter().find_map(|nal| match nal.first().map(|b| b & 0x1f) {
        Some(5) => Some(true),
        Some(1) => Some(false),
        _ => None,
    })
}

/// Presentation start for a track whose order came from the bitstream: the
/// pictures presenting before the first random-access picture are its GOP's
/// leading B pictures, predicted from the previous GOP. A file that starts at
/// that GOP (an excerpt, a cut) does not contain the previous GOP, so no
/// decoder can produce them: presentation starts at the key picture. A closed
/// GOP is the exception: its leading B pictures predict only from the key
/// picture, so they stay (`first_gop_closed` is `Some(true)`); when the flag
/// is unknown the floor stays conservative. Returns `(vfirst, vcount)`,
/// unchanged when the order did not come from the bitstream or nothing
/// presents before the key picture.
fn floor_at_first_key(
    vfirst: i64,
    vcount: i64,
    samples: &[craft_media::mxf::Sample],
    vpts: &[i64],
    bitstream_order: bool,
    first_gop_closed: Option<bool>,
) -> (i64, i64) {
    if !bitstream_order || first_gop_closed == Some(true) {
        return (vfirst, vcount);
    }
    let Some(key) = samples.iter().position(|s| s.key) else {
        return (vfirst, vcount);
    };
    let Some(&floor) = vpts.get(key) else {
        return (vfirst, vcount);
    };
    if floor <= vfirst {
        return (vfirst, vcount);
    }
    (floor, (vcount - (floor - vfirst)).max(0))
}

/// Sample frames at `rate_num / rate_den` Hz in `secs` (numerator, denominator) seconds, rounded
/// to the nearest frame; 0 for an invalid rate or a negative time.
fn sound_frames_in(secs: (i128, i128), rate_num: i128, rate_den: i128) -> u64 {
    if secs.0 <= 0 || secs.1 <= 0 || rate_num <= 0 || rate_den <= 0 {
        return 0;
    }
    let (n, d) = (secs.0 * rate_num, secs.1 * rate_den);
    u64::try_from((n + d / 2) / d).unwrap_or(u64::MAX)
}

impl MxfSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    /// Open from a random-access reader: only the KLV headers, metadata and index are read now.
    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let opened = Self::open_attempt(name, reader.clone());
        // A deferred read means the caller retries the open: keep the picture scan for it.
        if !filmcraft_media::pending::is_set() {
            release_mpeg2_scans(name, &*reader);
        }
        opened
    }

    fn open_attempt(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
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
        let mut earlier_reading = (0, false);
        let mut explicit_color = None;
        let mut mpeg2_header = Vec::new();
        let mut dng = None;
        // Source time the first-key floor skips at the front of the video, in seconds as
        // (numerator, denominator); the sound tracks skip the same time so they stay in sync.
        let mut vskip_secs: (i128, i128) = (0, 1);
        if let Some(vi) = vtrack {
            let t = &file.tracks[vi];
            let p = t.picture.clone().unwrap_or_default();
            vpts = t.samples.iter().map(|s| s.pts).collect();
            vorder = t.display_order.clone();
            let avc_order = apply_avc_bitstream_order(name, &*bytes.0, t, &mut vorder, &mut vpts)?;
            let mpeg2_order = apply_mpeg2_bitstream_order(name, &*bytes.0, t, &mut vorder, &mut vpts)?;
            let bitstream_order = avc_order.is_some() || mpeg2_order.is_some();
            vfirst = t.first_edit_unit().min(vorder.len() as i64);
            let avail = vorder.len() as i64 - vfirst;
            vcount = t.duration.map_or(avail, |d| d.min(avail)).max(0);
            // both read by the scan that gave the order
            let closed_first_gop = match mpeg2_order {
                Some(closed) => closed,
                None => avc_order.flatten(),
            };
            let unfloored = vfirst;
            // older builds showed an MPEG-2 track in stored order; they already ordered AVC
            earlier_reading = (unfloored, mpeg2_order.is_some());
            (vfirst, vcount) = floor_at_first_key(vfirst, vcount, &t.samples, &vpts, bitstream_order, closed_first_gop);
            let rate = if t.edit_rate.is_valid() { FrameRate::new(t.edit_rate.num as i64, t.edit_rate.den as i64) } else { FrameRate::FPS_25 };
            vskip_secs = ((vfirst - unfloored) as i128 * rate.den as i128, (rate.num as i128).max(1));
            // MPEG-2 (D-10 / IMX, XDCAM): the sequence header of the first picture
            let mpeg = (t.codec == Codec::Mpeg2)
                .then(|| file.read_sample(&bytes, vi, 0).ok())
                .flatten()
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
                mpeg2_header = header.clone();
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
            });
        }
        // Audio: all PCM sound tracks of the first track's rate, channels in track order
        let mut audio = None;
        let mut combined = Vec::new();
        let mut aframes = u64::MAX;
        if let Some(&a0) = atracks.first() {
            let si0 = file.tracks[a0].sound.clone().unwrap_or_default();
            let rate = si0.sample_rate;
            let mut channels: u32 = 0;
            for &ai in &atracks {
                let t = &file.tracks[ai];
                let Some(si) = t.sound.as_ref() else { continue };
                if si.sample_rate != rate {
                    continue;
                }
                let (n, d) = t.samples_per_edit_unit();
                let origin = (t.first_edit_unit() as i128 * n as i128 / d.max(1) as i128) as u64;
                // the time the video floor skipped, in this track's sample frames
                let skip = sound_frames_in(vskip_secs, si.sample_rate.num as i128, si.sample_rate.den as i128);
                let first = origin.saturating_add(skip);
                let stored = t.stored_sample_frames().saturating_sub(first);
                let presented = t.duration.map_or(stored, |du| ((du as i128 * n as i128 / d.max(1) as i128) as u64).saturating_sub(skip).min(stored));
                aframes = aframes.min(presented);
                let next =
                    channels.checked_add(si.channels.max(1)).ok_or_else(|| CodecError::Unsupported("MXF: combined audio channel count overflows".into()))?;
                if next > filmcraft_media::MAX_AUDIO_CHANNELS {
                    return Err(CodecError::Unsupported(format!("MXF: combined audio exceeds {} channels", filmcraft_media::MAX_AUDIO_CHANNELS)));
                }
                channels = next;
                combined.push((ai, first));
            }
            let sr = if rate.is_valid() { (rate.num as f64 / rate.den as f64).round() as u32 } else { 48_000 };
            if let Ok((sr, channels)) = filmcraft_media::bounded_audio_dimensions(sr, channels) {
                audio = Some(AudioStreamInfo { sample_rate: sr, channels, codec: file.tracks[a0].codec.name().into(), bits_per_sample: Some(si0.bits) });
            }
        }
        if aframes == u64::MAX {
            aframes = 0;
        }
        let duration = match (&video, &audio) {
            (Some(v), _) => v.frame_rate.tick_of(vcount),
            (None, Some(a)) => Tick::from_units(aframes as i64, a.sample_rate as i64),
            _ => Tick::ZERO,
        };
        let mut info = MediaInfo {
            name: name.to_string(),
            kind: if video.is_some() { MediaKind::Movie } else { MediaKind::AudioOnly },
            duration,
            video,
            audio_streams: audio.into_iter().collect(),
            container: format!("MXF {}", file.operational_pattern.name()),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: Some(bytes.0.len()),
        };
        // the source timecode names the first presented picture: when the first-key floor skips
        // pictures, it starts that many frames later than the material
        let fr = info.frame_rate();
        let skipped = i64::try_from(sound_frames_in(vskip_secs, fr.num as i128, fr.den as i128)).unwrap_or(i64::MAX);
        info.start_timecode = file.timecode.as_ref().map(|tc| start_frames(tc, fr).saturating_add(skipped));
        let lead_in = fr.tick_of(skipped);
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
            atracks: combined,
            lead_in,
            earlier_reading,
            aframes,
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

    fn dropped_lead_in(&self) -> Tick {
        self.lead_in
    }

    fn picture_time_from_earlier_reading(&self, t: Tick) -> Option<Tick> {
        let (first, stored_order) = self.earlier_reading;
        if !stored_order {
            let now = t - self.lead_in;
            return (now >= Tick::ZERO).then_some(now);
        }
        // the older reading showed display position `first + f` as stored picture `first + f`
        let rate = self.info.frame_rate();
        let shown = self.vcount + (self.vfirst - first);
        if shown <= 0 {
            return None;
        }
        let stored = first + rate.frame_at(t.max(Tick::ZERO)).clamp(0, shown - 1);
        let now = *self.vpts.get(usize::try_from(stored).ok()?)? - self.vfirst;
        (0..self.vcount).contains(&now).then(|| rate.tick_of(now))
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

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let ainfo = self.info.audio().ok_or(MediaError::NoStream("audio"))?;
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
        // clip the request to the presented range [0, aframes)
        let a = s0.max(0);
        let b = s0.saturating_add(need_i64).min(self.aframes as i64);
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need]; ch];
        if b > a {
            let mut c0 = 0;
            for &(ti, first) in &self.atracks {
                let pcm = self.file.read_pcm(&self.bytes, ti, first + a as u64, (b - a) as usize).map_err(|e| MediaError::Decode(e.to_string()))?;
                for (k, p) in pcm.into_iter().enumerate() {
                    if let Some(dst) = src.get_mut(c0 + k) {
                        let at = (a - s0) as usize;
                        dst[at..at + p.len()].copy_from_slice(&p);
                    }
                }
                c0 += self.file.tracks[ti].sound.as_ref().map_or(1, |s| s.channels.max(1) as usize);
            }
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
        s.dng.as_mut()?.settings = *settings;
        Some(Arc::new(s))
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
        let e = avc_order_from_samples(&Failing, &samples, AVC_ORDER_HEAD).map(|_| ()).unwrap_err();
        assert!(matches!(e, CodecError::Container(ref m) if m.contains("disk gone")), "{e}");
    }

    /// One MPEG-1 access-unit head: an optional GOP header, one picture header and the first
    /// slice's start code.
    /// `coding_type` is the MPEG-2 picture_coding_type (1 I, 2 P, 3 B).
    fn mpeg2_head(closed_gop: Option<bool>, temporal_reference: u16, coding_type: u8) -> Vec<u8> {
        let mut head = Vec::new();
        if let Some(closed) = closed_gop {
            head.extend_from_slice(&[0, 0, 1, 0xB8, 0, 0, 0, if closed { 0x40 } else { 0 }]);
        }
        let word = ((temporal_reference as u32) << 22) | ((coding_type as u32) << 19);
        head.extend_from_slice(&[0, 0, 1, 0x00]);
        head.extend_from_slice(&word.to_be_bytes());
        head.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 0x01]);
        head
    }

    /// [`mpeg2_head`] for one field picture: a picture coding extension with
    /// `picture_structure` 1 (top) or 2 (bottom) follows the picture header.
    fn mpeg2_field_head(temporal_reference: u16, coding_type: u8, structure: u8) -> Vec<u8> {
        let mut head = mpeg2_head(None, temporal_reference, coding_type);
        head.truncate(head.len() - 4);
        head.extend_from_slice(&[0, 0, 1, 0xB5, 0x8F, 0xFF, 0xF0 | structure, 0, 0, 0, 0]);
        head
    }

    #[test]
    fn gops_without_headers_open_at_a_restarted_intra_picture() {
        // stored I(2) B(0) B(1) I(2) B(0) B(1), no GOP headers: the second I
        // picture's reference is above the B picture stored just before it,
        // but not above the GOP's anchor, so it opens the second GOP
        let heads = [(2, 1), (0, 3), (1, 3), (2, 1), (0, 3), (1, 3)].map(|(r, t)| mpeg2_head(None, r, t));
        let vpts = mpeg2_presentation_order(heads).expect("synthetic heads carry picture headers");
        assert_eq!(vpts, [2, 0, 1, 5, 3, 4]);
    }

    #[test]
    fn second_field_of_an_intra_frame_stays_in_its_gop() {
        // field pictures stored one per access unit, two GOPs of I(2) B(0) B(1)
        // without GOP headers: each frame's two fields share a reference, and
        // the intra frame's second field must not open a GOP of its own
        let gop = [(2, 1, 1), (2, 1, 2), (0, 3, 1), (0, 3, 2), (1, 3, 1), (1, 3, 2)];
        let heads: Vec<Vec<u8>> = gop.iter().chain(gop.iter()).map(|&(r, t, s)| mpeg2_field_head(r, t, s)).collect();
        let vpts = mpeg2_presentation_order(&heads).expect("synthetic heads carry picture headers");
        assert_eq!(vpts, [4, 5, 0, 1, 2, 3, 10, 11, 6, 7, 8, 9]);
    }

    #[test]
    fn a_coding_extension_past_the_short_head_is_read() {
        // one GOP of I(2) B(0) B(1) as field pairs, one field per sample; the short head ends
        // between the I fields' picture header and the extension that says they are fields
        let mut bytes = Vec::new();
        let mut samples = Vec::new();
        for (r, t, s) in [(2, 1, 1), (2, 1, 2), (0, 3, 1), (0, 3, 2), (1, 3, 1), (1, 3, 2)] {
            let head = mpeg2_field_head(r, t, s);
            let header = mpeg2_head(None, r, t).len() - 4;
            let offset = bytes.len() as u64;
            bytes.resize(bytes.len() + if t == 1 { MPEG2_ORDER_HEAD - header } else { 0 }, 0);
            bytes.extend(head);
            samples.push(craft_media::mxf::Sample { offset, size: (bytes.len() as u64 - offset) as u32, pts: 0, key: t == 1, b_picture: t == 3 });
        }
        let reader = filmcraft_media::reader::MemReader(bytes.into());
        assert_eq!(mpeg2_order_from_samples(&reader, &samples, MPEG2_ORDER_HEAD).unwrap(), None);
        assert_eq!(mpeg2_bitstream_order(&reader, &samples, &mut Mpeg2Scan::default()).unwrap(), Some(vec![4, 5, 0, 1, 2, 3]));
    }

    #[test]
    fn a_gop_after_a_whole_field_pair_is_not_taken_for_its_second_field() {
        // each sample holds both fields of a frame; B(1) is bottom field first, and the next
        // GOP's I(1) is top field first with the same reference
        let pair = |r, t, first| [mpeg2_field_head(r, t, first), mpeg2_field_head(r, t, 3 - first)].concat();
        let heads = [pair(2, 1, 1), pair(0, 3, 1), pair(1, 3, 2), pair(1, 1, 1), pair(0, 3, 1)];
        assert_eq!(mpeg2_presentation_order(heads), Some(vec![2, 0, 1, 4, 3]));
    }

    #[test]
    fn a_field_pair_never_spans_two_gops() {
        // whole field pairs, each head cut after its first field, no GOP headers: I(0) P(1) top
        // field first, then a GOP of I(1) B(0) bottom field first. The I field after the P field
        // shares its reference and parity pairing, but a P first field takes only a P second field,
        // so the I field opens the second GOP and its B picture presents before it
        let heads = [(0, 1, 1), (1, 2, 1), (1, 1, 2), (0, 3, 2)].map(|(r, t, s)| mpeg2_field_head(r, t, s));
        assert_eq!(mpeg2_presentation_order(heads), Some(vec![0, 1, 3, 2]));
        // stored one field per sample, an I frame's second field may still be a P field
        let heads = [(1, 1, 1), (1, 2, 2), (0, 3, 1), (0, 3, 2)].map(|(r, t, s)| mpeg2_field_head(r, t, s));
        assert_eq!(mpeg2_presentation_order(heads), Some(vec![2, 3, 0, 1]));
    }

    #[test]
    fn references_past_1023_keep_counting() {
        let heads = (0..1030u16).map(|r| mpeg2_head(None, r % 1024, if r == 0 { 1 } else { 2 }));
        assert_eq!(mpeg2_presentation_order(heads), Some((0..1030).collect()));
    }

    #[test]
    fn a_gop_whose_references_wrap_keeps_stored_order() {
        // stored I(0) P(1024) B(1)..B(1023) with no GOP header: the P picture's reference wraps to
        // the I picture's, so the B pictures cannot be placed and the track keeps stored order
        let heads = [(0u16, 1u8), (0, 2)].into_iter().chain((1..1024).map(|r| (r, 3))).map(|(r, t)| mpeg2_head(None, r, t));
        assert_eq!(mpeg2_presentation_order(heads), None);
    }

    #[test]
    fn two_first_fields_on_one_reference_keep_stored_order() {
        // heads cut after their first field: stored I(0) P(1024) B(1)..B(1023), all top fields.
        // The P field wraps onto the I field's reference but cannot be its second field (same
        // parity), so the B fields cannot be placed and the track keeps stored order
        let heads = [(0u16, 1u8), (0, 2)].into_iter().chain((1..1024).map(|r| (r, 3))).map(|(r, t)| mpeg2_field_head(r, t, 1));
        assert_eq!(mpeg2_presentation_order(heads), None);
    }

    #[test]
    fn unreadable_mpeg2_pictures_keep_stored_order_and_a_deferred_one_is_retried() {
        let samples = [craft_media::mxf::Sample { offset: 0, size: 100, pts: 0, key: true, b_picture: false }];
        let _ = filmcraft_media::pending::take();
        assert_eq!(mpeg2_readable_order("t", &Failing, &samples).unwrap(), None);
        struct Loading;
        impl filmcraft_media::ByteReader for Loading {
            fn len(&self) -> u64 {
                1 << 20
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
                Err(filmcraft_media::pending::would_block())
            }
        }
        assert!(mpeg2_readable_order("t", &Loading, &samples).is_err());
        assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
    }

    /// Pictures stored one after another, each `head` padded to `size` bytes, and their samples.
    fn mpeg2_track(heads: &[Vec<u8>], size: usize) -> (Vec<u8>, Vec<craft_media::mxf::Sample>) {
        let mut bytes = Vec::new();
        let mut samples = Vec::new();
        for (i, h) in heads.iter().enumerate() {
            let offset = bytes.len() as u64;
            bytes.extend_from_slice(h);
            bytes.resize(offset as usize + size.max(h.len()), 0);
            samples.push(craft_media::mxf::Sample { offset, size: (bytes.len() as u64 - offset) as u32, pts: 0, key: i == 0, b_picture: false });
        }
        (bytes, samples)
    }

    /// Stored I(2) B(0) B(1) P(5) B(3) B(4) ... over `gops` GOPs without GOP headers.
    fn mpeg2_ibb_heads(gops: u16) -> Vec<Vec<u8>> {
        (0..gops).flat_map(|_| [(2, 1), (0, 3), (1, 3), (5, 2), (3, 3), (4, 3)]).map(|(r, t)| mpeg2_head(None, r, t)).collect()
    }

    /// A file behind a cache that holds `budget` reads: each attempt to open it serves that many,
    /// then defers the next and forgets what it served, like FilmCraft Web's chunk cache when the
    /// pictures a scan needs span more than it holds. `reads` counts the reads served.
    /// `source` names its bytes ([`filmcraft_media::ByteReader::source_id`]), as a web Blob's id
    /// does.
    struct Evicting {
        bytes: Vec<u8>,
        budget: usize,
        source: u64,
        left: std::sync::atomic::AtomicUsize,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl Evicting {
        fn new(bytes: Vec<u8>, budget: usize) -> Self {
            Self::named(bytes, budget, 1)
        }
        fn named(bytes: Vec<u8>, budget: usize, source: u64) -> Self {
            Self { bytes, budget, source, left: budget.into(), reads: 0.into() }
        }
    }

    impl filmcraft_media::ByteReader for Evicting {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn source_id(&self) -> Option<u64> {
            Some(self.source)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            use std::sync::atomic::Ordering::SeqCst;
            if self.left.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_err() {
                self.left.store(self.budget, SeqCst);
                return Err(filmcraft_media::pending::would_block());
            }
            self.reads.fetch_add(1, SeqCst);
            filmcraft_media::ByteReader::read_at(&filmcraft_media::reader::MemReader(self.bytes.clone().into()), offset, buf)
        }
    }

    /// Open attempts until one is not deferred, as the web import retries them; the order and the
    /// attempts it took, or `None` past `limit` attempts. Each attempt ends as an open does.
    fn mpeg2_open_attempts(
        name: &str,
        r: &dyn filmcraft_media::ByteReader,
        samples: &[craft_media::mxf::Sample],
        limit: usize,
    ) -> Option<(Option<Vec<i64>>, usize)> {
        for attempt in 1..=limit {
            let _ = filmcraft_media::pending::take();
            let order = mpeg2_readable_order(name, r, samples);
            if filmcraft_media::pending::take() {
                continue;
            }
            release_mpeg2_scans(name, r);
            return Some((order.ok()?.map(|o| o.pts), attempt));
        }
        None
    }

    #[test]
    fn a_scan_larger_than_the_cache_finishes_across_deferred_reads() {
        let heads = mpeg2_ibb_heads(10);
        let (bytes, samples) = mpeg2_track(&heads, 64);
        let whole = mpeg2_presentation_order(&heads);
        assert!(whole.is_some());
        // a cache that holds a fifth of the pictures: no attempt can read them all
        let reader = Evicting::new(bytes, heads.len() / 5);
        let (order, attempts) =
            mpeg2_open_attempts("evicting.mxf", &reader, &samples, heads.len()).expect("the open finishes once every picture has been read once");
        assert_eq!(order, whole);
        assert!(attempts > 1, "the cache was smaller than the scan");
    }

    #[test]
    fn a_scan_that_needs_the_long_head_finishes_across_deferred_reads() {
        // each I picture's coding extension lies past the short head, so the scan reads every
        // picture again with the long one
        let heads: Vec<Vec<u8>> = (0..6)
            .flat_map(|_| [(2, 1), (0, 3), (1, 3), (5, 2), (3, 3), (4, 3)])
            .map(|(r, t)| if t == 1 { [vec![0u8; MPEG2_ORDER_HEAD], mpeg2_head(None, r, t)].concat() } else { mpeg2_head(None, r, t) })
            .collect();
        let (bytes, samples) = mpeg2_track(&heads, 64);
        let whole = mpeg2_bitstream_order(&filmcraft_media::reader::MemReader(bytes.clone().into()), &samples, &mut Mpeg2Scan::default()).unwrap();
        assert!(whole.is_some());
        let reader = Evicting::new(bytes, heads.len() / 4);
        let (order, _) = mpeg2_open_attempts("evicting-long.mxf", &reader, &samples, 3 * heads.len()).expect("the open finishes");
        assert_eq!(order, whole);
    }

    #[test]
    fn a_changed_file_does_not_take_the_scan_of_the_one_before() {
        // the first file's scan stops part way; the file is then rewritten in place with the same
        // layout and other temporal references
        let first = mpeg2_ibb_heads(4);
        let changed: Vec<Vec<u8>> = (0..24u16).map(|r| mpeg2_head(None, r, if r == 0 { 1 } else { 2 })).collect();
        let (bytes, samples) = mpeg2_track(&first, 64);
        let (changed_bytes, changed_samples) = mpeg2_track(&changed, 64);
        assert_eq!(changed_samples.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>(), samples.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>());
        let _ = filmcraft_media::pending::take();
        assert!(mpeg2_readable_order("changed.mxf", &Evicting::new(bytes, 12), &samples).is_err());
        assert!(filmcraft_media::pending::take());
        let reader = filmcraft_media::reader::MemReader(changed_bytes.into());
        let (order, _) = mpeg2_open_attempts("changed.mxf", &reader, &changed_samples, 1).expect("nothing defers");
        assert_eq!(order, mpeg2_presentation_order(&changed));
    }

    #[test]
    fn another_file_with_the_same_layout_does_not_take_the_scan() {
        // two files under one name, of one length and layout, whose last pictures read the same
        // but whose first GOP differs: I(2) B(0) B(1) in one, I(0) P(1) P(2) in the other. The
        // first one's scan stops part way; the second, read by another reader, is its own.
        let first = mpeg2_ibb_heads(4);
        let mut other = first.clone();
        for (i, (r, t)) in [(0u16, 1u8), (1, 2), (2, 2)].into_iter().enumerate() {
            other[i] = mpeg2_head(None, r, t);
        }
        let (bytes, samples) = mpeg2_track(&first, 64);
        let (other_bytes, other_samples) = mpeg2_track(&other, 64);
        assert_eq!(other_samples.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>(), samples.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>());
        assert_eq!(other.last(), first.last());
        let _ = filmcraft_media::pending::take();
        assert!(mpeg2_readable_order("same.mxf", &Evicting::named(bytes, 12, 7), &samples).is_err());
        assert!(filmcraft_media::pending::take());
        let reader = Evicting::named(other_bytes, usize::MAX, 8);
        let (order, _) = mpeg2_open_attempts("same.mxf", &reader, &other_samples, 1).expect("nothing defers");
        assert_eq!(order, mpeg2_presentation_order(&other));
        assert_ne!(order, mpeg2_presentation_order(&first));
        release_mpeg2_scans("same.mxf", &Evicting::named(Vec::new(), 0, 7));
    }

    #[test]
    fn a_reader_that_cannot_name_its_bytes_takes_no_scan() {
        let heads = mpeg2_ibb_heads(2);
        let (bytes, samples) = mpeg2_track(&heads, 64);
        let reader = filmcraft_media::reader::MemReader(bytes.into());
        let _ = filmcraft_media::pending::take();
        let order = mpeg2_readable_order("unnamed.mxf", &reader, &samples).unwrap();
        assert_eq!(order.map(|o| o.pts), mpeg2_presentation_order(&heads));
        assert!(mpeg2_scans().iter().all(|(k, _)| k.name != "unnamed.mxf"), "nothing is kept for a reader that can't be matched again");
    }

    #[test]
    fn an_unreadable_picture_keeps_the_gops_before_it_in_order() {
        // GOPs with headers, stored I(2) B(0) B(1) P(5) B(3) B(4); the third GOP's pictures can't
        // be read, for good
        let heads: Vec<Vec<u8>> = (0..4)
            .flat_map(|_| [(Some(false), 2, 1), (None, 0, 3), (None, 1, 3), (None, 5, 2), (None, 3, 3), (None, 4, 3)])
            .map(|(g, r, t)| mpeg2_head(g, r, t))
            .collect();
        let (bytes, samples) = mpeg2_track(&heads, 64);
        struct FailFrom(Vec<u8>, u64);
        impl filmcraft_media::ByteReader for FailFrom {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
                if offset >= self.1 {
                    return Err(std::io::Error::other("bad sector"));
                }
                filmcraft_media::ByteReader::read_at(&filmcraft_media::reader::MemReader(self.0.clone().into()), offset, buf)
            }
        }
        let _ = filmcraft_media::pending::take();
        let order = mpeg2_readable_order("bad.mxf", &FailFrom(bytes, samples[13].offset), &samples).unwrap().expect("the GOPs read whole keep their order");
        assert!(!filmcraft_media::pending::take());
        let whole = mpeg2_presentation_order(&heads).unwrap();
        assert_eq!(order.pts[..12], whole[..12], "the two GOPs before the unreadable picture are in order");
        assert!(order.pts[12..].iter().zip(12..).all(|(&p, s)| p == s), "from its GOP on, stored order");
        // so the floor at the first key picture is where a complete reading puts it
        assert_eq!(floor_at_first_key(0, 24, &samples, &order.pts, true, order.key_gop_closed), floor_at_first_key(0, 24, &samples, &whole, true, Some(false)));
        assert!(floor_at_first_key(0, 24, &samples, &order.pts, true, order.key_gop_closed).0 > 0);
    }

    #[test]
    fn the_key_gops_closed_flag_comes_from_the_scan() {
        // a closed GOP whose leading B pictures stay: the flag is read with the picture headers,
        // so a reader that defers every read after the scan still keeps them
        let heads = [
            mpeg2_head(Some(true), 2, 1),
            mpeg2_head(None, 0, 3),
            mpeg2_head(None, 1, 3),
            mpeg2_head(None, 5, 2),
            mpeg2_head(None, 3, 3),
            mpeg2_head(None, 4, 3),
        ];
        let (bytes, samples) = mpeg2_track(&heads, 64);
        let reader = Evicting::named(bytes, heads.len(), 9);
        let _ = filmcraft_media::pending::take();
        let order = mpeg2_readable_order("closed.mxf", &reader, &samples).unwrap().unwrap();
        assert!(!filmcraft_media::pending::take(), "nothing past the scan was read");
        assert_eq!(order.key_gop_closed, Some(true));
        assert_eq!(floor_at_first_key(0, 6, &samples, &order.pts, true, order.key_gop_closed), (0, 6));
        release_mpeg2_scans("closed.mxf", &reader);
    }

    #[test]
    fn a_finished_open_lets_its_scan_go() {
        use std::sync::atomic::Ordering::SeqCst;
        let heads = mpeg2_ibb_heads(2);
        let (bytes, samples) = mpeg2_track(&heads, 64);
        let reader = Evicting::new(bytes, usize::MAX);
        let _ = filmcraft_media::pending::take();
        let first = mpeg2_readable_order("released.mxf", &reader, &samples).unwrap();
        // a retried open (a later read deferred) takes the finished scan without reading again
        let read = reader.reads.load(SeqCst);
        assert_eq!(mpeg2_readable_order("released.mxf", &reader, &samples).unwrap(), first);
        let retried = reader.reads.load(SeqCst);
        assert!(retried - read < heads.len(), "the retry took the kept scan instead of reading every picture");
        // once an open ends, the next one scans the file afresh
        release_mpeg2_scans("released.mxf", &reader);
        assert_eq!(mpeg2_readable_order("released.mxf", &reader, &samples).unwrap(), first);
        assert!(reader.reads.load(SeqCst) - retried >= heads.len(), "the scan was let go with its open");
        release_mpeg2_scans("released.mxf", &reader);
    }

    #[test]
    fn whole_field_pairs_whose_references_wrap_keep_stored_order() {
        // each sample holds both fields of a frame: stored I(0) P(1024) B(1)..B(1023) with no GOP
        // header, so the P pair wraps onto the I pair's reference and the track keeps stored order
        let pair = |r, t| [mpeg2_field_head(r, t, 1), mpeg2_field_head(r, t, 2)].concat();
        let heads = [(0u16, 1u8), (0, 2)].into_iter().chain((1..1024).map(|r| (r, 3))).map(|(r, t)| pair(r, t));
        assert_eq!(mpeg2_presentation_order(heads), None);
    }

    #[test]
    fn b_pictures_far_below_their_anchor_present_before_it() {
        let heads = [(0u16, 1u8), (600, 2)].into_iter().chain((1..600).map(|r| (r, 3))).map(|(r, t)| mpeg2_head(None, r, t));
        assert_eq!(mpeg2_presentation_order(heads), Some([0, 600].into_iter().chain(1..600).collect()));
    }

    #[test]
    fn avc_key_picture_kind_reads_from_its_first_slice() {
        // an IDR key picture keeps its leading pictures (no floor); a non-IDR I picture
        // (open GOP) and a head without a slice keep the floor
        let sei_then = |nal_header: u8| vec![0, 0, 0, 1, 0x06, 0x05, 0x01, 0x00, 0x80, 0, 0, 0, 1, nal_header, 0x88, 0x84];
        assert_eq!(first_slice_is_idr(&sei_then(0x65)), Some(true));
        assert_eq!(first_slice_is_idr(&sei_then(0x41)), Some(false));
        assert_eq!(first_slice_is_idr(&[0, 0, 0, 1, 0x67, 0x42, 0, 0x1e]), None);
    }

    /// An AVC MXF at 25 fps with index B flags and no temporal offsets, one 48 kHz 16-bit mono
    /// sound track and a 10:00:00:00 start timecode. Coded as IDR(0) P(3) B(1) B(2) P(6) B(4)
    /// B(5); with `open`, the IDR picture is left out and P(3) is stored first as the key picture
    /// (a non-IDR key: an open GOP whose B(1) and B(2) predict from a picture the file lacks).
    fn avc_b_mxf(open: bool) -> MxfSource {
        use craft_media::mxf::{
            CodedKind, FrameInfo, MxfWriter, PackageIds, Pattern, PictureCoding, PictureDesc, Rational, SoundDesc, StartTimecode, WriterConfig,
        };
        use craft_video::h264::{Encoder, EncoderConfig, YuvFrame};
        let cfg = EncoderConfig { bframes: 2, keyint: 250, scenecut: false, aud: false, threads: 1, ..EncoderConfig::new(128, 64, 25, 1) };
        let mut enc = Encoder::new(cfg).unwrap();
        let mut packets = Vec::new();
        for i in 0..7u8 {
            let y = vec![16 + i * 20; 128 * 64];
            let c = vec![128u8; 64 * 32];
            packets.extend(enc.encode(&YuvFrame { y: &y, u: &c, v: &c, y_stride: 128, uv_stride: 64 }, i as i64).unwrap());
        }
        packets.extend(enc.flush());
        assert_eq!(packets.len(), 7);
        // the parameter sets of the IDR access unit, for an open file that starts without it
        let mut params = Vec::new();
        for nal in filmcraft_bitstream::annexb_nals(&packets[0].data) {
            if matches!(nal[0] & 0x1F, 7 | 8) {
                params.extend_from_slice(&[0, 0, 0, 1]);
                params.extend_from_slice(nal);
            }
        }
        let mut wc = WriterConfig::new(Pattern::Op1a, Rational::new(25, 1), PackageIds::from_seed("avc-b", "avc-b"));
        wc.picture = Some(PictureDesc::new(PictureCoding::Avc { profile_idc: 100, intra: false }, 128, 64));
        wc.sound = vec![SoundDesc { sample_rate: 48_000, channels: 1, bits: 16 }];
        wc.timecode = Some(StartTimecode { frames: 10 * 3600 * 25, rate: Rational::new(25, 1), drop_frame: false });
        let mut w = MxfWriter::new(std::io::Cursor::new(Vec::new()), wc).unwrap();
        let skip = usize::from(open);
        for (i, p) in packets.iter().enumerate().skip(skip) {
            let key = i == skip;
            let data = if key && open { [params.as_slice(), &p.data].concat() } else { p.data.clone() };
            let kind = match p.frame_type {
                craft_video::h264::FrameType::Idr | craft_video::h264::FrameType::I => CodedKind::Intra,
                craft_video::h264::FrameType::P => CodedKind::Predicted,
                craft_video::h264::FrameType::B => CodedKind::Bidirectional,
            };
            // no temporal offsets: the stored position stands
            w.push_picture(&data, FrameInfo { key, kind, display: None }).unwrap();
            w.push_sound(0, &vec![0u8; 1920 * 2]).unwrap();
        }
        let bytes = w.finish().unwrap().into_inner();
        MxfSource::open(if open { "open.mxf" } else { "idr.mxf" }, bytes.into()).unwrap()
    }

    #[test]
    fn avc_floor_moves_picture_sound_and_timecode_together() {
        // open GOP: B(1) and B(2) present before the key picture P(3) but cannot be decoded, so
        // presentation starts at the key picture, two frames in, and the sound and the source
        // timecode start two frames later with it
        let src = avc_b_mxf(true);
        let vi = src.vtrack.unwrap();
        assert!(src.file.tracks[vi].needs_reorder);
        assert!(!src.file.tracks[vi].temporal_offsets);
        assert_eq!(src.vpts, [2, 0, 1, 5, 3, 4]);
        assert_eq!((src.vfirst, src.vcount), (2, 4));
        assert_eq!(src.vorder[src.vfirst as usize], 0, "the first presented picture is the stored key picture");
        assert_eq!(src.atracks[0].1, 2 * 1920);
        assert_eq!(src.aframes, 4 * 1920);
        assert_eq!(src.info.start_timecode, Some(10 * 3600 * 25 + 2));
        // and it reports what it left out, as long as the timecode moved, so media times saved
        // against the first stored picture can be moved onto its own
        assert_eq!(src.dropped_lead_in(), FrameRate::FPS_25.tick_of(src.info.start_timecode.unwrap() - 10 * 3600 * 25));
        assert!(src.dropped_lead_in() > Tick::ZERO);
        // an IDR key picture: nothing presents before it, nothing is skipped
        let src = avc_b_mxf(false);
        assert_eq!(src.vpts, [0, 3, 1, 2, 6, 4, 5]);
        assert_eq!((src.vfirst, src.vcount), (0, 7));
        assert_eq!(src.vorder[0], 0);
        assert_eq!(src.atracks[0].1, 0);
        assert_eq!(src.aframes, 7 * 1920);
        assert_eq!(src.info.start_timecode, Some(10 * 3600 * 25));
        assert_eq!(src.dropped_lead_in(), Tick::ZERO);
    }

    #[test]
    fn closed_gop_flag_reads_from_the_head() {
        let first_gop_closed_in = |h: &[u8]| StoredPicture::read(h).and_then(|p| p.closed_gop);
        assert_eq!(first_gop_closed_in(&mpeg2_head(Some(true), 2, 1)), Some(true));
        assert_eq!(first_gop_closed_in(&mpeg2_head(Some(false), 2, 1)), Some(false));
        assert_eq!(first_gop_closed_in(&mpeg2_head(None, 2, 1)), None);
        assert_eq!(first_gop_closed_in(&[]), None);
        // a broken link keeps a closed GOP's leading B pictures: they predict only backward
        let mut broken = mpeg2_head(Some(true), 2, 1);
        broken[7] |= 0x20;
        assert_eq!(first_gop_closed_in(&broken), Some(true));
        // an open GOP with a broken link stays floored
        let mut open_broken = mpeg2_head(Some(false), 2, 1);
        open_broken[7] |= 0x20;
        assert_eq!(first_gop_closed_in(&open_broken), Some(false));
    }

    #[test]
    fn closed_gop_flag_reads_from_the_key_sample() {
        // the key sample is the second stored sample: the flag must come from
        // it, not from the first stored sample
        let closed = mpeg2_head(Some(true), 2, 1);
        let open = mpeg2_head(Some(false), 2, 1);
        let mut bytes = open.clone();
        bytes.extend_from_slice(&closed);
        let reader = filmcraft_media::reader::MemReader(bytes.into());
        let samples = [
            craft_media::mxf::Sample { offset: 0, size: open.len() as u32, pts: 0, key: false, b_picture: true },
            craft_media::mxf::Sample { offset: open.len() as u64, size: closed.len() as u32, pts: 0, key: true, b_picture: false },
        ];
        let closed_of = |r: &dyn filmcraft_media::ByteReader, samples: &[craft_media::mxf::Sample]| {
            mpeg2_readable_order("key.mxf", r, samples).ok().flatten().and_then(|o| o.key_gop_closed)
        };
        assert_eq!(closed_of(&reader, &samples), Some(true));
        assert_eq!(closed_of(&Failing, &samples), None);
        let no_key: Vec<craft_media::mxf::Sample> = samples.iter().map(|s| craft_media::mxf::Sample { key: false, ..*s }).collect();
        assert_eq!(closed_of(&reader, &no_key), None);
    }

    #[test]
    fn closed_gop_flag_reads_past_the_short_head() {
        // a closed GOP header behind more than MPEG2_ORDER_HEAD bytes of
        // sequence-level user data: the short head alone sees no GOP header,
        // so without the long-cap retry the flag reads as unknown and the
        // closed GOP's leading B pictures would be floored
        let mut bytes = vec![0u8; MPEG2_ORDER_HEAD + 1024];
        bytes.extend_from_slice(&mpeg2_head(Some(true), 2, 1));
        let size = bytes.len() as u32;
        let reader = filmcraft_media::reader::MemReader(bytes.into());
        let samples = [craft_media::mxf::Sample { offset: 0, size, pts: 0, key: true, b_picture: false }];
        assert_eq!(mpeg2_readable_order("long.mxf", &reader, &samples).unwrap().and_then(|o| o.key_gop_closed), Some(true));
    }

    #[test]
    fn closed_gop_keeps_its_leading_b_pictures() {
        // stored I(2), B(0), B(1): the B pictures present before the key
        // picture, as in the #5004 excerpt, but this GOP is closed, so they
        // predict only from the key picture and stay
        let vpts = mpeg2_presentation_order([mpeg2_head(Some(true), 2, 1), mpeg2_head(None, 0, 3), mpeg2_head(None, 1, 3)])
            .expect("synthetic heads carry picture headers");
        assert_eq!(vpts, [2, 0, 1]);
        let samples = [
            craft_media::mxf::Sample { offset: 0, size: 100, pts: 0, key: true, b_picture: false },
            craft_media::mxf::Sample { offset: 100, size: 100, pts: 0, key: false, b_picture: true },
            craft_media::mxf::Sample { offset: 200, size: 100, pts: 0, key: false, b_picture: true },
        ];
        assert_eq!(floor_at_first_key(0, 3, &samples, &vpts, true, Some(true)), (0, 3));
        // open or unknown: the floor stays, as before
        assert_eq!(floor_at_first_key(0, 3, &samples, &vpts, true, Some(false)), (2, 1));
        assert_eq!(floor_at_first_key(0, 3, &samples, &vpts, true, None), (2, 1));
        // no bitstream order, no floor either way
        assert_eq!(floor_at_first_key(0, 3, &samples, &vpts, false, Some(true)), (0, 3));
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
