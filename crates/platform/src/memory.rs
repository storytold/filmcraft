//! Host system memory detection.

/// Query the host machine's total physical memory in bytes, if available.
///
/// Linux reads `/proc/meminfo` with zero `unsafe`; Windows, macOS, and other targets return `None`
/// and retain the 1.0 GiB base default to keep non-media OS FFI out of `crates/platform` (ADR 0001).
#[cfg(target_os = "linux")]
pub fn total_physical_memory() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
pub fn total_physical_memory() -> Option<u64> {
    None
}

/// Query physical memory available for new work in bytes, when the host can report it.
///
/// Every desktop OS reports it through craft-libs' `craft_platform::usage` (`MemAvailable` on
/// Linux, `sysinfo` on Windows and macOS), so no OS FFI is added here (ADR 0001). In that sample
/// `used` is this process's own resident memory, not the system's, and `available` is the
/// system's available memory plus `used` (what this process could grow to). Taking `used` off
/// again leaves exactly the system's available memory, which is all new work can take.
pub fn available_physical_memory() -> Option<u64> {
    craft_platform::usage::sample().map(|m| m.available.saturating_sub(m.used)).filter(|&free| free > 0)
}

/// Compute a recommended GOP frame cache budget (in bytes) scaled to total physical RAM.
///
/// Default base budget is 1 GiB (`filmcraft_codecs::FRAME_BUDGET`).
/// On Linux hosts with >= 32 GiB RAM (threshold at 30.0 GiB to accommodate hardware/OS-reserved RAM), scaled to 2.5 GiB.
/// On Linux hosts with >= 16 GiB RAM (threshold at 14.0 GiB), scaled to 1.5 GiB.
/// On 32-bit/WASM targets, systems with < 16 GiB, or targets where [`total_physical_memory`] returns `None` (Windows, macOS), kept at 1.0 GiB.
pub fn default_frame_budget_for_ram(total_bytes: u64) -> usize {
    if usize::BITS <= 32 {
        return filmcraft_codecs::FRAME_BUDGET;
    }
    let gib = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let budget_bytes: u64 = if gib >= 30.0 {
        // 2.5 GiB on 32+ GiB systems
        5 * (512 * 1024 * 1024)
    } else if gib >= 14.0 {
        // 1.5 GiB on 16+ GiB systems
        3 * (512 * 1024 * 1024)
    } else {
        // 1.0 GiB base default
        1024 * 1024 * 1024
    };
    budget_bytes.min(usize::MAX as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Transcription sizes its parts to free memory (`Session::memory_probe`): every desktop OS
    /// must report it, not only Linux, or Windows and macOS fall back to ten-minute parts.
    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn free_memory_is_reported_on_every_desktop_os() {
        assert!(available_physical_memory().is_some_and(|free| free > 0));
    }

    #[test]
    fn ram_scaled_budget_calculations() {
        if usize::BITS <= 32 {
            assert_eq!(default_frame_budget_for_ram(32 * 1024 * 1024 * 1024), filmcraft_codecs::FRAME_BUDGET);
            return;
        }
        // < 14 GiB -> 1 GiB
        assert_eq!(default_frame_budget_for_ram(8 * 1024 * 1024 * 1024), 1 << 30);
        // Threshold edge at 14.0 GiB:
        // 13.9 GiB -> 1.0 GiB
        let gib_13_9 = (13.9 * 1024.0 * 1024.0 * 1024.0) as u64;
        assert_eq!(default_frame_budget_for_ram(gib_13_9), 1 << 30);
        // 14.0 GiB -> 1.5 GiB
        let gib_14_0 = (14.0 * 1024.0 * 1024.0 * 1024.0) as u64;
        assert_eq!(default_frame_budget_for_ram(gib_14_0), 3 << 29);
        // 16 GiB -> 1.5 GiB
        assert_eq!(default_frame_budget_for_ram(16 * 1024 * 1024 * 1024), 3 << 29);
        // Threshold edge at 30.0 GiB:
        // 29.9 GiB -> 1.5 GiB
        let gib_29_9 = (29.9 * 1024.0 * 1024.0 * 1024.0) as u64;
        assert_eq!(default_frame_budget_for_ram(gib_29_9), 3 << 29);
        // 30.0 GiB -> 2.5 GiB
        let gib_30_0 = (30.0 * 1024.0 * 1024.0 * 1024.0) as u64;
        assert_eq!(default_frame_budget_for_ram(gib_30_0), (5u64 << 29).min(usize::MAX as u64) as usize);
        // 32 GiB -> 2.5 GiB
        assert_eq!(default_frame_budget_for_ram(32 * 1024 * 1024 * 1024), (5u64 << 29).min(usize::MAX as u64) as usize);
        // 64 GiB -> 2.5 GiB (maintainer conservative ceiling)
        assert_eq!(default_frame_budget_for_ram(64 * 1024 * 1024 * 1024), (5u64 << 29).min(usize::MAX as u64) as usize);
    }
}
