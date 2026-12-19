//! Hardware decoding through NVDEC (Linux, NVIDIA's proprietary driver).
//!
//! Unlike VA-API, NVDEC brings its own stream parser (`libnvcuvid`): [`cuvid::Session`] is fed
//! Unlike VA-API, NVDEC brings its own stream parser (`libnvcuvid`): [`cuvid::Session`] is fed
//! Annex B access units for H.264 / HEVC, raw VP8 frames and raw frame or OBU samples for VP9 / AV1,
//! and returns pictures in presentation order, read back from the GPU through the CUDA driver. Both
//! libraries are loaded at run time; without them there is no NVDEC decoder, never a failure to
//! start. H.264 8-bit, HEVC 8- / 10-bit, VP8 8-bit, VP9 profile 0 8-bit / profile 2 10-bit and AV1
//! Main 8- / 10-bit, all 4:2:0 progressive; everything else stays with VA-API or in software.
//!
//! The FFI is in [`ffi`] (declarations) and [`cuvid`] (calls); the rest of this module is safe code.

#[allow(unsafe_code)]
pub mod cuvid;
pub mod ffi;
#[allow(unsafe_code)]
pub mod vulkan;

#[cfg(test)]
mod abi_tests;

use std::ffi::c_int;

use filmcraft_codecs::hw::{FrameCodec, NalCodec, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};

use crate::annexb::to_annex_b;
use crate::biplanar::Geometry;

/// An NVDEC decoder for one H.264, HEVC, VP8, VP9, or AV1 stream.
pub struct NvDecoder {
    session: cuvid::Session,
    info: StreamInfo,
    name: &'static str,
    /// Whether the parser has the stream's parameter sets (sent with the first sample after a reset).
    primed: bool,
    /// HEVC, after starting at a CRA / BLA picture: its RASL pictures (they refer to pictures
    /// before it) are not fed until the next random access point.
    skip_rasl: bool,
    fed: u64,
    fail_after: Option<u64>,
}

fn select_codec(info: &StreamInfo) -> std::result::Result<(c_int, (u32, u32), Geometry, usize, &'static str), String> {
    match info {
        StreamInfo::Nal(nal) => {
            let bits = nal.bit_depth_luma;
            let taken = match nal.codec {
                NalCodec::H264 => bits == 8,
                NalCodec::Hevc => matches!(bits, 8 | 10),
            };
            if !taken || nal.chroma_format_idc != 1 || nal.bit_depth_chroma != bits || nal.interlaced {
                return Err(format!(
                    "{} chroma format {} at {bits}/{}-bit is not taken",
                    if nal.interlaced { "interlaced" } else { "progressive" },
                    nal.chroma_format_idc,
                    nal.bit_depth_chroma
                ));
            }
            let (codec_id, name) = match nal.codec {
                NalCodec::H264 => (ffi::cudaVideoCodec_H264, "NVDEC H.264"),
                NalCodec::Hevc => (ffi::cudaVideoCodec_HEVC, "NVDEC HEVC"),
            };
            let geometry = Geometry { crop: nal.crop, bits, color: nal.color, par: nal.par };
            Ok((codec_id, nal.coded, geometry, nal.reorder, name))
        }
        StreamInfo::Frame(frame) => {
            let bits = frame.bit_depth;
            let (codec_id, name) = match frame.codec {
                FrameCodec::Vp8 => {
                    if bits != 8 || frame.subsampling != (1, 1) || frame.mono {
                        return Err(format!("NVDEC does not take {:?} ({bits}-bit)", frame.codec));
                    }
                    (ffi::cudaVideoCodec_VP8, "NVDEC VP8")
                }
                FrameCodec::Vp9 => {
                    if !matches!((frame.profile, bits), (0, 8) | (2, 10)) || frame.subsampling != (1, 1) {
                        return Err(format!("VP9 profile {} at {bits}-bit is not taken", frame.profile));
                    }
                    (ffi::cudaVideoCodec_VP9, "NVDEC VP9")
                }
                FrameCodec::Av1 => {
                    if frame.profile != 0 || !matches!(bits, 8 | 10) || frame.subsampling != (1, 1) || frame.mono {
                        return Err(format!("AV1 profile {} at {bits}-bit is not taken", frame.profile));
                    }
                    (ffi::cudaVideoCodec_AV1, "NVDEC AV1")
                }
            };
            // `frame.size` is the visible picture. NVDEC decodes a coded extent, which the driver
            // rounds up to its own alignment from at least the even size it requires; its sequence
            // callback reports that extent and readback follows it. The visible rectangle stays
            // the display crop applied when the picture is read back. NVDEC rejects odd coded
            // dimensions, and VP8 codes any size: the even-rounded extent is the coded size, and
            // the frames are cropped back to the visible picture when they are read out.
            let visible = frame.size;
            let coded = (
                visible.0.checked_add(visible.0 % 2).ok_or("NVDEC picture width overflows")?,
                visible.1.checked_add(visible.1 % 2).ok_or("NVDEC picture height overflows")?,
            );
            let geometry = Geometry { crop: (0, 0, visible.0, visible.1), bits, color: frame.color.unwrap_or_default(), par: (1, 1) };
            Ok((codec_id, coded, geometry, 0, name))
        }
    }
}

pub(crate) fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
    if let Some(nal) = filmcraft_codecs::hw::NalStreamInfo::from_entry(entry) {
        return nal.ok().map(StreamInfo::Nal);
    }
    filmcraft_codecs::hw::FrameStreamInfo::from_entry(entry)?.ok().map(StreamInfo::Frame)
}

impl NvDecoder {
    /// A decoder for the stream `info` describes, or why NVDEC does not take it on this system.
    pub fn new(info: StreamInfo) -> std::result::Result<Self, String> {
        let (codec_id, coded, geometry, reorder, name) = select_codec(&info)?;
        let session = cuvid::Session::new(codec_id, coded, geometry, reorder)?;
        Ok(Self { session, info, name, primed: false, skip_rasl: false, fed: 0, fail_after: None })
    }

    /// Test hook: fail every decode call after the first `n` (a GPU lost mid-stream).
    pub fn fail_after(&mut self, n: u64) {
        self.fail_after = Some(n);
    }
}

fn split_vp9_superframe(sample: &[u8]) -> Vec<&[u8]> {
    let n = sample.len();
    if n < 2 {
        return vec![sample];
    }
    let marker = sample[n - 1];
    if (marker & 0xe0) != 0xc0 {
        return vec![sample];
    }
    let bytes_per_len = ((marker >> 3) & 3) as usize + 1;
    let count = (marker & 7) as usize + 1;
    let index_size = 2 + count * bytes_per_len;
    if n < index_size || sample[n - index_size] != marker {
        return vec![sample];
    }
    let payload_end = n - index_size;
    let index = &sample[payload_end + 1..n - 1];
    let mut frames = Vec::with_capacity(count);
    let mut off = 0usize;
    for i in 0..count {
        let mut sz = 0usize;
        for b in 0..bytes_per_len {
            sz |= usize::from(index[i * bytes_per_len + b]) << (b * 8);
        }
        let Some(end) = off.checked_add(sz) else { return vec![sample] };
        if end > payload_end {
            return vec![sample];
        }
        frames.push(&sample[off..end]);
        off = end;
    }
    if off != payload_end || frames.is_empty() { vec![sample] } else { frames }
}

fn obu_next(data: &[u8], pos: usize) -> Option<(u8, usize)> {
    let h = *data.get(pos)?;
    let obu_type = (h >> 3) & 0x0f;
    let ext = usize::from((h & 0x04) != 0);
    let has_size = (h & 0x02) != 0;
    let mut p = pos + 1 + ext;
    if !has_size {
        return Some((obu_type, data.len()));
    }
    let mut size = 0u64;
    let mut shift = 0u32;
    let mut found = false;
    for i in 0..8 {
        let b = *data.get(p + i)?;
        size |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            p += i + 1;
            found = true;
            break;
        }
        shift += 7;
    }
    if !found {
        return None;
    }
    let end = p.checked_add(usize::try_from(size).ok()?)?;
    (end <= data.len()).then_some((obu_type, end))
}

fn split_av1_frames(sample: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut pos = 0usize;
    let mut seen_frame = false;
    while pos < sample.len() {
        let Some((obu_type, end)) = obu_next(sample, pos) else { return vec![sample] };
        if matches!(obu_type, 3 | 6) {
            if seen_frame && pos > start {
                out.push(&sample[start..pos]);
                start = pos;
            }
            seen_frame = true;
        }
        if end <= pos {
            return vec![sample];
        }
        pos = end;
    }
    if start < sample.len() {
        out.push(&sample[start..]);
    }
    if out.is_empty() { vec![sample] } else { out }
}

fn frames(out: Vec<(i64, filmcraft_frame::VideoFrame)>) -> Vec<DecodedFrame> {
    out.into_iter().map(|(pts, frame)| DecodedFrame { pts, frame, draft: false }).collect()
}

fn account_output_bytes(total: usize, count: usize, picture_bytes: usize) -> Result<usize> {
    count
        .checked_mul(picture_bytes)
        .and_then(|n| total.checked_add(n))
        .filter(|&n| n <= cuvid::MAX_READY_BYTES)
        .ok_or_else(|| CodecError::Decode("NVDEC output queue exceeds its memory limit".into()))
}

impl VideoDecoder for NvDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.fed += 1;
        if self.fail_after.is_some_and(|n| self.fed > n) {
            return Err(CodecError::Decode("NVDEC decoder failed (test hook)".into()));
        }
        match &self.info {
            StreamInfo::Nal(nal) => {
                if nal.codec == NalCodec::Hevc {
                    let types = nal.nal_types(sample);
                    if nal.is_irap(sample) {
                        // IDR pictures (19, 20) have no RASL pictures
                        self.skip_rasl = !self.primed && !types.iter().any(|t| matches!(t, 19 | 20));
                    } else if self.skip_rasl && types.iter().any(|t| matches!(t, 8 | 9)) {
                        // Not output by any decoder (the software one drops them too); the parser drops
                        // them as well, but then shows the CRA picture with the last one's timestamp.
                        return Ok(Vec::new());
                    }
                }
                let data = to_annex_b(nal, sample, !self.primed).map_err(CodecError::Decode)?;
                self.primed = true;
                self.session.feed(&data, pts).map(frames).map_err(CodecError::Decode)
            }
            StreamInfo::Frame(frame) => {
                // A fresh parser has decoded none of the reference pictures an inter frame
                // names, and the NVDEC driver dereferences them anyway (on WSL2 it faults in
                // cuvidDecodePicture): decline it here, before any parser call, so the hybrid
                // path falls back to software. `primed` stays false for the next key frame.
                if !self.primed && !frame.is_random_access(sample) {
                    return Err(CodecError::Decode(format!("{} cannot start at a non-key frame", self.name)));
                }
                let mut prepended = Vec::new();
                let data: &[u8] = if frame.codec == FrameCodec::Av1 && !self.primed && !frame.config_obus.is_empty() && !frame.carries_sequence_header(sample) {
                    let total = frame.config_obus.len().checked_add(sample.len()).ok_or_else(|| CodecError::Decode("AV1 sample size overflows".into()))?;
                    prepended.try_reserve_exact(total).map_err(|e| CodecError::Decode(format!("AV1 sample allocation failed: {e}")))?;
                    prepended.extend_from_slice(&frame.config_obus);
                    prepended.extend_from_slice(sample);
                    &prepended
                } else {
                    sample
                };
                let subframes = match frame.codec {
                    FrameCodec::Vp8 => vec![data],
                    FrameCodec::Vp9 => split_vp9_superframe(data),
                    FrameCodec::Av1 => split_av1_frames(data),
                };
                self.primed = true;
                let mut out = Vec::new();
                let mut out_bytes = 0usize;
                for sub in subframes {
                    if frame.codec == FrameCodec::Vp9
                        && let Some(p) = frame.picture_params(sub)
                    {
                        self.session.set_color(p.color);
                    }
                    let decoded = self.session.feed(sub, pts).map_err(CodecError::Decode)?;
                    if !decoded.is_empty() {
                        let pic_bytes = self.session.picture_bytes().map_err(CodecError::Decode)?;
                        out_bytes = account_output_bytes(out_bytes, decoded.len(), pic_bytes)?;
                        out.extend(frames(decoded));
                    }
                }
                Ok(out)
            }
        }
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        // the parser starts over after an end of stream
        self.primed = false;
        match self.session.flush() {
            Ok(out) => frames(out),
            Err(e) => {
                log::warn!("{}: {e} while flushing", self.name);
                Vec::new()
            }
        }
    }

    fn reset(&mut self) {
        self.primed = false;
        self.session.reset();
    }

    fn name(&self) -> &str {
        self.name
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        match &self.info {
            StreamInfo::Nal(nal) => nal.is_disposable(sample),
            StreamInfo::Frame(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(codec: FrameCodec, profile: u8, bits: u32, subsampling: (u8, u8)) -> StreamInfo {
        StreamInfo::Frame(filmcraft_codecs::hw::FrameStreamInfo::for_tests(codec, profile, bits, subsampling, (1920, 1080)))
    }

    /// An SVT-AV1 `av1C` sequence header (1280x720, 10-bit Main profile).
    const AV1C: [u8; 14] = [0x0a, 0x0c, 0x02, 0x00, 0x00, 0x2d, 0x6a, 0x67, 0xfd, 0x9e, 0x01, 0x7c, 0x20, 0x20];

    fn entry(format: &[u8; 4], codec: filmcraft_isobmff::CodecConfig, size: (u16, u16)) -> filmcraft_isobmff::SampleEntry {
        filmcraft_isobmff::SampleEntry {
            format: filmcraft_isobmff::FourCc::new(format),
            data_reference_index: 1,
            codec,
            video: Some(filmcraft_isobmff::VideoParams { width: size.0, height: size.1, ..filmcraft_isobmff::VideoParams::default() }),
            audio: None,
            bitrate: None,
        }
    }

    #[test]
    fn sample_entries_route_through_the_frame_model() {
        let vpc = filmcraft_isobmff::VpcConfig {
            profile: 0,
            level: 0,
            bit_depth: 8,
            chroma_subsampling: 1,
            full_range: false,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
            codec_init: Vec::new(),
        };
        let vp9 = stream_info(&entry(b"vp09", filmcraft_isobmff::CodecConfig::Vp9(vpc), (1920, 1080))).expect("a VP9 sample entry is a frame stream");
        assert!(matches!(&vp9, StreamInfo::Frame(_)));
        assert_eq!(select_codec(&vp9).unwrap().0, ffi::cudaVideoCodec_VP9);

        let av1c = filmcraft_isobmff::Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 0,
            seq_tier_0: false,
            high_bitdepth: true,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 0,
            initial_presentation_delay_minus_one: None,
            config_obus: AV1C.to_vec(),
        };
        let av1 = stream_info(&entry(b"av01", filmcraft_isobmff::CodecConfig::Av1(av1c), (1280, 720))).expect("an AV1 sample entry is a frame stream");
        assert!(matches!(&av1, StreamInfo::Frame(_)));
        assert_eq!(select_codec(&av1).unwrap().0, ffi::cudaVideoCodec_AV1);
    }

    #[test]
    fn selects_nvdec_codecs_for_vp9_and_av1_frame_streams() {
        assert_eq!(select_codec(&frame(FrameCodec::Vp9, 0, 8, (1, 1))).unwrap().0, ffi::cudaVideoCodec_VP9);
        assert_eq!(select_codec(&frame(FrameCodec::Vp9, 2, 10, (1, 1))).unwrap().0, ffi::cudaVideoCodec_VP9);
        assert_eq!(select_codec(&frame(FrameCodec::Av1, 0, 8, (1, 1))).unwrap().0, ffi::cudaVideoCodec_AV1);
        assert_eq!(select_codec(&frame(FrameCodec::Av1, 0, 10, (1, 1))).unwrap().0, ffi::cudaVideoCodec_AV1);
        assert!(select_codec(&frame(FrameCodec::Vp9, 0, 10, (1, 1))).is_err());
        assert!(select_codec(&frame(FrameCodec::Vp9, 2, 8, (1, 1))).is_err());
        assert!(select_codec(&frame(FrameCodec::Av1, 1, 8, (1, 1))).is_err());
        assert!(select_codec(&frame(FrameCodec::Av1, 0, 8, (0, 0))).is_err());
        let StreamInfo::Frame(mut mono) = frame(FrameCodec::Av1, 0, 8, (1, 1)) else { unreachable!() };
        mono.mono = true;
        assert!(select_codec(&StreamInfo::Frame(mono)).is_err());
    }

    #[test]
    fn frame_streams_keep_the_coded_extent_separate_from_the_display_crop() {
        // An odd visible size: NVDEC's coded extent is the even size above it, while the picture
        // read back is the visible rectangle.
        let StreamInfo::Frame(mut odd) = frame(FrameCodec::Vp9, 0, 8, (1, 1)) else { unreachable!() };
        odd.size = (1921, 1081);
        let (_, coded, geometry, _, _) = select_codec(&StreamInfo::Frame(odd)).unwrap();
        assert_eq!(coded, (1922, 1082));
        assert_eq!(geometry.crop, (0, 0, 1921, 1081));

        // An even visible size needs no rounding, and the crop is still the visible rectangle.
        let StreamInfo::Frame(mut even) = frame(FrameCodec::Av1, 0, 8, (1, 1)) else { unreachable!() };
        even.size = (1920, 1080);
        let (_, coded, geometry, _, _) = select_codec(&StreamInfo::Frame(even)).unwrap();
        assert_eq!(coded, (1920, 1080));
        assert_eq!(geometry.crop, (0, 0, 1920, 1080));

        // Rounding an unrepresentable size up is an error, not an overflow.
        let StreamInfo::Frame(mut huge) = frame(FrameCodec::Vp9, 0, 8, (1, 1)) else { unreachable!() };
        huge.size = (u32::MAX, 1080);
        assert!(select_codec(&StreamInfo::Frame(huge)).is_err());
    }

    #[test]
    fn splits_vp9_superframes_and_av1_temporal_units() {
        let single = [0x82u8, 0x00, 0x01];
        assert_eq!(split_vp9_superframe(&single), vec![&single[..]]);

        // 2-frame VP9 superframe: lengths 2 and 3, 1-byte lengths, marker 0xc1 (count-1=1, len_bytes-1=0)
        let sf = [0x11, 0x22, 0x33, 0x44, 0x55, 0xc1, 2, 3, 0xc1];
        assert_eq!(split_vp9_superframe(&sf), vec![&[0x11u8, 0x22][..], &[0x33u8, 0x44, 0x55][..]]);

        // Unindexed trailing byte before the superframe index falls back to the whole sample.
        let padded = [0x11, 0x22, 0x33, 0x44, 0x55, 0xc1, 2, 2, 0xc1];
        assert_eq!(split_vp9_superframe(&padded), vec![&padded[..]]);

        // AV1 sequence header (type 1) + two OBU_FRAME (type 6): splits before the second OBU_FRAME
        let tu = [0x0a, 0x01, 0xaa, 0x32, 0x01, 0xbb, 0x32, 0x01, 0xcc];
        assert_eq!(split_av1_frames(&tu), vec![&[0x0au8, 0x01, 0xaa, 0x32, 0x01, 0xbb][..], &[0x32u8, 0x01, 0xcc][..]]);
    }

    #[test]
    fn subframe_output_budget_uses_coded_dimensions() {
        // Cropped 8180x8180 (66.9M pixels) rounds up to 8192x8192 coded (128 MiB/pic at 8-bit):
        // 4 pictures = 512 MiB fits, 5th exceeds MAX_READY_BYTES under readback's coded accounting.
        let coded_bytes = cuvid::picture_bytes((8192, 8192), 8).unwrap();
        let cropped_bytes = cuvid::picture_bytes((8180, 8180), 8).unwrap();
        assert!(coded_bytes > cropped_bytes);

        let mut total = 0usize;
        for _ in 0..4 {
            total = account_output_bytes(total, 1, coded_bytes).unwrap();
        }
        assert_eq!(total, cuvid::MAX_READY_BYTES);
        assert!(account_output_bytes(total, 1, coded_bytes).is_err());
    }

    #[test]
    fn stream_discovery_routes_vp8_and_vp9() {
        use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};

        let vp8 = FourCc(*b"vp08");
        let vp8_entry = SampleEntry::video(vp8, CodecConfig::Unknown { fourcc: vp8, raw: Vec::new() }, 640, 480);
        let vp9_entry = SampleEntry::video(FourCc(*b"vp09"), CodecConfig::Vp9(Default::default()), 640, 480);

        assert!(matches!(stream_info(&vp8_entry), Some(StreamInfo::Frame(info)) if info.codec == FrameCodec::Vp8));
        assert!(filmcraft_codecs::hw::FrameStreamInfo::from_entry(&vp9_entry).is_some());
        assert!(matches!(stream_info(&vp9_entry), Some(StreamInfo::Frame(info)) if info.codec == FrameCodec::Vp9));
    }

    #[test]
    fn sample_entries_select_vp8_nvdec_codec_and_decline_unsupported() {
        assert_eq!(select_codec(&frame(FrameCodec::Vp8, 0, 8, (1, 1))).unwrap().0, ffi::cudaVideoCodec_VP8);
        assert!(select_codec(&frame(FrameCodec::Vp8, 0, 10, (1, 1))).is_err());
        assert!(select_codec(&frame(FrameCodec::Vp8, 0, 8, (1, 0))).is_err());
    }

    #[test]
    fn vp8_frame_info_routes_through_nvdec() {
        use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};

        // A canned vp08 sample entry: VP8 has no configuration record, so it carries only the
        // visible size.
        let vp8 = FourCc(*b"vp08");
        let entry = SampleEntry::video(vp8, CodecConfig::Unknown { fourcc: vp8, raw: Vec::new() }, 640, 480);
        let info = stream_info(&entry).expect("a vp08 entry is an NVDEC stream");
        assert!(matches!(&info, StreamInfo::Frame(f) if f.codec == FrameCodec::Vp8));
        let (codec, coded, geometry, reorder, name) = select_codec(&info).expect("8-bit 4:2:0 VP8 is taken");
        assert_eq!(codec, ffi::cudaVideoCodec_VP8);
        assert_eq!(coded, (640, 480));
        assert_eq!(geometry.crop, (0, 0, 640, 480));
        assert_eq!((reorder, name), (0, "NVDEC VP8"));
    }

    #[test]
    fn odd_vp8_sizes_get_an_even_coded_extent_and_a_visible_crop() {
        // NVDEC rejects odd coded dimensions; VP8 codes any size, so 853x481 is still taken.
        let odd = StreamInfo::Frame(filmcraft_codecs::hw::FrameStreamInfo::for_tests(FrameCodec::Vp8, 0, 8, (1, 1), (853, 481)));
        let (_, coded, geometry, _, _) = select_codec(&odd).expect("odd VP8 sizes are not declined");
        assert_eq!(coded, (854, 482), "the coded extent is rounded up to even");
        assert_eq!(geometry.crop, (0, 0, 853, 481), "the visible picture is cropped back");
        // an even size is its own coded extent
        let (_, coded, geometry, _, _) = select_codec(&frame(FrameCodec::Vp8, 0, 8, (1, 1))).unwrap();
        assert_eq!((coded, geometry.crop), ((1920, 1080), (0, 0, 1920, 1080)));
    }
}
