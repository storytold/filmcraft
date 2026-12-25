//! AMD AMF hardware video encoding integration (Windows).
//!
//! Provides H.264, HEVC (Main / Main 10 HDR), and AV1 (RDNA 3+) encoding on AMD Radeon graphics.

#[cfg(test)]
mod abi_tests;
pub mod export;
// The FFI stays inside this module (ADR 0001 rule 3): only the safe session types are exported.
#[allow(unsafe_code)]
mod ffi;
#[allow(unsafe_code)]
mod session;

use std::sync::{Once, OnceLock};

use filmcraft_export::ColorSignal;

pub use session::{Codec, Config, Packet, Profile, Session};
pub use session::{select_export_adapter, vulkan_luid};

pub fn handoff() -> filmcraft_gpu::export_renderer::Nv12Handoff<filmcraft_export::Yuv420Frame> {
    use filmcraft_export::Yuv420Frame;
    filmcraft_gpu::export_renderer::Nv12Handoff {
        device: session::device_frame,
        mapped: |linked, stride, bytes| if linked { Yuv420Frame::LinkedNv12 { stride, bytes } } else { Yuv420Frame::Nv12 { stride, bytes } },
    }
}

/// AMF and the renderer must agree on an explicitly selected Radeon.
pub fn selected() -> bool {
    crate::media_foundation::selected_vendor() == 0x1002
}

pub fn device_input_enabled() -> bool {
    selected() && device_input_requested()
}

fn device_input_requested() -> bool {
    filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_AMF_VULKAN") && filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_GPU_NV12")
}

static HEVC_AVAILABLE: OnceLock<bool> = OnceLock::new();
static HEVC_HDR_AVAILABLE: OnceLock<bool> = OnceLock::new();
static AV1_AVAILABLE: OnceLock<bool> = OnceLock::new();
static AV1_HDR_AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Whether AMD AMF hardware encoding is available on this system.
pub fn is_available() -> bool {
    hevc_available() || av1_available()
}

/// Whether this system has an AMD GPU with hardware HEVC encoding.
pub fn hevc_available() -> bool {
    *HEVC_AVAILABLE.get_or_init(|| {
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::HevcMain,
            signal: ColorSignal::default(),
        };
        let res = Session::open(&probe);
        if let Err(why) = &res {
            log::info!("no AMD AMF HEVC encoder: {why}");
        }
        res.is_ok()
    })
}

/// Whether this system has an AMD GPU with hardware HEVC Main 10 (HDR) encoding.
pub fn hevc_hdr_available() -> bool {
    *HEVC_HDR_AVAILABLE.get_or_init(|| {
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::HevcMain10,
            signal: ColorSignal::PQ,
        };
        let res = Session::open(&probe);
        if let Err(why) = &res {
            log::info!("no AMD AMF HEVC Main 10 encoder: {why}");
        }
        res.is_ok()
    })
}

/// Whether this system has an AMD GPU with hardware AV1 encoding.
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
            signal: ColorSignal::default(),
        };
        let res = Session::open(&probe);
        if let Err(why) = &res {
            log::info!("no AMD AMF AV1 encoder: {why}");
        }
        res.is_ok()
    })
}

/// Whether this system has an AMD GPU with hardware AV1 Main 10 (HDR) encoding.
pub fn av1_hdr_available() -> bool {
    *AV1_HDR_AVAILABLE.get_or_init(|| {
        let probe = Config {
            width: 640,
            height: 360,
            fps: (30, 1),
            bitrate_kbps: 2000,
            max_bitrate_kbps: 3000,
            cbr: false,
            keyint: 30,
            profile: Profile::Av1Main10,
            signal: ColorSignal::PQ,
        };
        let res = Session::open(&probe);
        if let Err(why) = &res {
            log::info!("no AMD AMF AV1 Main 10 encoder: {why}");
        }
        res.is_ok()
    })
}

/// Warm the HEVC probes ahead of time in a background thread.
pub fn warm_hevc_probe() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("amf-hevc-probe".into()).spawn(|| {
            let _ = std::panic::catch_unwind(hevc_available);
            let _ = std::panic::catch_unwind(hevc_hdr_available);
        });
        if let Err(e) = spawned {
            log::info!("AMD AMF HEVC probe thread not started: {e}");
        }
    });
}

/// Warm the AV1 probes ahead of time in a background thread.
pub fn warm_av1_probe() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("amf-av1-probe".into()).spawn(|| {
            let _ = std::panic::catch_unwind(av1_available);
            let _ = std::panic::catch_unwind(av1_hdr_available);
        });
        if let Err(e) = spawned {
            log::info!("AMD AMF AV1 probe thread not started: {e}");
        }
    });
}
