//! Hardware decoding through NVDEC (NVIDIA's driver on Linux and 64-bit Windows).
//!
//! Unlike VA-API, NVDEC brings its own stream parser (`libnvcuvid`): [`cuvid::Session`] is fed
//! H.264 / HEVC Annex B access units or raw VP8 frames and returns pictures in presentation order,
//! read back from the GPU through the CUDA driver. Both libraries are loaded at run time; without
//! them there is no NVDEC decoder, never a failure to start. H.264 8-bit, HEVC 8- / 10-bit and VP8
//! 8-bit, 4:2:0 progressive; everything else stays with VA-API (Linux), Media Foundation (Windows) or in software.
//!
//! The libraries: `libnvcuvid.so.1` and `libcuda.so.1` on Linux, `nvcuvid.dll` and `nvcuda.dll` on
//! Windows (from System32 only). On Windows NVDEC needs no Store codec (Media Foundation's HEVC
//! decoder comes with the HEVC Video Extensions; without them HEVC was decoded in software). Two
//! NVDEC structures hold C `unsigned long` fields, 64-bit on Linux and 32-bit on Windows: `ffi`
//! declares them as `c_ulong`, and `abi_tests` checks both layouts. The Vulkan hand-off of decoded
//! pictures ([`vulkan`]) is Linux's; on Windows every picture is read back.
//!
//! The FFI is in [`ffi`] (declarations) and [`cuvid`] (calls); the rest of this module is safe code.

#[allow(unsafe_code)]
pub mod cuvid;
pub mod ffi;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub mod vulkan;

/// Windows: decoded pictures are not handed to the renderer's device (the Linux path shares them
/// with Vulkan through file descriptors); every picture is read back to system memory.
#[cfg(target_os = "windows")]
mod vulkan {
    use filmcraft_frame::VideoFrame;

    use crate::biplanar::Geometry;

    /// No hand-off state on Windows (a private field, so callers build it with `default()` as on
    /// Linux).
    #[derive(Default)]
    pub(super) struct Transfer(());

    /// Never a resident picture on Windows: the caller reads the picture back.
    pub(super) fn receive(_: &mut Transfer, _: u64, _: u32, _: (u32, u32), _: Geometry) -> Option<VideoFrame> {
        None
    }
}

#[cfg(test)]
mod abi_tests;

use std::ffi::c_int;

use filmcraft_codecs::hw::{FrameCodec, NalCodec, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};

use crate::annexb::to_annex_b;
use crate::biplanar::Geometry;

/// An NVDEC decoder for one H.264, HEVC, or VP8 stream.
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
            if frame.codec != FrameCodec::Vp8 || frame.bit_depth != 8 || frame.subsampling != (1, 1) || frame.mono {
                return Err(format!("NVDEC does not take {:?} ({}-bit)", frame.codec, frame.bit_depth));
            }
            // NVDEC rejects odd coded dimensions, and VP8 codes any size: give it the
            // even-rounded extent as the coded size, and crop back to the visible picture when
            // the frames are read out.
            let (w, h) = frame.size;
            let coded = (w.saturating_add(w & 1), h.saturating_add(h & 1));
            let geometry = Geometry { crop: (0, 0, w, h), bits: 8, color: frame.color.unwrap_or(filmcraft_color::ColorInfo::REC709), par: (1, 1) };
            Ok((ffi::cudaVideoCodec_VP8, coded, geometry, 0, "NVDEC VP8"))
        }
    }
}

pub(crate) fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
    if let Some(nal) = filmcraft_codecs::hw::NalStreamInfo::from_entry(entry) {
        return nal.ok().map(StreamInfo::Nal);
    }
    if entry.format.0 != *b"vp08" {
        return None;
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
        self.info.is_disposable(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(codec: FrameCodec, profile: u8, bits: u32, subsampling: (u8, u8)) -> StreamInfo {
        StreamInfo::Frame(filmcraft_codecs::hw::FrameStreamInfo::for_tests(codec, profile, bits, subsampling, (1920, 1080)))
    }

    #[test]
    fn stream_discovery_skips_vp9_before_probing_nvdec() {
        use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};

        let vp8 = FourCc(*b"vp08");
        let vp8_entry = SampleEntry::video(vp8, CodecConfig::Unknown { fourcc: vp8, raw: Vec::new() }, 640, 480);
        let vp9_entry = SampleEntry::video(FourCc(*b"vp09"), CodecConfig::Vp9(Default::default()), 640, 480);

        assert!(matches!(stream_info(&vp8_entry), Some(StreamInfo::Frame(info)) if info.codec == FrameCodec::Vp8));
        assert!(filmcraft_codecs::hw::FrameStreamInfo::from_entry(&vp9_entry).is_some());
        assert!(stream_info(&vp9_entry).is_none());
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
