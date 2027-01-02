//! The HEVC availability probe of the NVENC backend: it opens one small encoder session, once. Its own
//! test binary so that "first call" means a fresh process (driver load, Direct3D 11 device, NVENC
//! session and encoder initialisation all included).
#![cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]

use std::time::{Duration, Instant};

use filmcraft_export::Format;
use filmcraft_platform::nvenc::hevc_available;

/// VA-API's HEVC probe, or false where the VA-API encoder is not compiled (non-Linux).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn vaapi_hevc_available() -> bool {
    filmcraft_platform::vaapi::encode::hevc_available()
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn vaapi_hevc_available() -> bool {
    false
}

#[test]
fn the_probe_runs_once_and_registers_the_format() {
    let _one = crate::common::NVENC_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let t0 = Instant::now();
    let first = hevc_available();
    let cold = t0.elapsed();
    let t1 = Instant::now();
    let again = hevc_available();
    let warm = t1.elapsed();
    eprintln!("first HEVC probe in a fresh process: {cold:?} (available: {first}); the cached answer: {warm:?}");
    assert_eq!(first, again);
    assert!(warm < Duration::from_millis(50), "the answer is cached: {warm:?}");

    // `register` makes `available(Hevc)` follow the probe; registering again changes nothing
    // (AMD AMF registers HEVC too, #880; VA-API on 64-bit Linux likewise)
    let amf = crate::common::amf_hevc_available();
    let vaapi = vaapi_hevc_available();
    assert!(!filmcraft_export::available(Format::Hevc) || first || amf || vaapi);
    filmcraft_platform::register();
    filmcraft_platform::register();
    assert_eq!(filmcraft_export::available(Format::Hevc), first || amf || vaapi);
    assert!(filmcraft_export::available(Format::H264));
}
