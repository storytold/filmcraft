//! VP8 front end for VA-API (RFC 6386).
//!
//! Each frame's header is parsed by craft-video's shared `HeaderTracker` snapshot (the
//! spec parser in craft-libs, kept identical to the software decoder's), which also
//! tracks the persistent segmentation, loop-filter and entropy-probability state. This
//! module packs the snapshot into VA-API picture/IQ/probability buffers, supplies the
//! token partition sizes from the frame bytes (not part of the snapshot), maintains the
//! 3 reference surface slots, and drives [`super::Accel::decode_vp8`]. The tracker is
//! advanced (`observe`) only after the driver accepts a frame, so a failed decode
//! leaves the next frame's snapshot state untouched.

use filmcraft_frame::VideoFrame;

use super::Accel;
use super::ffi::{
    VA_INVALID_SURFACE, VABoolCoderContextVPX, VAIQMatrixBufferVP8, VAPictureParameterBufferVP8, VAProbabilityDataBufferVP8, VASliceParameterBufferVP8,
    VASurfaceID, vp8_pic_bits,
};

/// `kf_ymode_prob` (RFC 6386), 4 entries.
const KF_YMODE_PROBS: [u8; 4] = [145, 156, 163, 128];

/// `kf_uv_mode_prob` (RFC 6386), 3 entries.
const KF_UV_MODE_PROBS: [u8; 3] = [142, 114, 183];

/// Number of VA surfaces the VP8 DPB needs: 3 reference slots + 1 current output target.
pub const SURFACES: usize = 4;

/// VA-API per-segment quantization indices (`VAIQMatrixBufferVP8`): the segment's base quantizer,
/// clamped to the bitstream's 0..127 range, then each plane's delta added and clamped again.
fn quant_indices(seg_enabled: bool, seg_abs_delta: bool, seg_delta: [i8; 4], y_ac_qi: i32, deltas: [i32; 5]) -> [[u16; 6]; 4] {
    let mut q = [[0u16; 6]; 4];
    for (seg, out) in q.iter_mut().enumerate() {
        let base_q = if seg_enabled {
            let d = i32::from(seg_delta[seg]);
            if seg_abs_delta { d } else { y_ac_qi + d }
        } else {
            y_ac_qi
        }
        .clamp(0, 127);
        *out = [
            base_q as u16,
            (base_q + deltas[0]).clamp(0, 127) as u16,
            (base_q + deltas[1]).clamp(0, 127) as u16,
            (base_q + deltas[2]).clamp(0, 127) as u16,
            (base_q + deltas[3]).clamp(0, 127) as u16,
            (base_q + deltas[4]).clamp(0, 127) as u16,
        ];
    }
    q
}

/// VA-API VP8 front-end state: the 3 reference surface slots, the shared header
/// tracker, and the previous frame's adjusted state. The snapshot reports the
/// segmentation/loop-filter state *after* the frame, so the picture-parameter
/// update flags are derived by diffing against the previous snapshot; every
/// segmentation-derived buffer (tree probs, per-segment quantizer and loop-filter
/// levels, LF deltas) is sent every frame regardless.
pub(crate) struct Front {
    width: u32,
    height: u32,
    last: Option<usize>,
    golden: Option<usize>,
    altref: Option<usize>,
    tracker: craft_video::vp8::HeaderTracker,
    prev_seg: craft_video::vp8::Segmentation,
    prev_lf: craft_video::vp8::LfDeltas,
}

impl Front {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            last: None,
            golden: None,
            altref: None,
            tracker: craft_video::vp8::HeaderTracker::new(),
            prev_seg: Default::default(),
            prev_lf: Default::default(),
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.golden = None;
        self.altref = None;
        self.tracker.reset();
        self.prev_seg = Default::default();
        self.prev_lf = Default::default();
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

    fn update_refs(&mut self, key_frame: bool, target: usize, refresh: (bool, bool, bool), copy: (u32, u32)) {
        if key_frame {
            self.last = Some(target);
            self.golden = Some(target);
            self.altref = Some(target);
            return;
        }
        let (refresh_last, refresh_golden, refresh_altref) = refresh;
        let (copy_golden, copy_altref) = copy;
        match copy_altref {
            1 => self.altref = self.last,
            2 => self.altref = self.golden,
            _ => {}
        }
        match copy_golden {
            1 => self.golden = self.last,
            2 => self.golden = self.altref,
            _ => {}
        }
        if refresh_altref {
            self.altref = Some(target);
        }
        if refresh_golden {
            self.golden = Some(target);
        }
        if refresh_last {
            self.last = Some(target);
        }
    }

    fn parse_partition_sizes(frame: &[u8], hdr_offset: usize, first_part_size: usize, num_parts: usize, macroblock_offset: usize) -> Result<[u32; 9], String> {
        let mut part_sizes = [0u32; 9];
        // VA-API's partition_size[0] is what remains of the control partition after the parsed
        // header, and the driver normalises it assuming the current byte is still counted when
        // macroblock_offset is byte-aligned (iHD: `uiPartitionSize[0] -= (macroblock_offset & 7) ?
        // 0 : 1`, reading from `(macroblock_offset + 8) >> 3`), so the bytes to subtract round up.
        part_sizes[0] =
            first_part_size.checked_sub(macroblock_offset.div_ceil(8)).ok_or_else(|| "VP8 compressed header exceeds the control partition".to_string())? as u32;
        let mut pos = hdr_offset + first_part_size;
        let mut size_table_pos = pos;
        pos += (num_parts - 1) * 3;
        if pos > frame.len() {
            return Err("VP8 partition size table truncated".into());
        }
        for part in part_sizes.iter_mut().take(num_parts).skip(1) {
            let sz = u32::from(frame[size_table_pos]) | (u32::from(frame[size_table_pos + 1]) << 8) | (u32::from(frame[size_table_pos + 2]) << 16);
            size_table_pos += 3;
            if sz as usize > frame.len() - pos {
                return Err("VP8 token partition exceeds frame length".into());
            }
            *part = sz;
            pos += sz as usize;
        }
        part_sizes[num_parts] = (frame.len() - pos) as u32;
        Ok(part_sizes)
    }

    /// Decode one VP8 frame and return it if `show_frame` is set.
    #[cfg(test)]
    pub fn decode_frame(&mut self, accel: &mut dyn Accel, frame: &[u8]) -> Result<Option<VideoFrame>, String> {
        self.decode_frame_opt(accel, frame, true).map(|(frame, _)| frame)
    }

    /// Decode one VP8 frame; when `read_output` is false, reference surfaces are still updated
    /// on the GPU without reading pixels back. Returns `(frame, dropped_shown)` where
    /// `dropped_shown` is true only when `show_frame` was set and `read_output` suppressed it.
    pub fn decode_frame_opt(&mut self, accel: &mut dyn Accel, frame: &[u8], read_output: bool) -> Result<(Option<VideoFrame>, bool), String> {
        if frame.len() < 3 {
            return Err("VP8 frame shorter than 3-byte tag".into());
        }
        let key_frame = frame[0] & 1 == 0;

        // A seek resets the reference slots. An inter frame is decoded from them (the driver gets
        // their surfaces), so it must not reach VA-API until a key frame has refilled all three;
        // refusing is an error, as in the software decoder, so HybridDecoder falls back to it.
        if !key_frame && (self.last.is_none() || self.golden.is_none() || self.altref.is_none()) {
            return Err("VP8 inter frame before a key frame".into());
        }
        if self.width == 0 || self.height == 0 {
            return Err("VP8 frame has zero dimensions".into());
        }

        // The shared snapshot parses the tag and compressed header against copies of
        // the tracked state; nothing is committed until the driver accepts the frame.
        let snap = self.tracker.snapshot(frame).map_err(|e| e.to_string())?;
        let (tag, header, seg, lf) = (&snap.tag, &snap.header, &snap.seg, &snap.lf);
        if tag.key_frame && (u32::from(tag.width), u32::from(tag.height)) != (self.width, self.height) {
            return Err("VP8 keyframe dimensions differ from the VA-API surfaces".into());
        }

        let update_seg_data =
            seg.enabled && (seg.quant != self.prev_seg.quant || seg.lf_level != self.prev_seg.lf_level || seg.absolute != self.prev_seg.absolute);
        let lf_delta_update = lf.enabled && (lf.ref_deltas != self.prev_lf.ref_deltas || lf.mode_deltas != self.prev_lf.mode_deltas);

        let target = self.pick_target();
        let target_surface = *accel.surfaces().get(target).ok_or_else(|| "missing target VA surface".to_string())?;

        let pic_fields = u32::from(!key_frame) << vp8_pic_bits::KEY_FRAME
            | u32::from(tag.version) << vp8_pic_bits::VERSION
            | u32::from(seg.enabled) << vp8_pic_bits::SEGMENTATION_ENABLED
            | u32::from(seg.update_map) << vp8_pic_bits::UPDATE_MB_SEGMENTATION_MAP
            | u32::from(update_seg_data) << vp8_pic_bits::UPDATE_SEGMENT_FEATURE_DATA
            | u32::from(header.filter_type) << vp8_pic_bits::FILTER_TYPE
            | u32::from(header.sharpness) << vp8_pic_bits::SHARPNESS_LEVEL
            | u32::from(lf.enabled) << vp8_pic_bits::LOOP_FILTER_ADJ_ENABLE
            | u32::from(lf_delta_update) << vp8_pic_bits::MODE_REF_LF_DELTA_UPDATE
            | u32::from(header.sign_bias_golden) << vp8_pic_bits::SIGN_BIAS_GOLDEN
            | u32::from(header.sign_bias_altref) << vp8_pic_bits::SIGN_BIAS_ALTERNATE
            | u32::from(header.skip_prob.is_some()) << vp8_pic_bits::MB_NO_COEFF_SKIP
            | u32::from(header.filter_level == 0) << vp8_pic_bits::LOOP_FILTER_DISABLE;

        let mut lf_levels = [header.filter_level; 4];
        for seg_i in 0..4 {
            if seg.enabled {
                let d = i32::from(seg.lf_level[seg_i]);
                let lf_level = if seg.absolute { d } else { i32::from(header.filter_level) + d };
                lf_levels[seg_i] = lf_level.clamp(0, 63) as u8;
            }
        }
        let q_index = quant_indices(
            seg.enabled,
            seg.absolute,
            seg.quant,
            header.quant.y_ac,
            [header.quant.y_dc_delta, header.quant.y2_dc_delta, header.quant.y2_ac_delta, header.quant.uv_dc_delta, header.quant.uv_ac_delta],
        );

        let pic = VAPictureParameterBufferVP8 {
            frame_width: self.width,
            frame_height: self.height,
            last_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.last) },
            golden_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.golden) },
            alt_ref_frame: if key_frame { target_surface } else { self.surface_or_invalid(accel, self.altref) },
            out_of_loop_frame: VA_INVALID_SURFACE,
            pic_fields,
            mb_segment_tree_probs: seg.tree_probs,
            loop_filter_level: lf_levels,
            loop_filter_deltas_ref_frame: lf.ref_deltas,
            loop_filter_deltas_mode: lf.mode_deltas,
            prob_skip_false: header.skip_prob.unwrap_or(0),
            prob_intra: header.prob_intra,
            prob_last: header.prob_last,
            prob_gf: header.prob_golden,
            y_mode_probs: if key_frame { KF_YMODE_PROBS } else { snap.ctx.ymode },
            uv_mode_probs: if key_frame { KF_UV_MODE_PROBS } else { snap.ctx.uv_mode },
            mv_probs: snap.ctx.mv,
            bool_coder_ctx: VABoolCoderContextVPX { range: snap.bool_context.range, value: snap.bool_context.value, count: snap.bool_context.count },
            va_reserved: [0; 4],
        };

        let iq = VAIQMatrixBufferVP8 { quantization_index: q_index, va_reserved: [0; 4] };
        let prob = VAProbabilityDataBufferVP8 { dct_coeff_probs: snap.ctx.coeff, va_reserved: [0; 4] };

        let part_sizes = Self::parse_partition_sizes(frame, tag.header_len, tag.first_part_size, header.partitions, snap.bit_offset)?;

        let slice = VASliceParameterBufferVP8 {
            slice_data_size: (frame.len() - tag.header_len) as u32,
            slice_data_offset: 0,
            slice_data_flag: 0,
            macroblock_offset: snap.bit_offset as u32,
            num_of_partitions: (header.partitions + 1) as u8,
            partition_size: part_sizes,
            va_reserved: [0; 4],
        };

        accel.decode_vp8(target, &pic, &iq, &prob, &slice, &frame[tag.header_len..])?;
        // The driver accepted the frame: advance the tracked header state now (the
        // tracker restores the saved probabilities itself when this frame did not
        // refresh them), and remember this frame's adjusted state for the update flags.
        self.tracker.observe(frame).map_err(|e| e.to_string())?;
        self.prev_seg = *seg;
        self.prev_lf = *lf;
        self.update_refs(
            key_frame,
            target,
            (header.refresh_last, header.refresh_golden, header.refresh_altref),
            (u32::from(header.copy_to_golden), u32::from(header.copy_to_altref)),
        );

        if tag.show_frame {
            if read_output { Ok((Some(accel.read(target)?), false)) } else { Ok((None, true)) }
        } else {
            Ok((None, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One `decode_vp8` call's arguments, kept so a test can check what was submitted.
    #[derive(Default)]
    struct Submitted {
        target: usize,
        pic: VAPictureParameterBufferVP8,
        iq: VAIQMatrixBufferVP8,
        prob: VAProbabilityDataBufferVP8,
        slice: VASliceParameterBufferVP8,
        data: Vec<u8>,
    }

    struct MockAccel {
        surfaces: [VASurfaceID; SURFACES],
        decoded: usize,
        submitted: Vec<Submitted>,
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
        fn decode_av1(
            &mut self,
            _target: usize,
            _pic: &super::super::ffi::VAPictureParameterBufferAV1,
            _slices: &[(super::super::ffi::VASliceParameterBufferAV1, &[u8])],
        ) -> Result<(), String> {
            Ok(())
        }
        fn decode_vp9(
            &mut self,
            _target: usize,
            _pic: &super::super::ffi::VAPictureParameterBufferVP9,
            _slices: &[(super::super::ffi::VASliceParameterBufferVP9, &[u8])],
        ) -> Result<(), String> {
            Ok(())
        }
        fn decode_vp8(
            &mut self,
            target: usize,
            pic: &VAPictureParameterBufferVP8,
            iq: &VAIQMatrixBufferVP8,
            prob: &VAProbabilityDataBufferVP8,
            slice: &VASliceParameterBufferVP8,
            data: &[u8],
        ) -> Result<(), String> {
            self.decoded += 1;
            self.submitted.push(Submitted { target, pic: *pic, iq: *iq, prob: *prob, slice: *slice, data: data.to_vec() });
            Ok(())
        }
        fn read(&mut self, _index: usize) -> Result<VideoFrame, String> {
            use filmcraft_frame::{Chroma, PixelData};
            use std::sync::Arc;
            let plane = |len: usize| Arc::new(vec![128u8; len]);
            let data = PixelData::Yuv8 { planes: [plane(4), plane(1), plane(1)], chroma: Chroma::C420, alpha: None };
            Ok(VideoFrame { width: 2, height: 2, data, color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts: filmcraft_time::Tick::ZERO })
        }
        fn fill(&mut self, _index: usize, _from: Option<usize>) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn truncated_and_malformed_vp8_frames_return_errors() {
        let mut front = Front::new(320, 240);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0, submitted: Vec::new() };
        assert!(front.decode_frame(&mut accel, &[]).is_err());
        assert!(front.decode_frame(&mut accel, &[0, 0, 0]).is_err());
        assert!(front.decode_frame(&mut accel, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert_eq!(accel.decoded, 0);
    }

    #[test]
    fn quant_indices_clamp_the_segment_quantizer_before_plane_deltas() {
        // y_ac_qi 126 + segment delta 4 saturates at 127; the UV AC delta -5 then gives 122, not 125.
        let q = quant_indices(true, false, [4, 0, 0, 0], 126, [0, 0, 0, 0, -5]);
        assert_eq!(q[0], [127, 127, 127, 127, 127, 122]);
    }

    #[test]
    fn control_partition_size_rounds_the_header_bytes_up() {
        // VA-API normalises partition_size[0] assuming the current byte is still counted
        // when the macroblock offset is byte-aligned, so the header bytes subtracted round up.
        let control = [0; 4];
        for (offset, remaining) in [(7, 3), (8, 3), (9, 2)] {
            let partitions = Front::parse_partition_sizes(&control, 0, control.len(), 1, offset).unwrap();
            assert_eq!(partitions[0], remaining, "macroblock offset {offset}");
        }
    }

    #[test]
    fn golden_copy_uses_altref_after_copy_and_before_refresh() {
        let mut front = Front::new(320, 240);
        front.last = Some(0);
        front.golden = Some(1);
        front.altref = Some(2);

        front.update_refs(false, 3, (false, false, false), (2, 1));
        assert_eq!(front.golden, front.last);

        let previous_altref = front.altref;
        front.update_refs(false, 3, (false, false, true), (2, 0));
        assert_eq!(front.golden, previous_altref);
        assert_ne!(front.golden, front.altref);
    }

    #[test]
    fn pick_target_avoids_active_reference_slots() {
        let mut front = Front::new(320, 240);
        front.last = Some(0);
        front.golden = Some(1);
        front.altref = Some(2);
        assert_eq!(front.pick_target(), 3);
    }

    /// A VP8 frame tag (RFC 6386 9.1): key frame, shown or hidden, first partition size.
    fn frame_tag(key_frame: bool, show_frame: bool, first_part_size: usize) -> [u8; 3] {
        let tag = u32::from(!key_frame) | (u32::from(show_frame) << 4) | ((first_part_size as u32) << 5);
        [tag as u8, (tag >> 8) as u8, (tag >> 16) as u8]
    }

    /// A key frame of `width` x `height` with a 256-byte all-zero control partition: every
    /// bool-coded flag and literal reads as 0, which is a valid header (segmentation off, no
    /// probability updates, no token partitions).
    fn key_frame(width: u16, height: u16) -> Vec<u8> {
        let control = 256;
        let mut frame = frame_tag(true, false, control).to_vec();
        frame.extend_from_slice(&[0x9d, 0x01, 0x2a]);
        frame.extend_from_slice(&width.to_le_bytes());
        frame.extend_from_slice(&height.to_le_bytes());
        frame.resize(frame.len() + control, 0);
        frame
    }

    /// An inter frame with an all-zero control partition (no reference refreshes or copies).
    fn inter_frame() -> Vec<u8> {
        let control = 256;
        let mut frame = frame_tag(false, false, control).to_vec();
        frame.resize(frame.len() + control, 0);
        frame
    }

    #[test]
    fn inter_frame_after_reset_is_refused_until_a_key_frame() {
        let mut front = Front::new(320, 240);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0, submitted: Vec::new() };
        let key = key_frame(320, 240);
        let inter = inter_frame();

        assert!(front.decode_frame(&mut accel, &key).unwrap().is_none());
        front.reset();
        let err = front.decode_frame(&mut accel, &inter).unwrap_err();
        assert!(err.contains("key frame"), "{err}");
        assert_eq!(accel.decoded, 1, "the inter frame reached the driver with empty references");

        assert!(front.decode_frame(&mut accel, &key).unwrap().is_none());
        assert!(front.decode_frame(&mut accel, &inter).unwrap().is_none());
        assert_eq!(accel.decoded, 3, "the inter frame after the key frame was not decoded");
    }

    /// A valid key frame and inter frame submit buffers that agree with the parsed header: the
    /// picture names the decoder's surfaces, the probability table is the persistent one (the
    /// all-zero header updates nothing), and the slice data is the frame after the header.
    #[test]
    fn valid_key_and_inter_frames_submit_consistent_buffers() {
        let mut front = Front::new(320, 240);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0, submitted: Vec::new() };
        let key = key_frame(320, 240);
        let inter = inter_frame();
        assert!(front.decode_frame(&mut accel, &key).unwrap().is_none());
        assert!(front.decode_frame(&mut accel, &inter).unwrap().is_none());
        assert_eq!(accel.submitted.len(), 2, "each frame reached the driver once");

        let submitted_key = &accel.submitted[0];
        assert_eq!(submitted_key.target, 0, "the first picture takes the first surface");
        assert_eq!((submitted_key.pic.frame_width, submitted_key.pic.frame_height), (320, 240));
        assert_eq!(submitted_key.pic.pic_fields & 1, 0, "key frame flag");
        assert_eq!(
            [submitted_key.pic.last_ref_frame, submitted_key.pic.golden_ref_frame, submitted_key.pic.alt_ref_frame],
            [accel.surfaces[submitted_key.target]; 3],
            "a key frame is its own reference"
        );
        assert_eq!(submitted_key.pic.y_mode_probs, KF_YMODE_PROBS);
        assert_eq!(submitted_key.pic.uv_mode_probs, KF_UV_MODE_PROBS);
        assert_eq!(submitted_key.pic.mv_probs, craft_video::vp8::EntropyContext::default().mv);
        assert_eq!(submitted_key.prob.dct_coeff_probs, craft_video::vp8::EntropyContext::default().coeff, "no coefficient updates: the persistent table");
        assert!(submitted_key.iq.quantization_index.iter().all(|&segment| segment == [0; 6]), "an all-zero header: quantizer 0, no deltas");
        assert_eq!(submitted_key.slice.slice_data_size as usize, submitted_key.data.len());
        assert_eq!(submitted_key.slice.slice_data_offset, 0);
        assert_eq!(
            submitted_key.slice.partition_size[0] as usize + submitted_key.slice.macroblock_offset.div_ceil(8) as usize,
            256,
            "the control partition left after the parsed header"
        );
        assert_eq!(submitted_key.data.as_slice(), &key[10..], "the slice data starts after the key frame header");

        let submitted_inter = &accel.submitted[1];
        assert_ne!(submitted_inter.target, submitted_key.target, "the inter frame does not overwrite a reference");
        assert_eq!(submitted_inter.pic.pic_fields & 1, 1, "inter frame flag");
        assert_eq!(
            [submitted_inter.pic.last_ref_frame, submitted_inter.pic.golden_ref_frame, submitted_inter.pic.alt_ref_frame],
            [accel.surfaces[0]; 3],
            "the references are the surfaces the key frame filled"
        );
        assert_eq!(submitted_inter.pic.y_mode_probs, craft_video::vp8::EntropyContext::default().ymode);
        assert_eq!(submitted_inter.pic.uv_mode_probs, craft_video::vp8::EntropyContext::default().uv_mode);
        assert_eq!(submitted_inter.pic.mv_probs, craft_video::vp8::EntropyContext::default().mv);
        assert_eq!(submitted_inter.prob.dct_coeff_probs, craft_video::vp8::EntropyContext::default().coeff);
        assert!(submitted_inter.iq.quantization_index.iter().all(|&segment| segment == [0; 6]));
        assert_eq!(submitted_inter.slice.slice_data_size as usize, submitted_inter.data.len());
        assert_eq!(submitted_inter.slice.slice_data_offset, 0);
        assert_eq!(
            submitted_inter.slice.partition_size[0] as usize + submitted_inter.slice.macroblock_offset.div_ceil(8) as usize,
            256,
            "the control partition left after the parsed header"
        );
        assert_eq!(submitted_inter.data.as_slice(), &inter[3..], "the slice data starts after the frame tag");
        assert_eq!((front.last, front.golden, front.altref), (Some(0), Some(0), Some(0)), "no refresh flags: the references stay");
    }

    /// A real key frame from craft-video's VP8 encoder: the buffers submitted to the driver agree
    /// with what the encoder wrote (quantizer, loop filter, partition sizes and slice data).
    #[test]
    fn a_real_encoded_key_frame_submits_consistent_buffers() {
        let (w, h) = (33u32, 17u32);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, (i * 7) as u8, (i * 13) as u8, 255]).collect();
        let params = craft_video::vp8::Vp8Params { quality: 60, loop_filter: Some(17) };
        let encoded = craft_video::vp8::encode_rgba(&rgba, w, h, &params).unwrap();
        let first_part_size = (u32::from(encoded.data[0]) | u32::from(encoded.data[1]) << 8 | u32::from(encoded.data[2]) << 16) >> 5;

        let mut front = Front::new(w, h);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0, submitted: Vec::new() };
        assert!(front.decode_frame(&mut accel, &encoded.data).unwrap().is_some(), "a shown key frame");
        let s = &accel.submitted[0];
        assert_eq!((s.pic.frame_width, s.pic.frame_height), (w, h));
        assert_eq!(s.pic.pic_fields & 1, 0, "key frame flag");
        assert_eq!(s.iq.quantization_index[0], [u16::from(encoded.q_index); 6], "the encoder's quantizer, no plane deltas");
        assert_eq!(s.pic.loop_filter_level, [encoded.loop_filter; 4], "the encoder's loop filter level");
        assert_eq!(s.slice.partition_size[0] as usize + s.slice.macroblock_offset.div_ceil(8) as usize, first_part_size as usize);
        assert_eq!(s.slice.partition_size[1] as usize, encoded.data.len() - 10 - first_part_size as usize, "the token partition is the rest");
        assert_eq!(s.data.as_slice(), &encoded.data[10..], "the slice data starts after the key frame header");
    }

    #[test]
    fn decode_frame_opt_reports_dropped_only_for_shown_frames() {
        let (w, h) = (33u32, 17u32);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, (i * 7) as u8, (i * 13) as u8, 255]).collect();
        let params = craft_video::vp8::Vp8Params { quality: 60, loop_filter: Some(17) };
        let shown_key = craft_video::vp8::encode_rgba(&rgba, w, h, &params).unwrap().data;
        let hidden_inter = inter_frame();

        let mut front = Front::new(w, h);
        let mut accel = MockAccel { surfaces: [1, 2, 3, 4], decoded: 0, submitted: Vec::new() };

        // Shown key frame with read_output=false suppresses output -> dropped_shown=true.
        let (frame, dropped) = front.decode_frame_opt(&mut accel, &shown_key, false).unwrap();
        assert!(frame.is_none());
        assert!(dropped, "suppressing a shown frame must report dropped_shown=true");

        // Hidden inter frame (show_frame=0) with read_output=false -> dropped_shown=false.
        let (frame, dropped) = front.decode_frame_opt(&mut accel, &hidden_inter, false).unwrap();
        assert!(frame.is_none());
        assert!(!dropped, "hidden frames have no display output and must not report dropped_shown");
    }
}
