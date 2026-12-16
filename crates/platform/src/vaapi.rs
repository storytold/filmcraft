//! Hardware decoding through VA-API (Linux: Intel, AMD and other Mesa / vendor drivers).
//!
//! VA-API decoding is stateless: the application parses the stream and keeps the decoded picture
//! buffer, and the GPU decodes one picture's slice data at a time into a surface. [`h264`] does the
//! host side with the software decoder's own parsers and DPB (so the two decide alike), [`va`]
//! drives libva (loaded at run time; no libva means no hardware decoder, never a failure to start),
//! and [`VaDecoder`] puts them together as a [`filmcraft_codecs::VideoDecoder`]. H.264 8-bit 4:2:0
//! progressive (Constrained Baseline / Main / High), HEVC 4:2:0 (Main, Main 10, Main Still Picture)
//! through [`hevc`] the same way, VP8 through [`vp8`] and AV1 Main 4:2:0 8- and 10-bit through
//! [`av1`]; everything else (VP9 among it) stays in software.
//!
//! The FFI is in [`ffi`] (declarations) and `va` (calls); the rest of this module is safe code.

pub mod av1;
pub mod ffi;
pub mod h264;
pub mod hevc;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub mod va;
pub mod vp8;

#[cfg(test)]
mod abi_tests;
#[cfg(test)]
mod tests;

#[cfg(target_os = "linux")]
pub use linux::VaDecoder;
#[cfg(target_os = "linux")]
pub(crate) use linux::stream_info;

use filmcraft_frame::VideoFrame;

/// The hardware a front end ([`h264::Front`], [`hevc::Front`], [`vp8::Front`], [`av1::Front`])
/// drives: a fixed set of surfaces, picture decoding into one of them, and reading one back or
/// filling it.
///
/// Crate-private: its methods pass libva parameter structures, which ADR 0001 rule 3 keeps out of
/// the public API. The public decoder ([`linux::VaDecoder`]) drives it internally.
pub(crate) trait Accel: Send {
    /// The VA surface ids of the decoder's surfaces; front ends refer to them by index.
    fn surfaces(&self) -> &[ffi::VASurfaceID];
    /// Decode one H.264 picture (its slices: parameters and the NAL unit, header byte and
    /// emulation prevention included) into surface `target` (an index into [`Accel::surfaces`]).
    fn decode_h264(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferH264,
        iq: &ffi::VAIQMatrixBufferH264,
        slices: &[(ffi::VASliceParameterBufferH264, Vec<u8>)],
    ) -> std::result::Result<(), String>;
    /// Decode one HEVC picture (its slice segments: parameters and the NAL unit as stored) into
    /// surface `target`; `iq` when scaling lists are enabled.
    fn decode_hevc(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferHEVC,
        iq: Option<&ffi::VAIQMatrixBufferHEVC>,
        slices: &[(ffi::VASliceParameterBufferHEVC, Vec<u8>)],
    ) -> std::result::Result<(), String>;
    /// Decode one AV1 picture (its tile groups: parameters and the OBU as stored) into
    /// surface `target`. The coded data is borrowed from the input sample.
    fn decode_av1(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferAV1,
        slices: &[(ffi::VASliceParameterBufferAV1, &[u8])],
    ) -> std::result::Result<(), String>;
    /// Decode one VP8 frame into surface `target`.
    fn decode_vp8(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferVP8,
        iq: &ffi::VAIQMatrixBufferVP8,
        prob: &ffi::VAProbabilityDataBufferVP8,
        slice: &ffi::VASliceParameterBufferVP8,
        data: &[u8],
    ) -> std::result::Result<(), String>;
    /// The picture in surface `index`, once decoded.
    fn read(&mut self, index: usize) -> std::result::Result<VideoFrame, String>;
    /// Make surface `index` a copy of surface `from`, or mid-gray (every sample half the range)
    /// when `None`: the stand-ins for reference pictures that were never decoded, as the software
    /// decoders make them.
    fn fill(&mut self, index: usize, from: Option<usize>) -> std::result::Result<(), String>;
}

#[cfg(target_os = "linux")]
mod linux {
    use filmcraft_bitstream::unescape_rbsp;
    use filmcraft_codecs::hw::{FrameCodec, FrameStreamInfo, NalCodec, NalStreamInfo, StreamInfo};
    use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};

    use super::va::Session;
    use super::{av1, ffi, h264, hevc, vp8};
    use crate::biplanar::Geometry;

    pub(crate) fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
        if let Some(nal) = NalStreamInfo::from_entry(entry) {
            return nal.ok().map(StreamInfo::Nal);
        }
        // VP9 has no VA-API front end: this backend never tries it, so it is not a decline of
        // the driver's (the software decoder keeps the stream).
        FrameStreamInfo::from_entry(entry)?.ok().filter(|info| info.codec != FrameCodec::Vp9).map(StreamInfo::Frame)
    }

    /// The VA-API profiles that decode an H.264 stream of `profile_idc`, best fit first (a Main or
    /// High decoder also decodes what the smaller profiles allow).
    pub(crate) fn h264_profiles(profile_idc: u8) -> Option<&'static [ffi::VAProfile]> {
        Some(match profile_idc {
            66 => &[ffi::VAProfileH264ConstrainedBaseline, ffi::VAProfileH264Main, ffi::VAProfileH264High],
            77 => &[ffi::VAProfileH264Main, ffi::VAProfileH264High],
            100 => &[ffi::VAProfileH264High],
            _ => return None,
        })
    }

    /// The VA-API profiles that decode an HEVC stream of `general_profile_idc` (Main, Main 10,
    /// Main Still Picture) at `bits`, best fit first.
    pub(crate) fn hevc_profiles(profile_idc: u8, bits: u32) -> Option<&'static [ffi::VAProfile]> {
        Some(match (profile_idc, bits) {
            (1 | 3, 8) => &[ffi::VAProfileHEVCMain, ffi::VAProfileHEVCMain10],
            (2, 8) => &[ffi::VAProfileHEVCMain10, ffi::VAProfileHEVCMain],
            (2, 10) => &[ffi::VAProfileHEVCMain10],
            _ => return None,
        })
    }

    /// The VA-API profiles that decode an AV1 stream of `profile` at `bits`, best fit first.
    pub(crate) fn av1_profiles(profile: u8, bits: u32) -> Option<&'static [ffi::VAProfile]> {
        Some(match (profile, bits) {
            (0, 8) | (0, 10) => &[ffi::VAProfileAV1Profile0],
            _ => return None,
        })
    }

    enum Front {
        H264(Box<h264::Front<Session>>),
        Hevc(Box<hevc::Front<Session>>),
        Av1(Box<av1::Front<Session>>),
        Vp8 { front: Box<vp8::Front>, session: Box<Session> },
    }

    /// A VA-API decoder for one H.264, HEVC, VP8 or AV1 stream.
    pub struct VaDecoder {
        front: Front,
        info: StreamInfo,
        name: String,
        fed: u64,
        fail_after: Option<u64>,
    }

    /// The first parameter set of NAL unit type `ty` among `sets`, without its header (`header`
    /// bytes) and emulation prevention.
    fn parameter_set(sets: &[Vec<u8>], header: usize, ty: impl Fn(u8) -> bool) -> Option<Vec<u8>> {
        sets.iter().find(|n| n.first().is_some_and(|&h| ty(h))).and_then(|n| Some(unescape_rbsp(n.get(header..)?)))
    }

    impl VaDecoder {
        /// A decoder for the stream `info` describes, or why VA-API does not take it on this system.
        pub fn new(info: StreamInfo) -> std::result::Result<Self, String> {
            let (front, codec, vendor) = match &info {
                StreamInfo::Nal(nal) => {
                    let bits = nal.bit_depth_luma;
                    if nal.chroma_format_idc != 1 || nal.bit_depth_chroma != bits || nal.interlaced {
                        return Err(format!(
                            "{} chroma format {} at {bits}/{}-bit is not taken",
                            if nal.interlaced { "interlaced" } else { "progressive" },
                            nal.chroma_format_idc,
                            nal.bit_depth_chroma
                        ));
                    }
                    let geometry = Geometry { crop: nal.crop, bits, color: nal.color, par: nal.par };
                    match nal.codec {
                        NalCodec::H264 => {
                            if bits != 8 {
                                return Err(format!("{bits}-bit H.264 is not taken"));
                            }
                            let profiles = h264_profiles(nal.profile_idc).ok_or_else(|| format!("H.264 profile_idc {} is not taken", nal.profile_idc))?;
                            let rbsp = parameter_set(&nal.parameter_sets, 1, |h| h & 0x1f == 7).ok_or("no SPS")?;
                            let sps = craft_video::h264::decode::params::Sps::parse(&rbsp).map_err(|e| e.to_string())?;
                            sps.check_supported().map_err(|e| e.to_string())?;
                            let mbs = (sps.pic_width_in_mbs, sps.frame_height_in_mbs());
                            let count = sps.max_dpb_frames().saturating_add(2).min(18);
                            let session = Session::new(profiles, (sps.width(), sps.height()), count, geometry)?;
                            let vendor = session.vendor().to_string();
                            (
                                Front::H264(Box::new(h264::Front::new(session, nal.length_size, mbs, &nal.parameter_sets).map_err(|e| e.to_string())?)),
                                "H.264",
                                vendor,
                            )
                        }
                        NalCodec::Hevc => {
                            let profiles =
                                hevc_profiles(nal.profile_idc, bits).ok_or_else(|| format!("HEVC profile {} at {bits}-bit is not taken", nal.profile_idc))?;
                            let rbsp = parameter_set(&nal.parameter_sets, 2, |h| (h >> 1) & 0x3f == 33).ok_or("no SPS")?;
                            let sps = craft_video::hevc::decode::params::Sps::parse(&rbsp).map_err(|e| e.to_string())?;
                            sps.check_supported().map_err(|e| e.to_string())?;
                            if sps.range_extension {
                                return Err("HEVC range extensions are not taken".into());
                            }
                            let count = (sps.max_dec_pic_buffering as usize).saturating_add(2).min(18);
                            let size = (sps.width, sps.height);
                            let session = Session::new(profiles, size, count, geometry)?;
                            let vendor = session.vendor().to_string();
                            (
                                Front::Hevc(Box::new(hevc::Front::new(session, nal.length_size, size, bits, &nal.parameter_sets).map_err(|e| e.to_string())?)),
                                "HEVC",
                                vendor,
                            )
                        }
                    }
                }
                StreamInfo::Frame(frame) => match frame.codec {
                    FrameCodec::Vp8 => {
                        if frame.bit_depth != 8 || frame.subsampling != (1, 1) || frame.mono {
                            return Err(format!("VA-API does not take {:?} ({}-bit)", frame.codec, frame.bit_depth));
                        }
                        let geometry = Geometry {
                            crop: (0, 0, frame.size.0, frame.size.1),
                            bits: 8,
                            color: frame.color.unwrap_or(filmcraft_color::ColorInfo::REC709),
                            par: (1, 1),
                        };
                        let session = Session::new(&[ffi::VAProfileVP8Version0_3], frame.size, vp8::SURFACES, geometry)?;
                        let vendor = session.vendor().to_string();
                        (Front::Vp8 { front: Box::new(vp8::Front::new(frame.size.0, frame.size.1)), session: Box::new(session) }, "VP8", vendor)
                    }
                    FrameCodec::Av1 => Self::open_av1(frame)?,
                    FrameCodec::Vp9 => return Err("VA-API VP9 is not implemented".into()),
                },
            };
            let name = format!("VA-API {codec} ({vendor})");
            Ok(Self { front, info, name, fed: 0, fail_after: None })
        }

        /// The front end and session for a frame-coded AV1 stream.
        fn open_av1(info: &FrameStreamInfo) -> std::result::Result<(Front, &'static str, String), String> {
            let bits = info.bit_depth;
            // Monochrome is one plane, not the three-plane 4:2:0 layout this path decodes; the
            // software decoder supplies the neutral chroma instead.
            if info.mono {
                return Err("monochrome AV1 is not taken".into());
            }
            // AV1 is 4:2:0 only through VA-API (4:2:2/4:4:4 not taken).
            if info.subsampling != (1, 1) {
                return Err(format!("AV1 chroma subsampling {:?} is not taken", info.subsampling));
            }
            let geometry = Geometry { crop: (0, 0, info.size.0, info.size.1), bits, color: info.color.unwrap_or_default(), par: (1, 1) };
            // 8 reference slots + the picture being decoded + one spare.
            let count = 10usize;
            let profiles = av1_profiles(info.profile, bits).ok_or_else(|| format!("AV1 profile {} at {bits}-bit is not taken", info.profile))?;
            // Turn down what the front end cannot take (film grain, a mismatched header)
            // before a VA session is made.
            av1::Front::<Session>::config_sequence_header(info.profile, info.size, bits, std::slice::from_ref(&info.config_obus)).map_err(|e| e.to_string())?;
            let session = Session::new(profiles, info.size, count, geometry)?;
            let vendor = session.vendor().to_string();
            let front = Front::Av1(Box::new(
                av1::Front::new(session, info.profile, info.size, bits, std::slice::from_ref(&info.config_obus)).map_err(|e| e.to_string())?,
            ));
            Ok((front, "AV1", vendor))
        }

        /// Test hook: fail every decode call after the first `n` (a GPU lost mid-stream).
        pub fn fail_after(&mut self, n: u64) {
            self.fail_after = Some(n);
        }
    }

    impl VideoDecoder for VaDecoder {
        fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
            self.fed += 1;
            if self.fail_after.is_some_and(|n| self.fed > n) {
                return Err(CodecError::Decode("VA-API decoder failed (test hook)".into()));
            }
            match &mut self.front {
                Front::H264(f) => f.decode(sample, pts),
                Front::Hevc(f) => f.decode(sample, pts),
                Front::Av1(f) => f.decode(sample, pts),
                Front::Vp8 { front, session } => {
                    let frame = front.decode_frame(session.as_mut(), sample).map_err(CodecError::Decode)?;
                    Ok(frame.into_iter().map(|frame| DecodedFrame { frame, pts, draft: false }).collect())
                }
            }
        }

        fn flush(&mut self) -> Vec<DecodedFrame> {
            let flushed = match &mut self.front {
                Front::H264(f) => f.flush(),
                Front::Hevc(f) => f.flush(),
                Front::Av1(f) => f.flush(),
                Front::Vp8 { .. } => Ok(Vec::new()),
            };
            match flushed {
                Ok(out) => out,
                Err(e) => {
                    log::warn!("{}: {e} while flushing", self.name);
                    Vec::new()
                }
            }
        }

        fn reset(&mut self) {
            match &mut self.front {
                Front::H264(f) => f.reset(),
                Front::Hevc(f) => f.reset(),
                Front::Av1(f) => f.reset(),
                Front::Vp8 { front, .. } => front.reset(),
            }
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
            match &self.info {
                StreamInfo::Nal(i) => i.is_random_access(sample),
                StreamInfo::Frame(i) => Some(i.is_random_access(sample)),
            }
        }

        fn is_disposable(&self, sample: &[u8]) -> bool {
            match &self.info {
                StreamInfo::Nal(i) => i.is_disposable(sample),
                StreamInfo::Frame(_) => false,
            }
        }
    }
}
