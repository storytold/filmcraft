//! Hardware decoding through VA-API (Linux: Intel, AMD and other Mesa / vendor drivers).
//!
//! VA-API decoding is stateless: the application parses the stream and keeps the decoded picture
//! buffer, and the GPU decodes one picture's slice data at a time into a surface. [`h264`] does the
//! host side with the software decoder's own parsers and DPB (so the two decide alike), [`va`]
//! drives libva (loaded at run time; no libva means no hardware decoder, never a failure to start),
//! and [`VaDecoder`] puts them together as a [`filmcraft_codecs::VideoDecoder`]. H.264 8-bit 4:2:0
//! progressive (Constrained Baseline / Main / High), HEVC 4:2:0 (Main, Main 10, Main Still Picture)
//! through [`hevc`] the same way, VP8 through [`vp8`], VP9 Profile 0 / 2 4:2:0 (8- and 10-bit)
//! through [`vp9`] and AV1 Main 4:2:0 8- and 10-bit through [`av1`]; everything else stays in
//! software.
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
pub mod vp9;
mod vp9_quant;

#[cfg(test)]
mod abi_tests;
#[cfg(test)]
mod tests;

#[cfg(target_os = "linux")]
pub use linux::VaDecoder;
#[cfg(target_os = "linux")]
pub(crate) use linux::{stream_info, vp9_driver_supports};

use filmcraft_frame::VideoFrame;

/// The hardware a front end ([`h264::Front`], [`hevc::Front`], [`vp8::Front`], [`vp9::Front`],
/// [`av1::Front`]) drives: a fixed set of surfaces, picture decoding into one of them, and reading
/// one back or filling it.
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
    /// Decode one VP9 picture (its tile groups: parameters and the frame header as stored) into
    /// surface `target`. The coded frames are borrowed from the input sample.
    fn decode_vp9(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferVP9,
        slices: &[(ffi::VASliceParameterBufferVP9, &[u8])],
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
    use super::{av1, ffi, h264, hevc, vp8, vp9};
    use crate::biplanar::Geometry;

    pub(crate) fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
        if let Some(nal) = NalStreamInfo::from_entry(entry) {
            return nal.ok().map(StreamInfo::Nal);
        }
        FrameStreamInfo::from_entry(entry)?.ok().map(StreamInfo::Frame)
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

    /// The VA-API profiles that decode a VP9 stream of `profile` at `bits`, best fit first.
    pub(crate) fn vp9_profiles(profile: u8, bits: u32) -> Option<&'static [ffi::VAProfile]> {
        Some(match (profile, bits) {
            (0, 8) => &[ffi::VAProfileVP9Profile0],
            (2, 10) => &[ffi::VAProfileVP9Profile2],
            _ => return None,
        })
    }

    /// Whether the driver decodes VP9 `profile` at `bits`: the exact check `vp9_session`
    /// makes from a key frame's own header, and the one a sample entry's declared profile
    /// can be held to without making a session (`va::supports` probes the loaded driver;
    /// see `vaapi::va::supports`). Profiles the hardware path does not take are false
    /// whatever the driver advertises.
    pub(crate) fn vp9_driver_supports(profile: u8, bits: u32) -> bool {
        vp9_profiles(profile, bits).is_some_and(|profiles| profiles.iter().any(|&driver_profile| super::va::supports(driver_profile, bits)))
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
        Vp8 {
            front: Box<vp8::Front>,
            session: Box<Session>,
        },
        Vp9(Box<vp9::Front<Session>>),
        /// VP9 whose sample entry may carry defaults (a WebM without `CodecPrivate`): the session
        /// is selected from the first key frame's own header.
        Vp9Pending(Box<PendingVp9>),
    }

    /// A VP9 decoder that has not made its session yet: the sample entry is kept until the first
    /// key frame says which profile and bit depth the stream really is.
    struct PendingVp9 {
        info: FrameStreamInfo,
    }

    /// A VA-API decoder for one H.264, HEVC, VP8, VP9 or AV1 stream.
    pub struct VaDecoder {
        front: Front,
        info: StreamInfo,
        name: String,
        fed: u64,
        fail_after: Option<u64>,
        drop_before: Option<i64>,
        vp8_dropped_max: Option<i64>,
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
                    FrameCodec::Vp9 => return Self::new_vp9(frame),
                },
            };
            let name = format!("VA-API {codec} ({vendor})");
            Ok(Self { front, info, name, fed: 0, fail_after: None, drop_before: None, vp8_dropped_max: None })
        }

        /// A decoder for a frame-coded VP9 stream: its session waits for the first key frame.
        fn new_vp9(info: &FrameStreamInfo) -> std::result::Result<Self, String> {
            // Explicitly unsupported parameters fail now, not at the first key frame.
            if matches!(info.profile, 1 | 3) {
                return Err(format!("VP9 profile {} is not taken", info.profile));
            }
            if info.subsampling != (1, 1) {
                return Err(format!("VP9 chroma subsampling {:?} is not taken", info.subsampling));
            }
            if info.mono {
                return Err("monochrome VP9 is not taken".into());
            }
            if !matches!(info.bit_depth, 8 | 10) {
                return Err(format!("VP9 at {}-bit is not taken", info.bit_depth));
            }
            super::va::probe().as_ref().map_err(|e| format!("no VA-API: {e}"))?;
            // Which VP9 profile the stream is only comes from its first key frame, so
            // this is a pre-filter: decline now when the driver decodes no VP9 at all.
            // `vp9_session` checks the profile the key frame selects and declines it
            // if the driver does not decode that one (the hybrid then uses software).
            if !super::va::supports(ffi::VAProfileVP9Profile0, 8) && !super::va::supports(ffi::VAProfileVP9Profile2, 10) {
                return Err("the VA-API driver decodes no VP9 profile".into());
            }
            // A WebM may omit `CodecPrivate`: the sample entry then carries Profile 0 /
            // 8-bit defaults for a Profile 2 / 10-bit stream. Wait for the first key frame
            // and select the session from its own header, so a supported Profile 2 stream
            // stays in hardware instead of being declined from the defaults.
            let front = Front::Vp9Pending(Box::new(PendingVp9 { info: info.clone() }));
            Ok(Self {
                front,
                info: StreamInfo::Frame(info.clone()),
                name: "VA-API VP9".into(),
                fed: 0,
                fail_after: None,
                drop_before: None,
                vp8_dropped_max: None,
            })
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

        /// The session and front end for a VP9 description (its key frame's own parameters).
        fn vp9_session(info: &FrameStreamInfo) -> std::result::Result<(Box<vp9::Front<Session>>, String), String> {
            let bits = info.bit_depth;
            if info.subsampling != (1, 1) {
                return Err(format!("VP9 chroma subsampling {:?} is not taken", info.subsampling));
            }
            let geometry =
                Geometry { crop: (0, 0, info.size.0, info.size.1), bits, color: info.color.unwrap_or(filmcraft_color::ColorInfo::REC709), par: (1, 1) };
            // 8 reference slots + the picture being decoded + one spare.
            let profiles = vp9_profiles(info.profile, bits).ok_or_else(|| format!("VP9 profile {} at {bits}-bit is not taken", info.profile))?;
            // The exact check the entry-based pre-filter cannot make: this key frame selects
            // this profile, so the driver must decode it (and not merely the other one).
            if !vp9_driver_supports(info.profile, bits) {
                return Err(format!("the VA-API driver does not decode VP9 profile {} at {bits}-bit", info.profile));
            }
            let session = Session::new(profiles, info.size, 10, geometry)?;
            let vendor = session.vendor().to_string();
            let front = vp9::Front::new(session, info.profile, info.size, bits, &[]).map_err(|err| err.to_string())?;
            Ok((Box::new(front), format!("VA-API VP9 ({vendor})")))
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
            if let Front::Vp9Pending(p) = &self.front {
                // The session is made from a key frame's own header (the sample entry may
                // carry defaults): inter frames before the first key frame cannot be decoded,
                // so wait for one (the software decoder drops them too) instead of starting a
                // session from provisional metadata.
                if !p.info.is_random_access(sample) {
                    return Ok(Vec::new());
                }
                let mut info = p.info.clone();
                // The key frame's own header is authoritative when the sample entry carries
                // defaults.
                info.absorb_keyframe(sample);
                let (mut front, name) = Self::vp9_session(&info).map_err(CodecError::Decode)?;
                front.set_drop_output_before(self.drop_before);
                self.info = StreamInfo::Frame(info);
                self.name = name;
                self.front = Front::Vp9(front);
            }
            match &mut self.front {
                Front::H264(f) => f.decode(sample, pts),
                Front::Hevc(f) => f.decode(sample, pts),
                Front::Av1(f) => f.decode(sample, pts),
                Front::Vp8 { front, session } => {
                    let read_output = !self.drop_before.is_some_and(|cut| pts < cut);
                    let (frame, dropped_shown) = front.decode_frame_opt(session.as_mut(), sample, read_output).map_err(CodecError::Decode)?;
                    if dropped_shown {
                        self.vp8_dropped_max = Some(self.vp8_dropped_max.map_or(pts, |m| m.max(pts)));
                    }
                    Ok(frame.into_iter().map(|frame| DecodedFrame { frame, pts, draft: false }).collect())
                }
                Front::Vp9(f) => f.decode(sample, pts),
                Front::Vp9Pending(_) => Err(CodecError::Decode("the VA-API VP9 session did not start".into())),
            }
        }

        fn flush(&mut self) -> Vec<DecodedFrame> {
            let flushed = match &mut self.front {
                Front::H264(f) => f.flush(),
                Front::Hevc(f) => f.flush(),
                Front::Av1(f) => f.flush(),
                Front::Vp8 { .. } => Ok(Vec::new()),
                Front::Vp9(f) => f.flush(),
                Front::Vp9Pending(_) => Ok(Vec::new()),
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
            self.vp8_dropped_max = None;
            match &mut self.front {
                Front::H264(f) => f.reset(),
                Front::Hevc(f) => f.reset(),
                Front::Av1(f) => f.reset(),
                Front::Vp8 { front, .. } => front.reset(),
                Front::Vp9(f) => f.reset(),
                Front::Vp9Pending(_) => {}
            }
        }

        fn set_drop_output_before(&mut self, pts: Option<i64>) {
            self.drop_before = pts;
            match &mut self.front {
                Front::H264(f) => f.set_drop_output_before(pts),
                Front::Hevc(f) => f.set_drop_output_before(pts),
                Front::Av1(f) => f.set_drop_output_before(pts),
                Front::Vp9(f) => f.set_drop_output_before(pts),
                Front::Vp8 { .. } | Front::Vp9Pending(_) => {}
            }
        }

        fn take_dropped_pts(&mut self) -> Option<i64> {
            match &mut self.front {
                Front::H264(f) => f.take_dropped_pts(),
                Front::Hevc(f) => f.take_dropped_pts(),
                Front::Av1(f) => f.take_dropped_pts(),
                Front::Vp9(f) => f.take_dropped_pts(),
                Front::Vp8 { .. } => self.vp8_dropped_max.take(),
                Front::Vp9Pending(_) => None,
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

        fn awaits_keyframe(&self) -> bool {
            matches!(self.front, Front::Vp9Pending(_))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::vp9_driver_supports;

        #[test]
        fn vp9_profiles_the_path_does_not_take_are_never_claimed() {
            // Profiles 1 and 3 and the mismatched depths have no VA-API profile on this
            // path: the exact check is false without probing, whatever the driver offers.
            for (profile, bits) in [(1, 8), (1, 10), (3, 8), (3, 10), (0, 10), (2, 8)] {
                assert!(!vp9_driver_supports(profile, bits), "profile {profile} at {bits}-bit");
            }
        }
    }
}
