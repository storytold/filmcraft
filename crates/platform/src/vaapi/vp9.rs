//! The VP9 side of the VA-API decoder: parses VP9 uncompressed frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use std::collections::BTreeSet;

use filmcraft_bitstream::BitReader;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VAPictureParameterBufferVP9, VASegmentParameterVP9, VASliceParameterBufferVP9, VASurfaceID};
use super::vp9_quant::{ac_q, dc_q};

/// Segmentation features in bitstream order (VP9 spec 6.2.11, `SEG_LVL_*`).
const SEG_LVL_ALT_Q: usize = 0;
const SEG_LVL_ALT_LF: usize = 1;
const SEG_LVL_REF_FRAME: usize = 2;
const SEG_LVL_SKIP: usize = 3;

/// Loop filter parameters (6.2.8). The reference and mode deltas persist between frames until
/// `setup_past_independence` (7.2) resets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoopFilter {
    level: u8,
    sharpness: u8,
    /// Whether the reference and mode deltas apply to the per-segment levels (8.8.1).
    delta_enabled: bool,
    ref_deltas: [i8; 4],
    mode_deltas: [i8; 2],
}

impl Default for LoopFilter {
    fn default() -> Self {
        // The values setup_past_independence (7.2) installs; every frame reads delta_enabled and
        // may update the deltas.
        Self { level: 0, sharpness: 0, delta_enabled: true, ref_deltas: [1, 0, -1, -1], mode_deltas: [0, 0] }
    }
}

/// Segmentation feature data (6.2.11). It persists between frames until `setup_past_independence`
/// (7.2) resets it, so an inter frame that does not update it keeps the last values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SegmentFeatures {
    abs_delta: bool,
    enabled: [[bool; 4]; 8],
    data: [[i16; 4]; 8],
}

/// Header state that outlives one frame: loop filter deltas, segmentation features and the
/// segmentation probabilities (kept when a frame does not update the segmentation map).
struct HeaderState {
    lf: LoopFilter,
    seg: SegmentFeatures,
    seg_tree_probs: [u8; 7],
    seg_pred_probs: [u8; 3],
}

impl Default for HeaderState {
    fn default() -> Self {
        Self { lf: LoopFilter::default(), seg: SegmentFeatures::default(), seg_tree_probs: [255; 7], seg_pred_probs: [255; 3] }
    }
}

/// Parsed fields of a VP9 uncompressed header (spec 6.2) that VA-API needs.
#[derive(Default)]
struct FrameInfo {
    profile: u8,
    bit_depth: u32,
    width: u32,
    height: u32,
    subsampling_x: bool,
    subsampling_y: bool,
    show_existing_frame: bool,
    frame_to_show_map_idx: u8,
    frame_type: u8, // 0 = key frame, 1 = inter frame
    show_frame: bool,
    error_resilient_mode: bool,
    intra_only: bool,
    reset_frame_context: u8,
    refresh_frame_flags: u8,
    ref_frame_idx: [u8; 3],
    ref_frame_sign_bias: [u8; 3],
    allow_high_precision_mv: bool,
    mcomp_filter_type: u8,
    refresh_frame_context: bool,
    frame_parallel_decoding_mode: bool,
    frame_context_idx: u8,
    base_q_idx: u8,
    /// Y DC, UV DC and UV AC quantizer deltas (6.2.9).
    delta_q: [i8; 3],
    seg: SegInfo,
    lf: LoopFilter,
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    uncompressed_header_bytes: usize,
    header_size_in_bytes: u16,
}

/// Per-frame segmentation parameters (6.2.11) plus the feature data they were read with.
struct SegInfo {
    enabled: bool,
    update_map: bool,
    temporal_update: bool,
    tree_probs: [u8; 7],
    pred_probs: [u8; 3],
    lossless: bool,
    features: SegmentFeatures,
}

impl Default for SegInfo {
    fn default() -> Self {
        Self {
            enabled: false,
            update_map: false,
            temporal_update: false,
            tree_probs: [255; 7],
            pred_probs: [255; 3],
            lossless: false,
            features: SegmentFeatures::default(),
        }
    }
}

/// VP9 front end of a stateless hardware decoder.
///
/// Parses each frame's uncompressed header (profile, size, bit depth, reference slots, tiles,
/// show_existing_frame), fills the VA-API picture / slice buffers and hands them to an [`Accel`].
/// What the hardware path does not take is an error, so the hybrid decoder replays the run in
/// software: resolution changes, damaged packets.
pub(crate) struct Front<A: Accel> {
    accel: A,
    /// VP9 profile (0..=3) from the key frame's uncompressed header.
    profile: u8,
    /// Coded size (luma samples) and bit depth the surfaces were made for.
    size: (u32, u32),
    bits: u32,
    /// Reference slot -> VA surface ID mapping (8 slots, VA_INVALID_SURFACE = empty).
    refs: [VASurfaceID; 8],
    /// The last decoded frame's surface per slot (for show_existing_frame and DPB management).
    slot_surfaces: [Option<usize>; 8],
    /// Loop filter deltas and segmentation features, which VP9 carries between frames.
    header: HeaderState,
    /// Skip GPU→CPU readback for output pictures with `pts < drop_before`.
    drop_before: Option<i64>,
    /// Highest `pts` of an output picture skipped by `drop_before` since the last poll.
    dropped_max: Option<i64>,
}

fn decode_err(e: impl std::fmt::Display) -> CodecError {
    CodecError::Decode(e.to_string())
}

fn unsupported(what: &str) -> CodecError {
    CodecError::Decode(format!("the hardware decoder does not take {what}"))
}

/// Parse the VP9 uncompressed header (spec 6.2) from the start of a frame.
/// Returns the fields VA-API needs and the byte offset where the compressed data begins.
fn parse_uncompressed_header(data: &[u8], session_size: (u32, u32), header: &mut HeaderState) -> Result<FrameInfo> {
    let mut r = BitReader::new(data);
    // frame marker (2 bits) must be 2, then profile (2 bits).
    let marker = r.read_bits(2).map_err(decode_err)?;
    if marker != 2 {
        return Err(decode_err("invalid VP9 frame marker"));
    }
    let lo = r.read_flag().map_err(decode_err)? as u8;
    let hi = r.read_flag().map_err(decode_err)? as u8;
    let profile = (hi << 1) | lo;
    if profile == 3 {
        read_reserved_zero(&mut r)?;
    }
    let show_existing_frame = r.read_flag().map_err(decode_err)?;
    if show_existing_frame {
        let frame_to_show_map_idx = r.read_bits(3).map_err(decode_err)? as u8;
        let header_size = r.position().div_ceil(8) as u16;
        return Ok(FrameInfo {
            profile,
            show_existing_frame: true,
            frame_to_show_map_idx,
            show_frame: true,
            uncompressed_header_bytes: header_size as usize,
            header_size_in_bytes: header_size,
            ..Default::default()
        });
    }
    let frame_type = r.read_bits(1).map_err(decode_err)? as u8;
    let show_frame = r.read_flag().map_err(decode_err)?;
    let error_resilient_mode = r.read_flag().map_err(decode_err)?;
    let mut info = FrameInfo {
        profile,
        frame_type,
        show_frame,
        error_resilient_mode,
        // A key frame refreshes every slot; intra-only and inter frames read their own flags.
        refresh_frame_flags: 0xFF,
        frame_parallel_decoding_mode: error_resilient_mode,
        ..Default::default()
    };

    if frame_type == 0 {
        info.intra_only = true;
        // Key frame: frame sync code, colour config, size.
        read_frame_sync_code(&mut r)?;
        (info.bit_depth, info.subsampling_x, info.subsampling_y) = read_color_config(&mut r, profile)?;
        // frame size (6.2.4)
        info.width = r.read_bits(16).map_err(decode_err)? + 1;
        info.height = r.read_bits(16).map_err(decode_err)? + 1;
        let render_size = r.read_flag().map_err(decode_err)?;
        if render_size {
            let _ = r.read_bits(16).map_err(decode_err)?;
            let _ = r.read_bits(16).map_err(decode_err)?;
        }
    } else {
        // Inter frame (6.2.5)
        info.intra_only = if show_frame { false } else { r.read_flag().map_err(decode_err)? };
        info.reset_frame_context = if error_resilient_mode { 0 } else { r.read_bits(2).map_err(decode_err)? as u8 };
        if info.intra_only {
            read_frame_sync_code(&mut r)?;
            // Intra-only colour config (6.2.2, as libvpx and FFmpeg read it): profiles 1-3
            // code it, Profile 0 does not - its format is normatively 8-bit 4:2:0.
            if profile > 0 {
                (info.bit_depth, info.subsampling_x, info.subsampling_y) = read_color_config(&mut r, profile)?;
            } else {
                (info.bit_depth, info.subsampling_x, info.subsampling_y) = (8, true, true);
            }
            info.refresh_frame_flags = r.read_bits(8).map_err(decode_err)? as u8;
            info.width = r.read_bits(16).map_err(decode_err)? + 1;
            info.height = r.read_bits(16).map_err(decode_err)? + 1;
            let render_size = r.read_flag().map_err(decode_err)?;
            if render_size {
                let _ = r.read_bits(16).map_err(decode_err)?;
                let _ = r.read_bits(16).map_err(decode_err)?;
            }
        } else {
            // Inter frames keep the colour config of the last intra frame; the VA-API path is
            // 4:2:0 only, which is what the session was made for.
            info.subsampling_x = true;
            info.subsampling_y = true;
            info.refresh_frame_flags = r.read_bits(8).map_err(decode_err)? as u8;
            for i in 0..3 {
                info.ref_frame_idx[i] = r.read_bits(3).map_err(decode_err)? as u8;
                info.ref_frame_sign_bias[i] = r.read_flag().map_err(decode_err)? as u8;
            }
            let (w, h) = read_frame_size_with_refs(&mut r, session_size)?;
            info.width = w;
            info.height = h;
            let render_size = r.read_flag().map_err(decode_err)?;
            if render_size {
                let _ = r.read_bits(16).map_err(decode_err)?;
                let _ = r.read_bits(16).map_err(decode_err)?;
            }
            info.allow_high_precision_mv = r.read_flag().map_err(decode_err)?;
            let is_switchable = r.read_flag().map_err(decode_err)?;
            info.mcomp_filter_type = if is_switchable {
                4
            } else {
                const LITERAL_TO_TYPE: [u8; 4] = [1, 0, 2, 3];
                LITERAL_TO_TYPE[r.read_bits(2).map_err(decode_err)? as usize]
            };
        }
    }

    if !error_resilient_mode {
        info.refresh_frame_context = r.read_flag().map_err(decode_err)?;
        info.frame_parallel_decoding_mode = r.read_flag().map_err(decode_err)?;
    }
    // The coded index is ignored on key, intra-only and error resilient frames: they use
    // context 0, and the driver loads and saves its probabilities at the index it is given.
    let coded_context_idx = r.read_bits(2).map_err(decode_err)? as u8;
    info.frame_context_idx = if frame_type == 0 || info.intra_only || error_resilient_mode { 0 } else { coded_context_idx };

    // setup_past_independence (7.2): key frames, intra-only frames and error resilient frames
    // start from fresh loop filter deltas and segmentation features. The segmentation
    // probabilities are NOT part of that reset (they persist until a frame updates them),
    // so carry them across.
    if frame_type == 0 || info.intra_only || error_resilient_mode {
        let (seg_tree_probs, seg_pred_probs) = (header.seg_tree_probs, header.seg_pred_probs);
        *header = HeaderState::default();
        header.seg_tree_probs = seg_tree_probs;
        header.seg_pred_probs = seg_pred_probs;
    }

    read_loop_filter(&mut r, &mut header.lf)?;
    info.lf = header.lf;

    let (base_q_idx, delta_q, lossless) = read_quantization(&mut r)?;
    info.base_q_idx = base_q_idx;
    info.delta_q = delta_q;
    info.seg = read_segmentation(&mut r, header)?;
    info.seg.lossless = lossless;

    let (tc, tr) = read_tile_info(&mut r, info.width, info.height)?;
    info.tile_cols_log2 = tc;
    info.tile_rows_log2 = tr;

    info.header_size_in_bytes = r.read_bits(16).map_err(decode_err)? as u16;
    // A frame's compressed header holds at least the partition sizes and the marker: a zero
    // size cannot describe a frame (and VA-API refuses a zero first_partition_size).
    if info.header_size_in_bytes == 0 {
        return Err(decode_err("VP9 frame has no compressed header"));
    }
    info.uncompressed_header_bytes = r.position().div_ceil(8);
    // The compressed header follows the uncompressed one: both must fit in the sample.
    let compressed_end = info.uncompressed_header_bytes.checked_add(usize::from(info.header_size_in_bytes));
    if compressed_end.is_none_or(|end| end > data.len()) {
        return Err(decode_err("VP9 compressed header is truncated"));
    }
    Ok(info)
}

/// Frame sync code (6.2): 0x49 0x83 0x42 starts every key frame and intra-only frame header.
fn read_frame_sync_code(r: &mut BitReader) -> Result<()> {
    let sync = (r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?);
    if sync != (0x49, 0x83, 0x42) {
        return Err(decode_err("invalid VP9 frame sync code"));
    }
    Ok(())
}

/// A reserved bit that must be 0: a set reserved bit is not valid VP9 (6.2).
fn read_reserved_zero(r: &mut BitReader) -> Result<()> {
    if r.read_flag().map_err(decode_err)? {
        return Err(decode_err("invalid VP9 reserved bit"));
    }
    Ok(())
}

/// Colour config (6.2.2): returns (bit depth, subsampling x, subsampling y).
fn read_color_config(r: &mut BitReader, profile: u8) -> Result<(u32, bool, bool)> {
    let bit_depth = if profile >= 2 { if r.read_flag().map_err(decode_err)? { 12 } else { 10 } } else { 8 };
    let color_space = r.read_bits(3).map_err(decode_err)?;
    // Profile 0 and 2 are 4:2:0; profiles 1 and 3 code the subsampling.
    let (mut subsampling_x, mut subsampling_y) = (true, true);
    if color_space == 7 {
        // CS_RGB: color_range is 1, and profiles 1 and 3 carry explicit (zero) subsampling.
        if profile == 1 || profile == 3 {
            subsampling_x = false;
            subsampling_y = false;
            read_reserved_zero(r)?;
        }
    } else {
        let _ = r.read_flag().map_err(decode_err)?; // color_range
        if profile == 1 || profile == 3 {
            subsampling_x = r.read_flag().map_err(decode_err)?;
            subsampling_y = r.read_flag().map_err(decode_err)?;
            read_reserved_zero(r)?;
        }
    }
    Ok((bit_depth, subsampling_x, subsampling_y))
}

/// Loop filter parameters (6.2.8), updating the deltas that persist between frames.
fn read_loop_filter(r: &mut BitReader, lf: &mut LoopFilter) -> Result<()> {
    lf.level = r.read_bits(6).map_err(decode_err)? as u8;
    lf.sharpness = r.read_bits(3).map_err(decode_err)? as u8;
    lf.delta_enabled = r.read_flag().map_err(decode_err)?;
    if lf.delta_enabled && r.read_flag().map_err(decode_err)? {
        for delta in &mut lf.ref_deltas {
            if r.read_flag().map_err(decode_err)? {
                *delta = read_signed(r, 6)? as i8;
            }
        }
        for delta in &mut lf.mode_deltas {
            if r.read_flag().map_err(decode_err)? {
                *delta = read_signed(r, 6)? as i8;
            }
        }
    }
    Ok(())
}

/// Quantization params (6.2.9): returns (base_q_idx, [y_dc, uv_dc, uv_ac] deltas, lossless).
fn read_quantization(r: &mut BitReader) -> Result<(u8, [i8; 3], bool)> {
    let base_q_idx = r.read_bits(8).map_err(decode_err)? as u8;
    let mut delta_q = [0i8; 3];
    for delta in &mut delta_q {
        if r.read_flag().map_err(decode_err)? {
            *delta = read_signed(r, 4)? as i8;
        }
    }
    let lossless = base_q_idx == 0 && delta_q == [0; 3];
    Ok((base_q_idx, delta_q, lossless))
}

/// Segmentation params (6.2.11): the frame's probabilities and the persistent feature data.
fn read_segmentation(r: &mut BitReader, header: &mut HeaderState) -> Result<SegInfo> {
    let mut seg = SegInfo { enabled: r.read_flag().map_err(decode_err)?, ..Default::default() };
    if !seg.enabled {
        return Ok(seg);
    }
    seg.update_map = r.read_flag().map_err(decode_err)?;
    if seg.update_map {
        for p in &mut header.seg_tree_probs {
            *p = read_prob(r)?;
        }
        seg.temporal_update = r.read_flag().map_err(decode_err)?;
        for p in &mut header.seg_pred_probs {
            *p = if seg.temporal_update { read_prob(r)? } else { 255 };
        }
    }
    if r.read_flag().map_err(decode_err)? {
        header.seg.abs_delta = r.read_flag().map_err(decode_err)?;
        for segment in 0..8 {
            for feature in 0..4 {
                let enabled = r.read_flag().map_err(decode_err)?;
                header.seg.enabled[segment][feature] = enabled;
                if enabled {
                    let bits = SEGMENTATION_FEATURE_BITS[feature];
                    let mut value = if bits > 0 { r.read_bits(bits).map_err(decode_err)? as i32 } else { 0 };
                    if SEGMENTATION_FEATURE_SIGNED[feature] && r.read_flag().map_err(decode_err)? {
                        value = -value;
                    }
                    header.seg.data[segment][feature] = value as i16;
                }
            }
        }
    }
    seg.tree_probs = header.seg_tree_probs;
    seg.pred_probs = header.seg_pred_probs;
    seg.features = header.seg;
    Ok(seg)
}

/// Tile info (6.2.13): returns (tile_cols_log2, tile_rows_log2).
fn read_tile_info(r: &mut BitReader, width: u32, height: u32) -> Result<(u8, u8)> {
    let sb64_cols = width.max(1).div_ceil(64);
    let sb64_rows = height.max(1).div_ceil(64);
    let mut min_log2 = 0u8;
    while (64u32 << min_log2) < sb64_cols {
        min_log2 += 1;
    }
    let max_log2 = max_log2_tile_cols(sb64_cols);
    let mut tile_cols_log2 = min_log2;
    while tile_cols_log2 < max_log2 {
        if r.read_flag().map_err(decode_err)? {
            tile_cols_log2 += 1;
        } else {
            break;
        }
    }
    // The row bits are always coded: one bit, and a second when the first is set (6.2.13).
    let mut tile_rows_log2 = u8::from(r.read_flag().map_err(decode_err)?);
    if tile_rows_log2 == 1 {
        tile_rows_log2 += u8::from(r.read_flag().map_err(decode_err)?);
    }
    // Every tile row needs at least one superblock row.
    if (1u32 << tile_rows_log2) > sb64_rows {
        return Err(decode_err("more VP9 tile rows than superblock rows"));
    }
    Ok((tile_cols_log2, tile_rows_log2))
}

/// The largest tile-columns log2 for `sb64_cols` superblock columns: a tile is at least four
/// superblocks wide (6.2.14).
fn max_log2_tile_cols(sb64_cols: u32) -> u8 {
    let mut max_log2 = 1u8;
    while (sb64_cols >> max_log2) >= 4 {
        max_log2 += 1;
    }
    max_log2 - 1
}

/// Frame size with refs (6.2.5): returns (width, height).
///
/// Every stored reference has the session's size (a size change is not taken), so a referenced
/// size is the session's.
fn read_frame_size_with_refs(r: &mut BitReader, session_size: (u32, u32)) -> Result<(u32, u32)> {
    let mut found = false;
    for _ in 0..3 {
        if r.read_flag().map_err(decode_err)? {
            found = true;
            break;
        }
    }
    if found {
        Ok(session_size)
    } else {
        let width = r.read_bits(16).map_err(decode_err)? + 1;
        let height = r.read_bits(16).map_err(decode_err)? + 1;
        Ok((width, height))
    }
}

fn read_prob(r: &mut BitReader) -> Result<u8> {
    Ok(if r.read_flag().map_err(decode_err)? { r.read_bits(8).map_err(decode_err)? as u8 } else { 255 })
}

fn read_signed(r: &mut BitReader, bits: u32) -> Result<i32> {
    let v = r.read_bits(bits).map_err(decode_err)? as i32;
    Ok(if r.read_flag().map_err(decode_err)? { -v } else { v })
}

// Segmentation feature bit sizes and signedness (VP9 spec 6.2.11).
const SEGMENTATION_FEATURE_BITS: [u32; 4] = [8, 6, 2, 0];
const SEGMENTATION_FEATURE_SIGNED: [bool; 4] = [true, true, false, false];

/// The quantizer index a segment decodes with (8.6.1, `get_qindex`).
fn segment_qindex(info: &FrameInfo, segment: usize) -> i32 {
    let features = &info.seg.features;
    let active = |feature: usize| info.seg.enabled && features.enabled[segment][feature];
    if !active(SEG_LVL_ALT_Q) {
        return i32::from(info.base_q_idx);
    }
    let data = i32::from(features.data[segment][SEG_LVL_ALT_Q]);
    let qindex = if features.abs_delta { data } else { i32::from(info.base_q_idx) + data };
    qindex.clamp(0, 255)
}

/// Fill the VA-API segment parameters: quantizer scales, segment flags and loop filter levels
/// (`VASegmentParameterVP9` in `va_dec_vp9.h`).
fn segment_params(info: &FrameInfo, bit_depth: u32) -> [VASegmentParameterVP9; 8] {
    let mut params = [VASegmentParameterVP9::default(); 8];
    // Without segmentation only SegParam[0] carries values; the rest stay zero.
    let count = if info.seg.enabled { 8 } else { 1 };
    let features = &info.seg.features;
    for (segment, param) in params.iter_mut().take(count).enumerate() {
        let active = |feature: usize| info.seg.enabled && features.enabled[segment][feature];

        // Dequantizer values for the segment's qindex, including the frame's deltas.
        let qindex = segment_qindex(info, segment);
        param.luma_dc_quant_scale = dc_q(qindex + i32::from(info.delta_q[0]), bit_depth);
        param.luma_ac_quant_scale = ac_q(qindex, bit_depth);
        param.chroma_dc_quant_scale = dc_q(qindex + i32::from(info.delta_q[1]), bit_depth);
        param.chroma_ac_quant_scale = ac_q(qindex + i32::from(info.delta_q[2]), bit_depth);

        // segment_flags: reference frame indicator (bits 0-2) and skip (bit 3).
        if active(SEG_LVL_REF_FRAME) {
            param.segment_flags |= 1;
            param.segment_flags |= ((features.data[segment][SEG_LVL_REF_FRAME] as u16) & 0x3) << 1;
        }
        if active(SEG_LVL_SKIP) {
            param.segment_flags |= 1 << 3;
        }

        // Loop filter level per segment, reference and mode (8.8.1, lfi->lvl[seg][ref][mode]).
        // Deltas are shifted by nShift: doubled from frame level 32 up, and not applied at all
        // when the frame disables them.
        let mut level = i32::from(info.lf.level);
        if active(SEG_LVL_ALT_LF) {
            let data = i32::from(features.data[segment][SEG_LVL_ALT_LF]);
            level = if features.abs_delta { data } else { level + data };
            level = level.clamp(0, 63);
        }
        // nShift follows the frame's level, not the segment's, as in libvpx.
        let scale = 1i32 << (info.lf.level >> 5);
        for (reference, levels) in param.filter_level.iter_mut().enumerate() {
            for (mode, filter) in levels.iter_mut().enumerate() {
                let mut lvl = level;
                if info.lf.delta_enabled {
                    lvl += i32::from(info.lf.ref_deltas[reference]) * scale;
                    // Intra blocks always use mode type 0 (8.8.4), so only inter references
                    // take the mode delta.
                    if reference != 0 {
                        lvl += i32::from(info.lf.mode_deltas[mode]) * scale;
                    }
                }
                *filter = lvl.clamp(0, 63) as u8;
            }
        }
    }
    params
}

impl<A: Accel> Front<A> {
    /// A front end for samples whose first key frame's uncompressed header declares `profile`,
    /// `size` and `bits`, decoding into `accel`'s surfaces.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, _parameter_sets: &[Vec<u8>]) -> Result<Self> {
        Ok(Self {
            accel,
            profile,
            size,
            bits,
            refs: [ffi::VA_INVALID_SURFACE; 8],
            slot_surfaces: [None; 8],
            header: HeaderState::default(),
            drop_before: None,
            dropped_max: None,
        })
    }

    pub fn set_drop_output_before(&mut self, pts: Option<i64>) {
        self.drop_before = pts;
    }

    pub fn take_dropped_pts(&mut self) -> Option<i64> {
        self.dropped_max.take()
    }

    fn should_read(&mut self, pts: i64) -> bool {
        if self.drop_before.is_some_and(|cut| pts < cut) {
            self.dropped_max = Some(self.dropped_max.map_or(pts, |m| m.max(pts)));
            return false;
        }
        true
    }

    #[cfg(test)]
    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one sample (single frame or VP9 superframe); shown frames come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        for sub in split_superframe(sample)? {
            self.decode_one(sub, pts, &mut frames)?;
        }
        Ok(frames)
    }

    fn decode_one(&mut self, sample: &[u8], pts: i64, frames: &mut Vec<DecodedFrame>) -> Result<()> {
        let info = parse_uncompressed_header(sample, self.size, &mut self.header).map_err(decode_err)?;

        if info.profile != self.profile {
            return Err(unsupported("a profile change"));
        }
        if !info.show_existing_frame && (info.frame_type == 0 || info.intra_only) && info.bit_depth != self.bits {
            return Err(unsupported("a bit depth change"));
        }

        // show_existing_frame: read back the referenced slot's surface directly.
        if info.show_existing_frame {
            let slot = info.frame_to_show_map_idx as usize;
            let Some(surface) = self.slot_surfaces[slot] else {
                return Err(decode_err("show_existing_frame references an empty slot"));
            };
            if self.should_read(pts) {
                let frame = self.accel.read(surface).map_err(decode_err)?;
                frames.push(DecodedFrame { pts, frame, draft: false });
            }
            return Ok(());
        }

        // If the frame size differs from the session's, we cannot decode (surfaces are fixed).
        if info.width != 0 && info.height != 0 && (info.width, info.height) != self.size {
            return Err(unsupported("a picture size change"));
        }

        let target = self.free_surface().ok_or_else(|| decode_err("no free surface"))?;

        // Fill the picture parameters: reference frames map to surfaces by slot.
        let mut pic = VAPictureParameterBufferVP9 {
            frame_width: u16::try_from(self.size.0).map_err(|_| decode_err("width too large"))?,
            frame_height: u16::try_from(self.size.1).map_err(|_| decode_err("height too large"))?,
            reference_frames: [ffi::VA_INVALID_SURFACE; 8],
            pic_fields: pack_vp9_pic_fields(&info),
            filter_level: info.lf.level,
            sharpness_level: info.lf.sharpness,
            log2_tile_rows: info.tile_rows_log2,
            log2_tile_columns: info.tile_cols_log2,
            frame_header_length_in_bytes: u8::try_from(info.uncompressed_header_bytes).map_err(|_| decode_err("header too long"))?,
            first_partition_size: info.header_size_in_bytes,
            mb_segment_tree_probs: info.seg.tree_probs,
            segment_pred_probs: info.seg.pred_probs,
            profile: info.profile,
            bit_depth: u8::try_from(self.bits).map_err(|_| decode_err("bit depth out of range"))?,
            va_reserved: [0; ffi::VA_PADDING_MEDIUM],
        };
        for (slot, &surf) in self.refs.iter().enumerate() {
            pic.reference_frames[slot] = surf;
        }
        if info.frame_type != 0 && !info.intra_only {
            for &idx in &info.ref_frame_idx {
                if self.refs[usize::from(idx) & 7] == ffi::VA_INVALID_SURFACE {
                    return Err(decode_err("missing reference frame"));
                }
            }
        }

        let slice = VASliceParameterBufferVP9 {
            slice_data_size: u32::try_from(sample.len()).map_err(|_| decode_err("slice too large"))?,
            slice_data_offset: 0,
            slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
            seg_param: segment_params(&info, self.bits),
            va_reserved: [0; ffi::VA_PADDING_LOW],
        };

        self.accel.decode_vp9(target, &pic, &[(slice, sample)]).map_err(decode_err)?;

        let refresh_flags = if info.frame_type == 0 { 0xFF } else { info.refresh_frame_flags };
        let target_id = self.accel.surfaces()[target];
        for slot in 0..8 {
            if (refresh_flags >> slot) & 1 != 0 {
                self.refs[slot] = target_id;
                self.slot_surfaces[slot] = Some(target);
            }
        }
        if info.show_frame && self.should_read(pts) {
            let frame = self.accel.read(target).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
        }
        Ok(())
    }

    /// Output every picture still held for reordering (references stay for what follows).
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        Ok(Vec::new())
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        self.refs = [ffi::VA_INVALID_SURFACE; 8];
        self.slot_surfaces = [None; 8];
        self.header = HeaderState::default();
        self.dropped_max = None;
    }

    /// Find a surface index not currently used by any reference slot.
    fn free_surface(&self) -> Option<usize> {
        let used: BTreeSet<usize> = self.slot_surfaces.iter().filter_map(|&s| s).collect();
        (0..self.accel.surfaces().len()).find(|&i| !used.contains(&i))
    }
}

fn split_superframe(sample: &[u8]) -> Result<Vec<&[u8]>> {
    let Some(&last) = sample.last() else {
        return Err(decode_err("empty VP9 sample"));
    };
    if (last & 0xE0) != 0xC0 {
        return Ok(vec![sample]);
    }
    let bytes_per_len = ((last >> 3) & 0x3) as usize + 1;
    let count = (last & 0x7) as usize + 1;
    let index_sz = 2 + count * bytes_per_len;
    let Some(index_start) = sample.len().checked_sub(index_sz) else {
        return Ok(vec![sample]);
    };
    let index = &sample[index_start..];
    if index.first().copied() != Some(last) {
        return Ok(vec![sample]);
    }
    let mut frames = Vec::with_capacity(count);
    let mut off = 0usize;
    for i in 0..count {
        let len_bytes = &index[1 + i * bytes_per_len..1 + (i + 1) * bytes_per_len];
        let mut sz = 0usize;
        for (b_idx, &b) in len_bytes.iter().enumerate() {
            sz |= (b as usize) << (b_idx * 8);
        }
        let end = off.checked_add(sz).ok_or_else(|| decode_err("VP9 superframe size overflow"))?;
        if end > index_start {
            return Err(decode_err("VP9 superframe frame exceeds sample"));
        }
        frames.push(&sample[off..end]);
        off = end;
    }
    if off != index_start {
        return Err(decode_err("VP9 superframe has unindexed payload"));
    }
    Ok(frames)
}

/// Pack VP9 picture parameters into `pic_fields`, low bit first, in the order of
/// `va_dec_vp9.h`'s `VADecPictureParameterBufferVP9` union: subsampling x/y, frame type,
/// show frame, error resilient, intra only, high precision MV, interpolation filter, frame
/// parallel decoding, reset/refresh frame context, context index, segmentation enable /
/// temporal update / update map, the three reference indices and sign biases, lossless.
fn pack_vp9_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.subsampling_x), 1),
        (u32::from(info.subsampling_y), 1),
        (u32::from(info.frame_type), 1),
        (u32::from(info.show_frame), 1),
        (u32::from(info.error_resilient_mode), 1),
        (u32::from(info.intra_only), 1),
        (u32::from(info.allow_high_precision_mv), 1),
        (u32::from(info.mcomp_filter_type), 3),
        (u32::from(info.frame_parallel_decoding_mode), 1),
        (u32::from(info.reset_frame_context), 2),
        (u32::from(info.refresh_frame_context), 1),
        (u32::from(info.frame_context_idx), 2),
        (u32::from(info.seg.enabled), 1),
        (u32::from(info.seg.temporal_update), 1),
        (u32::from(info.seg.update_map), 1),
        (u32::from(info.ref_frame_idx[0]), 3),
        (u32::from(info.ref_frame_sign_bias[0]), 1),
        (u32::from(info.ref_frame_idx[1]), 3),
        (u32::from(info.ref_frame_sign_bias[1]), 1),
        (u32::from(info.ref_frame_idx[2]), 3),
        (u32::from(info.ref_frame_sign_bias[2]), 1),
        (u32::from(info.seg.lossless), 1),
    ])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::tests::Recorder;
    use super::*;

    fn field(value: u32, at: u32, width: u32) -> u32 {
        (value >> at) & ((1 << width) - 1)
    }

    #[test]
    fn vp9_decoder_state_is_send() {
        fn is_send<T: Send>() {}
        is_send::<super::Front<Recorder>>();
    }

    #[test]
    fn the_tile_column_limit_needs_four_superblocks_a_tile() {
        assert_eq!(max_log2_tile_cols(1), 0);
        assert_eq!(max_log2_tile_cols(8), 1, "8 superblocks are at most 2 tiles of 4");
        assert_eq!(max_log2_tile_cols(10), 1);
        assert_eq!(max_log2_tile_cols(16), 2);
        assert_eq!(max_log2_tile_cols(30), 2);
        assert_eq!(max_log2_tile_cols(64), 4);
        // No cap at 64 tiles: a frame 32768 pixels or wider (512 superblocks) reads 7 bits.
        assert_eq!(max_log2_tile_cols(512), 7);
    }

    #[test]
    fn tile_rows_are_always_coded() {
        // One superblock column: no tile-column bits come first.
        let mut none = BitReader::new(&[0b0000_0000]);
        assert_eq!(read_tile_info(&mut none, 64, 64).unwrap().1, 0);
        // Even a one-superblock-row frame codes the first row bit (a zero here).
        let mut one = BitReader::new(&[0b1000_0000]);
        assert_eq!(read_tile_info(&mut one, 64, 128).unwrap().1, 1, "two rows: one bit only");
        let mut two = BitReader::new(&[0b1100_0000]);
        assert_eq!(read_tile_info(&mut two, 64, 256).unwrap().1, 2, "more than two rows: both bits");
        // More tile rows than superblock rows cannot be decoded.
        let mut too_many = BitReader::new(&[0b1100_0000]);
        assert!(read_tile_info(&mut too_many, 64, 64).is_err());
    }

    /// A minimal VP9 key frame sample: profile 0, 8-bit, 320x184, key frame, with a 14-byte
    /// uncompressed header followed by 15 bytes of data.
    pub(crate) fn keyframe_sample() -> Vec<u8> {
        // Bit layout (MSB first):
        // byte 0: marker(2)=10b | profile_lo(1)=0 | profile_hi(1)=0 | show_existing(1)=0
        //         | frame_type(1)=0 | show_frame(1)=0 | error_resilient(1)=0 → 0x80
        // bytes 1-3: frame sync code 0x49, 0x83, 0x42
        // byte 4: color_space(3)=000 | color_range(1)=0 | width-1 bits 0-3 = 0000 → 0x00
        // width-1 = 319 = 0x013F takes bits 36-51 and height-1 = 183 = 0x00B7 bits 52-67:
        // byte 5: width-1 bits 4-11 = 0001 0011 → 0x13
        // byte 6: width-1 bits 12-15 = 1111 | height-1 bits 0-3 = 0000 → 0xF0
        // byte 7: height-1 bits 4-11 = 0000 1011 → 0x0B
        // byte 8: height-1 bits 12-15 = 0111 | render_size(1)=0 | refresh_frame_context(1)=0
        //         | frame_parallel(1)=0 | frame_context_idx bit 0 = 0 → 0x70
        // bits 73-94 (bytes 9-11): frame_context_idx bit 1, loop filter, quantisation and
        // segmentation, all zero. Bit 95 (byte 11's last bit) is the tile row bit, 0
        // (a 320-pixel-wide frame has no tile column bits).
        // bytes 12-13: header_size_in_bytes = 15, ending the 14-byte uncompressed header.
        let mut sample = vec![0x80, 0x49, 0x83, 0x42, 0x00, 0x13, 0xF0, 0x0B, 0x70, 0x00, 0x00, 0x00, 0x00, 0x0F];
        sample.extend_from_slice(&[0xAA; 15]);
        sample
    }

    #[test]
    fn vp9_keyframe_header_is_parsed() {
        let data = keyframe_sample();
        let info = parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).unwrap();
        assert_eq!(info.profile, 0);
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 184);
        assert!(!info.show_existing_frame);
        assert_eq!(info.frame_type, 0); // key frame
        assert!(info.subsampling_x && info.subsampling_y, "profile 0 is 4:2:0");
        // The packed fields follow the libva layout for a parsed key frame.
        let fields = pack_vp9_pic_fields(&info);
        assert_eq!(field(fields, 0, 2), 0b11, "subsampling x and y");
        assert_eq!(field(fields, 2, 1), 0, "frame_type: key frame");
        assert_eq!(field(fields, 5, 1), 1, "intra_only");
        assert_eq!(field(fields, 31, 1), 1, "lossless: base_q_idx 0 with no deltas");
    }

    #[test]
    fn vp9_truncated_compressed_header_is_rejected() {
        let mut data = keyframe_sample();
        // header_size_in_bytes is the last 16 bits of the 14-byte uncompressed header:
        // claim more than the sample holds.
        data[12] = 0xFF;
        data[13] = 0xFF;
        assert!(parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).is_err());
    }

    #[test]
    fn vp9_bad_frame_sync_code_is_rejected() {
        let mut data = keyframe_sample();
        data[1] = 0x48; // 0x49 0x83 0x42 is the only valid sync code
        let err = parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).err().expect("a bad sync code is rejected");
        assert!(err.to_string().contains("sync"), "{err}");
    }

    #[test]
    fn vp9_zero_compressed_header_size_is_rejected() {
        let mut data = keyframe_sample();
        // header_size_in_bytes = 0: no compressed header, which cannot describe a frame.
        data[12] = 0x00;
        data[13] = 0x00;
        let err = parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).err().expect("a zero compressed header size is rejected");
        assert!(err.to_string().contains("compressed header"), "{err}");
    }

    /// An intra-only (non-shown) frame with `width`x`height`, a zero loop filter, lossless
    /// quantization, no segmentation, one tile and a one-byte compressed header.
    fn intra_only_sample(profile: u8, ten_bit: bool, width: u32, height: u32) -> Vec<u8> {
        use filmcraft_bitstream::BitWriter;
        let mut w = BitWriter::new();
        w.write_bits(2, 2); // frame marker
        w.write_bit(false); // profile low bit
        w.write_bit(profile >= 2); // profile high bit (profile 0 or 2)
        w.write_bit(false); // show_existing_frame
        w.write_bit(true); // frame_type = 1 (inter frame)
        w.write_bit(false); // show_frame: not shown, so intra_only follows
        w.write_bit(false); // error_resilient_mode
        w.write_bit(true); // intra_only
        w.write_bits(0, 2); // reset_frame_context
        w.write_bits(0x49_83_42, 24); // frame sync code
        if profile > 0 {
            if profile >= 2 {
                w.write_bit(ten_bit); // ten_or_twelve_bit: 1 is 12-bit
            }
            w.write_bits(0, 3); // color_space
            w.write_bit(false); // color_range
        }
        w.write_bits(0xFF, 8); // refresh_frame_flags
        w.write_bits(width - 1, 16);
        w.write_bits(height - 1, 16);
        w.write_bit(false); // render_size
        w.write_bit(false); // refresh_frame_context
        w.write_bit(false); // frame_parallel_decoding_mode
        w.write_bits(0, 2); // frame_context_idx
        w.write_bits(0, 6); // loop filter level
        w.write_bits(0, 3); // sharpness
        w.write_bit(false); // delta_enabled
        w.write_bits(0, 8); // base_q_idx
        w.write_bit(false); // delta y dc
        w.write_bit(false); // delta uv dc
        w.write_bit(false); // delta uv ac
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // tile rows log2 (one tile column: no column bits)
        w.write_bits(1, 16); // header_size_in_bytes
        let mut sample = w.finish();
        sample.push(0xAA); // the compressed header
        sample
    }

    #[test]
    fn vp9_intra_only_profile_0_has_no_color_config() {
        // 6.2.2 as libvpx and FFmpeg read it: a Profile 0 intra-only header carries no colour
        // config, so refresh_frame_flags and the size follow the sync code directly.
        let data = intra_only_sample(0, false, 320, 184);
        let info = parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).unwrap();
        assert!(info.intra_only);
        assert_eq!((info.width, info.height), (320, 184));
        assert_eq!(info.bit_depth, 8);
        assert!(info.subsampling_x && info.subsampling_y, "Profile 0 is 4:2:0");
    }

    #[test]
    fn vp9_intra_only_profile_2_reads_the_color_config() {
        // Profiles above 0 do code the colour config: the 10-bit flag is read there.
        let data = intra_only_sample(2, false, 320, 184);
        let info = parse_uncompressed_header(&data, (320, 184), &mut HeaderState::default()).unwrap();
        assert_eq!((info.width, info.height), (320, 184));
        assert_eq!(info.bit_depth, 10);
    }

    #[test]
    fn vp9_context_index_is_ignored_on_independent_frames() {
        use filmcraft_bitstream::BitWriter;
        // Every header codes context index 3; only a plain inter frame may use it.
        let parse = |key: bool, intra_only: bool, error_resilient: bool| {
            let mut w = BitWriter::new();
            w.write_bits(2, 2); // frame marker
            w.write_bits(0, 3); // profile 0, not show_existing_frame
            w.write_bit(!key); // frame_type
            w.write_bit(!intra_only); // show_frame: intra_only is coded only when not shown
            w.write_bit(error_resilient);
            if !key {
                if intra_only {
                    w.write_bit(true); // intra_only
                }
                if !error_resilient {
                    w.write_bits(0, 2); // reset_frame_context
                }
            }
            if key || intra_only {
                w.write_bits(0x49_83_42, 24); // frame sync code
            }
            if key {
                w.write_bits(0, 4); // color_space, color_range
            } else {
                w.write_bits(0xFF, 8); // refresh_frame_flags
            }
            if key || intra_only {
                w.write_bits(63, 16); // width - 1
                w.write_bits(63, 16); // height - 1
            } else {
                w.write_bits(0, 12); // reference indices and sign biases
                w.write_bit(true); // size taken from the first reference
            }
            w.write_bit(false); // render_size
            if !key && !intra_only {
                w.write_bits(0b01, 2); // no high precision MV, switchable filter
            }
            if !error_resilient {
                w.write_bits(0b10, 2); // refresh_frame_context, no frame parallel mode
            }
            w.write_bits(3, 2); // frame_context_idx
            w.write_bits(0, 10); // loop filter level, sharpness, delta_enabled
            w.write_bits(0, 11); // base_q_idx and no deltas
            w.write_bits(0, 2); // no segmentation, tile rows log2
            w.write_bits(1, 16); // header_size_in_bytes
            let mut sample = w.finish();
            sample.push(0xAA); // the compressed header
            parse_uncompressed_header(&sample, (64, 64), &mut HeaderState::default()).unwrap().frame_context_idx
        };
        assert_eq!(parse(false, false, false), 3, "inter frame");
        assert_eq!(parse(true, false, false), 0, "key frame");
        assert_eq!(parse(false, true, false), 0, "intra-only frame");
        assert_eq!(parse(false, false, true), 0, "error resilient inter frame");
    }

    #[test]
    fn vp9_colour_config_reserved_bit_must_be_zero() {
        use filmcraft_bitstream::BitWriter;
        // Profiles 1 and 3 code a reserved bit after the subsampling flags (6.2.2), in both
        // the RGB and the YUV colour configurations; a set bit is not valid VP9.
        let colour_config = |reserved: bool, rgb: bool, profile: u8| {
            let mut w = BitWriter::new();
            if profile >= 2 {
                w.write_bit(false); // ten_or_twelve_bit
            }
            w.write_bits(if rgb { 7 } else { 0 }, 3); // color_space
            if rgb {
                if matches!(profile, 1 | 3) {
                    w.write_bit(reserved);
                }
            } else {
                w.write_bit(false); // color_range
                if matches!(profile, 1 | 3) {
                    w.write_bit(true); // subsampling_x
                    w.write_bit(true); // subsampling_y
                    w.write_bit(reserved);
                }
            }
            w.finish()
        };
        for rgb in [false, true] {
            for profile in [1, 3] {
                let bad = colour_config(true, rgb, profile);
                let err = read_color_config(&mut BitReader::new(&bad), profile).expect_err("a set reserved bit is rejected");
                assert!(err.to_string().contains("reserved"), "{err}");
                let good = colour_config(false, rgb, profile);
                assert!(read_color_config(&mut BitReader::new(&good), profile).is_ok(), "profile {profile} rgb {rgb}");
            }
        }
        // Profiles 0 and 2 code no reserved bit here (the next bits are not theirs to reject).
        assert!(read_color_config(&mut BitReader::new(&colour_config(true, false, 0)), 0).is_ok());
        assert!(read_color_config(&mut BitReader::new(&colour_config(true, false, 2)), 2).is_ok());
    }

    #[test]
    fn vp9_profile_3_reserved_bit_must_be_zero() {
        use filmcraft_bitstream::BitWriter;
        // Profile 3 codes a reserved bit after the profile bits (6.2.1).
        let header = |reserved: bool| {
            let mut w = BitWriter::new();
            w.write_bits(2, 2); // frame marker
            w.write_bit(true); // profile low bit
            w.write_bit(true); // profile high bit: profile 3
            w.write_bit(reserved);
            w.write_bit(true); // show_existing_frame
            w.write_bits(3, 3); // frame_to_show_map_idx
            w.finish()
        };
        let err = parse_uncompressed_header(&header(true), (0, 0), &mut HeaderState::default()).err().expect("a set reserved bit is rejected");
        assert!(err.to_string().contains("reserved"), "{err}");
        let info = parse_uncompressed_header(&header(false), (0, 0), &mut HeaderState::default()).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.profile, 3);
    }

    #[test]
    fn vp9_show_existing_frame_is_parsed() {
        // show_existing_frame=1, frame_to_show_map_idx=3
        // byte 0: marker(2)=10b | profile_lo(1)=0 | profile_hi(1)=0 | show_existing(1)=1
        //         | frame_to_show_map_idx(3)=011 → 0b10001011 = 0x8B
        let data: &[u8] = &[0x8B];
        let info = parse_uncompressed_header(data, (0, 0), &mut HeaderState::default()).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.frame_to_show_map_idx, 3);
    }

    #[test]
    fn vp9_pack_bits_packs_low_bit_first() {
        assert_eq!(ffi::pack_bits(&[(1, 1), (2, 2), (3, 3)]), 0b11101);
        assert_eq!(ffi::pack_bits(&[(0, 1), (0, 1), (0, 1)]), 0);
        assert_eq!(ffi::pack_bits(&[(1, 32)]), 1);
        // Zero-width fields are skipped without shifting by 32 bits
        assert_eq!(ffi::pack_bits(&[(1, 1), (0, 0), (1, 1)]), 0b11);
        // ... even right after an exact 32-bit fill
        assert_eq!(ffi::pack_bits(&[(1, 32), (0, 0)]), 1);
        // A field that no longer fits is dropped (no overflow panic)
        assert_eq!(ffi::pack_bits(&[(1, 32), (1, 1)]), 1);
        // An oversized width is dropped instead of overflowing the position
        assert_eq!(ffi::pack_bits(&[(1, 1), (1, u32::MAX)]), 1);
    }

    #[test]
    fn vp9_pack_vp9_pic_fields_follows_the_libva_layout() {
        let info = FrameInfo {
            subsampling_x: true,
            subsampling_y: false,
            frame_type: 1,
            show_frame: true,
            error_resilient_mode: true,
            intra_only: true,
            allow_high_precision_mv: true,
            mcomp_filter_type: 5,
            frame_parallel_decoding_mode: true,
            reset_frame_context: 2,
            refresh_frame_context: true,
            frame_context_idx: 3,
            seg: SegInfo { enabled: true, update_map: true, temporal_update: true, lossless: true, ..Default::default() },
            ref_frame_idx: [5, 6, 7],
            ref_frame_sign_bias: [1, 0, 1],
            ..Default::default()
        };
        let fields = pack_vp9_pic_fields(&info);
        assert_eq!(field(fields, 0, 1), 1, "subsampling_x");
        assert_eq!(field(fields, 1, 1), 0, "subsampling_y");
        assert_eq!(field(fields, 2, 1), 1, "frame_type");
        assert_eq!(field(fields, 3, 1), 1, "show_frame");
        assert_eq!(field(fields, 4, 1), 1, "error_resilient_mode");
        assert_eq!(field(fields, 5, 1), 1, "intra_only");
        assert_eq!(field(fields, 6, 1), 1, "allow_high_precision_mv");
        assert_eq!(field(fields, 7, 3), 5, "mcomp_filter_type");
        assert_eq!(field(fields, 10, 1), 1, "frame_parallel_decoding_mode");
        assert_eq!(field(fields, 11, 2), 2, "reset_frame_context");
        assert_eq!(field(fields, 13, 1), 1, "refresh_frame_context");
        assert_eq!(field(fields, 14, 2), 3, "frame_context_idx");
        assert_eq!(field(fields, 16, 1), 1, "segmentation_enabled");
        assert_eq!(field(fields, 17, 1), 1, "segmentation_temporal_update");
        assert_eq!(field(fields, 18, 1), 1, "segmentation_update_map");
        assert_eq!(field(fields, 19, 3), 5, "last_ref_frame");
        assert_eq!(field(fields, 22, 1), 1, "last_ref_frame_sign_bias");
        assert_eq!(field(fields, 23, 3), 6, "golden_ref_frame");
        assert_eq!(field(fields, 26, 1), 0, "golden_ref_frame_sign_bias");
        assert_eq!(field(fields, 27, 3), 7, "alt_ref_frame");
        assert_eq!(field(fields, 30, 1), 1, "alt_ref_frame_sign_bias");
        assert_eq!(field(fields, 31, 1), 1, "lossless_flag");
    }

    #[test]
    fn vp9_segment_params_carry_the_quantizer_scales() {
        let mut seg = SegInfo { enabled: true, ..Default::default() };
        seg.features.enabled[2][SEG_LVL_ALT_Q] = true;
        seg.features.data[2][SEG_LVL_ALT_Q] = 40;
        let info = FrameInfo { base_q_idx: 100, delta_q: [4, -2, 3], seg, ..Default::default() };
        let params = segment_params(&info, 8);
        assert_eq!(params[2].luma_ac_quant_scale, ac_q(140, 8));
        assert_eq!(params[2].luma_dc_quant_scale, dc_q(144, 8));
        assert_eq!(params[2].chroma_dc_quant_scale, dc_q(138, 8));
        assert_eq!(params[2].chroma_ac_quant_scale, ac_q(143, 8));
        assert_eq!(params[0].luma_ac_quant_scale, ac_q(100, 8), "segment 0 keeps the base qindex");

        // An absolute update replaces the base qindex instead of adjusting it.
        let mut absolute = SegInfo { enabled: true, ..Default::default() };
        absolute.features.abs_delta = true;
        absolute.features.enabled[2][SEG_LVL_ALT_Q] = true;
        absolute.features.data[2][SEG_LVL_ALT_Q] = 70;
        let info = FrameInfo { base_q_idx: 100, delta_q: [0; 3], seg: absolute, ..Default::default() };
        assert_eq!(segment_params(&info, 8)[2].luma_ac_quant_scale, ac_q(70, 8));
    }

    #[test]
    fn vp9_segment_filter_levels_double_deltas_from_32() {
        let lf = LoopFilter { level: 40, sharpness: 0, delta_enabled: true, ref_deltas: [1, 0, -1, -1], mode_deltas: [0, 1] };
        let info = FrameInfo { lf, ..Default::default() };
        let params = segment_params(&info, 8);
        assert_eq!(params[0].filter_level[0][0], 42, "intra: ref delta doubled at level 40");
        assert_eq!(params[0].filter_level[1][0], 40, "last: no ref delta");
        assert_eq!(params[0].filter_level[2][0], 38, "golden: -1 doubled");
        assert_eq!(params[0].filter_level[1][1], 42, "last, mode 1: mode delta doubled");

        let info = FrameInfo { lf: LoopFilter { level: 31, ..lf }, ..Default::default() };
        let params = segment_params(&info, 8);
        assert_eq!(params[0].filter_level[0][0], 32, "below 32 the delta counts once");
        assert_eq!(params[0].filter_level[2][0], 30);

        // The level is clamped to 0..63 before and after the deltas.
        let info = FrameInfo { lf: LoopFilter { level: 63, ..lf }, ..Default::default() };
        assert_eq!(segment_params(&info, 8)[0].filter_level[0][0], 63);
    }

    #[test]
    fn vp9_segment_filter_levels_ignore_deltas_when_disabled() {
        let lf = LoopFilter { level: 40, delta_enabled: false, ..Default::default() };
        let info = FrameInfo { lf, ..Default::default() };
        let params = segment_params(&info, 8);
        assert!(params[0].filter_level.iter().flatten().all(|&lvl| lvl == 40));
    }

    #[test]
    fn vp9_segment_filter_level_applies_the_segment_feature() {
        let mut seg = SegInfo { enabled: true, ..Default::default() };
        seg.features.enabled[1][SEG_LVL_ALT_LF] = true;
        seg.features.data[1][SEG_LVL_ALT_LF] = -3;
        let lf = LoopFilter { level: 20, delta_enabled: false, ..Default::default() };
        let info = FrameInfo { lf, seg, ..Default::default() };
        assert_eq!(segment_params(&info, 8)[1].filter_level[0][0], 17, "20 - 3, no deltas");
    }

    #[test]
    fn vp9_segment_filter_level_shifts_the_deltas_by_the_segment_level() {
        // Despite the test's name, the shift comes from the frame's level, as in libvpx and the
        // software decoder: segment 1's level 40 is past 32, but the frame's 20 is not.
        let mut seg = SegInfo { enabled: true, ..Default::default() };
        seg.features.enabled[1][SEG_LVL_ALT_LF] = true;
        seg.features.data[1][SEG_LVL_ALT_LF] = 20;
        let lf = LoopFilter { level: 20, delta_enabled: true, ref_deltas: [1, 0, -1, -1], mode_deltas: [0, 0], ..Default::default() };
        let params = segment_params(&FrameInfo { lf, seg, ..Default::default() }, 8);
        assert_eq!(params[1].filter_level[0][0], 41, "level 40, intra delta 1 counts once");
        assert_eq!(params[1].filter_level[2][0], 39, "level 40, golden delta -1 counts once");
        assert_eq!(params[0].filter_level[0][0], 21, "segment 0 stays at level 20: delta counts once");
    }

    #[test]
    fn vp9_segment_params_without_segmentation_fill_only_segment_zero() {
        let info = FrameInfo { base_q_idx: 80, ..Default::default() };
        let params = segment_params(&info, 10);
        assert_eq!(params[0].luma_ac_quant_scale, ac_q(80, 10));
        assert_eq!(params[1].luma_ac_quant_scale, 0);
        assert_eq!(params[7].luma_dc_quant_scale, 0);
    }

    #[test]
    fn vp9_split_superframe_short_single_frame_ending_with_marker_is_single_frame() {
        let mut sample = vec![0x82; 20];
        sample[19] = 0xDF;
        let frames = split_superframe(&sample).expect("short single frame should not fail");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], sample.as_slice());
    }

    #[test]
    fn vp9_split_superframe_rejects_unindexed_payload() {
        // 2-frame superframe index (marker 0xC1: 1-byte lengths, 2 frames -> 4-byte index),
        // frame sizes 2 and 2, plus 1 unindexed byte between frame 2 and index.
        let sample = vec![0xAA, 0xAA, 0xBB, 0xBB, 0xCC, 0xC1, 2, 2, 0xC1];
        assert!(split_superframe(&sample).is_err());
    }
}
