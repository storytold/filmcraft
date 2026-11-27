use super::{failure_message_for, label};
use craft::gpu::startup::Mode;
use std::path::PathBuf;

const LINUX: &[Mode] = &[Mode::Default, Mode::LowPower, Mode::Software];
const MACOS: &[Mode] = &[Mode::Default];

#[test]
fn the_failure_message_lists_each_mode_how_to_choose_one_and_the_log() {
    let log = PathBuf::from("filmcraft.log");
    let failures = [(Mode::Default, "device failed".to_owned()), (Mode::LowPower, "adapter failed".to_owned())];
    let message = failure_message_for("window failed", &failures, Some(&log), LINUX);
    for (mode, error) in &failures {
        assert!(message.contains(&label(*mode)) && message.contains(error));
    }
    for mode in LINUX {
        assert!(message.contains(&format!("--graphics {}", mode.name())));
    }
    assert!(message.contains(env!("CARGO_PKG_VERSION")) && message.contains(&log.display().to_string()));
    let single = failure_message_for("failure", &[], None, MACOS);
    assert!(!single.contains("--graphics"));
    let long = "é".repeat(500);
    let shortened = failure_message_for(&long, &[], None, MACOS);
    assert!(shortened.contains('…') && !shortened.contains(&long));
}
