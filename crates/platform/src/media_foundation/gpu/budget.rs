//! One admission policy for the decoder cache and linked GPU buffers.
//! Recheck the OS allocation on the decoder's actual adapter, including
//! application usage outside these caches. Never release in-flight surfaces.
use super::Gpu;
use crate::transfers::{LINK_SHARED, LINK_SINGLE, LINK_WORK, LOCAL_BUDGET, LOCAL_USAGE, MF_BUDGET, MF_HELD_BYTES, MF_PRESSURE, WORKER_FREE};
use crate::transfers::{MF_IMPORT_DENIED, MF_IMPORT_LIMIT, MF_IMPORT_LIVE, MF_IMPORT_PEAK};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, atomic::Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
    IDXGIFactory4,
};
use windows::core::Interface;

const MIB: u64 = 1024 * 1024;
const FALLBACK_ROOM: u64 = 512 * MIB;
#[derive(Clone, Copy)]
struct Sample {
    budget: u64,
    usage: u64,
    dedicated: u64,
}
impl Sample {
    fn room(self) -> u64 {
        // Leave capacity for the window, driver, command lists and transient resources.
        let margin = (self.budget / 8).clamp(128 * MIB, 1024 * MIB);
        self.budget.saturating_sub(self.usage).saturating_sub(margin)
    }
    fn cache(self, work: u64, held: u64, cap: u64) -> u64 {
        let free = self.room().saturating_sub(work);
        if free == 0 {
            return 0;
        }
        // Account for copies already charged in CurrentUsage. The same picture
        // can also need imported planes, a compositor target and GPU effects.
        let device_cap = if self.dedicated < 512 * MIB { 128 * MIB } else { self.dedicated / 12 };
        cap.min(device_cap).min(self.budget / 12).min(free.saturating_add(held) / 6)
    }
}
fn sample(adapter: &IDXGIAdapter3, shared: bool) -> Option<Sample> {
    let mut m = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: node zero of the underlying live decoder/window adapter. No
    // pointers escape. Both COM methods fill caller-owned output structs.
    let dedicated = unsafe {
        let segment = if shared { DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL } else { DXGI_MEMORY_SEGMENT_GROUP_LOCAL };
        adapter.QueryVideoMemoryInfo(0, segment, &mut m).ok()?;
        adapter.GetDesc().ok()?.DedicatedVideoMemory as u64
    };
    Some(Sample { budget: m.Budget, usage: m.CurrentUsage, dedicated })
}
fn window_sample(luid: [u8; 8], integrated: bool, shared: bool) -> Option<(Sample, bool)> {
    let id = i64::from_le_bytes(luid);
    // SAFETY: the LUID is the Vulkan physical device's Windows identifier.
    // DXGI returns an owned interface or an error for an unavailable adapter.
    let adapter = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
        factory.EnumAdapterByLuid::<IDXGIAdapter3>(LUID { LowPart: id as u32, HighPart: (id >> 32) as i32 }).ok()?
    };
    let nonlocal = integrated.then(|| sample(&adapter, true)).flatten();
    // In a unified OS segment the small Vulkan heap describes a carve-out.
    // DXGI charges even pageable local allocations against the same budget.
    let unified = nonlocal.is_some_and(|s| s.budget == 0 && s.usage == 0);
    let selected = if shared && !unified { nonlocal? } else { sample(&adapter, false)? };
    Some((selected, unified))
}
fn decoder_sample(gpu: &Gpu) -> Option<Sample> {
    let device: IDXGIDevice = gpu.device.cast().ok()?;
    // SAFETY: GetAdapter acquires its own reference from a live DXGI device.
    let adapter: IDXGIAdapter3 = unsafe { device.GetAdapter() }.ok()?.cast().ok()?;
    sample(&adapter, false)
}
#[derive(Default)]
pub(super) struct Monitor {
    last: Option<(Instant, Option<Sample>)>,
    sampled: Charges,
}
/// The byte reservation is always authoritative. Keep the existing small-device
/// guard for tiny videos, but let larger budgets hold more full HD decoder copies.
/// One additional slot per 2 MiB of headroom keeps resource counts bounded even
/// for thumbnails. A shrinking budget blocks new reservations, never live readers.
pub(super) fn frame_limit(bytes: u64) -> usize {
    (bytes / (2 * MIB)).clamp(128, 1024) as usize
}

#[derive(Default, Clone, Copy)]
struct Charges {
    planes: u64,
    deferred: u64,
    shared: u64,
}
impl Charges {
    fn read() -> Self {
        Self { planes: MF_IMPORT_LIVE.load(Relaxed), deferred: MF_HELD_BYTES.load(Relaxed), shared: LINK_SHARED.load(Relaxed) }
    }
    fn total(self, work: u64) -> u64 {
        work.saturating_add(self.shared).saturating_add(self.deferred).saturating_add(self.planes)
    }

    // Without a DXGI sample the link and decoder must share one allowance.
    // Keep the existing 1:2 split for new copies and their imported planes.
    fn fallback_limits(self, work: u64) -> (u64, u64) {
        let spare = FALLBACK_ROOM.saturating_sub(self.total(work));
        if spare == 0 {
            return (0, 0);
        }
        let copies = spare / 3;
        (self.deferred.saturating_add(copies).min(64 * MIB), self.planes.saturating_add(spare - copies).min(128 * MIB))
    }
}

impl Sample {
    // The OS reading includes existing allocations. Charge growth since that
    // reading immediately, without treating a release as newly available room
    // until the driver observes it. Never add the same plane twice.
    fn limits(self, sampled: &mut Charges, live: Charges, work: u64, cap: u64) -> (u64, u64) {
        // Only surviving allocations are still covered by this sample. Keep
        // the low point until the next reading so replacements cost room too.
        sampled.shared = sampled.shared.min(live.shared);
        sampled.planes = sampled.planes.min(live.planes);
        sampled.deferred = sampled.deferred.min(live.deferred);
        let work = work.saturating_add(live.shared.saturating_sub(sampled.shared));
        let imports = live.planes.saturating_sub(sampled.planes);
        let deferred = live.deferred.saturating_sub(sampled.deferred);
        let cache = self.cache(work.saturating_add(imports), sampled.deferred, cap);
        // Keep space for the transient split, render targets and in-flight work.
        let available = self.room().saturating_sub(work).saturating_sub(deferred);
        let planes = if available == 0 { 0 } else { sampled.planes.saturating_add(available / 2).min(self.budget / 6) };
        (cache, planes)
    }
}

pub(super) fn limits(gpu: &Gpu) -> (u64, u64) {
    static CAP: OnceLock<u64> = OnceLock::new();
    let cap = *CAP.get_or_init(|| {
        std::env::var("FILMCRAFT_MF_CACHE_MIB").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| (64..=2048).contains(v)).unwrap_or(2048) * MIB
    });
    let mut monitor = gpu.memory.lock().unwrap_or_else(PoisonError::into_inner);
    let current = match monitor.last {
        Some((at, v)) if at.elapsed() < Duration::from_millis(150) => v,
        _ => {
            monitor.sampled = Charges::read();
            let value = decoder_sample(gpu);
            monitor.last = Some((Instant::now(), value));
            LOCAL_BUDGET.store(value.map_or(0, |v| v.budget), Relaxed);
            LOCAL_USAGE.store(value.map_or(0, |v| v.usage), Relaxed);
            value
        }
    };
    // These are estimates for upcoming GPU work, not an extra charge for
    // all live shared buffers already included in the OS usage reading.
    let work = LINK_WORK.load(Relaxed);
    let live = Charges::read();
    let (limit, planes) = match current {
        Some(s) => s.limits(&mut monitor.sampled, live, work, cap),
        None => live.fallback_limits(work),
    };
    MF_IMPORT_LIMIT.store(planes, Relaxed);
    MF_BUDGET.store(limit, Relaxed);
    crate::transfers::MF_FRAME_CAP.store(frame_limit(limit) as u64, Relaxed);
    (limit, planes)
}
pub(super) fn allow_import(gpu: &Gpu) -> bool {
    if limits(gpu).1 == 0 {
        MF_PRESSURE.fetch_add(1, Relaxed);
        return false;
    }
    true
}

// Both views of a picture share one charge. The final HAL release or the
// producer fence, whichever comes last, returns the full native footprint.
pub(super) struct ImportCharge<'a> {
    live: &'a AtomicU64,
    peak: &'a AtomicU64,
    charged: AtomicU64,
    limit: u64,
}
impl<'a> ImportCharge<'a> {
    fn reserve(live: &'a AtomicU64, peak: &'a AtomicU64, bytes: u64, limit: u64) -> Option<Arc<Self>> {
        let lease = Self { live, peak, charged: AtomicU64::new(0), limit };
        lease.add(bytes).then(|| Arc::new(lease))
    }
    fn add(&self, bytes: u64) -> bool {
        let Ok(prior) = self.live.try_update(Relaxed, Relaxed, |n| n.checked_add(bytes).filter(|v| *v <= self.limit)) else { return false };
        self.charged.fetch_add(bytes, Relaxed);
        self.peak.fetch_max(prior + bytes, Relaxed);
        true
    }
    pub(super) fn pad(&self, native: u64, logical: u64) -> bool {
        native <= logical || self.add(native - logical)
    }
}
impl Drop for ImportCharge<'_> {
    fn drop(&mut self) {
        self.live.fetch_sub(self.charged.load(Relaxed), Relaxed);
    }
}

pub(super) fn reserve_planes(gpu: &Gpu, w: u32, h: u32) -> Option<Arc<ImportCharge<'static>>> {
    let luma = u64::from(w) * u64::from(h);
    let bytes = luma.checked_add(luma / 2)?;
    ImportCharge::reserve(&MF_IMPORT_LIVE, &MF_IMPORT_PEAK, bytes, limits(gpu).1)
}

pub(super) fn import_declined() {
    MF_IMPORT_DENIED.fetch_add(1, Relaxed);
    MF_PRESSURE.fetch_add(1, Relaxed);
}

static ADMISSION: Mutex<()> = Mutex::new(());
struct Lease {
    shared: u64,
    work: u64,
}
impl Drop for Lease {
    fn drop(&mut self) {
        LINK_SHARED.fetch_sub(self.shared, Relaxed);
        LINK_WORK.fetch_sub(self.work, Relaxed);
    }
}

#[derive(Clone, Copy, Debug)]
enum Buffers {
    Pair { frame: u64, allocation: u64 },
    BufferedPreview { frame: u64, allocation: u64 },
    Foreground { frame: u64 },
    ParallelForeground { frame: u64 },
}

impl From<(u64, u64)> for Buffers {
    fn from((frame, allocation): (u64, u64)) -> Self {
        Self::Pair { frame, allocation }
    }
}

fn choose(local: Option<Sample>, storage: Option<u64>, active: u64, buffers: impl Into<Buffers>, export: bool, double: bool) -> Option<(usize, u64, u64)> {
    // Shared allocations include native padding. Render targets and transfer
    // counters still use the logical pixel size.
    let buffers = buffers.into();
    let (frame, lane) = match buffers {
        Buffers::Pair { frame, allocation } | Buffers::BufferedPreview { frame, allocation } if allocation >= frame => (frame, allocation.checked_mul(2)?),
        Buffers::Foreground { frame } | Buffers::ParallelForeground { frame } if export => (frame, frame),
        _ => return None,
    };
    if frame == 0 {
        return None;
    }
    // Program monitor: two working images. Export: four renderers,
    // compositing and conversion targets, and a ring of smaller NV12 images.
    // A direct foreground also needs a second RGBA16F render target per
    // renderer for full-precision blending, even on a simple timeline.
    let work = frame.checked_mul(match buffers {
        Buffers::Foreground { .. } | Buffers::ParallelForeground { .. } => 12,
        _ if export => 10,
        _ => 2,
    })?;
    let room = local.map_or(FALLBACK_ROOM, Sample::room).saturating_sub(active);
    // The device and effect pipelines already exist. Protect a fraction
    // of what is still available, even on a small integrated carve-out.
    let storage_limit = storage.map_or(FALLBACK_ROOM, |free| free.saturating_sub((free / 4).clamp(24 * MIB, 128 * MIB)));
    // Buffered lanes share a renderer. Independent renderers each need
    // their own full working set. Never speculate on an unknown budget.
    let two = double && local.is_some() && storage.is_some();
    for lanes in (1..=1 + usize::from(two)).rev() {
        let renderers = if matches!(buffers, Buffers::ParallelForeground { .. }) { lanes } else { 1 };
        let Some(work) = work.checked_mul(renderers as u64) else { continue };
        // Two additional immutable RGBA8 views can outlive the producer
        // slots. A single slot never detaches a view ahead of presentation.
        let extra = if lanes == 2 && matches!(buffers, Buffers::BufferedPreview { .. }) { frame.div_ceil(2) } else { 0 };
        let Some(work) = work.checked_add(extra) else { continue };
        let Some(shared) = lane.checked_mul(lanes as u64) else { continue };
        if shared.checked_add(work).is_some_and(|total| total <= room) && shared <= storage_limit {
            return Some((lanes, shared, work));
        }
    }
    None
}
/// Charge the full lane allocation (including a cached foreground) and the
/// renderer to the same window device before allocation. The last client
/// releases the claim, including on setup error, cancellation or device loss.
pub fn reserve_link(
    luid: Option<[u8; 8]>,
    integrated: bool,
    (frame, allocation): (u64, u64),
    export: bool,
    double: bool,
) -> Result<(usize, Arc<dyn Send + Sync>), String> {
    let buffers = if !export && double { Buffers::BufferedPreview { frame, allocation } } else { (frame, allocation).into() };
    reserve(luid, integrated, buffers, export, double)
}

/// Reserve one finished foreground image per export lane. The consumer
/// composites it directly, so the shared source and output pair is absent.
/// The export renderers still need their full working set.
pub fn reserve_foreground_export(luid: Option<[u8; 8]>, integrated: bool, frame: u64, double: bool) -> Result<(usize, Arc<dyn Send + Sync>), String> {
    reserve(luid, integrated, Buffers::Foreground { frame }, true, double)
}

/// Reserve up to two independent foreground renderers and their finished images.
/// The caller checks host memory before requesting parallel GPU work.
pub fn reserve_parallel_foreground_export(luid: Option<[u8; 8]>, integrated: bool, frame: u64) -> Result<(usize, Arc<dyn Send + Sync>), String> {
    reserve(luid, integrated, Buffers::ParallelForeground { frame }, true, true)
}

fn reserve(luid: Option<[u8; 8]>, integrated: bool, buffers: Buffers, export: bool, double: bool) -> Result<(usize, Arc<dyn Send + Sync>), String> {
    let _guard = ADMISSION.lock().unwrap_or_else(PoisonError::into_inner);
    let window = luid.and_then(|id| window_sample(id, integrated, false));
    let unified = window.is_some_and(|(_, unified)| unified);
    let local = window.map(|(sample, _)| sample);
    // Keep at least three quarters of unified memory available to the system.
    let local = local.map(|s| if unified { Sample { budget: s.budget.saturating_sub(s.usage) / 4, usage: 0, ..s } } else { s });
    let live = Charges::read();
    let pending = LINK_WORK.load(Relaxed);
    // A real sample already includes decoder allocations in CurrentUsage.
    let active = if local.is_some() { pending.saturating_add(live.shared) } else { live.total(pending) };
    let storage = local.map(|s| s.budget.saturating_sub(s.usage));
    let (lanes, shared, work) = choose(local, storage, active, buffers, export, double).ok_or_else(|| {
        format!(
            "GPU budget too small for linked composition (unified={unified}, room={:?}, active={active}, buffers={buffers:?}, export={export})",
            local.map(Sample::room)
        )
    })?;
    let lease = Lease { shared, work };
    if double && lanes == 1 {
        LINK_SINGLE.fetch_add(1, Relaxed);
    }
    WORKER_FREE.store(0, Relaxed);
    LINK_SHARED.fetch_add(lease.shared, Relaxed);
    LINK_WORK.fetch_add(lease.work, Relaxed);
    Ok((lanes, Arc::new(lease)))
}

#[cfg(test)]
mod tests {
    use super::{AtomicU64, Charges, ImportCharge, MIB, Relaxed, Sample, choose};

    #[test]
    fn split_planes_keep_their_charge_through_the_last_reader_and_failed_import() {
        let live = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let pair = ImportCharge::reserve(&live, &peak, 60, 100).unwrap();
        let pending = pair.clone();
        assert!(pair.pad(48, 40));
        assert!(pair.pad(24, 20));
        drop(pair);
        assert!(ImportCharge::reserve(&live, &peak, 30, 100).is_none());
        let next = ImportCharge::reserve(&live, &peak, 24, 100).unwrap();
        assert!(!next.pad(32, 24));
        drop(next);
        assert_eq!(live.load(Relaxed), 48 + 24);
        assert!(peak.load(Relaxed) > live.load(Relaxed));
        drop(pending);
        assert_eq!(live.load(Relaxed), 0);
        assert!(ImportCharge::reserve(&live, &peak, 100, 100).is_some());
    }

    #[test]
    fn freshly_imported_planes_and_new_link_sessions_reduce_speculative_room() {
        let card = Sample { budget: 2048 * MIB, usage: 1280 * MIB, dedicated: 2048 * MIB };
        let mut empty = Charges::default();
        let base = card.limits(&mut empty, Charges::default(), 0, u64::MAX);
        let live = Charges { planes: 128 * MIB, shared: 64 * MIB, deferred: 32 * MIB };
        let busy = card.limits(&mut empty, live, 0, u64::MAX);
        assert!(busy.0 < base.0 && busy.1 < base.1);
        let exporting = card.limits(&mut empty, live, 512 * MIB, u64::MAX);
        assert_eq!(exporting, (0, 0));
        let mut reading = live;
        let sampled = card.limits(&mut reading, live, 0, u64::MAX);
        assert!(sampled.1 >= base.1 && sampled.0 >= base.0);
    }

    #[test]
    fn retired_buffers_cannot_fund_new_imports_before_the_next_os_sample() {
        let card = Sample { budget: 2048 * MIB, usage: 1280 * MIB, dedicated: 2048 * MIB };
        let mut sampled = Charges { planes: 128 * MIB, deferred: 64 * MIB, shared: 48 * MIB };
        let held = sampled;
        assert_eq!(card.limits(&mut sampled, held, card.room(), u64::MAX), (0, 0));
        let pending = card.room() - 32 * MIB;
        let room = card.limits(&mut sampled, Charges::default(), pending, u64::MAX);
        assert!(room.0 + room.1 <= card.room() - pending);
        let first = Charges { planes: room.1, ..Charges::default() };
        let next = card.limits(&mut sampled, first, pending, u64::MAX);
        assert_eq!(next.1, first.planes);
        assert!(next.0 < room.0);
        let restarted = Charges { shared: held.shared, ..first };
        assert_eq!(card.limits(&mut sampled, restarted, pending, u64::MAX), (0, 0));
    }

    #[test]
    fn without_dxgi_decoder_and_export_fit_one_fallback_allowance() {
        let frame = 1920 * 1080 * 16;
        let export = |live: Charges| choose(None, None, live.total(0), (frame, frame + frame / 2), true, true);
        let idle = Charges::default();
        let (copies, planes) = idle.fallback_limits(0);
        assert!(export(Charges { deferred: copies, planes, ..idle }).is_none());
        let (_, shared, work) = export(idle).unwrap();
        let active = Charges { shared, ..idle };
        let (limited, imports) = active.fallback_limits(work);
        assert!(limited < copies && imports < planes);
        assert!(limited + imports + shared + work <= super::FALLBACK_ROOM);
        assert_eq!(active.fallback_limits(u64::MAX), (0, 0));
    }

    #[test]
    fn cache_tracks_competing_work_and_saturates_when_over_budget() {
        let large = Sample { budget: 24 * 1024 * MIB, usage: 4 * 1024 * MIB, dedicated: 32 * 1024 * MIB };
        let small = Sample { budget: 2 * 1024 * MIB, usage: 768 * MIB, dedicated: 2 * 1024 * MIB };
        let cap = 1024 * MIB;
        let idle = small.cache(0, 0, cap);
        assert!(idle > 0 && idle < large.cache(0, 0, cap));
        assert!(small.cache(512 * MIB, 0, cap) < idle);
        let busy = Sample { usage: small.budget + MIB, ..small };
        assert_eq!(busy.cache(0, 128 * MIB, cap), 0);
        let shared = Sample { dedicated: 0, ..large };
        assert!(shared.cache(0, 0, cap) < large.cache(0, 0, cap));
    }

    #[test]
    fn large_cache_can_fill_with_hd_frames_before_the_resource_guard_trips() {
        let hd = 1920 * 1088 * 3 / 2;
        let capacity = |bytes: u64| (bytes / hd).min(super::frame_limit(bytes) as u64);
        let budget = 1024 * MIB;
        let held = capacity(budget) * hd;
        assert!(held <= budget && budget - held < hd);
        assert!(capacity(128 * MIB) < capacity(budget));
        // Ten independent 60-frame HD streams fit only with adequate headroom.
        let working_set = 10 * 60;
        assert!(capacity(budget) < working_set);
        assert!(capacity(budget * 2) >= working_set);
        assert_eq!(capacity(0), 0);
        assert!(super::frame_limit(budget) < (budget / (160 * 90)) as usize);
    }

    #[test]
    fn small_storage_heap_accepts_one_full_hd_pair_but_preserves_growth_room() {
        let frame = 1920 * 1080 * 16;
        let desktop = Sample { budget: 4 * 1024 * MIB, usage: 512 * MIB, dedicated: 512 * MIB };
        let request = |free| choose(Some(desktop), Some(free), 0, (frame, frame), true, true).map(|p| p.0);
        assert_eq!(request(115 * MIB), Some(1));
        assert_eq!(request(2 * frame + 8 * MIB), None);
        assert_eq!(request(0), None);
        assert_eq!(request(256 * MIB), Some(2));
    }

    #[test]
    fn allocation_padding_can_reduce_lane_count_without_changing_render_work() {
        let card = Sample { budget: 4 * 1024 * MIB, usage: 0, dedicated: 4 * 1024 * MIB };
        let frame = 1921 * 1080 * 16;
        let padded = frame + 4096;
        let room = card.room() - 14 * frame;
        let request = |size| choose(Some(card), Some(card.budget), room, (frame, size), true, true);
        let (lanes, _, work) = request(frame).unwrap();
        let (reduced, shared, same_work) = request(padded).unwrap();
        assert!(reduced < lanes);
        assert_eq!(shared, padded * 2 * reduced as u64);
        assert_eq!(same_work, work);
        assert!(request(frame - 1).is_none());
        assert!(request(u64::MAX).is_none());
    }

    #[test]
    fn preview_lookahead_yields_its_buffers_before_the_displayed_frame() {
        let frame = 1920 * 1080 * 16;
        let sizes = (frame, frame + frame / 2);
        let card = Sample { budget: 2048 * MIB, usage: 512 * MIB, dedicated: 2048 * MIB };
        let preview = |active, storage, double| choose(Some(card), storage, active, sizes, false, double);
        let single = preview(0, Some(card.budget), false).unwrap();
        let pair = preview(0, Some(card.budget), true).unwrap();
        assert!(pair.0 > single.0);
        assert_eq!(pair.1 - single.1, 3 * frame);
        assert_eq!(pair.2, single.2);
        let remaining = card.room() - single.1 - single.2;
        assert_eq!(preview(remaining, Some(card.budget), true), Some(single));
        assert!(preview(remaining + 1, Some(card.budget), true).is_none());
        assert_eq!(preview(0, Some(pair.1), true), Some(single));
        assert_eq!(preview(0, None, true), Some(single));
        assert_eq!(choose(None, None, 0, sizes, false, true), Some(single));
    }

    #[test]
    fn buffered_preview_yields_its_views_and_second_lane_together() {
        let card = Sample { budget: 2048 * MIB, usage: 512 * MIB, dedicated: 2048 * MIB };
        let frame = 1920 * 1080 * 16;
        let buffers = super::Buffers::BufferedPreview { frame, allocation: frame + frame / 2 };
        let request = |active, two| choose(Some(card), Some(card.budget), active, buffers, false, two);
        let pair = request(0, true).unwrap();
        let single = request(0, false).unwrap();
        assert!(pair.0 > single.0 && pair.2 > single.2);
        let room = card.room() - pair.1 - pair.2;
        assert_eq!(request(room, true), Some(pair));
        assert_eq!(request(room + 1, true), Some(single));
    }

    #[test]
    fn foreground_export_keeps_full_render_work_and_releases_only_the_extra_image_under_pressure() {
        let card = Sample { budget: 4 * 1024 * MIB, usage: 512 * MIB, dedicated: 4 * 1024 * MIB };
        let frame = 1920 * 1080 * 16;
        let buffers = super::Buffers::Foreground { frame };
        let request = |active, storage| choose(Some(card), storage, active, buffers, true, true);
        let full = choose(Some(card), Some(card.budget), 0, (frame, frame + frame / 2), true, true).unwrap();
        let pair = request(0, Some(card.budget)).unwrap();
        assert_eq!(pair.0, full.0);
        assert_eq!(pair.1 * 3, full.1);
        assert!(pair.2 > full.2 && pair.1 + pair.2 < full.1 + full.2);
        let remaining = card.room() - pair.2 - frame;
        let single = request(remaining, Some(card.budget)).unwrap();
        assert!(single.0 < pair.0);
        assert_eq!((single.1, single.2), (frame, pair.2));
        assert!(request(remaining + 1, Some(card.budget)).is_none());
        assert_eq!(request(0, Some(pair.1)), Some(single));
        assert_eq!(request(0, None), Some(single));
        assert_eq!(choose(None, None, 0, buffers, true, true), Some(single));
    }

    #[test]
    fn parallel_foreground_export_requires_two_complete_renderers_or_charges_only_one() {
        let card = Sample { budget: 4 * 1024 * MIB, usage: 512 * MIB, dedicated: 4 * 1024 * MIB };
        let frame = 1920 * 1080 * 16;
        let single = choose(Some(card), Some(card.budget), 0, super::Buffers::Foreground { frame }, true, false).unwrap();
        let buffers = super::Buffers::ParallelForeground { frame };
        let request = |active, storage| choose(Some(card), storage, active, buffers, true, true);
        let pair = request(0, Some(card.budget)).unwrap();
        assert_eq!(pair, (2, single.1 * 2, single.2 * 2));
        let available = card.room() - pair.1 - pair.2;
        assert_eq!(request(available, Some(card.budget)), Some(pair));
        assert_eq!(request(available + 1, Some(card.budget)), Some(single));
        assert_eq!(request(0, Some(pair.1)), Some(single));
        assert_eq!(request(0, None), Some(single));
        assert_eq!(choose(None, None, 0, buffers, true, true), Some(single));
        assert!(request(card.room() - single.1 - single.2 + 1, Some(card.budget)).is_none());
    }

    #[test]
    fn export_buffers_must_fit_storage_and_active_claims() {
        let card = Sample { budget: 8 * 1024 * MIB, usage: 1024 * MIB, dedicated: 8 * 1024 * MIB };
        let frame = 3840 * 2160 * 16;
        let count = |active, storage| choose(Some(card), Some(storage), active, (frame, frame), true, true).map(|p| p.0);
        assert_eq!(count(0, card.budget), Some(2));
        assert_eq!(count(0, 512 * MIB), Some(1));
        assert_eq!(count(0, 128 * MIB), None);
        assert_eq!(count(card.room() - 13 * frame, card.budget), Some(1));
        assert_eq!(count(card.room(), card.budget), None);
        assert!(choose(Some(card), Some(card.budget), 0, (u64::MAX, u64::MAX), true, true).is_none());
    }
}
