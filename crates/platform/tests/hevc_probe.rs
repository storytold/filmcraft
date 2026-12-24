//! `warm_encoder_probes()` answers the HEVC availability probe in the background, so the first draw of
//! the format list does not create a hardware session on the UI thread; `register()` starts nothing.
//! Its own test binary on purpose: anything else that asked `hevc_available()` first would make this
//! meaningless.
#![cfg(target_os = "macos")]

use std::time::Duration;

use filmcraft_platform::hardware_encode::{hevc_available, hevc_probed, warm_hevc_probe};

#[test]
fn only_warming_answers_the_hevc_probe_in_the_background() {
    assert!(!hevc_probed(), "nothing has asked yet");

    filmcraft_platform::register();

    assert!(!filmcraft_platform::encoder_probes_started(), "register() must not start a probe");

    // nobody calls `hevc_available()` here: only the thread `warm_encoder_probes` started can answer
    filmcraft_platform::warm_encoder_probes();
    assert!(filmcraft_platform::wait_for_encoder_probes(Duration::from_secs(120)), "the probe ends");
    assert!(hevc_probed(), "the wait ends after the answer");

    // asking again, or registering again, changes nothing
    let answer = hevc_available();
    warm_hevc_probe();
    filmcraft_platform::register();
    assert_eq!(hevc_available(), answer);
    assert!(hevc_probed());
}
