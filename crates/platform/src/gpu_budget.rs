//! Process-wide memory accounting for decoded surfaces and linked GPU buffers.
//! OS backends provide samples. The renderer plans its lane count against the
//! remaining allowance before it allocates any shared images.
use crate::transfers::{DEFERRED_LIVE, IMPORT_LIVE, LINK_ADMISSION_FREE, LINK_SHARED, LINK_SINGLE, LINK_UNMEASURED, LINK_WORK, LOCAL_BUDGET, LOCAL_USAGE};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    atomic::Ordering::{Acquire, Relaxed},
};
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[allow(unsafe_code)]
mod linux;

const MIB: u64 = 1024 * 1024;
const FALLBACK_ROOM: u64 = 512 * MIB;

/// Adapter-local bytes at one instant. Usage already covers existing resources.
#[derive(Clone, Copy)]
pub struct Sample {
    pub budget: u64,
    pub usage: u64,
    pub dedicated: u64,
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

#[derive(Default)]
pub struct Monitor {
    last: Option<(Instant, Option<Sample>)>,
    sampled: Charges,
    adapter: Option<[u8; 8]>,
    covered: Vec<(Weak<Lease>, u64)>,
}
/// The byte reservation is always authoritative. Keep the existing small-device
/// guard for tiny videos, but let larger budgets hold more full HD decoder copies.
/// One additional slot per 2 MiB of headroom keeps resource counts bounded even
/// for thumbnails. A shrinking budget blocks new reservations, never live readers.
pub fn frame_limit(bytes: u64) -> usize {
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
        Self { planes: IMPORT_LIVE.load(Relaxed), deferred: DEFERRED_LIVE.load(Relaxed), shared: LINK_SHARED.load(Relaxed) }
    }
    fn total(self, work: u64) -> u64 {
        work.saturating_add(self.shared).saturating_add(self.deferred).saturating_add(self.planes)
    }

    // Without a driver sample the link and decoder must share one allowance.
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

impl Monitor {
    #[cfg(windows)]
    pub(crate) fn for_adapter(adapter: Option<[u8; 8]>) -> Self {
        Self { adapter, ..Default::default() }
    }

    /// Validity belongs to the most recent reading, independently of the
    /// resulting cache capacities (a measured zero is significant).
    pub fn has_sample(&self) -> bool {
        matches!(self.last, Some((_, Some(_))))
    }

    /// Per-decoder high-water marks for deferred copies and imported planes.
    /// The caller holds its decoder's monitor lock while taking the sample.
    pub fn limits(&mut self, cap: u64, sample: impl FnOnce() -> Option<Sample>) -> (u64, u64) {
        let current = match self.last {
            Some((at, v)) if at.elapsed() < Duration::from_millis(150) => v,
            _ => {
                // Pin completed allocations only across the reading. Retaining
                // the leases until the next sample would block export handoff.
                let ready = ready_on(&ADMISSION.lock().unwrap_or_else(PoisonError::into_inner), self.adapter);
                self.sampled = Charges::read();
                let value = sample();
                self.covered.clear();
                if let Some(s) = value {
                    covered_links(s.usage, &ready, |l| self.covered.push((Arc::downgrade(l), l.shared)));
                }
                self.last = Some((Instant::now(), value));
                LOCAL_BUDGET.store(value.map_or(0, |v| v.budget), Relaxed);
                LOCAL_USAGE.store(value.map_or(0, |v| v.usage), Relaxed);
                value
            }
        };
        // These are estimates for upcoming GPU work, not an extra charge for
        // all live shared buffers already included in the OS usage reading.
        let work = LINK_WORK.load(Relaxed);
        let live = Charges::read();
        // A different allocation made between two decoder requests must
        // never inherit a retired buffer's credit, even at the same size.
        self.sampled.shared = retained_credit(&self.covered);
        match current {
            Some(s) => s.limits(&mut self.sampled, live, work, cap),
            None => live.fallback_limits(work),
        }
    }
}

// Both views of a picture share one charge. The final HAL release or the
// producer fence, whichever comes last, returns the full native footprint.
pub struct ImportCharge<'a> {
    live: &'a AtomicU64,
    peak: &'a AtomicU64,
    charged: AtomicU64,
    limit: u64,
}
impl<'a> ImportCharge<'a> {
    pub fn reserve(live: &'a AtomicU64, peak: &'a AtomicU64, bytes: u64, limit: u64) -> Option<Arc<Self>> {
        let lease = Self { live, peak, charged: AtomicU64::new(0), limit };
        lease.add(bytes).then(|| Arc::new(lease))
    }
    fn add(&self, bytes: u64) -> bool {
        let Ok(prior) = self.live.try_update(Relaxed, Relaxed, |n| n.checked_add(bytes).filter(|v| *v <= self.limit)) else { return false };
        self.charged.fetch_add(bytes, Relaxed);
        self.peak.fetch_max(prior + bytes, Relaxed);
        true
    }
    pub fn pad(&self, native: u64, logical: u64) -> bool {
        native <= logical || self.add(native - logical)
    }
}
impl Drop for ImportCharge<'_> {
    fn drop(&mut self) {
        self.live.fetch_sub(self.charged.load(Relaxed), Relaxed);
    }
}

static ADMISSION: Mutex<Vec<Weak<Lease>>> = Mutex::new(Vec::new());
struct Lease {
    shared: u64,
    work: u64,
    adapter: Adapter,
    before: Option<u64>,
    allocated: Option<Arc<AtomicBool>>,
}
impl Lease {
    fn new(adapter: Adapter, shared: u64, work: u64, before: Option<u64>, allocated: Option<Arc<AtomicBool>>) -> Arc<Self> {
        LINK_SHARED.fetch_add(shared, Relaxed);
        LINK_WORK.fetch_add(work, Relaxed);
        Arc::new(Self { shared, work, adapter, before, allocated })
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        LINK_SHARED.fetch_sub(self.shared, Relaxed);
        LINK_WORK.fetch_sub(self.work, Relaxed);
    }
}

/// Re-sample the window's physical device for each preview or export claim.
/// A missing OS sample never permits speculative extra lanes.
#[derive(Clone, PartialEq, Eq)]
pub struct Adapter {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    vulkan: Option<wgpu::Adapter>,
    native: Option<([u8; 8], bool)>,
}

impl Adapter {
    #[cfg(windows)]
    pub fn new(luid: Option<[u8; 8]>, integrated: bool) -> Self {
        Self { native: luid.map(|id| (id, integrated)) }
    }

    pub fn unmeasured() -> Self {
        Self {
            native: None,
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            vulkan: None,
        }
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    pub fn vulkan(adapter: &wgpu::Adapter) -> Self {
        // Keep the live adapter for fresh readings. Do not assign Windows
        // LUID credits to Vulkan leases without matching decoder telemetry.
        Self { native: None, vulkan: Some(adapter.clone()) }
    }

    fn sample(&self) -> Option<Sample> {
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        if let Some(adapter) = &self.vulkan {
            return linux::sample(adapter);
        }

        #[cfg(windows)]
        if let Some((id, integrated)) = self.native {
            return crate::media_foundation::gpu::window_sample(id, integrated);
        }
        None
    }

    /// The planner receives local room after the driver margin, free storage
    /// and outstanding claims, in bytes. Return lanes, shared bytes and work bytes.
    /// Planning runs under the admission lock and must not re-enter this method.
    /// Keep a lease reference for every reader of the shared resources.
    pub fn reserve(
        &self,
        double: bool,
        choose: impl FnOnce(Option<u64>, Option<u64>, u64) -> Option<(usize, u64, u64)>,
    ) -> Result<(usize, Arc<dyn Send + Sync>), String> {
        self.reserve_planned(double, None, |sample, live, pending, covered| admit(sample, live.uncovered(covered), pending, double, choose))
    }

    /// Like [`Self::reserve`], but also check if retiring other links could
    /// make a refused request fit. The hint never authorizes an allocation.
    /// Each retry must take a fresh sample and use the real charges.
    /// Set `allocated` with release ordering only once all buffers exist.
    pub fn reserve_for_handoff(
        &self,
        double: bool,
        blocked: &mut bool,
        allocated: &Arc<AtomicBool>,
        choose: impl Fn(Option<u64>, Option<u64>, u64) -> Option<(usize, u64, u64)>,
    ) -> Result<(usize, Arc<dyn Send + Sync>), String> {
        self.reserve_planned(double, Some(allocated.clone()), |sample, live, pending, covered| {
            let plan = admit(sample, live.uncovered(covered), pending, double, &choose);
            *blocked = plan.is_none() && could_fit_after_retirement(sample, live, pending, double, choose);
            plan
        })
    }

    fn reserve_planned(
        &self,
        double: bool,
        allocated: Option<Arc<AtomicBool>>,
        plan: impl FnOnce(Option<Sample>, Charges, u64, u64) -> Option<Plan>,
    ) -> Result<(usize, Arc<dyn Send + Sync>), String> {
        let mut leases = ADMISSION.lock().unwrap_or_else(PoisonError::into_inner);
        leases.retain(|l| l.strong_count() > 0);
        // Pin completed allocations across the fresh sample. A pending
        // allocation or a different adapter never earns a credit.
        let ready = ready_on(&leases, self.native.map(|(id, _)| id));
        let sample = self.sample();
        let covered = sample.map_or(0, |s| covered_links(s.usage, &ready, |_| {}));
        let (lanes, shared, work, headroom) = plan(sample, Charges::read(), LINK_WORK.load(Relaxed), covered)
            .ok_or_else(|| format!("GPU budget too small for linked composition (room={:?})", sample.map(Sample::room)))?;
        if double && lanes == 1 {
            LINK_SINGLE.fetch_add(1, Relaxed);
        }
        if headroom.is_none() {
            LINK_UNMEASURED.fetch_add(1, Relaxed);
        }
        LINK_ADMISSION_FREE.store(headroom.unwrap_or(0), Relaxed);
        let lease = Lease::new(self.clone(), shared, work, sample.map(|s| s.usage), allocated);
        leases.push(Arc::downgrade(&lease));
        Ok((lanes, lease))
    }
}

fn ready_on(leases: &[Weak<Lease>], adapter: Option<[u8; 8]>) -> Vec<Arc<Lease>> {
    let Some(adapter) = adapter else { return Vec::new() };
    let mut ready: Vec<_> = leases
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|l| l.adapter.native.is_some_and(|(id, _)| id == adapter) && l.allocated.as_ref().is_some_and(|v| v.load(Acquire)))
        .collect();
    // Other resources can retire between claims. Fit against the low
    // baselines first, so an earlier high baseline cannot hide lower ranges.
    ready.sort_unstable_by_key(|l| l.before);
    ready
}

fn retained_credit(covered: &[(Weak<Lease>, u64)]) -> u64 {
    covered.iter().filter(|(l, _)| l.strong_count() != 0).map(|(_, bytes)| *bytes).sum()
}

fn covered_links<'a>(usage: u64, ready: &'a [Arc<Lease>], record: impl FnMut(&'a Arc<Lease>)) -> u64 {
    covered_by(usage, ready.iter().filter_map(|l| Some((l.before?, l.shared, l))), record)
}

// DXGI reports aggregate usage rather than per-buffer residency. Credit
// at most the observed growth since each reservation. Overlapping claims
// cannot spend the same growth twice, even if they started together.
fn covered_by<T>(usage: u64, ready: impl Iterator<Item = (u64, u64, T)>, mut record: impl FnMut(T)) -> u64 {
    let mut end = 0;
    let mut covered = 0;
    for (before, bytes, lease) in ready {
        let start = before.max(end);
        if bytes <= usage.saturating_sub(start) {
            end = start + bytes;
            covered += bytes;
            record(lease);
        }
    }
    covered
}

impl Charges {
    fn uncovered(self, covered: u64) -> Self {
        Self { shared: self.shared.saturating_sub(covered), ..self }
    }
}

type Plan = (usize, u64, u64, Option<u64>);

fn could_fit_after_retirement(
    sample: Option<Sample>,
    live: Charges,
    pending: u64,
    double: bool,
    choose: impl FnOnce(Option<u64>, Option<u64>, u64) -> Option<(usize, u64, u64)>,
) -> bool {
    if live.shared == 0 && pending == 0 {
        return false;
    }
    // The sample may already include linked buffers. Only these allocations
    // could restore physical room. Pending work is an estimate, not residency.
    let after = sample.map(|s| Sample { usage: s.usage.saturating_sub(live.shared), ..s });
    admit(after, Charges { shared: 0, ..live }, 0, double, choose).is_some()
}

fn admit(
    local: Option<Sample>,
    live: Charges,
    pending: u64,
    double: bool,
    choose: impl FnOnce(Option<u64>, Option<u64>, u64) -> Option<(usize, u64, u64)>,
) -> Option<Plan> {
    // Measured usage includes decoder allocations. Without it all live
    // charges, including decoder planes and copies, share one allowance.
    let active = if local.is_some() { pending.saturating_add(live.shared) } else { live.total(pending) };
    let room = local.map(Sample::room);
    let storage = local.map(|s| s.budget.saturating_sub(s.usage));
    let (lanes, shared, work) = choose(room, storage, active)?;
    let total = active.checked_add(shared)?.checked_add(work)?;
    if lanes == 0 || lanes > 1 + usize::from(double && local.is_some()) || shared == 0 || total > room.unwrap_or(FALLBACK_ROOM) {
        return None;
    }
    Some((lanes, shared, work, room.map(|available| available - total)))
}

#[cfg(test)]
mod tests {
    use super::{Adapter, AtomicU64, Charges, ImportCharge, MIB, Relaxed, Sample};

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
        // An HD export claim supplied by the lane planner. Admission must
        // reject it if the decoder has already spent the fallback allowance.
        let export = |live: Charges| super::admit(None, live, 0, true, |_, _, _| Some((1, 3 * frame, 10 * frame)));
        let idle = Charges::default();
        let (copies, planes) = idle.fallback_limits(0);
        assert!(export(Charges { deferred: copies, planes, ..idle }).is_none());
        let (_, shared, work, headroom) = export(idle).unwrap();
        assert_eq!(headroom, None);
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
    fn decoder_sample_validity_is_independent_of_capacity() {
        let mut monitor = super::Monitor::default();
        let _ = monitor.limits(64 * MIB, || None);
        assert!(!monitor.has_sample());
        let mut exhausted = super::Monitor::default();
        assert_eq!(exhausted.limits(64 * MIB, || Some(Sample { budget: MIB, usage: MIB, dedicated: MIB })), (0, 0));
        assert!(exhausted.has_sample());
    }

    #[test]
    fn only_observed_growth_credits_completed_handoff_buffers() {
        let card = Sample { budget: 1024 * MIB, usage: 640 * MIB, dedicated: 1024 * MIB };
        let live = Charges { shared: 128 * MIB, ..Default::default() };
        let request = |_: Option<u64>, _: Option<u64>, _| Some((1, 64 * MIB, 128 * MIB));
        let fits = |covered| super::admit(Some(card), live.uncovered(covered), 32 * MIB, false, request).is_some();
        let ready = [(512 * MIB, live.shared, ())];
        assert!(!fits(super::covered_by(card.usage, std::iter::empty(), |()| {})));
        assert!(!fits(super::covered_by(512 * MIB, ready.into_iter(), |_| {})));
        assert!(fits(super::covered_by(card.usage, ready.into_iter(), |_| {})));
        assert_eq!(super::covered_by(card.usage, ready.into_iter().chain(ready), |_| {}), live.shared);
    }

    #[test]
    fn decoder_credit_is_bound_to_completed_allocations_on_the_sampled_adapter() {
        use super::{Arc, AtomicBool, Lease, covered_links, ready_on, retained_credit};
        let id = [1; 8];
        let claim = |adapter, before, allocated| {
            let mut device = Adapter::unmeasured();
            device.native = Some((adapter, false));
            Lease::new(device, 32, 0, Some(before), Some(Arc::new(AtomicBool::new(allocated))))
        };
        let older = claim(id, 64, true);
        let lower = claim(id, 32, true);
        let pending = claim(id, 0, false);
        let other = claim([2; 8], 0, true);
        let leases = [&older, &lower, &pending, &other].map(Arc::downgrade);
        let mut covered = Vec::new();
        let ready = ready_on(&leases, Some(id));
        assert_eq!(covered_links(96, &ready, |l| covered.push((Arc::downgrade(l), l.shared))), older.shared + lower.shared);
        assert_eq!(covered.len(), 2);
        assert!(ready_on(&leases, None).is_empty());
        drop(ready);
        drop(older);
        // A reservation that materialized after the sample cannot take
        // over the retired allocation's credit until the next sample.
        pending.allocated.as_ref().unwrap().store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(retained_credit(&covered), lower.shared);
        assert_eq!(covered_links(96, &ready_on(&leases, Some(id)), |_| {}), lower.shared + pending.shared);
    }

    #[test]
    fn measured_admission_charges_live_buffers_and_work_but_not_decoder_usage_twice() {
        let card = Sample { budget: 2048 * MIB, usage: 512 * MIB, dedicated: 2048 * MIB };
        let live = Charges { planes: 128 * MIB, deferred: 64 * MIB, shared: 48 * MIB };
        let pending = 128 * MIB;
        let (_, shared, work, headroom) = super::admit(Some(card), live, pending, false, |room, storage, active| {
            assert_eq!(room, Some(card.room()));
            assert_eq!(storage, Some(card.budget - card.usage));
            assert_eq!(active, pending + live.shared);
            Some((1, 96 * MIB, 320 * MIB))
        })
        .unwrap();
        assert_eq!(headroom, Some(card.room() - pending - live.shared - shared - work));
    }

    #[test]
    fn handoff_rechecks_physical_room_without_releasing_decoders_or_speculative_work() {
        let card = Sample { budget: 1024 * MIB, usage: 512 * MIB, dedicated: 1024 * MIB };
        let live = Charges { shared: 128 * MIB, planes: 128 * MIB, deferred: 64 * MIB };
        let work = 256 * MIB;
        // Even removing the accounting charge cannot make this fit until
        // the driver sees the old shared allocation disappear.
        let request = |_: Option<u64>, _: Option<u64>, _| Some((1, 128 * MIB, 320 * MIB));
        assert!(super::admit(Some(card), Charges::default(), 0, false, request).is_none());
        assert!(super::could_fit_after_retirement(Some(card), live, work, false, request));
        assert!(!super::could_fit_after_retirement(Some(card), Charges::default(), work, false, request));
        assert!(!super::could_fit_after_retirement(None, live, work, false, request));
        assert!(!super::could_fit_after_retirement(None, Charges::default(), 0, false, request));
    }

    #[test]
    fn unmeasured_link_holds_its_budget_until_the_last_reader() {
        let adapter = Adapter::unmeasured();
        let claim = |room: Option<u64>, storage: Option<u64>, _active| {
            assert!(room.is_none() && storage.is_none());
            Some((1, super::FALLBACK_ROOM / 2, super::FALLBACK_ROOM / 4))
        };
        assert!(adapter.reserve(true, |_, _, _| None).is_err());
        assert!(adapter.reserve(true, |_, _, _| Some((2, 1, 1))).is_err());
        assert!(adapter.reserve(false, |_, _, _| Some((1, u64::MAX, 1))).is_err());
        let (_, lease) = adapter.reserve(true, claim).unwrap();
        let reader = lease.clone();
        drop(lease);
        assert!(adapter.reserve(false, claim).is_err());
        drop(reader);
        assert!(adapter.reserve(false, claim).is_ok());
    }
}
