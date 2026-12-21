//! An immutable, single-owner NV12 copy. The D3D11 decoder never writes a
//! texture after wgpu imports it. No decoder sample is retained by the GOP cache.
use super::budget::{ImportCharge, plane_bytes, reserve_planes};
use super::{Gpu, SurfaceFormat, sample_texture};
use crate::biplanar::Geometry;
use filmcraft_frame::{Nv12Surface, PixelData, VideoFrame};
use filmcraft_gpu::Nv12Textures;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL};
use windows::Win32::Graphics::Direct3D11::{D3D11_BOX, D3D11_FENCE_FLAG_NONE, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence, ID3D11Texture2D};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_STATE_COMMON, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::IMFSample;
use windows::core::Interface;

mod split;
mod vulkan;
pub use vulkan::{install_vulkan, open_vulkan};

enum Backend {
    Dx12(ID3D12Device),
    Vulkan(wgpu::Queue),
}

struct Target {
    device: wgpu::Device,
    backend: Backend,
    enabled: Arc<AtomicBool>,
}
static TARGET: Mutex<Option<Arc<Target>>> = Mutex::new(None);

/// Allow the GPU planner to request Windows resident pictures for this device.
pub fn install_dx12(device: &wgpu::Device) -> Option<Arc<AtomicBool>> {
    let mut slot = TARGET.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(current) = slot.as_ref().filter(|t| t.device == *device) {
        return Some(current.enabled.clone());
    }
    if let Some(old) = slot.take() {
        old.enabled.store(false, Ordering::Release);
    }
    if !filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_MF_DX12") || !device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
        return None;
    }
    // SAFETY: clone a COM reference under the HAL guard. Target keeps the owning device alive.
    let raw = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }?.raw_device().clone();
    // SAFETY: the retained device returns its adapter identifier by value.
    let id = unsafe { raw.GetAdapterLuid() };
    let luid = ((i64::from(id.HighPart) << 32) | i64::from(id.LowPart)).to_le_bytes();
    if let Err(why) = super::select_video_adapter(luid) {
        log::warn!("Media Foundation DX12 adapter unavailable: {why}");
        return None;
    }
    let enabled = Arc::new(AtomicBool::new(true));
    *slot = Some(Arc::new(Target { device: device.clone(), backend: Backend::Dx12(raw), enabled: enabled.clone() }));
    Some(enabled)
}

/// The textures of one picture. A DX12 copy keeps its budget charge for as long as the picture
/// lives, so the retained allocation counts against the import limit until it is released. A Vulkan
/// import's charge lives in its HAL allocation instead.
struct Picture {
    textures: Nv12Textures,
    _charge: Option<Arc<ImportCharge<'static>>>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture").field("textures", &self.textures).finish_non_exhaustive()
    }
}

pub(super) fn active_views(views: &Nv12Textures) -> bool {
    TARGET.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|target| target.enabled.load(Ordering::Acquire) && target.device == views.device)
}

impl Nv12Surface for Picture {
    fn has_gpu_views(&self) -> bool {
        active_views(&self.textures)
    }

    fn textures(&self) -> &dyn std::any::Any {
        &self.textures
    }
    fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
        // The GOP cache provides its private CPU re-decode for CPU consumers.
        Err("GPU preview requires a separate CPU decode for CPU access".into())
    }
}

pub(crate) fn vulkan_enabled() -> bool {
    TARGET.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|t| matches!(t.backend, Backend::Vulkan(_)) && t.enabled.load(Ordering::Acquire))
}

pub(super) enum Import<T> {
    Retry,
    Complete(Option<T>),
}

/// Prepare an existing private decoder copy on a frame worker. The original
/// NV12 surface remains available for a CPU consumer or device-loss fallback.
pub(super) fn cached_planes(gpu: &Gpu, src: &ID3D11Texture2D, g: Geometry, sample_cached: bool) -> Import<Nv12Textures> {
    let Some(target) = TARGET.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return Import::Retry };
    let Backend::Vulkan(queue) = &target.backend else { return Import::Complete(None) };
    if !target.enabled.load(Ordering::Acquire) {
        return Import::Complete(None);
    }
    let (x, y, w, h) = g.crop;
    if g.bits != 8 || w == 0 || h == 0 || (x | y | w | h) & 1 != 0 || w.max(h) > target.device.limits().max_texture_dimension_2d {
        return Import::Complete(None);
    }
    // The private cache validates the crop against the full allocation on insertion.
    let area = D3D11_BOX { left: x, top: y, right: x + w, bottom: y + h, front: 0, back: 1 };
    let started = Instant::now();
    let result = vulkan::import(&target.device, queue, gpu, src, 0, &area, sample_cached);
    if matches!(result, Ok(None)) {
        super::budget::import_declined();
        return Import::Retry;
    }
    Import::Complete(target.record(w, h, started, result))
}

pub(in crate::media_foundation) fn try_resident(gpu: &Gpu, sample: &IMFSample, format: SurfaceFormat, g: Geometry) -> Option<VideoFrame> {
    if !filmcraft_frame::wants_resident_nv12() {
        return None;
    }
    let target = TARGET.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
    if !target.enabled.load(Ordering::Acquire) {
        return None;
    }
    let (x, y, w, h) = g.crop;
    if format != SurfaceFormat::Nv12
        || g.bits != 8
        || w == 0
        || h == 0
        || (x | y | w | h) & 1 != 0
        || w.max(h) > target.device.limits().max_texture_dimension_2d
    {
        crate::transfers::MF_DECLINED.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let started = Instant::now();
    if matches!(target.backend, Backend::Dx12(_)) && !super::budget::allow_import(gpu) {
        return None;
    }
    target.record(w, h, started, target.import(gpu, sample, g))
}

impl Target {
    fn record<T>(&self, w: u32, h: u32, started: Instant, result: Result<Option<T>, String>) -> Option<T> {
        match result {
            // Pressure is temporary. Keep the target enabled for later frames.
            Ok(None) => {
                super::budget::import_declined();
                None
            }
            Ok(Some(frame)) => {
                crate::transfers::resident(w, h, started.elapsed());
                Some(frame)
            }
            Err(why) => {
                crate::transfers::MF_DECLINED.fetch_add(1, Ordering::Relaxed);
                if self.enabled.swap(false, Ordering::AcqRel) {
                    log::warn!("Windows GPU preview is using staging after a shared texture failed: {why}");
                }
                None
            }
        }
    }

    fn import(&self, gpu: &Gpu, sample: &IMFSample, g: Geometry) -> Result<Option<VideoFrame>, String> {
        let (src, index, desc) = sample_texture(sample, SurfaceFormat::Nv12)?;
        let (x, y, w, h) = g.crop;
        if x.checked_add(w).is_none_or(|right| right > desc.Width) || y.checked_add(h).is_none_or(|bottom| bottom > desc.Height) {
            return Err("decoder crop outside NV12 surface".into());
        }
        // SAFETY: the live decoder texture must be on the context that will copy it.
        if unsafe { src.GetDevice() }.map_err(|e| e.to_string())? != gpu.device {
            return Err("unexpected decoder device".into());
        }
        let area = D3D11_BOX { left: x, top: y, right: x + w, bottom: y + h, front: 0, back: 1 };

        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let desc = wgpu::TextureDescriptor {
            label: Some("MF NV12 preview"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::NV12,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let (textures, charge) = match &self.backend {
            Backend::Vulkan(queue) => {
                let Some(views) = vulkan::import(&self.device, queue, gpu, &src, index, &area, false)? else { return Ok(None) };
                (views, None)
            }
            Backend::Dx12(device) => {
                // Reserve the retained texture before creating it. Without room the caller reads the picture back instead.
                let Some(charge) = reserve_planes(gpu, w, h) else { return Ok(None) };
                let Some(raw) = Self::copy(device, gpu, &src, index, &area, &charge).map_err(|e| e.to_string())? else { return Ok(None) };
                // SAFETY: allocated for the same device, format and geometry. The copy
                // completed in COMMON, corresponding to PRESENT for a DX12 import.
                let texture = unsafe {
                    let hal = wgpu::hal::dx12::Device::texture_from_raw(raw, desc.format, desc.dimension, size, 1, 1);
                    self.device.create_texture_from_hal::<wgpu::hal::api::Dx12>(hal, &desc, wgpu::TextureUses::PRESENT)
                };
                let plane = |aspect, format| texture.create_view(&wgpu::TextureViewDescriptor { aspect, format: Some(format), ..Default::default() });
                let views = Nv12Textures {
                    device: self.device.clone(),
                    y: plane(wgpu::TextureAspect::Plane0, wgpu::TextureFormat::R8Unorm),
                    uv: plane(wgpu::TextureAspect::Plane1, wgpu::TextureFormat::Rg8Unorm),
                };
                (views, Some(charge))
            }
        };
        let picture = Picture { textures, _charge: charge };
        Ok(Some(VideoFrame { width: w, height: h, data: PixelData::Nv12(Arc::new(picture)), color: g.color, par: g.par, pts: filmcraft_time::Tick::ZERO }))
    }

    /// The private copy of the cropped picture, or `None` when its allocation does not fit the import limit.
    fn copy(
        raw: &ID3D12Device,
        gpu: &Gpu,
        src: &ID3D11Texture2D,
        index: u32,
        area: &D3D11_BOX,
        charge: &ImportCharge<'static>,
    ) -> windows::core::Result<Option<ID3D12Resource>> {
        let device: ID3D11Device5 = gpu.device.cast()?;

        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(area.right - area.left),
            Height: area.bottom - area.top,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        // The driver's footprint of the texture, padding included, replaces the logical NV12 size already charged.
        // SAFETY: a valid descriptor array for this live device.
        let native = unsafe { raw.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
        if !charge.pad(native, plane_bytes(area.right - area.left, area.bottom - area.top).unwrap_or(0)) {
            return Ok(None);
        }
        let mut resource: Option<ID3D12Resource> = None;

        // SAFETY: valid descriptors and live out-pointers, no input data or optimized clear.
        unsafe {
            raw.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_SHARED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource)?;
        }
        let resource = resource.ok_or_else(windows::core::Error::empty)?;

        // SAFETY: a private, unnamed NT handle. Close it once on both success and failure.
        // Opening a shared resource on a different physical adapter fails.
        let dst: ID3D11Texture2D = unsafe {
            let handle = raw.CreateSharedHandle(&resource, None, GENERIC_ALL.0, windows::core::PCWSTR::null())?;
            let result = device.OpenSharedResource1(handle);
            let _ = CloseHandle(handle);
            result?
        };
        submit_copy(gpu, src, index, area, Some(&dst), None)?.complete()?;
        Ok(Some(resource))
    }
}

/// Keep the producer fence live while the Vulkan worker prepares its
/// image imports. Recording commands is safe before completion. Submitting
/// them or returning a decoder-owned sample is not.
struct CopyFence {
    fence: ID3D11Fence,
    flushed: Instant,
}

fn submit_copy(
    gpu: &Gpu,
    src: &ID3D11Texture2D,
    index: u32,
    area: &D3D11_BOX,
    dst: Option<&ID3D11Texture2D>,
    split: Option<&windows::Win32::Graphics::Direct3D11::ID3D11CommandList>,
) -> windows::core::Result<CopyFence> {
    let device: ID3D11Device5 = gpu.device.cast()?;
    let context: ID3D11DeviceContext4 = gpu.context.cast()?;
    let mut fence: Option<ID3D11Fence> = None;
    // SAFETY: this device supports fences and receives a valid COM out pointer.
    unsafe {
        device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?;
    }
    let fence = fence.ok_or_else(windows::core::Error::empty)?;
    {
        let _guard = gpu.gate.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: subresource and even crop checked against the source, destination is
        // exactly the cropped size and both textures are NV12 on this D3D11 device.
        unsafe {
            if let Some(dst) = dst {
                context.CopySubresourceRegion(dst, 0, 0, 0, 0, src, index, Some(area));
            }
            if let Some(list) = split {
                context.ExecuteCommandList(list, true);
            }
            context.Signal(&fence, 1)?;
            context.Flush();
        }
    }
    Ok(CopyFence { fence, flushed: Instant::now() })
}

impl CopyFence {
    fn complete(self) -> windows::core::Result<()> {
        self.wait(false)
    }

    fn wait(self, trace_split: bool) -> windows::core::Result<()> {
        let start = Instant::now();
        let mut pending = false;
        let result = loop {
            // SAFETY: this live fence has exactly one signal on the producer
            // context. A device removal sentinel must never publish an image.
            match unsafe { self.fence.GetCompletedValue() } {
                1 => break Ok(()),
                0 if self.flushed.elapsed() < Duration::from_secs(2) => {
                    pending = true;
                    std::thread::yield_now();
                }
                _ => break Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "NV12 copy did not complete")),
            }
        };
        if trace_split {
            crate::transfers::plane_fence(start.duration_since(self.flushed), pending.then(|| start.elapsed()), result.is_err());
        }
        result
    }
}
