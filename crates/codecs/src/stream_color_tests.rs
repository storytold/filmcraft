//! Colour from the bitstream when the container has none (`crate::stream_color`): ffmpeg writes MP4
//! without a `colr` box by default, and an HEVC PQ file imported as Rec. 709 SDR, a full-range
//! H.264 file as limited range, and a BT.601 SD file with BT.709 primaries. The parameter sets
//! are built here bit by bit; no media files.

use std::io::Cursor;
use std::sync::Arc;

use filmcraft_bitstream::{BitWriter, escape_rbsp, unescape_rbsp};
use filmcraft_color::{ColorInfo, ColorSpace, Matrix, Primaries, Range, Transfer};
use filmcraft_isobmff::{Av1Config, AvcConfig, Brand, CodecConfig, HevcConfig, HevcNalArray, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_media::MediaSource;

use crate::stream_color::{ColorCodes, MAX_SAMPLE_BYTES, from_codec_config, resolve, stated_by_stream};

/// The video signal description of a VUI: (colour_primaries, transfer_characteristics,
/// matrix_coefficients) when `colour_description_present_flag` is set, and the range flag.
#[derive(Clone, Copy)]
struct Signal {
    codes: Option<(u8, u8, u8)>,
    full_range: bool,
}

const PQ_2020: Signal = Signal { codes: Some((9, 16, 9)), full_range: false };
const SMPTE_170M: Signal = Signal { codes: Some((6, 6, 6)), full_range: false };
const FULL_ONLY: Signal = Signal { codes: None, full_range: true };

fn signal(w: &mut BitWriter, s: Signal) {
    w.write_bit(true); // video_signal_type_present_flag
    w.write_bits(5, 3); // video_format: unspecified
    w.write_bit(s.full_range);
    w.write_bit(s.codes.is_some()); // colour_description_present_flag
    if let Some((p, t, m)) = s.codes {
        w.write_bits(p.into(), 8);
        w.write_bits(t.into(), 8);
        w.write_bits(m.into(), 8);
    }
}

/// A Baseline H.264 SPS NAL unit (ITU-T H.264 §7.3.2.1.1, VUI per Annex E.1.1) of
/// `mbs_w`×`mbs_h` macroblocks, with a VUI carrying `vui` (no VUI when `None`).
fn h264_sps(mbs_w: u32, mbs_h: u32, vui: Option<Signal>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_bits(66, 8); // profile_idc: Baseline
    w.write_bits(0, 8); // constraint flags
    w.write_bits(30, 8); // level_idc
    w.write_ue(0); // seq_parameter_set_id
    w.write_ue(0); // log2_max_frame_num_minus4
    w.write_ue(2); // pic_order_cnt_type
    w.write_ue(1); // max_num_ref_frames
    w.write_bit(false); // gaps_in_frame_num_value_allowed_flag
    w.write_ue(mbs_w - 1);
    w.write_ue(mbs_h - 1);
    w.write_bits(0b110, 3); // frame_mbs_only, direct_8x8_inference, no cropping
    w.write_bit(vui.is_some()); // vui_parameters_present_flag
    if let Some(s) = vui {
        w.write_bit(false); // aspect_ratio_info_present_flag
        w.write_bit(false); // overscan_info_present_flag
        signal(&mut w, s);
        w.write_bit(false); // chroma_loc_info_present_flag
        w.write_bit(false); // timing_info_present_flag
        w.write_bit(false); // nal_hrd_parameters_present_flag
        w.write_bit(false); // vcl_hrd_parameters_present_flag
        w.write_bit(false); // pic_struct_present_flag
        w.write_bit(false); // bitstream_restriction_flag
    }
    w.rbsp_trailing();
    let mut nal = vec![0x67];
    nal.extend(escape_rbsp(&w.finish()));
    nal
}

/// A Main 10 HEVC SPS NAL unit (ITU-T H.265 §7.3.2.2, VUI per Annex E.2.1) of `width`×`height`
/// (multiples of 8), with a VUI carrying `vui` (no VUI when `None`).
fn hevc_sps(width: u32, height: u32, vui: Option<Signal>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_bits(0, 4); // sps_video_parameter_set_id
    w.write_bits(0, 3); // sps_max_sub_layers_minus1
    w.write_bit(true); // sps_temporal_id_nesting_flag
    // profile_tier_level: Main 10, level 4.1
    w.write_bits(0, 2);
    w.write_bit(false);
    w.write_bits(2, 5);
    w.write_bits(0x2000_0000, 32);
    w.write_bits(0b1001, 4);
    w.write_bits(0, 32);
    w.write_bits(0, 12);
    w.write_bits(123, 8);
    w.write_ue(0); // sps_seq_parameter_set_id
    w.write_ue(1); // chroma_format_idc 4:2:0
    w.write_ue(width);
    w.write_ue(height);
    w.write_bit(false); // conformance_window_flag
    w.write_ue(2); // bit_depth_luma_minus8
    w.write_ue(2); // bit_depth_chroma_minus8
    w.write_ue(4); // log2_max_pic_order_cnt_lsb_minus4
    w.write_bit(true); // sps_sub_layer_ordering_info_present_flag
    w.write_ue(4); // sps_max_dec_pic_buffering_minus1
    w.write_ue(0); // sps_max_num_reorder_pics
    w.write_ue(0); // sps_max_latency_increase_plus1
    w.write_ue(0); // log2_min_luma_coding_block_size_minus3 (8)
    w.write_ue(1); // log2_diff_max_min_luma_coding_block_size (CTB 16)
    w.write_ue(0); // log2_min_luma_transform_block_size_minus2 (4)
    w.write_ue(2); // log2_diff_max_min_luma_transform_block_size (16)
    w.write_ue(0); // max_transform_hierarchy_depth_inter
    w.write_ue(0); // max_transform_hierarchy_depth_intra
    w.write_bit(false); // scaling_list_enabled_flag
    w.write_bit(false); // amp_enabled_flag
    w.write_bit(false); // sample_adaptive_offset_enabled_flag
    w.write_bit(false); // pcm_enabled_flag
    w.write_ue(0); // num_short_term_ref_pic_sets
    w.write_bit(false); // long_term_ref_pics_present_flag
    w.write_bit(false); // sps_temporal_mvp_enabled_flag
    w.write_bit(false); // strong_intra_smoothing_enabled_flag
    w.write_bit(vui.is_some()); // vui_parameters_present_flag
    if let Some(s) = vui {
        w.write_bit(false); // aspect_ratio_info_present_flag
        w.write_bit(false); // overscan_info_present_flag
        signal(&mut w, s);
        w.write_bit(false); // chroma_loc_info_present_flag
        w.write_bit(false); // neutral_chroma_indication_flag
        w.write_bit(false); // field_seq_flag
        w.write_bit(false); // frame_field_info_present_flag
        w.write_bit(false); // default_display_window_flag
        w.write_bit(false); // vui_timing_info_present_flag
        w.write_bit(false); // bitstream_restriction_flag
    }
    w.write_bit(false); // sps_extension_present_flag
    w.rbsp_trailing();
    let mut nal = vec![33 << 1, 1];
    nal.extend(escape_rbsp(&w.finish()));
    nal
}

/// An AV1 sequence header OBU (AV1 bitstream spec §5.5; reduced still-picture header, profile 0,
/// 10-bit 4:2:0) of `width`×`height` with `color_config` signalling `codes` and `full_range`.
fn av1_sequence_header(width: u32, height: u32, codes: Option<(u8, u8, u8)>, full_range: bool) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_bits(0, 3); // seq_profile
    w.write_bit(true); // still_picture
    w.write_bit(true); // reduced_still_picture_header
    w.write_bits(0, 5); // seq_level_idx[0]
    w.write_bits(15, 4); // frame_width_bits_minus_1
    w.write_bits(15, 4); // frame_height_bits_minus_1
    w.write_bits(width - 1, 16);
    w.write_bits(height - 1, 16);
    w.write_bits(0, 3); // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    w.write_bits(0, 3); // enable_superres, enable_cdef, enable_restoration
    w.write_bit(true); // high_bitdepth
    w.write_bit(false); // mono_chrome
    w.write_bit(codes.is_some()); // color_description_present_flag
    if let Some((p, t, m)) = codes {
        w.write_bits(p.into(), 8);
        w.write_bits(t.into(), 8);
        w.write_bits(m.into(), 8);
    }
    w.write_bit(full_range); // color_range
    w.write_bits(0, 2); // chroma_sample_position
    w.write_bit(false); // separate_uv_delta_q
    w.write_bit(false); // film_grain_params_present
    w.rbsp_trailing();
    let payload = w.finish();
    // OBU header: type 1 (OBU_SEQUENCE_HEADER), obu_has_size_field; one-byte leb128 size
    let mut obu = vec![(1 << 3) | 2, u8::try_from(payload.len()).expect("short payload")];
    obu.extend(payload);
    obu
}

/// The parameter set `nal` with the id 0 that is at its bit `at` made a 1.
fn with_one_at(nal: &[u8], at: usize) -> Vec<u8> {
    let bytes = unescape_rbsp(nal);
    let bit = |i: usize| bytes[i / 8] & (0x80 >> (i % 8)) != 0;
    assert!(bit(at), "a 0 is the one bit 1");
    let stop = (0..bytes.len() * 8).rfind(|&i| bit(i)).expect("a stop bit");
    let mut w = BitWriter::new();
    (0..at).for_each(|i| w.write_bit(bit(i)));
    w.write_ue(1);
    (at + 1..stop).for_each(|i| w.write_bit(bit(i)));
    w.rbsp_trailing();
    escape_rbsp(&w.finish())
}

fn avc(sps: Vec<u8>) -> CodecConfig {
    CodecConfig::Avc(AvcConfig::new(vec![sps], vec![vec![0x68, 0xCE, 0x38, 0x80]], 4))
}

fn hevc(sps: Vec<u8>) -> CodecConfig {
    CodecConfig::Hevc(HevcConfig {
        general_profile_idc: 2,
        chroma_format_idc: 1,
        bit_depth_luma: 10,
        bit_depth_chroma: 10,
        length_size: 4,
        arrays: [(33, sps), (34, vec![34 << 1, 1, 0xC0, 0x71, 0x80, 0x12])]
            .map(|(nal_type, set)| HevcNalArray { completeness: true, nal_type, nalus: vec![set] })
            .into(),
        ..Default::default()
    })
}

fn av1(obus: Vec<u8>) -> CodecConfig {
    CodecConfig::Av1(Av1Config { high_bitdepth: true, chroma_subsampling_x: true, chroma_subsampling_y: true, config_obus: obus, ..Default::default() })
}

/// An MP4 of one `entry` track holding the one sample `data`.
fn one_sample_mp4(entry: SampleEntry, data: &[u8]) -> Arc<[u8]> {
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let t = mux.add_track(TrackConfig::new(entry, 30)).expect("track");
    mux.write_sample(t, WriteSample { data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    mux.finish().expect("finish").into_inner().into()
}

/// A Matroska file of one 30 fps H.264, HEVC or AV1 track described by `codec`, which `set`
/// completes, holding the one frame `data`.
fn one_frame_mkv(codec: &CodecConfig, size: (u32, u32), data: &[u8], set: impl FnOnce(&mut TrackSpec)) -> Arc<[u8]> {
    let (id, private) = match codec {
        CodecConfig::Avc(c) => ("V_MPEG4/ISO/AVC", c.to_bytes()),
        CodecConfig::Hevc(c) => ("V_MPEGH/ISO/HEVC", c.to_bytes()),
        CodecConfig::Av1(c) => ("V_AV1", c.to_bytes()),
        other => panic!("no Matroska track here for {other:?}"),
    };
    let mut spec = TrackSpec::new(TrackKind::Video, id);
    spec.codec_private = private;
    spec.video_size = Some(size);
    spec.default_duration_ns = Some(33_333_333);
    set(&mut spec);
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).expect("writer");
    w.write_frame(0, 0, true, data, None).expect("frame");
    w.finish().expect("finish").into_inner().into()
}

/// An H.264, HEVC or AV1 sample entry of `w`x`h` described by `codec`.
fn entry(codec: CodecConfig, w: u16, h: u16) -> SampleEntry {
    // `avc3` and `hev1` are the entries whose samples can carry the parameter sets
    let format = match &codec {
        CodecConfig::Avc(c) if c.sps.is_empty() => b"avc3",
        CodecConfig::Avc(_) => b"avc1",
        CodecConfig::Hevc(c) if c.arrays.is_empty() => b"hev1",
        CodecConfig::Hevc(_) => b"hvc1",
        _ => b"av01",
    };
    SampleEntry::video(filmcraft_isobmff::FourCc(*format), codec, w, h)
}

/// A one-sample MP4 with `codec` (the sample is never decoded) and, when given, a `colr` box.
fn mp4(codec: CodecConfig, w: u16, h: u16, colr: Option<filmcraft_isobmff::ColorInfo>) -> Arc<[u8]> {
    let mut entry = entry(codec, w, h);
    if let Some(v) = entry.video.as_mut() {
        v.color = colr;
    }
    one_sample_mp4(entry, &[0, 0, 0, 1, 0x65])
}

fn mp4_color(codec: CodecConfig, w: u16, h: u16, colr: Option<filmcraft_isobmff::ColorInfo>) -> ColorInfo {
    let src = crate::Mp4Source::open("clip.mp4", mp4(codec, w, h, colr)).expect("open");
    src.info().video.as_ref().expect("video").color
}

#[test]
fn hevc_pq_without_colr_is_rec2100_pq() {
    let c = mp4_color(hevc(hevc_sps(1920, 1080, Some(PQ_2020))), 1920, 1080, None);
    assert_eq!(c, ColorInfo { matrix: Matrix::Bt2020Ncl, transfer: Transfer::Pq, primaries: Primaries::Bt2020, range: Range::Limited });
    assert_eq!(ColorSpace::from_info(&c), ColorSpace::Rec2100Pq);
    assert!(ColorSpace::from_info(&c).is_hdr());
}

#[test]
fn full_range_h264_without_colr_is_full_range() {
    // video_full_range_flag with no colour description: full range, the rest by size
    let c = mp4_color(avc(h264_sps(80, 45, Some(FULL_ONLY))), 1280, 720, None);
    assert_eq!(c, ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
}

#[test]
fn bt601_sd_h264_without_colr_has_bt601_primaries() {
    let c = mp4_color(avc(h264_sps(45, 30, Some(SMPTE_170M))), 720, 480, None);
    assert_eq!(c, ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Bt709, primaries: Primaries::Bt601_525, range: Range::Limited });
    // PAL (BT.470 BG primaries, BT.601 matrix)
    let pal = Signal { codes: Some((5, 6, 5)), full_range: false };
    let c = mp4_color(avc(h264_sps(45, 36, Some(pal))), 720, 576, None);
    assert_eq!((c.primaries, c.matrix), (Primaries::Bt601_625, Matrix::Bt601));
}

#[test]
fn unspecified_or_missing_vui_keeps_the_size_defaults() {
    let unspecified = Signal { codes: Some((2, 2, 2)), full_range: false };
    for vui in [None, Some(unspecified)] {
        assert_eq!(mp4_color(avc(h264_sps(80, 45, vui)), 1280, 720, None), ColorInfo::REC709);
        assert_eq!(mp4_color(hevc(hevc_sps(1920, 1080, vui)), 1920, 1080, None), ColorInfo::REC709);
        // SD: the BT.601 matrix, as before
        assert_eq!(mp4_color(avc(h264_sps(45, 30, vui)), 720, 480, None), ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::REC709 });
    }
}

#[test]
fn colr_wins_over_the_bitstream() {
    use filmcraft_isobmff::ColorInfo::{Nclc, Nclx};
    let sps = || hevc(hevc_sps(1920, 1080, Some(PQ_2020)));
    // a BT.709 nclx box beats a PQ VUI, and is what the decoder's frames are tagged with
    let colr = Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false };
    assert_eq!(mp4_color(sps(), 1920, 1080, Some(colr.clone())), ColorInfo::REC709);
    // HLG in colr, PQ in the VUI: HLG
    let hlg = Nclx { primaries: 9, transfer: 18, matrix: 9, full_range: false };
    assert_eq!(mp4_color(sps(), 1920, 1080, Some(hlg)).transfer, Transfer::Hlg);
    // limited range in colr beats a VUI that doesn't say full range (the range is the exception: see
    // `a_full_range_bitstream_beats_a_limited_colr`)
    let limited = Signal { codes: Some((1, 1, 1)), full_range: false };
    assert_eq!(mp4_color(avc(h264_sps(80, 45, Some(limited))), 1280, 720, Some(colr.clone())).range, Range::Limited);
    assert_eq!(mp4_color(avc(h264_sps(80, 45, None)), 1280, 720, Some(colr)).range, Range::Limited);
    // what colr leaves unspecified comes from the VUI
    let partial = Nclx { primaries: 2, transfer: 16, matrix: 2, full_range: false };
    assert_eq!(mp4_color(sps(), 1920, 1080, Some(partial)), mp4_color(sps(), 1920, 1080, None));
    // QuickTime nclc has no range flag: the VUI's range stands
    let nclc = Nclc { primaries: 1, transfer: 1, matrix: 1 };
    assert_eq!(mp4_color(avc(h264_sps(80, 45, Some(FULL_ONLY))), 1280, 720, Some(nclc)).range, Range::Full);
    // an ICC profile has no code points: the bitstream decides
    let icc = filmcraft_isobmff::ColorInfo::Icc { kind: filmcraft_isobmff::FourCc(*b"prof"), profile: vec![0; 8] };
    assert_eq!(mp4_color(sps(), 1920, 1080, Some(icc)).transfer, Transfer::Pq);
}

/// The sample entry's `colr` box is a hint for decoders that take container colour: it must not
/// change the bitstream's colour, which VideoToolbox picks its output pixel format (full or video
/// range) from.
#[test]
fn entry_colour_is_a_hint_over_the_bitstream() {
    use filmcraft_isobmff::ColorInfo::Nclx;

    let info = |sps: Vec<u8>, colr: filmcraft_isobmff::ColorInfo| {
        let CodecConfig::Avc(c) = avc(sps) else { unreachable!() };
        let mut entry = SampleEntry::avc(c, 1280, 720);
        entry.video.as_mut().expect("video").color = Some(colr);
        let info = crate::hw::NalStreamInfo::from_entry(&entry).expect("H.264 / HEVC").expect("readable");
        (info.color, info.color_assumed, info.hint_color.expect("the entry's colour"))
    };

    // nclx: BT.709, full range; VUI: PQ BT.2020, limited range
    let (color, assumed, (hint, hint_assumed)) = info(h264_sps(80, 45, Some(PQ_2020)), Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: true });
    assert_eq!(color, ColorInfo { matrix: Matrix::Bt2020Ncl, transfer: Transfer::Pq, primaries: Primaries::Bt2020, range: Range::Limited });
    assert_eq!(assumed, filmcraft_color::ColorAssumed::default());
    assert_eq!(hint, ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
    assert_eq!(hint_assumed, filmcraft_color::ColorAssumed::default());

    // the other way, with the #4476 exception: a full-range VUI beats a limited-range nclx even
    // in the hint, while the bitstream's colour (VideoToolbox's range) is unchanged either way
    let (color, _, (hint, _)) = info(h264_sps(80, 45, Some(FULL_ONLY)), Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false });
    assert_eq!(color.range, Range::Full);
    assert_eq!(hint.range, Range::Full);
}

/// #4476: Android phone clips carry an `nclx` box that says limited range and an SPS whose VUI says
/// full range. The decoders output full-range pictures, and ffmpeg and Premiere show them as such:
/// the bitstream's full range wins, while the box still decides everything else.
#[test]
fn a_full_range_bitstream_beats_a_limited_colr() {
    use filmcraft_isobmff::ColorInfo::Nclx;
    let phone = Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false };
    let full_709 = Signal { codes: Some((1, 1, 1)), full_range: true };
    for vui in [FULL_ONLY, full_709] {
        let c = mp4_color(avc(h264_sps(80, 45, Some(vui))), 1280, 720, Some(phone.clone()));
        assert_eq!(c, ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
        let c = mp4_color(hevc(hevc_sps(1920, 1080, Some(vui))), 1920, 1080, Some(phone.clone()));
        assert_eq!(c, ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
    }
    // only the range: a PQ full-range VUI under a BT.709 box is BT.709, full range
    let pq_full = Signal { codes: Some((9, 16, 9)), full_range: true };
    let c = mp4_color(hevc(hevc_sps(1920, 1080, Some(pq_full))), 1920, 1080, Some(phone.clone()));
    assert_eq!(c, ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
    // the same for an AV1 sequence header that says full range (its color_range is always explicit)
    let av1_full = av1(av1_sequence_header(1920, 1080, Some((1, 1, 1)), true));
    assert_eq!(mp4_color(av1_full, 1920, 1080, Some(phone.clone())), ColorInfo { range: Range::Full, ..ColorInfo::REC709 });
    let av1_limited = av1(av1_sequence_header(1920, 1080, Some((1, 1, 1)), false));
    assert_eq!(mp4_color(av1_limited, 1920, 1080, Some(phone.clone())).range, Range::Limited);
    // a box that says full range keeps it whatever the VUI says
    let full_box = Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: true };
    assert_eq!(mp4_color(avc(h264_sps(80, 45, None)), 1280, 720, Some(full_box)).range, Range::Full);
}

#[test]
fn av1_sequence_header_colour() {
    let obu = av1_sequence_header(1920, 1080, Some((9, 16, 9)), false);
    assert_eq!(from_codec_config(&av1(obu.clone())), Some(ColorCodes { primaries: 9, transfer: 16, matrix: 9, full_range: Some(false) }));
    let c = mp4_color(av1(obu), 1920, 1080, None);
    assert_eq!(ColorSpace::from_info(&c), ColorSpace::Rec2100Pq);
    // no colour description: unspecified code points, the range flag still counts
    let obu = av1_sequence_header(640, 360, None, true);
    assert_eq!(from_codec_config(&av1(obu)), Some(ColorCodes { primaries: 2, transfer: 2, matrix: 2, full_range: Some(true) }));
}

#[test]
fn matroska_without_colour_uses_the_bitstream() {
    let b = one_frame_mkv(&hevc(hevc_sps(1920, 1080, Some(PQ_2020))), (1920, 1080), &[0, 0, 0, 1, 0x26], |_| {});
    let src = crate::MkvSource::open("clip.mkv", b).expect("open");
    let c = src.info().video.as_ref().expect("video").color;
    assert_eq!(ColorSpace::from_info(&c), ColorSpace::Rec2100Pq);
    assert_eq!((c.primaries, c.matrix), (Primaries::Bt2020, Matrix::Bt2020Ncl));
    assert_eq!(src.info().video.as_ref().expect("video").color_assumed, Some(filmcraft_color::ColorAssumed::default()), "all three from the VUI");
}

/// The codecs whose parameter sets can be in their samples, as [`picture`] encodes them.
#[derive(Clone, Copy, Debug)]
enum Codec {
    H264,
    Hevc,
    Av1,
}

/// A real picture of [`PICTURE`]'s size as (description, sample). Its parameter set (an SPS, or an
/// AV1 sequence header) states the transfer `transfer` and the range, or with 2 no colour. It is in
/// the description, or with `in_band` in the sample alone, as an `avc3`, `hev1` or `dvhe` movie can
/// have it, or an AV1 one whose `av1C` holds no sequence header.
fn picture(codec: Codec, transfer: u8, full_range: bool, in_band: bool) -> (CodecConfig, Vec<u8>) {
    let (w, h) = (PICTURE.0 as usize, PICTURE.1 as usize);
    let (primaries, matrix) = if transfer == 2 { (2, 2) } else { (9, 9) };
    let (y, uv) = (vec![500u16; w * h], vec![512u16; w * h / 4]);
    // the description, the picture, and the parameter sets that the sample holds before it
    let (description, picture, sets) = match codec {
        Codec::H264 => {
            use craft_video::h264::{ColorConfig, Encoder, EncoderConfig, PacketFormat, Profile, YuvFrame16};
            let mut config = EncoderConfig::new(PICTURE.0.into(), PICTURE.1.into(), 30, 1);
            (config.profile, config.bit_depth, config.bframes, config.threads) = (Profile::High10, 10, 0, 1);
            config.format = PacketFormat::LengthPrefixed;
            config.color = ColorConfig { primaries, transfer, matrix, full_range };
            let mut encoder = Encoder::new(config).expect("encoder");
            let mut packets = encoder.encode16(&YuvFrame16 { y: &y, u: &uv, v: &uv, y_stride: w, uv_stride: w / 2 }, 0).expect("frame");
            packets.extend(encoder.flush());
            let mut avcc = AvcConfig::parse(&encoder.avcc()).expect("avcC");
            let sets = if in_band { [std::mem::take(&mut avcc.sps), std::mem::take(&mut avcc.pps)].concat() } else { Vec::new() };
            (CodecConfig::Avc(avcc), packets.remove(0).data, sets)
        }
        Codec::Hevc => {
            use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile};
            let mut config = EncoderConfig::new(PICTURE.0.into(), PICTURE.1.into(), 30, 1);
            config.profile = Profile::Main10;
            config.full_range = full_range;
            (config.colour_primaries, config.transfer_characteristics, config.matrix_coeffs) = (primaries, transfer, matrix);
            let mut encoder = Encoder::new(config).expect("encoder");
            let packet = encoder.encode(&Frame { y: &y, u: &uv, v: &uv, y_stride: w, uv_stride: w / 2 }).expect("frame");
            let mut hvcc = HevcConfig::parse(&encoder.hvcc()).expect("hvcC");
            let sets = if in_band {
                hvcc.arrays.clear();
                encoder.parameter_sets().to_vec()
            } else {
                Vec::new()
            };
            (CodecConfig::Hevc(hvcc), packet.data, sets)
        }
        Codec::Av1 => {
            use craft_video::av1::{Encoder, EncoderConfig, Frame};
            let mut config = EncoderConfig::new(PICTURE.0.into(), PICTURE.1.into(), 30, 1);
            (config.bit_depth, config.full_range) = (10, full_range);
            (config.color_primaries, config.transfer_characteristics, config.matrix_coefficients) = (primaries, transfer, matrix);
            let mut encoder = Encoder::new(config).expect("encoder");
            let packet = encoder.encode(&Frame { y: &y, u: &uv, v: &uv, y_stride: w, uv_stride: w / 2 }).expect("frame");
            let mut av1c = Av1Config::parse(&encoder.av1c()).expect("av1C");
            // a key frame's temporal unit starts with the sequence header whatever the `av1C` holds
            if in_band {
                av1c.config_obus.clear();
            }
            (CodecConfig::Av1(av1c), packet.data, Vec::new())
        }
    };
    let sample = sets.iter().flat_map(|set| [&(set.len() as u32).to_be_bytes()[..], set].concat()).chain(picture).collect();
    (description, sample)
}

const PICTURE: (u16, u16) = (64, 48);

/// The same one-picture movie in both containers, with a Dolby Vision 8 record of the base layer
/// `record` if given. The container's colour element, if any, states `container` (MP4's always has
/// a range: limited where that says none).
fn movies((description, data): &(CodecConfig, Vec<u8>), record: Option<u8>, container: Option<ColorCodes>) -> [(&'static str, Arc<[u8]>); 2] {
    use filmcraft_isobmff::{ColorInfo::Nclx, DolbyVisionConfig};
    use filmcraft_matroska::{BlockAdditionMapping, Color};
    let record = record.map(|id| DolbyVisionConfig::new(8, 4, true, false, true, id).expect("fits"));
    let mkv = one_frame_mkv(description, (PICTURE.0.into(), PICTURE.1.into()), data, |spec| {
        spec.block_addition_mappings = record.iter().map(BlockAdditionMapping::dolby_vision).collect();
        spec.color = container.map(|c| Color {
            primaries: Some(c.primaries.into()),
            transfer_characteristics: Some(c.transfer.into()),
            matrix_coefficients: Some(c.matrix.into()),
            range: c.full_range.map(|full| if full { 2 } else { 1 }),
            ..Default::default()
        });
    });
    let mut entry = entry(description.clone(), PICTURE.0, PICTURE.1);
    let video = entry.video.as_mut().expect("a picture entry");
    video.color =
        container.map(|c| Nclx { primaries: c.primaries.into(), transfer: c.transfer.into(), matrix: c.matrix.into(), full_range: c.full_range == Some(true) });
    video.dolby_vision = record;
    [("clip.mkv", mkv), ("clip.mp4", one_sample_mp4(entry, data))]
}

/// BT.2020 in limited range with the transfer `transfer`, as an HDR base layer is.
fn hdr(transfer: Transfer) -> ColorInfo {
    ColorInfo { matrix: Matrix::Bt2020Ncl, transfer, primaries: Primaries::Bt2020, range: Range::Limited }
}

/// A Dolby Vision movie's record names its base layer, which is the picture FilmCraft shows. It gives
/// the colour that neither the container nor the stream states, to the decoded frames as to the
/// stream's information: an iPhone recording (8.4) that lost its tags is HLG, not Rec. 709. What
/// either of them states still wins, and a record with an SDR base layer changes nothing.
#[test]
fn a_dolby_vision_base_layer_colours_what_nothing_else_states() {
    use filmcraft_color::ColorAssumed;
    use filmcraft_media::FrameRequest;

    let sd = ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::REC709 };
    let full = ColorInfo { range: Range::Full, ..hdr(Transfer::Pq) };
    let (stated, unstated) = (ColorAssumed::default(), ColorAssumed::ALL);
    let transfer = |transfer| Some(ColorCodes { primaries: 2, transfer, matrix: 2, full_range: None });
    // the picture, with an SPS of the id 1 that states PQ before it, and with `named` a PPS that names it
    let adds_an_sps = |named: bool| {
        let (hvcc, data) = picture(Codec::Hevc, 2, false, false);
        let set = |hvcc: &CodecConfig, kind| {
            let CodecConfig::Hevc(c) = hvcc else { panic!("an hvcC") };
            c.arrays.iter().find(|a| a.nal_type == kind).expect("the set").nalus[0].clone()
        };
        let sps = with_one_at(&set(&picture(Codec::Hevc, 16, false, false).0, 33), 16 + 104);
        let pps = named.then(|| with_one_at(&set(&hvcc, 34), 16 + 1));
        let units = std::iter::once(sps).chain(pps).flat_map(|set| [&(set.len() as u32).to_be_bytes()[..], &set].concat());
        (hvcc, units.chain(data).collect())
    };
    for (what, movie, id, container, color, assumed) in [
        ("nothing states a colour", picture(Codec::Hevc, 2, false, false), 4, None, hdr(Transfer::Hlg), stated),
        ("nothing states a colour, a PQ base layer", picture(Codec::Hevc, 2, false, false), 1, None, hdr(Transfer::Pq), stated),
        ("nothing states a colour, base layer 6", picture(Codec::Hevc, 2, false, false), 6, None, hdr(Transfer::Pq), stated),
        ("nothing states a colour, an SDR base layer", picture(Codec::Hevc, 2, false, false), 2, None, sd, unstated),
        ("the container states no transfer", picture(Codec::Hevc, 2, false, false), 4, transfer(2), hdr(Transfer::Hlg), stated),
        ("the container states PQ", picture(Codec::Hevc, 2, false, false), 4, transfer(16), hdr(Transfer::Pq), stated),
        ("the stream states PQ", picture(Codec::Hevc, 16, false, false), 4, None, hdr(Transfer::Pq), stated),
        ("the sample's SPS states nothing", picture(Codec::Hevc, 2, false, true), 4, None, hdr(Transfer::Hlg), stated),
        ("the sample's SPS states PQ", picture(Codec::Hevc, 16, false, true), 4, None, hdr(Transfer::Pq), stated),
        (
            "the sample's SPS states PQ, the description's nothing",
            (picture(Codec::Hevc, 2, false, false).0, picture(Codec::Hevc, 16, false, true).1),
            4,
            None,
            hdr(Transfer::Pq),
            stated,
        ),
        ("the sample has an SPS that states PQ and its picture doesn't use", adds_an_sps(false), 4, None, hdr(Transfer::Hlg), stated),
        ("the sample has an SPS that states PQ and its picture uses", adds_an_sps(true), 4, None, hdr(Transfer::Pq), stated),
        ("the sample's SPS states full range", picture(Codec::Hevc, 16, true, true), 4, None, full, stated),
        ("the sample's SPS states full range, the container limited", picture(Codec::Hevc, 16, true, true), 4, transfer(2), full, stated),
    ] {
        for (name, bytes) in movies(&movie, Some(id), container) {
            let source = crate::open_bytes(name, bytes).expect("open");
            let video = source.info().video.clone().expect("video");
            assert_eq!((video.color, video.color_assumed), (color, Some(assumed)), "{name}: {what}");
            let frame = source.video_frame(FrameRequest::full(filmcraft_time::Tick(0))).expect("frame");
            assert_eq!(frame.color, color, "{name}: {what}: the decoded frame");
        }
    }
}

/// A track can keep its parameter sets in its samples alone: an `avc3` or `hev1` movie whose
/// description lists none, an AV1 one whose `av1C` holds no sequence header, and the same in
/// Matroska. Its pictures decode with those, so it has the colour that the first picture's states, in
/// the stream's information as in the decoded frames. What the container states still wins.
#[test]
fn a_description_without_parameter_sets_has_the_colour_of_the_first_picture() {
    use filmcraft_color::ColorAssumed;
    use filmcraft_media::FrameRequest;

    let sd = ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::REC709 };
    let full = ColorInfo { range: Range::Full, ..hdr(Transfer::Pq) };
    let (stated, unstated) = (ColorAssumed::default(), ColorAssumed::ALL);
    let pq_alone = Some(ColorCodes { primaries: 2, transfer: 16, matrix: 2, full_range: None });
    let bt709 = Some(ColorCodes { primaries: 1, transfer: 1, matrix: 1, full_range: Some(false) });
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        for (what, transfer, full_range, container, color, assumed) in [
            ("its parameter set states HLG", 18, false, None, hdr(Transfer::Hlg), stated),
            ("its parameter set states PQ in full range", 16, true, None, full, stated),
            ("its parameter set states no colour", 2, false, None, sd, unstated),
            ("the container states PQ alone", 18, false, pq_alone, hdr(Transfer::Pq), stated),
            ("the container states it all", 18, false, bt709, ColorInfo::REC709, stated),
        ] {
            for (name, bytes) in movies(&picture(codec, transfer, full_range, true), None, container) {
                let source = crate::open_bytes(name, bytes).expect("open");
                let video = source.info().video.clone().expect("video");
                assert_eq!((video.color, video.color_assumed), (color, Some(assumed)), "{codec:?} in {name}: {what}");
                let frame = source.video_frame(FrameRequest::full(filmcraft_time::Tick(0))).expect("frame");
                assert_eq!(frame.color, color, "{codec:?} in {name}: {what}: the decoded frame");
            }
        }
    }
}

/// A reader of the movie `bytes` whose first picture, `picture`, fails the first time it is read
/// with what `error` makes: [`filmcraft_media::pending::would_block`] while it is being fetched.
fn first_picture_failing_once(bytes: Arc<[u8]>, picture: &[u8], error: fn() -> std::io::Error) -> Arc<crate::tests::FetchingOnce> {
    let at = bytes.windows(picture.len()).position(|w| w == picture).expect("the picture is in the file");
    Arc::new(crate::tests::FetchingOnce::failing(bytes, at as u64, error))
}

/// A first picture still being fetched fails the open, which the media pool and the web import
/// retry once the bytes are there, instead of opening with a colour the stream doesn't state: the
/// record's, or the defaults where the description holds no parameter set. One that can't be read
/// opens with those.
#[test]
fn a_first_picture_being_fetched_fails_the_open() {
    use filmcraft_media::{pending, reader::open_reader};
    let sd = ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::REC709 };
    let tracks = [
        ("Dolby Vision", Codec::Hevc, Some(4), hdr(Transfer::Hlg)),
        ("H.264", Codec::H264, None, sd),
        ("HEVC", Codec::Hevc, None, sd),
        ("AV1", Codec::Av1, None, sd),
    ];
    for (what, codec, record, unread) in tracks {
        let movie = picture(codec, 16, false, true);
        for (name, bytes) in movies(&movie, record, None) {
            let reader = first_picture_failing_once(bytes.clone(), &movie.1, pending::would_block);
            let _ = pending::take();
            assert!(
                open_reader(name, reader.clone(), &crate::reader_openers(), &[]).is_err(),
                "{what} in {name}: opened while its first picture was being fetched"
            );
            assert!(pending::take(), "{what} in {name}: the deferred read is left for the caller to retry");
            let source = open_reader(name, reader, &crate::reader_openers(), &[]).expect("open");
            assert_eq!(source.info().video.as_ref().expect("video").color, hdr(Transfer::Pq), "{what} in {name}");
            let damaged = first_picture_failing_once(bytes, &movie.1, || std::io::Error::other("a damaged disk"));
            let source = open_reader(name, damaged, &crate::reader_openers(), &[]).expect("a picture that can't be read doesn't fail the open");
            assert_eq!(source.info().video.as_ref().expect("video").color, unread, "{what} in {name}: unread");
        }
    }
}

/// Only a track whose first sample can state what nothing else does has it read: one whose
/// description holds no parameter set while its container leaves some of the colour unsaid, the
/// range included, or one whose Dolby Vision record would give a value that neither its container
/// nor its description states. What the sample says then replaces what the description says, as it
/// does for the decoder. Here that is mostly an AV1 track, whose sequence header can be in the
/// sample. So a movie whose container states its colour opens while its first picture is still being
/// fetched, and so does one whose description holds a parameter set, even one that states no colour.
#[test]
fn the_first_sample_is_read_only_where_it_can_state_what_nothing_else_does() {
    use filmcraft_isobmff::DolbyVisionConfig;
    use filmcraft_media::{pending, reader::open_reader};

    let header = av1_sequence_header(64, 64, Some((9, 16, 9)), false);
    // a temporal delimiter, then the sequence header
    let sample = [&[(2 << 3) | 2, 0], header.as_slice()].concat();
    let (silent, says_pq) = (av1(Vec::new()), av1(header));
    let says_range = av1(av1_sequence_header(64, 64, None, true));
    let says_no_transfer = av1(av1_sequence_header(64, 64, Some((9, 2, 9)), false));
    let range = Some(ColorCodes { primaries: 2, transfer: 2, matrix: 2, full_range: Some(true) });
    let record = |id| DolbyVisionConfig::new(8, 4, true, false, true, id).expect("fits").summary();
    let pq = Some(ColorCodes { primaries: 9, transfer: 16, matrix: 9, full_range: Some(false) });
    let no_transfer = Some(ColorCodes { primaries: 9, transfer: 2, matrix: 9, full_range: Some(false) });
    let bt709 = ColorCodes { primaries: 1, transfer: 1, matrix: 1, full_range: Some(false) };
    let constant_luminance = ColorCodes { primaries: 9, transfer: 18, matrix: 10, full_range: Some(false) };
    let one_value_left = ColorCodes { primaries: 2, transfer: 16, matrix: 2, full_range: None };
    let all_but_the_range = ColorCodes { primaries: 9, transfer: 18, matrix: 9, full_range: None };
    for (what, container, codec, record, read, stated) in [
        ("an HLG base layer and a silent description", None, &silent, Some(record(4)), true, pq),
        ("a description that says it", None, &says_pq, Some(record(4)), false, pq),
        ("a description that says only the range", None, &says_range, Some(record(4)), true, pq),
        ("a container and a description that say it between them", Some(one_value_left), &says_no_transfer, Some(record(4)), false, no_transfer),
        ("a container that says it", Some(bt709), &silent, Some(record(4)), false, None),
        ("a container that says it, the matrix one FilmCraft approximates", Some(constant_luminance), &silent, Some(record(4)), false, None),
        ("a container that leaves one value unsaid", Some(one_value_left), &silent, Some(record(4)), true, pq),
        ("an SDR base layer", None, &says_range, Some(record(2)), false, range),
        ("no record", None, &says_range, None, false, range),
        ("no record and no sequence header", None, &silent, None, true, pq),
        ("an SDR base layer and no sequence header", None, &silent, Some(record(2)), true, pq),
        ("no sequence header and a container that says it", Some(bt709), &silent, None, false, None),
        ("no sequence header and a container that leaves one value unsaid", Some(one_value_left), &silent, None, true, pq),
        ("no sequence header and a container that says all but the range", Some(all_but_the_range), &silent, None, true, pq),
    ] {
        let mut was_read = false;
        let first_sample = || {
            was_read = true;
            Ok(sample.clone())
        };
        let got = stated_by_stream(codec, container, from_codec_config(codec), record, sample.len() as u64, first_sample).expect("the sample is there");
        assert_eq!((got, was_read), (stated, read), "{what}");
    }
    for (codec, stated) in [(&silent, None), (&says_range, range)] {
        let stated_with = |sample: std::io::Result<Vec<u8>>| stated_by_stream(codec, None, from_codec_config(codec), Some(record(4)), 2, || sample);
        let unreadable = stated_with(Err(std::io::Error::other("a damaged file")));
        assert_eq!(unreadable.expect("not a pending read"), stated, "a sample that can't be read says nothing");
        let without_header = stated_with(Ok(sample[..2].to_vec()));
        assert_eq!(without_header.expect("the sample is there"), stated, "nor does one without a sequence header");
    }
    // an SPS that states no colour is still the one the pictures decode with
    for (what, description) in [("H.264", avc(h264_sps(4, 3, None))), ("HEVC", hevc(hevc_sps(64, 48, None)))] {
        let mut was_read = false;
        let got = stated_by_stream(&description, None, from_codec_config(&description), None, 2, || {
            was_read = true;
            Ok(Vec::new())
        })
        .expect("nothing to wait for");
        assert_eq!((got, was_read), (None, false), "{what}: an SPS without colour");
    }
    let with_a_parameter_set = [("H.264", Codec::H264), ("HEVC", Codec::Hevc), ("AV1", Codec::Av1)]
        .map(|(what, codec)| (what, picture(codec, 18, false, false), None, None, hdr(Transfer::Hlg)));
    let tagged = ("Dolby Vision in a tagged container", picture(Codec::Hevc, 16, false, true), Some(4), Some(bt709), ColorInfo::REC709);
    for (what, movie, record, container, color) in std::iter::once(tagged).chain(with_a_parameter_set) {
        for (name, bytes) in movies(&movie, record, container) {
            let reader = first_picture_failing_once(bytes, &movie.1, pending::would_block);
            let Ok(source) = open_reader(name, reader, &crate::reader_openers(), &[]) else {
                panic!("{what} in {name}: the open waited for a picture it doesn't need");
            };
            assert_eq!(source.info().video.as_ref().expect("video").color, color, "{what} in {name}: the colour it states without it");
        }
    }
}

/// A decoder keeps the parameter sets by id, and a slice names its picture's. So the sample's SPS
/// states the picture's colour only when its slice leads there, and the description's still does
/// when it leads to that one.
#[test]
fn a_first_sample_answers_with_the_sps_its_slice_names() {
    let record = filmcraft_isobmff::DolbyVisionConfig::new(8, 4, true, false, true, 4).expect("fits").summary();
    let codes = |transfer| ColorCodes { primaries: 9, transfer, matrix: 9, full_range: Some(false) };
    let bt2020 = Some(Signal { codes: Some((9, 2, 9)), full_range: false });
    let pps_of = |codec: &CodecConfig| match codec {
        CodecConfig::Avc(c) => c.pps[0].clone(),
        CodecConfig::Hevc(c) => c.arrays[1].nalus[0].clone(),
        _ => panic!("H.264 or HEVC"),
    };
    let (h264_pq, hevc_pq) = (h264_sps(4, 3, Some(PQ_2020)), hevc_sps(64, 48, Some(PQ_2020)));
    let (h264_bare, hevc_bare) = (h264_sps(4, 3, None), hevc_sps(64, 48, None));
    // `bare`: an SPS with no VUI. `id_at`: the bit of an SPS's id. Then the header of another layer's
    // SPS, and a slice's header and what comes before its PPS's id: a random access picture's has one
    // flag more in HEVC
    for (what, description, pq, bare, id_at, another_layers, header, before) in [
        ("H.264", avc(h264_sps(4, 3, bt2020)), &h264_pq, &h264_bare, 8 + 24, vec![0x6f], vec![0x41], (0b1000_1000, 8)),
        ("H.264 IDR", avc(h264_sps(4, 3, bt2020)), &h264_pq, &h264_bare, 8 + 24, vec![0x6f], vec![0x65], (0b1000_1000, 8)),
        ("HEVC", hevc(hevc_sps(64, 48, bt2020)), &hevc_pq, &hevc_bare, 16 + 104, vec![33 << 1, 1 << 3 | 1], vec![1 << 1, 1], (0b1, 1)),
        ("HEVC BLA", hevc(hevc_sps(64, 48, bt2020)), &hevc_pq, &hevc_bare, 16 + 104, vec![33 << 1 | 1, 1], vec![16 << 1, 1], (0b10, 2)),
        ("HEVC IDR", hevc(hevc_sps(64, 48, bt2020)), &hevc_pq, &hevc_bare, 16 + 104, vec![33 << 1, 1 << 3 | 1], vec![20 << 1, 1], (0b10, 2)),
    ] {
        let slice = |pps_id| {
            let mut w = BitWriter::new();
            w.write_bits(before.0, before.1);
            w.write_ue(pps_id);
            w.rbsp_trailing();
            [header.as_slice(), &w.finish()].concat()
        };
        let pq = || pq.clone();
        let added = || with_one_at(&pq(), id_at);
        let another_layers = [another_layers.as_slice(), &pq()[header.len()..]].concat();
        // its own id and its SPS's
        let pps = || with_one_at(&with_one_at(&pps_of(&description), 8 * header.len() + 1), 8 * header.len());
        let config = from_codec_config(&description);
        assert_eq!(config, Some(codes(2)), "{what}: the description");
        for (case, units, stated) in [
            ("an SPS in place of the description's", vec![pq(), slice(0)], Some(codes(16))),
            // the description's colour is gone with its SPS
            ("an SPS without colour in place of the description's", vec![bare.clone(), slice(0)], None),
            ("an SPS beside the description's", vec![added(), slice(0)], Some(codes(2))),
            ("an SPS and the PPS that names it", vec![added(), pps(), slice(1)], Some(codes(16))),
            ("the same, and a slice with the description's PPS", vec![added(), pps(), slice(0)], Some(codes(2))),
            ("an SPS after the picture's first slice", vec![slice(0), pq()], Some(codes(2))),
            ("another layer's SPS", vec![another_layers, slice(0)], Some(codes(2))),
            ("a slice whose PPS is nowhere", vec![pq(), slice(5)], Some(codes(2))),
        ] {
            let sample: Vec<u8> = units.iter().flat_map(|unit| [&(unit.len() as u32).to_be_bytes()[..], unit].concat()).collect();
            let got = stated_by_stream(&description, None, config, Some(record), sample.len() as u64, || Ok(sample)).expect("the sample is there");
            assert_eq!(got, stated, "{what}: {case}");
        }
    }
}

/// A first sample's size comes from the file, and a damaged one can ask for gigabytes. One over the
/// limit is never read and states nothing, so the file opens with what else gives the colour: the
/// record, or the defaults.
#[test]
fn a_first_sample_over_the_size_limit_is_never_read() {
    use filmcraft_isobmff::DolbyVisionConfig;

    let header = av1_sequence_header(64, 64, Some((9, 16, 9)), false);
    // a temporal delimiter, then the sequence header
    let sample = [&[(2 << 3) | 2, 0], header.as_slice()].concat();
    let silent = av1(Vec::new());
    let record = DolbyVisionConfig::new(8, 4, true, false, true, 4).expect("fits").summary();
    let pq = Some(ColorCodes { primaries: 9, transfer: 16, matrix: 9, full_range: Some(false) });
    for (what, record) in [("a Dolby Vision record", Some(record)), ("no record", None)] {
        let read = |size: u64| {
            let mut was_read = false;
            let got = stated_by_stream(&silent, None, None, record, size, || {
                was_read = true;
                Ok(sample.clone())
            })
            .expect("the file opens");
            (got, was_read)
        };
        assert_eq!(read(MAX_SAMPLE_BYTES + 1), (None, false), "{what}: one over the limit is not read and states nothing");
        assert_eq!(read(MAX_SAMPLE_BYTES), (pq, true), "{what}: one the size of the limit is read");
    }
}

/// A Matroska track can leave the bytes that all its samples begin with out of the file. The sample
/// read has them, so they count towards the limit.
#[test]
fn bytes_left_out_of_the_file_count_towards_the_size_limit() {
    let (description, sample) = picture(Codec::Hevc, 16, false, true);
    let (left_out, stored) = sample.split_at(4);
    // ContentEncodings > ContentEncoding > ContentCompression > ContentCompAlgo 3, ContentCompSettings
    let comp = [&[0x42, 0x54, 0x81, 3, 0x42, 0x55, 0x84][..], left_out].concat();
    let encoding = [&[0x62, 0x40, 0x80 | (comp.len() as u8 + 3), 0x50, 0x34, 0x80 | comp.len() as u8][..], &comp].concat();
    let color = |stored: &[u8]| {
        let record = filmcraft_isobmff::DolbyVisionConfig::new(8, 4, true, false, true, 4).expect("fits");
        let name = "n".repeat(encoding.len());
        let movie = one_frame_mkv(&description, (PICTURE.0.into(), PICTURE.1.into()), stored, |spec| {
            spec.block_addition_mappings = vec![filmcraft_matroska::BlockAdditionMapping::dolby_vision(&record)];
            spec.name = Some(name.clone());
        });
        // the writer has no such element: it takes the place of a track name as long
        let mut movie = movie.to_vec();
        let at = movie.windows(name.len()).position(|w| w == name.as_bytes()).expect("the name");
        assert_eq!(movie[at - 3..at], [0x53, 0x6e, 0x80 | name.len() as u8], "a Name element");
        movie[at - 3..at - 1].copy_from_slice(&[0x6d, 0x80]);
        movie[at..at + name.len()].copy_from_slice(&encoding);
        crate::open_bytes("clip.mkv", movie.into()).expect("open").info().video.clone().expect("video").color
    };
    assert_eq!(color(stored), hdr(Transfer::Pq), "the sample is read whole: its SPS states PQ");
    let mut filled = stored.to_vec();
    filled.resize(MAX_SAMPLE_BYTES as usize, 0);
    assert_eq!(color(&filled), hdr(Transfer::Hlg), "over the limit by the bytes left out: the record states HLG");
}

/// A first sample says its colour whatever it holds around the header: empty units before it, and
/// after it one that is cut short, as in a file still being written.
#[test]
fn a_first_sample_states_its_colour_before_where_it_is_cut_short() {
    let record = filmcraft_isobmff::DolbyVisionConfig::new(8, 4, true, false, true, 4).expect("fits").summary();
    let prefixed = |sps: &[u8]| [&[0; 8][..], &(sps.len() as u32).to_be_bytes(), sps, &[0, 0, 1, 0, 0x26]].concat();
    let (avc_set, hevc_set) = (h264_sps(45, 30, Some(SMPTE_170M)), hevc_sps(1920, 1080, Some(PQ_2020)));
    let sequence = av1_sequence_header(1920, 1080, Some((9, 16, 9)), false);
    // empty temporal delimiters, the sequence header, then a frame that says it is 127 bytes long
    let obus = [&[(2 << 3) | 2, 0, (2 << 3) | 2, 0], sequence.as_slice(), &[(6 << 3) | 2, 127, 0]].concat();
    for (what, codec, sample) in
        [("H.264", avc(avc_set.clone()), prefixed(&avc_set)), ("HEVC", hevc(hevc_set.clone()), prefixed(&hevc_set)), ("AV1", av1(sequence), obus)]
    {
        let stated = from_codec_config(&codec);
        assert!(stated.is_some(), "{what}: the description states a colour");
        let got = stated_by_stream(&codec, None, None, Some(record), sample.len() as u64, || Ok(sample)).expect("the file opens");
        assert_eq!(got, stated, "{what}");
    }
}

/// A length can ask for more than there is, also more than an address holds on a 32-bit target.
#[test]
fn nal_units_end_at_the_first_one_cut_short() {
    let nals = |sample: &'static [u8], width| crate::video::nals(sample, width).collect::<Vec<_>>();
    let none: [&[u8]; 0] = [];
    assert_eq!(nals(&[1, 0x67, 0, 2, 0x68, 1, 3, 0x65], 1), [&[0x67][..], &[], &[0x68, 1]], "the fourth says 3 bytes and has 1");
    assert_eq!(nals(&[0, 0, 0, 1, 0x67, 0xff, 0xff, 0xff, 0xff, 0x65], 4), [&[0x67]]);
    assert_eq!(nals(&[0, 0, 0], 4), none, "no whole length");
    for width in [0, 5, usize::MAX] {
        assert_eq!(nals(&[0; 8], width), none, "no length is {width} bytes");
    }
}

#[test]
fn mp4_matrix_10_and_primaries_7_keep_their_import_fallbacks() {
    use filmcraft_color::ColorAssumed;
    use filmcraft_isobmff::ColorInfo::Nclx;

    // FilmCraft approximates constant-luminance matrix 10 with BT.2020 NCL and skips
    // primaries 7. Switching straight to craft-color would change both choices.
    let probe = |matrix, vui| {
        let colr = Nclx { primaries: 7, transfer: 2, matrix, full_range: false };
        let bytes = mp4(avc(h264_sps(80, 45, vui)), 1280, 720, Some(colr));
        let src = crate::Mp4Source::open("clip.mp4", bytes).expect("open");
        let video = src.info().video.as_ref().expect("video");
        (video.color, video.color_assumed)
    };
    // The matrix is an approximation even with no other source.
    let defaults = ColorInfo { matrix: Matrix::Bt2020Ncl, ..ColorInfo::REC709 };
    assert_eq!(probe(10, None), (defaults, Some(ColorAssumed::ALL)));

    // The VUI supplies P3-D65, HLG and full range, but its BT.709 matrix loses to the box.
    let vui = Signal { codes: Some((12, 18, 1)), full_range: true };
    let resolved = ColorInfo { matrix: Matrix::Bt2020Ncl, transfer: Transfer::Hlg, primaries: Primaries::P3D65, range: Range::Full };
    assert_eq!(probe(10, Some(vui)), (resolved, Some(ColorAssumed { matrix: true, ..ColorAssumed::default() })));
    // Code 9 describes the same NCL matrix exactly.
    assert_eq!(probe(9, Some(vui)), (resolved, Some(ColorAssumed::default())));
}

#[test]
fn resolve_takes_each_field_from_the_first_source_that_knows_it() {
    let colr = ColorCodes { primaries: 1, transfer: 2, matrix: 0, full_range: None };
    let vui = ColorCodes { primaries: 9, transfer: 18, matrix: 9, full_range: Some(true) };
    // matrix 0 (identity) is not one we know: the VUI's BT.2020 is used
    let c = resolve(1920, 1080, &[colr, vui]);
    assert_eq!(c, ColorInfo { matrix: Matrix::Bt2020Ncl, transfer: Transfer::Hlg, primaries: Primaries::Bt709, range: Range::Full });
    assert_eq!(resolve(720, 480, &[]), ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::REC709 });
    // code points that don't fit a byte are unspecified, not truncated (0x109 is not 9)
    assert_eq!(ColorCodes::from_wide(0x109, 0x110, 0x109, None), ColorCodes { primaries: 2, transfer: 2, matrix: 2, full_range: None });
}

/// `probe` prints `video.color_assumed`: which colour values no tag in the file gave. An untagged
/// file and one tagged BT.709 decode with the same colour, and only this tells them apart.
#[test]
fn values_no_tag_gives_are_reported_as_assumed() {
    use filmcraft_isobmff::ColorInfo::Nclx;
    let probe = |codec: CodecConfig, colr: Option<filmcraft_isobmff::ColorInfo>| {
        let src = crate::Mp4Source::open("clip.mp4", mp4(codec, 1280, 720, colr)).expect("open");
        let v = src.info().video.as_ref().expect("video").color;
        (v, serde_json::to_value(src.info()).expect("json")["video"]["color_assumed"].clone())
    };
    let flags = |matrix: bool, transfer: bool, primaries: bool| serde_json::json!({"matrix": matrix, "transfer": transfer, "primaries": primaries});
    let unspecified = Signal { codes: Some((2, 2, 2)), full_range: false };
    let bt709 = Signal { codes: Some((1, 1, 1)), full_range: false };
    // no VUI, one that says "unspecified", or one with only the range: all three are defaults
    for vui in [None, Some(unspecified), Some(FULL_ONLY)] {
        let (color, assumed) = probe(avc(h264_sps(80, 45, vui)), None);
        assert_eq!((color.matrix, color.transfer, color.primaries), (Matrix::Bt709, Transfer::Bt709, Primaries::Bt709));
        assert_eq!(assumed, flags(true, true, true));
    }
    // BT.709 tagged in the bitstream or in `colr`: the same colour, nothing assumed
    assert_eq!(probe(avc(h264_sps(80, 45, Some(bt709))), None), (ColorInfo::REC709, flags(false, false, false)));
    let colr = Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false };
    assert_eq!(probe(avc(h264_sps(80, 45, None)), Some(colr)), (ColorInfo::REC709, flags(false, false, false)));
    // a `colr` box that gives only the transfer: the matrix and primaries are defaults
    let partial = Nclx { primaries: 2, transfer: 16, matrix: 2, full_range: false };
    assert_eq!(probe(avc(h264_sps(80, 45, None)), Some(partial)).1, flags(true, false, true));
}

/// Every truncation and many bit flips of each configuration: never a panic, and the result is
/// either some colour or none (the size defaults).
#[test]
fn hostile_parameter_sets_never_panic() {
    let configs: Vec<(Vec<u8>, fn(Vec<u8>) -> CodecConfig)> = vec![
        (h264_sps(45, 30, Some(SMPTE_170M)), avc),
        (hevc_sps(1920, 1080, Some(PQ_2020)), hevc),
        (av1_sequence_header(1920, 1080, Some((9, 16, 9)), false), av1),
    ];
    for (good, make) in configs {
        assert!(from_codec_config(&make(good.clone())).is_some());
        let mut variants: Vec<Vec<u8>> = (0..good.len()).map(|n| good[..n].to_vec()).collect();
        for bit in 0..good.len() * 8 {
            let mut b = good.clone();
            b[bit / 8] ^= 0x80 >> (bit % 8);
            variants.push(b);
        }
        variants.push(vec![0xff; 64]);
        variants.push(Vec::new());
        for v in variants {
            let r = std::panic::catch_unwind(|| from_codec_config(&make(v.clone())));
            assert!(r.is_ok(), "panicked on {v:02x?}");
        }
    }
    // configurations with no parameter sets at all
    assert_eq!(from_codec_config(&CodecConfig::Avc(AvcConfig::default())), None);
    assert_eq!(from_codec_config(&CodecConfig::Hevc(HevcConfig::default())), None);
    assert_eq!(from_codec_config(&CodecConfig::Av1(Av1Config::default())), None);
    // a garbage SPS imports with the size defaults
    assert_eq!(mp4_color(avc(vec![0x67, 0xff, 0xff]), 1280, 720, None), ColorInfo::REC709);
    assert_eq!(mp4_color(hevc(vec![33 << 1, 1, 0xff]), 1920, 1080, None), ColorInfo::REC709);
}
