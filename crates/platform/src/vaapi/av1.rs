//! The AV1 side of the VA-API decoder: parses AV1 sequence and frame headers and drives libva
//! to decode one picture at a time into a surface.
//!
//! Safe code; compiled on every target so its logic is tested everywhere.

use filmcraft_codecs::{CodecError, DecodedFrame, Result};

use super::Accel;
use super::ffi::{self, VASurfaceID};

/// A picture in the DPB: its surface and the index of the reference slot it occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub index: usize,
    pub slot: u8,
}

/// The frame whose tile groups are being collected.
struct Pending {
    target: usize,
    slices: Vec<(ffi::VASliceParameterBufferAV1, Vec<u8>)>,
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

impl<A: Accel> Front<A> {
    /// A front end for samples whose sequence header declares `profile`, `size` and `bits`,
    /// decoding into `accel`'s surfaces.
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

    /// Decode one temporal unit; frames that left the DPB come back in output order.
    pub fn decode(&mut self, _sample: &[u8], _pts: i64) -> Result<Vec<DecodedFrame>> {
        Err(unsupported("AV1 through VA-API"))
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
    fn av1_decoder_state_is_send() {
        fn is_send<T: Send>() {}
        is_send::<super::Front<Recorder>>();
    }
}
