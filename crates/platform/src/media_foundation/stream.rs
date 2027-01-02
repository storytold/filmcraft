//! What differs between the codecs the Windows decoder takes: which streams the GPU's DXVA decoders
//! can do, how the decoder MFT is asked for them, and how a container sample becomes the MFT's
//! input. H.264 / HEVC (`avcC` / `hvcC`) go in as Annex B; VP8 / VP9 frames and AV1 temporal units
//! go in as they are in the container. Safe code, with the unit tests of what is declined.

use filmcraft_codecs::hw::{FrameCodec, FrameStreamInfo, NalCodec, NalStreamInfo, StreamInfo};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10,
    D3D11_DECODER_PROFILE_VP8_VLD, D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0,
};
use windows::Win32::Media::MediaFoundation::{
    MF_MT_MPEG2_PROFILE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MFNominalRange, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_VP80, MFVideoFormat_VP90, MFVideoPrimaries, MFVideoTransferFunction, MFVideoTransferMatrix,
};
use windows::core::GUID;

use super::gpu::SurfaceFormat;
use super::mft::{Attr, Spec};
use crate::annexb::to_annex_b;
use crate::biplanar::Geometry;
use filmcraft_color::{ColorAssumed, ColorInfo, Matrix, Primaries, Range, Transfer};

/// Convert filmcraft_color::Transfer to Media Foundation MFVideoTransferFunction.
fn mf_transfer(t: Transfer) -> MFVideoTransferFunction {
    use filmcraft_color::Transfer::*;
    use windows::Win32::Media::MediaFoundation::{
        MFVideoTransFunc_10, MFVideoTransFunc_709, MFVideoTransFunc_2084, MFVideoTransFunc_HLG, MFVideoTransFunc_sRGB,
    };
    match t {
        Bt709 => MFVideoTransFunc_709,
        Srgb => MFVideoTransFunc_sRGB,
        Linear => MFVideoTransFunc_10,
        Pq => MFVideoTransFunc_2084,
        Hlg => MFVideoTransFunc_HLG,
    }
}

/// Convert filmcraft_color::Primaries to Media Foundation MFVideoPrimaries.
/// `windows-rs` 0.62 has no Display P3 (D65) enumerator, so `P3D65` is omitted.
fn mf_primaries(p: Primaries) -> Option<MFVideoPrimaries> {
    use filmcraft_color::Primaries::*;
    use windows::Win32::Media::MediaFoundation::{MFVideoPrimaries_BT470_2_SysBG, MFVideoPrimaries_BT709, MFVideoPrimaries_BT2020, MFVideoPrimaries_SMPTE170M};
    match p {
        Bt709 => Some(MFVideoPrimaries_BT709),
        Bt601_625 => Some(MFVideoPrimaries_BT470_2_SysBG),
        Bt601_525 => Some(MFVideoPrimaries_SMPTE170M),
        Bt2020 => Some(MFVideoPrimaries_BT2020),
        P3D65 => None,
    }
}

/// Convert filmcraft_color::Matrix to Media Foundation MFVideoTransferMatrix.
fn mf_matrix(m: Matrix) -> MFVideoTransferMatrix {
    use filmcraft_color::Matrix::*;
    use windows::Win32::Media::MediaFoundation::{MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10};
    match m {
        Bt601 => MFVideoTransferMatrix_BT601,
        Bt709 => MFVideoTransferMatrix_BT709,
        Bt2020Ncl => MFVideoTransferMatrix_BT2020_10,
    }
}

/// Convert filmcraft_color::Range to Media Foundation MFNominalRange.
fn mf_nominal_range(r: Range) -> MFNominalRange {
    use windows::Win32::Media::MediaFoundation::{MFNominalRange_0_255, MFNominalRange_16_235};
    match r {
        Range::Limited => MFNominalRange_16_235,
        Range::Full => MFNominalRange_0_255,
    }
}

/// Build the color metadata attributes for the Media Foundation input type, leaving out the
/// values no tag in the file gives: the decoder then keeps its own defaults instead of being told
/// a made-up BT.709 / limited range.
fn color_attrs(color: &ColorInfo, assumed: ColorAssumed) -> Vec<(GUID, Attr)> {
    let mut attrs = Vec::with_capacity(4);
    if !assumed.primaries
        && let Some(p) = mf_primaries(color.primaries)
    {
        attrs.push((MF_MT_VIDEO_PRIMARIES, Attr::U32(p.0 as u32)));
    }
    if !assumed.transfer {
        attrs.push((MF_MT_TRANSFER_FUNCTION, Attr::U32(mf_transfer(color.transfer).0 as u32)));
    }
    if !assumed.matrix {
        attrs.push((MF_MT_YUV_MATRIX, Attr::U32(mf_matrix(color.matrix).0 as u32)));
    }
    // ColorAssumed has no range: a stream's range is limited unless it says otherwise.
    attrs.push((MF_MT_VIDEO_NOMINAL_RANGE, Attr::U32(mf_nominal_range(color.range).0 as u32)));
    attrs
}

/// Largest picture the backend takes (as the VideoToolbox one).
pub const MAX_SIDE: u32 = 8192;

/// Most pictures an H.264 stream may reorder for Microsoft's decoder MFT to take it, unless its
/// `pic_order_cnt_type` is 2. With more, the MFT was seen to corrupt reference pictures now and
/// then: moving areas then leave blocky trails until the next IDR picture, differently on each
/// decode. On a 1080p60 camera stream with no VUI `bitstream_restriction` (so the reorder depth is
/// the level's whole DPB), the same stream decoded correctly every time with a reorder depth of 4
/// (level 4.1 / 4.2) and was corrupted in most decodes at 13 (level 5.0) and 16 (level 5.1).
/// Declaring the depth (`max_num_reorder_frames` 0) or `pic_order_cnt_type` 2 avoided it too.
/// Depths between were not measured, so they are declined as well; FilmCraft's own decoder
/// takes these streams.
const MAX_H264_REORDER: usize = 4;

/// A stream the decoder takes.
#[derive(Clone, Debug)]
pub enum Stream {
    /// H.264 / HEVC.
    Nal(NalStreamInfo),
    /// VP8 / VP9 / AV1.
    Frame(FrameStreamInfo),
}

/// What the GPU must decode for a stream.
pub struct Plan {
    pub format: SurfaceFormat,
    pub profile: GUID,
    /// Size DXVA is asked about (the coded size).
    pub size: (u32, u32),
}

impl From<StreamInfo> for Stream {
    fn from(i: StreamInfo) -> Self {
        match i {
            StreamInfo::Nal(n) => Self::Nal(n),
            StreamInfo::Frame(f) => Self::Frame(f),
        }
    }
}

impl From<NalStreamInfo> for Stream {
    fn from(i: NalStreamInfo) -> Self {
        Self::Nal(i)
    }
}

impl From<FrameStreamInfo> for Stream {
    fn from(i: FrameStreamInfo) -> Self {
        Self::Frame(i)
    }
}

/// What the decoder needs for an `avcC` / `hvcC` stream, or why it is declined.
pub fn plan_nal(info: &NalStreamInfo) -> Result<Plan, String> {
    if info.interlaced {
        return Err("field-coded H.264".into());
    }
    if info.chroma_format_idc != 1 {
        return Err(format!("chroma_format_idc {}", info.chroma_format_idc));
    }
    if info.bit_depth_luma != info.bit_depth_chroma || !matches!(info.bit_depth_luma, 8 | 10) {
        return Err(format!("{}-bit luma / {}-bit chroma", info.bit_depth_luma, info.bit_depth_chroma));
    }
    let (cx, cy, w, h) = info.crop;
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || cx.saturating_add(w) > info.coded.0 || cy.saturating_add(h) > info.coded.1 {
        return Err(format!("picture size {w}x{h}"));
    }
    if info.codec == NalCodec::H264 && info.h264_poc_type != Some(2) && info.reorder > MAX_H264_REORDER {
        return Err(format!("H.264 that may reorder {} pictures (Microsoft's decoder corrupts pictures with more than {MAX_H264_REORDER})", info.reorder));
    }
    let ten = info.bit_depth_luma == 10;
    let (format, profile) = match (info.codec, info.profile_idc, ten) {
        // Baseline, Main and High (the profiles DXVA H.264 decoders list)
        (NalCodec::H264, 66 | 77 | 100, false) => (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_H264_VLD_NOFGT),
        (NalCodec::H264, p, _) => return Err(format!("H.264 profile {p} at {} bits", info.bit_depth_luma)),
        // Main and Main Still Picture
        (NalCodec::Hevc, 1 | 3, false) => (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN),
        (NalCodec::Hevc, 2, true) => (SurfaceFormat::P010, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10),
        (NalCodec::Hevc, p, _) => return Err(format!("HEVC profile {p} at {} bits", info.bit_depth_luma)),
    };
    Ok(Plan { format, profile, size: info.coded })
}

/// What the decoder needs for a VP8 / VP9 / AV1 stream, or why it is declined: 4:2:0 only, 8-bit
/// (NV12) or 10-bit (P010), the profiles DXVA lists (VP8, VP9 profile 0 and 2, AV1 main profile).
pub fn plan_frame(info: &FrameStreamInfo) -> Result<Plan, String> {
    let (w, h) = info.size;
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("picture size {w}x{h}"));
    }
    if info.mono || info.subsampling != (1, 1) {
        return Err(format!("chroma subsampling {:?}{}", info.subsampling, if info.mono { " (monochrome)" } else { "" }));
    }
    let (format, profile) = match (info.codec, info.profile, info.bit_depth) {
        (FrameCodec::Vp8, 0, 8) => (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_VP8_VLD),
        (FrameCodec::Vp8, p, b) => return Err(format!("VP8 profile {p} at {b} bits")),
        (FrameCodec::Vp9, 0, 8) => (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0),
        (FrameCodec::Vp9, 2, 10) => (SurfaceFormat::P010, D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2),
        (FrameCodec::Vp9, p, b) => return Err(format!("VP9 profile {p} at {b} bits")),
        (FrameCodec::Av1, 0, 8) => (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0),
        (FrameCodec::Av1, 0, 10) => (SurfaceFormat::P010, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0),
        (FrameCodec::Av1, p, b) => return Err(format!("AV1 profile {p} at {b} bits")),
    };
    Ok(Plan { format, profile, size: info.size })
}

impl Stream {
    pub fn plan(&self) -> Result<Plan, String> {
        match self {
            Self::Nal(i) => plan_nal(i),
            Self::Frame(i) => plan_frame(i),
        }
    }

    /// The hybrid decoder's view of the stream.
    pub fn info(&self) -> StreamInfo {
        match self {
            Self::Nal(i) => i.clone().into(),
            Self::Frame(i) => i.clone().into(),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Nal(i) if i.codec == NalCodec::H264 => "Media Foundation H.264",
            Self::Nal(_) => "Media Foundation HEVC",
            Self::Frame(i) if i.codec == FrameCodec::Vp8 => "Media Foundation VP8",
            Self::Frame(i) if i.codec == FrameCodec::Vp9 => "Media Foundation VP9",
            Self::Frame(_) => "Media Foundation AV1",
        }
    }

    /// The decoder MFT request.
    pub fn spec(&self, format: SurfaceFormat) -> Spec {
        match self {
            Self::Nal(info) => {
                let (_, _, w, h) = info.crop;
                // the input type is told the colour the sample entry describes (its `colr` box
                // over the VUI); the pictures keep the bitstream's own (`color`)
                let (color, assumed) = info.hint_color.unwrap_or((info.color, info.color_assumed));
                let mut base_attrs = color_attrs(&color, assumed);
                match info.codec {
                    NalCodec::H264 => Spec { subtype: MFVideoFormat_H264, label: "H.264", missing: "", size: (w, h), format, attrs: base_attrs },
                    NalCodec::Hevc => {
                        // the HEVC decoder lists P010 output only when told the stream is Main 10
                        // (eAVEncH265VProfile_Main_420_8 = 1, eAVEncH265VProfile_Main_420_10 = 2)
                        base_attrs.push((MF_MT_MPEG2_PROFILE, Attr::U32(if format == SurfaceFormat::P010 { 2 } else { 1 })));
                        Spec {
                            subtype: MFVideoFormat_HEVC,
                            label: "HEVC",
                            missing: " (the HEVC Video Extensions are not installed)",
                            size: (w, h),
                            format,
                            attrs: base_attrs,
                        }
                    }
                }
            }
            Self::Frame(info) => {
                let base_attrs = info.color.as_ref().map_or_else(Vec::new, |c| color_attrs(c, info.color_assumed));
                match info.codec {
                    FrameCodec::Vp8 => Spec {
                        subtype: MFVideoFormat_VP80,
                        label: "VP8",
                        missing: " (the VP9 Video Extensions, which also decode VP8, are not installed)",
                        size: info.size,
                        format,
                        attrs: Vec::new(),
                    },
                    FrameCodec::Vp9 => Spec {
                        subtype: MFVideoFormat_VP90,
                        label: "VP9",
                        missing: " (the VP9 Video Extensions are not installed)",
                        size: info.size,
                        format,
                        attrs: base_attrs,
                    },
                    FrameCodec::Av1 => Spec {
                        subtype: MFVideoFormat_AV1,
                        label: "AV1",
                        missing: " (the AV1 Video Extension is not installed)",
                        size: info.size,
                        format,
                        attrs: base_attrs,
                    },
                }
            }
        }
    }

    /// The geometry of the first picture: the stream's own (H.264 / HEVC), or the expected one
    /// until the first VP9 key frame says (colour and size come from its header; a VP8 key frame
    /// is checked by `parameters_changed` instead).
    pub fn first_geometry(&self, format: SurfaceFormat) -> Geometry {
        match self {
            Self::Nal(i) => Geometry { crop: i.crop, bits: format.bits(), color: i.color, par: i.par },
            Self::Frame(i) => {
                Geometry { crop: (0, 0, i.size.0, i.size.1), bits: format.bits(), color: i.color.unwrap_or(filmcraft_color::ColorInfo::REC709), par: (1, 1) }
            }
        }
    }

    /// The even-rectangle test sharing a surface needs (see `MfDecoder::can_share`).
    pub fn picture_is_even(&self, g: &Geometry) -> bool {
        let (x, y, w, h) = g.crop;
        [x, y, w, h].iter().all(|v| v % 2 == 0)
    }

    /// Whether the decoder can start (again) at `sample` after a drain: an IDR picture, a key frame.
    pub fn is_restart(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(info) => info.nal_types(sample).iter().any(|&t| match info.codec {
                NalCodec::H264 => t == 5,
                NalCodec::Hevc => matches!(t, 19 | 20),
            }),
            Self::Frame(i) => i.is_random_access(sample),
        }
    }

    /// `sample` as the MFT's input. With `headers` the stream's parameter sets / sequence header go
    /// first (unless the sample carries them): a decoder starting at this sample has what it needs.
    pub fn input(&self, sample: &[u8], headers: bool) -> Result<Vec<u8>, String> {
        match self {
            Self::Nal(info) => to_annex_b(info, sample, headers),
            Self::Frame(i) => {
                if sample.is_empty() {
                    return Err("empty sample".into());
                }
                if headers && !i.config_obus.is_empty() && !i.carries_sequence_header(sample) {
                    let mut v = Vec::with_capacity(i.config_obus.len() + sample.len());
                    v.extend_from_slice(&i.config_obus);
                    v.extend_from_slice(sample);
                    return Ok(v);
                }
                Ok(sample.to_vec())
            }
        }
    }

    /// Picture format a VP9 key frame declares (size and colour); `None` for other samples and codecs.
    pub fn declared_picture(&self, sample: &[u8]) -> Option<Geometry> {
        let Self::Frame(i) = self else { return None };
        if i.codec != FrameCodec::Vp9 {
            return None;
        }
        let p = i.picture_params(sample)?;
        Some(Geometry { crop: (0, 0, p.size.0, p.size.1), bits: p.bit_depth, color: p.color, par: (1, 1) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(codec: NalCodec, profile_idc: u8, bits: u32, chroma_format_idc: u32) -> NalStreamInfo {
        NalStreamInfo {
            codec,
            length_size: 4,
            highest_tid: None,
            parameter_sets: Vec::new(),
            coded: (1920, 1088),
            crop: (0, 0, 1920, 1080),
            chroma_format_idc,
            bit_depth_luma: bits,
            bit_depth_chroma: bits,
            interlaced: false,
            profile_idc,
            color: filmcraft_color::ColorInfo::REC709,
            color_assumed: filmcraft_color::ColorAssumed::default(),
            hint_color: None,
            par: (1, 1),
            reorder: 2,
            h264_poc_type: (codec == NalCodec::H264).then_some(0),
        }
    }

    #[test]
    fn declines_h264_that_may_reorder_more_than_the_mft_decodes_correctly() {
        // a camera stream with no bitstream_restriction at level 5.1: the whole 16-frame DPB
        for poc_type in [0, 1] {
            let mut i = nal(NalCodec::H264, 77, 8, 1);
            i.reorder = 16;
            i.h264_poc_type = Some(poc_type);
            assert!(plan_nal(&i).is_err(), "POC type {poc_type}");
        }
        let mut deeper = nal(NalCodec::H264, 100, 8, 1);
        deeper.reorder = MAX_H264_REORDER + 1;
        assert!(plan_nal(&deeper).is_err());
    }

    #[test]
    fn takes_h264_that_reorders_little_or_never() {
        // at the limit (level 4.x without bitstream_restriction at 1080p)
        let mut at_limit = nal(NalCodec::H264, 77, 8, 1);
        at_limit.reorder = MAX_H264_REORDER;
        assert!(plan_nal(&at_limit).is_ok());
        // POC type 2 outputs in decoding order, whatever the level allows
        let mut poc2 = nal(NalCodec::H264, 77, 8, 1);
        poc2.reorder = 16;
        poc2.h264_poc_type = Some(2);
        assert!(plan_nal(&poc2).is_ok());
        // HEVC is not affected
        let mut hevc = nal(NalCodec::Hevc, 1, 8, 1);
        hevc.reorder = 16;
        assert!(plan_nal(&hevc).is_ok());
    }

    fn frame(codec: FrameCodec, profile: u8, bits: u32, subsampling: (u8, u8)) -> FrameStreamInfo {
        FrameStreamInfo::for_tests(codec, profile, bits, subsampling, (1920, 1080))
    }

    #[test]
    fn takes_h264_baseline_main_high_and_hevc_main_main10() {
        for p in [66, 77, 100] {
            assert_eq!(plan_nal(&nal(NalCodec::H264, p, 8, 1)).unwrap().format, SurfaceFormat::Nv12, "H.264 profile {p}");
        }
        let main = plan_nal(&nal(NalCodec::Hevc, 1, 8, 1)).unwrap();
        assert_eq!((main.format, main.profile), (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN));
        let main10 = plan_nal(&nal(NalCodec::Hevc, 2, 10, 1)).unwrap();
        assert_eq!((main10.format, main10.profile), (SurfaceFormat::P010, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10));
    }

    #[test]
    fn declines_what_dxva_does_not_decode() {
        // Hi10, High 4:2:2 / 4:4:4, Extended; 10-bit under an 8-bit profile; 4:2:2 / 4:4:4 / mono HEVC
        for (codec, p, bits, chroma) in [
            (NalCodec::H264, 110, 10, 1),
            (NalCodec::H264, 122, 10, 2),
            (NalCodec::H264, 244, 8, 3),
            (NalCodec::H264, 88, 8, 1),
            (NalCodec::H264, 100, 10, 1),
            (NalCodec::H264, 100, 8, 2),
            (NalCodec::Hevc, 4, 10, 2),
            (NalCodec::Hevc, 4, 12, 1),
            (NalCodec::Hevc, 1, 10, 1),
            (NalCodec::Hevc, 2, 8, 1),
            (NalCodec::Hevc, 1, 8, 0),
            (NalCodec::Hevc, 1, 8, 3),
        ] {
            assert!(plan_nal(&nal(codec, p, bits, chroma)).is_err(), "{codec:?} profile {p} {bits}-bit chroma {chroma}");
        }
        let mut field_coded = nal(NalCodec::H264, 100, 8, 1);
        field_coded.interlaced = true;
        assert!(plan_nal(&field_coded).is_err());
        // luma and chroma depths that differ
        let mut mixed = nal(NalCodec::Hevc, 2, 10, 1);
        mixed.bit_depth_chroma = 8;
        assert!(plan_nal(&mixed).is_err());
    }

    #[test]
    fn declines_absurd_pictures() {
        for crop in [(0, 0, 0, 1080), (0, 0, 1920, 0), (0, 0, 9000, 1080), (0, 0, 1080, 9000), (8, 0, 1920, 1080), (0, 16, 1920, 1080), (u32::MAX, 0, 16, 16)] {
            let mut i = nal(NalCodec::H264, 100, 8, 1);
            i.crop = crop;
            assert!(plan_nal(&i).is_err(), "{crop:?}");
        }
    }

    #[test]
    fn takes_vp9_profiles_0_and_2_and_av1_main_in_420() {
        let a = plan_frame(&frame(FrameCodec::Vp9, 0, 8, (1, 1))).unwrap();
        assert_eq!((a.format, a.profile), (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0));
        let b = plan_frame(&frame(FrameCodec::Vp9, 2, 10, (1, 1))).unwrap();
        assert_eq!((b.format, b.profile), (SurfaceFormat::P010, D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2));
        let c = plan_frame(&frame(FrameCodec::Av1, 0, 8, (1, 1))).unwrap();
        assert_eq!((c.format, c.profile), (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0));
        assert_eq!(plan_frame(&frame(FrameCodec::Av1, 0, 10, (1, 1))).unwrap().format, SurfaceFormat::P010);
    }

    #[test]
    /// (The name is from when Media Foundation declined VP8.) VP8 profile 0 at 8 bits is planned,
    /// and its stream is named for VP8 with the VP80 input subtype.
    fn vp8_is_declined_and_never_taken_for_vp9_or_named_av1() {
        let info = frame(FrameCodec::Vp8, 0, 8, (1, 1));
        assert!(plan_frame(&info).is_ok(), "Media Foundation takes VP8 profile 0 at 8 bits");
        let stream = Stream::Frame(info);
        assert_eq!(stream.name(), "Media Foundation VP8");
        assert_eq!(stream.spec(SurfaceFormat::Nv12).subtype, MFVideoFormat_VP80);
    }

    #[test]
    fn declines_the_rest_of_vp9_and_av1() {
        for (codec, p, bits, ss) in [
            (FrameCodec::Vp9, 1, 8, (0, 0)),
            (FrameCodec::Vp9, 1, 8, (1, 0)),
            (FrameCodec::Vp9, 3, 10, (0, 0)),
            (FrameCodec::Vp9, 2, 12, (1, 1)),
            (FrameCodec::Vp9, 0, 10, (1, 1)),
            (FrameCodec::Vp9, 2, 8, (1, 1)),
            (FrameCodec::Av1, 1, 8, (0, 0)),
            (FrameCodec::Av1, 2, 12, (1, 0)),
            (FrameCodec::Av1, 0, 12, (1, 1)),
            (FrameCodec::Av1, 0, 8, (1, 0)),
        ] {
            assert!(plan_frame(&frame(codec, p, bits, ss)).is_err(), "{codec:?} profile {p} {bits}-bit {ss:?}");
        }
        let mut mono = frame(FrameCodec::Av1, 0, 8, (1, 1));
        mono.mono = true;
        assert!(plan_frame(&mono).is_err());
        for size in [(0, 1080), (1920, 0), (9000, 1080), (1920, 9000)] {
            let mut i = frame(FrameCodec::Vp9, 0, 8, (1, 1));
            i.size = size;
            assert!(plan_frame(&i).is_err(), "{size:?}");
        }
    }

    #[test]
    fn color_attrs_maps_all_color_spaces_and_omits_p3d65_primaries() {
        use filmcraft_color::{ColorInfo, Matrix, Primaries, Range, Transfer};
        use windows::Win32::Media::MediaFoundation::{
            MFNominalRange_0_255, MFNominalRange_16_235, MFVideoPrimaries_BT470_2_SysBG, MFVideoPrimaries_BT709, MFVideoPrimaries_BT2020,
            MFVideoPrimaries_SMPTE170M, MFVideoTransFunc_10, MFVideoTransFunc_709, MFVideoTransFunc_2084, MFVideoTransFunc_HLG, MFVideoTransFunc_sRGB,
            MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10,
        };
        let cases = [
            (
                ColorInfo::REC709,
                Some(MFVideoPrimaries_BT709.0 as u32),
                MFVideoTransFunc_709.0 as u32,
                MFVideoTransferMatrix_BT709.0 as u32,
                MFNominalRange_16_235.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::Bt709, transfer: Transfer::Linear, matrix: Matrix::Bt709, range: Range::Limited },
                Some(MFVideoPrimaries_BT709.0 as u32),
                MFVideoTransFunc_10.0 as u32,
                MFVideoTransferMatrix_BT709.0 as u32,
                MFNominalRange_16_235.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Pq, matrix: Matrix::Bt2020Ncl, range: Range::Limited },
                Some(MFVideoPrimaries_BT2020.0 as u32),
                MFVideoTransFunc_2084.0 as u32,
                MFVideoTransferMatrix_BT2020_10.0 as u32,
                MFNominalRange_16_235.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::Bt2020, transfer: Transfer::Hlg, matrix: Matrix::Bt2020Ncl, range: Range::Limited },
                Some(MFVideoPrimaries_BT2020.0 as u32),
                MFVideoTransFunc_HLG.0 as u32,
                MFVideoTransferMatrix_BT2020_10.0 as u32,
                MFNominalRange_16_235.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::Bt601_525, transfer: Transfer::Bt709, matrix: Matrix::Bt601, range: Range::Limited },
                Some(MFVideoPrimaries_SMPTE170M.0 as u32),
                MFVideoTransFunc_709.0 as u32,
                MFVideoTransferMatrix_BT601.0 as u32,
                MFNominalRange_16_235.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::Bt601_625, transfer: Transfer::Bt709, matrix: Matrix::Bt601, range: Range::Full },
                Some(MFVideoPrimaries_BT470_2_SysBG.0 as u32),
                MFVideoTransFunc_709.0 as u32,
                MFVideoTransferMatrix_BT601.0 as u32,
                MFNominalRange_0_255.0 as u32,
            ),
            (
                ColorInfo { primaries: Primaries::P3D65, transfer: Transfer::Srgb, matrix: Matrix::Bt709, range: Range::Full },
                None,
                MFVideoTransFunc_sRGB.0 as u32,
                MFVideoTransferMatrix_BT709.0 as u32,
                MFNominalRange_0_255.0 as u32,
            ),
        ];
        for (color, exp_prim, exp_tr, exp_mat, exp_rng) in cases {
            let attrs = color_attrs(&color, ColorAssumed::default());
            let prim = attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_PRIMARIES).map(|(_, v)| v);
            assert_eq!(prim, exp_prim.map(Attr::U32).as_ref(), "{color:?}");
            assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_TRANSFER_FUNCTION), Some(&(MF_MT_TRANSFER_FUNCTION, Attr::U32(exp_tr))), "{color:?}");
            assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_YUV_MATRIX), Some(&(MF_MT_YUV_MATRIX, Attr::U32(exp_mat))), "{color:?}");
            assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_NOMINAL_RANGE), Some(&(MF_MT_VIDEO_NOMINAL_RANGE, Attr::U32(exp_rng))), "{color:?}");
        }
    }

    /// The input type is given the colour the file signals and nothing more: a value no tag
    /// gives stays the decoder's default instead of a made-up BT.709 / limited range, and a
    /// frame stream whose colour is not known yet is sent with no colour hints at all.
    #[test]
    fn spec_carries_only_signalled_colour_hints() {
        let bt709 = filmcraft_color::ColorInfo::REC709;
        let nothing_assumed = ColorAssumed::default();
        let stream: Stream = nal(NalCodec::H264, 100, 8, 1).into();
        assert_eq!(stream.spec(SurfaceFormat::Nv12).attrs, color_attrs(&bt709, nothing_assumed));

        // a VUI that signals neither transfer nor primaries: those hints are left out
        let mut bare = nal(NalCodec::H264, 100, 8, 1);
        bare.color_assumed = ColorAssumed { matrix: false, transfer: true, primaries: true };
        let attrs = Stream::Nal(bare).spec(SurfaceFormat::Nv12).attrs;
        assert!(!attrs.iter().any(|(k, _)| *k == MF_MT_TRANSFER_FUNCTION || *k == MF_MT_VIDEO_PRIMARIES));
        assert!(attrs.iter().any(|(k, _)| *k == MF_MT_YUV_MATRIX));

        // HEVC also asks for its profile (the decoder lists P010 only for Main 10)
        let hevc = Stream::Nal(nal(NalCodec::Hevc, 2, 10, 1)).spec(SurfaceFormat::P010);
        assert!(hevc.attrs.contains(&(MF_MT_MPEG2_PROFILE, Attr::U32(2))));

        // frame streams: colour hints once their colour is known
        let mut info = frame(FrameCodec::Vp9, 0, 8, (1, 1));
        assert!(Stream::Frame(info.clone()).spec(SurfaceFormat::Nv12).attrs.is_empty());
        info.color = Some(bt709);
        info.color_assumed = nothing_assumed;
        assert_eq!(Stream::Frame(info).spec(SurfaceFormat::Nv12).attrs, color_attrs(&bt709, nothing_assumed));

        // a real VP9 entry: the colour its `vpcC` signals reaches the input type through
        // `FrameStreamInfo::from_entry`, and an entry that signals nothing is sent bare
        use windows::Win32::Media::MediaFoundation::{MFNominalRange_0_255, MFVideoPrimaries_BT2020};
        let vp9_entry = |c: filmcraft_isobmff::VpcConfig| {
            filmcraft_isobmff::SampleEntry::video(filmcraft_isobmff::FourCc(*b"vp09"), filmcraft_isobmff::CodecConfig::Vp9(c), 1920, 1080)
        };
        let hdr = filmcraft_isobmff::VpcConfig {
            profile: 0,
            bit_depth: 8,
            chroma_subsampling: 1,
            full_range: true,
            colour_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            ..Default::default()
        };
        let info = FrameStreamInfo::from_entry(&vp9_entry(hdr)).unwrap().unwrap();
        let attrs = Stream::Frame(info).spec(SurfaceFormat::Nv12).attrs;
        assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_PRIMARIES), Some(&(MF_MT_VIDEO_PRIMARIES, Attr::U32(MFVideoPrimaries_BT2020.0 as u32))));
        assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_NOMINAL_RANGE), Some(&(MF_MT_VIDEO_NOMINAL_RANGE, Attr::U32(MFNominalRange_0_255.0 as u32))));
        let bare =
            filmcraft_isobmff::VpcConfig { colour_primaries: 2, transfer_characteristics: 2, matrix_coefficients: 2, full_range: false, ..Default::default() };
        let info = FrameStreamInfo::from_entry(&vp9_entry(bare)).unwrap().unwrap();
        assert!(Stream::Frame(info).spec(SurfaceFormat::Nv12).attrs.is_empty());
    }

    /// The container's `colr` box is what the input type is told, while the pictures keep the
    /// bitstream's colour: a full-range nclx over a limited-range VUI asks Media Foundation for
    /// full-range buffers, but the frames are still tagged as the VUI says.
    #[test]
    fn colour_hints_follow_the_container_not_the_bitstream() {
        use windows::Win32::Media::MediaFoundation::{MFNominalRange_0_255, MFVideoPrimaries_BT709};
        let vui = filmcraft_color::ColorInfo { primaries: filmcraft_color::Primaries::Bt2020, ..filmcraft_color::ColorInfo::REC709 };
        let colr = filmcraft_color::ColorInfo { range: filmcraft_color::Range::Full, ..filmcraft_color::ColorInfo::REC709 };
        let mut info = nal(NalCodec::H264, 100, 8, 1);
        info.color = vui;
        info.hint_color = Some((colr, ColorAssumed::default()));
        let attrs = Stream::Nal(info.clone()).spec(SurfaceFormat::Nv12).attrs;
        assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_NOMINAL_RANGE), Some(&(MF_MT_VIDEO_NOMINAL_RANGE, Attr::U32(MFNominalRange_0_255.0 as u32))));
        assert_eq!(attrs.iter().find(|(k, _)| *k == MF_MT_VIDEO_PRIMARIES), Some(&(MF_MT_VIDEO_PRIMARIES, Attr::U32(MFVideoPrimaries_BT709.0 as u32))));
        // what the frames carry is the bitstream's colour, not the hint
        assert_eq!(Stream::Nal(info).first_geometry(SurfaceFormat::Nv12).color, vui);
    }

    /// The MFT retry deletes exactly the attributes the colour hints set: the two lists must not
    /// drift apart, or a refused hint would be retried unchanged or a needed attribute dropped.
    #[test]
    fn the_retry_strips_every_colour_hint() {
        let keys: Vec<GUID> = color_attrs(&filmcraft_color::ColorInfo::REC709, ColorAssumed::default()).into_iter().map(|(k, _)| k).collect();
        let guids = super::super::mft::COLOR_GUIDS;
        assert_eq!(keys.len(), guids.len());
        for g in guids {
            assert!(keys.contains(&g), "{g:?}");
        }
    }
}

#[cfg(test)]
mod vp8_tests {
    use super::*;

    #[test]
    fn takes_vp8_8bit_420_and_declines_other_vp8() {
        let ok = FrameStreamInfo::for_tests(FrameCodec::Vp8, 0, 8, (1, 1), (1920, 1080));
        let plan = plan_frame(&ok).unwrap();
        assert_eq!((plan.format, plan.profile), (SurfaceFormat::Nv12, D3D11_DECODER_PROFILE_VP8_VLD));

        for (p, bits, ss) in [(0, 10, (1, 1)), (1, 8, (1, 1)), (0, 8, (1, 0))] {
            let bad = FrameStreamInfo::for_tests(FrameCodec::Vp8, p, bits, ss, (1920, 1080));
            assert!(plan_frame(&bad).is_err());
        }
        let mut mono = ok;
        mono.mono = true;
        assert!(plan_frame(&mono).is_err());
    }
}
