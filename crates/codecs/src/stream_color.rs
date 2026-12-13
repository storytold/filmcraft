//! The colour description a video stream carries in its own bitstream, for containers that don't
//! repeat it: the H.264 / HEVC sequence parameter set's VUI (from `avcC` / `hvcC`) and the AV1
//! sequence header's `color_config` (from `av1C`), read with the decoders' own parsers.
//!
//! ffmpeg writes MP4 without a `colr` box unless asked (`-movflags +write_colr`), so for most
//! files the bitstream is the only place their colour is described. [`resolve`] merges it with
//! what the container signals, which wins.

use filmcraft_color::{ColorAssumed, ColorInfo, Matrix, Range, Transfer};
use filmcraft_isobmff::{AvcConfig, CodecConfig, HevcConfig, SampleEntry};

use crate::video::primaries_from_code;

/// ITU-T H.273 `Unspecified`.
const UNSPECIFIED: u8 = 2;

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
    // two-byte NAL header: nal_unit_type 33 is an SPS (whatever array the record files it under)
    let nal = c.arrays.iter().flat_map(|a| &a.nalus).find(|n| n.first().is_some_and(|h| (h >> 1) & 0x3f == 33))?;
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

/// The colour a video sample entry describes: its `colr` box first, except that a bitstream
/// signalling full range beats a box saying limited (#4476), then the stream's own description
/// (`vpcC` / `apvC`, the SPS VUI in `avcC` / `hvcC`, the sequence header in `av1C`), resolved by
/// [`resolve`], and which values that left as defaults ([`assumed`]). `w`x`h` is the displayed
/// picture size.
pub fn from_entry(entry: &SampleEntry, w: u32, h: u32) -> (ColorInfo, ColorAssumed) {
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
    let stream = match &entry.codec {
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
    // A bitstream that says full range wins over a `colr` box that says limited (#4476): the
    // decoders output what the bitstream signals. Some Android phones write this combination
    // (`nclx` limited, VUI full range); taking the box's range stretched their pictures a second
    // time and crushed everything below code 16. A VUI can only say full range when it signals
    // the range at all (`video_signal_type_present_flag`).
    let colr = match (colr, stream) {
        (Some(c), Some(s)) if c.full_range == Some(false) && s.full_range == Some(true) => Some(ColorCodes { full_range: None, ..c }),
        (c, _) => c,
    };
    let sources: Vec<ColorCodes> = [colr, stream].into_iter().flatten().collect();
    (resolve(w, h, &sources), assumed(&sources))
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

/// Colour from the code points a file signals, most authoritative first (the container's colour
/// box, then the bitstream's): the matrix, transfer, primaries and range each come from the first
/// source that signals a value we know. What no source signals keeps the defaults: the matrix by
/// frame size ([`filmcraft_frame::default_matrix`]: BT.601 for SD, BT.709 otherwise), BT.709
/// transfer and primaries, limited range.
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
