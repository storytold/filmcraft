//! The peak memory of one test, run by itself in a process of its own.

use std::process::Command;

/// Runs the test `name` (its whole path in the running test binary, e.g. `hw::tests::walk`) alone
/// in a process of its own, ignored or not, and returns that process's peak resident memory in
/// bytes. Tests running at once share a process's memory, so one that measures it needs a process
/// to itself.
///
/// `None` where `/usr/bin/time` can't report the peak (macOS's does, and Linux's GNU time); the
/// caller skips. Panics when the test fails or isn't found.
pub fn peak_of_test_alone(name: &str) -> Option<u64> {
    // BSD time reports bytes, GNU time kibibytes.
    let (flag, unit) = if cfg!(target_os = "macos") {
        ("-l", 1)
    } else if cfg!(target_os = "linux") {
        ("-v", 1024)
    } else {
        return None;
    };
    let exe = std::env::current_exe().ok()?;
    let out = Command::new("/usr/bin/time").arg(flag).arg(exe).args([name, "--exact", "--include-ignored", "--test-threads=1"]).output().ok()?;
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("test result: ok. 1 passed"), "{name}, run alone:\n{stdout}\n{stderr}");
    let line = stderr.lines().find(|l| l.to_ascii_lowercase().contains("maximum resident set size"))?;
    let peak: u64 = line.split(|c: char| !c.is_ascii_digit()).find(|n| !n.is_empty())?.parse().ok()?;
    Some(peak * unit)
}
