//! Sample the Windows decoder and window adapters. Memory accounting and
//! reservation lifetimes live in the platform-independent GPU budget.
use super::Gpu;
use crate::gpu_budget::Sample;
pub(super) use crate::gpu_budget::{ImportCharge, Monitor, frame_limit};
use crate::transfers::{IMPORT_LIVE, MF_BUDGET, MF_IMPORT_DENIED, MF_IMPORT_LIMIT, MF_IMPORT_PEAK, MF_PRESSURE};
use std::sync::{Arc, OnceLock, PoisonError, atomic::Ordering::Relaxed};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
    IDXGIFactory4,
};
use windows::core::Interface;

const MIB: u64 = 1024 * 1024;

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
pub(crate) fn window_sample(luid: [u8; 8], integrated: bool) -> Option<Sample> {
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
    let local = sample(&adapter, false)?;
    // Keep at least three quarters of unified memory available to the system.
    Some(if unified { Sample { budget: local.budget.saturating_sub(local.usage) / 4, usage: 0, ..local } } else { local })
}
fn decoder_sample(gpu: &Gpu) -> Option<Sample> {
    let device: IDXGIDevice = gpu.device.cast().ok()?;
    // SAFETY: GetAdapter acquires its own reference from a live DXGI device.
    let adapter: IDXGIAdapter3 = unsafe { device.GetAdapter() }.ok()?.cast().ok()?;
    sample(&adapter, false)
}
pub(super) fn limits(gpu: &Gpu) -> (u64, u64) {
    static CAP: OnceLock<u64> = OnceLock::new();
    let cap = *CAP.get_or_init(|| {
        std::env::var("FILMCRAFT_MF_CACHE_MIB").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| (64..=2048).contains(v)).unwrap_or(2048) * MIB
    });
    let mut monitor = gpu.memory.lock().unwrap_or_else(PoisonError::into_inner);
    let (limit, planes) = monitor.limits(cap, || decoder_sample(gpu));
    MF_IMPORT_LIMIT.store(planes, Relaxed);
    MF_BUDGET.store(limit, Relaxed);
    crate::transfers::MF_SAMPLE_VALID.store(monitor.has_sample(), Relaxed);
    crate::transfers::MF_PREFETCH_LIMIT.store(limit.min(planes), Relaxed);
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

/// The logical size of a `w`×`h` NV12 picture: the luma plane and the half-size chroma plane.
pub(super) fn plane_bytes(w: u32, h: u32) -> Option<u64> {
    let luma = u64::from(w) * u64::from(h);
    luma.checked_add(luma / 2)
}

pub(super) fn reserve_planes(gpu: &Gpu, w: u32, h: u32) -> Option<Arc<ImportCharge<'static>>> {
    ImportCharge::reserve(&IMPORT_LIVE, &MF_IMPORT_PEAK, plane_bytes(w, h)?, limits(gpu).1)
}

pub(super) fn import_declined() {
    MF_IMPORT_DENIED.fetch_add(1, Relaxed);
    MF_PRESSURE.fetch_add(1, Relaxed);
}
