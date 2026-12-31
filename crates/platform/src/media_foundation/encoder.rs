//! The system's H.264 Encoder MFT ("Microsoft H.264 Encoder MFT", Windows 7 and later) as an
//! Export encoder: registered in front of the software H.264 encoder after NVENC, it takes an
//! export only when Export ▸ Hardware encoding is Auto and NVENC declined (this machine's NVIDIA
//! driver is too old for NVENC, but Windows' encoder MFT is always there). It codes at several
//! times the speed of FilmCraft's own encoder, so an export whose encode was the bottleneck
//! finishes sooner.
//!
//! - SDR 8-bit 4:2:0 progressive only: HDR (floats) and High 10 stay with the software encoder,
//!   as do two-pass, all-intra and MXF (in-band parameter sets, AUDs). No B-frames: packets come
//!   out in order, `composition_offset` stays 0 and the edit list needs no media start.
//! - Input NV12 (converted from the frame's RGBA on the export's threads), output Annex B,
//!   converted to length-prefixed NALs with the SPS / PPS stripped into the `avcC`.
//!
//! FFI module (docs/adr/0001-platform-ffi.md): every `unsafe` block has a `// SAFETY:` comment,
//! the public items are safe.

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFMediaType, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_FRAME_SIZE, MF_MT_FRAME_RATE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MFMediaType_Video, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonQuality, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncNumWorkerThreads, eAVEncCommonRateControlMode_Quality,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::{Interface, PWSTR};

use filmcraft_export::{
    BitrateMode, DEFAULT_CRF, EncodedPacket, EncoderFrame, ExportError, ExportSettings, Format, HardwareEncoding, H264Pass, H264Profile, VideoEncoder,
    note_hw_encode_declined_by, note_hw_encode_session, rgba_to_yuv420_8,
};
use filmcraft_isobmff::{AvcConfig, SampleEntry};
use filmcraft_time::FrameRate;

use super::gpu::ensure_com;
use super::mft::{MfApi, Mft, api};

/// A `VARIANT` holding a `u32` (the codec API's integer properties).
fn variant_u32(v: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { ulVal: v } }),
        },
    }
}

/// A `VARIANT` holding a boolean (VARIANT_TRUE is all ones, as OLE defines it).
#[expect(dead_code, reason = "kept for the properties a future encoder turns out to take as booleans")]
fn variant_bool(v: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 { vt: VT_BOOL, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { boolVal: VARIANT_BOOL(if v { -1 } else { 0 }) } }),
        },
    }
}

/// The encoder MFTs taking NV12 and producing H.264, as activation objects.
fn encoders(api: &MfApi) -> std::result::Result<Vec<IMFActivate>, String> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let flags = MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
    let (mut list, mut count) = (std::ptr::null_mut::<*mut std::ffi::c_void>(), 0u32);
    // SAFETY: the type info and the out-pointers refer to live locals.
    let hr = unsafe { (api.enum_transforms)(MFT_CATEGORY_VIDEO_ENCODER, flags.0 as u32, &input, &output, &mut list, &mut count) };
    if hr.is_err() {
        return Err(format!("MFTEnumEx (video encoders) failed ({hr:?})"));
    }
    let mut out = Vec::new();
    if !list.is_null() {
        for i in 0..count as usize {
            // SAFETY: `list` holds `count` COM pointers allocated with CoTaskMemAlloc, each null or
            // a reference to an `IMFActivate` that this takes over.
            unsafe {
                let p = *list.add(i);
                if !p.is_null() {
                    out.push(IMFActivate::from_raw(p));
                }
            }
        }
        // SAFETY: the array itself was allocated by MFTEnumEx with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(list as *const std::ffi::c_void)) };
    }
    Ok(out)
}

/// The NAL units of a byte stream, as their bytes without the start codes: either Annex B (00 00
/// 01 with an optional extra zero) or little-endian 4-byte length prefixed (the other
/// `MF_MT_MPEG_SEQUENCE_HEADER` layout). NALs with no header byte, or a zero length prefix, end
/// the scan.
fn nals_of(stream: &[u8]) -> Vec<&[u8]> {
    let mut annex_b = Vec::new();
    for i in 0..stream.len().saturating_sub(3) {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            let start = if i > 0 && stream[i - 1] == 0 { i - 1 } else { i };
            annex_b.push((start, i + 3));
        }
    }
    if !annex_b.is_empty() {
        return annex_b
            .iter()
            .enumerate()
            .map(|(k, &(_, header))| {
                let to = annex_b.get(k + 1).map_or(stream.len(), |&(next, _)| next);
                &stream[header.min(to)..to]
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= stream.len() {
        let len = u32::from_le_bytes([stream[i], stream[i + 1], stream[i + 2], stream[i + 3]]) as usize;
        i += 4;
        if len == 0 || i + len > stream.len() {
            break;
        }
        out.push(&stream[i..i + len]);
        i += len;
    }
    out
}

/// The SPS and PPS of a byte stream (Annex B or length prefixed), for the `avcC`.
fn parameter_sets(stream: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    for nal in nals_of(stream) {
        match nal.first().map(|b| b & 0x1f) {
            Some(7) if nal.len() > 4 => sps.push(nal.to_vec()),
            Some(8) if nal.len() > 2 => pps.push(nal.to_vec()),
            _ => {}
        }
    }
    (sps, pps)
}

/// Whether a byte stream holds a VCL NAL (a coded slice, H.264 types 1..=5).
fn has_vcl(stream: &[u8]) -> bool {
    nals_of(stream).iter().any(|nal| nal.first().is_some_and(|b| matches!(b & 0x1f, 1..=5)))
}

/// A byte stream's NALs as length-prefixed (avcC-style) bytes, without the parameter sets (they
/// live in the sample entry) and without AUDs. Also answers whether it holds an IDR NAL (a
/// keyframe).
fn length_prefixed(stream: &[u8], sps: &[Vec<u8>], pps: &[Vec<u8>]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(stream.len());
    let mut idr = false;
    for nal in nals_of(stream) {
        let t = nal.first().map_or(0, |b| b & 0x1f);
        match t {
            0 | 7 | 8 | 9 => continue,
            5 => idr = true,
            _ => {}
        }
        if sps.iter().chain(pps.iter()).any(|p| p.as_slice() == nal) {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    (out, idr)
}

/// What settings the MFT cannot take, as `Err(reason)`.
fn unsupported(s: &ExportSettings) -> std::result::Result<(), String> {
    if s.signal.is_hdr() {
        return Err("HDR (Main 10) stays with the software encoder".into());
    }
    if s.h264_profile == H264Profile::High10 {
        return Err("High 10 stays with the software encoder".into());
    }
    if s.h264_intra_only {
        return Err("all-intra H.264 stays with the software encoder".into());
    }
    if !matches!(s.h264_pass, H264Pass::Single) {
        return Err("two-pass encoding is not supported".into());
    }
    if s.format.is_mxf() {
        return Err("MXF wants in-band parameter sets and AUDs".into());
    }
    Ok(())
}

/// The system's H.264 encoder MFT, driven one NV12 picture at a time.
pub struct MfH264Encoder {
    transform: IMFTransform,
    api: &'static MfApi,
    w: u32,
    h: u32,
    rate: FrameRate,
    signal: filmcraft_export::ColorSignal,
    /// The output sample (one reusable buffer), sized from the output stream info.
    output: windows::Win32::Media::MediaFoundation::IMFSample,
    /// The planar conversion scratch and the NV12 picture, reused per frame.
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    nv12: Vec<u8>,
    /// The parameter sets the `avcC` is built from.
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    /// Non-VCL bytes (parameter sets, SEI) held for the next coded picture: an encoder that emits
    /// them on their own must not create packets of their own.
    pending: Vec<u8>,
    label: String,
}

// SAFETY: the encoder MFT is a free-threaded COM object used from the export's encoder thread,
// one at a time through `&mut self`.
unsafe impl Send for MfH264Encoder {}

impl MfH264Encoder {
    /// Create the encoder MFT for `w` x `h` pictures at `rate`. `Err` when no encoder MFT takes
    /// the configuration (the export then falls back to the software encoder).
    pub fn new(w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> std::result::Result<MfH264Encoder, String> {
        ensure_com()?;
        let api = api()?;
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return Err(format!("{w}x{h} is beyond the encoder MFT's picture sizes"));
        }
        if rate.num <= 0 || rate.den <= 0 || rate.num > u32::MAX as i64 || rate.den > u32::MAX as i64 {
            return Err("frame rate is not one the encoder MFT takes".into());
        }
        let mut reasons = Vec::new();
        for a in encoders(api)? {
            if std::env::var_os("FILMCRAFT_EXPORT_TIMING").is_some() {
                eprintln!("[mfenc] trying MFT: {}", friendly_name(&a));
            }
            match Self::configure(api, &a, w, h, rate, s) {
                Ok(e) => return Ok(e),
                Err(e) => reasons.push(e),
            }
        }
        Err(if reasons.is_empty() { "no H.264 encoder MFT on this system".into() } else { reasons.join("; ") })
    }

    fn configure(api: &'static MfApi, activate: &IMFActivate, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> std::result::Result<MfH264Encoder, String> {
        // SAFETY: plain COM calls on live interfaces throughout.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject().map_err(|e| format!("the encoder MFT cannot be created: {e}"))?;
            let attrs = transform.GetAttributes().map_err(|e| format!("the encoder MFT has no attributes: {e}"))?;
            if attrs.GetUINT32(&windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                return Err("asynchronous encoder MFTs are not supported".into());
            }
            let diag = std::env::var_os("FILMCRAFT_EXPORT_TIMING").is_some();
            let kbps = s.bitrate_kbps.max(100);
            let fps = (rate.num as f64 / rate.den as f64).max(0.001);
            // This machine's Microsoft H.264 Encoder MFT accepts the codec-API bitrate properties
            // (CBR, peak VBR, unconstrained VBR) and MF_MT_AVG_BITRATE, but ignores their values:
            // CBR always lands near 10 Mbps and the VBR modes near 3 Mbps no matter the target.
            // Only AVEncCommonQuality is honoured, monotonically. Translate the target bitrate into
            // a quality level (1920x1080@25 at the default 20 Mbps -> quality 100 -> ~20 Mbps out).
            let quality = match s.bitrate_mode {
                BitrateMode::Crf => {
                    let crf = if s.crf.is_finite() { s.crf } else { DEFAULT_CRF };
                    ((51.0 - crf) / 51.0 * 100.0).round().clamp(1.0, 100.0) as u32
                }
                _ => {
                    let bpp = (f64::from(kbps) * 1000.0) / (f64::from(w) * f64::from(h) * fps);
                    (100.0 + 25.0 * (bpp / 0.386).ln()).round().clamp(1.0, 100.0) as u32
                }
            };
            let keyint = s.keyframe_distance.filter(|k| *k > 0).unwrap_or_else(|| (fps * 2.0).round().max(1.0) as u32);
            // Applied twice: the rate control mode must be known before the media types are set,
            // and setting the types resets the codec API numbers to the encoder's defaults.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            let apply_codec_api = |codec: &Option<ICodecAPI>| {
                let Some(codec) = codec else {
                    if diag {
                        eprintln!("[mfenc] the encoder MFT does not expose ICodecAPI");
                    }
                    return;
                };
                let set = |api: &windows::core::GUID, v: u32, what: &str| {
                    // SAFETY: plain COM call on a live interface; the variant is valid for the call.
                    let r = unsafe { codec.SetValue(api, &variant_u32(v)) };
                    if diag {
                        eprintln!("[mfenc] set {what}={v}: {}", match &r { Ok(()) => "ok".into(), Err(e) => e.to_string() });
                    }
                    let _ = r;
                };
                set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_Quality.0 as u32, "rateControlMode");
                set(&CODECAPI_AVEncCommonQuality, quality, "quality");
                set(&CODECAPI_AVEncMPVGOPSize, keyint.min(1024), "gopSize");
                set(&CODECAPI_AVEncNumWorkerThreads, rayon::current_num_threads().clamp(1, 16) as u32, "workerThreads");
            };
            apply_codec_api(&codec_api);

            // Output first (as ffmpeg's mfenc does; the encoder needs its target before its
            // source): H.264 byte stream (Annex B). The MFT fills in the sequence header. Built
            // from scratch (ffmpeg's way); the enumerated types are the fallback.
            let mut output = None;
            let mut last_why = String::new();
            for with_details in [false, true] {
                let t: IMFMediaType = api.media_type()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
                if with_details {
                    t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h)).map_err(|e| e.to_string())?;
                    t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(rate.num as u32) << 32) | u64::from(rate.den as u32)).map_err(|e| e.to_string())?;
                    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
                }
                if transform.SetOutputType(0, &t, 0).is_ok() {
                    output = Some(t);
                    if diag {
                        eprintln!("[mfenc] output type: from scratch (details: {with_details})");
                    }
                    break;
                }
                last_why = format!("no plain H.264 output type (details: {with_details})");
            }
            if output.is_none() {
                for i in 0..64u32 {
                    let t = match transform.GetOutputAvailableType(0, i) {
                        Ok(t) if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_H264) => t,
                        Ok(_) => continue,
                        Err(_) => break,
                    };
                    if transform.SetOutputType(0, &t, 0).is_ok() {
                        output = Some(t);
                        if diag {
                            eprintln!("[mfenc] output type: enumerated #{i}");
                        }
                        break;
                    }
                    last_why = "no enumerated H.264 output type was accepted".into();
                }
            }
            let Some(output) = output else {
                return Err(format!("the encoder MFT cannot output H.264: {last_why}"));
            };

            // Input: NV12, the picture size, the frame rate, progressive, an aspect ratio.
            let input: IMFMediaType = api.media_type()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h)).map_err(|e| e.to_string())?;
            input.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(rate.num as u32) << 32) | u64::from(rate.den as u32)).map_err(|e| e.to_string())?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
            let (pan, pad) = s.pixel_aspect.map_or((1u32, 1u32), |(n, d)| (n.clamp(1, 65535), d.clamp(1, 65535)));
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (u64::from(pan) << 32) | u64::from(pad)).map_err(|e| e.to_string())?;
            transform.SetInputType(0, &input, 0).map_err(|e| format!("the encoder MFT does not take NV12 {w}x{h}: {e}"))?;


            let info = transform.GetOutputStreamInfo(0).map_err(|e| format!("the encoder MFT has no output stream info: {e}"))?;
            if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0 {
                return Err("the encoder MFT provides its own samples (not supported here)".into());
            }
            let size = info.cbSize.max((u64::from(w) * u64::from(h) * 2).min(u32::MAX as u64) as u32);
            let output_sample = api.sample_of_size(size)?;
            // the types reset the codec API numbers: apply them again before streaming
            apply_codec_api(&codec_api);
            if diag {
                if let Some(codec) = &codec_api {
                    // SAFETY: plain COM call on a live interface; the variant is valid for the call.
                    match unsafe { codec.GetValue(&CODECAPI_AVEncCommonQuality) } {
                        Ok(v) => eprintln!("[mfenc] codec API quality reads back {}", unsafe { v.Anonymous.Anonymous.Anonymous.ulVal }),
                        Err(e) => eprintln!("[mfenc] codec API quality readback failed: {e}"),
                    }
                }
            }
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| e.to_string())?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| e.to_string())?;

            // The parameter sets for the `avcC`: from the sequence header the MFT wrote into its
            // output type, falling back to the stream's first packets later.
            let (mut sps, mut pps) = (Vec::new(), Vec::new());
            if let Ok(blob_len) = output.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                let blob_len = blob_len as usize;
                if blob_len > 0 {
                    let mut blob = vec![0u8; blob_len];
                    if output.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None).is_ok() {
                        (sps, pps) = parameter_sets(&blob[..blob_len]);
                    }
                }
            }
            Ok(MfH264Encoder {
                transform,
                api,
                w,
                h,
                rate,
                signal: s.signal,
                output: output_sample,
                y: Vec::new(),
                u: Vec::new(),
                v: Vec::new(),
                nv12: Vec::new(),
                sps,
                pps,
                pending: Vec::new(),
                label: friendly_name(activate),
            })
        }
    }

    /// Feed one NV12 picture and take everything the encoder gives back (Annex B byte streams).
    fn encode_picture(&mut self, rgba: &[u8]) -> std::result::Result<Vec<Vec<u8>>, String> {
        self.to_nv12(rgba);
        let sample = self.api.sample_of(&self.nv12, 0)?;
        // The encoder MFT requires an input sample with a duration (0xC00D36C9 otherwise).
        // SAFETY: plain COM calls on live interfaces.
        unsafe {
            sample.SetSampleDuration(self.rate.den as i64).map_err(|e| format!("{}: cannot stamp the input duration: {e}", self.label))?;
        }
        // SAFETY: plain COM calls on live interfaces; each output descriptor below holds one
        // allocated sample and its references are taken once.
        unsafe {
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                // already holding enough input: the poll loop below still runs
                Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                Err(e) => return Err(format!("{}: ProcessInput failed: {e}", self.label)),
            }
        }
        let mut out = Vec::new();
        loop {
            match self.take_output() {
                Ok(Some(bytes)) if bytes.is_empty() => continue, // an empty buffer: poll again
                Ok(Some(bytes)) => out.push(bytes),
                Ok(None) => break, // no more output: the next frame can be fed
                Err(e) => return Err(e),
            }
            if out.len() >= 64 {
                // a misbehaving MFT cannot make one encode call loop forever
                break;
            }
        }
        Ok(out)
    }

    /// One `ProcessOutput`, copying the output sample's bytes. `Ok(None)`: nothing out yet.
    fn take_output(&mut self) -> std::result::Result<Option<Vec<u8>>, String> {
        // SAFETY: one output buffer descriptor holding a live allocated sample; its references
        // are taken once below.
        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(Some(self.output.clone())),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = unsafe { self.transform.ProcessOutput(0, &mut out_buf, &mut status) };
        // SAFETY: the descriptor's fields were initialised above; dropping them releases the
        // references the MFT handed over.
        let (taken, _events) = unsafe { (std::mem::ManuallyDrop::take(&mut out_buf[0].pSample), std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents)) };
        drop(taken);
        match r {
            Ok(()) => Ok(Some(Mft::sample_bytes(&self.output)?)),
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(None),
            Err(e) => Err(format!("{}: ProcessOutput failed: {e}", self.label)),
        }
    }

    /// RGBA8 into the NV12 picture buffer (BT.709 limited range, 2x2 chroma average), through the
    /// export crate's tested planar conversion and one interleave pass.
    fn to_nv12(&mut self, rgba: &[u8]) {
        let (w, h) = (self.w as usize, self.h as usize);
        rgba_to_yuv420_8(rgba, w, h, &mut self.y, &mut self.u, &mut self.v);
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        self.nv12.clear();
        self.nv12.reserve(w * h + cw * ch * 2);
        self.nv12.extend_from_slice(&self.y[..w * h]);
        for cy in 0..ch {
            let urow = &self.u[cy * cw..cy * cw + cw];
            let vrow = &self.v[cy * cw..cy * cw + cw];
            for cx in 0..cw {
                self.nv12.push(urow[cx]);
                self.nv12.push(vrow[cx]);
            }
        }
    }

    /// One Annex B byte stream into ordered packets, learning the parameter sets if the output
    /// type did not carry them.
    fn packet_of(&mut self, bytes: Vec<u8>) -> Option<EncodedPacket> {
        let (sps, pps) = parameter_sets(&bytes);
        if !sps.is_empty() {
            self.sps = sps;
        }
        if !pps.is_empty() {
            self.pps = pps;
        }
        if !has_vcl(&bytes) {
            // parameter sets and SEI alone: hold them for the next coded picture
            self.pending.extend_from_slice(&bytes);
            return None;
        }
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(&bytes);
        let (prefixed, key) = length_prefixed(&data, &self.sps, &self.pps);
        (!prefixed.is_empty()).then(|| EncodedPacket { data: prefixed, key, duration: self.rate.den as u32, composition_offset: 0 })
    }
}

impl VideoEncoder for MfH264Encoder {
    fn sample_entry(&self) -> SampleEntry {
        let mut e = SampleEntry::avc(AvcConfig::new(self.sps.clone(), self.pps.clone(), 4), self.w as u16, self.h as u16);
        self.signal.apply_to(&mut e, false);
        e
    }

    fn timescale(&self) -> u32 {
        u32::try_from(self.rate.num).unwrap_or(u32::MAX)
    }

    fn encode(&mut self, f: &EncoderFrame) -> filmcraft_export::Result<Vec<EncodedPacket>> {
        if f.hdr.is_some() {
            return Err(ExportError::Encode("the H.264 encoder MFT does not take HDR frames".into()));
        }
        let mut packets = Vec::new();
        for au in self.encode_picture(f.rgba).map_err(ExportError::Encode)? {
            if let Some(p) = self.packet_of(au) {
                packets.push(p);
            }
        }
        Ok(packets)
    }

    fn flush(&mut self) -> filmcraft_export::Result<Vec<EncodedPacket>> {
        // SAFETY: plain COM call on a live interface.
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| ExportError::Encode(format!("{}: drain failed: {e}", self.label)))?;
        let mut packets = Vec::new();
        while let Some(bytes) = self.take_output().map_err(ExportError::Encode)? {
            if let Some(p) = self.packet_of(bytes) {
                packets.push(p);
            }
        }
        Ok(packets)
    }

    fn hardware(&self) -> Option<&'static str> {
        Some("Media Foundation")
    }
}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        // SAFETY: plain COM call on a live interface; the MFT is dropped right after.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    // SAFETY: a plain COM call; the allocated string is freed here after copying.
    unsafe {
        let mut s = PWSTR::null();
        let mut len = 0u32;
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut s, &mut len).is_ok() {
            let name = s.to_string().unwrap_or_default();
            CoTaskMemFree(Some(s.0 as *const std::ffi::c_void));
            name
        } else {
            "H.264 encoder MFT".into()
        }
    }
}

/// The Export encoder factory: H.264, Hardware encoding Auto, SDR 8-bit. Declines (so the software
/// encoder runs) when the settings ask for something the MFT cannot do, with the reason recorded
/// the way NVENC's is.
pub fn factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<filmcraft_export::Result<Box<dyn VideoEncoder>>> {
    if s.hardware_encoding != HardwareEncoding::Auto || format != Format::H264 {
        return None;
    }
    if let Err(why) = unsupported(s) {
        note_hw_encode_declined_by("Media Foundation H.264", &why);
        return None;
    }
    match MfH264Encoder::new(w, h, rate, s) {
        Ok(enc) => {
            note_hw_encode_session();
            Some(Ok(Box::new(enc) as Box<dyn VideoEncoder>))
        }
        Err(why) => {
            note_hw_encode_declined_by("Media Foundation H.264", &why);
            None
        }
    }
}
