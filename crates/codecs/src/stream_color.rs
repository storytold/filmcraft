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
use filmcraft_color::{ColorAssumed, ColorInfo, Matrix, Range, Transfer};
use filmcraft_isobmff::{AvcConfig, CodecConfig, HevcConfig};

use crate::video::primaries_from_code;

/// ITU-T H.273 `Unspecified`.
const UNSPECIFIED: u8 = 2;

/// The largest compressed sample worth reading. An 8K intra frame at a high bit rate is a few
/// megabytes; a larger sample is damage, not a picture, and must not drive the allocation. The
/// size a file's own tables give for a sample is checked against this before its bytes are read:
/// the open that looks for a colour in the first sample, and the web build's decoder feeding the
/// browser, share this one limit.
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
        CodecConfig::Avc(c) => avc(c),
        CodecConfig::Hevc(c) => hevc(c),
        CodecConfig::Av1(c) => av1(&c.config_obus),
        // VP8 has no colour signalling: its one colour space is BT.601 YUV, studio swing (RFC 6386 9.2)
        CodecConfig::Unknown { fourcc, .. } if fourcc.0 == *b"vp08" => Some(ColorCodes { primaries: 2, transfer: 2, matrix: 6, full_range: Some(false) }),
        _ => None,
    }
}

fn avc(c: &AvcConfig) -> Option<ColorCodes> {
    avc_sps(c.sps.iter().map(Vec::as_slice))
}

/// The colour the first SPS in an H.264 Annex B access unit signals (in-band parameter sets, as
/// MXF carries them): `None` when the unit has no SPS, or its SPS has no VUI.
pub fn from_avc_access_unit(au: &[u8]) -> Option<ColorCodes> {
    avc_sps(filmcraft_bitstream::annexb_nals(au))
}

fn avc_sps<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Option<ColorCodes> {
    // NAL header byte: nal_unit_type 7 is an SPS
    let nal = nals.into_iter().find(|n| n.first().is_some_and(|h| h & 0x1f == 7))?;
    let sps = craft_video::h264::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(1..)?)).ok()?;
    let v = sps.vui?;
    Some(ColorCodes { primaries: v.colour_primaries, transfer: v.transfer_characteristics, matrix: v.matrix_coefficients, full_range: Some(v.full_range) })
}

fn hevc(c: &HevcConfig) -> Option<ColorCodes> {
    hevc_sps(c.arrays.iter().flat_map(|a| a.nalus.iter().map(Vec::as_slice)))
}

fn hevc_sps<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Option<ColorCodes> {
    // two-byte NAL header: nal_unit_type 33 is an SPS (whatever array the record files it under)
    let nal = nals.into_iter().find(|n| n.first().is_some_and(|h| (h >> 1) & 0x3f == 33))?;
    let sps = craft_video::hevc::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(2..)?)).ok()?;
    let v = sps.vui?;
    Some(ColorCodes { primaries: v.colour_primaries, transfer: v.transfer_characteristics, matrix: v.matrix_coefficients, full_range: Some(v.full_range) })
}

fn av1(config_obus: &[u8]) -> Option<ColorCodes> {
    // OBU type 1: the sequence header
    let (_, payload) = crate::hw_frame::obus(config_obus).into_iter().find(|(t, _)| *t == 1)?;
    let c = craft_video::av1::decode::SequenceHeader::parse(payload).ok()?.color;
    Some(ColorCodes { primaries: c.color_primaries, transfer: c.transfer_characteristics, matrix: c.matrix_coefficients, full_range: Some(c.color_range) })
}

/// The colour the stream states for itself: `config`, what the track's description says, or where
/// the record would give a colour that `container` and `config` leave unsaid, what the first
/// sample says. An H.264, HEVC or AV1 track can keep its parameter sets in its samples alone,
/// where the decoder finds them.
///
/// The sample (whose size the file gives as `first_sample_size`) is read only where
/// [`record_adds_color`] says the record would add its colour to `container` and `config`, so a
/// file whose own tags state the colour never reads picture data when it opens. A sample larger
/// than [`MAX_SAMPLE_BYTES`] is damage, not a picture: it is never read, so opening never
/// allocates what a damaged table asks for, and it states nothing. One still being fetched
/// (`WouldBlock`) is an error: the open fails and is tried again once the bytes are there,
/// instead of keeping the record's colour over what the stream says. One that can't be read, or
/// that says nothing, leaves `config`.
pub fn stated_by_stream(
    codec: &CodecConfig,
    container: Option<ColorCodes>,
    config: Option<ColorCodes>,
    record: Option<DolbyVisionSummary>,
    first_sample_size: u64,
    first_sample: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> crate::Result<Option<ColorCodes>> {
    let in_band = matches!(codec, CodecConfig::Avc(_) | CodecConfig::Hevc(_) | CodecConfig::Av1(_));
    let tags: Vec<ColorCodes> = [container, config].into_iter().flatten().collect();
    if !in_band || !record_adds_color(record, &tags) {
        return Ok(config);
    }
    // over the limit the sample is damage, not a picture: read no byte and allocate nothing
    if first_sample_size > MAX_SAMPLE_BYTES {
        return Ok(config);
    }
    match first_sample() {
        Ok(sample) => Ok(from_first_sample(codec, &sample).or(config)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(crate::CodecError::Container(e.to_string())),
        Err(_) => Ok(config),
    }
}

/// The colour of the first SPS in an H.264 or HEVC sample, split as the decoder splits it, or of
/// the first sequence header in an AV1 one.
fn from_first_sample(codec: &CodecConfig, sample: &[u8]) -> Option<ColorCodes> {
    match codec {
        CodecConfig::Avc(c) => avc_sps(filmcraft_bitstream::length_prefixed_nals(sample, c.length_size as usize).ok()?),
        CodecConfig::Hevc(c) => hevc_sps(filmcraft_bitstream::length_prefixed_nals(sample, c.length_size as usize).ok()?),
        CodecConfig::Av1(_) => av1(sample),
        _ => None,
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

/// Whether the `record` would add its base layer's colour to `sources`: it names a base layer,
/// and `sources` leave a value for it to state. The one question that says whether the record
/// gives the colour, asked both before reading a file's first sample and when the colour is made.
pub fn record_adds_color(record: Option<DolbyVisionSummary>, sources: &[ColorCodes]) -> bool {
    record.and_then(base_layer_color).is_some() && assumed(sources) != ColorAssumed::default()
}

/// Adds the base layer's colour after `sources` when they leave a value unsaid, and returns whether
/// it did. A decoder never sees the Dolby Vision record, so its frames then need the stream's
/// resolved colour in place of their own.
pub fn add_base_layer(sources: &mut Vec<ColorCodes>, record: Option<DolbyVisionSummary>) -> bool {
    if !record_adds_color(record, sources) {
        return false;
    }
    sources.extend(record.and_then(base_layer_color));
    true
}

/// Colour from the code points a file signals, most authoritative first (the container's colour
/// box, then the bitstream's, then a Dolby Vision record's): the matrix, transfer, primaries and
/// range each come from the first source that signals a value we know. What no source signals keeps
/// the defaults: the matrix by frame size ([`filmcraft_frame::default_matrix`]: BT.601 for SD,
/// BT.709 otherwise), BT.709 transfer and primaries, limited range.
pub fn resolve(width: u32, height: u32, sources: &[ColorCodes]) -> ColorInfo {
    let mut c = ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..ColorInfo::REC709 };
    if let Some(m) = sources.iter().find_map(|s| Matrix::from_code(s.matrix)) {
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

/// Which values [`resolve`] takes from its defaults for `sources`: those no source signals with a
/// code point FilmCraft knows.
pub fn assumed(sources: &[ColorCodes]) -> ColorAssumed {
    ColorAssumed {
        matrix: !sources.iter().any(|s| Matrix::from_code(s.matrix).is_some()),
        transfer: !sources.iter().any(|s| Transfer::from_code(s.transfer).is_some()),
        primaries: !sources.iter().any(|s| primaries_from_code(s.primaries).is_some()),
    }
}
