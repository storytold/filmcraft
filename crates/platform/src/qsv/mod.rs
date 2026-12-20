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

/// Whether Intel Quick Sync Video hardware encoding is available on this system. HEVC must
/// encode and drain a short sequence, AV1 must open a session, and on Windows H.264 counts
/// an Intel GPU as available.
pub fn is_available() -> bool {
    hevc_available() || av1_available() || (cfg!(target_os = "windows") && has_device())
}

/// Whether an Intel GPU is present and supports HEVC hardware export.
pub fn hevc_available() -> bool {
    probe_codec_hevc(false)
}

/// Whether an Intel GPU is present and supports HEVC Main 10 (10-bit / HDR) hardware export.
pub fn hevc_hdr_available() -> bool {
    probe_codec_hevc(true)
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

// Opening a session can wait for another profile (or AV1) to create the shared Intel
// device. Stop waiting in the picker without caching a pending probe as a failed encode.
#[cfg(any(target_os = "windows", test))]
struct HevcProbe {
    started: std::sync::Once,
    result: OnceLock<bool>,
}

#[cfg(any(target_os = "windows", test))]
impl HevcProbe {
    const fn new() -> Self {
        Self { started: std::sync::Once::new(), result: OnceLock::new() }
    }

    fn available(&'static self, wait: std::time::Duration, probe: impl FnOnce() -> bool + Send + 'static) -> bool {
        self.started.call_once(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new().name("qsv-hevc-encode-probe".into()).spawn(move || {
                // Create, use and release the COM session on this thread.
                self.result.get_or_init(probe);
                let _ = tx.send(());
            });
            if let Err(e) = spawned {
                log::info!("cannot start HEVC probe: {e}");
            } else if let Err(e) = rx.recv_timeout(wait) {
                log::info!("Intel HEVC probe has no result yet: {e}");
            }
        });
        self.result.get().copied().unwrap_or(false)
    }
}

#[cfg(target_os = "windows")]
const HEVC_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(target_os = "windows")]
fn probe_codec_hevc(ten_bit: bool) -> bool {
    static MAIN: HevcProbe = HevcProbe::new();
    static MAIN10: HevcProbe = HevcProbe::new();
    let (probe, profile) = if ten_bit { (&MAIN10, Profile::HevcMain10) } else { (&MAIN, Profile::HevcMain) };
    probe.available(HEVC_PROBE_TIMEOUT, move || probe_codec_session(Codec::Hevc, profile, ten_bit))
}

#[cfg(target_os = "windows")]
fn probe_codec_av1(ten_bit: bool) -> bool {
    let profile = if ten_bit { Profile::Av1Main10 } else { Profile::Av1Main };
    probe_codec_session(Codec::Av1, profile, ten_bit)
}

#[cfg(target_os = "windows")]
fn probe_codec_session(codec: Codec, profile: Profile, ten_bit: bool) -> bool {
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
    let result = if codec == Codec::Hevc { encode_hevc_sequence(cfg) } else { QsvSession::new(cfg).map(drop) };
    match result {
        Ok(()) => true,
        Err(e) => {
            log::info!("Intel Quick Sync probe ({codec:?}, ten_bit={ten_bit}) unavailable: {e}");
            false
        }
    }
}

#[cfg(target_os = "windows")]
fn encode_hevc_sequence(cfg: Config) -> Result<(), String> {
    let pixels = cfg.size.0 as usize * cfg.size.1 as usize;
    let ten_bit = cfg.ten_bit;
    let mut session = QsvSession::new(cfg)?;
    let deadline = std::time::Instant::now() + HEVC_PROBE_TIMEOUT;
    let expired = || std::time::Instant::now() >= deadline;
    // A neutral grey picture can reuse the start of its luma plane for both chroma planes.
    if ten_bit {
        let y = vec![512; pixels];
        let uv = &y[..pixels / 4];
        probe_hevc_frames(expired, |pts| match pts {
            Some(pts) => session.encode_p010(&y, uv, uv, pts),
            None => session.flush(),
        })
    } else {
        let y = vec![128; pixels];
        let uv = &y[..pixels / 4];
        probe_hevc_frames(expired, |pts| match pts {
            Some(pts) => session.encode_nv12(&y, uv, uv, pts),
            None => session.flush(),
        })
    }
}

#[cfg(any(target_os = "windows", test))]
fn probe_hevc_frames(expired: impl Fn() -> bool, mut step: impl FnMut(Option<i64>) -> Result<Vec<session::Packet>, String>) -> Result<(), String> {
    // Some Intel MFTs accept three pictures before refusing the fourth. Even early output
    // cannot establish success until all four inputs and the final drain (None) succeed.
    let check_time = || if expired() { Err("HEVC probe timed out") } else { Ok(()) };
    check_time()?;
    let mut output = false;
    for pts in (0..4).map(Some).chain([None]) {
        output |= step(pts)?.iter().any(|packet| !packet.data.is_empty());
        check_time()?;
    }
    if !output {
        return Err("HEVC probe produced no encoded video".into());
    }
    Ok(())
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
    fn a_slow_device_can_finish_the_original_probe_after_the_picker_stops_waiting() {
        static PROBE: HevcProbe = HevcProbe::new();
        let (ready, device) = std::sync::mpsc::channel();
        let wait = std::time::Duration::ZERO;
        assert!(!PROBE.available(wait, move || device.recv().is_ok()));
        assert!(!PROBE.available(wait, || panic!("must not start a second probe")));
        ready.send(()).unwrap();
        assert!(*PROBE.result.wait());
        assert!(PROBE.available(wait, || panic!("must reuse the finished probe")));
    }

    #[test]
    fn hevc_probe_requires_a_complete_encode_and_drain_with_output() {
        let packet = |data| session::Packet { data, key: true, pts: 0, dts: 0 };
        for failure in [Some(3), None] {
            let result = probe_hevc_frames(
                || false,
                |pts| {
                    if pts == failure {
                        return Err("encoder refused input or drain".into());
                    }
                    Ok(vec![packet(vec![1])])
                },
            );
            assert!(result.is_err(), "early output must not mask failure at {failure:?}");
        }
        assert!(probe_hevc_frames(|| false, |_| Ok(Vec::new())).is_err());
        assert!(probe_hevc_frames(|| false, |_| Ok(vec![packet(Vec::new())])).is_err());
        for output in [Some(0), None] {
            let mut calls = Vec::new();
            let result = probe_hevc_frames(
                || false,
                |pts| {
                    calls.push(pts);
                    Ok(if pts == output { vec![packet(vec![1])] } else { Vec::new() })
                },
            );
            assert!(result.is_ok(), "output at {output:?} should count");
            assert_eq!(calls, [Some(0), Some(1), Some(2), Some(3), None]);
        }
        assert!(probe_hevc_frames(|| true, |_| panic!("expired probe must stop submitting")).is_err());
        let expired = std::cell::Cell::new(false);
        let late_drain = probe_hevc_frames(
            || expired.get(),
            |pts| {
                expired.set(pts.is_none());
                Ok(vec![packet(vec![1])])
            },
        );
        assert!(late_drain.is_err(), "a drain that returned after the encode deadline must not enable export");
    }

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
