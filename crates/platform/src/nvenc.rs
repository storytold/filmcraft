//! NVIDIA NVENC hardware encoding: H.264 (Windows and 64-bit Linux) and H.265 (HEVC) Main / Main 10
//! (Windows).
//!
//! The encoder runs on the GPU's NVENC engine through the driver's `nvEncodeAPI64.dll` on Windows
//! (on a Direct3D 11 device) or `libnvidia-encode.so.1` on Linux (on the CUDA driver's primary
//! context, `libcuda.so.1`) (API 12.1, `ffi`; no CUDA toolkit, no SDK to install): pictures go in as NV12 input buffers, the Annex B output
//! comes back as length-prefixed samples with the parameter sets split out for the `avcC` (H.264)
//! or the `hvcC` (HEVC, see [`hevc`]). One session, ring and NV12 path serves both codecs; the
//! codec only chooses the GUIDs, the codec configuration and how NAL units are told apart.
//! [`export`] plugs it into Export: as an alternative to the software encoder for H.264, and as the
//! only encoder of the H.265 format (which has no software encoder).
//!
//! ```text
//! RGBA (the export pipeline) ──► ABGR input buffer ──NVENC (BT.709 limited 4:2:0 on the GPU)──►
//!    Annex B ──► length-prefixed samples + avcC / hvcC
//!
//! where the driver refuses RGB input (`Nvenc::with_rgba_input` fails), as before:
//! RGBA ──► BT.709 limited 4:2:0 (the software encoder's conversion) ──► NV12 input buffer ──NVENC──► …
//!
//! HDR (PQ / HLG) HEVC Main 10:
//! encoded BT.2020 R'G'B' floats ──► 10-bit limited 4:2:0 (`filmcraft_export::rgbf_to_yuv420_10`)
//!    ──► P010 input buffer ──NVENC──► same path; VUI BT.2020 + transfer, HDR10 SEI on every IDR (PQ)
//! ```
//!
//! `unsafe` is confined to `ffi` (data), `device` (the device's lifetime), `gpu` (64-bit Linux interop)
//! and `session` (encoder driver calls); this module is safe
//! code. Hardware H.264 encoding never replaces an export that works in software: the factory
//! declines what NVENC cannot do (no NVIDIA GPU or driver, sizes, HDR, two-pass, MXF...) and the
//! software encoder takes over. A declined HEVC export is an error that says why.

pub mod av1;
#[allow(unsafe_code)]
pub(crate) mod device;
pub mod export;
#[allow(unsafe_code)]
mod ffi;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[allow(unsafe_code)]
pub mod gpu;
pub mod hevc;
#[allow(unsafe_code)]
mod session;
#[cfg(windows)]
pub use session::DevicePool;

#[cfg(test)]
mod abi_tests;

use std::collections::VecDeque;

use filmcraft_isobmff::{Av1Config, HevcConfig};

pub use self::session::{Caps, Codec, Params, Sei, Signal};
use self::session::{Locked, Session, Submitted};

/// H.264 profile (`profile_idc` 66 / 77 / 100), or HEVC / AV1 Main (8-bit 4:2:0) / Main 10 (10-bit 4:2:0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Baseline,
    Main,
    High,
    /// H.265 Main: chooses the HEVC codec (like `VtProfile::HevcMain` for VideoToolbox).
    HevcMain,
    /// H.265 Main 10: 10-bit 4:2:0 (P010 input), for HDR (PQ / HLG) and 10-bit SDR.
    HevcMain10,
    /// AV1 Main (8-bit 4:2:0).
    Av1Main,
    /// AV1 Main 10 (10-bit 4:2:0, P010 input).
    Av1Main10,
}

impl Profile {
    /// The codec this profile belongs to.
    pub fn codec(self) -> Codec {
        match self {
            Profile::HevcMain | Profile::HevcMain10 => Codec::Hevc,
            Profile::Av1Main | Profile::Av1Main10 => Codec::Av1,
            _ => Codec::H264,
        }
    }
}

/// What to encode.
#[derive(Clone, Debug)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    /// Frame rate as numerator / denominator.
    pub fps: (u32, u32),
    pub bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub cbr: bool,
    pub cqp: bool,
    pub qp: u32,
    pub multipass: bool,
    pub spatial_aq: bool,
    pub lookahead: Option<u32>,
    /// Frames between IDR pictures.
    pub keyint: u32,
    pub profile: Profile,
    /// Level × 10 (41 = 4.1), for either codec; `None` lets the encoder pick.
    pub level: Option<u8>,
    /// Sample aspect ratio.
    pub sar: Option<(u32, u32)>,
    /// Allow one B-frame between references when the encoder and the profile support it.
    pub bframes: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: (30, 1),
            bitrate_kbps: 8000,
            max_bitrate_kbps: 12000,
            cbr: false,
            cqp: false,
            qp: 23,
            multipass: false,
            spatial_aq: false,
            lookahead: None,
            keyint: 30,
            profile: Profile::High,
            level: None,
            sar: None,
            bframes: false,
        }
    }
}

/// One encoded picture in decoding order.
pub struct Packet {
    /// Length-prefixed (4 bytes) NAL units, without parameter sets or access unit delimiters.
    pub data: Vec<u8>,
    pub key: bool,
    /// Presentation / decoding time in frames.
    pub pts: i64,
    pub dts: i64,
}

/// Pictures in flight: input / output buffer pairs.
const RING: usize = 8;

/// An NVENC encoder (H.264, or HEVC when the profile is [`Profile::HevcMain`] or [`Profile::HevcMain10`], or AV1).
pub struct Nvenc {
    session: Session,
    codec: Codec,
    /// Empty for H.264 / AV1.
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// The `hvcC` record (HEVC only), built from the parameter sets the encoder wrote.
    hvcc: Option<HevcConfig>,
    /// The `av1C` record (AV1 only), built from the parameter sets the encoder wrote.
    av1c: Option<Av1Config>,
    av1_metadata: Vec<u8>,
    /// Frames the output is delayed by reordering (0 or 1).
    delay: u32,
    free: Vec<usize>,
    /// Slots submitted and not read yet, in submission order, and how many of them are ready.
    pending: VecDeque<usize>,
    ready: usize,
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    gpu_fallback_packet: Option<Packet>,
    emitted: i64,
    size: (u32, u32),
    /// Main 10: pictures go in as 10-bit P010 ([`Nvenc::encode_10`]), otherwise as 8-bit NV12 ([`Nvenc::encode`]).
    ten_bit: bool,
    /// Pictures go in as packed RGBA ([`Nvenc::encode_rgba`]) and the GPU converts them to 4:2:0.
    rgba_input: bool,
}

/// The H.264 encoder (the name it had before HEVC joined it).
pub type NvencH264 = Nvenc;

/// Whether this system has an NVIDIA GPU with a driver that has NVENC.
pub fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| Session::open().is_ok())
}

/// How long a failed probe is remembered before it is tried again.
///
/// A probe that fails is often failing for a moment rather than for ever: the driver may still be
/// starting, or the encoder may have been held by another API at the time. A failure cached for the
/// rest of the process hides the format for the rest of the session - and on an NVIDIA driver,
/// where Media Foundation's encoder and NVENC are the same GPU encoder behind two APIs, a
/// transient failure is exactly what that looks like.
const PROBE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// The answer to a hardware-encoder probe, and when it was given.
///
/// A "yes" is kept for good: the encoder is there. A "no" is kept only for [`PROBE_RETRY`] from
/// the moment it was given, so a transient failure does not hide the format for the rest of the
/// process. One probe at a time: a
/// caller that asks while another is probing waits for the same answer, as it did with the
/// `OnceLock` this replaces.
struct ProbeAnswer {
    answer: std::sync::Mutex<Option<(bool, std::time::Instant)>>,
    /// How long a failure is remembered.
    retry: std::time::Duration,
}

impl ProbeAnswer {
    const fn new() -> Self {
        Self { answer: std::sync::Mutex::new(None), retry: PROBE_RETRY }
    }

    /// A probe that remembers a failure for no time at all, for the tests.
    #[cfg(test)]
    const fn with_no_retry() -> Self {
        Self { answer: std::sync::Mutex::new(None), retry: std::time::Duration::ZERO }
    }

    /// The answer, asking `probe` when there is none to give or the last one has gone stale.
    fn get(&self, probe: impl FnOnce() -> bool) -> bool {
        let mut g = self.answer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        if let Some((yes, at)) = *g
            && (yes || now.duration_since(at) < self.retry)
        {
            return yes;
        }
        let answer = probe();
        // The window starts when the probe ANSWERED, not when it was asked. A probe that took
        // longer than the window is then remembered for a full window after it was given, instead
        // of being stale the moment it is written.
        *g = Some((answer, std::time::Instant::now()));
        answer
    }

    /// Whether an answer has been given (diagnostics and tests).
    fn answered(&self) -> bool {
        self.answer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
    }
}

/// Whether this system's NVENC can encode HEVC: a session opened and an HEVC encoder created for a
/// small picture, once (the answer is kept). One of the probes that make the H.265 export format available.
pub fn hevc_available() -> bool {
    HEVC_AVAILABLE.get(|| {
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::HevcMain,
            level: None,
            sar: None,
            bframes: false,
            cqp: false,
            qp: 23,
            multipass: false,
            spatial_aq: false,
            lookahead: None,
        };
        let result = Nvenc::new(&probe);
        if let Err(why) = &result {
            log::info!("no hardware HEVC encoder: {why}");
        }
        result.is_ok()
    })
}

/// The answer of [`hevc_available`], once asked.
static HEVC_AVAILABLE: ProbeAnswer = ProbeAnswer::new();

/// Ask [`hevc_available`] on a thread of its own (once, however often this is called), so the
/// first draw of Export's format list does not wait for the probe session. Whoever asks while it
/// runs waits for the same answer; if the thread cannot start, or the probe panics (caught), the
/// first caller asks, as before.
pub fn warm_hevc_probe() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("nvenc-hevc-probe".into()).spawn(|| {
            if std::panic::catch_unwind(hevc_available).is_err() {
                log::warn!("the hardware HEVC probe panicked; the format list will ask again");
            }
            if std::panic::catch_unwind(hevc_hdr_available).is_err() {
                log::warn!("the hardware HEVC Main 10 probe panicked; the export will ask again");
            }
        });
        if let Err(e) = spawned {
            log::info!("hardware HEVC probe thread not started: {e}");
        }
    });
}

/// Whether this system's NVENC can encode HEVC Main 10 (10-bit): HEVC works and a Main 10 session
/// opened for a small picture, once (the answer is kept). What makes HDR H.265 exports possible:
/// `filmcraft_export::hdr_available(Format::Hevc)`.
pub fn hevc_hdr_available() -> bool {
    HEVC_HDR_AVAILABLE.get(|| {
        if !hevc_available() {
            return false;
        }
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::HevcMain10,
            level: None,
            sar: None,
            bframes: false,
            cqp: false,
            qp: 23,
            multipass: false,
            spatial_aq: false,
            lookahead: None,
        };
        let result = Nvenc::with_signal(&probe, &Signal::default());
        if let Err(why) = &result {
            log::info!("no hardware HEVC Main 10 encoder: {why}");
        }
        result.is_ok()
    })
}

/// The answer of [`hevc_hdr_available`], once asked.
static HEVC_HDR_AVAILABLE: ProbeAnswer = ProbeAnswer::new();

/// Whether [`hevc_hdr_available`] has its answer yet (diagnostics and tests).
pub fn hevc_hdr_probed() -> bool {
    HEVC_HDR_AVAILABLE.answered()
}

/// Whether [`hevc_available`] has its answer yet (diagnostics and tests).
pub fn hevc_probed() -> bool {
    HEVC_AVAILABLE.answered()
}

/// Whether this system's NVENC can encode AV1: a session opened and an AV1 encoder created for a
/// small picture, once (the answer is kept). What makes the AV1 export format available.
pub fn av1_available() -> bool {
    *AV1_AVAILABLE.get_or_init(|| {
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::Av1Main,
            level: None,
            sar: None,
            bframes: false,
            cqp: false,
            qp: 23,
            multipass: false,
            spatial_aq: false,
            lookahead: None,
        };
        let result = Nvenc::new(&probe);
        if let Err(why) = &result {
            log::info!("no hardware AV1 encoder: {why}");
        }
        result.is_ok()
    })
}

/// The answer of [`av1_available`], once asked.
static AV1_AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Ask [`av1_available`] on a thread of its own (once, however often this is called), so the
/// first draw of Export's format list does not wait for the probe session.
pub fn warm_av1_probe() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("nvenc-av1-probe".into()).spawn(|| {
            if std::panic::catch_unwind(av1_available).is_err() {
                log::warn!("the hardware AV1 probe panicked; the format list will ask again");
            }
            if std::panic::catch_unwind(av1_hdr_available).is_err() {
                log::warn!("the hardware AV1 Main 10 probe panicked; the export will ask again");
            }
        });
        if let Err(e) = spawned {
            log::info!("hardware AV1 probe thread not started: {e}");
        }
    });
}

/// Whether this system's NVENC can encode AV1 Main 10 (10-bit): AV1 works and a Main 10 session
/// opened for a small picture, once (the answer is kept). What makes HDR AV1 exports possible:
/// `filmcraft_export::hdr_available(Format::Av1)`.
pub fn av1_hdr_available() -> bool {
    *AV1_HDR_AVAILABLE.get_or_init(|| {
        if !av1_available() {
            return false;
        }
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::Av1Main10,
            level: None,
            sar: None,
            bframes: false,
            cqp: false,
            qp: 23,
            multipass: false,
            spatial_aq: false,
            lookahead: None,
        };
        let result = Nvenc::with_signal(&probe, &Signal::default());
        if let Err(why) = &result {
            log::info!("no hardware AV1 Main 10 encoder: {why}");
        }
        result.is_ok()
    })
}

/// The answer of [`av1_hdr_available`], once asked.
static AV1_HDR_AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Whether [`av1_hdr_available`] has its answer yet (diagnostics and tests).
pub fn av1_hdr_probed() -> bool {
    AV1_HDR_AVAILABLE.get().is_some()
}

/// Whether [`av1_available`] has its answer yet (diagnostics and tests).
pub fn av1_probed() -> bool {
    AV1_AVAILABLE.get().is_some()
}

impl Nvenc {
    /// Open an encoder with the default BT.709 signal, or say why NVENC does not take this configuration.
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Self::with_signal(cfg, &Signal::default())
    }

    /// Open an encoder whose HEVC stream carries `signal` (colour description in the VUI, SEI messages
    /// on every IDR picture), or say why NVENC does not take this configuration. H.264 takes the
    /// default signal only.
    pub fn with_signal(cfg: &Config, signal: &Signal) -> Result<Self, String> {
        Self::open(cfg, signal, false)
    }

    /// Open an 8-bit encoder that takes straight RGBA8 pictures ([`Nvenc::encode_rgba`]) and converts
    /// them to 4:2:0 on the GPU, or say why not (Main 10, or a driver that refuses RGB input).
    pub fn with_rgba_input(cfg: &Config, signal: &Signal) -> Result<Self, String> {
        if cfg.profile == Profile::HevcMain10 || cfg.profile == Profile::Av1Main10 {
            return Err("RGBA input is 8-bit only".into());
        }
        Self::open(cfg, signal, true)
    }

    fn open(cfg: &Config, signal: &Signal, rgba_input: bool) -> Result<Self, String> {
        let (w, h) = (cfg.width, cfg.height);
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
            return Err(format!("{w}x{h}: NVENC needs even dimensions"));
        }
        if cfg.fps.0 == 0 || cfg.fps.1 == 0 {
            return Err("frame rate".into());
        }
        let codec = cfg.profile.codec();
        if codec == Codec::Av1 && !cfg!(target_os = "windows") {
            return Err("AV1 NVENC encoding is only supported on Windows".into());
        }
        if codec == Codec::H264 && *signal != Signal::default() {
            return Err("H.264 here is BT.709 without SEI messages".into());
        }
        let level = match (codec, cfg.level) {
            (Codec::Hevc, Some(l)) => Some(hevc::level_code(l).ok_or_else(|| format!("{}.{} is not an HEVC level", l / 10, l % 10))?),
            // left to itself NVENC answers a bitrate above its chosen level's Main tier limit with the
            // High tier, which many hardware decoders refuse: pick the lowest Main tier level instead
            (Codec::Hevc, None) => {
                let max_kbps = if cfg.cbr { cfg.bitrate_kbps } else { cfg.max_bitrate_kbps.max(cfg.bitrate_kbps) };
                hevc::main_tier_level(w, h, cfg.fps, max_kbps).and_then(hevc::level_code)
            }
            (Codec::Av1, _) => None,
            (_, l) => l,
        };
        let mut session = Session::open()?;
        let caps = session.caps(codec)?;
        check_caps(&caps, cfg)?;
        if w < caps.min_size.0 || h < caps.min_size.1 || w > caps.max_size.0 || h > caps.max_size.1 {
            return Err(format!("{w}x{h} is outside NVENC's {}x{} - {}x{}", caps.min_size.0, caps.min_size.1, caps.max_size.0, caps.max_size.1));
        }
        // NVENC wants a GOP longer than the B-frame pattern: HEVC/AV1 with a keyframe every one or two
        // pictures is simply written without B-frames (H.264 keeps declining those, to the software encoder)
        let room_for_bframes = codec == Codec::H264 || cfg.keyint > 2;
        let bframes = u32::from(cfg.bframes && cfg.profile != Profile::Baseline && caps.max_bframes >= 1 && room_for_bframes);
        let max_lookahead = 31u32.saturating_sub(bframes);
        let lookahead = if caps.lookahead {
            cfg.lookahead.filter(|&la| la > 0).map(|la| la.clamp(1, max_lookahead))
        } else {
            if cfg.lookahead.is_some_and(|la| la > 0) {
                log::info!("NVENC GPU does not support lookahead for {codec:?}; continuing without lookahead");
            }
            None
        };
        let ten_bit = cfg.profile == Profile::HevcMain10 || cfg.profile == Profile::Av1Main10;
        let av1_metadata = if codec == Codec::Av1 { av1::hdr_metadata(signal)? } else { Vec::new() };
        let mut params = Params {
            codec,
            width: w,
            height: h,
            fps: cfg.fps,
            bitrate: cfg.bitrate_kbps.max(1),
            max_bitrate: cfg.max_bitrate_kbps,
            cbr: cfg.cbr,
            cqp: cfg.cqp,
            qp: cfg.qp,
            multipass: cfg.multipass,
            spatial_aq: cfg.spatial_aq,
            lookahead,
            gop: cfg.keyint.max(1),
            profile: match cfg.profile {
                Profile::Baseline => 0,
                Profile::Main | Profile::HevcMain | Profile::HevcMain10 | Profile::Av1Main | Profile::Av1Main10 => 1,
                Profile::High => 2,
            },
            ten_bit,
            rgba_input,
            signal: signal.clone(),
            level,
            sar: cfg.sar,
            bframes,
        };
        if codec == Codec::Av1 {
            params.signal.sei.clear();
        }
        let ring = if let Some(la) = lookahead
            && !cfg.cqp
        {
            (la as usize + 8).max(RING)
        } else {
            RING
        };
        session.initialize(&params, ring)?;
        let params = session.sequence_params()?;
        let (vps, sps, pps, hvcc, av1c) = match codec {
            Codec::H264 => {
                let (sps, pps) = split_parameter_sets(&params)?;
                (Vec::new(), sps, pps, None, None)
            }
            Codec::Hevc => {
                let (vps, sps, pps) = split_hevc_parameter_sets(&params)?;
                // validated now: a stream whose parameter sets we cannot describe is a declined export
                let record = hevc::hevc_config(&vps, &sps, &pps, (w, h), if ten_bit { 10 } else { 8 })?;
                (vps, sps, pps, Some(record), None)
            }
            Codec::Av1 => {
                let record = av1::av1_config(&params, ten_bit)?;
                (Vec::new(), Vec::new(), Vec::new(), None, Some(record))
            }
        };
        let slots = session.slots();
        Ok(Self {
            session,
            codec,
            vps,
            sps,
            pps,
            hvcc,
            av1c,
            av1_metadata,
            delay: bframes,
            free: (0..slots).rev().collect(),
            pending: VecDeque::new(),
            ready: 0,
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            gpu_fallback_packet: None,
            emitted: 0,
            size: (w, h),
            ten_bit,
            rgba_input,
        })
    }

    /// The codec this encoder writes.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// The sequence and picture parameter sets (NAL units without start codes).
    pub fn parameter_sets(&self) -> (&[u8], &[u8]) {
        (&self.sps, &self.pps)
    }

    /// The video parameter set (HEVC; empty for H.264 and AV1).
    pub fn vps(&self) -> &[u8] {
        &self.vps
    }

    /// The `hvcC` record of an HEVC stream (`None` for H.264 and AV1).
    pub fn hevc_config(&self) -> Option<&HevcConfig> {
        self.hvcc.as_ref()
    }

    /// The `av1C` record of an AV1 stream (`None` for H.264 and HEVC).
    pub fn av1_config(&self) -> Option<&Av1Config> {
        self.av1c.as_ref()
    }

    /// Frames the decoding time runs behind the presentation time (B-frame reordering).
    pub fn delay(&self) -> u32 {
        self.delay
    }

    /// Whether this encoder takes 10-bit pictures ([`Nvenc::encode_10`]) instead of 8-bit ones ([`Nvenc::encode`]).
    pub fn is_ten_bit(&self) -> bool {
        self.ten_bit
    }

    /// Whether this encoder takes packed RGBA pictures ([`Nvenc::encode_rgba`]) instead of planar ones.
    pub fn takes_rgba(&self) -> bool {
        self.rgba_input
    }

    /// Encode picture `index` from straight RGBA8 (`w * 4` bytes per row, alpha ignored); NVENC
    /// converts it to 4:2:0 with the stream's matrix. The pictures that came out, as for
    /// [`Nvenc::encode`]. An error for an encoder opened without [`Nvenc::with_rgba_input`].
    pub fn encode_rgba(&mut self, rgba: &[u8], index: u64) -> Result<Vec<Packet>, String> {
        if !self.rgba_input {
            return Err("an RGBA picture for a planar-input encoder".into());
        }
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        if rgba.len() < w.saturating_mul(h).saturating_mul(4) {
            return Err("the picture is smaller than the encoder's size".into());
        }
        self.submit_picture(index, |l| fill_rgba(l, rgba, w, h))
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn encode_gpu_rgba(&mut self, frame: &gpu::Frame, index: u64) -> Option<Result<Vec<Packet>, String>> {
        let (slot, oldest) = match self.reserve_slot() {
            Ok(slot) => slot,
            Err(error) => return Some(Err(error)),
        };
        if let Err(error) = self.session.prepare_gpu(slot, frame) {
            if self.session.gpu_slot_is_mapped(slot) {
                return Some(Err(error));
            }
            log::info!("NVENC GPU input unavailable for this export: {error}");
            self.gpu_fallback_packet = oldest;
            self.free.push(slot);
            return None;
        }
        Some(self.session.submit_gpu(slot, index).map(|submitted| {
            self.queue_slot(slot, submitted);
            oldest.into_iter().collect()
        }))
    }

    /// Encode picture `index` from planar 8-bit 4:2:0 (`u`, `v` at half size, rows `w` and `w / 2` bytes).
    /// Returns the pictures that came out (usually the oldest; none while the ring fills). An error
    /// for a Main 10 encoder.
    pub fn encode(&mut self, y: &[u8], u: &[u8], v: &[u8], index: u64) -> Result<Vec<Packet>, String> {
        if self.ten_bit {
            return Err("an 8-bit picture for a Main 10 encoder".into());
        }
        if self.rgba_input {
            return Err("a planar picture for an RGBA-input encoder".into());
        }
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let (luma, chroma) = (w.saturating_mul(h), (w / 2).saturating_mul(h / 2));
        if y.len() < luma || u.len() < chroma || v.len() < chroma {
            return Err("the picture is smaller than the encoder's size".into());
        }
        self.submit_picture(index, |l| fill_nv12(l, y, u, v, w, h))
    }

    /// Submit limited-range 8-bit NV12 directly from mapped GPU rows. The caller
    /// keeps the mapping alive for this call only. Padding is never sent to NVENC.
    pub fn encode_nv12(&mut self, frame: &craft_video::h264::Nv12Frame<'_>, index: u64) -> Result<Vec<Packet>, String> {
        if self.ten_bit || self.rgba_input {
            return Err("NV12 needs an 8-bit planar-input encoder".into());
        }
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        if !valid_nv12(frame, w, h) {
            return Err("invalid NV12 plane lengths or strides".into());
        }
        self.submit_picture(index, |l| copy_nv12(l, frame, w, h))
    }

    /// Encode picture `index` from planar 10-bit 4:2:0 (code values 0..=1023 in `u16`, `u`, `v` at
    /// half size). The pictures that came out, as for [`Nvenc::encode`]. An error for a Main encoder.
    pub fn encode_10(&mut self, y: &[u16], u: &[u16], v: &[u16], index: u64) -> Result<Vec<Packet>, String> {
        if !self.ten_bit {
            return Err("a 10-bit picture for a Main (8-bit) encoder".into());
        }
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let (luma, chroma) = (w.saturating_mul(h), (w / 2).saturating_mul(h / 2));
        if y.len() < luma || u.len() < chroma || v.len() < chroma {
            return Err("the picture is smaller than the encoder's size".into());
        }
        self.submit_picture(index, |l| fill_p010(l, y, u, v, w, h))
    }

    fn submit_picture(&mut self, index: u64, fill: impl FnOnce(Locked<'_>)) -> Result<Vec<Packet>, String> {
        self.submit_using(|session, slot| session.submit(slot, index, fill))
    }

    fn submit_using(&mut self, submit: impl FnOnce(&mut Session, usize) -> Result<Submitted, String>) -> Result<Vec<Packet>, String> {
        let (slot, oldest) = self.reserve_slot()?;
        let mut out = Vec::new();
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        out.extend(self.gpu_fallback_packet.take());
        out.extend(oldest);
        let st = submit(&mut self.session, slot);
        let st = match st {
            Ok(s) => s,
            Err(e) => {
                self.free.push(slot);
                return Err(e);
            }
        };
        self.queue_slot(slot, st);
        Ok(out)
    }

    fn reserve_slot(&mut self) -> Result<(usize, Option<Packet>), String> {
        if let Some(slot) = self.free.pop() {
            return Ok((slot, None));
        }
        if self.ready == 0 {
            return Err("the encoder holds more pictures than it can".into());
        }
        let oldest = self.read_oldest()?;
        Ok((self.free.pop().ok_or("no free encoder buffer")?, Some(oldest)))
    }

    fn queue_slot(&mut self, slot: usize, submitted: Submitted) {
        self.pending.push_back(slot);
        if submitted == Submitted::Ready {
            self.ready = self.pending.len();
        }
    }

    /// Finish the stream: every picture still inside comes out.
    pub fn flush(&mut self) -> Result<Vec<Packet>, String> {
        if !self.pending.is_empty() {
            self.session.end_of_stream()?;
            self.ready = self.pending.len();
        }
        let mut out = Vec::new();
        while self.ready > 0 {
            out.push(self.read_oldest()?);
        }
        // A declined GPU picture may have freed a slot by reading the oldest accepted packet.
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        if let Some(oldest) = self.gpu_fallback_packet.take() {
            out.insert(0, oldest);
        }
        Ok(out)
    }

    fn read_oldest(&mut self) -> Result<Packet, String> {
        let slot = self.pending.pop_front().ok_or("no picture in flight")?;
        self.ready = self.ready.saturating_sub(1);
        let r = self.session.read(slot);
        self.free.push(slot);
        let o = r?;
        let key = o.pic_type == ffi::NV_ENC_PIC_TYPE_IDR;
        let data = match self.codec {
            Codec::Av1 if key && !self.av1_metadata.is_empty() => av1::insert_metadata(&o.data, &self.av1_metadata)?,
            Codec::Av1 => o.data,
            Codec::H264 | Codec::Hevc => annex_b_to_length_prefixed_for(self.codec, &o.data)?,
        };
        let k = self.emitted;
        self.emitted = self.emitted.saturating_add(1);
        let pts = i64::try_from(o.pts).unwrap_or(i64::MAX);
        Ok(Packet { data, key, pts, dts: k.saturating_sub(i64::from(self.delay)) })
    }
}

fn valid_nv12(frame: &craft_video::h264::Nv12Frame<'_>, w: usize, h: usize) -> bool {
    let fits = |stride: usize, rows: usize, len: usize| {
        stride >= w && rows.checked_sub(1).and_then(|n| n.checked_mul(stride)).and_then(|n| n.checked_add(w)).is_some_and(|n| n <= len)
    };
    w > 0 && w.is_multiple_of(2) && h.is_multiple_of(2) && fits(frame.y_stride, h, frame.y.len()) && fits(frame.uv_stride, h / 2, frame.uv.len())
}

fn copy_nv12(l: Locked<'_>, frame: &craft_video::h264::Nv12Frame<'_>, w: usize, h: usize) {
    // The session checks the destination pitch. The final input row may omit padding.
    let rows = frame.y.chunks(frame.y_stride).take(h).chain(frame.uv.chunks(frame.uv_stride).take(h / 2));
    for (src, dst) in rows.zip(l.data.chunks_exact_mut(l.pitch)) {
        if let (Some(row), Some(out)) = (src.get(..w), dst.get_mut(..w)) {
            out.copy_from_slice(row);
        }
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
impl Drop for Nvenc {
    fn drop(&mut self) {
        // Cancellation must drain pictures before destroying mapped GPU slots.
        if self.session.has_mapped_gpu_inputs() {
            let _ = self.flush();
        }
    }
}

/// Copy planar 4:2:0 into an NV12 input buffer.
fn fill_nv12(l: Locked<'_>, y: &[u8], u: &[u8], v: &[u8], w: usize, h: usize) {
    let pitch = l.pitch;
    let (luma, chroma) = l.data.split_at_mut((pitch * h).min(l.data.len()));
    if w == 0 || pitch == 0 {
        return;
    }
    for (row, dst) in y.chunks_exact(w).zip(luma.chunks_exact_mut(pitch)).take(h) {
        // `submit` rejects a pitch narrower than a row; a short row is skipped, never overrun
        if let Some(d) = dst.get_mut(..w) {
            d.copy_from_slice(row);
        }
    }
    let cw = w / 2;
    if cw == 0 {
        return;
    }
    for ((ur, vr), dst) in u.chunks_exact(cw).zip(v.chunks_exact(cw)).zip(chroma.chunks_exact_mut(pitch)).take(h / 2) {
        let Some(dst) = dst.get_mut(..w) else { continue };
        for (([du, dv], a), b) in dst.as_chunks_mut::<2>().0.iter_mut().zip(ur).zip(vr) {
            *du = *a;
            *dv = *b;
        }
    }
}

/// Copy straight RGBA8 rows into an ABGR input buffer (the same byte order: R, G, B, A). A row the
/// pitch cannot hold is skipped, never overrun.
fn fill_rgba(l: Locked<'_>, rgba: &[u8], w: usize, h: usize) {
    let row = w.saturating_mul(4);
    if row == 0 || l.pitch == 0 {
        return;
    }
    for (src, dst) in rgba.chunks_exact(row).zip(l.data.chunks_mut(l.pitch)).take(h) {
        if let Some(d) = dst.get_mut(..row) {
            d.copy_from_slice(src);
        }
    }
}

/// Copy planar 10-bit 4:2:0 into a P010 input buffer: each sample is a little-endian `u16` with the
/// 10-bit code in its high bits (`code << 6`), the chroma plane interleaved (Cb, Cr) after the luma rows,
/// `pitch` in bytes. Codes above 10 bits are masked; a row the pitch cannot hold is skipped, never overrun.
fn fill_p010(l: Locked<'_>, y: &[u16], u: &[u16], v: &[u16], w: usize, h: usize) {
    let pitch = l.pitch;
    let (luma, chroma) = l.data.split_at_mut(pitch.saturating_mul(h).min(l.data.len()));
    if w == 0 || pitch == 0 {
        return;
    }
    let code = |c: u16| ((c & 0x3ff) << 6).to_le_bytes();
    for (row, dst) in y.chunks_exact(w).zip(luma.chunks_exact_mut(pitch)).take(h) {
        let Some(dst) = dst.get_mut(..w.saturating_mul(2)) else { continue };
        for (d, c) in dst.as_chunks_mut::<2>().0.iter_mut().zip(row) {
            *d = code(*c);
        }
    }
    let cw = w / 2;
    if cw == 0 {
        return;
    }
    for ((ur, vr), dst) in u.chunks_exact(cw).zip(v.chunks_exact(cw)).zip(chroma.chunks_exact_mut(pitch)).take(h / 2) {
        let Some(dst) = dst.get_mut(..w.saturating_mul(2)) else { continue };
        for ((d, a), b) in dst.as_chunks_mut::<4>().0.iter_mut().zip(ur).zip(vr) {
            let ([u0, u1], [v0, v1]) = (code(*a), code(*b));
            *d = [u0, u1, v0, v1];
        }
    }
}

/// Why this GPU's encoder cannot take `cfg` (beyond its size limits), or `Ok`: Main 10 needs 10-bit support.
fn check_caps(caps: &Caps, cfg: &Config) -> Result<(), String> {
    if (cfg.profile == Profile::HevcMain10 || cfg.profile == Profile::Av1Main10) && !caps.ten_bit {
        return Err("this GPU's encoder has no 10-bit (Main 10) support".into());
    }
    Ok(())
}

/// The NAL units of an Annex B byte stream (start codes `00 00 01` / `00 00 00 01`).
pub fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while let Some(w) = data.get(i..i.saturating_add(3)) {
        if w == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map_or(data.len(), |n| n.saturating_sub(3));
        // trailing zero bytes belong to the next start code (4-byte form) or are padding
        while e > s && data.get(e - 1) == Some(&0) {
            e -= 1;
        }
        if let Some(n) = data.get(s..e).filter(|n| !n.is_empty()) {
            out.push(n);
        }
    }
    out
}

/// Annex B to 4-byte length-prefixed NAL units, dropping parameter sets (they live in the `avcC`)
/// and access unit delimiters. Errors on a stream without NAL units.
pub fn annex_b_to_length_prefixed(data: &[u8]) -> Result<Vec<u8>, String> {
    annex_b_to_length_prefixed_for(Codec::H264, data)
}

/// The NAL unit type of a NAL unit (`None` when it is too short to have a header).
pub fn nal_type(codec: Codec, nal: &[u8]) -> Option<u8> {
    match codec {
        Codec::H264 => nal.first().map(|b| b & 0x1f),
        // two header bytes: forbidden_zero_bit, nal_unit_type (6), layer id (6), temporal id plus 1 (3)
        Codec::Hevc => match nal {
            [b, _, ..] => Some((b >> 1) & 0x3f),
            _ => None,
        },
        // AV1 uses OBUs, not NAL units.
        Codec::Av1 => None,
    }
}

/// [`annex_b_to_length_prefixed`] for a codec: H.264 drops SPS / PPS / AUD (types 7 to 9); HEVC drops
/// VPS / SPS / PPS / AUD (32 to 35) and end-of-sequence / end-of-bitstream markers (36, 37), since
/// the file is one coded video sequence. A NAL unit too short for its header is dropped.
pub fn annex_b_to_length_prefixed_for(codec: Codec, data: &[u8]) -> Result<Vec<u8>, String> {
    let nals = annex_b_nals(data);
    if nals.is_empty() {
        return Err("the encoder produced no NAL units".into());
    }
    let mut out = Vec::with_capacity(data.len());
    for n in nals {
        let dropped = match (codec, nal_type(codec, n)) {
            (Codec::Av1, _) => false,
            (_, None) => true,
            (Codec::H264, Some(t)) => matches!(t, 7..=9),
            (Codec::Hevc, Some(t)) => matches!(t, 32..=37),
        };
        if dropped {
            continue;
        }
        let len = u32::try_from(n.len()).map_err(|_| "a NAL unit longer than 4 GiB".to_string())?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(n);
    }
    if out.is_empty() {
        return Err("the encoder produced no picture data".into());
    }
    Ok(out)
}

/// The SPS and PPS NAL units of an Annex B byte string.
pub fn split_parameter_sets(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let nals = annex_b_nals(data);
    let find = |t: u8| nals.iter().find(|n| n.first().is_some_and(|b| b & 0x1f == t)).map(|n| n.to_vec());
    match (find(7), find(8)) {
        (Some(s), Some(p)) => Ok((s, p)),
        _ => Err("the encoder returned no SPS / PPS".into()),
    }
}

/// The VPS, SPS and PPS NAL units of an Annex B byte string from an HEVC encoder.
pub fn split_hevc_parameter_sets(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), String> {
    let nals = annex_b_nals(data);
    let find = |t: u8| nals.iter().find(|n| nal_type(Codec::Hevc, n) == Some(t)).map(|n| n.to_vec());
    match (find(32), find(33), find(34)) {
        (Some(v), Some(s), Some(p)) => Ok((v, s, p)),
        _ => Err("the encoder returned no VPS / SPS / PPS".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annex_b_with_both_start_code_forms() {
        let s = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9, 0];
        let n = annex_b_nals(&s);
        assert_eq!(n, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]);
        assert_eq!(annex_b_to_length_prefixed(&s).unwrap(), [0, 0, 0, 3, 0x65, 9, 9]);
        assert_eq!(split_parameter_sets(&s).unwrap(), (vec![0x67, 1, 2], vec![0x68, 3]));
    }

    #[test]
    fn hostile_streams_are_errors() {
        for s in [&[][..], &[0, 0, 1], &[1, 2, 3], &[0, 0, 1, 0x09, 0xf0], &[0, 0, 0, 1, 0x67, 1]] {
            assert!(annex_b_to_length_prefixed(s).is_err(), "{s:?}");
        }
        assert!(split_parameter_sets(&[0, 0, 1, 0x65, 1]).is_err());
    }

    #[test]
    fn nv12_is_interleaved_chroma_after_luma_rows() {
        let (w, h, pitch) = (4usize, 2usize, 8usize);
        let y: Vec<u8> = (0..8).collect();
        let (u, v) = (vec![100, 101], vec![200, 201]);
        let mut buf = vec![0u8; pitch * h * 3 / 2];
        fill_nv12(Locked { data: &mut buf, pitch }, &y, &u, &v, w, h);
        assert_eq!(&buf[..4], &[0, 1, 2, 3]);
        assert_eq!(&buf[pitch..pitch + 4], &[4, 5, 6, 7]);
        assert_eq!(&buf[pitch * h..pitch * h + 4], &[100, 200, 101, 201]);
    }

    #[test]
    fn nv12_ignores_row_padding_and_rejects_truncated_maps() {
        use craft_video::h264::Nv12Frame;
        let y = [1, 2, 99, 3, 4, 99, 5, 6, 99, 7, 8];
        let uv = [9, 10, 99, 99, 11, 12];
        let frame = Nv12Frame { y: &y, uv: &uv, y_stride: 3, uv_stride: 4 };
        assert!(valid_nv12(&frame, 2, 4));
        let mut buf = [0; 24];
        copy_nv12(Locked { data: &mut buf, pitch: 4 }, &frame, 2, 4);
        assert_eq!(buf, [1, 2, 0, 0, 3, 4, 0, 0, 5, 6, 0, 0, 7, 8, 0, 0, 9, 10, 0, 0, 11, 12, 0, 0]);
        assert!(!valid_nv12(&Nv12Frame { uv: &uv[..5], ..frame }, 2, 4));
        assert!(!valid_nv12(&Nv12Frame { y_stride: usize::MAX, ..frame }, 2, 4));
        assert!(!valid_nv12(&Nv12Frame { uv_stride: 1, ..frame }, 2, 4));
    }

    #[test]
    fn nv12_never_writes_past_a_narrow_pitch() {
        // a driver pitch narrower than the row (rejected by `submit`) must not panic here either
        let (w, h, pitch) = (8usize, 4usize, 4usize);
        let y = vec![7u8; w * h];
        let (u, v) = (vec![1u8; w * h / 4], vec![2u8; w * h / 4]);
        let mut buf = vec![0u8; pitch * h * 3 / 2];
        fill_nv12(Locked { data: &mut buf, pitch }, &y, &u, &v, w, h);
        // and empty or zero-sized inputs
        fill_nv12(Locked { data: &mut [], pitch: 0 }, &[], &[], &[], 0, 0);
        fill_nv12(Locked { data: &mut buf, pitch }, &[1], &[], &[], 1, 1);
    }

    #[test]
    fn p010_is_shifted_little_endian_with_interleaved_chroma_in_bytes() {
        let (w, h, pitch) = (4usize, 2usize, 12usize); // 2 bytes per sample + 4 bytes of padding
        let y: Vec<u16> = vec![0, 1, 64, 1023, 940, 512, 4, 1019];
        let (u, v) = (vec![512, 960], vec![64, 1023]);
        let mut buf = vec![0xAAu8; pitch * h * 3 / 2];
        fill_p010(Locked { data: &mut buf, pitch }, &y, &u, &v, w, h);
        let sample = |at: usize| u16::from_le_bytes([buf[at], buf[at + 1]]);
        assert_eq!((0..4).map(|x| sample(x * 2)).collect::<Vec<_>>(), vec![0, 1 << 6, 64 << 6, 1023 << 6]);
        assert_eq!((0..4).map(|x| sample(pitch + x * 2)).collect::<Vec<_>>(), vec![940 << 6, 512 << 6, 4 << 6, 1019 << 6]);
        // chroma after pitch * h bytes: Cb Cr Cb Cr
        let c = pitch * h;
        assert_eq!((0..4).map(|x| sample(c + x * 2)).collect::<Vec<_>>(), vec![512 << 6, 64 << 6, 960 << 6, 1023 << 6]);
        // the low 6 bits of every sample are zero and the padding is untouched
        assert!((0..4).all(|x| sample(x * 2) & 0x3f == 0));
        assert_eq!(&buf[8..12], &[0xAA; 4]);
        // a code beyond 10 bits is masked, not shifted into the next field
        let mut b2 = vec![0u8; pitch * h * 3 / 2];
        fill_p010(Locked { data: &mut b2, pitch }, &[0xFFFF; 8], &[0xFFFF; 2], &[0xFFFF; 2], w, h);
        assert_eq!(u16::from_le_bytes([b2[0], b2[1]]), 1023 << 6);
    }

    #[test]
    fn p010_never_writes_past_a_narrow_pitch_or_short_buffer() {
        // a pitch narrower than 2 bytes per pixel (rejected by `submit`) must not panic here either
        let (w, h) = (8usize, 4usize);
        for pitch in [0usize, 1, 7, 8, 15, 16] {
            let mut buf = vec![0u8; pitch * h * 3 / 2];
            let y = vec![1000u16; w * h];
            let (u, v) = (vec![500u16; w * h / 4], vec![600u16; w * h / 4]);
            fill_p010(Locked { data: &mut buf, pitch }, &y, &u, &v, w, h);
        }
        // empty and short inputs, a buffer shorter than the pitch says
        fill_p010(Locked { data: &mut [], pitch: 0 }, &[], &[], &[], 0, 0);
        fill_p010(Locked { data: &mut [0u8; 5], pitch: 64 }, &[1; 64], &[1; 16], &[1; 16], 8, 8);
        let mut buf = vec![0u8; 64];
        fill_p010(Locked { data: &mut buf, pitch: 16 }, &[1], &[], &[], 1, 1);
    }

    #[test]
    fn main_10_needs_a_gpu_with_10_bit_support() {
        let cfg = |profile| Config {
            width: 640,
            height: 360,
            fps: (24, 1),
            bitrate_kbps: 1000,
            max_bitrate_kbps: 1500,
            cbr: false,
            keyint: 24,
            profile,
            level: None,
            sar: None,
            bframes: false,
            ..Default::default()
        };
        let caps = |ten_bit| Caps { ten_bit, lookahead: true, max_bframes: 2, min_size: (130, 128), max_size: (8192, 8192) };
        assert!(check_caps(&caps(true), &cfg(Profile::HevcMain10)).is_ok());
        let e = check_caps(&caps(false), &cfg(Profile::HevcMain10)).unwrap_err();
        assert!(e.contains("10-bit"), "{e}");
        for p in [Profile::HevcMain, Profile::Main, Profile::High, Profile::Baseline] {
            assert!(check_caps(&caps(false), &cfg(p)).is_ok(), "{p:?} does not need 10-bit");
        }
    }

    #[test]
    fn empty_nal_units_are_skipped() {
        assert!(annex_b_nals(&[0, 0, 1, 0, 0, 1]).is_empty());
        assert!(annex_b_to_length_prefixed(&[0, 0, 1, 0, 0, 0, 1]).is_err());
        assert!(split_parameter_sets(&[0, 0, 1]).is_err());
    }

    // HEVC NAL unit headers: type in bits 1..=6 of the first byte (VPS 0x40, SPS 0x42, PPS 0x44, AUD 0x46,
    // EOS 0x48, EOB 0x4a, IDR_W_RADL 0x26, IDR_N_LP 0x28, TRAIL_R 0x02, prefix SEI 0x4e, suffix SEI 0x50)
    #[test]
    fn hevc_nal_types_come_from_the_second_header_bit_range() {
        assert_eq!(nal_type(Codec::Hevc, &[0x40, 0x01]), Some(32));
        assert_eq!(nal_type(Codec::Hevc, &[0x26, 0x01, 9]), Some(19));
        assert_eq!(nal_type(Codec::Hevc, &[0x28, 0x01]), Some(20));
        assert_eq!(nal_type(Codec::Hevc, &[0x4e, 0x01]), Some(39));
        assert_eq!(nal_type(Codec::Hevc, &[0x50, 0x01]), Some(40));
        // the H.264 reading of the same bytes is different (and wrong for HEVC)
        assert_eq!(nal_type(Codec::H264, &[0x28, 0x01]), Some(8));
        // no header, no type
        assert_eq!(nal_type(Codec::Hevc, &[]), None);
        assert_eq!(nal_type(Codec::Hevc, &[0x40]), None);
        assert_eq!(nal_type(Codec::H264, &[]), None);
    }

    #[test]
    fn hevc_samples_keep_slices_and_sei_and_lose_parameter_sets_and_delimiters() {
        let s = [
            &[0, 0, 0, 1, 0x46, 0x01, 0x50][..], // AUD
            &[0, 0, 0, 1, 0x40, 0x01, 1, 2],     // VPS
            &[0, 0, 0, 1, 0x42, 0x01, 3],        // SPS
            &[0, 0, 1, 0x44, 0x01, 4],           // PPS
            &[0, 0, 1, 0x4e, 0x01, 5, 5],        // prefix SEI
            &[0, 0, 0, 1, 0x28, 0x01, 6, 6, 6],  // IDR_N_LP: its header byte is 0x28, a PPS to an H.264 reader
            &[0, 0, 1, 0x26, 0x01, 7],           // IDR_W_RADL
            &[0, 0, 1, 0x02, 0x01, 8],           // TRAIL_R
            &[0, 0, 1, 0x50, 0x01, 9],           // suffix SEI
            &[0, 0, 1, 0x48, 0x01],              // end of sequence
            &[0, 0, 1, 0x4a, 0x01],              // end of bitstream
        ]
        .concat();
        let out = annex_b_to_length_prefixed_for(Codec::Hevc, &s).unwrap();
        let expected: Vec<u8> = [
            &[0, 0, 0, 4, 0x4e, 0x01, 5, 5][..],
            &[0, 0, 0, 5, 0x28, 0x01, 6, 6, 6],
            &[0, 0, 0, 3, 0x26, 0x01, 7],
            &[0, 0, 0, 3, 0x02, 0x01, 8],
            &[0, 0, 0, 3, 0x50, 0x01, 9],
        ]
        .concat();
        assert_eq!(out, expected);
        // the same stream read as H.264 loses and keeps the wrong NAL units
        assert_ne!(annex_b_to_length_prefixed(&s).unwrap(), expected);
    }

    #[test]
    fn hevc_parameter_sets_are_found_by_type() {
        let s = [0, 0, 0, 1, 0x40, 0x01, 1, 0, 0, 0, 1, 0x42, 0x01, 2, 0, 0, 1, 0x44, 0x01, 3, 0, 0, 1, 0x26, 0x01, 4];
        assert_eq!(split_hevc_parameter_sets(&s).unwrap(), (vec![0x40, 1, 1], vec![0x42, 1, 2], vec![0x44, 1, 3]));
        // an H.264 SPS / PPS pair has none of them; one missing is an error
        assert!(split_hevc_parameter_sets(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3]).is_err());
        assert!(split_hevc_parameter_sets(&[0, 0, 0, 1, 0x40, 0x01, 1, 0, 0, 1, 0x42, 0x01, 2]).is_err());
    }

    #[test]
    fn hostile_hevc_streams_are_errors() {
        // empty, no start code, only parameter sets / delimiters / markers, one-byte NAL units
        for s in [
            &[][..],
            &[0, 0, 1],
            &[1, 2, 3],
            &[0, 0, 1, 0x46, 0x01, 0x50],
            &[0, 0, 0, 1, 0x40, 0x01],
            &[0, 0, 1, 0x26],
            &[0, 0, 1, 0x48, 0x01],
            &[0, 0, 1, 0xff],
        ] {
            assert!(annex_b_to_length_prefixed_for(Codec::Hevc, s).is_err(), "{s:?}");
        }
        // truncated slices are kept as they are (the decoder reports them), never panic
        assert!(annex_b_to_length_prefixed_for(Codec::Hevc, &[0, 0, 1, 0x26, 0x01]).is_ok());
        assert!(split_hevc_parameter_sets(&[]).is_err());
        assert!(split_hevc_parameter_sets(&[0, 0, 1, 0x40]).is_err());
    }

    #[test]
    fn the_hevc_profile_picks_the_hevc_codec() {
        assert_eq!(Profile::HevcMain.codec(), Codec::Hevc);
        assert_eq!(Profile::HevcMain10.codec(), Codec::Hevc);
        for p in [Profile::Baseline, Profile::Main, Profile::High] {
            assert_eq!(p.codec(), Codec::H264);
        }
    }

    /// The retry window starts when the probe ANSWERED, not when it was asked: a probe that took
    /// longer than the window is remembered for a full window after it was given, instead of
    /// being stale the moment it is written.
    ///
    /// The check compares the timestamps rather than the clock: the probe says when it was asked
    /// and when it had answered, and the answer must be remembered from the second of those.
    #[test]
    fn the_retry_window_starts_when_the_probe_answered() {
        let answer = ProbeAnswer { answer: std::sync::Mutex::new(None), retry: std::time::Duration::from_secs(60) };
        let mut asked_at = None;
        let mut answered_at = None;
        assert!(!answer.get(|| {
            let asked = std::time::Instant::now();
            asked_at = Some(asked);
            // The probe runs long enough that the clock has certainly ticked by the time it
            // answers, so "asked at" and "answered at" are certainly two different instants.
            // Without that the two can be the same instant, and the check below would pass
            // even with the old stamp - the assertion would be testing the clock rather than
            // the rule, which is what this test exists to prevent.
            let mut answered = asked;
            while answered == asked {
                answered = std::time::Instant::now();
            }
            answered_at = Some(answered);
            false
        }));
        let asked = asked_at.expect("the probe ran");
        let answered = answered_at.expect("the probe ran");
        let stored = answer.answer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = stored.expect("the failure is remembered").1;
        assert!(
            at >= answered,
            "the window starts when the probe answered, not when it was asked: the answer is remembered from {at:?}, \
             but the probe only answered at {answered:?} (it was asked at {asked:?})"
        );
    }

    /// A probe that succeeded is not asked again; one that failed is, so that a transient failure
    /// does not hide the format for the rest of the process.
    #[test]
    fn a_successful_probe_is_kept_and_a_failed_one_is_tried_again() {
        let answer = ProbeAnswer::with_no_retry();
        let mut calls = 0;
        assert!(answer.get(|| {
            calls += 1;
            true
        }));
        assert!(answer.get(|| {
            calls += 1;
            true
        }));
        assert_eq!(calls, 1, "a successful probe is not asked again");
        assert!(answer.answered());

        let answer = ProbeAnswer::with_no_retry();
        let mut calls = 0;
        assert!(!answer.get(|| {
            calls += 1;
            false
        }));
        assert!(!answer.get(|| {
            calls += 1;
            false
        }));
        assert_eq!(calls, 2, "a failed probe is tried again");
    }

    /// The same, with the window the production code uses rather than none: a failure is asked
    /// again once the window has passed. The test above uses a zero window, so it cannot see this.
    ///
    /// Neither half of this depends on the wall clock. The "inside the window" half uses the
    /// window the production code uses (60 s), which no scheduling delay can cross, and the "after
    /// the window" half starts from an answer that is already stale. A window short enough for a
    /// thread preemption to cross - or a sleep to reach it - would test the clock rather than the
    /// rule, and would pass on an idle machine and fail on a loaded one.
    #[test]
    fn a_failed_probe_is_asked_again_after_the_window() {
        // Inside the window the failure is remembered, and the probe is not asked again.
        let answer = ProbeAnswer { answer: std::sync::Mutex::new(None), retry: std::time::Duration::from_secs(60) };
        let mut calls = 0;
        assert!(!answer.get(|| {
            calls += 1;
            false
        }));
        assert!(!answer.get(|| {
            calls += 1;
            false
        }));
        assert_eq!(calls, 1, "a failure is remembered for the window");

        // After the window the probe is asked again. The answer is already older than the
        // window, so this does not depend on how long the machine takes to get here.
        let now = std::time::Instant::now();
        let (at, retry) = match now.checked_sub(std::time::Duration::from_secs(61)) {
            Some(old) => (old, std::time::Duration::from_secs(60)),
            // The clock has less than a minute of history - a machine that booted seconds ago.
            // A zero window makes any answer stale, which is the same case.
            None => (now, std::time::Duration::ZERO),
        };
        let answer = ProbeAnswer { answer: std::sync::Mutex::new(Some((false, at))), retry };
        let mut calls = 0;
        assert!(!answer.get(|| {
            calls += 1;
            false
        }));
        assert_eq!(calls, 1, "a failed probe is asked again after the window");
    }
}
