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
struct FrameInfo {
    show_existing_frame: bool,
    frame_to_show_map_idx: u32,
    frame_type: u8, // 0=KEY, 1=INTER, 2=INTRA_ONLY, 3=SWITCH
    show_frame: bool,
    showable_frame: bool,
    error_resilient_mode: bool,
    disable_cdf_update: bool,
    allow_screen_content_tools: bool,
    force_integer_mv: bool,
    refresh_frame_flags: u8,
    /// The coded picture size from this frame's own header (`frame_size`), not the sequence's
    /// maximum: a frame may override it smaller.
    frame_width: u32,
    frame_height: u32,
}

/// AV1 spec constants the header parser needs.
const KEY_FRAME: u8 = 0;
const INTRA_ONLY_FRAME: u8 = 2;
const SWITCH_FRAME: u8 = 3;
const SELECT_SCREEN_CONTENT_TOOLS: u32 = 2;
const SELECT_INTEGER_MV: u32 = 2;
const PRIMARY_REF_NONE: u32 = 7;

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
    seq: Option<SequenceHeader>,
    /// Reference slot -> surface index mapping (8 slots, VA_INVALID_SURFACE = empty).
    refs: [VASurfaceID; NUM_REFS],
    /// The last decoded frame's surface per slot (for show_existing_frame and DPB management).
    slot_surfaces: [Option<usize>; NUM_REFS],
    slot_is_key: [bool; NUM_REFS],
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

/// Parse an AV1 frame header OBU (spec 5.9.2) up to its coded size. Returns the fields VA-API
/// needs. `temporal_id` / `spatial_id` come from the OBU extension header and select the buffer
/// removal times to skip.
fn parse_frame_header(data: &[u8], seq: &SequenceHeader, temporal_id: u8, spatial_id: u8) -> Result<FrameInfo> {
    let mut r = BitReader::new(data);
    if seq.reduced_still_picture_header {
        return Ok(FrameInfo {
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type: KEY_FRAME,
            show_frame: true,
            showable_frame: false,
            error_resilient_mode: false,
            disable_cdf_update: false,
            allow_screen_content_tools: false,
            force_integer_mv: true,
            refresh_frame_flags: 0xff,
            frame_width: seq.max_frame_width,
            frame_height: seq.max_frame_height,
        });
    }
    let show_existing_frame = r.read_flag().map_err(decode_err)?;
    if show_existing_frame {
        // frame_to_show_map_idx (3 bits); the shown picture keeps the session's size.
        let frame_to_show_map_idx = r.read_bits(3).map_err(decode_err)?;
        return Ok(FrameInfo {
            show_existing_frame: true,
            frame_to_show_map_idx,
            frame_type: KEY_FRAME,
            show_frame: true,
            showable_frame: false,
            error_resilient_mode: false,
            disable_cdf_update: false,
            allow_screen_content_tools: false,
            force_integer_mv: false,
            refresh_frame_flags: 0,
            frame_width: seq.max_frame_width,
            frame_height: seq.max_frame_height,
        });
    }

    let frame_type = r.read_bits(2).map_err(decode_err)? as u8;
    let frame_is_intra = frame_type == KEY_FRAME || frame_type == INTRA_ONLY_FRAME;
    let show_frame = r.read_flag().map_err(decode_err)?;
    if show_frame && seq.decoder_model_info_present && !seq.equal_picture_interval {
        r.read_bits(seq.frame_presentation_time_length_minus_1 + 1).map_err(decode_err)?;
    }
    let showable_frame = if show_frame { frame_type != KEY_FRAME } else { r.read_flag().map_err(decode_err)? };
    let error_resilient_mode = if frame_type == SWITCH_FRAME || (frame_type == KEY_FRAME && show_frame) { true } else { r.read_flag().map_err(decode_err)? };
    let disable_cdf_update = r.read_flag().map_err(decode_err)?;
    let allow_screen_content_tools = if seq.seq_force_screen_content_tools == SELECT_SCREEN_CONTENT_TOOLS {
        r.read_flag().map_err(decode_err)?
    } else {
        seq.seq_force_screen_content_tools != 0
    };
    let force_integer_mv = if allow_screen_content_tools {
        if seq.seq_force_integer_mv == SELECT_INTEGER_MV { r.read_flag().map_err(decode_err)? } else { seq.seq_force_integer_mv != 0 }
    } else {
        false
    };
    // An intra frame never uses motion vectors.
    let force_integer_mv = force_integer_mv || frame_is_intra;

    // current_frame_id
    if seq.frame_id_numbers_present {
        let id_len = seq.additional_frame_id_length_minus_1 + seq.delta_frame_id_length_minus_2 + 3;
        r.read_bits(id_len).map_err(decode_err)?;
    }

    let frame_size_override_flag = if frame_type == SWITCH_FRAME { true } else { r.read_flag().map_err(decode_err)? };
    let _order_hint = if seq.enable_order_hint { r.read_bits(seq.order_hint_bits).map_err(decode_err)? } else { 0 };
    let _primary_ref_frame = if frame_is_intra || error_resilient_mode { PRIMARY_REF_NONE } else { r.read_bits(3).map_err(decode_err)? };

    // buffer_removal_times: one per operating point that applies to this layer.
    if seq.decoder_model_info_present && r.read_flag().map_err(decode_err)? {
        for op in 0..=seq.operating_points_cnt_minus_1 {
            if seq.decoder_model_present_for_this_op[op] {
                let idc = seq.operating_point_idc[op];
                let in_t = (idc >> u32::from(temporal_id)) & 1;
                let in_s = (idc >> (u32::from(spatial_id) + 8)) & 1;
                if idc == 0 || (in_t == 1 && in_s == 1) {
                    r.read_bits(seq.buffer_removal_time_length_minus_1 + 1).map_err(decode_err)?;
                }
            }
        }
    }

    let refresh_frame_flags =
        if frame_type == SWITCH_FRAME || (frame_type == KEY_FRAME && show_frame) { 0xff } else { r.read_bits(8).map_err(decode_err)? as u8 };

    // ref_order_hint[ ] of an error-resilient frame.
    if (!frame_is_intra || refresh_frame_flags != 0xff) && error_resilient_mode && seq.enable_order_hint {
        for _ in 0..8 {
            r.read_bits(seq.order_hint_bits).map_err(decode_err)?;
        }
    }

    // The coded size this picture actually signals (frame_size / frame_size_with_refs).
    let (frame_width, frame_height) = if frame_is_intra {
        frame_size(&mut r, seq, frame_size_override_flag)?
    } else {
        // frame_refs_short_signaling, ref_frame_idx[ ] and the frame-id deltas.
        let mut short = false;
        if seq.enable_order_hint {
            short = r.read_flag().map_err(decode_err)?;
            if short {
                r.read_bits(3).map_err(decode_err)?;
                r.read_bits(3).map_err(decode_err)?;
            }
        }
        for _ in 0..REFS_PER_FRAME {
            if !short {
                r.read_bits(3).map_err(decode_err)?;
            }
            if seq.frame_id_numbers_present {
                r.read_bits(seq.delta_frame_id_length_minus_2 + 2).map_err(decode_err)?;
            }
        }
        if frame_size_override_flag && !error_resilient_mode {
            // frame_size_with_refs( ): a reference's size or an explicit one. Every decoded
            // reference is at the session size, so a copied size is the session size.
            let mut from_ref = false;
            for _ in 0..REFS_PER_FRAME {
                if r.read_flag().map_err(decode_err)? {
                    from_ref = true;
                    break;
                }
            }
            if from_ref {
                superres_params(&mut r, seq)?;
                (seq.max_frame_width, seq.max_frame_height)
            } else {
                frame_size(&mut r, seq, true)?
            }
        } else {
            frame_size(&mut r, seq, frame_size_override_flag)?
        }
    };

    Ok(FrameInfo {
        show_existing_frame: false,
        frame_to_show_map_idx: 0,
        frame_type,
        show_frame,
        showable_frame,
        error_resilient_mode,
        disable_cdf_update,
        allow_screen_content_tools,
        force_integer_mv,
        refresh_frame_flags,
        frame_width,
        frame_height,
    })
}

/// frame_size( ) and superres_params( ): the coded picture size. Super-resolution is not taken
/// (the picture buffer is always described without it).
fn frame_size(r: &mut BitReader, seq: &SequenceHeader, override_flag: bool) -> Result<(u32, u32)> {
    let width = if override_flag { r.read_bits(seq.frame_width_bits).map_err(decode_err)? + 1 } else { seq.max_frame_width };
    let height = if override_flag { r.read_bits(seq.frame_height_bits).map_err(decode_err)? + 1 } else { seq.max_frame_height };
    superres_params(r, seq)?;
    Ok((width, height))
}

/// superres_params( ): a super-resolved picture is coded narrower than it is displayed.
fn superres_params(r: &mut BitReader, seq: &SequenceHeader) -> Result<()> {
    if seq.enable_superres && r.read_flag().map_err(decode_err)? {
        return Err(unsupported("AV1 super-resolution"));
    }
    Ok(())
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
    /// decoding into `accel`'s surfaces.
    pub fn new(accel: A, profile: u8, size: (u32, u32), bits: u32, parameter_sets: &[Vec<u8>]) -> Result<Self> {
        let mut seq = None;
        for ps in parameter_sets {
            if let Ok(obus) = split_obus(ps)
                && let Some(obu) = obus.iter().find(|o| o.ty == 1)
            {
                seq = Some(parse_sequence_header(obu.payload)?);
                break;
            }
        }
        Ok(Self { accel, profile, size, bits, seq, refs: [ffi::VA_INVALID_SURFACE; NUM_REFS], slot_surfaces: [None; NUM_REFS], slot_is_key: [false; NUM_REFS] })
    }

    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one temporal unit; frames with `show_frame` come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        let obus = split_obus(sample)?;

        // Find the sequence header (OBU type 1) if present and validate against the session.
        if let Some(obu) = obus.iter().find(|o| o.ty == 1) {
            let s = parse_sequence_header(obu.payload)?;
            if s.profile != self.profile
                || u32::from(s.color.bit_depth) != self.bits
                || (s.max_frame_width, s.max_frame_height) != self.size
                || s.film_grain_params_present
            {
                return Err(unsupported("AV1 sequence header format change"));
            }
            self.seq = Some(s);
        }
        // Reject multi-frame temporal units so HybridDecoder handles hidden/alt-ref chains in software.
        let frame_header_count = obus.iter().filter(|o| o.ty == 3 || o.ty == 6).count();
        if frame_header_count > 1 {
            return Err(unsupported("multi-frame AV1 temporal unit"));
        }

        // A frame header cannot be read without the sequence header that defines its layout.
        let Some(seq_info) = self.seq.as_ref() else {
            return Err(unsupported("AV1 without a sequence header"));
        };

        let frame_info = if let Some(obu) = obus.iter().find(|o| o.ty == 3 || o.ty == 6) {
            parse_frame_header(obu.payload, seq_info, obu.temporal_id, obu.spatial_id)?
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
            if self.slot_is_key[slot] {
                self.refs = [self.refs[slot]; NUM_REFS];
                self.slot_surfaces = [Some(surface); NUM_REFS];
                self.slot_is_key = [true; NUM_REFS];
            }
            return Ok(frames);
        }

        // The frame's own header may override the sequence's maximum smaller; the session was
        // made for `self.size`, so a different coded size has to go to software.
        if (frame_info.frame_width, frame_info.frame_height) != self.size {
            return Err(unsupported("a picture size change"));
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
            tile_cols: 1,
            tile_rows: 1,
            pic_info_fields: pack_av1_pic_fields(&frame_info),
            superres_scale_denominator: 8,
            ..VADecPictureParameterBufferAV1::default()
        };
        pic.loop_restoration_fields = 0;

        // Collect tile group / frame OBUs and build per-tile slice parameters.
        let tile_obus: Vec<(u8, &[u8])> = obus.iter().filter(|o| o.ty == 4 || o.ty == 6).map(|o| (o.ty, o.payload)).collect();
        if tile_obus.is_empty() {
            return Err(decode_err("no tile group OBU in sample"));
        }
        let mut slices = Vec::new();
        for (obu_type, payload) in tile_obus {
            let parsed = if obu_type == 4 {
                parse_tile_group_slices(payload, 1, 1)?
            } else {
                vec![VASliceParameterBufferAV1 {
                    slice_data_size: u32::try_from(payload.len()).map_err(|_| decode_err("slice too large"))?,
                    slice_data_offset: 0,
                    slice_data_flag: ffi::VA_SLICE_DATA_FLAG_ALL,
                    tile_row: 0,
                    tile_column: 0,
                    tg_start: 0,
                    tg_end: 0,
                    anchor_frame_idx: 0,
                    tile_idx_in_tile_list: 0,
                    va_reserved: [0; ffi::VA_PADDING_LOW],
                }]
            };
            for s in parsed {
                slices.push((s, payload));
            }
        }

        self.accel.decode_av1(target, &pic, &slices).map_err(decode_err)?;

        // Update reference slots based on refresh_frame_flags.
        for slot in 0..8 {
            if frame_info.refresh_frame_flags & (1 << slot) != 0 {
                self.refs[slot] = self.accel.surfaces()[target];
                self.slot_surfaces[slot] = Some(target);
                self.slot_is_key[slot] = frame_info.frame_type == 0;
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
        self.slot_is_key = [false; NUM_REFS];
    }

    /// Find a surface index not currently used by any reference slot.
    fn free_surface(&self) -> Option<usize> {
        let used: BTreeSet<usize> = self.slot_surfaces.iter().filter_map(|&s| s).collect();
        (0..self.accel.surfaces().len()).find(|&i| !used.contains(&i))
    }
}

/// Parse `OBU_TILE_GROUP` tile boundaries (`tile_start_and_end_present_flag`, `tg_start`, `tg_end`,
/// byte alignment, and per-tile `tile_size_minus_1`) into `VASliceParameterBufferAV1` records.
fn parse_tile_group_slices(data: &[u8], num_tiles: u16, tile_cols: u16) -> Result<Vec<VASliceParameterBufferAV1>> {
    if data.is_empty() || num_tiles == 0 || tile_cols == 0 {
        return Err(decode_err("empty AV1 tile group"));
    }
    let mut r = BitReader::new(data);
    let mut tg_start = 0u16;
    let mut tg_end = num_tiles - 1;
    if num_tiles > 1 {
        let tile_start_and_end_present = r.read_flag().map_err(decode_err)?;
        if tile_start_and_end_present {
            let tile_bits = (num_tiles as u32).next_power_of_two().trailing_zeros().max(1);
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
            // Standard AV1 tile_size_minus_1 is 4 bytes (TileSizeBytes = 4 when omitted/default)
            let hdr = data.get(offset..offset + 4).ok_or_else(|| decode_err("truncated AV1 tile size"))?;
            offset += 4;
            let sz = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize + 1;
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

/// Pack AV1 frame header fields into `pic_fields` (low bit first, `va_dec_av1.h`).
fn pack_av1_pic_fields(info: &FrameInfo) -> u32 {
    ffi::pack_bits(&[
        (u32::from(info.frame_type), 2),
        (u32::from(info.show_frame), 1),
        (u32::from(info.showable_frame), 1),
        (u32::from(info.error_resilient_mode), 1),
        (u32::from(info.disable_cdf_update), 1),
        (u32::from(info.allow_screen_content_tools), 1),
        (u32::from(info.force_integer_mv), 1),
        (0, 1), // allow_intrabc
        (0, 1), // use_superres
        (0, 1), // allow_high_precision_mv
        (0, 1), // is_motion_mode_switchable
        (0, 1), // use_ref_frame_mvs
        (0, 1), // disable_frame_end_update_cdf
        (0, 1), // allow_warped_motion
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
        let info = parse_frame_header(frame_data, &SequenceHeader::default(), 0, 0).unwrap();
        assert!(info.show_existing_frame);
        assert_eq!(info.frame_to_show_map_idx, 3);
        assert!(split_obus(&[0x1e]).is_err());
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
        let info = parse_frame_header(&w.finish(), &seq, 0, 0).unwrap();
        assert_eq!((info.frame_width, info.frame_height), (160, 92));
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
        let info = parse_frame_header(&w.finish(), &seq, 0, 0).unwrap();
        assert!(!info.show_existing_frame);
        assert_eq!((info.frame_width, info.frame_height), (160, 92));
    }

    #[test]
    fn av1_pack_bits_packs_low_bit_first() {
        assert_eq!(ffi::pack_bits(&[(1, 1), (2, 2), (3, 3)]), 0b11101);
        assert_eq!(ffi::pack_bits(&[(0, 1), (0, 1), (0, 1)]), 0);
        assert_eq!(ffi::pack_bits(&[(1, 32)]), 1);
    }

    #[test]
    fn av1_pack_av1_seq_fields_sets_exact_libva_bits() {
        let seq = SequenceHeader { still_picture: true, enable_order_hint: true, enable_cdef: true, film_grain_params_present: true, ..Default::default() };
        let fields = pack_av1_seq_fields(Some(&seq));
        assert_eq!(fields & (1 << 0), 1 << 0, "still_picture at bit 0");
        assert_eq!(fields & (1 << 7), 1 << 7, "enable_order_hint at bit 7");
        assert_eq!(fields & (1 << 9), 1 << 9, "enable_cdef at bit 9");
        assert_eq!(fields & (1 << 15), 1 << 15, "film_grain_params_present at bit 15");
    }

    #[test]
    fn av1_multi_frame_temporal_unit_is_rejected() {
        let mut front = Front::new(Recorder::new(10), 0, (320, 184), 8, &[]).unwrap();
        // Two OBU_FRAME_HEADER OBUs (type 3 -> header byte 0x1a, size 1, payload 0xB0)
        let tu = [0x1a, 0x01, 0xB0, 0x1a, 0x01, 0xB0];
        assert!(front.decode(&tu, 0).is_err());
    }

    #[test]
    fn av1_tile_group_splits_single_and_multiple_tiles() {
        let single = parse_tile_group_slices(&[0xaa, 0xbb, 0xcc], 1, 1).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].slice_data_offset, 0);
        assert_eq!(single[0].slice_data_size, 3);

        // 2 tiles: tile_start_and_end_present=0 (1 bit -> byte aligned at byte 1),
        // tile 0 size_minus_1 = 1 (2 bytes: 0x11, 0x22), tile 1 = remaining 2 bytes (0x33, 0x44)
        let data = [0x00, 0x01, 0x00, 0x00, 0x00, 0x11, 0x22, 0x33, 0x44];
        let two = parse_tile_group_slices(&data, 2, 2).unwrap();
        assert_eq!(two.len(), 2);
        assert_eq!((two[0].slice_data_offset, two[0].slice_data_size, two[0].tile_column), (5, 2, 0));
        assert_eq!((two[1].slice_data_offset, two[1].slice_data_size, two[1].tile_column), (7, 2, 1));
    }

    #[test]
    fn av1_pack_av1_pic_fields_sets_frame_type() {
        let info = FrameInfo {
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type: 0,
            show_frame: true,
            showable_frame: false,
            error_resilient_mode: false,
            disable_cdf_update: false,
            allow_screen_content_tools: false,
            force_integer_mv: false,
            refresh_frame_flags: 0xff,
            frame_width: 320,
            frame_height: 184,
        };
        let fields = pack_av1_pic_fields(&info);
        // bits 0-1 = frame_type = 0
        assert_eq!(fields & 3, 0, "frame_type should be 0 for key frame");
    }
}
