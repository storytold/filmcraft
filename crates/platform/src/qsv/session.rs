//! Intel Quick Sync Video encoding session using Media Foundation encoder transforms.
//!
//! FFI module: safe wrapper around `IMFTransform` encoder sessions.

#![allow(unsafe_code)]

#[cfg(target_os = "windows")]
use std::collections::VecDeque;
#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::mem::ManuallyDrop;
#[cfg(target_os = "windows")]
use std::sync::Arc;

#[cfg(target_os = "windows")]
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, ICodecAPI,
    IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MEError,
    METransformDrainComplete, METransformHaveOutput, METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MFMediaType_Video, MFNominalRange_16_235,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFVideoFormat_AV1, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoInterlace_Progressive, MFVideoPrimaries_BT470_2_SysBG, MFVideoPrimaries_BT470_2_SysM,
    MFVideoPrimaries_BT709, MFVideoPrimaries_BT2020, MFVideoPrimaries_DCI_P3, MFVideoPrimaries_EBU3213, MFVideoPrimaries_SMPTE170M, MFVideoPrimaries_SMPTE240M,
    MFVideoPrimaries_XYZ, MFVideoTransFunc_10, MFVideoTransFunc_22, MFVideoTransFunc_28, MFVideoTransFunc_240M, MFVideoTransFunc_709, MFVideoTransFunc_2020,
    MFVideoTransFunc_2084, MFVideoTransFunc_HLG, MFVideoTransFunc_Log_100, MFVideoTransFunc_Log_316, MFVideoTransFunc_sRGB, MFVideoTransferMatrix_BT601,
    MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10, MFVideoTransferMatrix_SMPTE240M, eAVEncAV1VProfile_Main_420_8, eAVEncAV1VProfile_Main_420_10,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_High, eAVEncH264VProfile_Main,
    eAVEncH265VProfile_Main_420_8, eAVEncH265VProfile_Main_420_10,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::CoTaskMemFree;
#[cfg(target_os = "windows")]
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI4};
#[cfg(target_os = "windows")]
use windows::core::{GUID, HRESULT, Interface};

use filmcraft_export::ColorSignal;
use filmcraft_time::FrameRate;

#[cfg(any(target_os = "windows", test))]
use super::device::INTEL_VENDOR_ID;
#[cfg(target_os = "windows")]
use super::device::IntelGpu;
#[cfg(target_os = "windows")]
use crate::media_foundation::gpu::ensure_com;
#[cfg(target_os = "windows")]
use crate::media_foundation::mft::{MfApi, api};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    #[cfg(target_os = "windows")]
    pub(crate) fn subtype(self) -> GUID {
        match self {
            Self::H264 => MFVideoFormat_H264,
            Self::Hevc => MFVideoFormat_HEVC,
            Self::Av1 => MFVideoFormat_AV1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    H264Baseline,
    H264Main,
    H264High,
    HevcMain,
    HevcMain10,
    Av1Main,
    Av1Main10,
}

impl Profile {
    #[cfg(target_os = "windows")]
    fn mf_profile(self) -> u32 {
        match self {
            Self::H264Baseline => eAVEncH264VProfile_Base.0 as u32,
            Self::H264Main => eAVEncH264VProfile_Main.0 as u32,
            Self::H264High => eAVEncH264VProfile_High.0 as u32,
            Self::HevcMain => eAVEncH265VProfile_Main_420_8.0 as u32,
            Self::HevcMain10 => eAVEncH265VProfile_Main_420_10.0 as u32,
            Self::Av1Main => eAVEncAV1VProfile_Main_420_8.0 as u32,
            Self::Av1Main10 => eAVEncAV1VProfile_Main_420_10.0 as u32,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub codec: Codec,
    pub profile: Profile,
    pub size: (u32, u32),
    pub rate: FrameRate,
    pub bitrate_kbps: u32,
    /// Peak bitrate of the stream (at least `bitrate_kbps`).
    pub max_bitrate_kbps: u32,
    /// Constant bitrate rate control instead of peak-constrained VBR.
    pub cbr: bool,
    pub keyint: u32,
    pub ten_bit: bool,
    /// The colour the stream says it is (BT.709 SDR, or BT.2020 with PQ / HLG for Main 10).
    pub signal: ColorSignal,
    /// The H.264 level code (`level × 10`, e.g. 41 for level 4.1), when the export asked for one.
    pub level: Option<u8>,
}

/// An encoded video packet.
#[derive(Clone, Debug)]
pub struct Packet {
    pub data: Vec<u8>,
    pub key: bool,
    /// Presentation and decode positions in frames.
    pub pts: i64,
    pub dts: i64,
}

#[cfg(any(target_os = "windows", test))]
const MF_TICKS_PER_SECOND: i128 = 10_000_000;

#[cfg(any(target_os = "windows", test))]
fn rescale_time(value: i64, numerator: i128, denominator: i128) -> Option<i64> {
    if numerator <= 0 || denominator <= 0 {
        return None;
    }
    let scaled = i128::from(value).checked_mul(numerator)?;
    let rounded = scaled.checked_add(scaled.signum() * (denominator / 2))? / denominator;
    i64::try_from(rounded).ok()
}

#[cfg(any(target_os = "windows", test))]
fn sample_timing(frame: i64, rate: FrameRate) -> Option<(i64, i64)> {
    let ticks_per_second = MF_TICKS_PER_SECOND * i128::from(rate.den);
    let time = rescale_time(frame, ticks_per_second, i128::from(rate.num))?;
    let end = rescale_time(frame.checked_add(1)?, ticks_per_second, i128::from(rate.num))?;
    let duration = end.checked_sub(time)?;
    (duration > 0).then_some((time, duration))
}

#[cfg(any(target_os = "windows", test))]
fn sample_frame(time: i64, rate: FrameRate) -> Option<i64> {
    rescale_time(time, i128::from(rate.num), MF_TICKS_PER_SECOND * i128::from(rate.den))
}

/// Whether HEVC Main 10 encoding on this Intel device id has been seen to fault the driver
/// (`STATUS_ACCESS_VIOLATION` on the first P010 picture, UHD 620 0x5917): the Skylake and
/// Kaby Lake ranges, plus the other Gen9.5 families on the same media engine and driver branch
/// (Coffee Lake and Whiskey Lake `0x3e..`, Amber Lake `0x87..`, Comet Lake `0x9b..`).
/// Ice Lake and later (Gen11+) are not guarded.
#[cfg(any(target_os = "windows", test))]
fn hevc_main10_crash_guard(device_id: u32) -> bool {
    matches!(device_id, 0x1900..=0x193F | 0x5900..=0x593F) || matches!(device_id >> 8, 0x3E | 0x87 | 0x9B)
}

/// Pair an output sample with the input it came from: the oldest queued input, whose decode
/// position is the output's own. An output with nothing queued (the encoder produced more
/// samples than it was given pictures) falls back to the count of samples already pulled
/// instead of a silent `(0, 0)` that repeats the first packet's timestamps.
#[cfg(any(target_os = "windows", test))]
fn pair_output(pending: &mut std::collections::VecDeque<(i64, i64)>, pulled: i64) -> ((i64, i64), bool) {
    match pending.pop_front() {
        Some(pair) => (pair, false),
        None => ((pulled, pulled), true),
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsyncEvent {
    NeedInput,
    HaveOutput,
    DrainComplete,
    Other,
}

/// The Media Foundation event types the encoder loop acts on.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MfEventKind {
    NeedInput,
    HaveOutput,
    DrainComplete,
    Error,
    Other,
}

/// The encoder-loop meaning of an event. A `MEError` is only an error when its status is a
/// failure: the MFT may post it with `S_OK` as a notification.
#[cfg(any(target_os = "windows", test))]
fn classify_event(kind: MfEventKind, status: i32) -> std::result::Result<AsyncEvent, i32> {
    match kind {
        MfEventKind::NeedInput => Ok(AsyncEvent::NeedInput),
        MfEventKind::HaveOutput => Ok(AsyncEvent::HaveOutput),
        MfEventKind::DrainComplete => Ok(AsyncEvent::DrainComplete),
        MfEventKind::Error if status < 0 => Err(status),
        MfEventKind::Error | MfEventKind::Other => Ok(AsyncEvent::Other),
    }
}

/// The [`MfEventKind`] of an `IMFMediaEvent::GetType` value.
#[cfg(target_os = "windows")]
fn mf_event_kind(kind: u32) -> MfEventKind {
    if kind == METransformNeedInput.0 as u32 {
        MfEventKind::NeedInput
    } else if kind == METransformHaveOutput.0 as u32 {
        MfEventKind::HaveOutput
    } else if kind == METransformDrainComplete.0 as u32 {
        MfEventKind::DrainComplete
    } else if kind == MEError.0 as u32 {
        MfEventKind::Error
    } else {
        MfEventKind::Other
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, Default)]
struct AsyncInputCredits {
    credits: usize,
}

#[cfg(any(target_os = "windows", test))]
impl AsyncInputCredits {
    fn submit_with(
        &mut self,
        deadline: std::time::Instant,
        mut next_event: impl FnMut(bool) -> Result<Option<AsyncEvent>, String>,
        mut process_input: impl FnMut() -> Result<(), String>,
        mut pull_output: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        const MAX_EVENTS_PER_INPUT: usize = 4096;
        if let Some(remaining) = self.credits.checked_sub(1) {
            self.credits = remaining;
            process_input()?;
        } else {
            // Poll without blocking as in `flush_with`: a GetEvent that waits would hang the
            // export on an encoder that neither needs input nor reports an error.
            let mut events = 0usize;
            loop {
                if std::time::Instant::now() >= deadline {
                    return Err("Intel async encoder did not signal METransformNeedInput before the submit deadline".into());
                }
                match next_event(false)? {
                    Some(AsyncEvent::HaveOutput) => {
                        events += 1;
                        pull_output()?;
                    }
                    Some(AsyncEvent::NeedInput) => {
                        process_input()?;
                        break;
                    }
                    Some(AsyncEvent::DrainComplete | AsyncEvent::Other) => events += 1,
                    None => std::thread::sleep(std::time::Duration::from_millis(1)),
                }
                if events > MAX_EVENTS_PER_INPUT {
                    return Err("Intel async encoder did not signal METransformNeedInput within event bound".into());
                }
            }
        }
        self.drain_no_wait_with(next_event, pull_output)
    }

    fn drain_no_wait_with(
        &mut self,
        mut next_event: impl FnMut(bool) -> Result<Option<AsyncEvent>, String>,
        mut pull_output: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        const MAX_DRAIN_EVENTS: usize = 4096;
        for _ in 0..MAX_DRAIN_EVENTS {
            let Some(ev) = next_event(false)? else { break };
            match ev {
                AsyncEvent::HaveOutput => pull_output()?,
                AsyncEvent::NeedInput => {
                    self.credits = self.credits.saturating_add(1);
                }
                AsyncEvent::DrainComplete | AsyncEvent::Other => {}
            }
        }
        Ok(())
    }

    fn flush_with(
        &mut self,
        deadline: std::time::Instant,
        mut next_event: impl FnMut(bool) -> Result<Option<AsyncEvent>, String>,
        mut pull_output: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.credits = 0;
        loop {
            if std::time::Instant::now() >= deadline {
                return Err("Intel async encoder did not signal METransformDrainComplete before the flush deadline".into());
            }
            // Never block in GetEvent: an MFT that stops posting events would hang the export.
            match next_event(false)? {
                Some(AsyncEvent::HaveOutput) => pull_output()?,
                Some(AsyncEvent::DrainComplete) => return Ok(()),
                Some(AsyncEvent::NeedInput | AsyncEvent::Other) => {}
                // No event right now: the encoder is still draining its queue.
                None => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub struct QsvSession {
    _gpu: Arc<IntelGpu>,
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    async_state: AsyncInputCredits,
    provides_samples: bool,
    sequence_header: Vec<u8>,
    config: Config,
    out_buf_size: u32,
    /// The output sample handed to `ProcessOutput`, kept for the next call when the MFT returned
    /// it unchanged: its buffer is the large allocation (up to 64 MiB per frame size).
    out_sample: Option<IMFSample>,
    emitted: i64,
    /// Output samples pulled so far, empty ones included: an output with no queued input
    /// takes its timestamps from this count (see `pair_output`).
    pulled: i64,
    pending: VecDeque<(i64, i64)>, // (pts, dts)
}

#[cfg(target_os = "windows")]
// SAFETY: the session is used by one thread at a time: `encode_nv12`, `encode_p010`,
// `flush` and `Drop` take `&mut self`, there is no `Sync` impl, and the only public
// `&self` method, `sequence_header`, touches only the plain `Vec<u8>`. The COM fields are
// smart pointers to free-threaded Media Foundation objects (the `IMFTransform`, its
// `IMFMediaEventGenerator` cast for an async MFT, and the reused `IMFSample`), and no
// apartment or thread affinity is set on the transform by this code; `_gpu` is an
// `Arc<IntelGpu>`, whose device is verified multithread-protected at creation (see
// `device.rs`). Every other field is plain data.
unsafe impl Send for QsvSession {}

#[cfg(target_os = "windows")]
fn unlock_async(transform: &IMFTransform) -> Result<Option<IMFMediaEventGenerator>, String> {
    // SAFETY: COM calls on live transform attributes and cast to IMFMediaEventGenerator when async.
    unsafe {
        let attrs = transform.GetAttributes().map_err(|e| format!("failed to read Intel encoder MFT attributes: {e}"))?;
        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
            return Ok(None);
        }
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| format!("failed to unlock async Intel encoder MFT: {e}"))?;
        let events: IMFMediaEventGenerator = transform.cast().map_err(|e| format!("async Intel encoder MFT lacks IMFMediaEventGenerator: {e}"))?;
        Ok(Some(events))
    }
}

#[cfg(target_os = "windows")]
fn read_sequence_header(media_type: &IMFMediaType) -> Vec<u8> {
    const MAX_SEQ_HEADER_BYTES: usize = 64 * 1024;
    // SAFETY: plain COM calls reading bounded blob from live IMFMediaType.
    unsafe {
        let len = match media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            Ok(len) => len as usize,
            Err(e) => {
                // Most output types carry no sequence header blob; say so at debug so a
                // missing header is diagnosable, while the first packet remains the fallback.
                log::debug!("Intel encoder output type has no sequence header ({e})");
                return Vec::new();
            }
        };
        if len == 0 {
            return Vec::new();
        }
        if len > MAX_SEQ_HEADER_BYTES {
            log::debug!("Intel encoder sequence header is {len} bytes, over the {MAX_SEQ_HEADER_BYTES}-byte limit; ignoring it");
            return Vec::new();
        }
        let mut buf = vec![0u8; len];
        let mut written = 0u32;
        match media_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, Some(&mut written)) {
            Ok(()) => {
                buf.truncate((written as usize).min(len));
                buf
            }
            Err(e) => {
                log::debug!("Intel encoder sequence header could not be read ({e}); ignoring it");
                Vec::new()
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl QsvSession {
    /// Create a new hardware encoding session on the Intel GPU.
    pub fn new(config: Config) -> Result<Self, String> {
        ensure_com()?;
        let gpu = IntelGpu::shared()?;
        // Guard against driver access violations during P010 (HEVC Main 10) encode on the
        // pre-Ice Lake GPUs whose HEVC 10-bit encode drivers are known to fault.
        if hevc_main10_crash_guard(gpu.info.device_id) && config.codec == Codec::Hevc && config.ten_bit {
            return Err(format!("Intel GPU (0x{:04x}) HEVC Main 10 is disabled because older drivers can crash during encoding", gpu.info.device_id));
        }
        let mf_api = api()?;

        let activate = find_encoder_activate(mf_api, config.codec.subtype())?
            .ok_or_else(|| format!("no hardware {} encoder MFT found for Intel GPU", config.codec.name()))?;

        // SAFETY: plain COM call on activation object.
        let transform: IMFTransform = unsafe { activate.ActivateObject() }.map_err(|e| format!("cannot activate Intel encoder MFT: {e}"))?;
        let events = unlock_async(&transform)?;

        // Check Direct3D 11 support
        // SAFETY: plain COM call to inspect transform attributes.
        unsafe {
            if let Ok(attrs) = transform.GetAttributes()
                && attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0
            {
                log::warn!("Intel encoder MFT does not declare MF_SA_D3D11_AWARE; proceeding with hardware context");
            }
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager_param())
                .map_err(|e| format!("Intel encoder refused the Direct3D device manager: {e}"))?;
        }

        let mut session = Self {
            _gpu: gpu,
            transform,
            events,
            async_state: AsyncInputCredits::default(),
            provides_samples: false,
            sequence_header: Vec::new(),
            config: config.clone(),
            out_buf_size: 2 * 1024 * 1024,
            out_sample: None,
            emitted: 0,
            pulled: 0,
            pending: VecDeque::new(),
        };

        session.configure_media_types(mf_api)?;

        let (w, h) = config.size;
        let bytes_per_pixel = if config.ten_bit { 3u64 } else { 2u64 };
        let frame_bound = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(bytes_per_pixel).clamp(2 * 1024 * 1024, 64 * 1024 * 1024);
        // SAFETY: plain COM call to inspect output stream buffer requirements after media types are set.
        if let Ok(info) = unsafe { session.transform.GetOutputStreamInfo(0) } {
            let flags = info.dwFlags;
            session.provides_samples = (flags & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)) != 0;
            session.out_buf_size = info.cbSize.max(u32::try_from(frame_bound).unwrap_or(u32::MAX));
        } else {
            session.out_buf_size = u32::try_from(frame_bound).unwrap_or(u32::MAX);
        }

        // SAFETY: streaming messages on a live transform.
        unsafe {
            session.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| format!("cannot start Intel encoder streaming: {e}"))?;
            session.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| format!("cannot start Intel encoder stream: {e}"))?;
        }

        Ok(session)
    }

    /// Set one `ICodecAPI` value of the encoder, `what` naming it in the error.
    fn set_codec_u32(&self, codec_api: &ICodecAPI, name: &GUID, value: u32, what: &str) -> Result<(), String> {
        let variant = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_UI4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { ulVal: value },
                }),
            },
        };
        // SAFETY: ICodecAPI::SetValue receives a stack VT_UI4 VARIANT containing a u32, and `name`
        // is one of the codec API GUIDs the encoder defines.
        unsafe { codec_api.SetValue(name, &variant) }.map_err(|e| format!("Intel encoder declined the {what} {value}: {e}"))
    }

    fn configure_gop_size(&self, codec_api: &ICodecAPI) -> Result<(), String> {
        self.set_codec_u32(codec_api, &CODECAPI_AVEncMPVGOPSize, self.config.keyint.max(1), "GOP size")
    }

    /// Apply the export's rate control: CBR or peak-constrained VBR and the peak bitrate. These
    /// are `ICodecAPI` values, so a request the MFT cannot honour fails the session instead of
    /// silently encoding with its defaults.
    fn configure_rate_control(&self, codec_api: &ICodecAPI) -> Result<(), String> {
        let mode = if self.config.cbr { eAVEncCommonRateControlMode_CBR } else { eAVEncCommonRateControlMode_PeakConstrainedVBR };
        self.set_codec_u32(codec_api, &CODECAPI_AVEncCommonRateControlMode, mode.0 as u32, "rate control mode")?;
        let max_bps = self.config.max_bitrate_kbps.max(self.config.bitrate_kbps).saturating_mul(1000);
        self.set_codec_u32(codec_api, &CODECAPI_AVEncCommonMaxBitRate, max_bps, "maximum bitrate")
    }

    fn configure_media_types(&mut self, mf_api: &MfApi) -> Result<(), String> {
        let (w, h) = self.config.size;
        let rate = self.config.rate;

        // 1. Output Media Type
        let out_type = make_video_type(mf_api, self.config.codec.subtype(), w, h, rate, self.config.signal)?;
        set_output_encoder_attrs(&out_type, &self.config)?;
        // SAFETY: setting the output media type on the live transform.
        unsafe {
            self.transform.SetOutputType(0, &out_type, 0).map_err(|e| format!("failed to set encoder output type: {e}"))?;
        }

        // 2. Input Media Type (NV12 for 8-bit, P010 for 10-bit)
        let in_subtype = if self.config.ten_bit { MFVideoFormat_P010 } else { MFVideoFormat_NV12 };
        let in_type = make_video_type(mf_api, in_subtype, w, h, rate, self.config.signal)?;
        // SAFETY: set input type on transform.
        unsafe {
            self.transform.SetInputType(0, &in_type, 0).map_err(|e| format!("failed to set encoder input type: {e}"))?;
        }

        let codec_api = self.transform.cast::<ICodecAPI>().map_err(|e| format!("Intel encoder has no ICodecAPI: {e}"))?;
        self.configure_gop_size(&codec_api)?;
        self.configure_rate_control(&codec_api)?;
        // Packets are muxed with no decode delay, so B-frames are turned off. Not every encoder
        // has the setting; one that reorders anyway fails the export at its first such packet.
        if let Err(why) = self.set_codec_u32(&codec_api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, "B-frame count") {
            log::warn!("{why}");
        }

        // Read codec sequence header exposed by the MFT after output/input configuration.
        // SAFETY: plain COM query on configured output type.
        let current = unsafe { self.transform.GetOutputCurrentType(0) }.unwrap_or(out_type);
        self.sequence_header = read_sequence_header(&current);

        Ok(())
    }

    /// Encode an 8-bit planar 4:2:0 frame (NV12).
    pub fn encode_nv12(&mut self, y: &[u8], u: &[u8], v: &[u8], pts: i64) -> Result<Vec<Packet>, String> {
        let (w, h) = (self.config.size.0 as usize, self.config.size.1 as usize);
        let luma_size = w.saturating_mul(h);
        let chroma_size = (w / 2).saturating_mul(h / 2);
        if y.len() < luma_size || u.len() < chroma_size || v.len() < chroma_size {
            return Err("frame buffer smaller than configured size".into());
        }

        let mut nv12 = Vec::with_capacity(luma_size.saturating_add(chroma_size * 2));
        nv12.extend_from_slice(&y[..luma_size]);
        for (&u_val, &v_val) in u.iter().take(chroma_size).zip(v.iter().take(chroma_size)) {
            nv12.push(u_val);
            nv12.push(v_val);
        }

        self.submit_sample(&nv12, pts)
    }

    /// Encode a 10-bit planar 4:2:0 frame (P010).
    pub fn encode_p010(&mut self, y: &[u16], u: &[u16], v: &[u16], pts: i64) -> Result<Vec<Packet>, String> {
        let (w, h) = (self.config.size.0 as usize, self.config.size.1 as usize);
        let luma_size = w.saturating_mul(h);
        let chroma_size = (w / 2).saturating_mul(h / 2);
        if y.len() < luma_size || u.len() < chroma_size || v.len() < chroma_size {
            return Err("10-bit frame buffer smaller than configured size".into());
        }

        let code = |c: u16| ((c & 0x3ff) << 6).to_le_bytes();
        let mut p010 = Vec::with_capacity(luma_size.saturating_mul(2).saturating_add(chroma_size.saturating_mul(4)));
        for &sample in &y[..luma_size] {
            p010.extend_from_slice(&code(sample));
        }
        for (&u_val, &v_val) in u.iter().take(chroma_size).zip(v.iter().take(chroma_size)) {
            p010.extend_from_slice(&code(u_val));
            p010.extend_from_slice(&code(v_val));
        }

        self.submit_sample(&p010, pts)
    }

    fn submit_sample(&mut self, raw_bytes: &[u8], pts: i64) -> Result<Vec<Packet>, String> {
        let mf_api = api()?;
        let (time, duration) = sample_timing(pts, self.config.rate).ok_or_else(|| "invalid Intel encoder sample timing".to_string())?;
        let sample = make_sample(mf_api, raw_bytes, time, duration)?;

        if let Some(events) = self.events.clone() {
            // Queued before the event loop: an output may arrive for this sample within it.
            self.pending.push_back((pts, self.emitted));
            self.emitted = self.emitted.saturating_add(1);
            return self.submit_async(mf_api, &events, &sample);
        }

        let mut packets = Vec::new();
        // SAFETY: ProcessInput on synchronous live transform.
        let hr = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        if let Err(e) = hr {
            if e.code() == MF_E_NOTACCEPTING {
                // Keep what the full queue already produced instead of dropping it.
                self.drain_sync(mf_api, &mut packets)?;
                // SAFETY: retry ProcessInput after draining queued outputs.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(|e| format!("Intel encoder ProcessInput failed: {e}"))?;
            } else {
                return Err(format!("Intel encoder ProcessInput failed: {e}"));
            }
        }
        self.pending.push_back((pts, self.emitted));
        self.emitted = self.emitted.saturating_add(1);

        self.drain_sync(mf_api, &mut packets)?;
        Ok(packets)
    }

    fn poll_async_event(events: &IMFMediaEventGenerator, wait: bool) -> Result<Option<AsyncEvent>, String> {
        let flags = if wait { MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0) } else { MF_EVENT_FLAG_NO_WAIT };
        // SAFETY: IMFMediaEventGenerator::GetEvent on live COM interface.
        let event = match unsafe { events.GetEvent(flags) } {
            Ok(ev) => ev,
            Err(e) if !wait && e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
            Err(e) => return Err(format!("Intel async GetEvent failed: {e}")),
        };
        // SAFETY: IMFMediaEvent::GetType on live COM interface.
        let kind = unsafe { event.GetType() }.map_err(|e| format!("Intel async event GetType failed: {e}"))?;
        let kind = mf_event_kind(kind);
        let status = if kind == MfEventKind::Error {
            // SAFETY: IMFMediaEvent::GetStatus on a live event; an MEError carries the encoder's HRESULT.
            match unsafe { event.GetStatus() } {
                Ok(status) => status.0,
                Err(e) => return Err(format!("Intel async encoder error event without a status: {e}")),
            }
        } else {
            0
        };
        let ev = classify_event(kind, status)
            .map_err(|status| format!("Intel async encoder error event: {}", windows::core::Error::from_hresult(HRESULT(status))))?;
        Ok(Some(ev))
    }

    fn submit_async(&mut self, mf_api: &MfApi, events: &IMFMediaEventGenerator, sample: &IMFSample) -> Result<Vec<Packet>, String> {
        let mut packets = Vec::new();
        let mut async_state = self.async_state;
        let transform = self.transform.clone();
        // A minute to accept one picture: the same bound the flush gives a stuck encoder.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let res = async_state.submit_with(
            deadline,
            |wait| Self::poll_async_event(events, wait),
            || {
                // SAFETY: encoder signaled METransformNeedInput for this sample (directly or via preserved credit).
                unsafe { transform.ProcessInput(0, sample, 0) }.map_err(|e| format!("Intel async ProcessInput failed: {e}"))
            },
            || self.pull_one_output(mf_api, &mut packets).map(|_| ()),
        );
        self.async_state = async_state;
        res?;
        Ok(packets)
    }

    /// Flush remaining buffered packets at stream end.
    pub fn flush(&mut self) -> Result<Vec<Packet>, String> {
        let mf_api = api()?;
        // SAFETY: ProcessMessage drain on a live transform.
        unsafe {
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| format!("cannot drain the Intel encoder: {e}"))?;
        }
        let mut packets = Vec::new();
        if let Some(events) = self.events.clone() {
            // A drain of a few buffered pictures is quick; a minute means the MFT is stuck.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut async_state = self.async_state;
            let res = async_state.flush_with(deadline, |_| Self::poll_async_event(&events, false), || self.pull_one_output(mf_api, &mut packets).map(|_| ()));
            self.async_state = async_state;
            res?;
            return Ok(packets);
        }
        self.drain_sync(mf_api, &mut packets)?;
        Ok(packets)
    }

    fn drain_sync(&mut self, mf_api: &MfApi, packets: &mut Vec<Packet>) -> Result<(), String> {
        const MAX_OUTPUTS: usize = 4096;
        for _ in 0..MAX_OUTPUTS {
            if !self.pull_one_output(mf_api, packets)? {
                break;
            }
        }
        Ok(())
    }

    fn pull_one_output(&mut self, mf_api: &MfApi, packets: &mut Vec<Packet>) -> Result<bool, String> {
        for _ in 0..8 {
            // Reuse the sample (and so its large buffer) of the previous call when the MFT
            // returned it: allocating a frame-sized buffer per output is the expensive part.
            let p_sample = if self.provides_samples {
                ManuallyDrop::new(None)
            } else {
                let sample = match self.out_sample.take() {
                    Some(sample) => sample,
                    None => {
                        let empty_buffer = make_empty_buffer(mf_api, self.out_buf_size)?;
                        make_sample_with_buffer(mf_api, &empty_buffer)?
                    }
                };
                ManuallyDrop::new(Some(sample))
            };
            let submitted = p_sample.as_ref().map(|sample| sample.as_raw());
            let mut out_buffer = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: p_sample, dwStatus: 0, pEvents: ManuallyDrop::new(None) };

            let mut status = 0u32;
            // SAFETY: single output descriptor with owned sample (if caller allocates) and live status pointer.
            let hr = unsafe { self.transform.ProcessOutput(0, std::slice::from_mut(&mut out_buffer), &mut status) };
            // SAFETY: fields were initialized above and are extracted once so COM references always drop.
            let (out_sample, _out_events) = unsafe { (ManuallyDrop::take(&mut out_buffer.pSample), ManuallyDrop::take(&mut out_buffer.pEvents)) };
            // The MFT may write into our sample (the common case) or substitute its own; only ours
            // can be handed back next time, otherwise the next call allocates a fresh one.
            if let Some(sample) = &out_sample
                && Some(sample.as_raw()) == submitted
            {
                self.out_sample = Some(sample.clone());
            }

            match hr {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.renegotiate_output()?;
                    // An async MFT answers a ProcessOutput without a pending HaveOutput event
                    // with E_UNEXPECTED, and this call consumed the event. The Intel encoder
                    // posts a new one once the output type is set (seen on UHD 620 and
                    // UHD 750), so go back to the event loop instead of retrying here.
                    if self.events.is_some() {
                        return Ok(false);
                    }
                    continue;
                }
                Err(e) => return Err(format!("Intel ProcessOutput failed: {e}")),
            }

            if let Some(sample) = out_sample.as_ref() {
                // Every output sample consumes one queued input, even when it carries no
                // bytes: a later packet's pts/dts fallback must not pair with an older input.
                let ((pending_pts, dts), unpaired) = pair_output(&mut self.pending, self.pulled);
                self.pulled = self.pulled.saturating_add(1);
                if unpaired {
                    log::warn!("Intel encoder produced an output sample with no input picture queued; pairing it with output position {}", self.pulled - 1);
                }
                // SAFETY: read back sample bytes.
                let data = unsafe { read_sample_bytes(sample)? };
                if !data.is_empty() {
                    // SAFETY: read back presentation timestamp from sample if available.
                    let pts = unsafe { sample.GetSampleTime() }.ok().and_then(|time| sample_frame(time, self.config.rate)).unwrap_or(pending_pts);
                    let key = is_key_frame(self.config.codec, &data);
                    packets.push(Packet { data, key, pts, dts });
                }
            }
            return Ok(true);
        }
        Err("Intel encoder repeatedly changed its output format".into())
    }

    fn renegotiate_output(&mut self) -> Result<(), String> {
        // SAFETY: queries and sets media types on the live encoder's output stream.
        unsafe {
            for index in 0..64 {
                let Ok(media_type) = self.transform.GetOutputAvailableType(0, index) else { break };
                if media_type.GetGUID(&MF_MT_SUBTYPE).ok() != Some(self.config.codec.subtype()) {
                    continue;
                }
                apply_color_description(&media_type, self.config.signal)?;
                // The remembered type carries (at most) the format the MFT offers now, not
                // the bitrate/profile/level this session was configured with.
                set_output_encoder_attrs(&media_type, &self.config)?;
                if self.transform.SetOutputType(0, &media_type, 0).is_err() {
                    continue;
                }
                // The format changed: a cached output sample may be the wrong size or type.
                self.out_sample = None;
                let info = self.transform.GetOutputStreamInfo(0).map_err(|e| format!("cannot query Intel encoder's new output stream: {e}"))?;
                self.provides_samples = (info.dwFlags & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)) != 0;
                self.out_buf_size = self.out_buf_size.max(info.cbSize);
                let current = self.transform.GetOutputCurrentType(0).unwrap_or(media_type);
                self.sequence_header = read_sequence_header(&current);
                return Ok(());
            }
        }
        Err("Intel encoder did not offer a compatible output media type".into())
    }

    pub fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }
}

#[cfg(target_os = "windows")]
impl Drop for QsvSession {
    fn drop(&mut self) {
        // Tear the MFT down in the order Media Foundation documents: end of stream, end of
        // streaming, then release the Direct3D device manager so the transform lets go of the
        // device. Errors are logged, never propagated: Drop also runs while unwinding.
        // SAFETY: streaming messages on the live transform this session owns; the D3D manager
        // parameter 0 asks it to drop its reference, and the session is not used again.
        unsafe {
            if let Err(e) = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) {
                log::debug!("Intel encoder end-of-stream message failed on drop: {e}");
            }
            if let Err(e) = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) {
                log::debug!("Intel encoder end-streaming message failed on drop: {e}");
            }
            if let Err(e) = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0) {
                log::debug!("Intel encoder could not release the Direct3D device manager on drop: {e}");
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub struct QsvSession;

#[cfg(not(target_os = "windows"))]
impl QsvSession {
    /// Create a new hardware encoding session on the Intel GPU.
    pub fn new(config: Config) -> Result<Self, String> {
        let Config { codec, profile, size, rate, bitrate_kbps, max_bitrate_kbps, cbr, keyint, ten_bit, signal, level } = config;
        Err(format!(
            "Intel Quick Sync ({}) via Media Foundation is Windows-only; Linux uses VA-API (requested {}x{} at {}/{} fps, {:?} profile, \
             {} kbps (max {}, CBR: {}), keyframe every {}, 10-bit: {}, signal {:?}, level {:?})",
            codec.name(),
            size.0,
            size.1,
            rate.num,
            rate.den,
            profile,
            bitrate_kbps,
            max_bitrate_kbps,
            cbr,
            keyint,
            ten_bit,
            signal,
            level
        ))
    }

    /// Encode an 8-bit planar 4:2:0 frame (NV12).
    pub fn encode_nv12(&mut self, _y: &[u8], _u: &[u8], _v: &[u8], _pts: i64) -> Result<Vec<Packet>, String> {
        Err("not supported on this platform".into())
    }

    /// Encode a 10-bit planar 4:2:0 frame (P010).
    pub fn encode_p010(&mut self, _y: &[u16], _u: &[u16], _v: &[u16], _pts: i64) -> Result<Vec<Packet>, String> {
        Err("not supported on this platform".into())
    }

    /// Flush remaining buffered packets at stream end.
    pub fn flush(&mut self) -> Result<Vec<Packet>, String> {
        Ok(Vec::new())
    }

    pub fn sequence_header(&self) -> &[u8] {
        &[]
    }
}

/// The encoder's own output settings on an output media type: average bitrate, profile and
/// (for H.264) level. Set both when the output type is first configured and when it is
/// renegotiated after a stream change, whose remembered type may carry neither.
#[cfg(target_os = "windows")]
fn set_output_encoder_attrs(t: &IMFMediaType, config: &Config) -> Result<(), String> {
    let bps = config.bitrate_kbps.saturating_mul(1000);
    // SAFETY: setting bitrate and profile attributes on a live media type.
    unsafe {
        t.SetUINT32(&MF_MT_AVG_BITRATE, bps).map_err(|e| format!("failed to set output bitrate: {e}"))?;
        t.SetUINT32(&MF_MT_MPEG2_PROFILE, config.profile.mf_profile()).map_err(|e| format!("failed to set output profile: {e}"))?;
        if let Some(level) = config.level {
            t.SetUINT32(&MF_MT_MPEG2_LEVEL, u32::from(level)).map_err(|e| format!("failed to set output level: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn make_video_type(api: &MfApi, subtype: GUID, w: u32, h: u32, rate: FrameRate, signal: ColorSignal) -> Result<IMFMediaType, String> {
    let t = api.media_type()?;
    // SAFETY: setting standard video media type attributes.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("cannot set major type: {e}"))?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(|e| format!("cannot set subtype: {e}"))?;
        let size_packed = ((w as u64) << 32) | (h as u64);
        t.SetUINT64(&MF_MT_FRAME_SIZE, size_packed).map_err(|e| format!("cannot set frame size: {e}"))?;
        let rate_packed = ((rate.num as u64) << 32) | (rate.den.max(1) as u64);
        t.SetUINT64(&MF_MT_FRAME_RATE, rate_packed).map_err(|e| format!("cannot set frame rate: {e}"))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| format!("cannot set progressive mode: {e}"))?;
    }
    apply_color_description(&t, signal)?;
    Ok(t)
}

/// The Media Foundation primaries value for an ITU-T H.273 code point, `None` when it has none.
#[cfg(target_os = "windows")]
fn mf_primaries(primaries: u8) -> Option<u32> {
    Some(match primaries {
        1 => MFVideoPrimaries_BT709.0 as u32,
        4 => MFVideoPrimaries_BT470_2_SysM.0 as u32,
        5 => MFVideoPrimaries_BT470_2_SysBG.0 as u32,
        6 => MFVideoPrimaries_SMPTE170M.0 as u32,
        7 => MFVideoPrimaries_SMPTE240M.0 as u32,
        9 => MFVideoPrimaries_BT2020.0 as u32,
        10 => MFVideoPrimaries_XYZ.0 as u32,
        // H.273 11 is SMPTE RP 431-2 (DCI-P3); 12 (SMPTE EG 432-1, Display P3) has no exact
        // Media Foundation enumerator, so it is left untagged rather than mistagged.
        11 => MFVideoPrimaries_DCI_P3.0 as u32,
        22 => MFVideoPrimaries_EBU3213.0 as u32,
        _ => return None,
    })
}

/// The Media Foundation transfer-function value for an ITU-T H.273 code point.
#[cfg(target_os = "windows")]
fn mf_transfer(transfer: u8) -> Option<u32> {
    Some(match transfer {
        1 => MFVideoTransFunc_709.0 as u32,
        4 => MFVideoTransFunc_22.0 as u32,
        5 => MFVideoTransFunc_28.0 as u32,
        7 => MFVideoTransFunc_240M.0 as u32,
        8 => MFVideoTransFunc_10.0 as u32,
        9 => MFVideoTransFunc_Log_100.0 as u32,
        10 => MFVideoTransFunc_Log_316.0 as u32,
        13 => MFVideoTransFunc_sRGB.0 as u32,
        14 => MFVideoTransFunc_2020.0 as u32,
        16 => MFVideoTransFunc_2084.0 as u32,
        18 => MFVideoTransFunc_HLG.0 as u32,
        _ => return None,
    })
}

/// The Media Foundation YUV-matrix value for an ITU-T H.273 code point.
#[cfg(target_os = "windows")]
fn mf_matrix(matrix: u8) -> Option<u32> {
    Some(match matrix {
        1 => MFVideoTransferMatrix_BT709.0 as u32,
        5 | 6 => MFVideoTransferMatrix_BT601.0 as u32,
        7 => MFVideoTransferMatrix_SMPTE240M.0 as u32,
        9 => MFVideoTransferMatrix_BT2020_10.0 as u32,
        _ => return None,
    })
}

/// Tag a media type with `signal`'s colour description and the limited 4:2:0 range the export
/// converts to, so the encoder writes the right VUI / sequence header for HDR and SDR output.
#[cfg(target_os = "windows")]
fn apply_color_description(t: &IMFMediaType, signal: ColorSignal) -> Result<(), String> {
    let primaries = mf_primaries(signal.primaries).ok_or_else(|| format!("Media Foundation cannot describe colour primaries {}", signal.primaries))?;
    let transfer = mf_transfer(signal.transfer).ok_or_else(|| format!("Media Foundation cannot describe transfer characteristics {}", signal.transfer))?;
    let matrix = mf_matrix(signal.matrix).ok_or_else(|| format!("Media Foundation cannot describe the YUV matrix {}", signal.matrix))?;
    // SAFETY: setting standard colour attributes on a live media type.
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries).map_err(|e| format!("cannot set colour primaries: {e}"))?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer).map_err(|e| format!("cannot set transfer characteristics: {e}"))?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, matrix).map_err(|e| format!("cannot set the YUV matrix: {e}"))?;
        // The export converts to limited-range 4:2:0 (the sample entry's colr says full_range: false).
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32).map_err(|e| format!("cannot set the nominal range: {e}"))?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn make_sample(api: &MfApi, data: &[u8], time: i64, duration: i64) -> Result<IMFSample, String> {
    let len = u32::try_from(data.len()).map_err(|_| "input data too large".to_string())?;
    let mut raw_buf = std::ptr::null_mut();
    // SAFETY: CreateMemoryBuffer call.
    let hr = unsafe { (api.create_memory_buffer)(len, &mut raw_buf) };
    let buffer: IMFMediaBuffer = super::super::media_foundation::mft::made(hr, raw_buf, "MFCreateMemoryBuffer")?;

    // SAFETY: copy slice to locked buffer.
    unsafe {
        let (mut ptr, mut max) = (std::ptr::null_mut::<u8>(), 0u32);
        buffer.Lock(&mut ptr, Some(&mut max), None).map_err(|e| format!("cannot lock buffer: {e}"))?;
        if ptr.is_null() || max < len {
            let _ = buffer.Unlock();
            return Err("buffer too small".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(len).map_err(|e| format!("cannot set buffer length: {e}"))?;
    }

    let mut raw_sample = std::ptr::null_mut();
    // SAFETY: CreateSample call.
    let hr = unsafe { (api.create_sample)(&mut raw_sample) };
    let sample: IMFSample = super::super::media_foundation::mft::made(hr, raw_sample, "MFCreateSample")?;
    // SAFETY: sample configuration.
    unsafe {
        sample.AddBuffer(&buffer).map_err(|e| format!("cannot add buffer to sample: {e}"))?;
        sample.SetSampleTime(time).map_err(|e| format!("cannot set sample time: {e}"))?;
        sample.SetSampleDuration(duration).map_err(|e| format!("cannot set sample duration: {e}"))?;
    }
    Ok(sample)
}

#[cfg(target_os = "windows")]
fn make_empty_buffer(api: &MfApi, len: u32) -> Result<IMFMediaBuffer, String> {
    let mut raw_buf = std::ptr::null_mut();
    // SAFETY: CreateMemoryBuffer call.
    let hr = unsafe { (api.create_memory_buffer)(len, &mut raw_buf) };
    super::super::media_foundation::mft::made(hr, raw_buf, "MFCreateMemoryBuffer")
}

#[cfg(target_os = "windows")]
fn make_sample_with_buffer(api: &MfApi, buffer: &IMFMediaBuffer) -> Result<IMFSample, String> {
    let mut raw_sample = std::ptr::null_mut();
    // SAFETY: CreateSample call.
    let hr = unsafe { (api.create_sample)(&mut raw_sample) };
    let sample: IMFSample = super::super::media_foundation::mft::made(hr, raw_sample, "MFCreateSample")?;
    // SAFETY: add buffer.
    unsafe {
        sample.AddBuffer(buffer).map_err(|e| format!("cannot add buffer: {e}"))?;
    }
    Ok(sample)
}

#[cfg(target_os = "windows")]
unsafe fn read_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, String> {
    // SAFETY: COM calls on sample and buffer.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;
    let mut ptr = std::ptr::null_mut::<u8>();
    let mut len = 0u32;
    // SAFETY: Lock buffer.
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)) }.map_err(|e| format!("buffer lock failed: {e}"))?;
    let slice = if !ptr.is_null() && len > 0 {
        // SAFETY: copy valid locked buffer memory of length len.
        unsafe { std::slice::from_raw_parts(ptr, len as usize).to_vec() }
    } else {
        Vec::new()
    };
    // SAFETY: Unlock buffer.
    let _ = unsafe { buffer.Unlock() };
    Ok(slice)
}

#[cfg(any(target_os = "windows", test))]
fn is_key_frame(codec: Codec, data: &[u8]) -> bool {
    match codec {
        Codec::H264 => {
            // NAL type 5 is IDR. Scan for 3- or 4-byte start codes (00 00 01)
            for i in 0..data.len().saturating_sub(3) {
                if data[i..i + 3] == [0, 0, 1]
                    && let Some(&b) = data.get(i + 3)
                {
                    let nal_type = b & 0x1F;
                    if nal_type == 5 {
                        return true;
                    }
                }
            }
            false
        }
        Codec::Hevc => {
            // NAL types 19 (IDR_W_RADL), 20 (IDR_N_LP), 21 (CRA_NUT) are key/RAP
            for i in 0..data.len().saturating_sub(3) {
                if data[i..i + 3] == [0, 0, 1]
                    && let Some(&b) = data.get(i + 3)
                {
                    let nal_type = (b >> 1) & 0x3F;
                    if nal_type == 19 || nal_type == 20 || nal_type == 21 {
                        return true;
                    }
                }
            }
            false
        }
        Codec::Av1 => {
            // Parse OBUs: check for sequence header (1) or frame header with key_frame (3, 6)
            let mut pos = 0usize;
            while pos < data.len() {
                let b0 = data[pos];
                if (b0 >> 7) & 1 != 0 {
                    break;
                }
                let obu_type = (b0 >> 3) & 0x0F;
                let extension_flag = (b0 >> 2) & 1;
                let has_size = (b0 >> 1) & 1;
                pos += 1;
                if extension_flag != 0 {
                    if pos >= data.len() {
                        break;
                    }
                    pos += 1;
                }
                let payload_start = if has_size != 0 {
                    let mut payload_len = 0u64;
                    let mut valid = false;
                    for i in 0..8 {
                        if pos >= data.len() {
                            break;
                        }
                        let b = data[pos];
                        pos += 1;
                        payload_len |= u64::from(b & 0x7F) << (7 * i);
                        if (b & 0x80) == 0 {
                            valid = true;
                            break;
                        }
                    }
                    if !valid {
                        break;
                    }
                    let Ok(payload_len) = usize::try_from(payload_len) else {
                        break;
                    };
                    let start = pos;
                    pos = pos.saturating_add(payload_len);
                    start
                } else {
                    let start = pos;
                    pos = data.len();
                    start
                };

                if obu_type == 1 {
                    return true;
                }
                if (obu_type == 3 || obu_type == 6)
                    && let Some(&p0) = data.get(payload_start)
                {
                    let show_existing_frame = (p0 >> 7) & 1;
                    let frame_type = (p0 >> 5) & 3;
                    if show_existing_frame == 0 && frame_type == 0 {
                        return true;
                    }
                }
            }
            false
        }
    }
}

/// Parse an `MFT_ENUM_HARDWARE_VENDOR_ID_Attribute` string into a PCI vendor id.
///
/// Hardware MFTs report the vendor in several forms: bare hex (`8086`), with a prefix
/// (`0x8086`) or as a PCI location string (`VEN_8086`), in any case. Anything else, such as a
/// non-hex string or a value too large for a vendor id, yields `None`.
#[cfg(any(target_os = "windows", test))]
fn parse_vendor_id(vendor: &str) -> Option<u32> {
    let vendor = vendor.trim();
    let vendor = match vendor.get(..4) {
        Some(prefix) if prefix.eq_ignore_ascii_case("VEN_") => &vendor[4..],
        _ => vendor,
    };
    let vendor = vendor.strip_prefix("0x").or_else(|| vendor.strip_prefix("0X")).unwrap_or(vendor);
    u32::from_str_radix(vendor, 16).ok()
}

/// Whether `a` is an Intel hardware encoder: its `MFT_ENUM_HARDWARE_VENDOR_ID_Attribute` must be
/// the Intel PCI vendor id. A friendly-name match is not enough, since another vendor's MFT can
/// mention Intel in its name.
#[cfg(target_os = "windows")]
fn is_intel_activate(a: &IMFActivate) -> bool {
    // SAFETY: COM call on the activate object to read an attribute string; the CoTaskMem string
    // it allocates is copied and freed here.
    unsafe {
        let mut s = windows::core::PWSTR::null();
        let mut len = 0u32;
        if a.GetAllocatedString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut s, &mut len).is_err() {
            return false;
        }
        let vendor = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const c_void));
        vendor.is_some_and(|v| parse_vendor_id(&v) == Some(INTEL_VENDOR_ID))
    }
}

#[cfg(target_os = "windows")]
fn find_encoder_activate(api: &MfApi, subtype: GUID) -> Result<Option<IMFActivate>, String> {
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let flags = MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
    let (mut list, mut count) = (std::ptr::null_mut::<*mut c_void>(), 0u32);
    // SAFETY: MFTEnumEx call.
    let hr = unsafe { (api.enum_transforms)(MFT_CATEGORY_VIDEO_ENCODER, flags.0 as u32, std::ptr::null(), &output, &mut list, &mut count) };
    if hr.is_err() {
        // A failed enumeration is not "no encoder": free any list it still handed back and
        // say the call failed, as the decoder enumeration in `media_foundation::mft` does.
        if !list.is_null() {
            // SAFETY: the array was allocated by MFTEnumEx with CoTaskMemAlloc.
            unsafe { CoTaskMemFree(Some(list as *const c_void)) };
        }
        return Err(format!("MFTEnumEx failed ({hr:?})"));
    }
    if list.is_null() {
        return Ok(None);
    }
    if count == 0 {
        // SAFETY: the array was allocated by MFTEnumEx with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(list as *const c_void)) };
        return Ok(None);
    }
    // Filter for Intel hardware encoder, properly taking ownership of COM activate objects
    let mut selected = None;
    for i in 0..count as usize {
        // SAFETY: pointer offset is within 0..count elements allocated by MFTEnumEx.
        let p = unsafe { *list.add(i) };
        if p.is_null() {
            continue;
        }
        // SAFETY: take ownership of IMFActivate pointer from MFTEnumEx array.
        let activate = unsafe { IMFActivate::from_raw(p) };
        if selected.is_none() && is_intel_activate(&activate) {
            selected = Some(activate);
        }
    }
    // SAFETY: free list array allocated with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(list as *const c_void)) };
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn media_foundation_sample_times_round_trip_without_drift() {
        let rate = FrameRate { num: 30_000, den: 1_001 };
        let (zero, _) = sample_timing(0, rate).unwrap();
        assert_eq!(zero, 0);
        for frame in [-1, 0, 1, 2, 29_999, 30_000] {
            let (time, duration) = sample_timing(frame, rate).unwrap();
            assert_eq!(sample_frame(time, rate), Some(frame));
            assert_eq!(time + duration, sample_timing(frame + 1, rate).unwrap().0);
        }
        assert_eq!(sample_timing(30_000, rate).unwrap().0, 1_001 * MF_TICKS_PER_SECOND as i64);
    }

    #[test]
    fn key_frame_detection_h264() {
        // NAL 5 = IDR
        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x84];
        assert!(is_key_frame(Codec::H264, &idr));
        // NAL 1 = Non-IDR slice
        let non_idr = [0, 0, 0, 1, 0x61, 0x88, 0x84];
        assert!(!is_key_frame(Codec::H264, &non_idr));
        // 3-byte start code
        let idr_3 = [0, 0, 1, 0x65, 0x12];
        assert!(is_key_frame(Codec::H264, &idr_3));
    }

    #[test]
    fn key_frame_detection_hevc() {
        // NAL 19 = IDR_W_RADL (0x26 = (19 << 1))
        let idr19 = [0, 0, 0, 1, 0x26, 0x01];
        assert!(is_key_frame(Codec::Hevc, &idr19));
        // NAL 20 = IDR_N_LP (0x28 = (20 << 1))
        let idr20 = [0, 0, 0, 1, 0x28, 0x01];
        assert!(is_key_frame(Codec::Hevc, &idr20));
        // NAL 21 = CRA_NUT (0x2A = (21 << 1))
        let cra21 = [0, 0, 0, 1, 0x2A, 0x01];
        assert!(is_key_frame(Codec::Hevc, &cra21));
        // NAL 1 = TRAIL_R (0x02 = (1 << 1))
        let non_idr = [0, 0, 0, 1, 0x02, 0x01];
        assert!(!is_key_frame(Codec::Hevc, &non_idr));
    }

    #[test]
    fn key_frame_detection_av1() {
        // OBU Sequence Header (type 1)
        // b0: (1 << 3) | 2 (has_size = 1) -> 0x0A
        let seq_obu = [0x0A, 0x01, 0x00];
        assert!(is_key_frame(Codec::Av1, &seq_obu));
        // OBU Frame (type 6) with key_frame:
        // b0: (6 << 3) | 2 -> 0x32, size 1, payload: show_existing=0, type=0 -> 0x00
        let frame_key = [0x32, 0x01, 0x00];
        assert!(is_key_frame(Codec::Av1, &frame_key));
        // OBU Frame with inter frame:
        // payload: show_existing=0, type=1 -> (1 << 5) = 0x20
        let frame_inter = [0x32, 0x01, 0x20];
        assert!(!is_key_frame(Codec::Av1, &frame_inter));
        // Overlong LEB128 (> 8 bytes) must be rejected without panic or shift overflow
        let overlong_leb128 = [0x32, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01, 0x00];
        assert!(!is_key_frame(Codec::Av1, &overlong_leb128));
    }

    #[test]
    fn async_flush_reports_a_drain_that_never_completes() {
        let mut state = AsyncInputCredits::default();
        // HaveOutput, then no DrainComplete: the encoder may still hold packets.
        let mut events = VecDeque::from([(false, Some(AsyncEvent::HaveOutput)), (false, Some(AsyncEvent::Other)), (false, Some(AsyncEvent::NeedInput))]);
        let mut next_event = |wait: bool| -> Result<Option<AsyncEvent>, String> {
            let (expected_wait, ev) = events.pop_front().ok_or_else(|| format!("unexpected GetEvent(wait={wait}) on empty queue"))?;
            assert_eq!(wait, expected_wait);
            Ok(ev)
        };
        let mut outputs = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let err = state.flush_with(deadline, &mut next_event, || {
            outputs += 1;
            Ok(())
        });
        assert!(err.is_err(), "a flush without METransformDrainComplete must not pass");
        assert_eq!(outputs, 1);

        // The MFT posts nothing more: the flush polls without blocking and gives up at the deadline.
        let mut next_event = |_wait: bool| -> Result<Option<AsyncEvent>, String> { Ok(None) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(5);
        let err = state.flush_with(deadline, &mut next_event, || Ok(())).unwrap_err();
        assert!(err.contains("flush deadline"), "{err}");

        // A failed output pull is the encoder's error, not hidden behind an Ok.
        let mut events = VecDeque::from([(false, Some(AsyncEvent::HaveOutput)), (false, Some(AsyncEvent::DrainComplete))]);
        let mut next_event = |_wait: bool| -> Result<Option<AsyncEvent>, String> { Ok(events.pop_front().and_then(|(_, ev)| ev)) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        assert_eq!(state.flush_with(deadline, &mut next_event, || Err("the encoder failed".into())), Err("the encoder failed".to_string()));

        // METransformDrainComplete is what ends a flush successfully.
        let mut events = VecDeque::from([(false, Some(AsyncEvent::HaveOutput)), (false, Some(AsyncEvent::DrainComplete))]);
        let mut next_event = |_wait: bool| -> Result<Option<AsyncEvent>, String> { Ok(events.pop_front().and_then(|(_, ev)| ev)) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        assert_eq!(state.flush_with(deadline, &mut next_event, || Ok(())), Ok(()));
    }

    #[test]
    fn an_error_event_is_an_error_only_when_its_status_failed() {
        // An MFT may post MEError with S_OK as a notification: that is not a failure.
        assert_eq!(classify_event(MfEventKind::Error, 0), Ok(AsyncEvent::Other));
        let failed = 0x8000_4005u32 as i32; // E_FAIL
        assert_eq!(classify_event(MfEventKind::Error, failed), Err(failed));
        assert_eq!(classify_event(MfEventKind::DrainComplete, 0), Ok(AsyncEvent::DrainComplete));
        assert_eq!(classify_event(MfEventKind::HaveOutput, 0), Ok(AsyncEvent::HaveOutput));
        assert_eq!(classify_event(MfEventKind::NeedInput, 0), Ok(AsyncEvent::NeedInput));
        assert_eq!(classify_event(MfEventKind::Other, 0), Ok(AsyncEvent::Other));
    }

    #[test]
    fn async_need_input_credit_preserved_across_output_drain_poll() {
        // Sequence:
        // 1. Frame 0 wait -> NeedInput -> submit frame 0
        // 2. Output-drain no-wait poll sees HaveOutput then NeedInput (for frame 1!) -> must preserve credit
        // 3. Frame 1 submit must consume preserved credit without blocking on a fresh NeedInput
        // 4. Flush sees HaveOutput then DrainComplete
        let mut queue = VecDeque::from([
            (false, Some(AsyncEvent::Other)),
            (false, Some(AsyncEvent::NeedInput)),
            (false, Some(AsyncEvent::Other)),
            (false, Some(AsyncEvent::HaveOutput)),
            (false, Some(AsyncEvent::NeedInput)),
            (false, None),
            (false, Some(AsyncEvent::HaveOutput)),
            (false, None),
            (false, Some(AsyncEvent::HaveOutput)),
            (false, Some(AsyncEvent::DrainComplete)),
        ]);

        let mut next_event = |wait: bool| -> Result<Option<AsyncEvent>, String> {
            let (expected_wait, ev) = queue.pop_front().ok_or_else(|| format!("unexpected GetEvent(wait={wait}) on empty queue"))?;
            assert_eq!(wait, expected_wait, "unexpected wait flag for event {ev:?}");
            Ok(ev)
        };

        let mut state = AsyncInputCredits::default();
        let mut inputs = 0usize;
        let mut outputs = 0usize;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        state
            .submit_with(
                deadline,
                &mut next_event,
                || {
                    inputs += 1;
                    Ok(())
                },
                || {
                    outputs += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!((inputs, outputs, state.credits), (1, 1, 1));

        // Second frame must succeed without any blocking NeedInput wait.
        state
            .submit_with(
                deadline,
                &mut next_event,
                || {
                    inputs += 1;
                    Ok(())
                },
                || {
                    outputs += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!((inputs, outputs, state.credits), (2, 2, 0));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        state
            .flush_with(deadline, &mut next_event, || {
                outputs += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!((inputs, outputs, state.credits), (2, 3, 0));
        assert!(queue.is_empty());
    }

    #[test]
    fn async_submit_reports_a_need_input_that_never_arrives() {
        // The encoder posts nothing: submitting must give up at the deadline instead of
        // blocking in GetEvent forever, and the picture must not be fed.
        let mut state = AsyncInputCredits::default();
        let mut inputs = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(5);
        let err = state
            .submit_with(
                deadline,
                |_wait| Ok(None),
                || {
                    inputs += 1;
                    Ok(())
                },
                || Ok(()),
            )
            .unwrap_err();
        assert!(err.contains("submit deadline"), "{err}");
        assert_eq!(inputs, 0);
    }

    #[test]
    fn the_main10_crash_guard_covers_the_gen95_families() {
        // Skylake / Kaby Lake (the observed fault), Coffee Lake, Whiskey Lake, Amber Lake
        // and Comet Lake share the media engine whose HEVC Main 10 encode faults the driver.
        for id in [0x1912, 0x5917, 0x3E91, 0x3EA5, 0x87C0, 0x9B41, 0x9BC5] {
            assert!(hevc_main10_crash_guard(id), "{id:#06x}");
        }
        // Ice Lake and later are a different media engine and driver.
        for id in [0x8A5A, 0x9A49, 0x46A6, 0x4905] {
            assert!(!hevc_main10_crash_guard(id), "{id:#06x}");
        }
    }

    #[test]
    fn an_output_pairs_with_the_oldest_queued_input() {
        let mut pending = VecDeque::from([(10, 0), (11, 1), (12, 2)]);
        assert_eq!(pair_output(&mut pending, 3), ((10, 0), false));
        assert_eq!(pair_output(&mut pending, 3), ((11, 1), false));
        assert_eq!(pair_output(&mut pending, 3), ((12, 2), false));
        // Nothing queued: the output takes its position, not a repeated (0, 0).
        assert_eq!(pair_output(&mut pending, 3), ((3, 3), true));
        assert_eq!(pair_output(&mut pending, 4), ((4, 4), true));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_failed_mft_enumeration_is_an_error_not_no_encoder() {
        use windows::Win32::System::Com::CoTaskMemAlloc;

        unsafe extern "system" fn create_fails(_out: *mut *mut c_void) -> HRESULT {
            HRESULT(0x8000_4005u32 as i32)
        }
        unsafe extern "system" fn create_buffer_fails(_len: u32, _out: *mut *mut c_void) -> HRESULT {
            HRESULT(0x8000_4005u32 as i32)
        }
        unsafe extern "system" fn create_manager_fails(_token: *mut u32, _out: *mut *mut c_void) -> HRESULT {
            HRESULT(0x8000_4005u32 as i32)
        }
        unsafe extern "system" fn enum_fails(
            _category: GUID,
            _flags: u32,
            _input: *const MFT_REGISTER_TYPE_INFO,
            _output: *const MFT_REGISTER_TYPE_INFO,
            _list: *mut *mut *mut c_void,
            _count: *mut u32,
        ) -> HRESULT {
            HRESULT(0x8000_4005u32 as i32)
        }
        unsafe extern "system" fn enum_empty(
            _category: GUID,
            _flags: u32,
            _input: *const MFT_REGISTER_TYPE_INFO,
            _output: *const MFT_REGISTER_TYPE_INFO,
            list: *mut *mut *mut c_void,
            count: *mut u32,
        ) -> HRESULT {
            // As MFTEnumEx does on a successful empty enumeration: a CoTaskMem array of
            // zero elements, which the caller must free.
            // SAFETY: `list` and `count` are the out-pointers the caller passed, and the
            // allocation is CoTaskMemAlloc memory of one pointer.
            unsafe {
                *list = CoTaskMemAlloc(std::mem::size_of::<*mut c_void>()) as *mut *mut c_void;
                *count = 0;
            }
            HRESULT(0)
        }

        let base = MfApi {
            create_media_type: create_fails,
            create_sample: create_fails,
            create_memory_buffer: create_buffer_fails,
            create_manager: create_manager_fails,
            enum_transforms: enum_fails,
        };
        let err = find_encoder_activate(&base, MFVideoFormat_H264).unwrap_err();
        assert!(err.contains("MFTEnumEx failed"), "{err}");

        let empty = MfApi { enum_transforms: enum_empty, ..base };
        assert!(find_encoder_activate(&empty, MFVideoFormat_H264).unwrap().is_none());
    }

    #[test]
    fn vendor_id_accepts_bare_hex() {
        assert_eq!(parse_vendor_id("8086"), Some(INTEL_VENDOR_ID));
    }

    #[test]
    fn vendor_id_accepts_0x_prefix() {
        assert_eq!(parse_vendor_id("0x8086"), Some(INTEL_VENDOR_ID));
    }

    #[test]
    fn vendor_id_accepts_ven_prefix_in_any_case() {
        for vendor in ["VEN_8086", "ven_8086", "Ven_8086"] {
            assert_eq!(parse_vendor_id(vendor), Some(INTEL_VENDOR_ID), "{vendor}");
        }
    }

    #[test]
    fn vendor_id_rejects_non_intel_vendors() {
        // Another vendor's MFT parses, but is not Intel.
        assert_eq!(parse_vendor_id("VEN_10DE"), Some(0x10DE));
        assert_ne!(parse_vendor_id("VEN_10DE"), Some(INTEL_VENDOR_ID));
        assert_ne!(parse_vendor_id("0x10DE"), Some(INTEL_VENDOR_ID));
    }
}
