//! The AV1 side of the VA-API decoder: minimal stub implementation.
//! Full implementation will be added when craft-video adds AV1 decode support.

use filmcraft_bitstream::length_prefixed_nals;
use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{
    self, VAPictureAV1, VAPictureParameterBufferAV1, VASliceParameterBufferAV1,
};

/// A picture in the DPB: its surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub index: usize,
}

/// A reference frame that was never decoded: not handed to the hardware.
const MISSING: usize = usize::MAX;

/// The frame whose tile groups are being collected.
struct Pending {
    target: usize,
    slices: Vec<(ffi::VASliceParameterBufferAV1, Vec<u8>)>,
}

/// AV1 front end of a stateless hardware decoder (see the module docs).
pub struct Front<A: Accel> {
    accel: A,
    length_size: usize,
    /// Coded size (luma samples) and bit depth the surfaces were made for.
    size: (u32, u32),
    bits: u32,
    pending: Option<Pending>,
    first_picture: bool,
}

fn decode_err(e: impl std::fmt::Display) -> CodecError {
    CodecError::Decode(e.to_string())
}

fn unsupported(what: &str) -> CodecError {
    CodecError::Decode(format!("the hardware decoder does not take {what}"))
}

impl<A: Accel> Front<A> {
    /// A front end for samples with `length_size`-byte OBU length prefixes whose sample entry
    /// carried `parameter_sets` (sequence header OBU), decoding into `accel`'s surfaces of
    /// `size` luma samples and `bits` bits.
    pub fn new(
        accel: A,
        length_size: usize,
        size: (u32, u32),
        bits: u32,
        parameter_sets: &[Vec<u8>],
    ) -> Result<Self> {
        let mut f = Self {
            accel,
            length_size,
            size,
            bits,
            pending: None,
            first_picture: true,
        };
        // Parameter sets (sequence header) are handled by the session
        let _ = parameter_sets;
        Ok(f)
    }

    fn load_parameter_sets(&mut self, sets: &[Vec<u8>]) -> Result<()> {
        let _ = sets;
        Ok(())
    }

    pub fn accel(&self) -> &A {
        &self.accel
    }

    /// Decode one temporal unit; frames that left the DPB come back in output order.
    pub fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let obus = length_prefixed_nals(sample, self.length_size).map_err(decode_err)?;
        let mut frames = Vec::new();
        for obu in obus {
            self.handle_nal(obu, pts, &mut frames)?;
        }
        // the temporal unit is complete
        self.submit_pending(&mut frames)?;
        Ok(frames)
    }

    /// Output every picture still held for reordering (references stay for what follows).
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        self.submit_pending(&mut frames)?;
        Ok(frames)
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        self.pending = None;
        self.first_picture = true;
    }

    fn handle_nal(&mut self, obu: &[u8], _pts: i64, _frames: &mut Vec<DecodedFrame>) -> Result<()> {
        let _ = obu;
        // Minimal implementation - full AV1 parsing to be added when craft-video has AV1 decode support
        Ok(())
    }

    fn submit_pending(&mut self, _frames: &mut Vec<DecodedFrame>) -> Result<()> {
        let Some(p) = self.pending.take() else { return Ok(()) };
        if p.slices.is_empty() {
            return Err(decode_err("a picture without tile groups"));
        }

        let target_id = self.accel.surfaces().get(p.target).copied().ok_or_else(|| decode_err("surface out of range"))?;

        let mut pic = ffi::VAPictureParameterBufferAV1::default();
        pic.CurrPic = ffi::VAPictureAV1 {
            picture_id: target_id,
            frame_order_cnt: 0,
            flags: 0,
            va_reserved: [0; ffi::VA_PADDING_LOW],
        };
        pic.ReferenceFrames = [ffi::VAPictureAV1::INVALID; 8];
        pic.pic_width_in_luma_samples = self.size.0 as u16;
        pic.pic_height_in_luma_samples = self.size.1 as u16;
        pic.profile = 0;
        pic.still_picture = 0;
        pic.seq_fields = 0;
        pic.pic_fields = 0;
        pic.bit_depth_luma_minus8 = 0;
        pic.bit_depth_chroma_minus8 = 0;
        pic.init_qp = 0;
        pic.va_reserved = [0; ffi::VA_PADDING_MEDIUM];

        self.accel.decode_av1(p.target, &pic, &p.slices).map_err(decode_err)?;

        Ok(())
    }
}

fn slice_params(obu: &[u8]) -> Result<ffi::VASliceParameterBufferAV1> {
    let mut s = ffi::VASliceParameterBufferAV1::default();
    s.slice_data_size = u32::try_from(obu.len()).map_err(|_| decode_err("slice too large"))?;
    s.slice_data_offset = 0;
    s.slice_data_flag = ffi::VA_SLICE_DATA_FLAG_ALL;
    s.slice_data_byte_offset = 0;
    s.slice_segment_address = 0;
    s.RefPicList = [[0; 8]; 2];
    s.slice_fields = 0;
    s.slice_qp_delta = 0;
    s.tile_cols = 0;
    s.tile_rows = 0;
    s.tile_col_start_sb = 0;
    s.tile_row_start_sb = 0;
    s.tile_col_size_minus1 = 0;
    s.tile_row_size_minus1 = 0;
    s.va_reserved = [0; ffi::VA_PADDING_LOW];
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::Recorder;

    #[test]
    fn av1_decoder_state_is_send() {
        fn is_send<T: Send>() {}
        is_send::<super::Front<Recorder>>();
    }
}