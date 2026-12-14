//! The colour description a video stream carries in its own bitstream, for containers that don't
//! repeat it: the H.264 / HEVC sequence parameter set's VUI (from `avcC` / `hvcC`) and the AV1
//! sequence header's `color_config` (from `av1C`), read with the decoders' own parsers. A movie
//! can keep these in its samples alone; [`stated_by_stream`] reads them there.
//!
//! ffmpeg writes MP4 without a `colr` box unless asked (`-movflags +write_colr`), so for most
//! files the bitstream is the only place their colour is described. [`resolve`] merges it with
//! what the container signals, which wins. Where neither says, a Dolby Vision record still names
//! the base layer ([`base_layer_color`]).

use craft_media::dolby_vision::{BaseLayer, DolbyVisionSummary};
use filmcraft_bitstream::BitReader;
use filmcraft_color::{ColorAssumed, ColorInfo, Matrix, Range, Transfer};
use filmcraft_isobmff::{AvcConfig, CodecConfig, DolbyVisionConfig, HevcConfig, SampleEntry};

use crate::video::primaries_from_code;

/// ITU-T H.273 `Unspecified`.
const UNSPECIFIED: u8 = 2;

/// The largest compressed sample read for its colour when a file opens, or handed to a browser's
/// decoder. An 8K intra frame at a high bit rate is a few megabytes; a larger size in a file's
/// tables is damage, not a picture, and must not drive the allocation.
pub const MAX_SAMPLE_BYTES: u64 = 64 << 20;

/// Colour code points (ITU-T H.273 / ISO/IEC 23091-2) and range as one place in a file (a
/// container colour box, a sequence header) signals them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorCodes {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    /// `None`: this place doesn't say.
    pub full_range: Option<bool>,
}

impl ColorCodes {
    /// From wider code points (a `colr` box or a Matroska `Colour` element): a value that doesn't
    /// fit a byte is no H.273 code point, so it counts as unspecified.
    pub fn from_wide(primaries: u64, transfer: u64, matrix: u64, full_range: Option<bool>) -> Self {
        let code = |v: u64| u8::try_from(v).unwrap_or(UNSPECIFIED);
        Self { primaries: code(primaries), transfer: code(transfer), matrix: code(matrix), full_range }
    }
}

/// The colour a video codec configuration's bitstream signals: the VUI of the first SPS in an
/// `avcC` / `hvcC`, or the `color_config` of the sequence header in an `av1C`. `None` for other
/// codecs, an SPS without VUI, and a configuration that is truncated or corrupt.
pub fn from_codec_config(codec: &CodecConfig) -> Option<ColorCodes> {
    match codec {
        CodecConfig::Avc(c) => first_sps_color(avc_sets(c).filter_map(avc_unit)),
        CodecConfig::Hevc(c) => first_sps_color(hevc_sets(c).filter_map(hevc_unit)),
        CodecConfig::Av1(c) => av1(&c.config_obus),
        // VP8 has no colour signalling: its one colour space is BT.601 YUV, studio swing (RFC 6386 9.2)
        CodecConfig::Unknown { fourcc, .. } if fourcc.0 == *b"vp08" => Some(ColorCodes { primaries: 2, transfer: 2, matrix: 6, full_range: Some(false) }),
        _ => None,
    }
}

fn avc_sets(c: &AvcConfig) -> impl Iterator<Item = &[u8]> {
    c.sps.iter().chain(&c.pps).map(Vec::as_slice)
}

fn hevc_sets(c: &HevcConfig) -> impl Iterator<Item = &[u8]> {
    c.arrays.iter().flat_map(|a| &a.nalus).map(Vec::as_slice)
}

/// The colour the first SPS in an H.264 Annex B access unit signals (in-band parameter sets, as
/// MXF carries them): `None` when the unit has no SPS, or its SPS has no VUI.
pub fn from_avc_access_unit(au: &[u8]) -> Option<ColorCodes> {
    first_sps_color(filmcraft_bitstream::annexb_nals(au).into_iter().filter_map(avc_unit))
}

/// What leads from a picture to its colour, as an H.264 or HEVC NAL unit states it.
enum Unit {
    Sps { id: u32, color: Option<ColorCodes> },
    Pps { id: u32, sps_id: u32 },
    Slice { pps_id: u32 },
}

/// `None` for a unit that leads nowhere and for a damaged one.
fn avc_unit(nal: &[u8]) -> Option<Unit> {
    let (header, rest) = nal.split_first()?;
    // nal_unit_type
    match header & 0x1f {
        7 => {
            let sps = craft_video::h264::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(rest)).ok()?;
            let color = sps.vui.map(|v| ColorCodes {
                primaries: v.colour_primaries,
                transfer: v.transfer_characteristics,
                matrix: v.matrix_coefficients,
                full_range: Some(v.full_range),
            });
            Some(Unit::Sps { id: sps.id, color })
        }
        8 => pps(rest),
        1 | 5 => {
            let start = rbsp_start(rest);
            let mut r = BitReader::new(&start);
            let _first_mb_in_slice = r.read_ue().ok()?;
            let _slice_type = r.read_ue().ok()?;
            Some(Unit::Slice { pps_id: r.read_ue().ok()? })
        }
        _ => None,
    }
}

/// As [`avc_unit`], for HEVC.
fn hevc_unit(nal: &[u8]) -> Option<Unit> {
    let (&[high, low], rest) = nal.split_first_chunk()?;
    // nuh_layer_id: the decoder skips what isn't the base layer's, as a spatial video's other eye
    if (high & 1, low >> 3) != (0, 0) {
        return None;
    }
    // nal_unit_type
    match (high >> 1) & 0x3f {
        33 => {
            let sps = craft_video::hevc::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(rest)).ok()?;
            let color = sps.vui.map(|v| ColorCodes {
                primaries: v.colour_primaries,
                transfer: v.transfer_characteristics,
                matrix: v.matrix_coefficients,
                full_range: Some(v.full_range),
            });
            Some(Unit::Sps { id: sps.id, color })
        }
        34 => pps(rest),
        kind @ (0..=9 | 16..=21) => {
            let start = rbsp_start(rest);
            let mut r = BitReader::new(&start);
            let _first_slice_segment_in_pic = r.read_flag().ok()?;
            // a random access picture also has no_output_of_prior_pics_flag
            if kind >= 16 {
                r.read_flag().ok()?;
            }
            Some(Unit::Slice { pps_id: r.read_ue().ok()? })
        }
        _ => None,
    }
}

/// A PPS starts with its own id and its SPS's, in H.264 and HEVC.
fn pps(payload: &[u8]) -> Option<Unit> {
    let start = rbsp_start(payload);
    let mut r = BitReader::new(&start);
    Some(Unit::Pps { id: r.read_ue().ok()?, sps_id: r.read_ue().ok()? })
}

/// Enough of a unit's payload for the ids it starts with, so that a large slice isn't copied.
fn rbsp_start(payload: &[u8]) -> Vec<u8> {
    filmcraft_bitstream::unescape_rbsp(payload.get(..32).unwrap_or(payload))
}

fn first_sps_color(mut units: impl Iterator<Item = Unit>) -> Option<ColorCodes> {
    units.find_map(|unit| if let Unit::Sps { color, .. } = unit { Some(color) } else { None })?
}

/// The colour of the SPS that the first picture among these units decodes with, `Some(None)` where
/// that SPS states none, and `None` where the units lead to no SPS. A decoder keeps the parameter sets
/// by id, each in place of the one before it; a slice names its PPS, and that names the SPS. Where the
/// units end before a slice, the last SPS is the best guess.
fn first_picture_color(units: impl Iterator<Item = Unit>) -> Option<Option<ColorCodes>> {
    // the codecs have no more ids than these
    let (mut sps_colors, mut pps_sps_ids) = ([None; 32], [None; 256]);
    let mut last = None;
    for unit in units {
        match unit {
            Unit::Sps { id, color } => {
                *sps_colors.get_mut(id as usize)? = Some(color);
                last = Some(color);
            }
            Unit::Pps { id, sps_id } => *pps_sps_ids.get_mut(id as usize)? = Some(sps_id),
            Unit::Slice { pps_id } => {
                let sps_id: u32 = (*pps_sps_ids.get(pps_id as usize)?)?;
                return *sps_colors.get(sps_id as usize)?;
            }
        }
    }
    last
}

fn av1(config_obus: &[u8]) -> Option<ColorCodes> {
    let c = craft_video::av1::decode::SequenceHeader::parse(crate::hw_frame::sequence_header(config_obus)?).ok()?.color;
    Some(ColorCodes { primaries: c.color_primaries, transfer: c.transfer_characteristics, matrix: c.matrix_coefficients, full_range: Some(c.color_range) })
}

/// The colour a video sample entry describes: its `colr` box first, except that a bitstream
/// signalling full range beats a box saying limited (#4476), then the stream's own description
/// (`vpcC` / `apvC`, the SPS VUI in `avcC` / `hvcC`, the sequence header in `av1C`), resolved by
/// [`resolve`], and which values that left as defaults ([`assumed`]). `w`x`h` is the displayed
/// picture size.
pub fn from_entry(entry: &SampleEntry, w: u32, h: u32) -> (ColorInfo, ColorAssumed) {
    let (colr, description) = entry_codes(entry);
    let sources = colr_then_stream(colr, description);
    (resolve(w, h, &sources), assumed(&sources))
}

/// The colour of a track with this sample entry: as [`from_entry`], with what its first sample states
/// ([`stated_by_stream`]), then the base layer that the entry's Dolby Vision record names. The flag
/// says whether the colour overrides the decoder's: the box or the record gave some of it.
pub(crate) fn from_track(
    entry: &SampleEntry,
    w: u32,
    h: u32,
    first_sample_size: u64,
    first_sample: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> crate::Result<(ColorInfo, ColorAssumed, bool)> {
    let (colr, description) = entry_codes(entry);
    let record = entry.video.as_ref().and_then(|v| v.dolby_vision.as_ref()).map(DolbyVisionConfig::summary);
    let stream = stated_by_stream(&entry.codec, colr, description, record, first_sample_size, first_sample)?;
    let mut sources = colr_then_stream(colr, stream);
    let explicit = add_base_layer(&mut sources, record) || colr.is_some();
    Ok((resolve(w, h, &sources), assumed(&sources), explicit))
}

/// What a sample entry signals in its `colr` box, and in the stream's own description.
fn entry_codes(entry: &SampleEntry) -> (Option<ColorCodes>, Option<ColorCodes>) {
    use filmcraft_isobmff::ColorInfo as Colr;
    let colr = match entry.video.as_ref().and_then(|v| v.color.as_ref()) {
        Some(Colr::Nclx { primaries, transfer, matrix, full_range }) => {
            Some(ColorCodes::from_wide((*primaries).into(), (*transfer).into(), (*matrix).into(), Some(*full_range)))
        }
        // QuickTime `nclc` has no range flag
        Some(Colr::Nclc { primaries, transfer, matrix }) => Some(ColorCodes::from_wide((*primaries).into(), (*transfer).into(), (*matrix).into(), None)),
        // an ICC profile, or no `colr`: no code points
        _ => None,
    };
    let description = match &entry.codec {
        CodecConfig::Vp9(v) => Some(ColorCodes {
            primaries: v.colour_primaries,
            transfer: v.transfer_characteristics,
            matrix: v.matrix_coefficients,
            full_range: Some(v.full_range),
        }),
        CodecConfig::Apv(a) if a.color_description_present => Some(ColorCodes {
            primaries: a.color_primaries,
            transfer: a.transfer_characteristics,
            matrix: a.matrix_coefficients,
            full_range: Some(a.full_range),
        }),
        CodecConfig::Apv(_) => None,
        codec => from_codec_config(codec),
    };
    (colr, description)
}

fn colr_then_stream(colr: Option<ColorCodes>, stream: Option<ColorCodes>) -> Vec<ColorCodes> {
    // A bitstream that says full range wins over a `colr` box that says limited (#4476): the
    // decoders output what the bitstream signals. Some Android phones write this combination
    // (`nclx` limited, VUI full range); taking the box's range stretched their pictures a second
    // time and crushed everything below code 16. A VUI can only say full range when it signals
    // the range at all (`video_signal_type_present_flag`).
    let colr = match (colr, stream) {
        (Some(c), Some(s)) if c.full_range == Some(false) && s.full_range == Some(true) => Some(ColorCodes { full_range: None, ..c }),
        (c, _) => c,
    };
    [colr, stream].into_iter().flatten().collect()
}

/// Match the decoder's BT.2020 approximation for constant luminance.
pub(crate) fn matrix_from_code(code: u8) -> Option<Matrix> {
    if code == 10 { Some(Matrix::Bt2020Ncl) } else { Matrix::from_code(code) }
}

// Resolve the value and its provenance together. A lower-priority exact tag
// cannot make an approximation selected from the container exact.
fn selected_matrix(sources: &[ColorCodes]) -> Option<(Matrix, bool)> {
    sources.iter().find_map(|s| matrix_from_code(s.matrix).map(|matrix| (matrix, s.matrix == 10)))
}

/// The colour the stream states for itself: what the parameter set that the first sample decodes with
/// says, which can be nothing, or `config`, what the track's description says, where the sample isn't
/// read or leads to no parameter set. An H.264, HEVC or AV1 track can keep its parameter sets in its
/// samples, and the decoder takes those over the description's.
///
/// The sample is read only where it can state what nothing else does: where the description holds no
/// parameter set and the `container` leaves some of the colour unsaid, or where the Dolby Vision
/// `record` would otherwise give a value that neither the `container` nor `config` states. So no
/// other file reads picture data when it opens. One still being fetched (`WouldBlock`) is an error:
/// the open fails and is tried again once the bytes are there, instead of keeping a colour the
/// stream doesn't state. One that can't be read says nothing, and neither does one whose
/// `first_sample_size` is over [`MAX_SAMPLE_BYTES`]: it isn't read.
pub fn stated_by_stream(
    codec: &CodecConfig,
    container: Option<ColorCodes>,
    config: Option<ColorCodes>,
    record: Option<DolbyVisionSummary>,
    first_sample_size: u64,
    first_sample: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> crate::Result<Option<ColorCodes>> {
    let in_band = matches!(codec, CodecConfig::Avc(_) | CodecConfig::Hevc(_) | CodecConfig::Av1(_));
    let stated: Vec<ColorCodes> = [container, config].into_iter().flatten().collect();
    // where the description holds no parameter set, the sample's are the one place left to state the
    // range as well
    let unsaid = leave_unsaid(&stated) || stated.iter().all(|s| s.full_range.is_none());
    let wanted = added_by_record(record, &stated).is_some() || (unsaid && !holds_parameter_set(codec));
    if !in_band || !wanted || first_sample_size > MAX_SAMPLE_BYTES {
        return Ok(config);
    }
    match first_sample() {
        Ok(sample) => Ok(from_first_sample(codec, &sample).unwrap_or(config)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(crate::CodecError::Container(e.to_string())),
        Err(_) => Ok(config),
    }
}

/// The colour of the SPS that the picture of an H.264 or HEVC sample decodes with, which can be the
/// description's, or of the first sequence header in an AV1 sample, as [`first_picture_color`] has it.
fn from_first_sample(codec: &CodecConfig, sample: &[u8]) -> Option<Option<ColorCodes>> {
    let nals = |length_size: u8| crate::video::nals(sample, length_size as usize);
    match codec {
        CodecConfig::Avc(c) => first_picture_color(avc_sets(c).chain(nals(c.length_size)).filter_map(avc_unit)),
        CodecConfig::Hevc(c) => first_picture_color(hevc_sets(c).chain(nals(c.length_size)).filter_map(hevc_unit)),
        // a sequence header always states its colour, if only as unspecified
        CodecConfig::Av1(_) => av1(sample).map(Some),
        _ => None,
    }
}

/// Whether an H.264, HEVC or AV1 description holds a parameter set the decoder can read: an SPS,
/// which can state no colour, or a sequence header. Where it holds none, the pictures decode with
/// the ones in the samples. Other codecs keep everything in their description.
fn holds_parameter_set(codec: &CodecConfig) -> bool {
    let sps = |unit| matches!(unit, Unit::Sps { .. });
    match codec {
        CodecConfig::Avc(c) => avc_sets(c).filter_map(avc_unit).any(sps),
        CodecConfig::Hevc(c) => hevc_sets(c).filter_map(hevc_unit).any(sps),
        CodecConfig::Av1(c) => av1(&c.config_obus).is_some(),
        _ => true,
    }
}

/// The colour of the base layer that a Dolby Vision record names, which is the picture FilmCraft
/// shows: BT.2020 with HLG or PQ. `None` for an SDR base layer, which the defaults describe, and
/// for one the record doesn't name.
pub fn base_layer_color(record: DolbyVisionSummary) -> Option<ColorCodes> {
    let transfer = match record.base_layer() {
        BaseLayer::Hlg => 18,
        BaseLayer::Hdr10 | BaseLayer::UltraHdBlurayHdr => 16,
        _ => return None,
    };
    Some(ColorCodes { primaries: 9, transfer, matrix: 9, full_range: None })
}

/// The base layer's colour where `sources` leave a value for the `record` to state.
fn added_by_record(record: Option<DolbyVisionSummary>, sources: &[ColorCodes]) -> Option<ColorCodes> {
    record.and_then(base_layer_color).filter(|_| leave_unsaid(sources))
}

/// Whether `sources` leave the matrix, the transfer or the primaries unsaid. A matrix FilmCraft
/// approximates counts as assumed, but the sources do state it.
fn leave_unsaid(sources: &[ColorCodes]) -> bool {
    let assumed = assumed(sources);
    selected_matrix(sources).is_none() || assumed.transfer || assumed.primaries
}

/// Adds the base layer's colour after `sources` when they leave a value unsaid, and returns whether
/// it did. A decoder never sees the Dolby Vision record, so its frames then need the stream's
/// resolved colour in place of their own.
pub fn add_base_layer(sources: &mut Vec<ColorCodes>, record: Option<DolbyVisionSummary>) -> bool {
    let added = added_by_record(record, sources);
    sources.extend(added);
    added.is_some()
}

/// Colour from the code points a file signals, most authoritative first (the container's colour
/// box, then the bitstream's, then a Dolby Vision record's): the matrix, transfer, primaries and
/// range each come from the first source that signals a value we know. What no source signals keeps
/// the defaults: the matrix by frame size ([`filmcraft_frame::default_matrix`]: BT.601 for SD,
/// BT.709 otherwise), BT.709 transfer and primaries, limited range.
pub fn resolve(width: u32, height: u32, sources: &[ColorCodes]) -> ColorInfo {
    let mut c = ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..ColorInfo::REC709 };
    if let Some((m, _)) = selected_matrix(sources) {
        c.matrix = m;
    }
    if let Some(t) = sources.iter().find_map(|s| Transfer::from_code(s.transfer)) {
        c.transfer = t;
    }
    if let Some(p) = sources.iter().find_map(|s| primaries_from_code(s.primaries)) {
        c.primaries = p;
    }
    if sources.iter().find_map(|s| s.full_range) == Some(true) {
        c.range = Range::Full;
    }
    c
}

/// Which fields are defaults or approximations in the resolved colour.
pub fn assumed(sources: &[ColorCodes]) -> ColorAssumed {
    ColorAssumed {
        matrix: selected_matrix(sources).is_none_or(|(_, approximate)| approximate),
        transfer: !sources.iter().any(|s| Transfer::from_code(s.transfer).is_some()),
        primaries: !sources.iter().any(|s| primaries_from_code(s.primaries).is_some()),
    }
}
