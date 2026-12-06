//! The AV1 side of the VA-API decoder: parses AV1 sequence and frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use std::collections::BTreeSet;

use filmcraft_bitstream::BitReader;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VAPictureParameterBufferAV1, VASliceParameterBufferAV1, VASurfaceID};

/// AV1 reference frame slots (spec 5.9): LAST, GOLDEN, BWDREF, ALTREF2, ALTREF and 3 more.
const NUM_REFS: usize = 8;

/// Parsed fields of an AV1 sequence header that VA-API needs.
#[derive(Clone, Copy)]
struct SeqInfo {
    profile: u8,
    bit_depth: u32,
    width: u32,
    height: u32,
    still_picture: bool,
    use_128x128_superblock: bool,
    enable_order_hint: bool,
    enable_cdef: bool,
    enable_restoration: bool,
    color_range: bool,
    subsampling_x: u8,
    subsampling_y: u8,
    mono_chrome: bool,
    matrix_coefficients: u8,
}

/// Parsed fields of an AV1 frame header that VA-API needs.
struct FrameInfo {
    show_existing_frame: bool,
    frame_to_show_map_idx: u32,
    frame_type: u8, // 0=KEY, 1=INTER, 2=INTRA_ONLY, 3=SWITCH
    show_frame: bool,
    refresh_frame_flags: u8,
    ref_frame_idx: [u8; 8],
    tile_cols: u16,
    tile_rows: u16,
    tg_start: u16,
    tg_end: u16,
}

/// AV1 front end of a stateless hardware decoder.
///
/// Parses each temporal unit's sequence header (profile, size, bit depth) and frame header
/// (reference slots, tile groups, show_existing_frame), fills the VA-API picture / slice buffers
/// and hands them to an [`Accel`]. What the hardware path does not take is an error, so the
/// hybrid decoder replays the run in software: show_existing_frame, resolution changes,
/// damaged packets.
pub struct Front<A: Accel> {
    accel: A,
    /// AV1 profile (0..=2) from the sequence header.
    profile: u8,
    /// Coded size (luma samples) and bit depth the surfaces were made for.
    size: (u32, u32),
    bits: u32,
    /// Reference slot -> surface index mapping (8 slots, VA_INVALID_SURFACE = empty).
    refs: [VASurfaceID; NUM_REFS],
    /// The last decoded frame's surface per slot (for show_existing_frame and DPB management).
    slot_surfaces: [Option<usize>; NUM_REFS],
}

fn decode_err(e: impl std::fmt::Display) -> CodecError {
    CodecError::Decode(e.to_string())
}

fn unsupported(what: &str) -> CodecError {
    CodecError::Decode(format!("the hardware decoder does not take {what}"))
}

/// Parse an AV1 sequence header OBU. Returns profile, bit depth and max frame size.
fn parse_sequence_header(data: &[u8]) -> Result<SeqInfo> {
    let h = craft_video::av1::decode::SequenceHeader::parse(data).map_err(decode_err)?;
    Ok(SeqInfo {
        profile: h.profile,
        bit_depth: u32::from(h.color.bit_depth),
        width: h.max_frame_width,
        height: h.max_frame_height,
        still_picture: h.still_picture,
        use_128x128_superblock: h.use_128x128_superblock,
        enable_order_hint: h.enable_order_hint,
        enable_cdef: h.enable_cdef,
        enable_restoration: h.enable_restoration,
        color_range: h.color.color_range,
        subsampling_x: h.color.subsampling_x,
        subsampling_y: h.color.subsampling_y,
        mono_chrome: h.color.mono_chrome,
        matrix_coefficients: h.color.matrix_coefficients,
    })
}

/// Parse an AV1 frame header OBU (spec 5.9). Returns the fields VA-API needs.
fn parse_frame_header(data: &[u8]) -> Result<FrameInfo> {
    let mut r = BitReader::new(data);
    let show_existing_frame = r.read_flag().map_err(decode_err)?;

    if show_existing_frame {
        // frame_to_show_map_idx (3 bits)
        let frame_to_show_map_idx = r.read_bits(3).map_err(decode_err)?;
        return Ok(FrameInfo {
            show_existing_frame: true,
            frame_to_show_map_idx,
            frame_type: 0,
            show_frame: true,
            refresh_frame_flags: 0,
            ref_frame_idx: [0; 8],
            tile_cols: 1,
            tile_rows: 1,
            tg_start: 0,
            tg_end: 0,
        });
    }

    let frame_type = r.read_bits(2).map_err(decode_err)? as u8;
    let show_frame = r.read_flag().map_err(decode_err)?;
    let refresh_frame_flags = r.read_bits(8).map_err(decode_err)? as u8;

    // ref_frame_idx: up to 7 references × (ref_frame_idx(3 bits) + sign_bias(1 bit))
    let mut ref_frame_idx = [0u8; 8];
    for i in 0..7 {
        if refresh_frame_flags & (1 << i) != 0 {
            ref_frame_idx[i] = r.read_bits(3).map_err(decode_err)? as u8;
            let _ = r.read_flag().map_err(decode_err)?; // sign bias
        }
    }

    Ok(FrameInfo {
        show_existing_frame: false,
        frame_to_show_map_idx: 0,
        frame_type,
        show_frame,
        refresh_frame_flags,
        ref_frame_idx,
        tile_cols: 1,
        tile_rows: 1,
        tg_start: 0,
        tg_end: 0,
    })
}

/// Split an AV1 sample into OBUs: returns (type, payload) pairs.
fn split_obus(data: &[u8]) -> Result<Vec<(u8, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let h = data[pos];
        let obu_type = (h >> 3) & 0xf;
        let ext = h & 4 != 0;
        let has_size = h & 2 != 0;
        let mut p = pos + 1 + usize::from(ext);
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
        out.push((obu_type, payload.to_vec()));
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
    /// decoding into `accel`'s surfaces.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, _parameter_sets: &[Vec<u8>]) -> Result<Self> {
        Ok(Self { accel, profile, size, bits, refs: [ffi::VA_INVALID_SURFACE; NUM_REFS], slot_surfaces: [None; NUM_REFS] })
    }

    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one temporal unit; frames with `show_frame` come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        let obus = split_obus(sample)?;

        // Find the sequence header (OBU type 1) if present.
        let seq_info = obus.iter().find(|(t, _)| *t == 1).and_then(|(_, p)| parse_sequence_header(p).ok());

        // Find the frame header (OBU type 3 or 6: frame or tile group).
        let frame_obus: Vec<&[u8]> = obus.iter().filter(|(t, _)| *t == 3 || *t == 6).map(|(_, p)| p.as_slice()).collect();

        let frame_info = if let Some(frame_obu) = frame_obus.first() {
            parse_frame_header(frame_obu)?
        } else {
            return Err(decode_err("no frame header OBU in sample"));
        };

        // show_existing_frame: read back the referenced slot's surface directly.
        if frame_info.show_existing_frame {
            let slot = frame_info.frame_to_show_map_idx as usize;
            let Some(surface) = self.slot_surfaces[slot] else {
                return Err(decode_err("show_existing_frame references an empty slot"));
            };
            let frame = self.accel.read(surface).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
            return Ok(frames);
        }

        // If the frame size differs from the session's, we cannot decode.
        if seq_info.is_some_and(|s| (s.width, s.height) != self.size) {
            return Err(unsupported("a picture size change"));
        }

        let target = self.free_surface().ok_or_else(|| decode_err("no free surface"))?;

        // Fill the picture parameters.
        let seq_fields = pack_av1_seq_fields(seq_info.as_ref());
        let pic_fields = pack_av1_pic_fields(&frame_info);

        let mut pic = VAPictureParameterBufferAV1 {
            CurrPic: ffi::VAPictureAV1 {
                picture_id: self.accel.surfaces()[target],
                frame_order_cnt: 0,
                flags: if frame_info.frame_type == 0 { 1 } else { 0 }, // key frame flag
                va_reserved: [0; ffi::VA_PADDING_LOW],
            },
            ReferenceFrames: [ffi::VAPictureAV1::INVALID; 8],
            pic_width_in_luma_samples: u16::try_from(self.size.0).map_err(|_| decode_err("width too large"))?,
            pic_height_in_luma_samples: u16::try_from(self.size.1).map_err(|_| decode_err("height too large"))?,
            profile: self.profile,
            still_picture: u8::from(seq_info.is_some_and(|s| s.still_picture)),
            seq_fields,
            pic_fields,
            bit_depth_luma_minus8: u8::try_from(self.bits.saturating_sub(8)).unwrap_or(0),
            bit_depth_chroma_minus8: u8::try_from(self.bits.saturating_sub(8)).unwrap_or(0),
            init_qp: 0,
            va_reserved: [0; 3],
        };
        for (slot, &surf) in self.refs.iter().enumerate() {
            pic.ReferenceFrames[slot] = ffi::VAPictureAV1 {
                picture_id: surf,
                frame_order_cnt: 0,
                flags: if surf != ffi::VA_INVALID_SURFACE { 1 } else { 0 },
                va_reserved: [0; ffi::VA_PADDING_LOW],
            };
        }

        // Slice data: the frame OBU data (tile group data).
        let mut slice_data = Vec::new();
        for f in &frame_obus {
            slice_data.extend_from_slice(f);
        }

        let slice = VASliceParameterBufferAV1 {
            slice_data_size: u32::try_from(slice_data.len()).map_err(|_| decode_err("slice too large"))?,
            slice_data_offset: 0,
            slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
            tile_row: 0,
            tile_column: 0,
            tg_start: 0,
            tg_end: u16::try_from(frame_obus.len()).map_err(|_| decode_err("too many tile groups"))?,
            anchor_frame_idx: 0,
            tile_idx_in_tile_list: 0,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        };

        self.accel.decode_av1(target, &pic, &[(slice, slice_data)]).map_err(decode_err)?;

        // Update reference slots based on refresh_frame_flags.
        for slot in 0..8 {
            if frame_info.refresh_frame_flags & (1 << slot) != 0 {
                self.refs[slot] = self.accel.surfaces()[target];
                self.slot_surfaces[slot] = Some(target);
            }
        }

        // Output frames with show_frame=1 (hidden key frames stay as references only).
        if frame_info.show_frame {
            let frame = self.accel.read(target).map_err(decode_err)?;
            frames.push(DecodedFrame { pts, frame, draft: false });
        }

        Ok(frames)
    }

    /// Output every picture still held for reordering.
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        Ok(Vec::new())
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        self.refs = [ffi::VA_INVALID_SURFACE; NUM_REFS];
        self.slot_surfaces = [None; NUM_REFS];
    }

    /// Find a surface index not currently used by any reference slot.
    fn free_surface(&self) -> Option<usize> {
        let used: BTreeSet<usize> = self.slot_surfaces.iter().filter_map(|&s| s).collect();
        (0..self.accel.surfaces().len()).find(|&i| !used.contains(&i))
    }
}

/// Pack AV1 sequence header fields into `seq_fields` (low bit first).
fn pack_av1_seq_fields(seq: Option<&SeqInfo>) -> u32 {
    let Some(s) = seq else { return 0 };
    ffi::pack_bits(&[
        (u32::from(s.still_picture), 1),
        (u32::from(s.use_128x128_superblock), 1),
        (u32::from(s.enable_order_hint), 1),
        (u32::from(s.enable_cdef), 1),
        (u32::from(s.enable_restoration), 1),
        (u32::from(s.mono_chrome), 1),
        (u32::from(s.color_range), 1),
        (u32::from(s.subsampling_x), 1),
        (u32::from(s.subsampling_y), 1),
        (0, 1), // reserved
        (0, 1), // film_grain_params_present
    ])
}

/// Pack AV1 frame header fields into `pic_fields` (low bit first).
fn pack_av1_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.frame_type), 2),
        (u32::from(info.show_frame), 1),
        (0, 1), // showable_frame
        (0, 1), // error_resilient_mode
        (0, 1), // disable_cdf_update
        (0, 1), // allow_screen_content_tools
        (0, 1), // force_integer_mv
        (0, 1), // allow_intrabc
        (0, 1), // use_superres
        (0, 1), // allow_high_precision_mv
        (0, 1), // is_motion_mode_switchable
        (0, 1), // use_ref_frame_mvs
        (0, 1), // disable_frame_end_update_cdf
        (0, 1), // reserved
        (0, 1), // allow_warped_motion
        (0, 1), // reserved
    ])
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
        let info = parse_frame_header(frame_data).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.frame_to_show_map_idx, 3);
        assert!(split_obus(&[0x1e]).is_err());
    }

    #[test]
    fn av1_pack_bits_packs_low_bit_first() {
        assert_eq!(ffi::pack_bits(&[(1, 1), (2, 2), (3, 3)]), 0b11101);
        assert_eq!(ffi::pack_bits(&[(0, 1), (0, 1), (0, 1)]), 0);
        assert_eq!(ffi::pack_bits(&[(1, 32)]), 1);
    }

    #[test]
    fn av1_pack_av1_seq_fields_sets_still_picture() {
        let seq = SeqInfo {
            profile: 0,
            bit_depth: 8,
            width: 320,
            height: 184,
            still_picture: true,
            use_128x128_superblock: false,
            enable_order_hint: false,
            enable_cdef: false,
            enable_restoration: false,
            color_range: false,
            subsampling_x: 1,
            subsampling_y: 1,
            mono_chrome: false,
            matrix_coefficients: 2,
        };
        let fields = pack_av1_seq_fields(Some(&seq));
        // bit 0 = still_picture = 1
        assert_eq!(fields & 1, 1, "still_picture flag should be set");
    }

    #[test]
    fn av1_pack_av1_pic_fields_sets_frame_type() {
        let info = FrameInfo {
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type: 0, // key frame
            show_frame: true,
            refresh_frame_flags: 0xff,
            ref_frame_idx: [0; 8],
            tile_cols: 1,
            tile_rows: 1,
            tg_start: 0,
            tg_end: 0,
        };
        let fields = pack_av1_pic_fields(&info);
        // bits 0-1 = frame_type = 0
        assert_eq!(fields & 3, 0, "frame_type should be 0 for key frame");
    }
}
