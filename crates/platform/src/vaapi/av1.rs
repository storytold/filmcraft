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
    ///
    /// Returns an error: AV1 decode through VA-API is not yet implemented.
    pub fn new(
        _accel: A,
        _length_size: usize,
        _size: (u32, u32),
        _bits: u32,
        _parameter_sets: &[Vec<u8>],
    ) -> Result<Self> {
        Err(unsupported("AV1 through VA-API"))
    }

    pub fn accel(&self) -> &A {
        unreachable!("AV1 front end is not implemented")
    }

    /// Decode one temporal unit; frames that left the DPB come back in output order.
    pub fn decode(&mut self, _sample: &[u8], _pts: i64) -> Result<Vec<DecodedFrame>> {
        unreachable!("AV1 front end is not implemented")
    }

    /// Output every picture still held for reordering (references stay for what follows).
    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        unreachable!("AV1 front end is not implemented")
    }

    /// Forget every picture (after a seek).
    pub fn reset(&mut self) {
        unreachable!("AV1 front end is not implemented")
    }
}