use super::{failure_message_for, label};
use craft::gpu::startup::Mode;
use std::path::PathBuf;

const LINUX: &[Mode] = &[Mode::Default, Mode::LowPower, Mode::Software];
const MACOS: &[Mode] = &[Mode::Default];

#[cfg(all(windows, feature = "linked-preview"))]
#[test]
fn parallel_foreground_export_requires_known_ram_for_both_caches_and_images() {
    use super::parallel_foreground_fits_ram as fits;

    let hd = 1920 * 1080 * 16;
    let free = Some(5 << 30);
    assert!(!fits(None, hd));
    assert!(!fits(Some(2 << 30), hd));
    assert!(fits(free, hd));
    assert!(!fits(free, 16 * hd));
    assert!(!fits(Some(u64::MAX), u64::MAX));
}

#[test]
fn the_failure_message_lists_each_mode_how_to_choose_one_and_the_log() {
    let log = PathBuf::from("filmcraft.log");
    let failures = [(Mode::Default, "device failed".to_owned()), (Mode::LowPower, "adapter failed".to_owned())];
    let message = failure_message_for("window failed", &failures, Some(&log), LINUX);
    for (mode, error) in &failures {
        assert!(message.contains(&label(*mode)) && message.contains(error));
    }
    for (mode, error) in &failures {
        assert!(message.contains(&format!("• {} (--graphics {}): {error}", label(*mode), mode.name())), "{message}");
    }
    let advice = message.split("To choose a graphics mode yourself").nth(1).unwrap_or_default();
    let advice = advice.split('\n').next().unwrap_or_default();
    for mode in LINUX {
        assert!(advice.contains(&format!("--graphics {}", mode.name())), "{advice}");
    }
    assert!(message.contains(env!("CARGO_PKG_VERSION")) && message.contains(&log.display().to_string()));
    let single = failure_message_for("failure", &[], None, MACOS);
    assert!(!single.contains("--graphics"));
    let long = "é".repeat(500);
    let shortened = failure_message_for(&long, &[], None, MACOS);
    assert!(shortened.contains('…') && !shortened.contains(&long));
}
