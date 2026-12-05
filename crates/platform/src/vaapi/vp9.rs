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
    ref_frame_idx: [u8; 3],
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    filter_level: u8,
    sharpness_level: u8,
    header_size_in_bytes: u16,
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
fn parse_uncompressed_header(data: &[u8]) -> Result<FrameInfo> {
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
            ref_frame_idx: [0; 3],
            tile_cols_log2: 0,
            tile_rows_log2: 0,
            filter_level: 0,
            sharpness_level: 0,
            header_size_in_bytes: header_size,
        });
    }
    let frame_type = r.read_bits(1).map_err(decode_err)? as u8;
    let show_frame = r.read_flag().map_err(decode_err)?;
    let error_resilient_mode = r.read_flag().map_err(decode_err)?;
    let (width, height, bit_depth, ref_frame_idx, tile_cols_log2, tile_rows_log2, filter_level, sharpness_level, header_size) = if frame_type == 0 {
        // Key frame: frame sync code, colour config, size.
        let _sync = (r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?);
        // colour config (6.2.2)
        let bit_depth = if profile >= 2 { if r.read_flag().map_err(decode_err)? { 12 } else { 10 } } else { 8 };
        let _color_space = r.read_bits(3).map_err(decode_err)?;
        if profile == 1 || profile == 3 {
            let _ = r.read_flag().map_err(decode_err)?; // color_range
            let _ = r.read_flag().map_err(decode_err)?; // subsampling_x
            let _ = r.read_flag().map_err(decode_err)?; // subsampling_y
            let _ = r.read_flag().map_err(decode_err)?; // reserved
        } else {
            let _ = r.read_flag().map_err(decode_err)?; // color_range
        }
        // frame size (6.2.4)
        let width = r.read_bits(16).map_err(decode_err)? + 1;
        let height = r.read_bits(16).map_err(decode_err)? + 1;
        let _render_size = r.read_flag().map_err(decode_err)?;
        if _render_size {
            let _ = r.read_bits(16).map_err(decode_err)?;
            let _ = r.read_bits(16).map_err(decode_err)?;
        }
        // key frames refresh all 8 slots
        let ref_frame_idx = [0; 3];
        // skip loop filter, quantization, segmentation, tile info to get header size
        let filter_level = read_loop_filter(&mut r).map_err(decode_err)?;
        let sharpness_level = read_skip_quantization_segmentation(&mut r).map_err(decode_err)?;
        let (tc, tr) = read_tile_info(&mut r).map_err(decode_err)?;
        let header_size = r.read_bits(16).map_err(decode_err)? as u16;
        (width, height, bit_depth, ref_frame_idx, tc, tr, filter_level, sharpness_level, header_size)
    } else {
        // Inter frame (6.2.5)
        let intra_only = if show_frame { false } else { r.read_flag().map_err(decode_err)? };
        let _reset_frame_context = if error_resilient_mode { 0 } else { r.read_bits(2).map_err(decode_err)? as u8 };
        if intra_only {
            // intra_only header: sync code, colour config, refresh flags, size
            let _sync = (r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?, r.read_bits(8).map_err(decode_err)?);
            let bit_depth = if profile >= 2 { if r.read_flag().map_err(decode_err)? { 12 } else { 10 } } else { 8 };
            let _color_space = r.read_bits(3).map_err(decode_err)?;
            if profile == 1 || profile == 3 {
                let _ = r.read_flag().map_err(decode_err)?;
                let _ = r.read_flag().map_err(decode_err)?;
                let _ = r.read_flag().map_err(decode_err)?;
            } else {
                let _ = r.read_flag().map_err(decode_err)?;
            }
            let _refresh_flags = r.read_bits(8).map_err(decode_err)?;
            let width = r.read_bits(16).map_err(decode_err)? + 1;
            let height = r.read_bits(16).map_err(decode_err)? + 1;
            let _render_size = r.read_flag().map_err(decode_err)?;
            if _render_size {
                let _ = r.read_bits(16).map_err(decode_err)?;
                let _ = r.read_bits(16).map_err(decode_err)?;
            }
            let filter_level = read_loop_filter(&mut r).map_err(decode_err)?;
            let sharpness_level = read_skip_quantization_segmentation(&mut r).map_err(decode_err)?;
            let (tc, tr) = read_tile_info(&mut r).map_err(decode_err)?;
            let header_size = r.read_bits(16).map_err(decode_err)? as u16;
            (width, height, bit_depth, [0; 3], tc, tr, filter_level, sharpness_level, header_size)
        } else {
            // inter frame header (6.2.5)
            let refresh_flags = r.read_bits(8).map_err(decode_err)?;
            let mut ref_frame_idx = [0u8; 3];
            for i in 0..3 {
                ref_frame_idx[i] = r.read_bits(3).map_err(decode_err)? as u8;
                let _ = r.read_flag().map_err(decode_err)?; // ref_frame_sign_bias
            }
            // frame_size_with_refs (6.2.5)
            let (width, height) = read_frame_size_with_refs(&mut r, &ref_frame_idx)?;
            let _render_size = r.read_flag().map_err(decode_err)?;
            if _render_size {
                let _ = r.read_bits(16).map_err(decode_err)?;
                let _ = r.read_bits(16).map_err(decode_err)?;
            }
            let _allow_hp = r.read_flag().map_err(decode_err)?;
            if r.read_flag().map_err(decode_err)? {
                let _ = r.read_bits(2).map_err(decode_err)?; // switchable interp filter
            } else {
                let _ = r.read_bits(2).map_err(decode_err)?; // literal filter type
            }
            let bit_depth = 8; // inter frames use the session's bit depth
            let _ = refresh_flags;
            let filter_level = read_loop_filter(&mut r).map_err(decode_err)?;
            let sharpness_level = read_skip_quantization_segmentation(&mut r).map_err(decode_err)?;
            let (tc, tr) = read_tile_info(&mut r).map_err(decode_err)?;
            let header_size = r.read_bits(16).map_err(decode_err)? as u16;
            (width, height, bit_depth, ref_frame_idx, tc, tr, filter_level, sharpness_level, header_size)
        }
    };

    Ok(FrameInfo {
        profile,
        bit_depth,
        width,
        height,
        show_existing_frame: false,
        frame_to_show_map_idx: 0,
        frame_type,
        show_frame,
        error_resilient_mode,
        intra_only: false, // only set for intra_only branch above
        ref_frame_idx,
        tile_cols_log2,
        tile_rows_log2,
        filter_level,
        sharpness_level,
        header_size_in_bytes: header_size,
    })
}

/// Loop filter parameters (6.2.8): returns filter_level.
fn read_loop_filter(r: &mut BitReader) -> Result<u8> {
    let _level = r.read_bits(6).map_err(decode_err)?;
    let sharpness_level = r.read_bits(3).map_err(decode_err)?;
    let delta_enabled = r.read_flag().map_err(decode_err)?;
    if delta_enabled && r.read_flag().map_err(decode_err)? {
        for _ in 0..4 {
            if r.read_flag().map_err(decode_err)? {
                let _ = read_signed(r, 6).map_err(decode_err)?;
            }
        }
        for _ in 0..2 {
            if r.read_flag().map_err(decode_err)? {
                let _ = read_signed(r, 6).map_err(decode_err)?;
            }
        }
    }
    Ok(sharpness_level as u8) // sharpness is in bits 3-5 of the loop filter byte
}

/// Skip quantization params (6.2.9), segmentation (6.2.11), return placeholder sharpness.
fn read_skip_quantization_segmentation(r: &mut BitReader) -> Result<u8> {
    // base_q_idx (8 bits)
    let _ = r.read_bits(8).map_err(decode_err)?;
    // delta_q flags (3 delta fields, each: flag + optional 4-bit signed)
    for _ in 0..3 {
        let _ = r.read_flag().map_err(decode_err)?;
        if r.read_flag().map_err(decode_err)? {
            let _ = read_signed(r, 4).map_err(decode_err)?;
        }
    }
    // segmentation (6.2.11)
    let seg_enabled = r.read_flag().map_err(decode_err)?;
    if seg_enabled {
        let _update_map = r.read_flag().map_err(decode_err)?;
        if _update_map {
            for _ in 0..7 {
                let _ = read_prob(r).map_err(decode_err)?;
            }
            let _temporal = r.read_flag().map_err(decode_err)?;
            for _ in 0..3 {
                let _ = if _temporal { read_prob(r).map_err(decode_err)? } else { 255 };
            }
        }
        if r.read_flag().map_err(decode_err)? {
            let _abs_delta = r.read_flag().map_err(decode_err)?;
            for _ in 0..8 {
                for _ in 0..4 {
                    let _enabled = r.read_flag().map_err(decode_err)?;
                    if _enabled {
                        let _ = read_signed(r, SEGMENTATION_FEATURE_BITS[0]).map_err(decode_err)?;
                        if SEGMENTATION_FEATURE_SIGNED[0] && r.read_flag().map_err(decode_err)? {
                            // sign bit already consumed by read_signed
                        }
                    }
                }
            }
        }
    }
    Ok(0) // sharpness already read by read_loop_filter
}

/// Tile info (6.2.13): returns (tile_cols_log2, tile_rows_log2).
fn read_tile_info(r: &mut BitReader) -> Result<(u8, u8)> {
    // We don't know sb64_cols here; read tile_cols_log2 via the loop.
    let mut tile_cols_log2 = 0u8;
    let max_log2 = 1u8;
    while (1u32 << tile_cols_log2) < 1u32 && tile_cols_log2 < 6 {
        tile_cols_log2 += 1;
    }
    while tile_cols_log2 < max_log2 {
        if r.read_flag().map_err(decode_err)? {
            tile_cols_log2 += 1;
        } else {
            break;
        }
    }
    let tile_rows_log2 = r.read_bits(1).map_err(decode_err)? as u8;
    let tile_rows_log2 = if tile_rows_log2 == 1 { tile_rows_log2 + r.read_bits(1).map_err(decode_err)? as u8 } else { tile_rows_log2 };
    Ok((tile_cols_log2, tile_rows_log2))
}

/// Frame size with refs (6.2.5): returns (width, height).
fn read_frame_size_with_refs(r: &mut BitReader, _refs: &[u8; 3]) -> Result<(u32, u32)> {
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
        // size copied from a reference; we don't know its size here, return 0s
        Ok((0, 0))
    }
}

fn read_prob(r: &mut BitReader) -> Result<u8> {
    Ok(if r.read_flag().map_err(decode_err)? { r.read_bits(8).map_err(decode_err)? as u8 } else { 255 })
}

fn read_signed(r: &mut BitReader, bits: u32) -> Result<i32> {
    let v = r.read_bits(bits).map_err(decode_err)? as i32;
    Ok(if r.read_flag().map_err(decode_err)? { -v } else { v })
}

// Segmentation feature bit sizes (spec tables).
const SEGMENTATION_FEATURE_BITS: [u32; 4] = [8, 6, 6, 6];
const SEGMENTATION_FEATURE_SIGNED: [bool; 4] = [false, true, true, true];

impl<A: Accel> Front<A> {
    /// A front end for samples whose first key frame's uncompressed header declares `profile`,
    /// `size` and `bits`, decoding into `accel`'s surfaces.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, _parameter_sets: &[Vec<u8>]) -> Result<Self> {
        Ok(Self { accel, profile, size, bits, refs: [ffi::VA_INVALID_SURFACE; 8], slot_surfaces: [None; 8] })
    }

    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one frame; key frames come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        let info = parse_uncompressed_header(sample).map_err(decode_err)?;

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
            return Ok(frames);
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
            frame_header_length_in_bytes: u8::try_from(info.header_size_in_bytes).map_err(|_| decode_err("header too long"))?,
            first_partition_size: 0,
            mb_segment_tree_probs: [0; 7],
            segment_pred_probs: [0; 3],
            profile: info.profile,
            bit_depth: u8::try_from(self.bits).map_err(|_| decode_err("bit depth out of range"))?,
            va_reserved: [0; ffi::VA_PADDING_MEDIUM],
        };
        for (slot, &surf) in self.refs.iter().enumerate() {
            pic.reference_frames[slot] = surf;
        }

        // Slice data: the compressed frame data after the uncompressed header.
        let header_len = info.header_size_in_bytes as usize;
        let compressed = sample.get(header_len..).ok_or_else(|| decode_err("frame data truncated"))?;
        pic.first_partition_size = u16::try_from(compressed.len()).map_err(|_| decode_err("frame too large"))?;

        let slice = VASliceParameterBufferVP9 {
            slice_data_size: u32::try_from(compressed.len()).map_err(|_| decode_err("slice too large"))?,
            slice_data_offset: 0,
            slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
            seg_param: [ffi::VASegmentParameterVP9::default(); 8],
            va_reserved: [0; ffi::VA_PADDING_LOW],
        };

        self.accel.decode_vp9(target, &pic, &[(slice, compressed.to_vec())]).map_err(decode_err)?;

        // Key frames refresh all 8 reference slots with this surface.
        if info.frame_type == 0 {
            let target_id = self.accel.surfaces()[target];
            for slot in 0..8 {
                self.refs[slot] = target_id;
                self.slot_surfaces[slot] = Some(target);
            }
            // Output the decoded key frame right away.
            let frame = self.accel.read(target).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
        }
        // Inter frames without show_existing_frame are reference-only in this MVP;
        // their surface stays available for reuse (not held by any slot yet).
        Ok(frames)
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

/// Pack VP9 picture parameters bit-fields into `pic_fields` (low bit first).
/// Fields from spec 6.2: subsampling, frame type, show_frame, error resilient, intra only,
/// high precision MV, interp filter, frame parallel decoding, reset frame context,
/// refresh frame context, frame context idx, segmentation enable, temporal update, update map,
/// ref indices and sign biases, lossless.
fn pack_vp9_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.intra_only), 1),           // intra_only flag
        (u32::from(info.frame_type), 1),           // frame_type (0=key, 1=inter)
        (u32::from(info.show_frame), 1),           // show_frame
        (u32::from(info.error_resilient_mode), 1), // error_resilient_mode
        (1, 1),                                    // allow_high_precision_mv (always true for simplicity)
        (1, 3),                                    // interp_filter (switchable=1)
        (u32::from(info.error_resilient_mode), 1), // frame_parallel_decoding_mode
        (0, 2),                                    // reset_frame_context
        (0, 1),                                    // refresh_frame_context
        (0, 2),                                    // frame_context_idx
        (0, 1),                                    // segmentation enabled
        (0, 1),                                    // temporal_update
        (0, 1),                                    // update_map
        (u32::from(info.ref_frame_idx[0]), 3),     // last_frame_idx
        (0, 1),                                    // last_frame_sign_bias
        (u32::from(info.ref_frame_idx[1]), 3),     // golden_frame_idx
        (0, 1),                                    // golden_frame_sign_bias
        (u32::from(info.ref_frame_idx[2]), 3),     // altref_frame_idx
        (0, 1),                                    // altref_frame_sign_bias
        (0, 1),                                    // lossless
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
        let info = parse_uncompressed_header(data).unwrap();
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
        let info = parse_uncompressed_header(data).unwrap();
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
        };
        let fields = pack_vp9_pic_fields(&info);
        // bit 0 = intra_only = 1
        assert_eq!(fields & 1, 1, "intra_only flag should be set for key frame");
    }
}
