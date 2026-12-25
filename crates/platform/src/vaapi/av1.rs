//! The AV1 side of the VA-API decoder: parses AV1 sequence and frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use std::collections::BTreeSet;

use craft_video::av1::decode::SequenceHeader;
use filmcraft_bitstream::BitReader;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VADecPictureParameterBufferAV1, VASliceParameterBufferAV1, VASurfaceID};

/// AV1 reference frame slots (spec 5.9): LAST, GOLDEN, BWDREF, ALTREF2, ALTREF and 3 more.
const NUM_REFS: usize = 8;

/// Reference frames an inter frame names (`REFS_PER_FRAME`, spec 5.9.2): LAST, LAST2, LAST3,
/// GOLDEN, BWDREF, ALTREF2, ALTREF.
const REFS_PER_FRAME: usize = 7;

/// Parsed fields of an AV1 frame header that VA-API needs.
#[derive(Default)]
struct FrameInfo {
    show_existing_frame: bool,
    frame_to_show_map_idx: u32,
    frame_type: u8, // 0=KEY, 1=INTER, 2=INTRA_ONLY, 3=SWITCH
    frame_is_intra: bool,
    show_frame: bool,
    showable_frame: bool,
    error_resilient_mode: bool,
    disable_cdf_update: bool,
    allow_screen_content_tools: bool,
    force_integer_mv: bool,
    allow_intrabc: bool,
    allow_high_precision_mv: bool,
    is_motion_mode_switchable: bool,
    use_ref_frame_mvs: bool,
    disable_frame_end_update_cdf: bool,
    allow_warped_motion: bool,
    interpolation_filter: u8,
    refresh_frame_flags: u8,
    /// The coded picture size from this frame's own header (`frame_size`), not the sequence's
    /// maximum: a frame may override it smaller.
    frame_width: u32,
    frame_height: u32,
    /// Before super-resolution (which is not taken).
    upscaled_width: u32,
    ref_frame_idx: [u8; REFS_PER_FRAME],
    primary_ref_frame: u8,
    order_hint: u32,
    // tile_info
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    /// Number of tile columns / rows actually used (uniform spacing may not reach 2^log2).
    tile_cols: u16,
    tile_rows: u16,
    uniform_tile_spacing: bool,
    width_in_sbs_minus_1: Vec<u16>,
    height_in_sbs_minus_1: Vec<u16>,
    context_update_tile_id: u16,
    tile_size_bytes: u8,
    // quantization_params
    base_q_idx: u8,
    y_dc_delta_q: i8,
    u_dc_delta_q: i8,
    u_ac_delta_q: i8,
    v_dc_delta_q: i8,
    v_ac_delta_q: i8,
    qmatrix_bits: u16,
    using_qmatrix: bool,
    // delta_q / delta_lf
    delta_q_present: bool,
    delta_q_res: u32,
    delta_lf_present: bool,
    delta_lf_res: u32,
    delta_lf_multi: bool,
    // segmentation_params
    seg_enabled: bool,
    seg_update_map: bool,
    seg_temporal_update: bool,
    seg_update_data: bool,
    seg_feature_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    seg_feature_data: [[i32; SEG_LVL_MAX]; MAX_SEGMENTS],
    // loop_filter_params
    filter_level: [u8; 2],
    filter_level_u: u8,
    filter_level_v: u8,
    sharpness: u8,
    lf_delta_enabled: bool,
    lf_delta_update: bool,
    ref_deltas: [i8; TOTAL_REFS_PER_FRAME],
    mode_deltas: [i8; 2],
    // read_tx_mode / frame_reference_mode / skip_mode_params
    tx_mode: u8,
    reference_select: bool,
    reduced_tx_set: bool,
    skip_mode_present: bool,
    // cdef_params
    cdef_damping_minus_3: u8,
    cdef_bits: u8,
    cdef_y_strengths: [u8; 8],
    cdef_uv_strengths: [u8; 8],
    // lr_params
    lr_type: [u8; 3],
    lr_unit_shift: u8,
    lr_uv_shift: u8,
    // global_motion_params
    gm_type: [u8; 8],
    gm_params: [[i32; 6]; 8],
    /// Bytes of the uncompressed header: where an OBU_FRAME's tile data starts.
    header_bytes: usize,
    /// The cross-frame header state this frame leaves behind. The caller saves it into the
    /// slots the frame refreshes once the frame has been decoded.
    header_state: HeaderState,
}

/// AV1 spec constants the header parser needs.
const KEY_FRAME: u8 = 0;
const INTRA_ONLY_FRAME: u8 = 2;
const SWITCH_FRAME: u8 = 3;
const SELECT_SCREEN_CONTENT_TOOLS: u32 = 2;
const SELECT_INTEGER_MV: u32 = 2;
const PRIMARY_REF_NONE: u32 = 7;
const MAX_SEGMENTS: usize = 8;
/// AV1 segmentation features (SEG_LVL_ALT_Q, the four loop-filter alternates, REF_FRAME,
/// SKIP and GLOBALMV).
const SEG_LVL_MAX: usize = 8;
const SEGMENTATION_FEATURE_BITS: [u32; SEG_LVL_MAX] = [8, 6, 6, 6, 6, 3, 0, 0];
const SEGMENTATION_FEATURE_SIGNED: [bool; SEG_LVL_MAX] = [true, true, true, true, true, false, false, false];
const SEGMENTATION_FEATURE_MAX: [i32; SEG_LVL_MAX] = [255, 63, 63, 63, 63, 7, 0, 0];
const TOTAL_REFS_PER_FRAME: usize = 8;
const MAX_TILE_WIDTH: u32 = 4096;
const MAX_TILE_AREA: u32 = 4096 * 2304;
const MAX_TILE_COLS: u8 = 64;
const MAX_TILE_ROWS: u8 = 64;
const GM_ABS_ALPHA_BITS: u32 = 12;
const GM_ALPHA_PREC_BITS: u32 = 15;
const GM_ABS_TRANS_ONLY_BITS: u32 = 9;
const GM_TRANS_ONLY_PREC_BITS: u32 = 3;
const GM_ABS_TRANS_BITS: u32 = 12;
const GM_TRANS_PREC_BITS: u32 = 6;
const WARPEDMODEL_PREC_BITS: u32 = 16;
const IDENTITY: u8 = 0;
const TRANSLATION: u8 = 1;
const ROTZOOM: u8 = 2;
const AFFINE: u8 = 3;
const RESTORE_NONE: u8 = 0;
const RESTORE_WIENER: u8 = 1;
const RESTORE_SGRPROJ: u8 = 2;
const RESTORE_SWITCHABLE: u8 = 3;

/// Cross-frame header state the AV1 syntax carries: segmentation, loop-filter deltas and global
/// motion parameters persist until updated, per reference slot.
#[derive(Clone)]
struct HeaderState {
    seg_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    seg_data: [[i32; SEG_LVL_MAX]; MAX_SEGMENTS],
    ref_deltas: [i8; TOTAL_REFS_PER_FRAME],
    mode_deltas: [i8; 2],
    prev_gm: [[i32; 6]; TOTAL_REFS_PER_FRAME],
}

impl Default for HeaderState {
    fn default() -> Self {
        Self {
            seg_enabled: [[false; SEG_LVL_MAX]; MAX_SEGMENTS],
            seg_data: [[0; SEG_LVL_MAX]; MAX_SEGMENTS],
            ref_deltas: [1, 0, 0, 0, -1, 0, -1, -1],
            mode_deltas: [0, 0],
            prev_gm: default_gm_params(),
        }
    }
}

/// The header state an inter frame starts from: the saved state of its primary reference slot,
/// or the defaults when that slot has none.
fn header_state_for(slots: &[Option<HeaderState>; NUM_REFS], ref_frame_idx: &[u8; REFS_PER_FRAME], primary_ref_frame: u8) -> HeaderState {
    let slot = ref_frame_idx.get(usize::from(primary_ref_frame)).copied().unwrap_or(0) as usize;
    slots.get(slot).and_then(Option::as_ref).cloned().unwrap_or_default()
}

/// `default_warp_params`: identity (the diagonal is one in WARPEDMODEL_PREC_BITS fixed point).
fn default_gm_params() -> [[i32; 6]; TOTAL_REFS_PER_FRAME] {
    let mut g = [[0i32; 6]; TOTAL_REFS_PER_FRAME];
    for p in &mut g {
        p[2] = 1 << WARPEDMODEL_PREC_BITS;
        p[5] = 1 << WARPEDMODEL_PREC_BITS;
    }
    g
}

fn f(r: &mut BitReader, n: u32) -> Result<u32> {
    r.read_bits(n).map_err(decode_err)
}

fn flag(r: &mut BitReader) -> Result<bool> {
    r.read_flag().map_err(decode_err)
}

/// `su(n)`: an n-bit literal with AV1's sign convention.
fn su(r: &mut BitReader, n: u32) -> Result<i32> {
    let v = f(r, n)? as i64;
    let sign = 1i64 << (n - 1);
    Ok(if v & sign != 0 { (v - 2 * sign) as i32 } else { v as i32 })
}

/// `ns(n)`: a value in `0..n` (n > 1) coded non-symmetrically.
fn ns(r: &mut BitReader, n: u32) -> Result<u32> {
    if n <= 1 {
        return Ok(0);
    }
    let w = 32 - n.leading_zeros();
    let m = (1u32 << w) - n;
    let v = f(r, w - 1)?;
    if v < m {
        return Ok(v);
    }
    let extra = u32::from(flag(r)?);
    Ok((v << 1) - m + extra)
}

fn tile_log2(blk: u32, target: u32) -> u8 {
    let mut k = 0u8;
    while (u64::from(blk) << k) < u64::from(target) {
        k += 1;
    }
    k
}

/// `get_relative_dist( a, b )` with the sequence's order-hint width.
fn relative_dist(seq: &SequenceHeader, a: u32, b: u32) -> i32 {
    if !seq.enable_order_hint {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1i32 << (seq.order_hint_bits - 1);
    (diff & (m - 1)) - (diff & m)
}

fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 == 1 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

/// `decode_subexp( numSyms )` (the global motion parameter coding).
fn decode_subexp(r: &mut BitReader, num_syms: i32) -> Result<i32> {
    let (mut i, mut mk) = (0u32, 0i32);
    const K: u32 = 3;
    loop {
        let b2 = if i > 0 { K + i - 1 } else { K };
        let a = 1i32 << b2;
        if num_syms <= mk + 3 * a {
            return Ok(ns(r, (num_syms - mk) as u32)? as i32 + mk);
        }
        if flag(r)? {
            i += 1;
            mk += a;
        } else {
            return Ok(f(r, b2)? as i32 + mk);
        }
    }
}

fn decode_unsigned_subexp_with_ref(r: &mut BitReader, mx: i32, rr: i32) -> Result<i32> {
    let v = decode_subexp(r, mx)?;
    Ok(if (rr << 1) <= mx { inverse_recenter(rr, v) } else { mx - 1 - inverse_recenter(mx - 1 - rr, v) })
}

fn decode_signed_subexp_with_ref(r: &mut BitReader, low: i32, high: i32, rr: i32) -> Result<i32> {
    Ok(decode_unsigned_subexp_with_ref(r, high - low, rr - low)? + low)
}

/// Parse an AV1 frame header OBU (spec 5.9.2). Returns the fields VA-API needs.
/// `temporal_id` / `spatial_id` come from the OBU extension header and select the buffer removal
/// times to skip; `slots` is the per-reference-slot cross-frame header state (segmentation,
/// loop filter, global motion), read only: the state this frame leaves behind comes back in
/// [`FrameInfo::header_state`] for the caller to save once the frame is decoded.
/// `ref_order_hint` holds the order hints of the eight reference slots.
/// An error-resilient frame signals every slot's hint explicitly: those values replace the stored
/// ones here, before short ref signaling and skip mode derive this frame's references from them.
fn parse_frame_header(
    data: &[u8],
    seq: &SequenceHeader,
    temporal_id: u8,
    spatial_id: u8,
    slots: &[Option<HeaderState>; NUM_REFS],
    ref_order_hint: &mut [u32; NUM_REFS],
) -> Result<FrameInfo> {
    let mut r = BitReader::new(data);
    let mut info = FrameInfo { primary_ref_frame: PRIMARY_REF_NONE as u8, tile_size_bytes: 1, ..FrameInfo::default() };
    let id_len = if seq.frame_id_numbers_present { seq.additional_frame_id_length_minus_1 + seq.delta_frame_id_length_minus_2 + 3 } else { 0 };

    if seq.reduced_still_picture_header {
        info.frame_type = KEY_FRAME;
        info.frame_is_intra = true;
        info.show_frame = true;
        info.showable_frame = false;
    } else {
        info.show_existing_frame = flag(&mut r)?;
        if info.show_existing_frame {
            info.frame_to_show_map_idx = f(&mut r, 3)?;
            if seq.decoder_model_info_present && !seq.equal_picture_interval {
                f(&mut r, seq.frame_presentation_time_length_minus_1 + 1)?;
            }
            if seq.frame_id_numbers_present {
                f(&mut r, id_len)?;
            }
            return Ok(info);
        }
        info.frame_type = f(&mut r, 2)? as u8;
        info.frame_is_intra = info.frame_type == KEY_FRAME || info.frame_type == INTRA_ONLY_FRAME;
        info.show_frame = flag(&mut r)?;
        if info.show_frame && seq.decoder_model_info_present && !seq.equal_picture_interval {
            f(&mut r, seq.frame_presentation_time_length_minus_1 + 1)?;
        }
        info.showable_frame = if info.show_frame { info.frame_type != KEY_FRAME } else { flag(&mut r)? };
    }
    info.error_resilient_mode = if info.frame_type == SWITCH_FRAME || (info.frame_type == KEY_FRAME && info.show_frame) { true } else { flag(&mut r)? };
    info.disable_cdf_update = flag(&mut r)?;
    info.allow_screen_content_tools =
        if seq.seq_force_screen_content_tools == SELECT_SCREEN_CONTENT_TOOLS { flag(&mut r)? } else { seq.seq_force_screen_content_tools != 0 };
    if info.allow_screen_content_tools {
        info.force_integer_mv = if seq.seq_force_integer_mv == SELECT_INTEGER_MV { flag(&mut r)? } else { seq.seq_force_integer_mv != 0 };
    }
    if info.frame_is_intra {
        info.force_integer_mv = true;
    }
    if seq.frame_id_numbers_present {
        f(&mut r, id_len)?;
    }

    let frame_size_override_flag = if info.frame_type == SWITCH_FRAME {
        true
    } else if seq.reduced_still_picture_header {
        false
    } else {
        flag(&mut r)?
    };
    info.order_hint = if seq.enable_order_hint { f(&mut r, seq.order_hint_bits)? } else { 0 };
    if !(info.frame_is_intra || info.error_resilient_mode) {
        info.primary_ref_frame = f(&mut r, 3)? as u8;
    }
    if seq.decoder_model_info_present && flag(&mut r)? {
        for op in 0..=seq.operating_points_cnt_minus_1 {
            if seq.decoder_model_present_for_this_op[op] {
                let idc = seq.operating_point_idc[op];
                let in_t = (idc >> u32::from(temporal_id)) & 1;
                let in_s = (idc >> (u32::from(spatial_id) + 8)) & 1;
                if idc == 0 || (in_t == 1 && in_s == 1) {
                    f(&mut r, seq.buffer_removal_time_length_minus_1 + 1)?;
                }
            }
        }
    }
    info.refresh_frame_flags = if info.frame_type == SWITCH_FRAME || (info.frame_type == KEY_FRAME && info.show_frame) { 0xff } else { f(&mut r, 8)? as u8 };
    // ref_order_hint[ ] of an error-resilient frame: these explicitly signalled hints are the
    // stored order hints from here on (short signaling below and skip mode read them).
    if (!info.frame_is_intra || info.refresh_frame_flags != 0xff) && info.error_resilient_mode && seq.enable_order_hint {
        for slot in 0..NUM_REFS {
            ref_order_hint[slot] = f(&mut r, seq.order_hint_bits)?;
        }
    }

    read_frame_size_and_refs(&mut r, seq, frame_size_override_flag, &mut info, ref_order_hint)?;
    info.disable_frame_end_update_cdf = if seq.reduced_still_picture_header || info.disable_cdf_update { true } else { flag(&mut r)? };
    // The header state this frame starts from: its primary reference's slot, or fresh defaults.
    let mut state = if info.primary_ref_frame == PRIMARY_REF_NONE as u8 {
        HeaderState::default()
    } else {
        header_state_for(slots, &info.ref_frame_idx, info.primary_ref_frame)
    };

    let mi_cols = 2 * ((info.frame_width + 7) >> 3);
    let mi_rows = 2 * ((info.frame_height + 7) >> 3);
    tile_info(&mut r, seq, mi_cols, mi_rows, &mut info)?;
    let mut info = parse_frame_tail(&mut r, seq, &mut state, &mut info, ref_order_hint)?;
    info.header_state = state;
    Ok(info)
}

/// frame_size( ) / frame_size_with_refs( ), then render_size( ) and the motion-vector flags.
fn read_frame_size_and_refs(
    r: &mut BitReader,
    seq: &SequenceHeader,
    frame_size_override_flag: bool,
    info: &mut FrameInfo,
    ref_order_hint: &[u32; NUM_REFS],
) -> Result<()> {
    if info.frame_is_intra {
        let (w, h, uw) = frame_size(r, seq, frame_size_override_flag)?;
        info.frame_width = w;
        info.frame_height = h;
        info.upscaled_width = uw;
        render_size(r)?;
        if info.allow_screen_content_tools && uw == w {
            info.allow_intrabc = flag(r)?;
        }
    } else {
        // ref_frame_idx[ ] (7), or the two indices short signaling derives them from.
        let mut short = false;
        if seq.enable_order_hint {
            short = flag(r)?;
            if short {
                let last = f(r, 3)? as usize;
                let gold = f(r, 3)? as usize;
                set_frame_refs(seq, &mut info.ref_frame_idx, ref_order_hint, info.order_hint, last, gold);
            }
        }
        for i in 0..REFS_PER_FRAME {
            if !short {
                info.ref_frame_idx[i] = f(r, 3)? as u8;
            }
            if seq.frame_id_numbers_present {
                f(r, seq.delta_frame_id_length_minus_2 + 2)?;
            }
        }
        let mut found = false;
        if frame_size_override_flag && !info.error_resilient_mode {
            // frame_size_with_refs( ): a reference's size or an explicit one. Every decoded
            // reference is at the session size, so a copied size is the session size.
            for _ in 0..REFS_PER_FRAME {
                if flag(r)? {
                    found = true;
                    break;
                }
            }
        }
        if found {
            superres_params(r, seq)?;
            info.frame_width = seq.max_frame_width;
            info.frame_height = seq.max_frame_height;
            info.upscaled_width = seq.max_frame_width;
        } else {
            let (w, h, uw) = frame_size(r, seq, frame_size_override_flag)?;
            info.frame_width = w;
            info.frame_height = h;
            info.upscaled_width = uw;
            render_size(r)?;
        }
        info.allow_high_precision_mv = if info.force_integer_mv { false } else { flag(r)? };
        if flag(r)? {
            info.interpolation_filter = 4; // SWITCHABLE
        } else {
            info.interpolation_filter = f(r, 2)? as u8;
        }
        info.is_motion_mode_switchable = flag(r)?;
        info.use_ref_frame_mvs = if info.error_resilient_mode || !seq.enable_ref_frame_mvs { false } else { flag(r)? };
    }
    Ok(())
}

/// The rest of the header after the tile info: quantization, segmentation, delta q / lf, loop
/// filter, CDEF, restoration, transform / reference / skip modes and global motion.
fn parse_frame_tail(
    r: &mut BitReader,
    seq: &SequenceHeader,
    state: &mut HeaderState,
    info: &mut FrameInfo,
    ref_order_hint: &[u32; NUM_REFS],
) -> Result<FrameInfo> {
    // quantization_params( )
    info.base_q_idx = f(r, 8)? as u8;
    info.y_dc_delta_q = read_delta_q(r)? as i8;
    if seq.color.num_planes > 1 {
        let diff_uv = if seq.color.separate_uv_delta_q { flag(r)? } else { false };
        info.u_dc_delta_q = read_delta_q(r)? as i8;
        info.u_ac_delta_q = read_delta_q(r)? as i8;
        if diff_uv {
            info.v_dc_delta_q = read_delta_q(r)? as i8;
            info.v_ac_delta_q = read_delta_q(r)? as i8;
        } else {
            info.v_dc_delta_q = info.u_dc_delta_q;
            info.v_ac_delta_q = info.u_ac_delta_q;
        }
    }
    info.using_qmatrix = flag(r)?;
    let (mut qm_y, mut qm_u, mut qm_v) = (0u32, 0u32, 0u32);
    if info.using_qmatrix {
        qm_y = f(r, 4)?;
        qm_u = f(r, 4)?;
        qm_v = if seq.color.separate_uv_delta_q { f(r, 4)? } else { qm_u };
    }
    info.qmatrix_bits = ffi::pack_bits(&[(u32::from(info.using_qmatrix), 1), (qm_y, 4), (qm_u, 4), (qm_v, 4)]) as u16;

    read_segmentation(r, state, info)?;

    // delta_q_params( ) and delta_lf_params( )
    if info.base_q_idx > 0 {
        info.delta_q_present = flag(r)?;
    }
    if info.delta_q_present {
        info.delta_q_res = f(r, 2)?;
    }
    if info.delta_q_present {
        if !info.allow_intrabc {
            info.delta_lf_present = flag(r)?;
        }
        if info.delta_lf_present {
            info.delta_lf_res = f(r, 2)?;
            info.delta_lf_multi = flag(r)?;
        }
    }

    // CodedLossless (spec 5.9.2): every segment's qindex, after its alternate quantizer is
    // applied and clamped, is zero, and every delta is zero.
    let coded_lossless = coded_lossless(info);

    read_loop_filter(r, seq, state, info, coded_lossless)?;
    read_cdef(r, seq, info, coded_lossless)?;
    read_restoration(r, seq, info, coded_lossless)?;

    // read_tx_mode( )
    info.tx_mode = if coded_lossless {
        0 // ONLY_4X4
    } else if flag(r)? {
        2 // TX_MODE_SELECT
    } else {
        1 // TX_MODE_LARGEST
    };
    info.reference_select = if info.frame_is_intra { false } else { flag(r)? };
    read_skip_mode(r, seq, info, ref_order_hint)?;
    info.allow_warped_motion = if info.frame_is_intra || info.error_resilient_mode || !seq.enable_warped_motion { false } else { flag(r)? };
    info.reduced_tx_set = flag(r)?;
    global_motion_params(r, seq, state, info)?;
    if seq.film_grain_params_present {
        // The frame grain syntax depends on the references' grain state, which the front does not
        // keep; such sequences are declined.
        return Err(unsupported("AV1 film grain"));
    }
    info.header_bytes = r.position().div_ceil(8);
    Ok(std::mem::take(info))
}

/// segmentation_params( ): the segment map flags and feature data (carried across frames).
fn read_segmentation(r: &mut BitReader, state: &mut HeaderState, info: &mut FrameInfo) -> Result<()> {
    info.seg_enabled = flag(r)?;
    if info.seg_enabled {
        if info.primary_ref_frame == PRIMARY_REF_NONE as u8 {
            info.seg_update_map = true;
            info.seg_temporal_update = false;
            info.seg_update_data = true;
            read_segmentation_data(r, state, true)?;
        } else {
            info.seg_update_map = flag(r)?;
            if info.seg_update_map {
                info.seg_temporal_update = flag(r)?;
            }
            info.seg_update_data = flag(r)?;
            if info.seg_update_data {
                read_segmentation_data(r, state, true)?;
            }
        }
    } else {
        state.seg_enabled = [[false; SEG_LVL_MAX]; MAX_SEGMENTS];
        state.seg_data = [[0; SEG_LVL_MAX]; MAX_SEGMENTS];
    }
    info.seg_feature_enabled = state.seg_enabled;
    info.seg_feature_data = state.seg_data;
    Ok(())
}

/// loop_filter_params( ).
fn read_loop_filter(r: &mut BitReader, seq: &SequenceHeader, state: &mut HeaderState, info: &mut FrameInfo, coded_lossless: bool) -> Result<()> {
    if coded_lossless || info.allow_intrabc {
        state.ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        state.mode_deltas = [0, 0];
        info.lf_delta_enabled = true;
    } else {
        info.filter_level[0] = f(r, 6)? as u8;
        info.filter_level[1] = f(r, 6)? as u8;
        if seq.color.num_planes > 1 && (info.filter_level[0] != 0 || info.filter_level[1] != 0) {
            info.filter_level_u = f(r, 6)? as u8;
            info.filter_level_v = f(r, 6)? as u8;
        }
        info.sharpness = f(r, 3)? as u8;
        info.lf_delta_enabled = flag(r)?;
        if info.lf_delta_enabled {
            info.lf_delta_update = flag(r)?;
            if info.lf_delta_update {
                for i in 0..TOTAL_REFS_PER_FRAME {
                    if flag(r)? {
                        state.ref_deltas[i] = su(r, 7)? as i8;
                    }
                }
                for i in 0..2 {
                    if flag(r)? {
                        state.mode_deltas[i] = su(r, 7)? as i8;
                    }
                }
            }
        }
    }
    info.ref_deltas = state.ref_deltas;
    info.mode_deltas = state.mode_deltas;
    Ok(())
}

/// cdef_params( ).
fn read_cdef(r: &mut BitReader, seq: &SequenceHeader, info: &mut FrameInfo, coded_lossless: bool) -> Result<()> {
    if coded_lossless || info.allow_intrabc || !seq.enable_cdef {
        info.cdef_damping_minus_3 = 3;
        return Ok(());
    }
    info.cdef_damping_minus_3 = f(r, 2)? as u8;
    info.cdef_bits = f(r, 2)? as u8;
    for i in 0..(1usize << info.cdef_bits) {
        // The ABI packs the coded 2-bit secondary strength beside the primary one
        // (`va_dec_av1.h`); the spec's 3 -> 4 remap is re-applied by the filter.
        let pri = f(r, 4)? as u8;
        let sec = f(r, 2)? as u8;
        info.cdef_y_strengths[i] = (pri << 2) | sec;
        if seq.color.num_planes > 1 {
            let pri = f(r, 4)? as u8;
            let sec = f(r, 2)? as u8;
            info.cdef_uv_strengths[i] = (pri << 2) | sec;
        }
    }
    Ok(())
}

/// lr_params( ).
fn read_restoration(r: &mut BitReader, seq: &SequenceHeader, info: &mut FrameInfo, coded_lossless: bool) -> Result<()> {
    let all_lossless = coded_lossless && info.frame_width == info.upscaled_width;
    if all_lossless || info.allow_intrabc || !seq.enable_restoration {
        info.lr_type = [RESTORE_NONE; 3];
        return Ok(());
    }
    const REMAP: [u8; 4] = [RESTORE_NONE, RESTORE_SWITCHABLE, RESTORE_WIENER, RESTORE_SGRPROJ];
    let mut uses_chroma = false;
    for i in 0..seq.color.num_planes {
        let t = REMAP[f(r, 2)? as usize];
        info.lr_type[i] = t;
        if t != RESTORE_NONE && i > 0 {
            uses_chroma = true;
        }
    }
    if info.lr_type.iter().any(|&t| t != RESTORE_NONE) {
        if seq.use_128x128_superblock {
            info.lr_unit_shift = f(r, 1)? as u8 + 1;
        } else {
            info.lr_unit_shift = f(r, 1)? as u8;
            if info.lr_unit_shift != 0 {
                info.lr_unit_shift += f(r, 1)? as u8;
            }
        }
        if seq.color.subsampling_x == 1 && seq.color.subsampling_y == 1 && uses_chroma {
            info.lr_uv_shift = f(r, 1)? as u8;
        }
    }
    Ok(())
}

/// skip_mode_params( ).
fn read_skip_mode(r: &mut BitReader, seq: &SequenceHeader, info: &mut FrameInfo, ref_order_hint: &[u32; NUM_REFS]) -> Result<()> {
    let mut skip_allowed = false;
    if !(info.frame_is_intra || !info.reference_select || !seq.enable_order_hint) {
        let mut fwd = -1i32;
        let mut bwd = -1i32;
        let (mut fwd_hint, mut bwd_hint) = (0u32, 0u32);
        for i in 0..REFS_PER_FRAME {
            let ref_hint = ref_order_hint[info.ref_frame_idx[i] as usize];
            if relative_dist(seq, ref_hint, info.order_hint) < 0 {
                if fwd < 0 || relative_dist(seq, ref_hint, fwd_hint) > 0 {
                    fwd = i as i32;
                    fwd_hint = ref_hint;
                }
            } else if relative_dist(seq, ref_hint, info.order_hint) > 0 && (bwd < 0 || relative_dist(seq, ref_hint, bwd_hint) < 0) {
                bwd = i as i32;
                bwd_hint = ref_hint;
            }
        }
        if fwd >= 0 {
            if bwd >= 0 {
                skip_allowed = true;
            } else {
                let mut second = -1i32;
                let mut second_hint = 0u32;
                for i in 0..REFS_PER_FRAME {
                    let ref_hint = ref_order_hint[info.ref_frame_idx[i] as usize];
                    if relative_dist(seq, ref_hint, info.order_hint) < 0
                        && (second < 0 || relative_dist(seq, ref_hint, second_hint) > 0)
                        && ref_hint != fwd_hint
                    {
                        second = i as i32;
                        second_hint = ref_hint;
                    }
                }
                skip_allowed = second >= 0;
            }
        }
    }
    if skip_allowed {
        info.skip_mode_present = flag(r)?;
    }
    Ok(())
}

/// CodedLossless (spec 5.9.2): every segment's qindex is zero after its alternate quantizer is
/// applied and clamped, and every quantizer delta is zero.
fn coded_lossless(info: &FrameInfo) -> bool {
    let deltas_zero = info.y_dc_delta_q == 0 && info.u_dc_delta_q == 0 && info.u_ac_delta_q == 0 && info.v_dc_delta_q == 0 && info.v_ac_delta_q == 0;
    deltas_zero && (0..MAX_SEGMENTS).all(|s| segment_qindex(info, s) == 0)
}

/// `get_qindex( true, segment )`: the segment's qindex with its alternate quantizer applied and
/// clamped (spec 5.9.2).
fn segment_qindex(info: &FrameInfo, segment: usize) -> i32 {
    if info.seg_enabled && info.seg_feature_enabled[segment][0] {
        (i32::from(info.base_q_idx) + info.seg_feature_data[segment][0]).clamp(0, 255)
    } else {
        i32::from(info.base_q_idx)
    }
}

/// quantization_params( )'s `read_delta_q( )`.
fn read_delta_q(r: &mut BitReader) -> Result<i32> {
    if flag(r)? { su(r, 7) } else { Ok(0) }
}

/// The update_data part of segmentation_params( ).
fn read_segmentation_data(r: &mut BitReader, state: &mut HeaderState, update: bool) -> Result<()> {
    if !update {
        return Ok(());
    }
    for i in 0..MAX_SEGMENTS {
        for j in 0..SEG_LVL_MAX {
            let enabled = flag(r)?;
            state.seg_enabled[i][j] = enabled;
            let mut v = 0;
            if enabled {
                let bits = SEGMENTATION_FEATURE_BITS[j];
                let limit = SEGMENTATION_FEATURE_MAX[j];
                v = if SEGMENTATION_FEATURE_SIGNED[j] { su(r, 1 + bits)?.clamp(-limit, limit) } else { (f(r, bits)? as i32).clamp(0, limit) };
            }
            state.seg_data[i][j] = v;
        }
    }
    Ok(())
}

/// frame_size( ): the (coded width, coded height, upscaled width). Super-resolution is not taken.
fn frame_size(r: &mut BitReader, seq: &SequenceHeader, override_flag: bool) -> Result<(u32, u32, u32)> {
    let width = if override_flag { f(r, seq.frame_width_bits)? + 1 } else { seq.max_frame_width };
    let height = if override_flag { f(r, seq.frame_height_bits)? + 1 } else { seq.max_frame_height };
    superres_params(r, seq)?;
    Ok((width, height, width))
}

/// superres_params( ): a super-resolved picture is coded narrower than it is displayed.
fn superres_params(r: &mut BitReader, seq: &SequenceHeader) -> Result<()> {
    if seq.enable_superres && flag(r)? {
        return Err(unsupported("AV1 super-resolution"));
    }
    Ok(())
}

/// render_size( ): the intended display size (the container's aspect describes presentation).
fn render_size(r: &mut BitReader) -> Result<()> {
    if flag(r)? {
        f(r, 16)?;
        f(r, 16)?;
    }
    Ok(())
}

/// tile_info( ): tile columns and rows, and the per-tile superblock spans.
fn tile_info(r: &mut BitReader, seq: &SequenceHeader, mi_cols: u32, mi_rows: u32, info: &mut FrameInfo) -> Result<()> {
    let sb128 = seq.use_128x128_superblock;
    let (sb_cols, sb_rows, sb_shift) = if sb128 { ((mi_cols + 31) >> 5, (mi_rows + 31) >> 5, 5) } else { ((mi_cols + 15) >> 4, (mi_rows + 15) >> 4, 4) };
    let sb_size = sb_shift + 2;
    let max_tile_width_sb = MAX_TILE_WIDTH >> sb_size;
    let mut max_tile_area_sb = MAX_TILE_AREA >> (2 * sb_size);
    let min_log2_tile_cols = tile_log2(max_tile_width_sb, sb_cols);
    let max_log2_tile_cols = tile_log2(1, sb_cols.min(u32::from(MAX_TILE_COLS)));
    let max_log2_tile_rows = tile_log2(1, sb_rows.min(u32::from(MAX_TILE_ROWS)));
    let min_log2_tiles = min_log2_tile_cols.max(tile_log2(max_tile_area_sb, sb_rows.saturating_mul(sb_cols)));

    info.uniform_tile_spacing = flag(r)?;
    if info.uniform_tile_spacing {
        info.tile_cols_log2 = min_log2_tile_cols;
        while info.tile_cols_log2 < max_log2_tile_cols {
            if flag(r)? {
                info.tile_cols_log2 += 1;
            } else {
                break;
            }
        }
        let tile_width_sb = (sb_cols + (1 << info.tile_cols_log2) - 1) >> info.tile_cols_log2;
        info.tile_cols = sb_cols.div_ceil(tile_width_sb.max(1)) as u16;
        let min_log2_tile_rows = min_log2_tiles.saturating_sub(info.tile_cols_log2);
        info.tile_rows_log2 = min_log2_tile_rows;
        while info.tile_rows_log2 < max_log2_tile_rows {
            if flag(r)? {
                info.tile_rows_log2 += 1;
            } else {
                break;
            }
        }
        let tile_height_sb = (sb_rows + (1 << info.tile_rows_log2) - 1) >> info.tile_rows_log2;
        info.tile_rows = sb_rows.div_ceil(tile_height_sb.max(1)) as u16;
    } else {
        let mut widest = 0u32;
        let mut start = 0u32;
        while start < sb_cols {
            if info.width_in_sbs_minus_1.len() >= usize::from(MAX_TILE_COLS) {
                return Err(decode_err("AV1 tile columns exceed the maximum"));
            }
            let max_width = (sb_cols - start).min(max_tile_width_sb).max(1);
            let size = ns(r, max_width)? + 1;
            widest = widest.max(size);
            info.width_in_sbs_minus_1.push((size - 1) as u16);
            start += size;
        }
        let cols = info.width_in_sbs_minus_1.len() as u32;
        info.tile_cols_log2 = tile_log2(1, cols);
        max_tile_area_sb = if min_log2_tiles > 0 { sb_rows.saturating_mul(sb_cols) >> (min_log2_tiles + 1) } else { sb_rows.saturating_mul(sb_cols) };
        let max_tile_height_sb = (max_tile_area_sb / widest.max(1)).max(1);
        let mut start = 0u32;
        while start < sb_rows {
            if info.height_in_sbs_minus_1.len() >= usize::from(MAX_TILE_ROWS) {
                return Err(decode_err("AV1 tile rows exceed the maximum"));
            }
            let max_height = (sb_rows - start).min(max_tile_height_sb).max(1);
            let size = ns(r, max_height)? + 1;
            info.height_in_sbs_minus_1.push((size - 1) as u16);
            start += size;
        }
        let rows = info.height_in_sbs_minus_1.len() as u32;
        info.tile_rows_log2 = tile_log2(1, rows);
        info.tile_cols = info.width_in_sbs_minus_1.len() as u16;
        info.tile_rows = info.height_in_sbs_minus_1.len() as u16;
    }
    if info.tile_cols_log2 > 0 || info.tile_rows_log2 > 0 {
        info.context_update_tile_id = f(r, u32::from(info.tile_rows_log2 + info.tile_cols_log2))? as u16;
        info.tile_size_bytes = f(r, 2)? as u8 + 1;
    }
    let tiles = u32::from(info.tile_cols) * u32::from(info.tile_rows);
    if u32::from(info.context_update_tile_id) >= tiles {
        return Err(decode_err("AV1 context_update_tile_id is out of range"));
    }
    Ok(())
}

/// global_motion_params( ): consumes the coded motion models and keeps them for later frames.
fn global_motion_params(r: &mut BitReader, _seq: &SequenceHeader, state: &mut HeaderState, info: &mut FrameInfo) -> Result<()> {
    let prev = state.prev_gm;
    for rf in 1..TOTAL_REFS_PER_FRAME {
        info.gm_type[rf] = IDENTITY;
        info.gm_params[rf] = default_gm_params()[rf];
    }
    if info.frame_is_intra {
        return Ok(());
    }
    for rf in 1..TOTAL_REFS_PER_FRAME {
        let typ = if flag(r)? {
            if flag(r)? {
                ROTZOOM
            } else if flag(r)? {
                TRANSLATION
            } else {
                AFFINE
            }
        } else {
            IDENTITY
        };
        info.gm_type[rf] = typ;
        if typ >= ROTZOOM {
            read_global_param(r, info, &prev, rf, 2)?;
            read_global_param(r, info, &prev, rf, 3)?;
            if typ == AFFINE {
                read_global_param(r, info, &prev, rf, 4)?;
                read_global_param(r, info, &prev, rf, 5)?;
            } else {
                info.gm_params[rf][4] = -info.gm_params[rf][3];
                info.gm_params[rf][5] = info.gm_params[rf][2];
            }
        }
        if typ >= TRANSLATION {
            read_global_param(r, info, &prev, rf, 0)?;
            read_global_param(r, info, &prev, rf, 1)?;
        }
    }
    state.prev_gm = info.gm_params;
    Ok(())
}

fn read_global_param(r: &mut BitReader, info: &mut FrameInfo, prev: &[[i32; 6]; TOTAL_REFS_PER_FRAME], rf: usize, idx: usize) -> Result<()> {
    let typ = info.gm_type[rf];
    let (mut abs_bits, mut prec_bits) = (GM_ABS_ALPHA_BITS, GM_ALPHA_PREC_BITS);
    if idx < 2 {
        if typ == TRANSLATION {
            let hp = u32::from(!info.allow_high_precision_mv);
            abs_bits = GM_ABS_TRANS_ONLY_BITS - hp;
            prec_bits = GM_TRANS_ONLY_PREC_BITS - hp;
        } else {
            abs_bits = GM_ABS_TRANS_BITS;
            prec_bits = GM_TRANS_PREC_BITS;
        }
    }
    let prec_diff = WARPEDMODEL_PREC_BITS - prec_bits;
    let round = if idx % 3 == 2 { 1i32 << WARPEDMODEL_PREC_BITS } else { 0 };
    let sub = if idx % 3 == 2 { 1i32 << prec_bits } else { 0 };
    let mx = 1i32 << abs_bits;
    let rr = (prev[rf][idx] >> prec_diff) - sub;
    let v = decode_signed_subexp_with_ref(r, -mx, mx + 1, rr)?;
    info.gm_params[rf][idx] = (v << prec_diff) + round;
    Ok(())
}

/// The reference with the highest output order after the current picture (`find_latest_backward`).
fn find_latest_backward(used: &[bool; NUM_REFS], shifted: &[i32; NUM_REFS], cur: i32) -> Option<usize> {
    let mut pick: Option<usize> = None;
    for i in 0..NUM_REFS {
        if used[i] || shifted[i] < cur {
            continue;
        }
        if pick.is_none_or(|p| shifted[i] >= shifted[p]) {
            pick = Some(i);
        }
    }
    pick
}

/// The reference with the lowest output order after the current picture (`find_earliest_backward`).
fn find_earliest_backward(used: &[bool; NUM_REFS], shifted: &[i32; NUM_REFS], cur: i32) -> Option<usize> {
    let mut pick: Option<usize> = None;
    for i in 0..NUM_REFS {
        if used[i] || shifted[i] < cur {
            continue;
        }
        if pick.is_none_or(|p| shifted[i] < shifted[p]) {
            pick = Some(i);
        }
    }
    pick
}

/// The reference with the highest output order before the current picture (`find_latest_forward`).
fn find_latest_forward(used: &[bool; NUM_REFS], shifted: &[i32; NUM_REFS], cur: i32) -> Option<usize> {
    let mut pick: Option<usize> = None;
    for i in 0..NUM_REFS {
        if used[i] || shifted[i] >= cur {
            continue;
        }
        if pick.is_none_or(|p| shifted[i] >= shifted[p]) {
            pick = Some(i);
        }
    }
    pick
}

/// set_frame_refs( ) (spec 7.8): derive ref_frame_idx from the two indices short signaling carries.
fn set_frame_refs(seq: &SequenceHeader, ref_frame_idx: &mut [u8; REFS_PER_FRAME], ref_order_hint: &[u32; NUM_REFS], order_hint: u32, last: usize, gold: usize) {
    let cur = 1i32 << (seq.order_hint_bits - 1);
    let shifted: [i32; NUM_REFS] = std::array::from_fn(|i| cur + relative_dist(seq, ref_order_hint[i], order_hint));
    let mut idx = [-1i32; REFS_PER_FRAME];
    let mut used = [false; NUM_REFS];
    idx[0] = last as i32; // LAST_FRAME
    idx[3] = gold as i32; // GOLDEN_FRAME
    used[last] = true;
    used[gold] = true;

    // ALTREF: the latest backward reference; BWDREF and ALTREF2 the closest ones.
    if let Some(i) = find_latest_backward(&used, &shifted, cur) {
        idx[6] = i as i32; // ALTREF_FRAME
        used[i] = true;
    }
    for slot in [4usize, 5] {
        // BWDREF_FRAME, ALTREF2_FRAME
        if let Some(i) = find_earliest_backward(&used, &shifted, cur) {
            idx[slot] = i as i32;
            used[i] = true;
        }
    }
    // The remaining references, in Ref_Frame_List order (LAST2, LAST3, BWDREF, ALTREF2,
    // ALTREF), take forward references in anti-chronological order.
    for slot in [1usize, 2, 4, 5, 6] {
        if idx[slot] < 0
            && let Some(i) = find_latest_forward(&used, &shifted, cur)
        {
            idx[slot] = i as i32;
            used[i] = true;
        }
    }
    // Whatever is still unset takes the reference with the smallest output order.
    let earliest = (0..NUM_REFS).min_by_key(|&i| shifted[i]).unwrap_or(0);
    for (slot, v) in idx.iter().enumerate() {
        ref_frame_idx[slot] = if *v < 0 { earliest as u8 } else { *v as u8 };
    }
}

/// AV1 front end of a stateless hardware decoder.
///
/// Parses each temporal unit's sequence header (profile, size, bit depth) and frame header
/// (reference slots, tile groups, show_existing_frame), fills the VA-API picture / slice buffers
/// and hands them to an [`Accel`]. What the hardware path does not take is an error, so the
/// hybrid decoder replays the run in software: resolution changes, damaged packets.
pub(crate) struct Front<A: Accel> {
    accel: A,
    /// AV1 profile (0..=2) from the sequence header.
    profile: u8,
    /// Coded size (luma samples) and bit depth the surfaces were made for.
    size: (u32, u32),
    bits: u32,
    seq: Option<SequenceHeader>,
    /// Reference slot -> surface index mapping (8 slots, VA_INVALID_SURFACE = empty).
    refs: [VASurfaceID; NUM_REFS],
    /// The last decoded frame's surface per slot (for show_existing_frame and DPB management).
    slot_surfaces: [Option<usize>; NUM_REFS],
    slot_is_key: [bool; NUM_REFS],
    /// Order hints of the reference slots (skip mode and short ref signaling).
    ref_order_hint: [u32; NUM_REFS],
    /// Cross-frame header state per reference slot (segmentation, loop filter, global motion).
    header: [Option<HeaderState>; NUM_REFS],
    /// The pts of the picture held in each reference slot (what a flush outputs it with).
    slot_pts: [i64; NUM_REFS],
    /// Whether the slot holds a showable picture that has not been shown yet: a flush outputs it.
    slot_pending: [bool; NUM_REFS],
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

/// Parse an AV1 sequence header OBU using the shared `craft-video` parser.
fn parse_sequence_header(data: &[u8]) -> Result<SequenceHeader> {
    SequenceHeader::parse(data).map_err(decode_err)
}

/// One OBU of an AV1 sample, its payload borrowed from the sample.
struct Obu<'a> {
    ty: u8,
    temporal_id: u8,
    spatial_id: u8,
    payload: &'a [u8],
}

/// Split an AV1 sample into OBUs. The payloads borrow `data`.
fn split_obus(data: &[u8]) -> Result<Vec<Obu<'_>>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let h = data[pos];
        let obu_type = (h >> 3) & 0xf;
        let ext = h & 4 != 0;
        let has_size = h & 2 != 0;
        let mut p = pos + 1;
        let (mut temporal_id, mut spatial_id) = (0u8, 0u8);
        if ext {
            let e = data.get(p).ok_or_else(|| decode_err("truncated OBU extension header"))?;
            temporal_id = (e >> 5) & 0x7;
            spatial_id = (e >> 3) & 0x3;
            p += 1;
        }
        let rest = data.get(p..).ok_or_else(|| decode_err("truncated OBU header"))?;
        let size = if has_size {
            let (v, n) = leb128_u64(rest)?;
            p = p.checked_add(n).ok_or_else(|| decode_err("OBU offset overflow"))?;
            usize::try_from(v).map_err(|_| decode_err("OBU size overflow"))?
        } else {
            rest.len()
        };
        let end = p.checked_add(size).ok_or_else(|| decode_err("OBU size overflow"))?;
        let payload = data.get(p..end).ok_or_else(|| decode_err("truncated OBU payload"))?;
        out.push(Obu { ty: obu_type, temporal_id, spatial_id, payload });
        pos = end;
    }
    Ok(out)
}

fn leb128_u64(data: &[u8]) -> Result<(u64, usize)> {
    let mut v: u64 = 0;
    let mut shift: u32 = 0;
    for (i, &b) in data.iter().enumerate().take(8) {
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok((v, i + 1));
        }
        shift += 7;
    }
    Err(decode_err("leb128 too long"))
}

impl<A: Accel> Front<A> {
    /// A front end for samples whose sequence header declares `profile`, `size` and `bits`,
    /// decoding into `accel`'s surfaces. The configuration OBUs must carry a sequence header
    /// matching them.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, parameter_sets: &[Vec<u8>]) -> Result<Self> {
        let seq = Self::config_sequence_header(profile, size, bits, parameter_sets)?;
        Ok(Self {
            accel,
            profile,
            size,
            bits,
            seq: Some(seq),
            refs: [ffi::VA_INVALID_SURFACE; NUM_REFS],
            slot_surfaces: [None; NUM_REFS],
            slot_is_key: [false; NUM_REFS],
            ref_order_hint: [0; NUM_REFS],
            header: std::array::from_fn(|_| None),
            slot_pts: [0; NUM_REFS],
            slot_pending: [false; NUM_REFS],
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

    /// The sequence header of the configuration OBUs, when this front end can decode the stream
    /// it opens: the profile, bit depth and size must match, and film grain is declined (the
    /// frame grain syntax needs state the front does not keep). Callable before a session
    /// exists, so a stream that is turned down costs no VA session.
    pub fn config_sequence_header(profile: u8, size: (u32, u32), bits: u32, parameter_sets: &[Vec<u8>]) -> Result<SequenceHeader> {
        for ps in parameter_sets {
            let obus = split_obus(ps)?;
            let Some(obu) = obus.iter().find(|o| o.ty == 1) else { continue };
            let s = parse_sequence_header(obu.payload)?;
            if s.profile != profile || u32::from(s.color.bit_depth) != bits || (s.max_frame_width, s.max_frame_height) != size {
                return Err(unsupported("AV1 sequence header format change"));
            }
            if s.film_grain_params_present {
                return Err(unsupported("AV1 film grain"));
            }
            return Ok(s);
        }
        Err(decode_err("the AV1 configuration has no sequence header"))
    }

    /// Decode one temporal unit; frames with `show_frame` come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let obus = split_obus(sample)?;
        let mut frames = Vec::new();
        let mut saw_frame = false;
        let mut i = 0;
        while i < obus.len() {
            match obus[i].ty {
                // A sequence header applies from here on (a mid-unit update changes the layout
                // the following frames are read with).
                1 => {
                    let s = parse_sequence_header(obus[i].payload)?;
                    if s.profile != self.profile
                        || u32::from(s.color.bit_depth) != self.bits
                        || (s.max_frame_width, s.max_frame_height) != self.size
                        || s.film_grain_params_present
                    {
                        return Err(unsupported("AV1 sequence header format change"));
                    }
                    self.seq = Some(s);
                    i += 1;
                }
                3 | 6 => {
                    saw_frame = true;
                    // A frame header cannot be read without the sequence header that defines its layout.
                    let Some(seq_info) = self.seq.clone() else {
                        return Err(unsupported("AV1 without a sequence header"));
                    };
                    let frame_obu = &obus[i];
                    let hints_before = self.ref_order_hint;
                    let frame_info =
                        parse_frame_header(frame_obu.payload, &seq_info, frame_obu.temporal_id, frame_obu.spatial_id, &self.header, &mut self.ref_order_hint)?;
                    self.invalidate_mismatched_slots(&hints_before);
                    if frame_info.show_existing_frame {
                        self.decode_frame(&seq_info, frame_info, &[], pts, &mut frames)?;
                        i += 1;
                        continue;
                    }
                    // This frame's tile groups: its OBU_FRAME payload itself, then any
                    // OBU_TILE_GROUPs up to the next frame, sequence header or temporal delimiter.
                    let mut tile_obus: Vec<(u8, &[u8])> = Vec::new();
                    if frame_obu.ty == 6 {
                        tile_obus.push((6, frame_obu.payload));
                    }
                    let mut next = i + 1;
                    while next < obus.len() && !matches!(obus[next].ty, 1 | 2 | 3 | 6) {
                        if obus[next].ty == 4 {
                            tile_obus.push((4, obus[next].payload));
                        }
                        next += 1;
                    }
                    self.decode_frame(&seq_info, frame_info, &tile_obus, pts, &mut frames)?;
                    i = next;
                }
                4 => return Err(decode_err("AV1 tile group without a frame header")),
                _ => i += 1,
            }
        }
        if !saw_frame {
            return Err(decode_err("no frame header OBU in sample"));
        }
        Ok(frames)
    }

    /// Decode one frame of a temporal unit against `seq_info` (the sequence header in force at
    /// the frame's OBU): a `show_existing_frame` reads its slot back, any other frame is handed
    /// to the hardware with its tile groups and refreshes its reference slots. Shown frames are
    /// appended to `frames`.
    fn decode_frame(
        &mut self,
        seq_info: &SequenceHeader,
        frame_info: FrameInfo,
        tile_obus: &[(u8, &[u8])],
        pts: i64,
        frames: &mut Vec<DecodedFrame>,
    ) -> Result<()> {
        // show_existing_frame: read back the referenced slot's surface directly.
        if frame_info.show_existing_frame {
            let slot = frame_info.frame_to_show_map_idx as usize;
            let Some(surface) = self.slot_surfaces[slot] else {
                return Err(decode_err("show_existing_frame references an empty slot"));
            };
            if self.should_read(pts) {
                let frame = self.accel.read(surface).map_err(decode_err)?;
                frames.push(DecodedFrame { pts, frame, draft: false });
            }
            // This picture is shown now: a flush must not output it again (it may sit in
            // several slots at once).
            for s in 0..NUM_REFS {
                if self.slot_surfaces[s] == Some(surface) {
                    self.slot_pending[s] = false;
                }
            }
            if self.slot_is_key[slot] {
                self.refs = [self.refs[slot]; NUM_REFS];
                self.slot_surfaces = [Some(surface); NUM_REFS];
                self.slot_is_key = [true; NUM_REFS];
                self.ref_order_hint = [self.ref_order_hint[slot]; NUM_REFS];
                self.slot_pts = [self.slot_pts[slot]; NUM_REFS];
                self.slot_pending = [false; NUM_REFS];
                // The reference loading process restores the shown frame's state and the
                // update process saves it into every slot.
                let state = self.header[slot].clone();
                self.header = std::array::from_fn(|_| state.clone());
            }
            return Ok(());
        }

        // The frame's own header may override the sequence's maximum smaller; the session was
        // made for `self.size`, so a different coded size has to go to software.
        if (frame_info.frame_width, frame_info.frame_height) != self.size {
            return Err(unsupported("a picture size change"));
        }

        // Every named reference must already hold a decoded picture; a hole means the
        // hardware cannot reconstruct this frame, so the stream goes back to software.
        if !frame_info.frame_is_intra {
            for &slot in &frame_info.ref_frame_idx {
                if self.refs[usize::from(slot)] == ffi::VA_INVALID_SURFACE {
                    return Err(decode_err("AV1 references a frame that has not been decoded"));
                }
            }
        }

        let target = self.free_surface().ok_or_else(|| decode_err("no free surface"))?;
        let target_id = self.accel.surfaces()[target];

        let bit_depth_idx = match self.bits {
            8 => 0,
            10 => 1,
            12 => 2,
            _ => return Err(decode_err("unsupported AV1 bit depth")),
        };
        let mut pic = VADecPictureParameterBufferAV1 {
            profile: self.profile,
            order_hint_bits_minus_1: seq_info.order_hint_bits.saturating_sub(1) as u8,
            bit_depth_idx,
            matrix_coefficients: seq_info.color.matrix_coefficients,
            seq_info_fields: pack_av1_seq_fields(Some(seq_info)),
            current_frame: target_id,
            current_display_picture: target_id,
            frame_width_minus1: u16::try_from(frame_info.frame_width.saturating_sub(1)).map_err(|_| decode_err("width too large"))?,
            frame_height_minus1: u16::try_from(frame_info.frame_height.saturating_sub(1)).map_err(|_| decode_err("height too large"))?,
            ref_frame_map: self.refs,
            ref_frame_idx: frame_info.ref_frame_idx,
            primary_ref_frame: frame_info.primary_ref_frame,
            order_hint: frame_info.order_hint as u8,
            tile_cols: frame_info.tile_cols.min(u16::from(u8::MAX)) as u8,
            tile_rows: frame_info.tile_rows.min(u16::from(u8::MAX)) as u8,
            context_update_tile_id: frame_info.context_update_tile_id,
            pic_info_fields: pack_av1_pic_fields(&frame_info),
            superres_scale_denominator: 8,
            interp_filter: frame_info.interpolation_filter,
            filter_level: frame_info.filter_level,
            filter_level_u: frame_info.filter_level_u,
            filter_level_v: frame_info.filter_level_v,
            loop_filter_info_fields: pack_av1_loop_filter_fields(&frame_info),
            ref_deltas: frame_info.ref_deltas,
            mode_deltas: frame_info.mode_deltas,
            base_qindex: frame_info.base_q_idx,
            y_dc_delta_q: frame_info.y_dc_delta_q,
            u_dc_delta_q: frame_info.u_dc_delta_q,
            u_ac_delta_q: frame_info.u_ac_delta_q,
            v_dc_delta_q: frame_info.v_dc_delta_q,
            v_ac_delta_q: frame_info.v_ac_delta_q,
            qmatrix_fields: frame_info.qmatrix_bits,
            mode_control_fields: pack_av1_mode_control(&frame_info),
            cdef_damping_minus_3: frame_info.cdef_damping_minus_3,
            cdef_bits: frame_info.cdef_bits,
            cdef_y_strengths: frame_info.cdef_y_strengths,
            cdef_uv_strengths: frame_info.cdef_uv_strengths,
            loop_restoration_fields: pack_av1_loop_restoration(&frame_info),
            seg_info: pack_av1_seg_info(&frame_info),
            wm: pack_av1_wm(&frame_info),
            ..VADecPictureParameterBufferAV1::default()
        };
        let cols = frame_info.width_in_sbs_minus_1.len().min(pic.width_in_sbs_minus_1.len());
        pic.width_in_sbs_minus_1[..cols].copy_from_slice(&frame_info.width_in_sbs_minus_1[..cols]);
        let rows = frame_info.height_in_sbs_minus_1.len().min(pic.height_in_sbs_minus_1.len());
        pic.height_in_sbs_minus_1[..rows].copy_from_slice(&frame_info.height_in_sbs_minus_1[..rows]);

        // Build per-tile slice parameters from this frame's tile group / frame OBUs.
        if tile_obus.is_empty() {
            return Err(decode_err("no tile group OBU in sample"));
        }
        let num_tiles = frame_info.tile_cols.saturating_mul(frame_info.tile_rows).max(1);
        let tile_bits = u32::from(frame_info.tile_cols_log2) + u32::from(frame_info.tile_rows_log2);
        let mut slices = Vec::new();
        for &(obu_type, payload) in tile_obus {
            // OBU_FRAME carries the frame header before its tile group; OBU_TILE_GROUP is the
            // tile group alone.
            let (tg_data, base) = if obu_type == 4 {
                (payload, 0usize)
            } else {
                (payload.get(frame_info.header_bytes..).ok_or_else(|| decode_err("AV1 frame shorter than its header"))?, frame_info.header_bytes)
            };
            for mut s in parse_tile_group_slices(tg_data, num_tiles, frame_info.tile_cols, tile_bits, frame_info.tile_size_bytes)? {
                // The slice buffer holds this tile only, so the driver copies each tile once
                // instead of the whole OBU per tile: slice_data_offset is then zero.
                let start = base.checked_add(s.slice_data_offset as usize).ok_or_else(|| decode_err("AV1 tile offset overflow"))?;
                let end = start.checked_add(s.slice_data_size as usize).ok_or_else(|| decode_err("AV1 tile size overflow"))?;
                let tile = payload.get(start..end).ok_or_else(|| decode_err("AV1 tile data out of bounds"))?;
                s.slice_data_offset = 0;
                slices.push((s, tile));
            }
        }

        self.accel.decode_av1(target, &pic, &slices).map_err(decode_err)?;

        // Every reference slot this frame refreshes keeps the frame's resulting header state;
        // saved only now, so a frame that failed above leaves the slots as they were.
        for slot in 0..NUM_REFS {
            if frame_info.refresh_frame_flags & (1 << slot) != 0 {
                self.header[slot] = Some(frame_info.header_state.clone());
            }
        }

        // Update reference slots based on refresh_frame_flags.
        // A hidden showable picture waits in its slots for a later show_existing_frame; a shown
        // one was already output, and a hidden non-showable one (an alt-ref) never is.
        let pending = !frame_info.show_frame && frame_info.showable_frame;
        for slot in 0..8 {
            if frame_info.refresh_frame_flags & (1 << slot) != 0 {
                self.refs[slot] = self.accel.surfaces()[target];
                self.slot_surfaces[slot] = Some(target);
                self.slot_is_key[slot] = frame_info.frame_type == 0;
                self.ref_order_hint[slot] = frame_info.order_hint;
                self.slot_pts[slot] = pts;
                self.slot_pending[slot] = pending;
            }
        }

        // Output frames with show_frame=1 (hidden key frames stay as references only).
        if frame_info.show_frame && self.should_read(pts) {
            let frame = self.accel.read(target).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
        }

        Ok(())
    }

    /// An error-resilient frame signals every slot's order hint; a slot whose stored hint
    /// differs (a lost frame) no longer holds the picture the stream means, so it is emptied and
    /// a frame that references it falls back to software.
    fn invalidate_mismatched_slots(&mut self, before: &[u32; NUM_REFS]) {
        for slot in 0..NUM_REFS {
            if before[slot] != self.ref_order_hint[slot] {
                self.refs[slot] = ffi::VA_INVALID_SURFACE;
                self.slot_surfaces[slot] = None;
                self.slot_is_key[slot] = false;
                self.slot_pending[slot] = false;
                self.header[slot] = None;
            }
        }
    }

    /// Output every showable picture still held for a later show_existing_frame, in display
    /// order; references stay for what follows.
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        // One entry per surface: a picture may sit in several reference slots.
        let mut held: Vec<(u32, usize, i64)> = Vec::new();
        for slot in 0..NUM_REFS {
            if !self.slot_pending[slot] {
                continue;
            }
            let Some(surface) = self.slot_surfaces[slot] else { continue };
            if held.iter().any(|&(_, s, _)| s == surface) {
                continue;
            }
            held.push((self.ref_order_hint[slot], surface, self.slot_pts[slot]));
        }
        // Order hints are modulo the sequence's width; relative_dist orders one display window.
        if let Some(seq) = &self.seq {
            let pivot = held.first().map_or(0, |&(hint, ..)| hint);
            held.sort_by_key(|&(hint, ..)| relative_dist(seq, hint, pivot));
        }
        let mut frames = Vec::with_capacity(held.len());
        for (_, surface, pts) in held {
            if self.should_read(pts) {
                let frame = self.accel.read(surface).map_err(decode_err)?;
                frames.push(DecodedFrame { pts, frame, draft: false });
            }
        }
        self.slot_pending = [false; NUM_REFS];
        Ok(frames)
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        self.refs = [ffi::VA_INVALID_SURFACE; NUM_REFS];
        self.slot_surfaces = [None; NUM_REFS];
        self.slot_is_key = [false; NUM_REFS];
        self.ref_order_hint = [0; NUM_REFS];
        self.slot_pts = [0; NUM_REFS];
        self.slot_pending = [false; NUM_REFS];
        // The next run starts at a key frame, whose setup_past_independence resets these anyway.
        self.header = std::array::from_fn(|_| None);
        self.dropped_max = None;
    }

    /// Find a surface index not currently used by any reference slot.
    fn free_surface(&self) -> Option<usize> {
        let used: BTreeSet<usize> = self.slot_surfaces.iter().filter_map(|&s| s).collect();
        (0..self.accel.surfaces().len()).find(|&i| !used.contains(&i))
    }
}

/// Parse `OBU_TILE_GROUP` tile boundaries (`tile_start_and_end_present_flag`, `tg_start`, `tg_end`,
/// byte alignment, and per-tile `tile_size_minus_1`) into `VASliceParameterBufferAV1` records.
/// `tg_start` / `tg_end` are `tile_bits` wide: `TileColsLog2 + TileRowsLog2` (spec 5.11.1).
fn parse_tile_group_slices(data: &[u8], num_tiles: u16, tile_cols: u16, tile_bits: u32, tile_size_bytes: u8) -> Result<Vec<VASliceParameterBufferAV1>> {
    if data.is_empty() || num_tiles == 0 || tile_cols == 0 {
        return Err(decode_err("empty AV1 tile group"));
    }
    let mut r = BitReader::new(data);
    let mut tg_start = 0u16;
    let mut tg_end = num_tiles - 1;
    if num_tiles > 1 {
        let tile_start_and_end_present = r.read_flag().map_err(decode_err)?;
        if tile_start_and_end_present {
            tg_start = r.read_bits(tile_bits).map_err(decode_err)? as u16;
            tg_end = r.read_bits(tile_bits).map_err(decode_err)? as u16;
            if tg_start > tg_end || tg_end >= num_tiles {
                return Err(decode_err("AV1 tile group range out of bounds"));
            }
        }
    }
    // byte_alignment(): advance to next byte boundary
    let bit_pos = r.position();
    let rem = bit_pos % 8;
    if rem != 0 {
        let _ = r.read_bits((8 - rem) as u32).map_err(decode_err)?;
    }
    let mut offset = r.position() / 8;
    let count = usize::from(tg_end - tg_start + 1);
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let tile_num = tg_start + idx as u16;
        let is_last = idx + 1 == count;
        let tile_size = if is_last {
            data.len().checked_sub(offset).ok_or_else(|| decode_err("AV1 tile offset out of bounds"))?
        } else {
            // tile_size_minus_1 is TileSizeBytes long, little-endian (spec `le( )`).
            let len = usize::from(tile_size_bytes.max(1));
            let hdr = data.get(offset..offset + len).ok_or_else(|| decode_err("truncated AV1 tile size"))?;
            offset += len;
            let sz = hdr.iter().enumerate().fold(0usize, |v, (i, &b)| v | (usize::from(b) << (8 * i))) + 1;
            if offset + sz > data.len() {
                return Err(decode_err("AV1 tile size exceeds OBU payload"));
            }
            sz
        };
        out.push(VASliceParameterBufferAV1 {
            slice_data_size: u32::try_from(tile_size).map_err(|_| decode_err("slice too large"))?,
            slice_data_offset: u32::try_from(offset).map_err(|_| decode_err("slice offset too large"))?,
            slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
            tile_row: tile_num / tile_cols,
            tile_column: tile_num % tile_cols,
            tg_start,
            tg_end,
            anchor_frame_idx: 0,
            tile_idx_in_tile_list: 0,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        });
        offset += tile_size;
    }
    Ok(out)
}

/// Pack AV1 sequence header fields into `seq_info_fields` (low bit first, `va_dec_av1.h`).
fn pack_av1_seq_fields(seq: Option<&SequenceHeader>) -> u32 {
    let Some(s) = seq else { return 0 };
    ffi::pack_bits(&[
        (u32::from(s.still_picture), 1),
        (u32::from(s.use_128x128_superblock), 1),
        (u32::from(s.enable_filter_intra), 1),
        (u32::from(s.enable_intra_edge_filter), 1),
        (u32::from(s.enable_interintra_compound), 1),
        (u32::from(s.enable_masked_compound), 1),
        (u32::from(s.enable_dual_filter), 1),
        (u32::from(s.enable_order_hint), 1),
        (u32::from(s.enable_jnt_comp), 1),
        (u32::from(s.enable_cdef), 1),
        (u32::from(s.color.mono_chrome), 1),
        (u32::from(s.color.color_range), 1),
        (u32::from(s.color.subsampling_x), 1),
        (u32::from(s.color.subsampling_y), 1),
        (0, 1), // chroma_sample_position (deprecated 1-bit field in va_dec_av1.h)
        (u32::from(s.film_grain_params_present), 1),
    ])
}

/// Pack AV1 frame header fields into `pic_info_fields` (low bit first, `va_dec_av1.h`).
fn pack_av1_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.frame_type), 2),
        (u32::from(info.show_frame), 1),
        (u32::from(info.showable_frame), 1),
        (u32::from(info.error_resilient_mode), 1),
        (u32::from(info.disable_cdf_update), 1),
        (u32::from(info.allow_screen_content_tools), 1),
        (u32::from(info.force_integer_mv), 1),
        (u32::from(info.allow_intrabc), 1),
        (0, 1), // use_superres (super-resolution is not taken)
        (u32::from(info.allow_high_precision_mv), 1),
        (u32::from(info.is_motion_mode_switchable), 1),
        (u32::from(info.use_ref_frame_mvs), 1),
        (u32::from(info.disable_frame_end_update_cdf), 1),
        (u32::from(info.uniform_tile_spacing), 1),
        (u32::from(info.allow_warped_motion), 1),
        (0, 1), // large_scale_tile
    ])
}

/// `loop_filter_info_fields`: sharpness, and whether the deltas are enabled / updated.
fn pack_av1_loop_filter_fields(info: &FrameInfo) -> u8 {
    ffi::pack_bits(&[(u32::from(info.sharpness), 3), (u32::from(info.lf_delta_enabled), 1), (u32::from(info.lf_delta_update), 1)]) as u8
}

/// `mode_control_fields`: delta q / lf settings, tx mode, reference mode and skip mode.
fn pack_av1_mode_control(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.delta_q_present), 1),
        (info.delta_q_res, 2),
        (u32::from(info.delta_lf_present), 1),
        (info.delta_lf_res, 2),
        (u32::from(info.delta_lf_multi), 1),
        (u32::from(info.tx_mode), 2),
        (u32::from(info.reference_select), 1),
        (u32::from(info.reduced_tx_set), 1),
        (u32::from(info.skip_mode_present), 1),
    ])
}

/// `loop_restoration_fields`: per-plane restoration type and unit sizes.
fn pack_av1_loop_restoration(info: &FrameInfo) -> u16 {
    ffi::pack_bits(&[
        (u32::from(info.lr_type[0]), 2),
        (u32::from(info.lr_type[1]), 2),
        (u32::from(info.lr_type[2]), 2),
        (u32::from(info.lr_unit_shift), 2),
        (u32::from(info.lr_uv_shift), 1),
    ]) as u16
}

/// `seg_info`: the segment map flags, feature mask and (clipped) feature data.
fn pack_av1_seg_info(info: &FrameInfo) -> ffi::VASegmentationStructAV1 {
    let mut seg = ffi::VASegmentationStructAV1 {
        segment_info_fields: ffi::pack_bits(&[
            (u32::from(info.seg_enabled), 1),
            (u32::from(info.seg_update_map), 1),
            (u32::from(info.seg_temporal_update), 1),
            (u32::from(info.seg_update_data), 1),
        ]),
        ..ffi::VASegmentationStructAV1::default()
    };
    for s in 0..MAX_SEGMENTS {
        for j in 0..SEG_LVL_MAX {
            if info.seg_feature_enabled[s][j] {
                seg.feature_mask[s] |= 1 << j;
                seg.feature_data[s][j] = info.seg_feature_data[s][j] as i16;
            }
        }
    }
    seg
}

/// `wm`: the global motion model of each inter reference.
fn pack_av1_wm(info: &FrameInfo) -> [ffi::VAWarpedMotionParamsAV1; 7] {
    std::array::from_fn(|k| {
        let rf = k + 1;
        let mut wm = ffi::VAWarpedMotionParamsAV1 { wmtype: u32::from(info.gm_type[rf]), ..Default::default() };
        wm.wmmat[..6].copy_from_slice(&info.gm_params[rf]);
        wm
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::Recorder;
    use super::*;

    #[test]
    fn av1_decoder_state_is_send() {
        fn is_send<T: Send>() {}
        is_send::<super::Front<Recorder>>();
    }

    /// LEB128, as an OBU size field is coded.
    fn leb128(mut v: usize) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                return out;
            }
        }
    }

    /// Wrap `payload` as an OBU of type `ty` with a size field.
    fn obu(ty: u8, mut payload: Vec<u8>) -> Vec<u8> {
        let mut out = vec![(ty << 3) | 2];
        out.extend(leb128(payload.len()));
        out.append(&mut payload);
        out
    }

    /// A minimal 4:2:0 8-bit profile 0 sequence header OBU of `w` x `h` (no order hint, CDEF or
    /// restoration), as an `av1C` carries it.
    fn sequence_header_obu(w: u32, h: u32) -> Vec<u8> {
        sequence_header_obu_with_grain(w, h, false)
    }

    /// `sequence_header_obu` with `film_grain_params_present` set to `grain`.
    fn sequence_header_obu_with_grain(w: u32, h: u32, grain: bool) -> Vec<u8> {
        let mut b = filmcraft_bitstream::BitWriter::new();
        b.write_bits(0, 3); // seq_profile
        b.write_bit(false); // still_picture
        b.write_bit(false); // reduced_still_picture_header
        b.write_bit(false); // timing_info_present_flag
        b.write_bit(false); // initial_display_delay_present_flag
        b.write_bits(0, 5); // operating_points_cnt_minus_1
        b.write_bits(0, 12); // operating_point_idc[0]
        b.write_bits(0, 5); // seq_level_idx[0]
        b.write_bits(15, 4); // frame_width_bits_minus_1
        b.write_bits(15, 4); // frame_height_bits_minus_1
        b.write_bits(w - 1, 16);
        b.write_bits(h - 1, 16);
        b.write_bit(false); // frame_id_numbers_present_flag
        b.write_bit(false); // use_128x128_superblock
        b.write_bit(false); // enable_filter_intra
        b.write_bit(false); // enable_intra_edge_filter
        b.write_bit(false); // enable_interintra_compound
        b.write_bit(false); // enable_masked_compound
        b.write_bit(false); // enable_warped_motion
        b.write_bit(false); // enable_dual_filter
        b.write_bit(false); // enable_order_hint
        b.write_bit(false); // seq_force_screen_content_tools: not forced
        b.write_bit(false); // ...and 0
        b.write_bit(false); // enable_superres
        b.write_bit(false); // enable_cdef
        b.write_bit(false); // enable_restoration
        b.write_bit(false); // high_bitdepth (8-bit)
        b.write_bit(false); // mono_chrome
        b.write_bit(false); // color_description_present_flag
        b.write_bit(false); // color_range
        b.write_bits(0, 2); // chroma_sample_position
        b.write_bit(false); // separate_uv_delta_q
        b.write_bit(grain); // film_grain_params_present
        obu(1, b.finish())
    }

    #[test]
    fn av1_front_turns_down_film_grain_streams_when_it_opens() {
        let config = sequence_header_obu_with_grain(320, 184, true);
        let err = Front::new(Recorder::new(4), 0, (320, 184), 8, std::slice::from_ref(&config)).err().expect("film grain is declined");
        assert!(err.to_string().contains("film grain"), "{err}");
        assert!(Front::<Recorder>::config_sequence_header(0, (320, 184), 8, std::slice::from_ref(&config)).is_err());
    }

    /// A front for a 320x184 8-bit session, primed with its sequence header.
    fn test_front() -> Front<Recorder> {
        Front::new(Recorder::new(10), 0, (320, 184), 8, &[sequence_header_obu(320, 184)]).unwrap()
    }

    #[test]
    fn av1_front_requires_a_matching_sequence_header_in_the_config() {
        // No configuration OBUs at all.
        assert!(Front::new(Recorder::new(4), 0, (320, 184), 8, &[]).is_err());
        // OBUs that cannot be split: the sequence header claims more bytes than are present.
        assert!(Front::new(Recorder::new(4), 0, (320, 184), 8, &[vec![0x0a, 0x05, 0x00]]).is_err());
        // Well-formed OBUs without a sequence header (a temporal delimiter).
        assert!(Front::new(Recorder::new(4), 0, (320, 184), 8, &[vec![0x12, 0x00]]).is_err());
        // A sequence header that does not match the session's parameters.
        let config = sequence_header_obu(320, 184);
        assert!(Front::new(Recorder::new(4), 0, (640, 360), 8, std::slice::from_ref(&config)).is_err(), "another size");
        assert!(Front::new(Recorder::new(4), 0, (320, 184), 10, std::slice::from_ref(&config)).is_err(), "another bit depth");
        assert!(Front::new(Recorder::new(4), 1, (320, 184), 8, std::slice::from_ref(&config)).is_err(), "another profile");
        assert!(Front::new(Recorder::new(4), 0, (320, 184), 8, &[sequence_header_obu(320, 184)]).is_ok());
    }

    /// The uncompressed header bits of a minimal key frame for the `test_front` session, without
    /// tile data. A shown key frame infers showable (false), error resilience and a full refresh,
    /// so those bits are coded only for the hidden form (refreshing slots 0 and 1).
    fn key_frame_payload(show_frame: bool, showable: bool) -> Vec<u8> {
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(u32::from(KEY_FRAME), 2);
        w.write_bit(show_frame); // show_frame
        if !show_frame {
            w.write_bit(showable); // showable_frame
            w.write_bit(true); // error_resilient_mode
        }
        w.write_bit(true); // disable_cdf_update
        w.write_bit(false); // frame_size_override_flag
        if !show_frame {
            w.write_bits(0x03, 8); // refresh_frame_flags: slots 0 and 1
        }
        w.write_bit(false); // render_size
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // u_dc_delta_q
        w.write_bit(false); // u_ac_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // reduced_tx_set
        w.finish()
    }

    /// An OBU_FRAME of a hidden key frame (show_frame = 0) refreshing slots 0 and 1, with
    /// `showable_frame` as given and one tile of dummy data.
    fn hidden_key_frame_sample(showable: bool) -> Vec<u8> {
        let mut payload = key_frame_payload(false, showable);
        payload.push(0x00); // one tile of dummy data
        obu(6, payload) // OBU_FRAME
    }

    /// An OBU_FRAME of a shown key frame (show_frame = 1, refreshing every slot) with one tile
    /// of dummy data.
    fn shown_key_frame_sample() -> Vec<u8> {
        let mut payload = key_frame_payload(true, false);
        payload.push(0x00); // one tile of dummy data
        obu(6, payload) // OBU_FRAME
    }

    #[test]
    fn av1_flush_outputs_showable_pictures_held_in_reference_slots() {
        let mut front = test_front();
        assert!(front.decode(&hidden_key_frame_sample(true), 7).unwrap().is_empty(), "a hidden frame is not shown yet");
        // The picture sits in two slots but is output once.
        let out = front.flush().unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7]);
        assert!(front.flush().unwrap().is_empty(), "output once");
    }

    #[test]
    fn av1_flush_leaves_hidden_not_showable_pictures_alone() {
        let mut front = test_front();
        front.decode(&hidden_key_frame_sample(false), 7).unwrap();
        assert!(front.flush().unwrap().is_empty());
    }

    #[test]
    fn av1_show_existing_frame_outputs_once_and_clears_the_pending_picture() {
        let mut front = test_front();
        front.decode(&hidden_key_frame_sample(true), 7).unwrap();
        // OBU_FRAME_HEADER: show_existing_frame = 1, frame_to_show_map_idx = 0.
        let out = front.decode(&[0x1a, 0x01, 0x80], 9).unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [9]);
        assert!(front.flush().unwrap().is_empty(), "the shown picture is not output again");
    }

    #[test]
    fn av1_sequence_header_invalid_data_is_error() {
        // Truncated/invalid sequence header payload must fail.
        assert!(parse_sequence_header(&[]).is_err());
        assert!(parse_sequence_header(&[0x00]).is_err());
    }

    #[test]
    fn av1_show_existing_frame_is_parsed() {
        // Frame header payload (without OBU wrapper): show_existing_frame=1, map_idx=3
        // Conforming AV1: show_existing_frame(1)=1 | frame_to_show_map_idx(3)=011 -> 1011_0000 = 0xB0
        let frame_data: &[u8] = &[0xB0];
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let info = parse_frame_header(frame_data, &SequenceHeader::default(), 0, 0, &state, &mut [0; NUM_REFS]).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.frame_to_show_map_idx, 3);
        assert!(split_obus(&[0x1e]).is_err());
    }

    /// The rest of a minimal key frame header after the size: render size, tile info,
    /// quantization, segmentation and the trailing flags.
    fn key_tail(w: &mut filmcraft_bitstream::BitWriter, reduced_tx_set: bool) {
        w.write_bit(false); // render_size
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(reduced_tx_set); // reduced_tx_set
    }

    #[test]
    fn av1_frame_size_override_is_read_from_the_frame_header() {
        // A 320x184 session whose key frame codes 160x92: the frame's own header wins.
        let seq = SequenceHeader { max_frame_width: 320, max_frame_height: 184, frame_width_bits: 9, frame_height_bits: 9, ..Default::default() };
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(u32::from(KEY_FRAME), 2);
        w.write_bit(true); // show_frame
        w.write_bit(true); // disable_cdf_update
        w.write_bit(true); // frame_size_override_flag
        w.write_bits(160 - 1, seq.frame_width_bits);
        w.write_bits(92 - 1, seq.frame_height_bits);
        key_tail(&mut w, false);
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let info = parse_frame_header(&w.finish(), &seq, 0, 0, &state, &mut [0; NUM_REFS]).unwrap();
        assert_eq!((info.frame_width, info.frame_height), (160, 92));
    }

    #[test]
    fn av1_reduced_tx_set_reaches_the_driver_fields() {
        let seq = SequenceHeader { max_frame_width: 320, max_frame_height: 184, ..Default::default() };
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(u32::from(KEY_FRAME), 2);
        w.write_bit(true); // show_frame
        w.write_bit(true); // disable_cdf_update
        w.write_bit(false); // frame_size_override_flag
        key_tail(&mut w, true);
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let info = parse_frame_header(&w.finish(), &seq, 0, 0, &state, &mut [0; NUM_REFS]).unwrap();
        assert!(info.reduced_tx_set);
        // mode_control_fields bit 10 is reduced_tx_set_used (va_dec_av1.h).
        assert_eq!((pack_av1_mode_control(&info) >> 10) & 1, 1);
    }

    #[test]
    fn av1_render_size_is_not_read_when_a_reference_size_is_copied() {
        // found_ref = 1 copies the reference's size (and render size); no render_size bits are
        // coded, so the very next bit is allow_high_precision_mv.
        let seq = SequenceHeader { max_frame_width: 320, max_frame_height: 184, ..Default::default() };
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(1, 2); // frame_type = INTER
        w.write_bit(true); // show_frame
        w.write_bit(false); // error_resilient_mode
        w.write_bit(false); // disable_cdf_update
        w.write_bit(true); // frame_size_override_flag
        w.write_bits(0, 3); // primary_ref_frame
        w.write_bits(0x01, 8); // refresh_frame_flags
        for i in 0..REFS_PER_FRAME as u32 {
            w.write_bits(i, 3); // ref_frame_idx[i]
        }
        w.write_bit(true); // found_ref[0] = 1
        w.write_bit(true); // allow_high_precision_mv
        w.write_bit(true); // interpolation filter: SWITCHABLE
        w.write_bit(false); // is_motion_mode_switchable
        w.write_bit(false); // disable_frame_end_update_cdf
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // reference_select
        w.write_bit(false); // reduced_tx_set
        for _ in 0..REFS_PER_FRAME {
            w.write_bit(false); // global motion: IDENTITY
        }
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let info = parse_frame_header(&w.finish(), &seq, 0, 0, &state, &mut [0; NUM_REFS]).unwrap();
        assert!(info.allow_high_precision_mv, "the first bit after found_ref");
        assert_eq!(info.interpolation_filter, 4, "SWITCHABLE");
        // IDENTITY refs keep the default warp: diagonal at indices 2 and 5 (not beta/delta).
        for rf in 1..TOTAL_REFS_PER_FRAME {
            assert_eq!(info.gm_params[rf], [0, 0, 1 << WARPEDMODEL_PREC_BITS, 0, 0, 1 << WARPEDMODEL_PREC_BITS], "identity warp for ref {rf}");
        }
    }

    #[test]
    fn av1_segmentation_reads_all_eight_features_and_no_probabilities() {
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(true); // segmentation_enabled
        for s in 0..MAX_SEGMENTS {
            for j in 0..SEG_LVL_MAX {
                let enabled = matches!((s, j), (0, 0) | (0, 1) | (3, 5) | (7, 7));
                w.write_bit(enabled);
                match (s, j) {
                    (0, 0) => w.write_bits(5, 9),   // su(9): ALT_Q = 5
                    (0, 1) => w.write_bits(126, 7), // su(7): ALT_LF_Y_V = -2
                    (3, 5) => w.write_bits(6, 3),   // REF_FRAME = 6
                    _ => {}                         // GLOBALMV has no value bits
                }
            }
        }
        let bits = w.finish();
        let mut info = FrameInfo { primary_ref_frame: PRIMARY_REF_NONE as u8, ..FrameInfo::default() };
        let mut state = HeaderState::default();
        let mut r = BitReader::new(&bits);
        read_segmentation(&mut r, &mut state, &mut info).unwrap();
        assert!(info.seg_enabled);
        assert!(state.seg_enabled[0][0]);
        assert_eq!(state.seg_data[0][0], 5);
        assert!(state.seg_enabled[0][1]);
        assert_eq!(state.seg_data[0][1], -2);
        assert!(state.seg_enabled[3][5]);
        assert_eq!(state.seg_data[3][5], 6);
        assert!(state.seg_enabled[7][7]);
        assert_eq!(state.seg_data[7][7], 0);
        assert!(!state.seg_enabled[1][0]);
        // 1 + 8*8 feature-enable bits + 9 + 7 + 3 + 0 value bits; AV1 has no tree or
        // prediction probabilities after them (those are VP9's).
        assert_eq!(r.position(), 1 + MAX_SEGMENTS * SEG_LVL_MAX + 9 + 7 + 3);
    }

    #[test]
    fn av1_cdef_packs_the_coded_two_bit_secondary_strength() {
        let mut seq = SequenceHeader { enable_cdef: true, ..Default::default() };
        seq.color.num_planes = 3;
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bits(0, 2); // cdef_damping_minus_3
        w.write_bits(0, 2); // cdef_bits: one strength
        w.write_bits(14, 4); // y primary strength
        w.write_bits(3, 2); // y secondary strength (the spec maps 3 to 4 at filter time)
        w.write_bits(1, 4); // uv primary strength
        w.write_bits(2, 2); // uv secondary strength
        let mut info = FrameInfo::default();
        read_cdef(&mut BitReader::new(&w.finish()), &seq, &mut info, false).unwrap();
        assert_eq!(info.cdef_y_strengths[0], (14 << 2) | 3, "the secondary strength keeps its two bits");
        assert_eq!(info.cdef_uv_strengths[0], (1 << 2) | 2);
    }

    #[test]
    fn av1_set_frame_refs_fills_forward_refs_in_list_order() {
        // No backward references: after LAST/GOLDEN the spec fills Ref_Frame_List in order
        // (LAST2, LAST3, BWDREF, ALTREF2, ALTREF) from the forward references.
        let seq = SequenceHeader { enable_order_hint: true, order_hint_bits: 3, ..Default::default() };
        let ref_order_hint = [4, 5, 6, 7, 4, 5, 6, 7];
        let mut refs = [0u8; REFS_PER_FRAME];
        set_frame_refs(&seq, &mut refs, &ref_order_hint, 0, 0, 1);
        // shiftedOrderHints: [0, 1, 2, 3, 0, 1, 2, 3], cur = 4: every other reference is forward.
        assert_eq!(refs, [0, 7, 3, 1, 6, 2, 5]);
    }

    #[test]
    fn av1_error_resilient_frame_stores_signalled_ref_order_hints() {
        // An error-resilient inter frame signals every slot's order hint, then derives its
        // references by short signaling: the derivation must see the signalled hints, not the
        // stored ones it replaces.
        let seq = SequenceHeader {
            enable_order_hint: true,
            order_hint_bits: 3,
            max_frame_width: 320,
            max_frame_height: 184,
            frame_width_bits: 9,
            frame_height_bits: 9,
            ..Default::default()
        };
        let signalled = [0u32, 1, 2, 3, 4, 5, 6, 7];
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(1, 2); // frame_type = INTER
        w.write_bit(true); // show_frame
        w.write_bit(true); // error_resilient_mode
        w.write_bit(false); // disable_cdf_update
        w.write_bit(true); // frame_size_override_flag
        w.write_bits(0, 3); // order_hint = 0
        w.write_bits(0x01, 8); // refresh_frame_flags
        for hint in signalled {
            w.write_bits(hint, 3); // ref_order_hint[slot]
        }
        w.write_bit(true); // frame_refs_short_signaling
        w.write_bits(0, 3); // last_frame_idx = 0
        w.write_bits(1, 3); // golden_frame_idx = 1
        w.write_bits(320 - 1, seq.frame_width_bits);
        w.write_bits(184 - 1, seq.frame_height_bits);
        w.write_bit(false); // render_size
        w.write_bit(false); // allow_high_precision_mv
        w.write_bit(true); // interpolation filter: SWITCHABLE
        w.write_bit(false); // is_motion_mode_switchable
        w.write_bit(false); // disable_frame_end_update_cdf
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // reference_select
        w.write_bit(false); // reduced_tx_set
        for _ in 0..REFS_PER_FRAME {
            w.write_bit(false); // global motion: IDENTITY
        }
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let mut stored = [7u32, 6, 5, 4, 3, 2, 1, 0];
        let info = parse_frame_header(&w.finish(), &seq, 0, 0, &state, &mut stored).unwrap();
        assert_eq!(stored, signalled, "the signalled hints replace the stored ones");
        // With the signalled hints the shifted hints are [4, 5, 6, 7, 0, 1, 2, 3] at cur = 4, so
        // short signaling from last 0 / gold 1 derives ALTREF 3, BWDREF 2, then the forward
        // references 7, 6 and 5 into LAST2, LAST3 and ALTREF2.
        assert_eq!(info.ref_frame_idx, [0, 7, 6, 1, 2, 5, 3]);
    }

    #[test]
    fn av1_inter_frame_reads_all_seven_references() {
        // frame_refs_short_signaling = 0: seven ref_frame_idx (3 bits each) precede
        // frame_size_with_refs's seven found_ref flags. Reading fewer would shift the size.
        let seq = SequenceHeader { max_frame_width: 320, max_frame_height: 184, frame_width_bits: 9, frame_height_bits: 9, ..Default::default() };
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(1, 2); // frame_type = INTER
        w.write_bit(true); // show_frame
        w.write_bit(false); // error_resilient_mode
        w.write_bit(false); // disable_cdf_update
        w.write_bit(true); // frame_size_override_flag
        w.write_bits(0, 3); // primary_ref_frame
        w.write_bits(0x01, 8); // refresh_frame_flags
        for i in 0..REFS_PER_FRAME as u32 {
            w.write_bits(i, 3); // ref_frame_idx[i]
        }
        for _ in 0..REFS_PER_FRAME {
            w.write_bit(false); // found_ref: no size copied from a reference
        }
        w.write_bits(160 - 1, seq.frame_width_bits);
        w.write_bits(92 - 1, seq.frame_height_bits);
        // The rest of the inter frame header.
        w.write_bit(false); // render_size
        w.write_bit(true); // allow_high_precision_mv
        w.write_bit(true); // interpolation filter: SWITCHABLE
        w.write_bit(false); // is_motion_mode_switchable
        w.write_bit(false); // disable_frame_end_update_cdf
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // reference_select
        w.write_bit(false); // reduced_tx_set
        for _ in 0..REFS_PER_FRAME {
            w.write_bit(false); // global motion: IDENTITY
        }
        let state: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let info = parse_frame_header(&w.finish(), &seq, 0, 0, &state, &mut [0; NUM_REFS]).unwrap();
        assert!(!info.show_existing_frame);
        assert_eq!((info.frame_width, info.frame_height), (160, 92));
        assert_eq!(info.ref_frame_idx, [0, 1, 2, 3, 4, 5, 6]);
        assert!(info.allow_high_precision_mv);
        assert_eq!(info.interpolation_filter, 4, "SWITCHABLE");
    }

    /// An OBU_FRAME of a shown inter frame for the `test_front` session (no order hint, lossless,
    /// primary_ref_frame NONE), predicted from the slots `refs` names and refreshing slot 0, with
    /// one tile of dummy data.
    fn inter_frame_sample(refs: [u32; REFS_PER_FRAME]) -> Vec<u8> {
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(false); // show_existing_frame
        w.write_bits(1, 2); // frame_type = INTER
        w.write_bit(true); // show_frame
        w.write_bit(false); // error_resilient_mode
        w.write_bit(false); // disable_cdf_update
        w.write_bit(false); // frame_size_override_flag
        w.write_bits(PRIMARY_REF_NONE, 3); // primary_ref_frame
        w.write_bits(0x01, 8); // refresh_frame_flags
        for r in refs {
            w.write_bits(r, 3); // ref_frame_idx[i]
        }
        w.write_bit(false); // render_size
        w.write_bit(false); // allow_high_precision_mv
        w.write_bit(true); // interpolation filter: SWITCHABLE
        w.write_bit(false); // is_motion_mode_switchable
        w.write_bit(false); // disable_frame_end_update_cdf
        w.write_bit(true); // uniform_tile_spacing_flag
        w.write_bit(false); // no extra tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 8); // base_q_idx = 0 (lossless)
        w.write_bit(false); // y_dc_delta_q
        w.write_bit(false); // u_dc_delta_q
        w.write_bit(false); // u_ac_delta_q
        w.write_bit(false); // using_qmatrix
        w.write_bit(false); // segmentation enabled
        w.write_bit(false); // reference_select
        w.write_bit(false); // reduced_tx_set
        for _ in 0..REFS_PER_FRAME {
            w.write_bit(false); // global motion: IDENTITY
        }
        let mut payload = w.finish();
        payload.push(0x00); // one tile of dummy data
        obu(6, payload)
    }

    #[test]
    fn av1_inter_frame_with_an_empty_reference_slot_is_declined() {
        let mut front = test_front();
        let inter = inter_frame_sample([0, 1, 2, 3, 4, 5, 6]);
        assert!(front.decode(&inter, 1).is_err(), "no slot holds a picture yet");
        // After a shown key frame every slot holds one.
        front.decode(&shown_key_frame_sample(), 2).unwrap();
        assert_eq!(front.decode(&inter, 3).unwrap().len(), 1);
        // A slot that was emptied is a hole again.
        front.refs[5] = ffi::VA_INVALID_SURFACE;
        assert!(front.decode(&inter_frame_sample([0, 1, 2, 3, 4, 5, 6]), 4).is_err());
        assert!(front.decode(&inter_frame_sample([0, 1, 2, 3, 4, 4, 6]), 5).is_ok(), "slot 5 is not named");
    }

    #[test]
    fn av1_slots_whose_signalled_order_hint_differs_are_emptied() {
        let mut front = test_front();
        front.decode(&shown_key_frame_sample(), 2).unwrap();
        let before = front.ref_order_hint;
        front.ref_order_hint[2] = 5; // the stream signalled another hint for slot 2
        front.invalidate_mismatched_slots(&before);
        assert_eq!(front.refs[2], ffi::VA_INVALID_SURFACE);
        assert!(front.slot_surfaces[2].is_none() && front.header[2].is_none());
        assert_ne!(front.refs[1], ffi::VA_INVALID_SURFACE, "the other slots keep their pictures");
    }

    #[test]
    fn av1_failed_frame_does_not_save_header_state() {
        let mut front = test_front();
        // A hidden key frame without tile data fails after its header parsed.
        let failing = obu(6, key_frame_payload(false, true));
        assert!(front.decode(&failing, 1).is_err());
        assert!(front.header.iter().all(Option::is_none), "no slot has header state");
        // The same frame with its tile data refreshes slots 0 and 1 only.
        front.decode(&hidden_key_frame_sample(true), 2).unwrap();
        assert!(front.header[0].is_some() && front.header[1].is_some());
        assert!(front.header[2].is_none());
    }

    #[test]
    fn tile_info_reads_cols_and_rows_from_superblock_counts() {
        let seq = SequenceHeader::default();
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(true); // uniform spacing
        w.write_bit(true); // one more tile column (log2 = 1)
        w.write_bit(false); // no more tile columns
        w.write_bit(false); // no extra tile rows
        w.write_bits(0, 1); // context_update_tile_id (one tile column bit)
        w.write_bits(0, 2); // tile_size_bytes_minus_1 = 0
        let mut info = FrameInfo::default();
        // 640x360: 10x6 superblocks.
        tile_info(&mut BitReader::new(&w.finish()), &seq, 160, 90, &mut info).unwrap();
        assert_eq!((info.tile_cols, info.tile_rows), (2, 1));
        assert_eq!((info.tile_cols_log2, info.tile_rows_log2), (1, 0));
        assert_eq!(info.tile_size_bytes, 1);
    }

    #[test]
    fn av1_pack_bits_packs_low_bit_first() {
        assert_eq!(ffi::pack_bits(&[(1, 1), (2, 2), (3, 3)]), 0b11101);
        assert_eq!(ffi::pack_bits(&[(0, 1), (0, 1), (0, 1)]), 0);
        assert_eq!(ffi::pack_bits(&[(1, 32)]), 1);
        // A zero-width field after an exact 32-bit fill is skipped, not shifted by 32.
        assert_eq!(ffi::pack_bits(&[(1, 32), (0, 0)]), 1);
        // An oversized width is dropped instead of overflowing the position.
        assert_eq!(ffi::pack_bits(&[(1, 1), (1, u32::MAX)]), 1);
    }

    #[test]
    fn av1_pack_av1_seq_fields_sets_exact_libva_bits() {
        let seq = SequenceHeader {
            still_picture: true,
            enable_order_hint: true,
            enable_cdef: true,
            enable_restoration: true,
            film_grain_params_present: true,
            ..Default::default()
        };
        let fields = pack_av1_seq_fields(Some(&seq));
        assert_eq!(fields & (1 << 0), 1 << 0, "still_picture at bit 0");
        assert_eq!(fields & (1 << 7), 1 << 7, "enable_order_hint at bit 7");
        assert_eq!(fields & (1 << 9), 1 << 9, "enable_cdef at bit 9");
        assert_eq!(fields & (1 << 15), 1 << 15, "film_grain_params_present at bit 15");
        assert_eq!(fields & (1 << 16), 0, "bit 16 is reserved in va_dec_av1.h and must stay zero");
    }

    #[test]
    fn av1_coded_lossless_follows_the_clamped_segment_qindex() {
        // A segment whose alternate quantizer clamps to 0 is lossless, though its data is not 0.
        let mut info = FrameInfo { seg_enabled: true, ..FrameInfo::default() };
        info.seg_feature_enabled[3][0] = true;
        info.seg_feature_data[3][0] = -5;
        assert!(coded_lossless(&info), "base 0 plus -5 clamps to 0");
        // Every segment clamped to zero from a non-zero base is lossless too.
        let mut info = FrameInfo { base_q_idx: 5, seg_enabled: true, ..FrameInfo::default() };
        for s in 0..MAX_SEGMENTS {
            info.seg_feature_enabled[s][0] = true;
            info.seg_feature_data[s][0] = -5;
        }
        assert!(coded_lossless(&info));
        // A positive alternate quantizer is not.
        let mut info = FrameInfo { seg_enabled: true, ..FrameInfo::default() };
        info.seg_feature_enabled[0][0] = true;
        info.seg_feature_data[0][0] = 5;
        assert!(!coded_lossless(&info));
        // Nor is any non-zero delta.
        let info = FrameInfo { y_dc_delta_q: 1, ..FrameInfo::default() };
        assert!(!coded_lossless(&info));
    }

    #[test]
    fn av1_multi_frame_temporal_unit_decodes_each_frame() {
        let mut front = test_front();
        // A shown OBU_FRAME, a mid-unit sequence header (the session's own), then a hidden
        // showable OBU_FRAME: both frames are submitted, the shown one comes back from decode
        // and the hidden one from the flush.
        let mut tu = shown_key_frame_sample();
        tu.extend(sequence_header_obu(320, 184));
        tu.extend(hidden_key_frame_sample(true));
        let out = front.decode(&tu, 7).unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7], "the shown frame");
        let out = front.flush().unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7], "the hidden showable frame");
        assert!(front.flush().unwrap().is_empty(), "each picture output once");
    }

    #[test]
    fn av1_multi_frame_temporal_unit_groups_frame_headers_with_their_tile_groups() {
        let mut front = test_front();
        // Two frames in FRAME_HEADER + TILE_GROUP form: each tile group belongs to the frame
        // header before it, not to the temporal unit as a whole.
        let mut tu = obu(3, key_frame_payload(true, false));
        tu.extend(obu(4, vec![0x00]));
        tu.extend(obu(3, key_frame_payload(false, true)));
        tu.extend(obu(4, vec![0x00]));
        let out = front.decode(&tu, 7).unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7], "the shown frame");
        let out = front.flush().unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7], "the hidden showable frame");
    }

    #[test]
    fn av1_temporal_unit_continues_after_show_existing_frame() {
        let mut front = test_front();
        // A hidden showable frame, a show_existing_frame for it, then a shown frame, all in
        // one temporal unit: decoding continues past the show_existing_frame.
        let mut tu = hidden_key_frame_sample(true);
        tu.extend([0x1a, 0x01, 0x80]); // OBU_FRAME_HEADER: show_existing_frame, map_idx 0
        tu.extend(shown_key_frame_sample());
        let out = front.decode(&tu, 7).unwrap();
        assert_eq!(out.iter().map(|f| f.pts).collect::<Vec<_>>(), [7, 7], "the shown existing and shown frames");
        assert!(front.flush().unwrap().is_empty(), "the shown existing picture is not output again");
    }

    #[test]
    fn an_inter_frame_starts_from_its_primary_reference_slot() {
        let mut slots: [Option<HeaderState>; NUM_REFS] = std::array::from_fn(|_| None);
        let mut primary = HeaderState::default();
        primary.seg_enabled[0][0] = true;
        primary.seg_data[0][0] = 7;
        let other = HeaderState { mode_deltas: [3, -2], ..HeaderState::default() };
        slots[3] = Some(primary);
        slots[6] = Some(other);
        let mut refs = [0u8; REFS_PER_FRAME];
        refs[2] = 3;
        let from = header_state_for(&slots, &refs, 2);
        assert!(from.seg_enabled[0][0]);
        assert_eq!(from.seg_data[0][0], 7);
        assert_eq!(from.mode_deltas, [0, 0], "not another slot's state");
        refs[2] = 6;
        assert_eq!(header_state_for(&slots, &refs, 2).mode_deltas, [3, -2], "the primary slot's own state");
    }

    #[test]
    fn av1_tile_group_splits_single_and_multiple_tiles() {
        let single = parse_tile_group_slices(&[0xaa, 0xbb, 0xcc], 1, 1, 0, 1).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].slice_data_offset, 0);
        assert_eq!(single[0].slice_data_size, 3);

        // 2 tiles: tile_start_and_end_present=0 (1 bit -> byte aligned at byte 1),
        // tile 0 size_minus_1 = 1 (4 bytes little-endian), tile 1 = remaining 2 bytes.
        let data = [0x00, 0x01, 0x00, 0x00, 0x00, 0x11, 0x22, 0x33, 0x44];
        let two = parse_tile_group_slices(&data, 2, 2, 1, 4).unwrap();
        assert_eq!(two.len(), 2);
        assert_eq!((two[0].slice_data_offset, two[0].slice_data_size, two[0].tile_column), (5, 2, 0));
        assert_eq!((two[1].slice_data_offset, two[1].slice_data_size, two[1].tile_column), (7, 2, 1));
    }

    #[test]
    fn av1_tile_group_reads_tg_start_and_end_with_tile_log2_bits() {
        // 5 tile columns (log2 3) and 3 rows (log2 2): 15 tiles, so tg_start / tg_end are
        // TileColsLog2 + TileRowsLog2 = 5 bits each, not ceil(log2(15)) = 4.
        let mut w = filmcraft_bitstream::BitWriter::new();
        w.write_bit(true); // tile_start_and_end_present_flag
        w.write_bits(1, 5); // tg_start
        w.write_bits(2, 5); // tg_end
        let mut data = w.finish(); // byte_alignment
        data.extend_from_slice(&[0x01, 0xaa, 0xbb, 0xcc]); // tile 1: size_minus_1 = 1 (2 bytes), tile 2: the rest
        let slices = parse_tile_group_slices(&data, 15, 5, 5, 1).unwrap();
        assert_eq!(slices.len(), 2);
        assert_eq!((slices[0].tg_start, slices[0].tg_end), (1, 2));
        assert_eq!((slices[0].tile_row, slices[0].tile_column), (0, 1));
        assert_eq!((slices[1].tile_row, slices[1].tile_column), (0, 2));
    }

    #[test]
    fn av1_pack_av1_pic_fields_sets_frame_type() {
        let info = FrameInfo { frame_type: 0, show_frame: true, ..FrameInfo::default() };
        let fields = pack_av1_pic_fields(&info);
        // bits 0-1 = frame_type = 0
        assert_eq!(fields & 3, 0, "frame_type should be 0 for key frame");
        let intra = FrameInfo { allow_intrabc: true, ..FrameInfo::default() };
        assert_eq!((pack_av1_pic_fields(&intra) >> 8) & 1, 1, "allow_intrabc at bit 8");
        // An inter frame that is shown later: frame_type, showable_frame and error_resilient
        // each reach their own bit.
        let inter = FrameInfo { frame_type: 1, show_frame: false, showable_frame: true, error_resilient_mode: true, ..FrameInfo::default() };
        let fields = pack_av1_pic_fields(&inter);
        assert_eq!(fields & 3, 1, "frame_type 1 (INTER) at bits 0-1");
        assert_eq!((fields >> 2) & 1, 0, "show_frame at bit 2");
        assert_eq!((fields >> 3) & 1, 1, "showable_frame at bit 3");
        assert_eq!((fields >> 4) & 1, 1, "error_resilient_mode at bit 4");
    }
}
