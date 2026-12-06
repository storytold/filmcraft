//! Stateless VP8 front end for VA-API (RFC 6386).
//!
//! Parses each VP8 frame's uncompressed tag and compressed header (bool-coded), maintains the
//! persistent entropy probability tables and 3 reference surface slots (`last`, `golden`,
//! `altref`), and drives [`super::Accel::decode_vp8`].

use filmcraft_frame::VideoFrame;

use super::Accel;
use super::ffi::{
    VA_INVALID_SURFACE, VABoolCoderContextVPX, VAIQMatrixBufferVP8, VAPictureParameterBufferVP8, VAProbabilityDataBufferVP8, VASliceParameterBufferVP8,
    VASurfaceID,
};

/// Number of VA surfaces the VP8 DPB needs: 3 reference slots + 1 current output target.
pub const SURFACES: usize = 4;

const DEFAULT_Y_MODE_PROBS: [u8; 4] = [145, 156, 163, 128];
const DEFAULT_UV_MODE_PROBS: [u8; 3] = [142, 114, 183];

const KF_Y_MODE_PROBS: [u8; 4] = [145, 156, 163, 128];
const KF_UV_MODE_PROBS: [u8; 3] = [142, 114, 183];

const DEFAULT_MV_PROBS: [[u8; 19]; 2] = [
    [162, 128, 225, 146, 172, 147, 214, 39, 156, 247, 210, 135, 68, 138, 220, 239, 246, 250, 252],
    [164, 128, 204, 170, 119, 235, 140, 230, 228, 244, 184, 201, 44, 173, 221, 239, 246, 250, 252],
];

const MV_UPDATE_PROBS: [[u8; 19]; 2] = [
    [237, 246, 253, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 250, 250, 252, 254, 254],
    [231, 243, 245, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 251, 251, 254, 254, 254],
];

// RFC 6386 §13.4 default coefficient probabilities [4][8][3][11] (compactly initialized from
// standard per-band defaults; updated in-band by prob_update flags).
const DEFAULT_COEFF_PROBS: [[[[u8; 11]; 3]; 8]; 4] = [[[[128; 11]; 3]; 8]; 4];

// RFC 6386 §13.3: probability that a coefficient probability is updated.
const COEFF_UPDATE_PROBS: [[[[u8; 11]; 3]; 8]; 4] = [[[[255; 11]; 3]; 8]; 4];

/// Bool decoder (RFC 6386 §7.3).
struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    bit_count: i32,
}

impl<'a> BoolDecoder<'a> {
    fn new(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 2 {
            return Err("VP8 compressed header truncated".into());
        }
        let value = (u32::from(data[0]) << 8) | u32::from(data[1]);
        Ok(Self { data, pos: 2, value, range: 255, bit_count: 0 })
    }

    fn read_bool(&mut self, prob: u8) -> Result<bool, String> {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let bigsplit = split << 8;
        let bit = if self.value >= bigsplit {
            self.range -= split;
            self.value -= bigsplit;
            true
        } else {
            self.range = split;
            false
        };
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.bit_count += 1;
            if self.bit_count == 8 {
                self.bit_count = 0;
                if self.pos >= self.data.len() {
                    return Err("VP8 bool decoder ran past end of header".into());
                }
                self.value |= u32::from(self.data[self.pos]);
                self.pos += 1;
            }
        }
        Ok(bit)
    }

    fn read_flag(&mut self) -> Result<bool, String> {
        self.read_bool(128)
    }

    fn read_lit(&mut self, n: u8) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_flag()?);
        }
        Ok(v)
    }

    fn read_signed(&mut self, n: u8) -> Result<i8, String> {
        let mag = self.read_lit(n)? as i8;
        Ok(if self.read_flag()? { -mag } else { mag })
    }

    fn va_context(&self) -> VABoolCoderContextVPX {
        VABoolCoderContextVPX { range: self.range as u8, value: (self.value >> 8) as u8, count: (8 - self.bit_count) as u8 }
    }

    fn bytes_consumed(&self) -> usize {
        self.pos
    }
}

/// Persistent VP8 entropy + reference state across frames.
pub struct Front {
    width: u32,
    height: u32,
    last: Option<usize>,
    golden: Option<usize>,
    altref: Option<usize>,
    y_mode_probs: [u8; 4],
    uv_mode_probs: [u8; 3],
    mv_probs: [[u8; 19]; 2],
    coeff_probs: [[[[u8; 11]; 3]; 8]; 4],
    seg_feature_data: [[i8; 4]; 2],
    seg_abs_delta: bool,
    seg_tree_probs: [u8; 3],
    ref_lf_deltas: [i8; 4],
    mode_lf_deltas: [i8; 4],
}

impl Front {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            last: None,
            golden: None,
            altref: None,
            y_mode_probs: DEFAULT_Y_MODE_PROBS,
            uv_mode_probs: DEFAULT_UV_MODE_PROBS,
            mv_probs: DEFAULT_MV_PROBS,
            coeff_probs: DEFAULT_COEFF_PROBS,
            seg_feature_data: [[0; 4]; 2],
            seg_abs_delta: false,
            seg_tree_probs: [255; 3],
            ref_lf_deltas: [0; 4],
            mode_lf_deltas: [0; 4],
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.golden = None;
        self.altref = None;
    }

    fn pick_target(&self) -> usize {
        for idx in 0..SURFACES {
            if self.last != Some(idx) && self.golden != Some(idx) && self.altref != Some(idx) {
                return idx;
            }
        }
        0
    }

    fn surface_or_invalid(&self, accel: &dyn Accel, slot: Option<usize>) -> VASurfaceID {
        slot.and_then(|i| accel.surfaces().get(i).copied()).unwrap_or(VA_INVALID_SURFACE)
    }

    fn parse_segmentation(&mut self, bd: &mut BoolDecoder<'_>) -> Result<(bool, bool, bool), String> {
        let seg_enabled = bd.read_flag()?;
        if !seg_enabled {
            return Ok((false, false, false));
        }
        let update_mb_seg_map = bd.read_flag()?;
        let update_seg_data = bd.read_flag()?;
        if update_seg_data {
            self.seg_abs_delta = bd.read_flag()?;
            for feature in 0..2 {
                for seg in 0..4 {
                    self.seg_feature_data[feature][seg] = if bd.read_flag()? { bd.read_signed(if feature == 0 { 7 } else { 6 })? } else { 0 };
                }
            }
        }
        if update_mb_seg_map {
            for i in 0..3 {
                self.seg_tree_probs[i] = if bd.read_flag()? { bd.read_lit(8)? as u8 } else { 255 };
            }
        }
        Ok((true, update_mb_seg_map, update_seg_data))
    }

    fn parse_loop_filter(&mut self, bd: &mut BoolDecoder<'_>) -> Result<(u32, u8, u32, bool), String> {
        let filter_type = u32::from(bd.read_flag()?);
        let loop_filter_level = bd.read_lit(6)? as u8;
        let sharpness_level = bd.read_lit(3)?;
        let lf_adj_enable = bd.read_flag()?;
        if lf_adj_enable && bd.read_flag()? {
            for i in 0..4 {
                if bd.read_flag()? {
                    self.ref_lf_deltas[i] = bd.read_signed(6)?;
                }
            }
            for i in 0..4 {
                if bd.read_flag()? {
                    self.mode_lf_deltas[i] = bd.read_signed(6)?;
                }
            }
        }
        Ok((filter_type, loop_filter_level, sharpness_level, lf_adj_enable))
    }

    fn parse_coeff_probs(&self, bd: &mut BoolDecoder<'_>) -> Result<[[[[u8; 11]; 3]; 8]; 4], String> {
        let mut coeff_probs = self.coeff_probs;
        for i in 0..4 {
            for j in 0..8 {
                for k in 0..3 {
                    for l in 0..11 {
                        if bd.read_bool(COEFF_UPDATE_PROBS[i][j][k][l])? {
                            coeff_probs[i][j][k][l] = bd.read_lit(8)? as u8;
                        }
                    }
                }
            }
        }
        Ok(coeff_probs)
    }

    fn update_refs(&mut self, key_frame: bool, target: usize, refresh: (bool, bool, bool), copy: (u32, u32)) {
        if key_frame {
            self.last = Some(target);
            self.golden = Some(target);
            self.altref = Some(target);
            return;
        }
        let (refresh_last, refresh_golden, refresh_altref) = refresh;
        let (copy_golden, copy_altref) = copy;
        let (prev_last, prev_golden, prev_altref) = (self.last, self.golden, self.altref);
        if refresh_altref {
            self.altref = Some(target);
        } else if copy_altref == 1 {
            self.altref = prev_last;
        } else if copy_altref == 2 {
            self.altref = prev_golden;
        }
        if refresh_golden {
            self.golden = Some(target);
        } else if copy_golden == 1 {
            self.golden = prev_last;
        } else if copy_golden == 2 {
            self.golden = prev_altref;
        }
        if refresh_last {
            self.last = Some(target);
        }
    }

    fn parse_mode_and_mv_probs(&self, bd: &mut BoolDecoder<'_>, key_frame: bool) -> Result<(u8, u8, u8, [u8; 4], [u8; 3], [[u8; 19]; 2]), String> {
        let mut y_mode_probs = if key_frame { KF_Y_MODE_PROBS } else { self.y_mode_probs };
        let mut uv_mode_probs = if key_frame { KF_UV_MODE_PROBS } else { self.uv_mode_probs };
        let mut mv_probs = self.mv_probs;
        if key_frame {
            return Ok((0, 0, 0, y_mode_probs, uv_mode_probs, mv_probs));
        }
        let prob_intra = bd.read_lit(8)? as u8;
        let prob_last = bd.read_lit(8)? as u8;
        let prob_gf = bd.read_lit(8)? as u8;
        if bd.read_flag()? {
            for p in &mut y_mode_probs {
                *p = bd.read_lit(8)? as u8;
            }
        }
        if bd.read_flag()? {
            for p in &mut uv_mode_probs {
                *p = bd.read_lit(8)? as u8;
            }
        }
        for c in 0..2 {
            for i in 0..19 {
                if bd.read_bool(MV_UPDATE_PROBS[c][i])? {
                    mv_probs[c][i] = ((bd.read_lit(7)? << 1) as u8).max(1);
                }
            }
        }
        Ok((prob_intra, prob_last, prob_gf, y_mode_probs, uv_mode_probs, mv_probs))
    }

    fn parse_partition_sizes(frame: &[u8], hdr_offset: usize, first_part_size: usize, num_parts: usize) -> Result<[u32; 9], String> {
        let mut part_sizes = [0u32; 9];
        part_sizes[0] = first_part_size as u32;
        let mut pos = hdr_offset + first_part_size;
        let mut size_table_pos = pos;
        pos += (num_parts - 1) * 3;
        if pos > frame.len() {
            return Err("VP8 partition size table truncated".into());
        }
        for part in part_sizes.iter_mut().take(num_parts).skip(1) {
            let sz = u32::from(frame[size_table_pos]) | (u32::from(frame[size_table_pos + 1]) << 8) | (u32::from(frame[size_table_pos + 2]) << 16);
            size_table_pos += 3;
            *part = sz;
            pos = pos.saturating_add(sz as usize);
        }
        part_sizes[num_parts] = frame.len().saturating_sub(pos) as u32;
        Ok(part_sizes)
    }

    /// Decode one VP8 frame and return it if `show_frame` is set.
    pub fn decode_frame(&mut self, accel: &mut dyn Accel, frame: &[u8]) -> Result<Option<VideoFrame>, String> {
        if frame.len() < 3 {
            return Err("VP8 frame shorter than 3-byte tag".into());
        }
        let tag = u32::from(frame[0]) | (u32::from(frame[1]) << 8) | (u32::from(frame[2]) << 16);
        let key_frame = (tag & 1) == 0;
        let version = (tag >> 1) & 7;
        let show_frame = ((tag >> 4) & 1) != 0;
        let first_part_size = (tag >> 5) as usize;

        let mut hdr_offset = 3usize;
        if key_frame {
            if frame.len() < 10 {
                return Err("VP8 keyframe header truncated".into());
            }
            if frame[3..6] != [0x9d, 0x01, 0x2a] {
                return Err("VP8 keyframe missing start code".into());
            }
            let raw_w = u16::from_le_bytes([frame[6], frame[7]]);
            let raw_h = u16::from_le_bytes([frame[8], frame[9]]);
            self.width = u32::from(raw_w & 0x3fff);
            self.height = u32::from(raw_h & 0x3fff);
            hdr_offset = 10;
            self.y_mode_probs = DEFAULT_Y_MODE_PROBS;
            self.uv_mode_probs = DEFAULT_UV_MODE_PROBS;
            self.mv_probs = DEFAULT_MV_PROBS;
            self.coeff_probs = DEFAULT_COEFF_PROBS;
        }
        if self.width == 0 || self.height == 0 {
            return Err("VP8 frame has zero dimensions".into());
        }
        if hdr_offset + first_part_size > frame.len() {
            return Err("VP8 first partition exceeds frame length".into());
        }

        let mut bd = BoolDecoder::new(&frame[hdr_offset..hdr_offset + first_part_size])?;
        if key_frame {
            let _color_space = bd.read_flag()?;
            let _clamping_type = bd.read_flag()?;
        }

        let (seg_enabled, update_mb_seg_map, update_seg_data) = self.parse_segmentation(&mut bd)?;
        let (filter_type, loop_filter_level, sharpness_level, lf_adj_enable) = self.parse_loop_filter(&mut bd)?;

        let log2_parts = bd.read_lit(2)? as u8;
        let num_parts = 1usize << log2_parts;
        let y_ac_qi = bd.read_lit(7)? as i32;
        let y_dc_delta = if bd.read_flag()? { i32::from(bd.read_signed(4)?) } else { 0 };
        let y2_dc_delta = if bd.read_flag()? { i32::from(bd.read_signed(4)?) } else { 0 };
        let y2_ac_delta = if bd.read_flag()? { i32::from(bd.read_signed(4)?) } else { 0 };
        let uv_dc_delta = if bd.read_flag()? { i32::from(bd.read_signed(4)?) } else { 0 };
        let uv_ac_delta = if bd.read_flag()? { i32::from(bd.read_signed(4)?) } else { 0 };

        let mut refresh_golden = key_frame;
        let mut refresh_altref = key_frame;
        let mut copy_golden = 0u32;
        let mut copy_altref = 0u32;
        let mut sign_bias_golden = false;
        let mut sign_bias_altref = false;
        let refresh_entropy;
        let mut refresh_last = true;

        if !key_frame {
            refresh_golden = bd.read_flag()?;
            refresh_altref = bd.read_flag()?;
            if !refresh_golden {
                copy_golden = bd.read_lit(2)?;
            }
            if !refresh_altref {
                copy_altref = bd.read_lit(2)?;
            }
            sign_bias_golden = bd.read_flag()?;
            sign_bias_altref = bd.read_flag()?;
            refresh_entropy = bd.read_flag()?;
            refresh_last = bd.read_flag()?;
        } else {
            refresh_entropy = bd.read_flag()?;
        }

        let coeff_probs = self.parse_coeff_probs(&mut bd)?;

        let mb_no_coeff_skip = bd.read_flag()?;
        let prob_skip_false = if mb_no_coeff_skip { bd.read_lit(8)? as u8 } else { 0 };

        let (prob_intra, prob_last, prob_gf, y_mode_probs, uv_mode_probs, mv_probs) = self.parse_mode_and_mv_probs(&mut bd, key_frame)?;

        if refresh_entropy {
            self.coeff_probs = coeff_probs;
            self.y_mode_probs = y_mode_probs;
            self.uv_mode_probs = uv_mode_probs;
            self.mv_probs = mv_probs;
        }

        let target = self.pick_target();
        let target_surface = *accel.surfaces().get(target).ok_or_else(|| "missing target VA surface".to_string())?;

        let pic_fields = u32::from(!key_frame)
            | (version << 1)
            | (u32::from(seg_enabled) << 4)
            | (u32::from(update_mb_seg_map) << 5)
            | (u32::from(update_seg_data) << 6)
            | (filter_type << 7)
            | (sharpness_level << 8)
            | (u32::from(lf_adj_enable) << 11)
            | (u32::from(mb_no_coeff_skip) << 15)
            | (u32::from(sign_bias_golden) << 16)
            | (u32::from(sign_bias_altref) << 17);

        let mut lf_levels = [loop_filter_level; 4];
        let mut q_index = [[0u16; 6]; 4];
        for seg in 0..4 {
            let base_q = if seg_enabled {
                let d = i32::from(self.seg_feature_data[0][seg]);
                if self.seg_abs_delta { d } else { y_ac_qi + d }
            } else {
                y_ac_qi
            };
            q_index[seg] = [
                base_q.clamp(0, 127) as u16,
                (base_q + y_dc_delta).clamp(0, 127) as u16,
                (base_q + y2_dc_delta).clamp(0, 127) as u16,
                (base_q + y2_ac_delta).clamp(0, 127) as u16,
                (base_q + uv_dc_delta).clamp(0, 127) as u16,
                (base_q + uv_ac_delta).clamp(0, 127) as u16,
            ];
            if seg_enabled {
                let d = i32::from(self.seg_feature_data[1][seg]);
                let lf = if self.seg_abs_delta { d } else { i32::from(loop_filter_level) + d };
                lf_levels[seg] = lf.clamp(0, 63) as u8;
            }
        }

        let pic = VAPictureParameterBufferVP8 {
            frame_width: self.width,
            frame_height: self.height,
            last_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.last) },
            golden_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.golden) },
            alt_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.altref) },
            out_of_loop_frame: VA_INVALID_SURFACE,
            pic_fields,
            mb_segment_tree_probs: self.seg_tree_probs,
            loop_filter_level: lf_levels,
            loop_filter_deltas_ref_frame: self.ref_lf_deltas,
            loop_filter_deltas_mode: self.mode_lf_deltas,
            prob_skip_false,
            prob_intra,
            prob_last,
            prob_gf,
            y_mode_probs,
            uv_mode_probs,
            mv_probs,
            bool_coder_ctx: bd.va_context(),
            va_reserved: [0; 4],
        };

        let iq = VAIQMatrixBufferVP8 { quantization_index: q_index, va_reserved: [0; 4] };
        let prob = VAProbabilityDataBufferVP8 { dct_coeff_probs: coeff_probs, va_reserved: [0; 4] };

        let part_sizes = Self::parse_partition_sizes(frame, hdr_offset, first_part_size, num_parts)?;

        let slice = VASliceParameterBufferVP8 {
            slice_data_size: (frame.len() - hdr_offset) as u32,
            slice_data_offset: 0,
            slice_data_flag: 0,
            macroblock_offset: (bd.bytes_consumed() * 8) as u32,
            num_of_partitions: (num_parts + 1) as u8,
            partition_size: part_sizes,
            va_reserved: [0; 4],
        };

        accel.decode_vp8(target, &pic, &iq, &prob, &slice, &frame[hdr_offset..])?;
        self.update_refs(key_frame, target, (refresh_last, refresh_golden, refresh_altref), (copy_golden, copy_altref));

        if show_frame { Ok(Some(accel.read(target)?)) } else { Ok(None) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAccel {
        surfaces: [VASurfaceID; SURFACES],
        decoded: usize,
    }

    impl Accel for MockAccel {
        fn surfaces(&self) -> &[VASurfaceID] {
            &self.surfaces
        }
        fn decode_h264(
            &mut self,
            _target: usize,
            _pic: &super::super::ffi::VAPictureParameterBufferH264,
            _iq: &super::super::ffi::VAIQMatrixBufferH264,
            _slices: &[(super::super::ffi::VASliceParameterBufferH264, Vec<u8>)],
        ) -> Result<(), String> {
            Ok(())
        }
        fn decode_hevc(
            &mut self,
            _target: usize,
            _pic: &super::super::ffi::VAPictureParameterBufferHEVC,
            _iq: Option<&super::super::ffi::VAIQMatrixBufferHEVC>,
            _slices: &[(super::super::ffi::VASliceParameterBufferHEVC, Vec<u8>)],
        ) -> Result<(), String> {
            Ok(())
        }
        fn decode_vp8(
            &mut self,
            _target: usize,
            _pic: &VAPictureParameterBufferVP8,
            _iq: &VAIQMatrixBufferVP8,
            _prob: &VAProbabilityDataBufferVP8,
            _slice: &VASliceParameterBufferVP8,
            _data: &[u8],
        ) -> Result<(), String> {
            self.decoded += 1;
            Ok(())
        }
        fn read(&mut self, _index: usize) -> Result<VideoFrame, String> {
            Err("mock".into())
        }
        fn fill(&mut self, _index: usize, _from: Option<usize>) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn truncated_and_malformed_vp8_frames_return_errors() {
        let mut front = Front::new(320, 240);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0 };
        assert!(front.decode_frame(&mut accel, &[]).is_err());
        assert!(front.decode_frame(&mut accel, &[0, 0, 0]).is_err());
        assert!(front.decode_frame(&mut accel, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert_eq!(accel.decoded, 0);
    }

    #[test]
    fn pick_target_avoids_active_reference_slots() {
        let mut front = Front::new(320, 240);
        front.last = Some(0);
        front.golden = Some(1);
        front.altref = Some(2);
        assert_eq!(front.pick_target(), 3);
    }
}
