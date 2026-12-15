//! Process-wide counters at the host-visible hardware video boundaries.
//! Payload excludes row padding. Neither number measures physical bus traffic.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

#[cfg(windows)]
static MF: Surface = Surface::new();
static NVENC: Surface = Surface::new();

struct Surface {
    frames: AtomicU64,
    bytes: AtomicU64,
    padding: AtomicU64,
    wait_ns: AtomicU64,
    fill_ns: AtomicU64,
}

impl Surface {
    const fn new() -> Self {
        Self { frames: AtomicU64::new(0), bytes: AtomicU64::new(0), padding: AtomicU64::new(0), wait_ns: AtomicU64::new(0), fill_ns: AtomicU64::new(0) }
    }

    /// The two planes of NV12 and P010 have the same row width in bytes.
    /// ABGR has only the packed image rows.
    fn record(&self, row_bytes: u64, pitch: u32, height: u32, biplanar: bool, wait: Duration, fill: Duration) {
        let rows = u64::from(height) + if biplanar { u64::from(height.div_ceil(2)) } else { 0 };
        self.bytes.fetch_add(row_bytes * rows, Relaxed);
        self.padding.fetch_add(u64::from(pitch).saturating_sub(row_bytes) * rows, Relaxed);
        self.wait_ns.fetch_add(wait.as_nanos() as u64, Relaxed);
        self.fill_ns.fetch_add(fill.as_nanos() as u64, Relaxed);
        self.frames.fetch_add(1, Relaxed);
    }
}

#[cfg(windows)]
pub(crate) fn decoded(width: u32, height: u32, pitch: u32, bits: u32, copy_map: Duration) {
    MF.record(u64::from(width) * u64::from(bits.div_ceil(8)), pitch, height, true, copy_map, Duration::ZERO);
}

pub(crate) fn encoded(row_bytes: u64, pitch: u32, height: u32, biplanar: bool, lock: Duration, fill: Duration) {
    NVENC.record(row_bytes, pitch, height, biplanar, lock, fill);
}

/// Read without waiting for a device. A sample taken during a transfer may
/// see some fields before others. Uninstrumented backends omit their keys.
pub fn counters() -> Vec<(&'static str, u64)> {
    vec![
        #[cfg(windows)]
        ("mfReadbacks", MF.frames.load(Relaxed)),
        #[cfg(windows)]
        ("mfReadbackBytes", MF.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("mfPaddingBytes", MF.padding.load(Relaxed)),
        #[cfg(windows)]
        ("mfCopyMapNs", MF.wait_ns.load(Relaxed)),
        ("nvencInputs", NVENC.frames.load(Relaxed)),
        ("nvencInputBytes", NVENC.bytes.load(Relaxed)),
        ("nvencPaddingBytes", NVENC.padding.load(Relaxed)),
        ("nvencLockNs", NVENC.wait_ns.load(Relaxed)),
        ("nvencFillNs", NVENC.fill_ns.load(Relaxed)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_and_chroma_rows_are_counted_separately() {
        let s = Surface::new();
        // One 4x2 NV12 picture and one P010, then packed ABGR.
        s.record(4, 8, 2, true, Duration::ZERO, Duration::ZERO);
        s.record(8, 8, 2, true, Duration::ZERO, Duration::ZERO);
        s.record(16, 20, 2, false, Duration::ZERO, Duration::ZERO);
        assert_eq!(s.bytes.load(Relaxed), 4 * 3 + 8 * 3 + 16 * 2);
        assert_eq!(s.padding.load(Relaxed), 4 * 3 + 4 * 2);
    }
}
