//! `register` asks the NVENC HEVC probe on a thread of its own, so the first draw of Export's format
//! list does not open an encoder session on the UI thread. Its own test binary: anything else asking
//! `hevc_available` first would make the wait meaningless.
#![cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]

#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use filmcraft_platform::nvenc::{hevc_available, hevc_hdr_available};
use filmcraft_platform::nvenc::{hevc_hdr_probed, hevc_probed};

#[cfg(target_os = "windows")]
#[test]
fn register_answers_the_hevc_question_in_the_background() {
    assert!(!hevc_probed() && !hevc_hdr_probed(), "nothing has asked yet");
    filmcraft_platform::register();
    let t0 = Instant::now();
    while !hevc_probed() {
        assert!(t0.elapsed() < Duration::from_secs(60), "register() did not start the probe");
        std::thread::sleep(Duration::from_millis(10));
    }
    // the Main 10 probe runs on the same thread, right after
    while !hevc_hdr_probed() {
        assert!(t0.elapsed() < Duration::from_secs(60), "register() did not start the Main 10 probe");
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("answered in the background after {:?}", t0.elapsed());
    let hdr = hevc_hdr_available();
    assert!(!hdr || hevc_available(), "Main 10 implies HEVC");
    // The global registry includes AMF and Quick Sync, while this test's warm-up assertions are specific to NVENC.
    // Both are Windows-only; on Linux the registry's HDR HEVC probe is NVENC's alone.
    #[cfg(target_os = "windows")]
    assert_eq!(
        filmcraft_export::hdr_available(filmcraft_export::Format::Hevc),
        hdr || filmcraft_platform::amf::hevc_hdr_available() || filmcraft_platform::qsv::hevc_hdr_available()
    );
    #[cfg(not(target_os = "windows"))]
    assert_eq!(filmcraft_export::hdr_available(filmcraft_export::Format::Hevc), hdr);
    // the answer is kept: asking and registering again change nothing
    let answer = hevc_available();
    filmcraft_platform::register();
    assert_eq!(hevc_available(), answer);
}

#[cfg(target_os = "linux")]
#[test]
fn register_does_not_start_hevc_probes_on_linux() {
    assert!(!hevc_probed() && !hevc_hdr_probed(), "nothing has asked yet");

    filmcraft_platform::register();

    assert!(!hevc_probed(), "register() must not probe HEVC on Linux");
    assert!(!hevc_hdr_probed(), "register() must not probe Main 10 on Linux");
}
