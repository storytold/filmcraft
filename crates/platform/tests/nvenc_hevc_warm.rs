//! `register` starts no encoder probe: a short CLI run can end while one is inside the graphics
//! driver. The window app's `warm_encoder_probes` asks the NVENC HEVC probe on a thread of its own, so
//! the first draw of Export's format list does not open an encoder session on the UI thread. Its own
//! test binary: anything else asking `hevc_available` first would make this meaningless.
#![cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]

#[cfg(target_os = "windows")]
use std::time::Duration;

#[cfg(target_os = "windows")]
use filmcraft_platform::nvenc::{hevc_available, hevc_hdr_available};
use filmcraft_platform::nvenc::{hevc_hdr_probed, hevc_probed};

#[cfg(target_os = "windows")]
#[test]
fn only_warming_answers_the_hevc_question_in_the_background() {
    assert!(!hevc_probed() && !hevc_hdr_probed(), "nothing has asked yet");
    filmcraft_platform::register();
    assert!(!filmcraft_platform::encoder_probes_started(), "register() must not start a probe");

    // nobody asks here: only the threads `warm_encoder_probes` started can answer
    filmcraft_platform::warm_encoder_probes();
    assert!(filmcraft_platform::wait_for_encoder_probes(Duration::from_secs(120)), "the probes end");
    assert!(hevc_probed() && hevc_hdr_probed(), "the wait ends after the answers");
    let hdr = hevc_hdr_available();
    assert!(!hdr || hevc_available(), "Main 10 implies HEVC");
    // The global registry includes AMF, while this test's warm-up assertions are specific to NVENC.
    // AMF is Windows-only; on Linux the registry's HDR HEVC probe is NVENC's alone.
    #[cfg(target_os = "windows")]
    assert_eq!(filmcraft_export::hdr_available(filmcraft_export::Format::Hevc), hdr || filmcraft_platform::amf::hevc_hdr_available());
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
