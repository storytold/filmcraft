//! What a hardware decoder needs to know about a VP8, VP9 or AV1 stream so that it behaves exactly
//! like our software decoder for it (the frame-coded counterpart of
//! [`crate::hw::NalStreamInfo`]): codec profile, bit depth and chroma format from the container's
//! `vpcC` / `av1C` / `vp08` sample entry, the picture size and colour as the software decoder
//! reports them (read from the bitstream the same way), random-access samples, and in-band changes
//! of the stream's parameters.

use filmcraft_color::{ColorAssumed, ColorInfo, Primaries, Transfer};
use filmcraft_isobmff::{CodecConfig, SampleEntry, VpcConfig};

use crate::video::primaries_from_code;
use crate::{CodecError, Result};

pub(crate) const VP8_COLOR: ColorInfo = ColorInfo { matrix: filmcraft_color::Matrix::Bt601, ..ColorInfo::REC709 };

/// The frame-coded codecs hardware decoders take besides H.264 / HEVC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameCodec {
    Vp8,
    Vp9,
    Av1,
}

/// Picture parameters read from a random-access sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PictureParams {
    /// VP9 `profile` / AV1 `seq_profile` of the sample's own header.
    pub profile: u8,
    /// Picture size in luma samples (the decoded size).
    pub size: (u32, u32),
    pub bit_depth: u32,
    /// `subsampling_x`, `subsampling_y`.
    pub subsampling: (u8, u8),
    /// Colour of every output picture, as the software decoder reports it.
    pub color: ColorInfo,
}

/// A VP8, VP9 or AV1 stream, from its sample entry.
#[derive(Clone, Debug)]
pub struct FrameStreamInfo {
    pub codec: FrameCodec,
    /// VP8: 0. VP9 `profile` (0..=3) / AV1 `seq_profile` (0..=2).
    pub profile: u8,
    pub bit_depth: u32,
    pub subsampling: (u8, u8),
    /// VP9: the container's `vpcC` `chromaSubsampling` code: 0 and 1 are both 4:2:0 but site
    /// chroma differently, 2 is 4:2:2, 3 is 4:4:4. AV1: none (its `av1C` keeps
    /// `chroma_sample_position` itself).
    vpc_chroma_subsampling: Option<u8>,
    pub mono: bool,
    /// Picture size: the sample entry's, checked against the bitstream's.
    pub size: (u32, u32),
    /// AV1: the `av1C` configuration OBUs (the sequence header the decoder is primed with).
    pub config_obus: Vec<u8>,
    /// Serialized VP9 configuration record (`vpcC`), including its four-byte full-box header.
    pub vpc_config_record: Option<Vec<u8>>,
    /// Serialized AV1 configuration record, including its four-byte header.
    pub av1_config_record: Option<Vec<u8>>,
    /// AV1: the sequence header's payload; VP9: none.
    sequence_header: Option<Vec<u8>>,
    /// Colour of the stream when it is known before the first picture (AV1: from the sequence
    /// header; VP9: from `vpcC`).
    pub color: Option<ColorInfo>,
    /// Which of `color`'s values no tag in the file gives (they are the defaults).
    pub color_assumed: ColorAssumed,
    /// VP9: transfer and primaries from the container (not in the bitstream).
    transfer: Option<Transfer>,
    primaries: Option<Primaries>,
}

/// The OBUs of a low-overhead AV1 sample one at a time, `(type, payload)`, up to the first malformed
/// one. A list of them could be many times a damaged sample's size.
fn obus(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let h = *data.get(pos)?;
        let (obu_type, ext, has_size) = ((h >> 3) & 0xf, h & 4 != 0, h & 2 != 0);
        let mut p = pos + 1 + usize::from(ext);
        let size = if has_size {
            let (mut v, mut shift, mut n) = (0usize, 0u32, 0usize);
            loop {
                let b = *data.get(p + n)?;
                v |= usize::from(b & 0x7f).checked_shl(shift).unwrap_or(0);
                n += 1;
                if b & 0x80 == 0 || n >= 8 {
                    break;
                }
                shift += 7;
            }
            p += n;
            v
        } else {
            data.len().saturating_sub(p)
        };
        let payload = data.get(p..p.saturating_add(size))?;
        pos = p + size;
        Some((obu_type, payload))
    })
}

/// The payload of the first sequence header OBU (type 1) in `data`.
pub(crate) fn sequence_header(data: &[u8]) -> Option<&[u8]> {
    obus(data).find(|(t, _)| *t == 1).map(|(_, p)| p)
}

/// What an AV1 sequence header fixes about the pictures: profile, maximum size and the colour
/// configuration (bit depth, chroma format, colour description). `None` when it does not parse.
fn av1_format(seq: &[u8]) -> Option<(u8, u32, u32, craft_video::av1::decode::ColorConfig)> {
    let h = craft_video::av1::decode::SequenceHeader::parse(seq).ok()?;
    Some((h.profile, h.max_frame_width, h.max_frame_height, h.color))
}

/// The colour `vpcC` describes before the first key frame (and which values it leaves to the
/// defaults): `None` when it signals nothing FilmCraft knows, so no made-up hint is sent.
fn vp9_entry_color(size: (u32, u32), c: &filmcraft_isobmff::VpcConfig) -> (Option<ColorInfo>, ColorAssumed) {
    let codes = crate::stream_color::ColorCodes {
        primaries: c.colour_primaries,
        transfer: c.transfer_characteristics,
        matrix: c.matrix_coefficients,
        full_range: Some(c.full_range),
    };
    let assumed = crate::stream_color::assumed(&[codes]);
    let known = !assumed.matrix || !assumed.transfer || !assumed.primaries;
    (known.then(|| crate::stream_color::resolve(size.0, size.1, &[codes])), assumed)
}

/// VP9 colour as our decoder reports it: `color_space` and range from the bitstream, transfer and
/// primaries from the container when it says. (Shared with `Vp9Decoder`.)
pub(crate) fn vp9_color(width: u32, height: u32, color_space: u8, full_range: bool, transfer: Option<Transfer>, primaries: Option<Primaries>) -> ColorInfo {
    use filmcraft_color::{Matrix, Range};
    let mut color = ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..ColorInfo::REC709 };
    // color_space (7.2.2): 1 BT.601, 2 BT.709, 3 SMPTE-170, 4 SMPTE-240, 5 BT.2020, 7 sRGB.
    match color_space {
        1 | 3 => color.matrix = Matrix::Bt601,
        2 | 4 => color.matrix = Matrix::Bt709,
        5 => {
            color.matrix = Matrix::Bt2020Ncl;
            color.primaries = Primaries::Bt2020;
        }
        _ => {}
    }
    if let Some(t) = transfer {
        color.transfer = t;
    }
    if let Some(p) = primaries {
        color.primaries = p;
    }
    if full_range {
        color.range = Range::Full;
    }
    color
}

/// AV1 colour as our decoder reports it. (Shared with `Av1Decoder`.)
pub(crate) fn av1_color(width: u32, height: u32, matrix_coefficients: u8, transfer: u8, primaries: u8, full_range: bool) -> ColorInfo {
    let mut color = ColorInfo::REC709;
    color.matrix = crate::stream_color::matrix_from_code(matrix_coefficients).unwrap_or_else(|| filmcraft_frame::default_matrix(width, height));
    if let Some(t) = Transfer::from_code(transfer) {
        color.transfer = t;
    }
    color.primaries = match primaries {
        9 => Primaries::Bt2020,
        12 => Primaries::P3D65,
        5 => Primaries::Bt601_625,
        6 => Primaries::Bt601_525,
        _ => Primaries::Bt709,
    };
    if full_range {
        color.range = filmcraft_color::Range::Full;
    }
    color
}

/// `(subsampling_x, subsampling_y)` of a `vpcC` `chromaSubsampling` code, or `None` for a
/// reserved code.
fn vpc_subsampling(code: u8) -> Option<(u8, u8)> {
    match code {
        0 | 1 => Some((1, 1)),
        2 => Some((1, 0)),
        3 => Some((0, 0)),
        _ => None,
    }
}

/// The `vpcC` `chromaSubsampling` code for a chroma format when the record does not say: 4:2:0
/// colocated with luma, the only format the hardware decoders take.
fn vpc_subsampling_code(subsampling: (u8, u8)) -> u8 {
    match subsampling {
        (1, 1) => 1,
        (1, 0) => 2,
        _ => 3,
    }
}

impl FrameStreamInfo {
    /// The stream info of a `vpcC` / `av1C` / `vp08` sample entry (`None` for other codecs).
    pub fn from_entry(e: &SampleEntry) -> Option<Result<Self>> {
        let size = e.video.as_ref().map_or((0, 0), |v| (u32::from(v.width), u32::from(v.height)));
        match &e.codec {
            CodecConfig::Vp9(c) => {
                // vpcC chroma_subsampling: 0 / 1 4:2:0 (different siting), 2 4:2:2, 3 4:4:4
                let subsampling = vpc_subsampling(c.chroma_subsampling).unwrap_or((0, 0));
                let (color, color_assumed) = vp9_entry_color(size, c);
                Some(Ok(Self {
                    codec: FrameCodec::Vp9,
                    profile: c.profile,
                    bit_depth: u32::from(c.bit_depth),
                    subsampling,
                    vpc_chroma_subsampling: Some(c.chroma_subsampling),
                    mono: false,
                    size,
                    config_obus: Vec::new(),
                    vpc_config_record: Some(c.to_bytes()),
                    av1_config_record: None,
                    sequence_header: None,
                    color,
                    color_assumed,
                    transfer: Transfer::from_code(c.transfer_characteristics),
                    primaries: primaries_from_code(c.colour_primaries),
                }))
            }
            CodecConfig::Av1(c) => Some(Self::from_av1(c, size)),
            _ if e.format.0 == *b"vp08" => Some(Ok(Self {
                codec: FrameCodec::Vp8,
                profile: 0,
                bit_depth: 8,
                subsampling: (1, 1),
                vpc_chroma_subsampling: None,
                mono: false,
                size,
                config_obus: Vec::new(),
                vpc_config_record: None,
                av1_config_record: None,
                sequence_header: None,
                color: Some(VP8_COLOR),
                color_assumed: ColorAssumed::ALL,
                transfer: None,
                primaries: None,
            })),
            _ => None,
        }
    }

    fn from_av1(c: &filmcraft_isobmff::Av1Config, entry_size: (u32, u32)) -> Result<Self> {
        let seq = sequence_header(&c.config_obus).ok_or_else(|| CodecError::Decode("av1C has no sequence header".into()))?;
        let h = craft_video::av1::decode::SequenceHeader::parse(seq).map_err(|e| CodecError::Decode(e.to_string()))?;
        let size = (h.max_frame_width, h.max_frame_height);
        if entry_size != (0, 0) && entry_size != size {
            // the sample entry and the sequence header disagree: leave the stream to our decoder
            return Err(CodecError::Decode(format!("sample entry says {}x{}, the sequence header {}x{}", entry_size.0, entry_size.1, size.0, size.1)));
        }
        let cc = &h.color;
        Ok(Self {
            codec: FrameCodec::Av1,
            profile: h.profile,
            bit_depth: u32::from(cc.bit_depth),
            subsampling: (cc.subsampling_x, cc.subsampling_y),
            vpc_chroma_subsampling: None,
            mono: cc.mono_chrome,
            size,
            config_obus: c.config_obus.clone(),
            vpc_config_record: None,
            av1_config_record: Some(c.to_bytes()),
            sequence_header: Some(seq.to_vec()),
            color: Some(av1_color(size.0, size.1, cc.matrix_coefficients, cc.transfer_characteristics, cc.color_primaries, cc.color_range)),
            color_assumed: crate::stream_color::assumed(&[crate::stream_color::ColorCodes {
                primaries: cc.color_primaries,
                transfer: cc.transfer_characteristics,
                matrix: cc.matrix_coefficients,
                full_range: Some(cc.color_range),
            }]),
            transfer: None,
            primaries: None,
        })
    }

    /// The `vpcC` a decoder gets for a VP9 stream: the container's record (keeping its level,
    /// primaries, transfer and matrix) with the profile, bit depth, range and chroma format the
    /// key frame fixes. A record whose `chromaSubsampling` agrees with the picture is kept as is:
    /// 0 and 1 are both 4:2:0 but site chroma differently, and the bitstream cannot say which. A
    /// missing or disagreeing record gets the plain 4:2:0 default.
    pub fn vpc_config(&self) -> Option<VpcConfig> {
        if self.codec != FrameCodec::Vp9 {
            return None;
        }
        let mut cfg = match self.vpc_config_record.as_deref().and_then(|r| VpcConfig::parse(r).ok()) {
            Some(record) => record,
            // A synthetic description (tests) has no container record: undefined level.
            None => VpcConfig {
                profile: self.profile,
                level: 0,
                bit_depth: self.bit_depth as u8,
                chroma_subsampling: 1,
                full_range: false,
                colour_primaries: 2,
                transfer_characteristics: 2,
                matrix_coefficients: 2,
                codec_init: Vec::new(),
            },
        };
        cfg.profile = self.profile;
        cfg.bit_depth = self.bit_depth as u8;
        cfg.chroma_subsampling = match self.vpc_chroma_subsampling {
            Some(code) if vpc_subsampling(code) == Some(self.subsampling) => code,
            _ => vpc_subsampling_code(self.subsampling),
        };
        cfg.full_range = self.color.is_some_and(|c| c.range == filmcraft_color::Range::Full);
        Some(cfg)
    }

    /// Whether `sample` has a sequence header OBU of its own (AV1).
    pub fn carries_sequence_header(&self, sample: &[u8]) -> bool {
        self.codec == FrameCodec::Av1 && sequence_header(sample).is_some()
    }

    /// A description made by hand (tests of what a backend declines).
    #[doc(hidden)]
    pub fn for_tests(codec: FrameCodec, profile: u8, bit_depth: u32, subsampling: (u8, u8), size: (u32, u32)) -> Self {
        Self {
            codec,
            profile,
            bit_depth,
            subsampling,
            vpc_chroma_subsampling: None,
            mono: false,
            size,
            config_obus: Vec::new(),
            vpc_config_record: None,
            av1_config_record: None,
            sequence_header: None,
            color: None,
            color_assumed: ColorAssumed::ALL,
            transfer: None,
            primaries: None,
        }
    }

    /// Whether decoding can start at `sample` (a VP8 / VP9 key frame / an AV1 temporal unit whose
    /// first frame is a shown key frame): the software decoders' own test.
    pub fn is_random_access(&self, sample: &[u8]) -> bool {
        match self.codec {
            FrameCodec::Vp8 => craft_video::vp8::is_keyframe(sample),
            FrameCodec::Vp9 => craft_video::vp9::decode::is_keyframe(sample),
            FrameCodec::Av1 => craft_video::av1::decode::is_key_frame_unit(sample),
        }
    }

    /// The picture parameters a random-access `sample` declares (a VP8 / VP9 key frame header; an
    /// AV1 sample carrying a sequence header), or `None`.
    pub fn picture_params(&self, sample: &[u8]) -> Option<PictureParams> {
        match self.codec {
            FrameCodec::Vp8 => {
                let k = craft_video::vp8::keyframe_info(sample)?;
                Some(PictureParams { profile: 0, size: (k.width, k.height), bit_depth: 8, subsampling: (1, 1), color: VP8_COLOR })
            }
            FrameCodec::Vp9 => {
                let k = craft_video::vp9::decode::keyframe_info(sample)?;
                let color = vp9_color(k.width, k.height, k.color.color_space, k.color.full_range, self.transfer, self.primaries);
                Some(PictureParams {
                    profile: k.profile,
                    size: (k.width, k.height),
                    bit_depth: k.bit_depth,
                    subsampling: (u8::from(k.subsampling_x), u8::from(k.subsampling_y)),
                    color,
                })
            }
            FrameCodec::Av1 => {
                let seq = sequence_header(sample)?;
                let h = craft_video::av1::decode::SequenceHeader::parse(seq).ok()?;
                let cc = &h.color;
                let size = (h.max_frame_width, h.max_frame_height);
                let color = av1_color(size.0, size.1, cc.matrix_coefficients, cc.transfer_characteristics, cc.color_primaries, cc.color_range);
                Some(PictureParams { profile: h.profile, size, bit_depth: u32::from(cc.bit_depth), subsampling: (cc.subsampling_x, cc.subsampling_y), color })
            }
        }
    }

    /// Fill a VP9 description from a key frame's own uncompressed header: a WebM may omit
    /// `CodecPrivate`, and the sample entry then carries Profile 0 / 8-bit defaults for a Profile
    /// 2 / 10-bit stream. The key frame is authoritative. Returns whether `sample` was such a key
    /// frame (AV1 has no equivalent here: its sequence header comes from `av1C` or in band).
    pub fn absorb_keyframe(&mut self, sample: &[u8]) -> bool {
        if self.codec != FrameCodec::Vp9 {
            return false;
        }
        let Some(k) = craft_video::vp9::decode::keyframe_info(sample) else {
            return false;
        };
        self.profile = k.profile;
        self.bit_depth = k.bit_depth;
        self.subsampling = (u8::from(k.subsampling_x), u8::from(k.subsampling_y));
        self.size = (k.width, k.height);
        self.color = Some(vp9_color(k.width, k.height, k.color.color_space, k.color.full_range, self.transfer, self.primaries));
        true
    }

    /// Whether `sample` declares parameters the hardware session was not set up for: an AV1
    /// sequence header whose picture format (profile, size, colour configuration) differs from
    /// `av1C`'s, or a VP8 / VP9 key frame of another size, bit depth or chroma format. The decoder
    /// then hands the stream to our software decoder. VP9 colour is not part of this: a backend
    /// that follows colour changes itself (Media Foundation) must not fall back for one; see
    /// [`FrameStreamInfo::vp9_color_changed`] for a backend that cannot.
    pub fn parameters_changed(&self, sample: &[u8]) -> bool {
        match self.codec {
            // Only what the picture format depends on counts: encoders such as SVT-AV1 put a
            // provisional sequence header in `av1C` whose coding tool flags (CDEF, restoration,
            // warped motion…) differ from the in-band one, and decoders follow the in-band one.
            FrameCodec::Av1 => obus(sample).any(|(t, p)| t == 1 && self.sequence_header.as_deref().is_none_or(|s| av1_format(s) != av1_format(p))),
            FrameCodec::Vp8 | FrameCodec::Vp9 => {
                self.picture_params(sample).is_some_and(|p| p.size != self.size || p.bit_depth != self.bit_depth || p.subsampling != self.subsampling)
            }
        }
    }

    /// Whether `sample` is a VP9 key frame whose colour (matrix, transfer, primaries, range)
    /// differs from the known baseline colour (`color`). For a backend that fixes the colour when
    /// it makes its session (VideoToolbox, from the first key frame); false when no baseline
    /// colour is known, and for AV1.
    pub fn vp9_color_changed(&self, sample: &[u8]) -> bool {
        self.codec == FrameCodec::Vp9 && self.color.is_some_and(|c| self.picture_params(sample).is_some_and(|p| p.color != c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `av1C` sequence header from SVT-AV1 (1280x720 10-bit) and the in-band one of the same
    /// stream: they differ only in coding tool flags.
    const AV1C: [u8; 14] = [0x0a, 0x0c, 0x02, 0x00, 0x00, 0x2d, 0x6a, 0x67, 0xfd, 0x9e, 0x01, 0x7c, 0x20, 0x20];
    const IN_BAND: [u8; 14] = [0x0a, 0x0c, 0x02, 0x00, 0x00, 0x2d, 0x6a, 0x67, 0xfd, 0x9e, 0x35, 0x7c, 0xe0, 0x20];

    fn info() -> FrameStreamInfo {
        let c = filmcraft_isobmff::Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 0,
            seq_tier_0: false,
            high_bitdepth: true,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 0,
            initial_presentation_delay_minus_one: None,
            config_obus: AV1C.to_vec(),
        };
        FrameStreamInfo::from_av1(&c, (0, 0)).unwrap()
    }

    fn vp9_entry(c: filmcraft_isobmff::VpcConfig) -> filmcraft_isobmff::SampleEntry {
        filmcraft_isobmff::SampleEntry::video(filmcraft_isobmff::FourCc(*b"vp09"), CodecConfig::Vp9(c), 640, 360)
    }

    #[test]
    fn vp9_colour_comes_from_vpc_c_before_the_first_key_frame() {
        let full = filmcraft_isobmff::VpcConfig {
            profile: 0,
            bit_depth: 8,
            chroma_subsampling: 1,
            full_range: true,
            colour_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            ..Default::default()
        };
        let i = FrameStreamInfo::from_entry(&vp9_entry(full)).unwrap().unwrap();
        assert_eq!(
            i.color,
            Some(ColorInfo {
                matrix: filmcraft_color::Matrix::Bt2020Ncl,
                transfer: Transfer::Pq,
                primaries: Primaries::Bt2020,
                range: filmcraft_color::Range::Full
            })
        );
        assert_eq!(i.color_assumed, ColorAssumed::default());
        // only the transfer: the matrix and primaries stay defaults and are marked assumed
        let partial = filmcraft_isobmff::VpcConfig { transfer_characteristics: 16, ..Default::default() };
        let i = FrameStreamInfo::from_entry(&vp9_entry(partial)).unwrap().unwrap();
        assert_eq!(i.color.map(|c| c.transfer), Some(Transfer::Pq));
        assert!(i.color_assumed.matrix && i.color_assumed.primaries);
        // nothing signalled: no colour at all, rather than a made-up BT.709 one
        let i = FrameStreamInfo::from_entry(&vp9_entry(filmcraft_isobmff::VpcConfig::default())).unwrap().unwrap();
        assert_eq!(i.color, None);
    }

    #[test]
    fn av1_sequence_headers_compare_by_picture_format() {
        let i = info();
        assert_eq!((i.size, i.bit_depth), ((1280, 720), 10));
        assert!(!i.parameters_changed(&AV1C), "the same header");
        // used to send every SVT-AV1 MP4 to the software decoder from its first frame
        assert!(!i.parameters_changed(&IN_BAND), "only coding tool flags differ");
        // a header that does not parse is a change
        assert!(i.parameters_changed(&[0x0a, 0x02, 0xe0, 0x00]));
        // no sequence header in the sample: nothing changed
        assert!(!i.parameters_changed(&[0x12, 0x00]));
    }

    #[test]
    fn vp8_picture_params_rejects_zero_dimensions() {
        let vp8 = FrameStreamInfo::for_tests(FrameCodec::Vp8, 0, 8, (1, 1), (320, 240));
        // Valid VP8 keyframe tag + start code (0x9d 0x01 0x2a), zero width/height.
        let zero_dims = [0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x00, 0x00, 0x00];
        assert!(vp8.picture_params(&zero_dims).is_none());
        let zero_h = [0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0x00, 0x00];
        assert!(vp8.picture_params(&zero_h).is_none());
        let valid = [0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x01, 0xf0, 0x00];
        assert_eq!(vp8.picture_params(&valid).map(|p| p.size), Some((320, 240)));
    }

    /// A VP8 key frame: 3-byte tag (key frame, shown), start code, 14-bit size.
    fn vp8_key(w: u16, h: u16) -> Vec<u8> {
        let mut v = vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a];
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v
    }

    #[test]
    fn vp8_entry_and_key_frame_parameters() {
        let vp08 = filmcraft_isobmff::FourCc(*b"vp08");
        let entry = SampleEntry::video(vp08, CodecConfig::Unknown { fourcc: vp08, raw: Vec::new() }, 640, 480);
        let i = FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        assert_eq!((i.codec, i.profile, i.bit_depth, i.subsampling, i.size), (FrameCodec::Vp8, 0, 8, (1, 1), (640, 480)));

        let key = vp8_key(640, 480);
        assert!(i.is_random_access(&key));
        let p = i.picture_params(&key).unwrap();
        assert_eq!((p.size, p.bit_depth, p.subsampling), ((640, 480), 8, (1, 1)));
        assert!(!i.parameters_changed(&key), "the key frame agrees with the sample entry");
        assert!(i.parameters_changed(&vp8_key(1280, 720)), "a key frame of another size");

        // an inter frame declares nothing
        let inter = [0x11, 0x00, 0x00];
        assert!(!i.is_random_access(&inter));
        assert!(i.picture_params(&inter).is_none());
        assert!(!i.parameters_changed(&inter));
    }

    /// A VP9 sample entry whose `vpcC` carries `chroma_subsampling`.
    fn vp9_info(chroma_subsampling: u8) -> FrameStreamInfo {
        let record = filmcraft_isobmff::VpcConfig {
            profile: 0,
            level: 0,
            bit_depth: 8,
            chroma_subsampling,
            full_range: false,
            colour_primaries: 2,
            transfer_characteristics: 2,
            matrix_coefficients: 2,
            codec_init: Vec::new(),
        };
        // through the wire form, as a demuxer reads it
        let parsed = filmcraft_isobmff::VpcConfig::parse(&record.to_bytes()).unwrap();
        let entry = SampleEntry::video(filmcraft_isobmff::FourCc(*b"vp09"), CodecConfig::Vp9(parsed), 1920, 1080);
        FrameStreamInfo::from_entry(&entry).unwrap().unwrap()
    }

    #[test]
    fn vp9_420_chroma_siting_survives_the_vpcc_round_trip() {
        for code in [0u8, 1] {
            let mut info = vp9_info(code);
            assert_eq!(info.subsampling, (1, 1), "vpcC {code} is 4:2:0");
            // the key frame confirms 4:2:0 (as `picture_params` updates it); it cannot say siting
            info.subsampling = (1, 1);
            let record = info.vpc_config().unwrap();
            assert_eq!(record.chroma_subsampling, code, "vpcC {code} kept its 4:2:0 siting");
            assert_eq!(filmcraft_isobmff::VpcConfig::parse(&record.to_bytes()).unwrap().chroma_subsampling, code);
        }
        // a record that disagrees with the picture is replaced by the plain 4:2:0 default
        let mut info = vp9_info(2);
        assert_eq!(info.subsampling, (1, 0));
        info.subsampling = (1, 1);
        assert_eq!(info.vpc_config().unwrap().chroma_subsampling, 1);
        // and so is a description without a record
        let synthetic = FrameStreamInfo::for_tests(FrameCodec::Vp9, 0, 8, (1, 1), (1920, 1080));
        assert_eq!(synthetic.vpc_config().unwrap().chroma_subsampling, 1);
    }

    /// A minimal VP9 key frame header for `w`x`h` (profile 0, no colour signalled: the software
    /// decoder reports the size-based default matrix, BT.601 at SD sizes).
    fn vp9_keyframe_header(w: u16, h: u16) -> Vec<u8> {
        let wm1 = w - 1;
        let hm1 = h - 1;
        let mut out = vec![0u8; 32];
        out[0] = 0x82;
        out[1] = 0x49;
        out[2] = 0x83;
        out[3] = 0x42;
        out[4] = (wm1 >> 12) as u8;
        out[5] = (wm1 >> 4) as u8;
        out[6] = ((wm1 & 0x0f) << 4) as u8 | (hm1 >> 12) as u8;
        out[7] = (hm1 >> 4) as u8;
        out[8] = ((hm1 & 0x0f) << 4) as u8;
        // header_size_in_bytes = 1 (bits 96..112 -> bytes 12..14)
        out[13] = 1;
        out
    }

    #[test]
    fn vp9_colour_counts_only_when_the_baseline_knows_it() {
        let mut info = vp9_info(1);
        info.size = (640, 360);
        let kf = vp9_keyframe_header(640, 360);
        let declared = info.picture_params(&kf).unwrap();
        assert_ne!(declared.color, ColorInfo::REC709, "the SD key frame is not BT.709");
        // a backend that follows colour itself (Media Foundation) must not fall back for it,
        // whatever colour the entry signals
        assert!(info.color.is_none());
        assert!(!info.parameters_changed(&kf), "unknown baseline colour");
        assert!(!info.vp9_color_changed(&kf), "unknown baseline colour");
        info.color = Some(ColorInfo::REC709);
        assert!(!info.parameters_changed(&kf), "colour is not part of the parameters");
        // once a baseline colour is known, a different one is a colour change and the same one is not
        assert!(info.vp9_color_changed(&kf), "known baseline, other colour");
        info.color = Some(declared.color);
        assert!(!info.vp9_color_changed(&kf), "known baseline, same colour");
        // a size change counts whatever the colour baseline
        info.color = None;
        assert!(info.parameters_changed(&vp9_keyframe_header(320, 360)), "another size");
    }

    /// A minimal VP9 key frame uncompressed header (Profile 0, 8-bit, 320x184, lossless, one
    /// tile) declaring a one-byte compressed header: the complete header
    /// `vp9::decode::keyframe_info` reads (the compressed byte itself is not part of it).
    const VP9_KEYFRAME: [u8; 14] = [0x82, 0x49, 0x83, 0x42, 0x00, 0x13, 0xF0, 0x0B, 0x72, 0x00, 0x00, 0x00, 0x00, 0x01];

    #[test]
    fn a_vp9_key_frame_replaces_defaulted_entry_metadata() {
        // What a Matroska sample entry says when `CodecPrivate` is missing (or wrong).
        let mut i = FrameStreamInfo::for_tests(FrameCodec::Vp9, 2, 10, (1, 1), (1920, 1080));
        assert!(i.absorb_keyframe(&VP9_KEYFRAME));
        assert_eq!((i.profile, i.bit_depth, i.size), (0, 8, (320, 184)), "the key frame's own header wins");
        assert!(i.color.is_some(), "the key frame also gives the colour");
    }

    #[test]
    fn a_vp9_inter_frame_changes_nothing() {
        let mut i = FrameStreamInfo::for_tests(FrameCodec::Vp9, 2, 10, (1, 1), (1920, 1080));
        // An inter frame (frame_type = 1) carries no stream parameters.
        assert!(!i.absorb_keyframe(&[0x86, 0x49, 0x83, 0x42]));
        assert_eq!((i.profile, i.bit_depth, i.size), (2, 10, (1920, 1080)));
    }

    fn vp8_entry(width: u16, height: u16) -> SampleEntry {
        let fourcc = filmcraft_isobmff::FourCc(*b"vp08");
        SampleEntry {
            format: fourcc,
            data_reference_index: 1,
            codec: CodecConfig::Unknown { fourcc, raw: Vec::new() },
            video: Some(filmcraft_isobmff::VideoParams { width, height, ..Default::default() }),
            audio: None,
            bitrate: None,
        }
    }

    /// A VP8 key frame (RFC 6386 9.1): frame tag with an 8-byte control partition, start code and
    /// picture size, then the control partition.
    fn vp8_keyframe(width: u16, height: u16) -> Vec<u8> {
        let tag = (1u32 << 4) | (8 << 5);
        let mut frame = tag.to_le_bytes()[..3].to_vec();
        frame.extend_from_slice(&[0x9d, 0x01, 0x2a]);
        frame.extend_from_slice(&width.to_le_bytes());
        frame.extend_from_slice(&height.to_le_bytes());
        frame.resize(frame.len() + 8, 0);
        frame
    }

    #[test]
    fn vp8_entries_key_frames_and_parameter_changes() {
        let info = FrameStreamInfo::from_entry(&vp8_entry(320, 240)).unwrap().unwrap();
        assert_eq!(info.codec, FrameCodec::Vp8);
        assert_eq!((info.bit_depth, info.subsampling, info.size), (8, (1, 1), (320, 240)));
        assert_eq!(info.color, Some(VP8_COLOR));

        let key = vp8_keyframe(320, 240);
        let inter = [0x01u8, 0, 0];
        assert!(info.is_random_access(&key));
        assert!(!info.is_random_access(&inter));
        let p = info.picture_params(&key).unwrap();
        assert_eq!((p.size, p.bit_depth, p.subsampling, p.color), ((320, 240), 8, (1, 1), VP8_COLOR));
        assert!(info.picture_params(&inter).is_none());
        assert!(!info.parameters_changed(&key), "the declared picture is the entry's");
        assert!(info.parameters_changed(&vp8_keyframe(640, 480)), "a key frame of another size");
    }
}
