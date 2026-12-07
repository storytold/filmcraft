//! The VP9 side of the VA-API decoder: parses VP9 uncompressed frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use std::collections::BTreeSet;

use filmcraft_bitstream::BitReader;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VAPictureParameterBufferVP9, VASliceParameterBufferVP9, VASurfaceID};

/// Parsed fields of a VP9 uncompressed header (spec 6.2) that VA-API needs.
#[derive(Default)]
struct FrameInfo {
    profile: u8,
    bit_depth: u32,
    width: u32,
    height: u32,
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
    seg_enabled: bool,
    seg_update_map: bool,
    seg_temporal_update: bool,
    seg_tree_probs: [u8; 7],
    seg_pred_probs: [u8; 3],
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    filter_level: u8,
    sharpness_level: u8,
    lossless: bool,
    uncompressed_header_bytes: usize,
    header_size_in_bytes: u16,
}

struct SegInfo {
    enabled: bool,
    update_map: bool,
    temporal_update: bool,
    tree_probs: [u8; 7],
    pred_probs: [u8; 3],
    lossless: bool,
}

impl Default for SegInfo {
    fn default() -> Self {
        Self { enabled: false, update_map: false, temporal_update: false, tree_probs: [255; 7], pred_probs: [255; 3], lossless: false }
    }
}

/// VP9 front end of a stateless hardware decoder.
///
/// Parses each frame's uncompressed header (profile, size, bit depth, reference slots, tiles,
/// show_existing_frame), fills the VA-API picture / slice buffers and hands them to an [`Accel`].
/// What the hardware path does not take is an error, so the hybrid decoder replays the run in
/// software: show_existing_frame, resolution changes, damaged packets.
pub struct Front<A: Accel> {
    accel: A,
    /// VP9 profile (0..=3) from the key frame's uncompressed header.
    profile: u8,
    /// Coded size (luma samples) and bit depth the surfaces were made for.
    size: (u32, u32),
    bits: u32,
    /// Reference slot -> surface index mapping (8 slots, VA_INVALID_SURFACE = empty).
    refs: [VASurfaceID; 8],
    /// The last decoded frame's surface per slot (for show_existing_frame and DPB management).
    slot_surfaces: [Option<usize>; 8],
}

fn decode_err(e: impl std::fmt::Display) -> CodecError {
    CodecError::Decode(e.to_string())
}

fn unsupported(what: &str) -> CodecError {
    CodecError::Decode(format!("the hardware decoder does not take {what}"))
}

/// Parse the VP9 uncompressed header (spec 6.2) from the start of a frame.
/// Returns the fields VA-API needs and the byte offset where the compressed data begins.
fn parse_uncompressed_header(data: &[u8], session_size: (u32, u32)) -> Result<FrameInfo> {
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
        let _ = r.read_flag().map_err(decode_err)?; // reserved bit, must be 0
    }
    let show_existing_frame = r.read_flag().map_err(decode_err)?;
    if show_existing_frame {
        let frame_to_show_map_idx = r.read_bits(3).map_err(decode_err)? as u8;
        let header_size = r.position().div_ceil(8) as u16;
        return Ok(FrameInfo {
            profile,
            bit_depth: 8, // show_existing frames don't carry bit depth; use session default
            width: 0,
            height: 0,
            show_existing_frame: true,
            frame_to_show_map_idx,
            frame_type: 0,
            show_frame: true,
            error_resilient_mode: false,
            intra_only: false,
            reset_frame_context: 0,
            refresh_frame_flags: 0,
            ref_frame_idx: [0; 3],
            ref_frame_sign_bias: [0; 3],
            allow_high_precision_mv: false,
            mcomp_filter_type: 0,
            refresh_frame_context: false,
            frame_parallel_decoding_mode: false,
            frame_context_idx: 0,
            seg_enabled: false,
            seg_update_map: false,
            seg_temporal_update: false,
            seg_tree_probs: [255; 7],
            seg_pred_probs: [255; 3],
            tile_cols_log2: 0,
            tile_rows_log2: 0,
            filter_level: 0,
            sharpness_level: 0,
            lossless: false,
            uncompressed_header_bytes: header_size as usize,
            header_size_in_bytes: header_size,
        });
    }
    let frame_type = r.read_bits(1).map_err(decode_err)? as u8;
    let show_frame = r.read_flag().map_err(decode_err)?;
    let error_resilient_mode = r.read_flag().map_err(decode_err)?;
    let mut info = FrameInfo {
        profile,
        bit_depth: 8,
        width: 0,
        height: 0,
        show_existing_frame: false,
        frame_to_show_map_idx: 0,
        frame_type,
        show_frame,
        error_resilient_mode,
        intra_only: false,
        reset_frame_context: 0,
        refresh_frame_flags: 0xFF,
        ref_frame_idx: [0; 3],
        ref_frame_sign_bias: [0; 3],
        allow_high_precision_mv: false,
        mcomp_filter_type: 0,
        refresh_frame_context: false,
        frame_parallel_decoding_mode: error_resilient_mode,
        frame_context_idx: 0,
        seg_enabled: false,
        seg_update_map: false,
        seg_temporal_update: false,
        seg_tree_probs: [255; 7],
        seg_pred_probs: [255; 3],
        tile_cols_log2: 0,
        tile_rows_log2: 0,
        filter_level: 0,
        sharpness_level: 0,
        lossless: false,
        uncompressed_header_bytes: 0,
        header_size_in_bytes: 0,
    };

    if frame_type == 0 {
        info.intra_only = true;
        // Key frame: frame sync code, colour config, size.
        let _sync = (r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?);
        // colour config (6.2.2)
        info.bit_depth = if profile >= 2 { if r.read_flag().map_err(decode_err)? { 12 } else { 10 } } else { 8 };
        let _color_space = r.read_bits(3).map_err(decode_err)?;
        if profile == 1 || profile == 3 {
            let _ = r.read_flag().map_err(decode_err)?; // color_range
            let subsampling_x = r.read_flag().map_err(decode_err)?;
            let subsampling_y = r.read_flag().map_err(decode_err)?;
            if subsampling_x && subsampling_y {
                let _ = r.read_flag().map_err(decode_err)?; // reserved
            }
        } else {
            let _ = r.read_flag().map_err(decode_err)?; // color_range
        }
        // frame size (6.2.4)
        info.width = r.read_bits(16).map_err(decode_err)? + 1;
        info.height = r.read_bits(16).map_err(decode_err)? + 1;
        let _render_size = r.read_flag().map_err(decode_err)?;
        if _render_size {
            let _ = r.read_bits(16).map_err(decode_err)?;
            let _ = r.read_bits(16).map_err(decode_err)?;
        }
    } else {
        // Inter frame (6.2.5)
        info.intra_only = if show_frame { false } else { r.read_flag().map_err(decode_err)? };
        info.reset_frame_context = if error_resilient_mode { 0 } else { r.read_bits(2).map_err(decode_err)? as u8 };
        if info.intra_only {
            let _sync = (r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?);
            info.bit_depth = if profile >= 2 { if r.read_flag().map_err(decode_err)? { 12 } else { 10 } } else { 8 };
            let _color_space = r.read_bits(3).map_err(decode_err)?;
            if profile == 1 || profile == 3 {
                let _ = r.read_flag().map_err(decode_err)?; // color_range
                let subsampling_x = r.read_flag().map_err(decode_err)?;
                let subsampling_y = r.read_flag().map_err(decode_err)?;
                if subsampling_x && subsampling_y {
                    let _ = r.read_flag().map_err(decode_err)?; // reserved
                }
            } else {
                let _ = r.read_flag().map_err(decode_err)?; // color_range
            }
            info.refresh_frame_flags = r.read_bits(8).map_err(decode_err)? as u8;
            info.width = r.read_bits(16).map_err(decode_err)? + 1;
            info.height = r.read_bits(16).map_err(decode_err)? + 1;
            let _render_size = r.read_flag().map_err(decode_err)?;
            if _render_size {
                let _ = r.read_bits(16).map_err(decode_err)?;
                let _ = r.read_bits(16).map_err(decode_err)?;
            }
        } else {
            info.refresh_frame_flags = r.read_bits(8).map_err(decode_err)? as u8;
            for i in 0..3 {
                info.ref_frame_idx[i] = r.read_bits(3).map_err(decode_err)? as u8;
                info.ref_frame_sign_bias[i] = r.read_flag().map_err(decode_err)? as u8;
            }
            let (w, h) = read_frame_size_with_refs(&mut r, &info.ref_frame_idx, session_size)?;
            info.width = w;
            info.height = h;
            let _render_size = r.read_flag().map_err(decode_err)?;
            if _render_size {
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
    info.frame_context_idx = r.read_bits(2).map_err(decode_err)? as u8;

    let (filter_level, sharpness_level) = read_loop_filter(&mut r)?;
    info.filter_level = filter_level;
    info.sharpness_level = sharpness_level;

    let seg = read_quantization_and_segmentation(&mut r)?;
    info.seg_enabled = seg.enabled;
    info.seg_update_map = seg.update_map;
    info.seg_temporal_update = seg.temporal_update;
    info.seg_tree_probs = seg.tree_probs;
    info.seg_pred_probs = seg.pred_probs;
    info.lossless = seg.lossless;

    let (tc, tr) = read_tile_info(&mut r, info.width, info.height)?;
    info.tile_cols_log2 = tc;
    info.tile_rows_log2 = tr;

    info.header_size_in_bytes = r.read_bits(16).map_err(decode_err)? as u16;
    info.uncompressed_header_bytes = r.position().div_ceil(8);
    Ok(info)
}

/// Loop filter parameters (6.2.8): returns (filter_level, sharpness_level).
fn read_loop_filter(r: &mut BitReader) -> Result<(u8, u8)> {
    let level = r.read_bits(6).map_err(decode_err)? as u8;
    let sharpness_level = r.read_bits(3).map_err(decode_err)? as u8;
    let delta_enabled = r.read_flag().map_err(decode_err)?;
    if delta_enabled && r.read_flag().map_err(decode_err)? {
        for _ in 0..4 {
            if r.read_flag().map_err(decode_err)? {
                let _ = read_signed(r, 6)?;
            }
        }
        for _ in 0..2 {
            if r.read_flag().map_err(decode_err)? {
                let _ = read_signed(r, 6)?;
            }
        }
    }
    Ok((level, sharpness_level))
}

/// Quantization params (6.2.9) and segmentation (6.2.11).
fn read_quantization_and_segmentation(r: &mut BitReader) -> Result<SegInfo> {
    // base_q_idx (8 bits), then 3 delta_q values (Y_DC, UV_DC, UV_AC)
    let base_q_idx = r.read_bits(8).map_err(decode_err)?;
    let mut any_delta = false;
    for _ in 0..3 {
        if r.read_flag().map_err(decode_err)? {
            any_delta |= read_signed(r, 4)? != 0;
        }
    }
    let mut seg = SegInfo { enabled: r.read_flag().map_err(decode_err)?, lossless: base_q_idx == 0 && !any_delta, ..Default::default() };
    if seg.enabled {
        seg.update_map = r.read_flag().map_err(decode_err)?;
        if seg.update_map {
            for p in &mut seg.tree_probs {
                *p = read_prob(r)?;
            }
            seg.temporal_update = r.read_flag().map_err(decode_err)?;
            if seg.temporal_update {
                for p in &mut seg.pred_probs {
                    *p = read_prob(r)?;
                }
            }
        }
        if r.read_flag().map_err(decode_err)? {
            let _abs_delta = r.read_flag().map_err(decode_err)?;
            for _ in 0..8 {
                for j in 0..4 {
                    if r.read_flag().map_err(decode_err)? {
                        if SEGMENTATION_FEATURE_BITS[j] > 0 {
                            let _val = r.read_bits(SEGMENTATION_FEATURE_BITS[j]).map_err(decode_err)?;
                        }
                        if SEGMENTATION_FEATURE_SIGNED[j] {
                            let _sign = r.read_flag().map_err(decode_err)?;
                        }
                    }
                }
            }
        }
    }
    Ok(seg)
}

/// Tile info (6.2.15): returns (tile_cols_log2, tile_rows_log2).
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
    let mut tile_rows_log2 = 0u8;
    // Rows are coded only when there is more than one superblock row, and the second bit only
    // when there are more than two (each tile is at least one superblock tall).
    if sb64_rows > 1 && r.read_flag().map_err(decode_err)? {
        tile_rows_log2 = 1;
        if sb64_rows > 2 && r.read_flag().map_err(decode_err)? {
            tile_rows_log2 = 2;
        }
    }
    Ok((tile_cols_log2, tile_rows_log2))
}

/// The largest tile-columns log2 for `sb64_cols` superblock columns: a tile is at least four
/// superblocks wide, and there are at most 64 tiles (6.2.15).
fn max_log2_tile_cols(sb64_cols: u32) -> u8 {
    let mut max_log2 = 1u8;
    while (sb64_cols >> max_log2) >= 4 {
        max_log2 += 1;
    }
    (max_log2 - 1).min(6)
}

/// Frame size with refs (6.2.5): returns (width, height).
fn read_frame_size_with_refs(r: &mut BitReader, _refs: &[u8; 3], session_size: (u32, u32)) -> Result<(u32, u32)> {
    let mut found = false;
    for _ in 0..3 {
        if r.read_flag().map_err(decode_err)? {
            found = true;
            break;
        }
    }
    if !found {
        let width = r.read_bits(16).map_err(decode_err)? + 1;
        let height = r.read_bits(16).map_err(decode_err)? + 1;
        Ok((width, height))
    } else {
        Ok(session_size)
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

impl<A: Accel> Front<A> {
    /// A front end for samples whose first key frame's uncompressed header declares `profile`,
    /// `size` and `bits`, decoding into `accel`'s surfaces.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, _parameter_sets: &[Vec<u8>]) -> Result<Self> {
        Ok(Self { accel, profile, size, bits, refs: [ffi::VA_INVALID_SURFACE; 8], slot_surfaces: [None; 8] })
    }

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
        let info = parse_uncompressed_header(sample, self.size).map_err(decode_err)?;

        if info.seg_enabled {
            return Err(unsupported("VP9 segmentation"));
        }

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
            let frame = self.accel.read(surface).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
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
            filter_level: info.filter_level,
            sharpness_level: info.sharpness_level,
            log2_tile_rows: info.tile_rows_log2,
            log2_tile_columns: info.tile_cols_log2,
            frame_header_length_in_bytes: u8::try_from(info.uncompressed_header_bytes).map_err(|_| decode_err("header too long"))?,
            first_partition_size: info.header_size_in_bytes,
            mb_segment_tree_probs: info.seg_tree_probs,
            segment_pred_probs: info.seg_pred_probs,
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

        let mut seg_param = [ffi::VASegmentParameterVP9::default(); 8];
        seg_param[0].filter_level = [[info.filter_level; 2]; 4];
        let slice = VASliceParameterBufferVP9 {
            slice_data_size: u32::try_from(sample.len()).map_err(|_| decode_err("slice too large"))?,
            slice_data_offset: 0,
            slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
            seg_param,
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
        if info.show_frame {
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

/// Pack VP9 picture parameters bit-fields into `pic_fields` (low bit first).
/// Fields from spec 6.2: subsampling, frame type, show_frame, error resilient, intra only,
/// high precision MV, interp filter, frame parallel decoding, reset frame context,
/// refresh frame context, frame context idx, segmentation enable, temporal update, update map,
/// ref indices and sign biases, lossless.
fn pack_vp9_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.frame_type == 0 || info.intra_only), 1),
        (u32::from(info.frame_type), 1),
        (u32::from(info.show_frame), 1),
        (u32::from(info.error_resilient_mode), 1),
        (u32::from(info.allow_high_precision_mv), 1),
        (u32::from(info.mcomp_filter_type), 3),
        (u32::from(info.frame_parallel_decoding_mode), 1),
        (u32::from(info.reset_frame_context), 2),
        (u32::from(info.refresh_frame_context), 1),
        (u32::from(info.frame_context_idx), 2),
        (u32::from(info.seg_enabled), 1),
        (u32::from(info.seg_temporal_update), 1),
        (u32::from(info.seg_update_map), 1),
        (u32::from(info.ref_frame_idx[0]), 3),
        (u32::from(info.ref_frame_sign_bias[0]), 1),
        (u32::from(info.ref_frame_idx[1]), 3),
        (u32::from(info.ref_frame_sign_bias[1]), 1),
        (u32::from(info.ref_frame_idx[2]), 3),
        (u32::from(info.ref_frame_sign_bias[2]), 1),
        (u32::from(info.lossless), 1), // lossless
    ])
}

#[cfg(test)]
mod tests {
    use super::super::tests::Recorder;
    use super::*;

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
    }

    #[test]
    fn tile_rows_read_the_second_bit_only_past_two_superblock_rows() {
        // One superblock column: no tile-column bits come first.
        let mut one_row = BitReader::new(&[0b1000_0000]);
        assert_eq!(read_tile_info(&mut one_row, 64, 100).unwrap().1, 1, "two rows: one bit only");
        let mut three_rows = BitReader::new(&[0b1100_0000]);
        assert_eq!(read_tile_info(&mut three_rows, 64, 200).unwrap().1, 2, "more than two rows: both bits");
        let mut one_bit = BitReader::new(&[0b1000_0000]);
        assert_eq!(read_tile_info(&mut one_bit, 64, 200).unwrap().1, 1);
        let mut one_sb = BitReader::new(&[]);
        assert_eq!(read_tile_info(&mut one_sb, 64, 64).unwrap(), (0, 0), "one superblock: no bits at all");
    }

    #[test]
    fn vp9_keyframe_header_is_parsed() {
        // A minimal VP9 key frame uncompressed header: profile 0, 8-bit, 320x184,
        // show_existing_frame=0, key frame.
        // Bit layout (MSB first):
        // byte 0: marker(2)=10b | profile_lo(1)=0 | profile_hi(1)=0 | show_existing(1)=0
        //         | frame_type(1)=0 | show_frame(1)=0 | error_resilient(1)=0 | pad(1)=0 → 0x80
        // bytes 1-3: frame sync code 0x49, 0x83, 0x42
        // byte 4: color config: color_space(3)=000 | color_range(1)=0 | pad(4) → 0x00
        // bytes 5-6: width-1 = 319 → 0x01, 0x3F
        // bytes 7-8: height-1 = 183 → 0x00, 0xB7
        // byte 9: render size flag = 0 → 0x00
        // then loop filter, quantisation, segmentation, tile info (skipped, all zeros)
        // then header_size_in_bytes (16 bits) pointing past this header
        let data: &[u8] = &[
            0x80, 0x49, 0x83, 0x42, 0x00,
            // width-1=319 starts at bit 36 (after color_space 3b + color_range 1b in byte 4)
            // byte 4: color_space(3)=000 | color_range(1)=0 | width-1 bits 0-3 = 0000 → 0x00
            // byte 5: width-1 bits 4-11 = 00010011 → 0x13
            // byte 6: width-1 bits 12-15 = 1111 | height-1 bits 0-3 = 0000 → 0xF0
            // byte 7: height-1 bits 4-11 = 00001011 → 0x0B
            // byte 8: height-1 bits 12-15 = 0111 | render_size(1)=0 | pad → 0x70
            0x13, 0xF0, 0x0B, 0x70, // loop filter, quantisation, segmentation, tile info (all zeros, ~4 bytes)
            0x00, 0x00, 0x00, 0x00, // header_size_in_bytes = 15 (bytes 0..14 above)
            0x00, 0x0F,
        ];
        let info = parse_uncompressed_header(data, (320, 184)).unwrap();
        assert_eq!(info.profile, 0);
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 184);
        assert!(!info.show_existing_frame);
        assert_eq!(info.frame_type, 0); // key frame
    }

    #[test]
    fn vp9_show_existing_frame_is_parsed() {
        // show_existing_frame=1, frame_to_show_map_idx=3
        // byte 0: marker(2)=10b | profile_lo(1)=0 | profile_hi(1)=0 | show_existing(1)=1
        //         | frame_to_show_map_idx(3)=011 → 0b10001011 = 0x8B
        let data: &[u8] = &[0x8B];
        let info = parse_uncompressed_header(data, (0, 0)).unwrap();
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
        // A field that no longer fits is dropped (no overflow panic)
        assert_eq!(ffi::pack_bits(&[(1, 32), (1, 1)]), 1);
    }

    #[test]
    fn vp9_pack_vp9_pic_fields_sets_key_frame_flag() {
        let info = FrameInfo {
            profile: 0,
            bit_depth: 8,
            width: 320,
            height: 184,
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type: 0, // key frame
            show_frame: true,
            error_resilient_mode: false,
            intra_only: true,
            ref_frame_idx: [0; 3],
            tile_cols_log2: 0,
            tile_rows_log2: 0,
            filter_level: 0,
            sharpness_level: 0,
            header_size_in_bytes: 0,
            ..Default::default()
        };
        let fields = pack_vp9_pic_fields(&info);
        // bit 0 = intra_only = 1
        assert_eq!(fields & 1, 1, "intra_only flag should be set for key frame");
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
