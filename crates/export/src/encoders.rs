use super::convert::{
    Matrix, Planes444, covers, rgba_to_rgb24, rgba_to_yuv420_8, rgba_to_yuv420_10, rgba_to_yuv422_8, rgba_to_yuv422_10, rgbf_to_yuv420_8, rgbf_to_yuv420_10,
    rgbf_to_yuv422_10, to_yuv444_10,
};
use super::format::{ColorSignal, DEFAULT_CRF, ExportSettings, Format, H264Pass};
use super::registry::{AudioEncoder, EncodedPacket, EncoderFrame, PrepareAhead, VideoEncoder};
use super::stats::{Stage, timed};
use super::{BitrateMode, ExportError, FrameRate, H264Profile, Result, SampleEntry, SampleFormat, UncompressedPixelFormat};
use craft_video::rawvideo;
use std::sync::{Arc, Mutex, PoisonError};

#[path = "mjpeg.rs"]
mod mjpeg;

struct MjpegEncoder {
    w: u16,
    h: u16,
    quality: u8,
    rate: FrameRate,
}

impl VideoEncoder for MjpegEncoder {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::jpeg(self.w, self.h)
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let out = mjpeg::encode(f.rgba, f.width, f.height, self.quality).map_err(ExportError::Encode)?;
        Ok(vec![EncodedPacket { data: out, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

pub(crate) fn mjpeg_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Mjpeg).then(|| Ok(Box::new(MjpegEncoder { w: w as u16, h: h as u16, quality: s.quality.clamp(1, 100), rate }) as Box<dyn VideoEncoder>))
}

/// AV1 4:2:0 8-bit via `craft-video`, for the WebM muxer (which writes its own track, not an MP4
/// entry).
struct Av1WebmEncoder {
    enc: craft_video::av1::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
}

impl VideoEncoder for Av1WebmEncoder {
    fn sample_entry(&self) -> SampleEntry {
        // WebM describes the track with `TrackSpec` (`V_AV1`) and the av1C as CodecPrivate.
        SampleEntry::avc(filmcraft_isobmff::AvcConfig::new(vec![], vec![], 4), self.w as u16, self.h as u16)
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let (mut y8, mut u8p, mut v8p) = (Vec::new(), Vec::new(), Vec::new());
        let (wu, hu) = (f.width as usize, f.height as usize);
        rgba_to_yuv420_8(f.rgba, wu, hu, &mut y8, &mut u8p, &mut v8p);
        let y: Vec<u16> = y8.into_iter().map(u16::from).collect();
        let u: Vec<u16> = u8p.into_iter().map(u16::from).collect();
        let v: Vec<u16> = v8p.into_iter().map(u16::from).collect();
        let frame = craft_video::av1::Frame { y: &y, u: &u, v: &v, y_stride: wu, uv_stride: wu.div_ceil(2) };
        let pkt = self.enc.encode(&frame).map_err(|e| ExportError::Encode(format!("av1 encode: {e}")))?;
        Ok(vec![EncodedPacket { data: pkt.data, key: pkt.keyframe, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
    fn codec_private(&self) -> Option<Vec<u8>> {
        Some(self.enc.av1c())
    }
}

/// The AV1 quantizer index (`base_q_idx`, 1ÔÇô255, lower is better) for FilmCraft's CRF (0ÔÇô51,
/// 0 is best): four index steps per CRF point, so the whole scale is used. Index 0 is outside
/// the encoder's range, so the best CRF asks for 1. This is the same mapping the software AV1
/// factory uses (#1182, `av1_factory` in this module); when both land, that factory should call
/// this helper instead of inlining the formula, so there is one mapping to keep in step.
fn av1_qindex(crf: f32) -> u8 {
    let crf = if crf.is_finite() { crf } else { DEFAULT_CRF };
    (crf * 4.0).round().clamp(1.0, 255.0) as u8
}

pub(crate) fn av1_webm_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    if format != Format::WebmAv1 {
        return None;
    }
    let mut cfg = craft_video::av1::EncoderConfig::new(w, h, rate.num.max(1) as u32, rate.den.max(1) as u32);
    cfg.bit_depth = 8;
    if let Some(kd) = s.keyframe_distance.filter(|&k| k > 0) {
        cfg.keyint = kd;
    }
    cfg.rate = match s.bitrate_mode {
        BitrateMode::Cbr | BitrateMode::Vbr1Pass => craft_video::av1::RateControl::Bitrate { kbps: s.bitrate_kbps.max(50) },
        BitrateMode::Crf => craft_video::av1::RateControl::ConstantQ(av1_qindex(s.crf)),
        BitrateMode::Vbr2Pass => return Some(Err(ExportError::Unsupported("WebM (AV1) does not support 2-pass VBR".into()))),
        BitrateMode::Cqp => return Some(Err(ExportError::Unsupported("WebM (AV1) does not support CQP".into()))),
    };
    Some(
        craft_video::av1::Encoder::new(cfg)
            .map(|enc| Box::new(Av1WebmEncoder { enc, w, h, rate }) as Box<dyn VideoEncoder>)
            .map_err(|e| ExportError::Encode(format!("av1 init: {e}"))),
    )
}

/// Uncompressed QuickTime encoder: straight RGBA8 to the chosen pixel layout, one sample per
/// picture. Nothing is compressed, so every sample is a keyframe and the file is as large as the
/// picture and its rate say ([`UncompressedPixelFormat::frame_bytes`]). An HDR sequence arrives
/// tone-mapped here, like Motion-JPEG's: this format does not signal HDR.
struct UncompressedEncoder {
    layout: UncompressedPixelFormat,
    w: u32,
    h: u32,
    rate: FrameRate,
    /// Planar scratch space for the shared 4:2:2 packer, reused between frames.
    yuv: Option<(rawvideo::Layout, rawvideo::Frame)>,
}

impl VideoEncoder for UncompressedEncoder {
    fn sample_entry(&self) -> SampleEntry {
        // `CodecConfig::Unknown` is written payload-verbatim, including the header and extensions.
        // Apple TN2162 uses description version 2 for progressive 4:2:2 with `colr`, `fiel`, and `clap`.
        let rgb = self.layout == UncompressedPixelFormat::Rgb24;
        let version = if rgb { 0u16 } else { 2 };
        let mut raw = Vec::with_capacity(if rgb { 97 } else { 146 });
        raw.extend_from_slice(&[0; 6]);
        raw.extend_from_slice(&1u16.to_be_bytes());
        raw.extend_from_slice(&version.to_be_bytes());
        // revision level, vendor and the two quality words
        raw.extend_from_slice(&[0; 14]);
        raw.extend_from_slice(&(self.w as u16).to_be_bytes());
        raw.extend_from_slice(&(self.h as u16).to_be_bytes());
        raw.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        raw.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        raw.extend_from_slice(&1u16.to_be_bytes());
        // compressorname: one length byte and 31 characters
        raw.extend_from_slice(&[0; 32]);
        raw.extend_from_slice(&24u16.to_be_bytes());
        raw.extend_from_slice(&0xFFFFu16.to_be_bytes());
        let (transfer, matrix) = if rgb { (13u16, 0u16) } else { (1, 1) };
        let color_box_size = if rgb { 19u32 } else { 18 };
        raw.extend_from_slice(&color_box_size.to_be_bytes());
        raw.extend_from_slice(b"colr");
        raw.extend_from_slice(if rgb { b"nclx" } else { b"nclc" });
        raw.extend_from_slice(&1u16.to_be_bytes());
        raw.extend_from_slice(&transfer.to_be_bytes());
        raw.extend_from_slice(&matrix.to_be_bytes());
        let color = if rgb {
            raw.push(0x80); // Full-range sRGB is stored directly.
            filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer, matrix, full_range: true }
        } else {
            raw.extend_from_slice(&10u32.to_be_bytes());
            raw.extend_from_slice(b"fiel");
            raw.extend_from_slice(&[1, 0]); // One progressive frame.
            raw.extend_from_slice(&40u32.to_be_bytes());
            raw.extend_from_slice(b"clap");
            // The aperture covers the whole picture. Row padding is outside its width.
            for part in [self.w, 1, self.h, 1, 0, 1, 0, 1] {
                raw.extend_from_slice(&part.to_be_bytes());
            }
            filmcraft_isobmff::ColorInfo::Nclc { primaries: 1, transfer, matrix }
        };
        let mut e = SampleEntry::video(
            filmcraft_isobmff::FourCc(self.layout.fourcc()),
            filmcraft_isobmff::CodecConfig::Unknown { fourcc: filmcraft_isobmff::FourCc(self.layout.fourcc()), raw },
            self.w as u16,
            self.h as u16,
        );
        if let Some(v) = e.video.as_mut() {
            v.color = Some(color);
        }
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if (f.width, f.height) != (self.w, self.h) {
            return Err(ExportError::Encode("uncompressed frame size differs from the sample entry".into()));
        }
        let (w, h) = (f.width as usize, f.height as usize);
        let data = timed(Stage::Convert, || match &mut self.yuv {
            Some((layout, frame)) => {
                let [y, cb, cr] = &mut frame.planes;
                if *layout == rawvideo::Layout::Uyvy {
                    rgba_to_yuv422_8(f.rgba, w, h, y, cb, cr);
                } else {
                    rgba_to_yuv422_10(f.rgba, w, h, y, cb, cr);
                }
                rawvideo::encode(*layout, frame).map_err(|e| ExportError::Encode(e.to_string()))
            }
            None => {
                let mut rgb = Vec::with_capacity(self.layout.frame_bytes(f.width, f.height));
                rgba_to_rgb24(f.rgba, w, h, &mut rgb);
                Ok(rgb)
            }
        })?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

pub(crate) fn uncompressed_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Uncompressed).then(|| {
        let layout = s.uncompressed_pixel_format;
        let packing = match layout {
            UncompressedPixelFormat::Uyvy8 => Some(rawvideo::Layout::Uyvy),
            UncompressedPixelFormat::V210 => Some(rawvideo::Layout::V210),
            UncompressedPixelFormat::Rgb24 => None,
        };
        let yuv = packing
            .map(|packing| rawvideo::Frame::new(w, h, packing.kind(), packing.bit_depth()).map(|frame| (packing, frame)))
            .transpose()
            .map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Box::new(UncompressedEncoder { layout, w, h, rate, yuv }) as Box<dyn VideoEncoder>)
    })
}

/// AAC-LC (our encoder), 320 kbps stereo by default.
struct AacEncoder {
    enc: craft_audio::aac::Encoder,
    rate: u32,
    channels: u32,
}

impl AudioEncoder for AacEncoder {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::aac(self.enc.audio_specific_config(), self.channels, self.rate)
    }
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>> {
        let refs: Vec<&[f32]> = if planar.len() == 6 {
            // ours: L, R, C, LFE, Ls, Rs → AAC channel configuration 6: C, L, R, Ls, Rs, LFE
            [2usize, 0, 1, 4, 5, 3].iter().map(|&c| planar[c].as_slice()).collect()
        } else {
            planar.iter().map(Vec::as_slice).collect()
        };
        Ok(self.enc.encode(&refs))
    }
    fn flush(&mut self) -> Result<Vec<Vec<u8>>> {
        Ok(self.enc.flush())
    }
    fn priming(&self) -> u32 {
        self.enc.priming_samples()
    }
    fn frame_size(&self) -> u32 {
        1024
    }
}

/// FLAC (our encoder) in MP4 / QuickTime: one frame of 4096 samples per access unit.
pub(crate) struct FlacAudio {
    enc: craft_audio::flac::Encoder,
    format: SampleFormat,
    /// Samples of the frame `flush` returns (shorter than a full block).
    tail: u32,
}

impl FlacAudio {
    pub(crate) fn new(sample_rate: u32, channels: u32, s: &ExportSettings) -> Result<Self> {
        let format = s.audio.sample_format();
        let ch = u8::try_from(channels).map_err(|_| ExportError::Unsupported("FLAC: too many audio channels".into()))?;
        let mut cfg = craft_audio::flac::EncoderConfig::new(sample_rate, ch, format.bits() as u8);
        cfg.level = s.audio.flac_level.min(8);
        let enc = craft_audio::flac::Encoder::new(cfg).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?;
        Ok(FlacAudio { enc, format, tail: 0 })
    }
}

impl AudioEncoder for FlacAudio {
    fn sample_entry(&self) -> SampleEntry {
        SampleEntry::flac(&self.enc.streaminfo())
    }
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>> {
        let ints: Vec<Vec<i32>> = planar.iter().map(|c| c.iter().map(|&s| self.format.quantise(s)).collect()).collect();
        let refs: Vec<&[i32]> = ints.iter().map(Vec::as_slice).collect();
        self.enc.encode_frames(&refs).map_err(|e| ExportError::Encode(format!("FLAC: {e}")))
    }
    fn flush(&mut self) -> Result<Vec<Vec<u8>>> {
        Ok(self.flush_timed()?.into_iter().map(|(au, _)| au).collect())
    }
    fn flush_timed(&mut self) -> Result<Vec<(Vec<u8>, u32)>> {
        self.tail = self.enc.pending_samples() as u32;
        let last = self.enc.finish();
        Ok(if last.is_empty() { Vec::new() } else { vec![(last, self.tail)] })
    }
    fn priming(&self) -> u32 {
        0
    }
    fn frame_size(&self) -> u32 {
        4096
    }
    fn final_sample_entry(&self) -> Option<SampleEntry> {
        Some(SampleEntry::flac(&self.enc.streaminfo()))
    }
}

pub(crate) fn aac_factory(_format: Format, sample_rate: u32, channels: u32, s: &ExportSettings) -> Option<Result<Box<dyn AudioEncoder>>> {
    // AAC caps a frame at 6144 bits per channel (ISO/IEC 14496-3 §4.5.3.2): 6 bits per sample, so
    // 264.6 kbps for stereo at 22.05 kHz; a higher setting is capped instead of refused
    let max = (6 * sample_rate as u64 * channels.max(1) as u64).min(u32::MAX as u64) as u32;
    let bps = (s.audio.bitrate_kbps.clamp(32, 512) * 1000).min(max);
    Some(
        craft_audio::aac::Encoder::new(craft_audio::aac::EncoderConfig::cbr(sample_rate, channels as usize, bps))
            .map(|enc| Box::new(AacEncoder { enc, rate: sample_rate, channels }) as Box<dyn AudioEncoder>)
            .map_err(|e| ExportError::Encode(e.to_string())),
    )
}

/// ProRes 422 encoder (HQ unless the settings pick another flavour): encoded floats → 10-bit limited-range 4:2:2.
struct ProResEncoder {
    enc: craft_video::prores::Encoder,
    profile: craft_video::prores::Profile,
    /// Code the frames' alpha channel (4444 profiles with Include Alpha Channel).
    alpha: bool,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
}

impl VideoEncoder for ProResEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let mut e = SampleEntry::prores(filmcraft_isobmff::FourCc(self.profile.fourcc()), self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let chroma = self.profile.chroma();
        let mut fr = craft_video::prores::Frame::new(f.width, f.height, chroma, 10, self.alpha).map_err(|e| ExportError::Encode(e.to_string()))?;
        let (w, h) = (f.width as usize, f.height as usize);
        timed(Stage::Convert, || match (chroma, f.hdr) {
            (craft_video::prores::ChromaFormat::Yuv444, hdr) => {
                let (kr, kb) = if hdr.is_some() { self.signal.kr_kb() } else { (0.2126, 0.0722) };
                to_yuv444_10(f.rgba, hdr, w, h, Matrix::new(kr, kb), Planes444 { y: &mut fr.y, cb: &mut fr.cb, cr: &mut fr.cr, alpha: fr.alpha.as_deref_mut() })
            }
            (_, Some(rgb)) => {
                let (kr, kb) = self.signal.kr_kb();
                rgbf_to_yuv422_10(rgb, w, h, Matrix::new(kr, kb), &mut fr.y, &mut fr.cb, &mut fr.cr)
            }
            (_, None) => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, &mut fr.cb, &mut fr.cr),
        });
        let data = self.enc.encode(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

/// The ProRes profile named by [`ExportSettings::prores_profile`].
pub fn prores_profile(name: &str) -> craft_video::prores::Profile {
    use craft_video::prores::Profile;
    match name.to_ascii_lowercase().as_str() {
        "proxy" => Profile::Proxy,
        "lt" => Profile::Lt,
        "standard" | "422" => Profile::Standard,
        "4444" => Profile::P4444,
        "4444xq" | "4444 xq" | "4444-xq" | "xq" => Profile::P4444Xq,
        _ => Profile::Hq,
    }
}

pub(crate) fn prores_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::ProRes).then(|| {
        let profile = prores_profile(&s.prores_profile);
        let mut cfg = craft_video::prores::EncoderConfig::new(profile, w, h);
        if s.signal.is_hdr() {
            cfg.color = craft_video::prores::ColorInfo { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix };
        }
        let alpha = s.keeps_alpha();
        cfg.encode_alpha = alpha;
        let enc = craft_video::prores::Encoder::with_config(cfg);
        Ok(Box::new(ProResEncoder { enc, profile, alpha, w, h, rate, signal: s.signal }) as Box<dyn VideoEncoder>)
    })
}

/// The DNxHR profile named by [`ExportSettings::dnx_profile`].
pub fn dnx_profile(name: &str) -> craft_video::dnx::Profile {
    use craft_video::dnx::Profile;
    match name.to_ascii_lowercase().as_str() {
        "lb" => Profile::Lb,
        "sq" => Profile::Sq,
        "hqx" => Profile::Hqx,
        _ => Profile::Hq,
    }
}

/// DNxHR encoder (RGBA8 or encoded floats → BT.709 / BT.2020 limited-range 4:2:2; 8-bit for
/// LB/SQ/HQ, 10-bit for HQX).
struct DnxEncoder {
    enc: craft_video::dnx::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
}

impl VideoEncoder for DnxEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let mut e = SampleEntry::dnx(filmcraft_isobmff::FourCc(*b"AVdh"), self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        let mut fr = craft_video::dnx::Frame::new(f.width, f.height, craft_video::dnx::ChromaFormat::Yuv422, 10, false);
        match f.hdr {
            Some(rgb) => {
                let (kr, kb) = self.signal.kr_kb();
                rgbf_to_yuv422_10(rgb, f.width as usize, f.height as usize, Matrix::new(kr, kb), &mut fr.y, &mut fr.cb, &mut fr.cr)
            }
            None => rgba_to_yuv422_10(f.rgba, f.width as usize, f.height as usize, &mut fr.y, &mut fr.cb, &mut fr.cr),
        }
        // the encoder rescales 10-bit input to its coded depth
        let data = self.enc.encode(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

pub(crate) fn dnx_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::DnxHr).then(|| {
        let mut cfg = craft_video::dnx::EncoderConfig::new(dnx_profile(&s.dnx_profile), w, h);
        if s.signal.primaries == 9 {
            cfg.color_volume = craft_video::dnx::ColorVolume::Bt2020Ncl;
        }
        let enc = craft_video::dnx::Encoder::with_config(cfg).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Box::new(DnxEncoder { enc, w, h, rate, signal: s.signal }) as Box<dyn VideoEncoder>)
    })
}

/// The APV profile named by [`ExportSettings::apv_profile`].
pub fn apv_profile(name: &str) -> craft_video::apv::Profile {
    use craft_video::apv::Profile;
    match name.to_ascii_lowercase().replace([' ', '_'], "-").trim_start_matches("apv-").trim_start_matches("apv") {
        "422-12" | "42212" => Profile::P422_12,
        "444-10" | "44410" => Profile::P444_10,
        "444-12" | "44412" => Profile::P444_12,
        "4444-10" | "444410" => Profile::P4444_10,
        "4444-12" | "444412" => Profile::P4444_12,
        "400-10" | "40010" => Profile::P400_10,
        _ => Profile::P422_10,
    }
}

/// APV encoder (RFC 9924: 10/12-bit 4:2:2 or 4:4:4 intra).
struct ApvEncoder {
    enc: craft_video::apv::Encoder,
    chroma: craft_video::apv::ChromaFormat,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
    /// Scratch chroma planes for the 4:0:0 luma conversion, reused across frames.
    cb422: Vec<u16>,
    cr422: Vec<u16>,
}

impl VideoEncoder for ApvEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let apvc = filmcraft_isobmff::ApvConfig::parse(&self.enc.decoder_config_record()).unwrap_or_default();
        let mut e = SampleEntry::apv(apvc, self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, true);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    /// Converts `f` into the profile's planes (4:4:4 at full chroma resolution, 4:2:2, or 4:0:0
    /// luma only), BT.709 for SDR and the signal's matrix for HDR, and codes one access unit.
    /// A picture buffer shorter than `width` x `height` is an error.
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        use craft_video::apv::ChromaFormat as Cf;
        let (w, h) = (f.width as usize, f.height as usize);
        let short = |what: &str, got: usize| ExportError::Encode(format!("a {w}x{h} picture needs {what}, got {got}"));
        match f.hdr {
            Some(rgb) if !covers(rgb.len(), w, h, 3) => return Err(short("w*h*3 floats", rgb.len())),
            None if !covers(f.rgba.len(), w, h, 4) => return Err(short("w*h*4 bytes", f.rgba.len())),
            _ => {}
        }
        let mut fr = craft_video::apv::Frame::new(f.width, f.height, self.chroma, 10, self.chroma == Cf::Yuv4444);
        let (kr, kb) = if f.hdr.is_some() { self.signal.kr_kb() } else { (0.2126, 0.0722) };
        let chroma = self.chroma;
        let (cb422, cr422) = (&mut self.cb422, &mut self.cr422);
        timed(Stage::Convert, || match chroma {
            Cf::Yuv444 | Cf::Yuv4444 => to_yuv444_10(
                f.rgba,
                f.hdr,
                w,
                h,
                Matrix::new(kr, kb),
                Planes444 { y: &mut fr.y, cb: &mut fr.cb, cr: &mut fr.cr, alpha: fr.alpha.as_deref_mut() },
            ),
            Cf::Yuv422 => match f.hdr {
                Some(rgb) => rgbf_to_yuv422_10(rgb, w, h, Matrix::new(kr, kb), &mut fr.y, &mut fr.cb, &mut fr.cr),
                None => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, &mut fr.cb, &mut fr.cr),
            },
            Cf::Monochrome => {
                // the 4:2:2 converters want chroma planes; only the luma is coded
                let n = w.div_ceil(2).saturating_mul(h);
                cb422.resize(n, 0);
                cr422.resize(n, 0);
                match f.hdr {
                    Some(rgb) => rgbf_to_yuv422_10(rgb, w, h, Matrix::new(kr, kb), &mut fr.y, cb422, cr422),
                    None => rgba_to_yuv422_10(f.rgba, w, h, &mut fr.y, cb422, cr422),
                }
            }
        });
        let data = self.enc.encode_raw_au(&fr).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(vec![EncodedPacket { data, key: true, duration: self.rate.den as u32, composition_offset: 0 }])
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
}

pub(crate) fn apv_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    (format == Format::Apv).then(|| {
        let profile = apv_profile(&s.apv_profile);
        let mut cfg = craft_video::apv::EncoderConfig::new(profile, w, h);
        if s.signal.is_hdr() {
            cfg.color = craft_video::apv::ColorInfo { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix, full_range: false };
        }
        let chroma = cfg.chroma;
        let enc = craft_video::apv::Encoder::with_config(cfg).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Box::new(ApvEncoder { enc, chroma, w, h, rate, signal: s.signal, cb422: Vec::new(), cr422: Vec::new() }) as Box<dyn VideoEncoder>)
    })
}

/// H.264 (shared encoder): sRGB/709 RGBA8 → limited-range BT.709 4:2:0, 8-bit, or 10-bit for High 10
/// (HDR frames from their float pixels), length-prefixed samples with the `avcC` in the sample entry.
struct H264Encoder {
    enc: craft_video::h264::Encoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    /// The 10-bit planes of High 10.
    y16: Vec<u16>,
    u16: Vec<u16>,
    v16: Vec<u16>,
    signal: ColorSignal,
    /// 8-bit 4:2:0 planes the render threads converted ahead ([`VideoEncoder::prepare_ahead`]), by
    /// picture index.
    ready: Arc<Mutex<std::collections::HashMap<u64, Yuv420>>>,
}

type Yuv420 = (Vec<u8>, Vec<u8>, Vec<u8>);

/// The encoder input of `f`: 8-bit limited-range 4:2:0 in the export's colour signal.
fn h264_input(f: &EncoderFrame, signal: ColorSignal, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    match f.hdr {
        Some(rgb) => {
            let (kr, kb) = signal.kr_kb();
            rgbf_to_yuv420_8(rgb, f.width as usize, f.height as usize, Matrix::new(kr, kb), y, u, v)
        }
        None => rgba_to_yuv420_8(f.rgba, f.width as usize, f.height as usize, y, u, v),
    }
}

/// The High 10 encoder input of `f`: 10-bit limited-range 4:2:0 in the export's colour signal
/// (HDR frames from their float pixels).
fn h264_input10(f: &EncoderFrame, signal: ColorSignal, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) -> Result<()> {
    let (w, h) = (f.width as usize, f.height as usize);
    match f.hdr {
        Some(rgb) => {
            let (kr, kb) = signal.kr_kb();
            rgbf_to_yuv420_10(rgb, w, h, Matrix::new(kr, kb), y, u, v)
        }
        None => rgba_to_yuv420_10(f.rgba, w, h, y, u, v),
    }
}

impl H264Encoder {
    fn deep(&self) -> bool {
        self.enc.config().bit_depth > 8
    }

    /// Encode `f` at 10 bits (High 10), converting it on the encoder's threads.
    fn encode10(&mut self, f: &EncoderFrame) -> Result<Vec<craft_video::h264::Packet>> {
        let (enc, y, u, v, signal) = (&self.enc, &mut self.y16, &mut self.u16, &mut self.v16, self.signal);
        timed(Stage::Convert, || enc.install(|| h264_input10(f, signal, y, u, v)))?;
        let cw = (f.width as usize).div_ceil(2);
        let frame = craft_video::h264::YuvFrame16 { y: &self.y16, u: &self.u16, v: &self.v16, y_stride: f.width as usize, uv_stride: cw };
        self.enc.encode16(&frame, f.index as i64 * self.rate.den).map_err(|e| ExportError::Encode(e.to_string()))
    }

    fn packets(&self, ps: Vec<craft_video::h264::Packet>) -> Vec<EncodedPacket> {
        ps.into_iter()
            .map(|p| EncodedPacket { data: p.data, key: p.keyframe, duration: self.rate.den as u32, composition_offset: (p.pts - p.dts) as i32 })
            .collect()
    }
}

impl VideoEncoder for H264Encoder {
    fn sample_entry(&self) -> SampleEntry {
        let cfg = filmcraft_isobmff::AvcConfig::parse(&self.enc.avcc()).unwrap_or_else(|_| {
            let (sps, pps) = self.enc.sps_pps();
            filmcraft_isobmff::AvcConfig::new(vec![sps], vec![pps], 4)
        });
        let mut e = SampleEntry::avc(cfg, self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, false);
        e
    }
    fn timescale(&self) -> u32 {
        self.rate.num as u32
    }
    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if self.deep() {
            let ps = self.encode10(f)?;
            return Ok(self.packets(ps));
        }
        let ready = {
            let mut ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
            let mine = ready.remove(&f.index);
            // anything older belongs to a batch that was rendered and then not encoded
            ready.retain(|&i, _| i > f.index);
            mine
        };
        let (w, h) = (f.width as usize, f.height as usize);
        let chroma = w.div_ceil(2) * h.div_ceil(2);
        match ready.filter(|(y, u, v)| y.len() == w * h && u.len() == chroma && v.len() == chroma) {
            Some((y, u, v)) => (self.y, self.u, self.v) = (y, u, v),
            None => {
                let (enc, y, u, v, signal) = (&self.enc, &mut self.y, &mut self.u, &mut self.v, self.signal);
                // on the encoder's own threads: the global pool is busy rendering the next batch
                timed(Stage::Convert, || enc.install(|| h264_input(f, signal, y, u, v)));
            }
        }
        let cw = (f.width as usize).div_ceil(2);
        let frame = craft_video::h264::YuvFrame { y: &self.y, u: &self.u, v: &self.v, y_stride: f.width as usize, uv_stride: cw };
        let ps = self.enc.try_encode(&frame, f.index as i64 * self.rate.den).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(self.packets(ps))
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        let ps = self.enc.flush();
        Ok(self.packets(ps))
    }
    fn media_start(&self) -> Option<i64> {
        // With B-frames the first DTS is one frame before the first PTS.
        (self.enc.delay() > 0).then_some(self.rate.den)
    }
    fn pass_stats(&self) -> Option<craft_video::h264::PassStats> {
        self.enc.pass_stats()
    }
    fn prepare_ahead(&self) -> Option<PrepareAhead> {
        // High 10 converts in `encode`: the planes prepared ahead are 8-bit
        if self.deep() {
            return None;
        }
        let (ready, signal) = (self.ready.clone(), self.signal);
        Some(Arc::new(move |f: &EncoderFrame| {
            let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
            timed(Stage::Convert, || h264_input(f, signal, &mut y, &mut u, &mut v));
            ready.lock().unwrap_or_else(PoisonError::into_inner).insert(f.index, (y, u, v));
        }))
    }
}

/// The most slices a picture may have. Hardware H.264 decoders reached through FFmpeg's DXVA2 and
/// D3D11VA paths keep at most 32 slices per picture and drop the rest, which shows as a green or
/// rainbow band at the bottom of the frame (#5668).
pub(crate) const H264_MAX_SLICES: usize = 32;

/// Slices per H.264 picture: one per four macroblock rows, at most [`H264_MAX_SLICES`]. The
/// encoder's default follows the core count, which would make the stream (and every decoded
/// picture) depend on the machine; this is what it picks on a machine with enough cores. From
/// 2048 lines up the cap leaves fewer slices, so less slice-level parallelism (frame-level
/// parallelism is #3198).
pub(crate) fn h264_slices(height: u32) -> usize {
    (height.div_ceil(16) as usize).div_ceil(4).clamp(1, H264_MAX_SLICES)
}

pub(crate) fn h264_factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    if format != Format::H264 {
        return None;
    }
    let mut cfg = craft_video::h264::EncoderConfig::new(w, h, rate.num as u32, rate.den as u32);
    // Keep the existing FilmCraft identification SEI string instead of the shared crate default.
    cfg.writer = format!("filmcraft-h264enc {}", env!("CARGO_PKG_VERSION"));
    // MXF carries the Annex B byte stream (ST 381-3) with in-band parameter sets
    cfg.format = if s.format.is_mxf() { craft_video::h264::PacketFormat::AnnexB } else { craft_video::h264::PacketFormat::LengthPrefixed };
    cfg.aud = s.format.is_mxf();
    cfg.keyint = s.keyframe_distance.filter(|k| *k > 0).unwrap_or_else(|| (rate.num as f64 / rate.den as f64 * 2.0).round().max(1.0) as u32);
    cfg.slices = h264_slices(h);
    let kbps = s.bitrate_kbps.max(100);
    let max = s.max_bitrate_kbps.filter(|m| *m >= kbps).unwrap_or_else(|| (u64::from(kbps) * 3 / 2).min(u64::from(u32::MAX)) as u32);
    cfg.rate = match s.bitrate_mode {
        BitrateMode::Cbr => craft_video::h264::RateControl::Cbr { kbps },
        // the encoder clamps to 0..=51; a NaN from a hand-edited preset becomes the default
        BitrateMode::Crf => craft_video::h264::RateControl::Crf(if s.crf.is_finite() { s.crf } else { DEFAULT_CRF }),
        BitrateMode::Cqp => return Some(Err(ExportError::Unsupported("the software H.264 encoder does not support CQP: choose CBR, VBR or CRF".into()))),
        _ => craft_video::h264::RateControl::Vbr { target_kbps: kbps, max_kbps: max },
    };
    cfg.pass = match &s.h264_pass {
        H264Pass::Single => craft_video::h264::Pass::Single,
        H264Pass::First => craft_video::h264::Pass::First,
        H264Pass::Second(st) => craft_video::h264::Pass::Second(st.clone()),
    };
    cfg.profile = match s.h264_profile {
        H264Profile::Baseline => craft_video::h264::Profile::Baseline,
        H264Profile::Main => craft_video::h264::Profile::Main,
        H264Profile::High => craft_video::h264::Profile::High,
        H264Profile::High10 => craft_video::h264::Profile::High10,
    };
    cfg.bit_depth = s.h264_profile.bit_depth();
    cfg.intra_only = s.h264_intra_only;
    cfg.level = s.h264_level;
    if let Some((n, d)) = s.pixel_aspect {
        cfg.sar = (n.clamp(1, 65535) as u16, d.clamp(1, 65535) as u16);
    }
    if s.signal.is_hdr() {
        cfg.color = craft_video::h264::ColorConfig { primaries: s.signal.primaries, transfer: s.signal.transfer, matrix: s.signal.matrix, full_range: false };
        if let Some((md, cll)) = s.signal.static_metadata() {
            let mut b = [0u8; 24];
            b.copy_from_slice(&md.to_bytes());
            cfg.mastering_display = Some(b);
            cfg.content_light = Some(cll);
        }
    }
    Some(
        craft_video::h264::Encoder::new_with_motion_search_starts(cfg, craft_video::h264::MotionSearchStarts::SeedAndNeighbour)
            .map(|enc| {
                let (y, u, v, y16, u16, v16) = Default::default();
                Box::new(H264Encoder { enc, w, h, rate, y, u, v, y16, u16, v16, signal: s.signal, ready: Default::default() }) as Box<dyn VideoEncoder>
            })
            .map_err(|e| ExportError::Encode(e.to_string())),
    )
}

#[cfg(test)]
mod mjpeg_adapter_tests {
    use super::*;

    #[test]
    fn mjpeg_packet_timing_and_quality_clamp_stay_in_the_adapter() {
        for rate in [FrameRate::FPS_24, FrameRate::FPS_29_97] {
            for (requested, clamped) in [(0, 1), (75, 75), (255, 100)] {
                let settings = ExportSettings { quality: requested, ..Default::default() };
                let mut encoder = mjpeg_factory(Format::Mjpeg, 1, 1, rate, &settings).unwrap().unwrap();
                assert_eq!(encoder.timescale(), rate.num as u32);
                let rgba = [25, 80, 195, 123];
                for index in [0, 1, 99] {
                    let packets = encoder.encode(&EncoderFrame { width: 1, height: 1, rgba: &rgba, hdr: None, index }).unwrap();
                    assert_eq!(packets.len(), 1);
                    let packet = &packets[0];
                    assert!(packet.key);
                    assert_eq!(packet.duration, rate.den as u32);
                    assert_eq!(packet.composition_offset, 0);
                    assert_eq!(packet.data, mjpeg::encode(&rgba, 1, 1, clamped).unwrap());
                }
                assert!(encoder.flush().unwrap().is_empty());
            }
        }
    }
}

#[cfg(test)]
mod av1_webm_tests {
    use super::*;

    #[test]
    fn a_higher_crf_asks_for_a_higher_av1_quantizer() {
        // AV1's quantizer index is 1-255, so CRF 0 (the best) still asks for 1.
        assert_eq!(av1_qindex(0.0), 1);
        // CRF is scaled onto the whole index range, not passed through: the top CRF is coarse.
        assert!(av1_qindex(51.0) > 128, "CRF 51 asks for {}", av1_qindex(51.0));
        let mut last = av1_qindex(0.0);
        for crf in [1.0, 10.0, 23.0, 35.0, 51.0] {
            let q = av1_qindex(crf);
            assert!(q > last, "CRF {crf} asks for {q}, not above {last}");
            last = q;
        }
        // Every integer CRF in FilmCraft's 0-51 range asks for a coarser quantizer than the
        // one below it, and the default is well inside the index range (not passed through).
        let mut last = av1_qindex(0.0);
        for crf in 1..=51 {
            let q = av1_qindex(crf as f32);
            assert!(q > last, "CRF {crf} asks for {q}, not above {last}");
            last = q;
        }
        assert!(av1_qindex(DEFAULT_CRF) > av1_qindex(0.0) && av1_qindex(DEFAULT_CRF) < av1_qindex(51.0));
        // Out-of-range and non-finite CRFs clamp to the quantizer's valid range (a hand-edited
        // NaN is the default, not a panic or index 0), exactly as the #1182 software AV1 factory.
        assert_eq!(av1_qindex(-10.0), 1);
        assert_eq!(av1_qindex(1_000.0), 255);
        assert_eq!(av1_qindex(f32::NAN), av1_qindex(DEFAULT_CRF));
        assert_eq!(av1_qindex(f32::INFINITY), av1_qindex(DEFAULT_CRF));
        assert_eq!(av1_qindex(f32::NEG_INFINITY), av1_qindex(DEFAULT_CRF));
    }

    #[test]
    fn a_higher_crf_encodes_smaller_webm_av1_frames() {
        // A deterministic high-frequency picture: coarse quantization has detail to drop, so
        // the encoded size must fall as CRF rises if the factory really feeds the mapped
        // quantizer to the encoder. (The test above pins the scale itself; this pins that the
        // factory's encoder is the one receiving it.)
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = ((x * 31 + y * 17) % 251) as u8;
                rgba[i + 1] = ((x * 13 + y * 41) % 241) as u8;
                rgba[i + 2] = ((x * 7 + y * 3) % 231) as u8;
                rgba[i + 3] = 255;
            }
        }
        let size_at = |crf: f32| {
            let settings = ExportSettings { bitrate_mode: BitrateMode::Crf, crf, keyframe_distance: Some(1), ..Default::default() };
            let mut encoder = av1_webm_factory(Format::WebmAv1, w, h, FrameRate::FPS_24, &settings).unwrap().unwrap();
            let mut total = 0usize;
            for index in 0..3 {
                let packets = encoder.encode(&EncoderFrame { width: w, height: h, rgba: &rgba, hdr: None, index }).unwrap();
                total += packets.iter().map(|p| p.data.len()).sum::<usize>();
            }
            total += encoder.flush().unwrap().iter().map(|p| p.data.len()).sum::<usize>();
            total
        };
        let (best, middle, worst) = (size_at(0.0), size_at(DEFAULT_CRF), size_at(51.0));
        assert!(middle < best, "default CRF encodes {middle} bytes, not below CRF 0's {best}");
        assert!(worst < middle, "CRF 51 encodes {worst} bytes, not below the default's {middle}");
    }
}
