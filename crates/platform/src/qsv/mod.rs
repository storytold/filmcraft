//! Hardware video encoding on Intel GPUs (Intel Quick Sync Video) via Media Foundation transforms.
//!
//! Provides hardware-accelerated H.264, HEVC (Main and Main 10 HDR), and AV1 export on Intel
//! integrated (Iris Xe, UHD) and discrete graphics (Arc A-series, B-series). HEVC Main 10 is
//! refused on device IDs 0x1900-0x193F, 0x5900-0x593F, 0x3E00-0x3EFF, 0x8700-0x87FF and
//! 0x9B00-0x9BFF (Skylake to Comet Lake), whose drivers can crash while encoding it.

pub(crate) mod device;
pub mod export;
pub(crate) mod session;

use std::sync::OnceLock;

use self::device::IntelGpu;
pub use self::device::{INTEL_VENDOR_ID, IntelAdapterInfo};
pub use self::session::{Codec, Profile};
#[cfg(target_os = "windows")]
use self::session::{Config, QsvSession};

static HEVC_AVAILABLE: OnceLock<bool> = OnceLock::new();
static HEVC_HDR_AVAILABLE: OnceLock<bool> = OnceLock::new();
static AV1_AVAILABLE: OnceLock<bool> = OnceLock::new();
static AV1_HDR_AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Probe whether an Intel GPU adapter is present without allocating a D3D11 device.
pub fn probe_adapter() -> Result<Option<IntelAdapterInfo>, String> {
    IntelGpu::probe()
}

/// Whether an Intel GPU is physically present on this system.
pub fn has_device() -> bool {
    match probe_adapter() {
        Ok(info) => info.is_some(),
        Err(e) => {
            log::warn!("Intel Quick Sync adapter probe failed: {e}");
            false
        }
    }
}

/// Whether Intel Quick Sync Video hardware encoding is available on this system. The HEVC and
/// AV1 probes open a real encoder session; H.264 has no probe (it needs only the Intel GPU), so
/// on Windows an Intel GPU counts for it.
pub fn is_available() -> bool {
    hevc_available() || av1_available() || (cfg!(target_os = "windows") && has_device())
}

/// Whether an Intel GPU is present and supports HEVC hardware export.
pub fn hevc_available() -> bool {
    *HEVC_AVAILABLE.get_or_init(|| probe_codec_hevc(false))
}

/// Whether an Intel GPU is present and supports HEVC Main 10 (10-bit / HDR) hardware export.
pub fn hevc_hdr_available() -> bool {
    *HEVC_HDR_AVAILABLE.get_or_init(|| probe_codec_hevc(true))
}

/// Whether an Intel GPU is present and supports AV1 hardware export.
pub fn av1_available() -> bool {
    *AV1_AVAILABLE.get_or_init(|| probe_codec_av1(false))
}

/// Whether an Intel GPU is present and supports AV1 Main 10 (10-bit / HDR) hardware export.
pub fn av1_hdr_available() -> bool {
    *AV1_HDR_AVAILABLE.get_or_init(|| probe_codec_av1(true))
}

/// Ask [`hevc_available`] on a thread of its own (once, however often this is called).
pub fn warm_hevc_probe() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("qsv-hevc-probe".into()).spawn(|| {
            if std::panic::catch_unwind(hevc_available).is_err() {
                log::warn!("the hardware QSV HEVC probe panicked; the format list will ask again");
            }
            if std::panic::catch_unwind(hevc_hdr_available).is_err() {
                log::warn!("the hardware QSV HEVC Main 10 probe panicked; the export will ask again");
            }
        });
        if let Err(e) = spawned {
            log::info!("hardware QSV HEVC probe thread not started: {e}");
        }
    });
}

/// Ask [`av1_available`] on a thread of its own (once, however often this is called).
pub fn warm_av1_probe() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("qsv-av1-probe".into()).spawn(|| {
            if std::panic::catch_unwind(av1_available).is_err() {
                log::warn!("the hardware QSV AV1 probe panicked; the format list will ask again");
            }
            if std::panic::catch_unwind(av1_hdr_available).is_err() {
                log::warn!("the hardware QSV AV1 Main 10 probe panicked; the export will ask again");
            }
        });
        if let Err(e) = spawned {
            log::info!("hardware QSV AV1 probe thread not started: {e}");
        }
    });
}

#[cfg(target_os = "windows")]
fn probe_codec_hevc(ten_bit: bool) -> bool {
    let profile = if ten_bit { Profile::HevcMain10 } else { Profile::HevcMain };
    probe_codec_session(Codec::Hevc, profile, ten_bit)
}

#[cfg(target_os = "windows")]
fn probe_codec_av1(ten_bit: bool) -> bool {
    let profile = if ten_bit { Profile::Av1Main10 } else { Profile::Av1Main };
    probe_codec_session(Codec::Av1, profile, ten_bit)
}

#[cfg(target_os = "windows")]
fn probe_codec_session(codec: Codec, profile: Profile, ten_bit: bool) -> bool {
    // Intel's encoder runtime can crash when the HEVC and AV1 probes hold sessions at the same time.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match IntelGpu::probe() {
        Ok(Some(_gpu)) => {}
        // No Intel adapter is the ordinary case on other vendors' machines.
        Ok(None) => return false,
        Err(e) => {
            log::warn!("Intel Quick Sync adapter probe failed: {e}");
            return false;
        }
    }
    let cfg = Config {
        codec,
        profile,
        size: (640, 360),
        rate: filmcraft_time::FrameRate::FPS_24,
        bitrate_kbps: 2000,
        max_bitrate_kbps: 3000,
        cbr: false,
        keyint: 60,
        ten_bit,
        signal: if ten_bit { filmcraft_export::ColorSignal::PQ } else { filmcraft_export::ColorSignal::default() },
        level: None,
    };
    match QsvSession::new(cfg) {
        Ok(_session) => true,
        Err(e) => {
            log::info!("Intel Quick Sync probe ({codec:?}, ten_bit={ten_bit}) unavailable: {e}");
            false
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn probe_codec_hevc(_ten_bit: bool) -> bool {
    // Media Foundation QSV encoding is supported only on Windows;
    // non-Windows reports unavailable until a VA-API session backend is implemented.
    false
}

#[cfg(not(target_os = "windows"))]
fn probe_codec_av1(_ten_bit: bool) -> bool {
    // Media Foundation QSV encoding is supported only on Windows;
    // non-Windows reports unavailable until a VA-API session backend is implemented.
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_id_is_intel() {
        // Adapter discovery takes Intel's adapter and passes over NVIDIA, AMD and the Microsoft
        // software adapter.
        assert!(device::is_intel_vendor(0x8086));
        for other in [0x10DE, 0x1002, 0x1414] {
            assert!(!device::is_intel_vendor(other), "{other:#06x}");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn codec_subtypes_are_distinct() {
        // Encoder enumeration and output renegotiation select by subtype: no codec may match another's.
        let subtypes = [Codec::H264, Codec::Hevc, Codec::Av1].map(Codec::subtype);
        for (i, a) in subtypes.iter().enumerate() {
            for b in &subtypes[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn non_windows_qsv_reports_unavailable_without_session_backend() {
        assert!(!hevc_available(), "QSV HEVC must be unavailable on non-Windows until a backend is implemented");
        assert!(!av1_available(), "QSV AV1 must be unavailable on non-Windows until a backend is implemented");
        assert!(!is_available());
    }
}
