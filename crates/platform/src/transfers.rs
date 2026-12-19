//! Host-visible video surfaces. These counters describe mapped payload, not bus traffic.
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

#[cfg(windows)]
static DECODE: Surface = Surface::new();
#[cfg(windows)]
static BACKGROUND_DECODE: Surface = Surface::new();
#[cfg(windows)]
static DEVICE: Surface = Surface::new();
#[cfg(windows)]
static AMF_DEVICE: Surface = Surface::new();
#[cfg(windows)]
static AMF_NV12: Surface = Surface::new();
#[cfg(windows)]
pub(crate) static AMF_DECLINED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static AMF_LATE_MAP: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) fn amf_device(w: u32, h: u32, wait: std::time::Duration, copy: std::time::Duration) {
    filmcraft_export::note_hw_resident_frame();
    AMF_DEVICE.add(u64::from(w), w, u64::from(h) * 3 / 2, wait, copy);
}
#[cfg(windows)]
pub(crate) fn amf_host_nv12(w: u32, h: u32, fill: std::time::Duration) {
    AMF_NV12.add(u64::from(w), w, u64::from(h) * 3 / 2, std::time::Duration::ZERO, fill);
}

#[cfg(windows)]
pub(crate) static NV_COPY: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_LATE_MAP: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_IMPORT: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_IMPORTS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_WAIT: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_REUSED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static NV_DECLINED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) fn device_encoded(width: u32, height: u32, stride: u32, wait: std::time::Duration, copy: std::time::Duration) {
    filmcraft_export::note_hw_resident_frame();
    DEVICE.add(u64::from(width), stride, u64::from(height) * 3 / 2, wait, copy);
}
#[cfg(windows)]
static MF_DEVICE_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_TRANSFORM_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_OPENS: AtomicU64 = AtomicU64::new(0);

/// Successful decoder opens. Device time includes API lookup, device reuse and format probing.
#[cfg(windows)]
pub(crate) fn decoder_opened(device: std::time::Duration, transform: std::time::Duration) {
    MF_DEVICE_NS.fetch_add(device.as_nanos() as u64, Relaxed);
    MF_TRANSFORM_NS.fetch_add(transform.as_nanos() as u64, Relaxed);
    MF_OPENS.fetch_add(1, Relaxed);
}

#[cfg(windows)]
pub(crate) static MF_DEFERRED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_DEFERRED_BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_MATERIALIZED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static VIDEO_VENDOR: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_BUDGET: AtomicU64 = AtomicU64::new(0);
pub(crate) static IMPORT_LIVE: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_IMPORT_PEAK: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_IMPORT_LIMIT: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_IMPORT_DENIED: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
pub(crate) static MF_SAMPLE_VALID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
pub(crate) static MF_PREFETCH_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Before the decoder starts, only RAM constrains speculation. After startup
/// use its byte ceiling even without a driver sample: the conservative fallback
/// also shares memory with live links. A zero ceiling stops speculation.
pub fn plan_prefetch_budget() -> usize {
    let ram = filmcraft_codecs::active_frame_budget();
    #[cfg(windows)]
    let ram = ram.min(usize::try_from(MF_PREFETCH_LIMIT.load(Relaxed)).unwrap_or(usize::MAX));
    ram
}
#[cfg(windows)]
pub(crate) static MF_PRESSURE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOCAL_BUDGET: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOCAL_USAGE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LINK_SHARED: AtomicU64 = AtomicU64::new(0);
pub(crate) static LINK_WORK: AtomicU64 = AtomicU64::new(0);
pub(crate) static LINK_SINGLE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LINK_UNMEASURED: AtomicU64 = AtomicU64::new(0);
pub(crate) static LINK_ADMISSION_FREE: AtomicU64 = AtomicU64::new(0);
static LINK_DELAYED: AtomicU64 = AtomicU64::new(0);
static LINK_RECOVERED: AtomicU64 = AtomicU64::new(0);
static LINK_DELAY_NS: AtomicU64 = AtomicU64::new(0);

/// Record one completed admission that waited for retiring linked resources.
/// Include failed and cancelled waits in the total, but only grants in recoveries.
pub fn record_link_wait(delay: std::time::Duration, granted: bool) {
    LINK_DELAYED.fetch_add(1, Relaxed);
    LINK_DELAY_NS.fetch_add(delay.as_nanos() as u64, Relaxed);
    if granted {
        LINK_RECOVERED.fetch_add(1, Release);
    }
}

#[cfg(windows)]
pub(crate) static MF_BYTE_LIMIT: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_PLANE_READY: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_PLANE_WAITS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_PLANE_WAIT_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_PLANE_PREPARE_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MF_PLANE_FAILURES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_DIRECT_SPLITS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_FRAME_CAP: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_FRAME_LIMIT: AtomicU64 = AtomicU64::new(0);
pub(crate) static DEFERRED_LIVE: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) static MF_PEAK_BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static MFT_12: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Count successfully negotiated transforms. An absent attribute is not a negative answer.
#[cfg(windows)]
pub(crate) fn decoder_capability(aware: Option<bool>) {
    MFT_12[match aware {
        Some(true) => 0,
        Some(false) => 1,
        None => 2,
    }]
    .fetch_add(1, Relaxed);
}
#[cfg(windows)]
static RESIDENT: Surface = Surface::new();
#[cfg(windows)]
pub(crate) static MF_DECLINED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
pub(crate) fn resident(width: u32, height: u32, elapsed: std::time::Duration) {
    RESIDENT.add(u64::from(width), width, u64::from(height) * 3 / 2, elapsed, std::time::Duration::ZERO);
}
#[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
static ENCODE: Surface = Surface::new();

#[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
struct Surface {
    frames: AtomicU64,
    bytes: AtomicU64,
    padding: AtomicU64,
    wait: AtomicU64,
    fill: AtomicU64,
}

#[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
impl Surface {
    const fn new() -> Self {
        Self { frames: AtomicU64::new(0), bytes: AtomicU64::new(0), padding: AtomicU64::new(0), wait: AtomicU64::new(0), fill: AtomicU64::new(0) }
    }
    fn add(&self, row: u64, pitch: u32, rows: u64, wait: std::time::Duration, fill: std::time::Duration) {
        self.bytes.fetch_add(row * rows, Relaxed);
        self.padding.fetch_add(u64::from(pitch).saturating_sub(row) * rows, Relaxed);
        self.wait.fetch_add(wait.as_nanos() as u64, Relaxed);
        self.fill.fetch_add(fill.as_nanos() as u64, Relaxed);
        self.frames.fetch_add(1, Relaxed);
    }
}

/// Producer status at the first check after Vulkan command recording.
/// Durations are summed worker wall time, and can overlap across threads.
#[cfg(windows)]
pub(crate) fn plane_fence(prepare: std::time::Duration, wait: Option<std::time::Duration>, failed: bool) {
    MF_PLANE_PREPARE_NS.fetch_add(prepare.as_nanos() as u64, Relaxed);
    if failed {
        MF_PLANE_FAILURES.fetch_add(1, Relaxed);
    } else if let Some(elapsed) = wait {
        MF_PLANE_WAIT_NS.fetch_add(elapsed.as_nanos() as u64, Relaxed);
        MF_PLANE_WAITS.fetch_add(1, Relaxed);
    } else {
        MF_PLANE_READY.fetch_add(1, Relaxed);
    }
}

#[cfg(windows)]
pub(crate) fn decoded(width: u32, height: u32, pitch: u32, bits: u32, wait: std::time::Duration) {
    let rows = u64::from(height) + u64::from(height.div_ceil(2));
    let row = u64::from(width) * u64::from(bits.div_ceil(8));
    DECODE.add(row, pitch, rows, wait, std::time::Duration::ZERO);
    // Attribute the first CPU map to the consumer. A thumbnail may use a
    // picture originally decoded for the monitor or vice versa.
    if filmcraft_media::cancel::background() {
        // Publish the corresponding totals before any background increments.
        std::sync::atomic::fence(Release);
        BACKGROUND_DECODE.add(row, pitch, rows, wait, std::time::Duration::ZERO);
    }
}

#[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
pub(crate) fn encoded(row: u64, pitch: u32, rows: u64, lock: std::time::Duration, fill: std::time::Duration) {
    ENCODE.add(row, pitch, rows, lock, fill);
}

/// Unsupported backends omit their keys. The decoder counts allocated surface
/// rows, which may extend beyond the visible rectangle. The mfBackground
/// counters are a subset of the corresponding Media Foundation totals.
/// Shared and working bytes fall when the last lease is released.
/// gpuWorkerHeadroomBytes stays zero because no separate worker reports a budget.
/// gpuLinkAdmissionHeadroomBytes records the remaining local allowance at the last
/// successful reservation, not live VRAM. It is zero without a measurement.
/// Rejection and release leave that snapshot unchanged.
/// gpuUnmeasuredReservations counts successful fallback claims cumulatively.
/// gpuLinkWaits counts completed waits, gpuLinkRecoveries the subset that
/// obtained a reservation. gpuLinkWaitNs sums host time after first refusal.
pub fn counters() -> Vec<(&'static str, u64)> {
    // Sample subsets first. Acquiring their publication keeps each total at
    // least as large as its subset, even during concurrent decode and export.
    let recoveries = LINK_RECOVERED.load(Acquire);
    #[cfg(windows)]
    let background = {
        let b = &BACKGROUND_DECODE;
        let sample = (b.frames.load(Relaxed), b.bytes.load(Relaxed), b.padding.load(Relaxed), b.wait.load(Relaxed));
        std::sync::atomic::fence(Acquire);
        sample
    };
    vec![
        #[cfg(windows)]
        ("mfDeviceNs", MF_DEVICE_NS.load(Relaxed)),
        #[cfg(windows)]
        ("mfTransformNs", MF_TRANSFORM_NS.load(Relaxed)),
        #[cfg(windows)]
        ("mfOpens", MF_OPENS.load(Relaxed)),
        #[cfg(windows)]
        ("mfD3D12Aware", MFT_12[0].load(Relaxed)),
        #[cfg(windows)]
        ("mfD3D12Unsupported", MFT_12[1].load(Relaxed)),
        #[cfg(windows)]
        ("mfD3D12Unknown", MFT_12[2].load(Relaxed)),
        #[cfg(windows)]
        ("mfResidentFrames", RESIDENT.frames.load(Relaxed)),
        #[cfg(windows)]
        ("mfResidentBytes", RESIDENT.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("mfResidentNs", RESIDENT.wait.load(Relaxed)),
        #[cfg(windows)]
        ("mfResidentDeclined", MF_DECLINED.load(Relaxed)),
        #[cfg(windows)]
        ("mfDeferredFrames", MF_DEFERRED.load(Relaxed)),
        #[cfg(windows)]
        ("mfDeferredBytes", MF_DEFERRED_BYTES.load(Relaxed)),
        #[cfg(windows)]
        ("mfMaterializedFrames", MF_MATERIALIZED.load(Relaxed)),
        #[cfg(windows)]
        ("videoAdapterVendor", VIDEO_VENDOR.load(Relaxed)),
        #[cfg(windows)]
        ("mfDecoderSampleValid", u64::from(MF_SAMPLE_VALID.load(Relaxed))),
        #[cfg(windows)]
        ("mfDeferredBudgetBytes", MF_BUDGET.load(Relaxed)),
        #[cfg(windows)]
        ("mfImportedPlaneBytes", IMPORT_LIVE.load(Relaxed)),
        #[cfg(windows)]
        ("mfPeakImportedPlaneBytes", MF_IMPORT_PEAK.load(Relaxed)),
        #[cfg(windows)]
        ("mfImportBudgetBytes", MF_IMPORT_LIMIT.load(Relaxed)),
        #[cfg(windows)]
        ("mfBudgetDeniedImports", MF_IMPORT_DENIED.load(Relaxed)),
        #[cfg(windows)]
        ("mfPressureFallbacks", MF_PRESSURE.load(Relaxed)),
        ("gpuLocalBudgetBytes", LOCAL_BUDGET.load(Relaxed)),
        ("gpuLocalUsageBytes", LOCAL_USAGE.load(Relaxed)),
        ("gpuSharedBufferBytes", LINK_SHARED.load(Relaxed)),
        ("gpuWorkingReserveBytes", LINK_WORK.load(Relaxed)),
        ("gpuReducedSlotRequests", LINK_SINGLE.load(Relaxed)),
        ("gpuUnmeasuredReservations", LINK_UNMEASURED.load(Relaxed)),
        ("gpuWorkerHeadroomBytes", 0),
        ("gpuLinkAdmissionHeadroomBytes", LINK_ADMISSION_FREE.load(Relaxed)),
        ("gpuLinkWaits", LINK_DELAYED.load(Relaxed)),
        ("gpuLinkRecoveries", recoveries),
        ("gpuLinkWaitNs", LINK_DELAY_NS.load(Relaxed)),
        #[cfg(windows)]
        ("mfDeferredByteLimitHits", MF_BYTE_LIMIT.load(Relaxed)),
        #[cfg(windows)]
        ("mfPlaneFenceReady", MF_PLANE_READY.load(Relaxed)),
        #[cfg(windows)]
        ("mfPlaneFenceWaits", MF_PLANE_WAITS.load(Relaxed)),
        #[cfg(windows)]
        ("mfPlaneFenceWaitNs", MF_PLANE_WAIT_NS.load(Relaxed)),
        #[cfg(windows)]
        ("mfPlanePrepareNs", MF_PLANE_PREPARE_NS.load(Relaxed)),
        #[cfg(windows)]
        ("mfPlaneFenceFailures", MF_PLANE_FAILURES.load(Relaxed)),
        #[cfg(windows)]
        ("mfDirectPlaneSplits", MF_DIRECT_SPLITS.load(Relaxed)),
        #[cfg(windows)]
        ("mfDeferredFrameCapacity", MF_FRAME_CAP.load(Relaxed)),
        #[cfg(windows)]
        ("mfDeferredFrameLimitHits", MF_FRAME_LIMIT.load(Relaxed)),
        #[cfg(windows)]
        ("mfHeldBytes", DEFERRED_LIVE.load(Relaxed)),
        #[cfg(windows)]
        ("mfPeakHeldBytes", MF_PEAK_BYTES.load(Relaxed)),
        #[cfg(windows)]
        ("mfReadbacks", DECODE.frames.load(Relaxed)),
        #[cfg(windows)]
        ("mfReadbackBytes", DECODE.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("mfPaddingBytes", DECODE.padding.load(Relaxed)),
        #[cfg(windows)]
        ("mfCopyMapNs", DECODE.wait.load(Relaxed)),
        #[cfg(windows)]
        ("mfBackgroundReadbacks", background.0),
        #[cfg(windows)]
        ("mfBackgroundReadbackBytes", background.1),
        #[cfg(windows)]
        ("mfBackgroundPaddingBytes", background.2),
        #[cfg(windows)]
        ("mfBackgroundCopyMapNs", background.3),
        #[cfg(windows)]
        ("amfDeviceInputs", AMF_DEVICE.frames.load(Relaxed)),
        #[cfg(windows)]
        ("amfDeviceBytes", AMF_DEVICE.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("amfDeviceWaitNs", AMF_DEVICE.wait.load(Relaxed)),
        #[cfg(windows)]
        ("amfDeviceCopyNs", AMF_DEVICE.fill.load(Relaxed)),
        #[cfg(windows)]
        ("amfDeviceDeclined", AMF_DECLINED.load(Relaxed)),
        #[cfg(windows)]
        ("amfLateMapBytes", AMF_LATE_MAP.load(Relaxed)),
        #[cfg(windows)]
        ("amfHostNv12Inputs", AMF_NV12.frames.load(Relaxed)),
        #[cfg(windows)]
        ("amfHostNv12Bytes", AMF_NV12.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("amfHostNv12FillNs", AMF_NV12.fill.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceInputs", DEVICE.frames.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceBytes", DEVICE.bytes.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDevicePaddingBytes", DEVICE.padding.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceExportNs", DEVICE.wait.load(Relaxed)),
        #[cfg(windows)]
        // Successful slot preparation includes registration, fence wait,
        // import on cache miss, copy and map. Do not sum with those stages.
        ("nvencDevicePrepareNs", DEVICE.fill.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceImportNs", NV_IMPORT.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceImports", NV_IMPORTS.load(Relaxed)),
        #[cfg(windows)]
        ("nvencLateMapBytes", NV_LATE_MAP.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceDeclined", NV_DECLINED.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceReused", NV_REUSED.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceWaitNs", NV_WAIT.load(Relaxed)),
        #[cfg(windows)]
        ("nvencDeviceCopyNs", NV_COPY.load(Relaxed)),
        #[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
        ("nvencInputs", ENCODE.frames.load(Relaxed)),
        #[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
        ("nvencInputBytes", ENCODE.bytes.load(Relaxed)),
        #[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
        ("nvencPaddingBytes", ENCODE.padding.load(Relaxed)),
        #[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
        ("nvencLockNs", ENCODE.wait.load(Relaxed)),
        #[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
        ("nvencFillNs", ENCODE.fill.load(Relaxed)),
    ]
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn host_recovery_is_a_transfer_not_a_resident_submission() {
        use std::time::Duration;
        let resident = || filmcraft_export::hw_encode_stats().resident_frames;
        let before = resident();
        let mapped = AMF_NV12.frames.load(Relaxed);
        amf_host_nv12(4, 2, Duration::ZERO);
        assert!(AMF_NV12.frames.load(Relaxed) > mapped);
        assert_eq!(resident(), before);
        amf_device(4, 2, Duration::ZERO, Duration::ZERO);
        device_encoded(4, 2, 4, Duration::ZERO, Duration::ZERO);
        assert_eq!(resident() - before, 2);
    }
}
