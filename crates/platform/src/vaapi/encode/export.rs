//! VA-API as an Export encoder: [`factory`] is registered behind NVENC's factory
//! (`filmcraft_platform::register` puts NVENC first, so an NVIDIA GPU encodes on NVENC and
//! VA-API takes what it declines), in front of the software H.264 encoder.
//!
//! - H.264: it takes an export only when Export ▸ Hardware encoding is Auto and the driver
//!   can do what the settings ask; otherwise it returns `None` and the software encoder runs.
//! - H.265 (HEVC Main 8-bit 4:2:0 SDR, or Main 10 HDR: 10-bit 4:2:0): there is no software
//!   encoder, so the Hardware encoding toggle does not apply (as with NVENC and VideoToolbox)
//!   and choosing the format is the opt-in. What the driver cannot do (interlaced, two-pass,
//!   CRF, non-square pixels, sizes it refuses...) ends the export with an error that says
//!   why; when no driver encodes HEVC at all, `filmcraft_export::available` says so before
//!   the export starts and this factory returns `None`.
//!
//! The driver writes no colour description in the stream (no VUI colour fields reach it), so
//! the container carries the signal: the sample entry gets the same `colr` / `mdcv` / `clli`
//! boxes as the NVENC HEVC entry. HDR pictures are handed over only where the Main 10 probe
//! said a driver has a 10-bit encoder; elsewhere an HDR sequence is tone-mapped to SDR.

use filmcraft_export::{
    BitrateMode, ColorSignal, EncodedPacket, EncoderFrame, ExportError, ExportSettings, FieldOrder, Format, H264Pass, H264Profile, HardwareEncoding,
    PrepareAhead, Result, VideoEncoder,
};
use filmcraft_isobmff::{AvcConfig, SampleEntry};
use filmcraft_time::FrameRate;

use super::{Config, Profile, RcMode, VaEncoder};

/// The VA-API export encoder.
struct VaapiEncoder {
    enc: VaEncoder,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: ColorSignal,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    uv: Vec<u8>,
    y16: Vec<u16>,
    u16: Vec<u16>,
    v16: Vec<u16>,
    yb: Vec<u8>,
    /// 8-bit planes the render threads converted ahead ([`VideoEncoder::prepare_ahead`]), by
    /// picture index. The encoder is fed NV12, not RGBA: measured at 1080p, `vaPutImage`'s
    /// driver-side RGBA conversion costs more than the CPU conversion overlapped on the render
    /// threads (about 2 ms a frame extra on Intel iHD), so the conversion moves ahead and the
    /// encode stage only copies planes into the surface.
    ready: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u64, (Vec<u8>, Vec<u8>, Vec<u8>)>>>,
}

/// Interleaved chroma rows: the `U` and `V` planes (each `w/2` samples wide, `h/2` rows) as
/// NV12 rows of `w` samples — bytes, or little-endian `u16`s when `sixteen`. The 16-bit samples
/// are right-justified codes (0..=1023); P010 stores them left-justified, in the high bits of
/// the word (the decoder's read-back shifts them back down, see `biplanar`).
fn interleave(au: &[u8], av: &[u8], u16_planes: Option<(&[u16], &[u16])>, w: usize, h: usize) -> Vec<u8> {
    let half_w = w / 2;
    match u16_planes {
        Some((u, v)) => {
            let mut out = Vec::with_capacity(w * (h / 2) * 2);
            for row in 0..h / 2 {
                for i in 0..half_w {
                    out.extend_from_slice(&(u[row * half_w + i] << 6).to_le_bytes());
                    out.extend_from_slice(&(v[row * half_w + i] << 6).to_le_bytes());
                }
            }
            out
        }
        None => {
            // Flat over both planes: each chroma row of `half_w` samples becomes one row of
            // `w` interleaved samples, so the whole plane interleaves in one pass.
            let mut flat = vec![0u8; au.len() * 2];
            for i in 0..au.len() {
                flat[2 * i] = au[i];
                flat[2 * i + 1] = av[i];
            }
            flat
        }
    }
}

impl VideoEncoder for VaapiEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let (w, h) = (u16::try_from(self.w).unwrap_or(u16::MAX), u16::try_from(self.h).unwrap_or(u16::MAX));
        match self.enc.profile() {
            Profile::HevcMain | Profile::HevcMain10 => {
                let mut e = SampleEntry::hevc(self.enc.hevc_config().cloned().unwrap_or_default(), w, h);
                self.signal.apply_to(&mut e, false);
                e
            }
            _ => {
                let sets = self.enc.parameter_sets();
                SampleEntry::avc(AvcConfig::new(vec![sets.sps.clone()], vec![sets.pps.clone()], 4), w, h)
            }
        }
    }

    fn timescale(&self) -> u32 {
        u32::try_from(self.rate.num).unwrap_or(u32::MAX)
    }

    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if f.width != self.w || f.height != self.h {
            return Err(ExportError::Encode(format!("VA-API: a {}x{} picture for a {}x{} encoder", f.width, f.height, self.w, self.h)));
        }
        let (w, h) = (self.w as usize, self.h as usize);
        let hint = if self.enc.profile().hevc() { "" } else { " (turn Export > Hardware encoding off to use the software encoder)" };
        let ten_bit = self.enc.profile() == Profile::HevcMain10;
        let (data, key) = match (ten_bit, f.hdr) {
            (true, Some(rgb)) => {
                let (kr, kb) = self.signal.kr_kb();
                filmcraft_export::timed(filmcraft_export::Stage::Convert, || {
                    filmcraft_export::rgbf_to_yuv420_10(rgb, w, h, filmcraft_export::Matrix::new(kr, kb), &mut self.y16, &mut self.u16, &mut self.v16)
                })?;
                self.yb.clear();
                self.yb.reserve(self.y16.len() * 2);
                for s in &self.y16 {
                    // Left-justified for P010, as in `interleave` above.
                    self.yb.extend_from_slice(&(s << 6).to_le_bytes());
                }
                self.uv = interleave(&[], &[], Some((&self.u16, &self.v16)), w, h);
                self.enc.encode_biplanar(&self.yb, w * 2, &self.uv, w * 2, 2)
            }
            (true, None) => return Err(ExportError::Unsupported("VA-API Main 10 needs the HDR picture (EncoderFrame::hdr)".into())),
            (false, Some(_)) => return Err(ExportError::Unsupported("VA-API Main (8-bit) does not take HDR pictures".into())),
            (false, None) => {
                // Planes converted ahead on a render thread when there is one; this picture
                // converts here when there was none (or it arrived without one).
                let prepared = self.ready.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&f.index);
                // A prepared entry for another picture size is not this picture's planes:
                // convert here instead, as the software encoder does with a mismatched entry.
                let prepared = prepared.filter(|(y, u, v)| y.len() == w * h && u.len() == w * h / 4 && v.len() == w * h / 4);
                let (y, u, v) = match prepared {
                    Some((y, u, v)) => (y, u, v),
                    None => {
                        filmcraft_export::timed(filmcraft_export::Stage::Convert, || {
                            filmcraft_export::rgba_to_yuv420_8(f.rgba, w, h, &mut self.y, &mut self.u, &mut self.v)
                        });
                        (std::mem::take(&mut self.y), std::mem::take(&mut self.u), std::mem::take(&mut self.v))
                    }
                };
                self.uv = interleave(&u, &v, None, w, h);
                self.enc.encode_biplanar(&y, w, &self.uv, w, 1)
            }
        }
        .map_err(|e| ExportError::Encode(format!("VA-API: {e}{hint}")))?;
        filmcraft_export::note_hw_encode_frame();
        let duration = u32::try_from(self.rate.den).unwrap_or(u32::MAX);
        Ok(vec![EncodedPacket { data, key, duration, composition_offset: 0 }])
    }

    fn prepare_ahead(&self) -> Option<PrepareAhead> {
        // Main 10 converts in `encode`: the planes prepared ahead are 8-bit.
        if self.enc.profile() == Profile::HevcMain10 {
            return None;
        }
        let ready = self.ready.clone();
        Some(std::sync::Arc::new(move |f: &EncoderFrame| {
            if f.hdr.is_none() {
                let (w, h) = (f.width as usize, f.height as usize);
                let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
                filmcraft_export::timed(filmcraft_export::Stage::Convert, || filmcraft_export::rgba_to_yuv420_8(f.rgba, w, h, &mut y, &mut u, &mut v));
                ready.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(f.index, (y, u, v));
            }
        }))
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        // No B-frames and every picture read back synchronously: nothing is outstanding.
        Ok(Vec::new())
    }

    fn id(&self) -> &'static str {
        "vaapi"
    }

    fn hardware(&self) -> Option<&'static str> {
        Some("VA-API")
    }
}

/// Why VA-API does not take this export (the software encoder does, for H.264), or the
/// encoder configuration for it.
fn config(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> std::result::Result<Config, String> {
    let hevc = format == Format::Hevc;
    if !(format == Format::H264 || hevc) || s.format.is_mxf() {
        return Err("only MP4 / MOV H.264 and H.265 exports".into());
    }
    let hdr = s.signal.is_hdr();
    if hdr && !hevc {
        return Err("HDR (8-bit H.264 here carries it with software signalling)".into());
    }
    // HEVC: BT.709 SDR (Main) or BT.2020 NCL with PQ / HLG (Main 10); any other description
    // is not written (the muxer's colr box carries the signal either way).
    if hevc && (hdr && (s.signal.primaries != 9 || s.signal.matrix != 9) || !hdr && s.signal != ColorSignal::default()) {
        return Err(format!("the colour signal {:?} (H.265 here is BT.709, or BT.2020 with PQ / HLG)", s.signal));
    }
    if !matches!(s.h264_pass, H264Pass::Single) || (hevc && s.bitrate_mode == BitrateMode::Vbr2Pass) {
        return Err("two-pass VBR".into());
    }
    // The export panel shows the hardware rate controls (multipass, spatial AQ, lookahead) wherever
    // a CQP-capable hardware encoder exists; this backend is single-pass and takes none of them.
    if s.multipass || s.spatial_aq || s.lookahead.is_some() {
        return Err("multipass / spatial AQ / lookahead".into());
    }
    if s.bitrate_mode == BitrateMode::Crf {
        return Err("CRF (constant quality)".into());
    }
    if !hevc && s.h264_intra_only {
        return Err("all-intra H.264".into());
    }
    if hevc && s.pixel_aspect.is_some_and(|(n, d)| n != d) {
        return Err("non-square pixels".into());
    }
    if s.field_order != FieldOrder::Progressive {
        return Err("interlaced output".into());
    }
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err("VA-API needs nonzero even dimensions".into());
    }
    if hevc && (!w.is_multiple_of(8) || !h.is_multiple_of(8)) {
        return Err("VA-API HEVC needs dimensions that are multiples of 8".into());
    }
    if w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return Err(format!("{w}x{h} does not fit an MP4 sample entry"));
    }
    if rate.num <= 0 || rate.den <= 0 || rate.num > i64::from(u32::MAX) || rate.den > i64::from(u32::MAX) {
        return Err("frame rate".into());
    }
    let (Ok(num), Ok(den)) = (u32::try_from(rate.num), u32::try_from(rate.den)) else {
        return Err("frame rate".into());
    };
    let kbps = s.bitrate_kbps.max(100);
    Ok(Config {
        width: w,
        height: h,
        fps_num: num,
        fps_den: den,
        bitrate_kbps: kbps,
        max_bitrate_kbps: s.max_bitrate_kbps.filter(|&m| m >= kbps).unwrap_or_else(|| kbps.saturating_add(kbps / 2)),
        rc: match s.bitrate_mode {
            BitrateMode::Cbr => RcMode::Cbr,
            BitrateMode::Cqp => RcMode::Cqp,
            _ => RcMode::Vbr,
        },
        qp: s.qp.unwrap_or(23).min(51),
        profile: match (hevc, hdr, s.h264_profile) {
            (true, true, _) => Profile::HevcMain10,
            (true, false, _) => Profile::HevcMain,
            (false, _, H264Profile::Baseline) => Profile::H264Baseline,
            (false, _, H264Profile::Main) => Profile::H264Main,
            (false, _, H264Profile::High) => Profile::H264High,
            // 10-bit and all-intra H.264 are the built-in encoder's
            (false, _, H264Profile::High10) => return Err("High 10".into()),
        },
        keyint: s.keyframe_distance.filter(|&k| k > 0).unwrap_or_else(|| (f64::from(num) / f64::from(den) * 2.0).round().max(1.0) as u32),
        pixel_aspect: s.pixel_aspect,
        // An explicitly chosen H.264 level is forwarded (the NVENC factory does the same);
        // HEVC levels here are derived from the picture, so the setting does not apply.
        level: if hevc { None } else { s.h264_level },
    })
}

/// Open the encoder with `open`, passing any refusal through unchanged: the factory never
/// retries with another rate-control mode on its own. An Intel-only machine asked for
/// CBR/VBR reports [`INTEL_NEEDS_CQP`](super::INTEL_NEEDS_CQP); the H.264 path declines so
/// the software encoder runs, and the HEVC path returns the error (with the CQP hint) so
/// the user can choose constant QP explicitly.
fn open_encoder<T>(cfg: Config, open: impl FnOnce(Config) -> std::result::Result<T, String>) -> std::result::Result<T, String> {
    open(cfg)
}

/// The Export encoder factory (see the module documentation).
pub fn factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    if format == Format::Hevc {
        // Choosing the format is the opt-in: H.265 has no software encoder.
        return hevc_factory(w, h, rate, s);
    }
    if format == Format::Av1 || s.hardware_encoding != HardwareEncoding::Auto || format != Format::H264 {
        return None;
    }
    let declined = |why: &str| {
        log::info!("VA-API hardware encoding declined: {why}");
        filmcraft_export::note_hw_encode_declined_by("VA-API", why);
        None
    };
    let cfg = match config(format, w, h, rate, s) {
        Ok(c) => c,
        Err(why) => return declined(&why),
    };
    match open_encoder(cfg, VaEncoder::new) {
        Ok(enc) => {
            filmcraft_export::note_hw_encode_session();
            Some(Ok(Box::new(VaapiEncoder {
                enc,
                w,
                h,
                rate,
                signal: s.signal,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
                uv: Vec::new(),
                y16: Vec::new(),
                u16: Vec::new(),
                v16: Vec::new(),
                yb: Vec::new(),
                ready: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            })))
        }
        Err(why) => declined(&why),
    }
}

/// The H.265 side of [`factory`]: no software encoder waits behind it, so a request the
/// driver cannot take is an error, not a fall-through (unless no driver encodes HEVC here
/// at all, which the format probe already reported).
fn hevc_factory(w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    let declined = |why: &str| {
        log::info!("VA-API H.265 encoding declined: {why}");
        filmcraft_export::note_hw_encode_declined();
        Some(Err(ExportError::Unsupported(format!("H.265 export with VA-API: {why}"))))
    };
    let cfg = match config(Format::Hevc, w, h, rate, s) {
        Ok(c) => c,
        Err(why) => return declined(&why),
    };
    match open_encoder(cfg, VaEncoder::new) {
        Ok(enc) => {
            filmcraft_export::note_hw_encode_session();
            Some(Ok(Box::new(VaapiEncoder {
                enc,
                w,
                h,
                rate,
                signal: s.signal,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
                uv: Vec::new(),
                y16: Vec::new(),
                u16: Vec::new(),
                v16: Vec::new(),
                yb: Vec::new(),
                ready: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            })))
        }
        Err(why) if !super::hevc_available() => {
            log::info!("no VA-API H.265 encoder: {why}");
            None
        }
        Err(why) => declined(&why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_takes_what_vaapi_can_write_and_declines_the_rest() {
        let ok = ExportSettings { format: Format::Hevc, bitrate_kbps: 4000, keyframe_distance: Some(48), ..Default::default() };
        let c = config(Format::Hevc, 1280, 720, FrameRate::FPS_24, &ok).unwrap();
        assert_eq!((c.profile, c.rc, c.keyint, c.fps_num, c.fps_den), (Profile::HevcMain, RcMode::Vbr, 48, 24, 1));
        for signal in [ColorSignal::PQ, ColorSignal::HLG] {
            let hdr = ExportSettings { signal, ..ok.clone() };
            assert_eq!(config(Format::Hevc, 1280, 720, FrameRate::FPS_24, &hdr).unwrap().profile, Profile::HevcMain10);
            assert!(config(Format::H264, 1280, 720, FrameRate::FPS_24, &ExportSettings { format: Format::H264, ..hdr }).is_err());
        }
        // The Hardware encoding toggle does not matter for HEVC (it has no software encoder).
        let off = ExportSettings { hardware_encoding: HardwareEncoding::Off, ..ok.clone() };
        assert!(config(Format::Hevc, 1280, 720, FrameRate::FPS_24, &off).is_ok());
        for (what, s) in [
            ("two-pass", ExportSettings { bitrate_mode: BitrateMode::Vbr2Pass, ..ok.clone() }),
            ("multipass", ExportSettings { multipass: true, ..ok.clone() }),
            ("spatial AQ", ExportSettings { spatial_aq: true, ..ok.clone() }),
            ("lookahead", ExportSettings { lookahead: Some(16), ..ok.clone() }),
            ("CRF", ExportSettings { bitrate_mode: BitrateMode::Crf, ..ok.clone() }),
            ("analysis pass", ExportSettings { h264_pass: H264Pass::First, ..ok.clone() }),
            ("interlaced", ExportSettings { field_order: FieldOrder::UpperFirst, ..ok.clone() }),
            ("non-square pixels", ExportSettings { pixel_aspect: Some((4, 3)), ..ok.clone() }),
            ("MXF", ExportSettings { format: Format::MxfOp1a, ..ok.clone() }),
            ("odd width", ExportSettings { ..ok.clone() }),
        ] {
            let (w, what) = if what == "odd width" { (721, what) } else { (1280, what) };
            assert!(config(Format::Hevc, w, 720, FrameRate::FPS_24, &s).is_err(), "{what}");
        }
        // Heights that are not multiples of 8 are declined for HEVC.
        assert!(config(Format::Hevc, 1280, 722, FrameRate::FPS_24, &ok).is_err());
        assert!(config(Format::H264, 1280, 722, FrameRate::FPS_24, &ExportSettings { format: Format::H264, ..ok.clone() }).is_ok());
    }

    #[test]
    fn intel_bitrate_refusal_is_passed_through_not_switched_to_cqp() {
        use std::cell::RefCell;
        let attempted = RefCell::new(Vec::new());
        let try_open = |cfg: Config| -> std::result::Result<(), String> {
            attempted.borrow_mut().push(cfg.rc);
            if cfg.rc == RcMode::Cqp { Ok(()) } else { Err(format!("{}: Intel iHD driver corrupts colours in CBR/VBR", crate::vaapi::encode::INTEL_NEEDS_CQP)) }
        };
        for rc in [RcMode::Cbr, RcMode::Vbr] {
            let err = open_encoder(Config { rc, ..Default::default() }, try_open).unwrap_err();
            assert!(err.starts_with(crate::vaapi::encode::INTEL_NEEDS_CQP), "{rc:?}: {err}");
        }
        assert_eq!(&*attempted.borrow(), &[RcMode::Cbr, RcMode::Vbr], "the factory must not retry with CQP");
        open_encoder(Config { rc: RcMode::Cqp, ..Default::default() }, try_open).expect("explicit CQP passes as asked");
        assert_eq!(attempted.borrow().last(), Some(&RcMode::Cqp));
    }

    #[test]
    fn h264_declines_are_the_software_encoders() {
        let s = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        assert!(config(Format::H264, 640, 360, FrameRate::FPS_24, &s).is_ok());
        assert!(config(Format::H264, 641, 360, FrameRate::FPS_24, &s).is_err());
        assert!(config(Format::H264, 640, 360, FrameRate::FPS_24, &ExportSettings { h264_profile: H264Profile::High10, ..s.clone() }).is_err());
        assert!(config(Format::H264, 640, 360, FrameRate::FPS_24, &ExportSettings { h264_intra_only: true, ..s.clone() }).is_err());
        assert!(config(Format::H264, 640, 360, FrameRate::FPS_24, &ExportSettings { multipass: true, ..s.clone() }).is_err());
        assert!(config(Format::H264, 640, 360, FrameRate::FPS_24, &ExportSettings { bitrate_mode: BitrateMode::Cqp, ..s.clone() }).is_ok());
    }
}
