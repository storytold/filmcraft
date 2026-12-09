//! Stateless VP8 front end for VA-API (RFC 6386).
//!
//! Parses each VP8 frame's uncompressed tag and compressed header (bool-coded), maintains the
//! persistent entropy probability tables and 3 reference surface slots (`last`, `golden`,
//! `altref`), and drives [`super::Accel::decode_vp8`].

use filmcraft_frame::VideoFrame;

use super::Accel;
use super::ffi::{
    VA_INVALID_SURFACE, VABoolCoderContextVPX, VAIQMatrixBufferVP8, VAPictureParameterBufferVP8, VAProbabilityDataBufferVP8, VASliceParameterBufferVP8,
    VASurfaceID, vp8_pic_bits,
};

const COEFF_UPDATE_PROBS: [u8; 1056] = [
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 176, 246, 255, 255, 255, 255, 255, 255, 255, 255, 255, 223, 241, 252, 255, 255, 255, 255, 255, 255, 255, 255, 249, 253, 253, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 244, 252, 255, 255, 255, 255, 255, 255, 255, 255, 234, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 253, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 246, 254, 255, 255, 255, 255, 255, 255, 255, 255, 239, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 254,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 254, 254, 255, 255, 255, 255, 255, 255, 255,
    255, 254, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 253, 255, 254, 255, 255, 255, 255, 255, 255, 250, 255, 254, 255, 254, 255, 255, 255,
    255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 217, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 225, 252, 241, 253,
    255, 255, 254, 255, 255, 255, 255, 234, 250, 241, 250, 253, 255, 253, 254, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 223, 254,
    254, 255, 255, 255, 255, 255, 255, 255, 255, 238, 253, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    249, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 253, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 247, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 253, 254, 255, 255, 255, 255,
    255, 255, 255, 255, 252, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 254, 255, 255,
    255, 255, 255, 255, 255, 255, 253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 253,
    255, 255, 255, 255, 255, 255, 255, 255, 250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 186, 251, 250, 255, 255, 255, 255, 255, 255, 255, 255, 234, 251, 244, 254, 255, 255, 255, 255, 255, 255, 255, 251, 251, 243, 253, 254, 255, 254, 255,
    255, 255, 255, 255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 236, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 253, 253, 254, 254, 255,
    255, 255, 255, 255, 255, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 254, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 248, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 250, 254, 252,
    254, 255, 255, 255, 255, 255, 255, 255, 248, 254, 249, 253, 255, 255, 255, 255, 255, 255, 255, 255, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255, 246,
    253, 253, 255, 255, 255, 255, 255, 255, 255, 255, 252, 254, 251, 254, 254, 255, 255, 255, 255, 255, 255, 255, 254, 252, 255, 255, 255, 255, 255, 255, 255,
    255, 248, 254, 253, 255, 255, 255, 255, 255, 255, 255, 255, 253, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 254, 255, 255, 255, 255, 255,
    255, 255, 255, 245, 251, 254, 255, 255, 255, 255, 255, 255, 255, 255, 253, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 251, 253, 255, 255, 255,
    255, 255, 255, 255, 255, 252, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 252, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 249, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    253, 255, 255, 255, 255, 255, 255, 255, 255, 250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255,
];

/// `default_coeff_probs` (RFC 6386), 1056 entries.
const DEFAULT_COEFF_PROBS: [u8; 1056] = [
    128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 253, 136, 254, 255, 228, 219, 128, 128, 128, 128, 128, 189, 129, 242, 255, 227, 213, 255, 219, 128, 128, 128, 106, 126, 227, 252, 214, 209, 255,
    255, 128, 128, 128, 1, 98, 248, 255, 236, 226, 255, 255, 128, 128, 128, 181, 133, 238, 254, 221, 234, 255, 154, 128, 128, 128, 78, 134, 202, 247, 198, 180,
    255, 219, 128, 128, 128, 1, 185, 249, 255, 243, 255, 128, 128, 128, 128, 128, 184, 150, 247, 255, 236, 224, 128, 128, 128, 128, 128, 77, 110, 216, 255,
    236, 230, 128, 128, 128, 128, 128, 1, 101, 251, 255, 241, 255, 128, 128, 128, 128, 128, 170, 139, 241, 252, 236, 209, 255, 255, 128, 128, 128, 37, 116,
    196, 243, 228, 255, 255, 255, 128, 128, 128, 1, 204, 254, 255, 245, 255, 128, 128, 128, 128, 128, 207, 160, 250, 255, 238, 128, 128, 128, 128, 128, 128,
    102, 103, 231, 255, 211, 171, 128, 128, 128, 128, 128, 1, 152, 252, 255, 240, 255, 128, 128, 128, 128, 128, 177, 135, 243, 255, 234, 225, 128, 128, 128,
    128, 128, 80, 129, 211, 255, 194, 224, 128, 128, 128, 128, 128, 1, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128, 246, 1, 255, 128, 128, 128, 128, 128,
    128, 128, 128, 255, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 198, 35, 237, 223, 193, 187, 162, 160, 145, 155, 62, 131, 45, 198, 221, 172, 176,
    220, 157, 252, 221, 1, 68, 47, 146, 208, 149, 167, 221, 162, 255, 223, 128, 1, 149, 241, 255, 221, 224, 255, 255, 128, 128, 128, 184, 141, 234, 253, 222,
    220, 255, 199, 128, 128, 128, 81, 99, 181, 242, 176, 190, 249, 202, 255, 255, 128, 1, 129, 232, 253, 214, 197, 242, 196, 255, 255, 128, 99, 121, 210, 250,
    201, 198, 255, 202, 128, 128, 128, 23, 91, 163, 242, 170, 187, 247, 210, 255, 255, 128, 1, 200, 246, 255, 234, 255, 128, 128, 128, 128, 128, 109, 178, 241,
    255, 231, 245, 255, 255, 128, 128, 128, 44, 130, 201, 253, 205, 192, 255, 255, 128, 128, 128, 1, 132, 239, 251, 219, 209, 255, 165, 128, 128, 128, 94, 136,
    225, 251, 218, 190, 255, 255, 128, 128, 128, 22, 100, 174, 245, 186, 161, 255, 199, 128, 128, 128, 1, 182, 249, 255, 232, 235, 128, 128, 128, 128, 128,
    124, 143, 241, 255, 227, 234, 128, 128, 128, 128, 128, 35, 77, 181, 251, 193, 211, 255, 205, 128, 128, 128, 1, 157, 247, 255, 236, 231, 255, 255, 128, 128,
    128, 121, 141, 235, 255, 225, 227, 255, 255, 128, 128, 128, 45, 99, 188, 251, 195, 217, 255, 224, 128, 128, 128, 1, 1, 251, 255, 213, 255, 128, 128, 128,
    128, 128, 203, 1, 248, 255, 255, 128, 128, 128, 128, 128, 128, 137, 1, 177, 255, 224, 255, 128, 128, 128, 128, 128, 253, 9, 248, 251, 207, 208, 255, 192,
    128, 128, 128, 175, 13, 224, 243, 193, 185, 249, 198, 255, 255, 128, 73, 17, 171, 221, 161, 179, 236, 167, 255, 234, 128, 1, 95, 247, 253, 212, 183, 255,
    255, 128, 128, 128, 239, 90, 244, 250, 211, 209, 255, 255, 128, 128, 128, 155, 77, 195, 248, 188, 195, 255, 255, 128, 128, 128, 1, 24, 239, 251, 218, 219,
    255, 205, 128, 128, 128, 201, 51, 219, 255, 196, 186, 128, 128, 128, 128, 128, 69, 46, 190, 239, 201, 218, 255, 228, 128, 128, 128, 1, 191, 251, 255, 255,
    128, 128, 128, 128, 128, 128, 223, 165, 249, 255, 213, 255, 128, 128, 128, 128, 128, 141, 124, 248, 255, 255, 128, 128, 128, 128, 128, 128, 1, 16, 248,
    255, 255, 128, 128, 128, 128, 128, 128, 190, 36, 230, 255, 236, 255, 128, 128, 128, 128, 128, 149, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128, 1, 226,
    255, 128, 128, 128, 128, 128, 128, 128, 128, 247, 192, 255, 128, 128, 128, 128, 128, 128, 128, 128, 240, 128, 255, 128, 128, 128, 128, 128, 128, 128, 128,
    1, 134, 252, 255, 255, 128, 128, 128, 128, 128, 128, 213, 62, 250, 255, 255, 128, 128, 128, 128, 128, 128, 55, 93, 255, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128, 128,
    128, 128, 128, 202, 24, 213, 235, 186, 191, 220, 160, 240, 175, 255, 126, 38, 182, 232, 169, 184, 228, 174, 255, 187, 128, 61, 46, 138, 219, 151, 178, 240,
    170, 255, 216, 128, 1, 112, 230, 250, 199, 191, 247, 159, 255, 255, 128, 166, 109, 228, 252, 211, 215, 255, 174, 128, 128, 128, 39, 77, 162, 232, 172, 180,
    245, 178, 255, 255, 128, 1, 52, 220, 246, 198, 199, 249, 220, 255, 255, 128, 124, 74, 191, 243, 183, 193, 250, 221, 255, 255, 128, 24, 71, 130, 219, 154,
    170, 243, 182, 255, 255, 128, 1, 182, 225, 249, 219, 240, 255, 224, 128, 128, 128, 149, 150, 226, 252, 216, 205, 255, 171, 128, 128, 128, 28, 108, 170,
    242, 183, 194, 254, 223, 255, 255, 128, 1, 81, 230, 252, 204, 203, 255, 192, 128, 128, 128, 123, 102, 209, 247, 188, 196, 255, 233, 128, 128, 128, 20, 95,
    153, 243, 164, 173, 255, 203, 128, 128, 128, 1, 222, 248, 255, 216, 213, 128, 128, 128, 128, 128, 168, 175, 246, 252, 235, 205, 255, 255, 128, 128, 128,
    47, 116, 215, 255, 211, 212, 255, 255, 128, 128, 128, 1, 121, 236, 253, 212, 214, 255, 255, 128, 128, 128, 141, 84, 213, 252, 201, 202, 255, 219, 128, 128,
    128, 42, 80, 160, 240, 162, 185, 255, 205, 128, 128, 128, 1, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128, 244, 1, 255, 128, 128, 128, 128, 128, 128,
    128, 128, 238, 1, 255, 128, 128, 128, 128, 128, 128, 128, 128,
];

const MV_UPDATE_PROBS: [u8; 38] = [
    237, 246, 253, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 250, 250, 252, 254, 254, 231, 243, 245, 253, 254, 254, 254, 254, 254, 254, 254, 254,
    254, 254, 251, 251, 254, 254, 254,
];

/// `default_mv_context` (RFC 6386), 38 entries.
const DEFAULT_MV_PROBS: [u8; 38] = [
    162, 128, 225, 146, 172, 147, 214, 39, 156, 128, 129, 132, 75, 145, 178, 206, 239, 254, 254, 164, 128, 204, 170, 119, 235, 140, 230, 228, 128, 130, 130,
    74, 148, 180, 203, 236, 254, 254,
];

const KF_YMODE_PROBS: [u8; 4] = [145, 156, 163, 128];

/// `kf_uv_mode_prob` (RFC 6386), 3 entries.
const KF_UV_MODE_PROBS: [u8; 3] = [142, 114, 183];

/// `ymode_prob` (RFC 6386), 4 entries.
const YMODE_PROBS: [u8; 4] = [112, 86, 140, 37];

/// `uv_mode_prob` (RFC 6386), 3 entries.
const UV_MODE_PROBS: [u8; 3] = [162, 101, 204];

/// Number of VA surfaces the VP8 DPB needs: 3 reference slots + 1 current output target.
pub const SURFACES: usize = 4;

fn default_coeff_probs() -> [[[[u8; 11]; 3]; 8]; 4] {
    let mut out = [[[[0u8; 11]; 3]; 8]; 4];
    for (dst, &src) in out.iter_mut().flatten().flatten().flatten().zip(DEFAULT_COEFF_PROBS.iter()) {
        *dst = src;
    }
    out
}

fn default_mv_probs() -> [[u8; 19]; 2] {
    let mut out = [[0u8; 19]; 2];
    for (dst, &src) in out.iter_mut().flatten().zip(DEFAULT_MV_PROBS.iter()) {
        *dst = src;
    }
    out
}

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
        VABoolCoderContextVPX { range: self.range as u8, value: (self.value >> 8) as u8, count: ((8 - self.bit_count) & 7) as u8 }
    }

    fn bit_offset(&self) -> usize {
        // The two bytes loaded at initialization are lookahead.
        (self.pos - 2) * 8 + self.bit_count as usize
    }
}

/// Persistent VP8 entropy + reference state across frames.
pub(crate) struct Front {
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
            y_mode_probs: YMODE_PROBS,
            uv_mode_probs: UV_MODE_PROBS,
            mv_probs: default_mv_probs(),
            coeff_probs: default_coeff_probs(),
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
            for (segments, bits) in self.seg_feature_data.iter_mut().zip([7, 6]) {
                for value in segments {
                    *value = if bd.read_flag()? { bd.read_signed(bits)? } else { 0 };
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

    fn parse_loop_filter(&mut self, bd: &mut BoolDecoder<'_>) -> Result<(u32, u8, u32, bool, bool), String> {
        let filter_type = u32::from(bd.read_flag()?);
        let loop_filter_level = bd.read_lit(6)? as u8;
        let sharpness_level = bd.read_lit(3)?;
        let lf_adj_enable = bd.read_flag()?;
        let lf_delta_update = lf_adj_enable && bd.read_flag()?;
        if lf_delta_update {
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
        Ok((filter_type, loop_filter_level, sharpness_level, lf_adj_enable, lf_delta_update))
    }

    fn parse_coeff_probs(&self, bd: &mut BoolDecoder<'_>) -> Result<[[[[u8; 11]; 3]; 8]; 4], String> {
        let mut coeff_probs = self.coeff_probs;
        for (i, plane) in coeff_probs.iter_mut().enumerate() {
            for (j, band) in plane.iter_mut().enumerate() {
                for (k, ctx) in band.iter_mut().enumerate() {
                    for (l, prob) in ctx.iter_mut().enumerate() {
                        let idx = ((i * 8 + j) * 3 + k) * 11 + l;
                        if bd.read_bool(COEFF_UPDATE_PROBS[idx])? {
                            *prob = bd.read_lit(8)? as u8;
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

    fn parse_mode_and_mv_probs(&self, bd: &mut BoolDecoder<'_>, key_frame: bool) -> Result<(u8, u8, u8, [u8; 4], [u8; 3], [[u8; 19]; 2]), String> {
        let mut y_mode_probs = if key_frame { KF_YMODE_PROBS } else { self.y_mode_probs };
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
                if bd.read_bool(MV_UPDATE_PROBS[c * 19 + i])? {
                    mv_probs[c][i] = ((bd.read_lit(7)? << 1).max(1)) as u8;
                }
            }
        }
        Ok((prob_intra, prob_last, prob_gf, y_mode_probs, uv_mode_probs, mv_probs))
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
    pub fn decode_frame(&mut self, accel: &mut dyn Accel, frame: &[u8]) -> Result<Option<VideoFrame>, String> {
        if frame.len() < 3 {
            return Err("VP8 frame shorter than 3-byte tag".into());
        }
        let tag = u32::from(frame[0]) | (u32::from(frame[1]) << 8) | (u32::from(frame[2]) << 16);
        let key_frame = (tag & 1) == 0;
        let version = (tag >> 1) & 7;
        let show_frame = ((tag >> 4) & 1) != 0;
        let first_part_size = (tag >> 5) as usize;

        // A seek resets the reference slots. An inter frame is decoded from them (the driver gets
        // their surfaces), so it must not reach VA-API until a key frame has refilled all three;
        // refusing is an error, as in the software decoder, so HybridDecoder falls back to it.
        if !key_frame && (self.last.is_none() || self.golden.is_none() || self.altref.is_none()) {
            return Err("VP8 inter frame before a key frame".into());
        }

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
            let size = (u32::from(raw_w & 0x3fff), u32::from(raw_h & 0x3fff));
            if size != (self.width, self.height) {
                return Err("VP8 keyframe dimensions differ from the VA-API surfaces".into());
            }
            hdr_offset = 10;
            self.y_mode_probs = YMODE_PROBS;
            self.uv_mode_probs = UV_MODE_PROBS;
            self.mv_probs = default_mv_probs();
            self.coeff_probs = default_coeff_probs();
            self.seg_feature_data = [[0; 4]; 2];
            self.seg_abs_delta = false;
            self.seg_tree_probs = [255; 3];
            self.ref_lf_deltas = [0; 4];
            self.mode_lf_deltas = [0; 4];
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
        let (filter_type, loop_filter_level, sharpness_level, lf_adj_enable, lf_delta_update) = self.parse_loop_filter(&mut bd)?;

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
            if !key_frame {
                self.y_mode_probs = y_mode_probs;
                self.uv_mode_probs = uv_mode_probs;
                self.mv_probs = mv_probs;
            }
        }

        let target = self.pick_target();
        let target_surface = *accel.surfaces().get(target).ok_or_else(|| "missing target VA surface".to_string())?;

        let pic_fields = u32::from(!key_frame) << vp8_pic_bits::KEY_FRAME
            | version << vp8_pic_bits::VERSION
            | u32::from(seg_enabled) << vp8_pic_bits::SEGMENTATION_ENABLED
            | u32::from(update_mb_seg_map) << vp8_pic_bits::UPDATE_MB_SEGMENTATION_MAP
            | u32::from(update_seg_data) << vp8_pic_bits::UPDATE_SEGMENT_FEATURE_DATA
            | filter_type << vp8_pic_bits::FILTER_TYPE
            | sharpness_level << vp8_pic_bits::SHARPNESS_LEVEL
            | u32::from(lf_adj_enable) << vp8_pic_bits::LOOP_FILTER_ADJ_ENABLE
            | u32::from(lf_delta_update) << vp8_pic_bits::MODE_REF_LF_DELTA_UPDATE
            | u32::from(sign_bias_golden) << vp8_pic_bits::SIGN_BIAS_GOLDEN
            | u32::from(sign_bias_altref) << vp8_pic_bits::SIGN_BIAS_ALTERNATE
            | u32::from(mb_no_coeff_skip) << vp8_pic_bits::MB_NO_COEFF_SKIP
            | u32::from(loop_filter_level == 0) << vp8_pic_bits::LOOP_FILTER_DISABLE;

        let mut lf_levels = [loop_filter_level; 4];
        for seg in 0..4 {
            if seg_enabled {
                let d = i32::from(self.seg_feature_data[1][seg]);
                let lf = if self.seg_abs_delta { d } else { i32::from(loop_filter_level) + d };
                lf_levels[seg] = lf.clamp(0, 63) as u8;
            }
        }
        let q_index =
            quant_indices(seg_enabled, self.seg_abs_delta, self.seg_feature_data[0], y_ac_qi, [y_dc_delta, y2_dc_delta, y2_ac_delta, uv_dc_delta, uv_ac_delta]);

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

        let macroblock_offset = bd.bit_offset();
        let part_sizes = Self::parse_partition_sizes(frame, hdr_offset, first_part_size, num_parts, macroblock_offset)?;

        let slice = VASliceParameterBufferVP8 {
            slice_data_size: (frame.len() - hdr_offset) as u32,
            slice_data_offset: 0,
            slice_data_flag: 0,
            macroblock_offset: macroblock_offset as u32,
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
    fn control_partition_handoff_crosses_the_byte_boundary() {
        let control = [0; 4];
        let mut decoder = BoolDecoder::new(&control).unwrap();
        for _ in 0..7 {
            assert!(!decoder.read_flag().unwrap());
        }
        for (offset, count, remaining) in [(7, 1, 3), (8, 0, 3), (9, 7, 2)] {
            assert!(!decoder.read_flag().unwrap());
            assert_eq!(decoder.bit_offset(), offset);
            assert_eq!(decoder.va_context().count, count);
            let partitions = Front::parse_partition_sizes(&control, 0, control.len(), 1, offset).unwrap();
            assert_eq!(partitions[0], remaining);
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
        assert_eq!(submitted_key.pic.mv_probs, default_mv_probs());
        assert_eq!(submitted_key.prob.dct_coeff_probs, default_coeff_probs(), "no coefficient updates: the persistent table");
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
        assert_eq!(submitted_inter.pic.y_mode_probs, YMODE_PROBS);
        assert_eq!(submitted_inter.pic.uv_mode_probs, UV_MODE_PROBS);
        assert_eq!(submitted_inter.pic.mv_probs, default_mv_probs());
        assert_eq!(submitted_inter.prob.dct_coeff_probs, default_coeff_probs());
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
}
