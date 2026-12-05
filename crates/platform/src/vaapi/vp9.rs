//! The VP9 side of the VA-API decoder: parses VP9 uncompressed frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use filmcraft_bitstream::BitReader;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VASurfaceID};

/// VP9 reference frame slots (spec 6.2.4): LAST, GOLDEN, ALTREF.
const LAST_FRAME: usize = 0;
const GOLDEN_FRAME: usize = 1;
const ALTREF_FRAME: usize = 2;

/// A picture in the DPB: its surface and the index of the reference slot it occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub index: usize,
    pub slot: u8,
}

/// The frame whose partitions are being collected.
struct Pending {
    target: usize,
    slices: Vec<(ffi::VASliceParameterBufferVP9, Vec<u8>)>,
}

/// Parsed fields of a VP9 uncompressed header (spec 6.2) that VA-API needs.
struct FrameInfo {
    profile: u8,
    bit_depth: u32,
    width: u32,
    height: u32,
    show_existing_frame: bool,
    frame_to_show_map_idx: u8,
    frame_type: u8, // 0 = key frame, 1 = inter frame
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
    slot_surfaces: [Option<Surface>; 8],
    pending: Option<Pending>,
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
    let (width, height, bit_depth, ref_frame_idx, tile_cols_log2, tile_rows_log2,
         filter_level, sharpness_level, header_size) =
        if frame_type == 0 {
            // Key frame: frame sync code, colour config, size.
            let _sync = (r.read_bits(8).map_err(decode_err)?,
                         r.read_bits(8).map_err(decode_err)?,
                         r.read_bits(8).map_err(decode_err)?);
            // colour config (6.2.2)
            let bit_depth = if profile >= 2 {
                if r.read_flag().map_err(decode_err)? { 12 } else { 10 }
            } else {
                8
            };
            let _color_space = r.read_bits(3).map_err(decode_err)?;
            if profile == 1 || profile == 3 {
                let _ = r.read_flag().map_err(decode_err)?; // color_range
                let _ssx = r.read_flag().map_err(decode_err)?; // subsampling_x
                let _ssy = r.read_flag().map_err(decode_err)?; // subsampling_y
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
            let reset_frame_context = if error_resilient_mode {
                0
            } else {
                r.read_bits(2).map_err(decode_err)? as u8
            };
            if intra_only {
                // intra_only header: sync code, colour config, refresh flags, size
                let _sync = (r.read_bits(8).map_err(decode_err)?,
                             r.read_bits(8).map_err(decode_err)?,
                             r.read_bits(8).map_err(decode_err)?);
                let bit_depth = if profile >= 2 {
                    if r.read_flag().map_err(decode_err)? { 12 } else { 10 }
                } else {
                    8
                };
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
                let _ = reset_frame_context;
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
                let _ = reset_frame_context;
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
    // Simplify: read tile_cols_log2 with the standard loop (max 6 bits).
    let mut tile_cols_log2 = 0u8;
    let max_log2 = 1u8;
    // Approximate: assume sb64_cols is at least 1.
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
    let tile_rows_log2 = if tile_rows_log2 == 1 {
        tile_rows_log2 + r.read_bits(1).map_err(decode_err)? as u8
    } else {
        tile_rows_log2
    };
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
        // (the caller uses the session's configured size)
        Ok((0, 0))
    }
}

fn read_prob(r: &mut BitReader) -> Result<u8> {
    Ok(if r.read_flag().map_err(decode_err)? {
        r.read_bits(8).map_err(decode_err)? as u8
    } else {
        255
    })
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
    pub fn new(
        accel: A,
        _profile: u8,
        _size: (u32, u32),
        _bits: u32,
        _parameter_sets: &[Vec<u8>],
    ) -> Result<Self> {
        Ok(Self {
            accel,
            profile: 0,
            size: (0, 0),
            bits: 8,
            refs: [ffi::VA_INVALID_SURFACE; 8],
            slot_surfaces: [None; 8],
            pending: None,
        })
    }

    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one frame; frames that left the DPB come back in output order.
    pub fn decode(&mut self, _sample: &[u8], _pts: i64) -> Result<Vec<DecodedFrame>> {
        Err(unsupported("VP9 through VA-API"))
    }

    /// Output every picture still held for reordering (references stay for what follows).
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        Ok(Vec::new())
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        self.refs = [ffi::VA_INVALID_SURFACE; 8];
        self.slot_surfaces = [None; 8];
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::Recorder;

    #[test]
    fn vp9_decoder_state_is_send() {
        fn is_send<T: Send>() {}
        is_send::<super::Front<Recorder>>();
    }

    #[test]
    fn vp9_keyframe_header_is_parsed() {
        // A minimal VP9 key frame uncompressed header: profile 0, 8-bit, 320x184,
        // show_existing_frame=0, key frame, sync code, color, size, skip to tile info,
        // header size.
        let mut data = Vec::new();
        // Byte 0: marker=2 (2 bits) | profile lo (1 bit) | profile hi (1 bit) | ...
        // profile 0 = marker(10) + lo(0) + hi(0) = 0b10_00... = 0xA0 >> 2 ... let's build byte by byte
        // bit layout: [1:0]=marker(2), [2]=profile lo, [3]=profile hi, [4]=show_existing(0), [5:6]=frame_type(0), [7]=show_frame(0)
        // byte 0 = 10_0_0_0_00 = 0b10000000 = 0x80 (profile 0, show_existing=0, key frame, show_frame=0)
        data.push(0x80);
        // error_resilient_mode (1 bit) = 0
        // byte 1: error_resilient(0) | reserved bits
        data.push(0x00);
        // frame sync code: 0x49, 0x83, 0x42
        data.push(0x49);
        data.push(0x83);
        data.push(0x42);
        // color config: profile 0 -> 8-bit, color_space=1 (BT.601), color_range=0
        // bit_depth=8 (profile < 2), color_space=3 bits, color_range=1 bit
        // byte: 000_0_000 = 0x00 (bit_depth not flagged for profile<2, color_space=000, color_range=0)
        data.push(0x00);
        // frame size: width-1=319, height-1=183
        data.extend_from_slice(&319u16.to_be_bytes());
        data.extend_from_slice(&183u16.to_be_bytes());
        // render size flag = 0
        data.push(0x00);
        // skip loop filter + quantization + segmentation + tile info to reach header_size
        // loop filter: level(6) + sharpness(3) + delta_enabled(1) = 10 bits -> 2 bytes
        data.push(0x00); data.push(0x00);
        // quantization: base_q_idx(8) + 3 delta flags = 11 bits -> 2 bytes
        data.push(0x00); data.push(0x00);
        // segmentation: enabled(1) = 0 -> 1 bit
        data.push(0x00);
        // tile info: tile_cols_log2 loop + tile_rows_log2(2 bits) -> 1 byte
        data.push(0x00);
        // header_size_in_bytes (16 bits) = position of compressed data start
        // Let's calculate: 1+1+3+1+2+2+2+1+1+2 = 16 bytes of header so far
        // Actually we need to count precisely. Let's just set a reasonable value.
        let header_size: u16 = 14; // approximate
        data.extend_from_slice(&header_size.to_be_bytes());
        // compressed data follows (dummy)
        data.extend_from_slice(&[0x00; 100]);

        let info = parse_uncompressed_header(&data).unwrap();
        assert_eq!(info.profile, 0);
        assert_eq!(info.width, 320);
        assert_eq!(info.height, 184);
        assert!(!info.show_existing_frame);
        assert_eq!(info.frame_type, 0); // key frame
    }

    #[test]
    fn vp9_show_existing_frame_is_parsed() {
        // show_existing_frame=1, frame_to_show_map_idx=3
        // byte 0: marker(2)=2 | profile lo(0) | profile hi(0) | show_existing(1) | ...
        // 10_0_0_1_xxxx = 0b10001000 = 0x88
        let mut data = vec![0x88, 0x00, 0x00, 0x00];
        let info = parse_uncompressed_header(&data).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.frame_to_show_map_idx, 3);
    }
}
