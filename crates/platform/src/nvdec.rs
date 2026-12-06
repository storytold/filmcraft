//! Hardware decoding through NVDEC (Linux, NVIDIA's proprietary driver).
//!
//! Unlike VA-API, NVDEC brings its own stream parser (`libnvcuvid`): [`cuvid::Session`] is fed
//! Annex B access units and returns pictures in presentation order, read back from the GPU through
//! the CUDA driver. Both libraries are loaded at run time; without them there is no NVDEC decoder,
//! never a failure to start. H.264 8-bit and HEVC 8- / 10-bit, 4:2:0 progressive; everything else
//! stays with VA-API or in software.
//!
//! The FFI is in [`ffi`] (declarations) and [`cuvid`] (calls); the rest of this module is safe code.

#[allow(unsafe_code)]
pub mod cuvid;
pub mod ffi;

#[cfg(test)]
mod abi_tests;

use filmcraft_codecs::hw::{FrameCodec, NalCodec, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};

use crate::annexb::to_annex_b;
use crate::biplanar::Geometry;

/// An NVDEC decoder for one H.264, HEVC, VP9, or AV1 stream.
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

fn select_codec(info: &StreamInfo) -> std::result::Result<(std::ffi::c_int, (u32, u32), Geometry, usize, &'static str), String> {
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
                FrameCodec::Vp9 => {
                    if !matches!(frame.profile, 0 | 2) || !matches!(bits, 8 | 10) || frame.subsampling != (1, 1) {
                        return Err(format!("VP9 profile {} at {bits}-bit is not taken", frame.profile));
                    }
                    (ffi::cudaVideoCodec_VP9, "NVDEC VP9")
                }
                FrameCodec::Av1 => {
                    if frame.profile != 0 || !matches!(bits, 8 | 10) || frame.subsampling != (1, 1) {
                        return Err(format!("AV1 profile {} at {bits}-bit is not taken", frame.profile));
                    }
                    (ffi::cudaVideoCodec_AV1, "NVDEC AV1")
                }
            };
            let geometry = Geometry { crop: (0, 0, frame.size.0, frame.size.1), bits, color: frame.color.unwrap_or_default(), par: (1, 1) };
            Ok((codec_id, frame.size, geometry, 0, name))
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

fn frames(out: Vec<(i64, filmcraft_frame::VideoFrame)>) -> Vec<DecodedFrame> {
    out.into_iter().map(|(pts, frame)| DecodedFrame { pts, frame, draft: false }).collect()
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
            StreamInfo::Frame(_) => {
                self.primed = true;
                self.session.feed(sample, pts).map(frames).map_err(CodecError::Decode)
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
    use filmcraft_isobmff::{Av1Config, CodecConfig, SampleEntry, Vp9Config};

    fn entry(codec: CodecConfig) -> SampleEntry {
        SampleEntry { codec, width: 1920, height: 1080, pixel_aspect: None, colour: None, clean_aperture: None, hdr: None, alpha_mode: None }
    }

    #[test]
    fn sample_entries_select_vp9_and_av1_nvdec_codecs() {
        let vp9_8 = entry(CodecConfig::Vp9(Vp9Config {
            profile: 0,
            level: 40,
            bit_depth: 8,
            chroma_subsampling: 0,
            video_full_range: false,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
        }));
        let info = StreamInfo::from_entry(&vp9_8).unwrap().unwrap();
        assert_eq!(select_codec(&info).unwrap().0, ffi::cudaVideoCodec_VP9);

        let av1_10 = entry(CodecConfig::Av1(Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 8,
            seq_tier_0: false,
            high_bitdepth: true,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 0,
            config_obus: Vec::new(),
        }));
        let info = StreamInfo::from_entry(&av1_10).unwrap().unwrap();
        assert_eq!(select_codec(&info).unwrap().0, ffi::cudaVideoCodec_AV1);

        let av1_high = entry(CodecConfig::Av1(Av1Config {
            seq_profile: 1,
            seq_level_idx_0: 8,
            seq_tier_0: false,
            high_bitdepth: false,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: false,
            chroma_subsampling_y: false,
            chroma_sample_position: 0,
            config_obus: Vec::new(),
        }));
        let info = StreamInfo::from_entry(&av1_high).unwrap().unwrap();
        assert!(select_codec(&info).is_err());
    }
}
