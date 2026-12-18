//! Keep pre-roll pictures on the decoder device until the GOP cache actually
//! serves them. The MFT gets its sample back immediately. This is a private
//! NV12 copy. A GPU request can later prepare views on the frame worker.
use super::{Gpu, Readback, SurfaceFormat, ensure_com, sample_texture};
use crate::{
    biplanar::{self, Geometry},
    transfers::{DEFERRED_LIVE, MF_DEFERRED, MF_DEFERRED_BYTES, MF_MATERIALIZED, MF_PEAK_BYTES},
};
use filmcraft_frame::{Nv12Surface, PixelData, VideoFrame};
use std::sync::{Arc, Mutex, PoisonError, atomic::Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::IMFSample;

// Tiny videos must not create an unbounded number of device resources either.
static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct Reservation(u64);
impl Reservation {
    fn acquire(bytes: u64, budget: u64) -> Option<Self> {
        let Ok(prior) = DEFERRED_LIVE.try_update(Relaxed, Relaxed, |n| n.checked_add(bytes).filter(|v| *v <= budget)) else {
            crate::transfers::MF_BYTE_LIMIT.fetch_add(1, Relaxed);
            return None;
        };
        let limit = super::budget::frame_limit(budget);
        if LIVE.try_update(Relaxed, Relaxed, |n| (n < limit).then_some(n + 1)).is_err() {
            crate::transfers::MF_FRAME_LIMIT.fetch_add(1, Relaxed);
            DEFERRED_LIVE.fetch_sub(bytes, Relaxed);
            return None;
        }
        MF_PEAK_BYTES.fetch_max(prior + bytes, Relaxed);
        Some(Self(bytes))
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Relaxed);
        DEFERRED_LIVE.fetch_sub(self.0, Relaxed);
    }
}

#[derive(Default)]
pub(in crate::media_foundation) struct DeferredCache(Arc<Mutex<Readback>>);
impl DeferredCache {
    pub(in crate::media_foundation) fn retain(&self, gpu: &Arc<Gpu>, sample: &IMFSample, format: SurfaceFormat, g: Geometry) -> Option<VideoFrame> {
        if format != SurfaceFormat::Nv12 || g.bits != 8 || (filmcraft_frame::wants_resident_nv12() && !super::resident::vulkan_enabled()) {
            return None;
        }
        let (src, index, mut desc) = sample_texture(sample, format).ok()?;
        let (x, y, w, h) = g.crop;
        if w == 0 || h == 0 || x.checked_add(w)? > desc.Width || y.checked_add(h)? > desc.Height || (desc.Width | desc.Height) % 2 != 0 {
            return None;
        }
        let bytes = u64::from(desc.Width) * u64::from(desc.Height) * 3 / 2;
        let reservation = Reservation::acquire(bytes, super::budget::limits(gpu).0)?;
        desc.ArraySize = 1;
        // Only the private cache copy can be bound directly. Decoder-owned
        // arrays still go through their validated subresource copy.
        desc.BindFlags = if x == 0 && y == 0 && super::resident::vulkan_enabled() { D3D11_BIND_SHADER_RESOURCE.0 as u32 } else { 0 };
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_DEFAULT;
        let mut dst = None;
        // SAFETY: single 2D NV12 surface matching the validated decoder subresource.
        // The COM out parameter owns the created resource, with no initial data.
        if unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut dst)) }.is_err() {
            if desc.BindFlags == 0 {
                return None;
            }
            // Some video devices only support NV12 copies without typed views.
            desc.BindFlags = 0;
            // SAFETY: identical private NV12 allocation without shader binding.
            unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut dst)) }.ok()?;
        }
        let tex = dst?;
        {
            let _gate = gpu.gate.lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: same device, format, dimensions and sample count. The sample
            // remains alive until the copy is queued. Reads use this same context.
            unsafe { gpu.context.CopySubresourceRegion(&tex, 0, 0, 0, 0, &src, index, None) };
        }
        MF_DEFERRED.fetch_add(1, Relaxed);
        MF_DEFERRED_BYTES.fetch_add(bytes, Relaxed);
        let held = Held { tex, desc, gpu: gpu.clone(), readback: self.0.clone(), geometry: g, _reservation: reservation };
        Some(VideoFrame {
            width: w,
            height: h,
            color: g.color,
            par: g.par,
            pts: filmcraft_time::Tick::ZERO,
            data: PixelData::Nv12(Arc::new(Picture { storage: Mutex::new(Storage { device: Some(held), cpu: None }), views: Default::default() })),
        })
    }
}

struct Held {
    tex: ID3D11Texture2D,
    desc: D3D11_TEXTURE2D_DESC,
    gpu: Arc<Gpu>,
    readback: Arc<Mutex<Readback>>,
    geometry: Geometry,
    _reservation: Reservation,
}
type Planes = [Arc<Vec<u8>>; 3];
// Keep the bounded decoder copy until both consumers have their own
// representation. A thumbnail may arrive before the first monitor request.
struct Storage {
    device: Option<Held>,
    cpu: Option<Planes>,
}
struct Picture {
    storage: Mutex<Storage>,
    views: std::sync::OnceLock<Option<filmcraft_gpu::Nv12Textures>>,
}
impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Deferred NV12")
    }
}
/// Called with the picture storage locked. Refused admission leaves the
/// private, budgeted decoder copy eligible for another request.
fn prepare_views<T>(views: &std::sync::OnceLock<Option<T>>, prepare: impl FnOnce() -> super::resident::Import<T>) -> bool {
    if views.get().is_none()
        && let super::resident::Import::Complete(result) = prepare()
    {
        let _ = views.set(result);
    }
    views.get().is_some()
}

impl Nv12Surface for Picture {
    fn has_gpu_views(&self) -> bool {
        self.textures().downcast_ref::<filmcraft_gpu::Nv12Textures>().is_some_and(super::resident::active_views)
    }

    fn textures(&self) -> &dyn std::any::Any {
        // The planner asks for textures outside the GOP lock before handing a
        // plan to the UI. A CPU request must never initiate an interop import.
        if filmcraft_frame::wants_resident_nv12() && self.views.get().is_none() {
            let mut storage = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
            let complete = prepare_views(&self.views, || {
                let Some(held) = storage.device.as_ref() else { return super::resident::Import::Complete(None) };
                if ensure_com().is_err() {
                    return super::resident::Import::Retry;
                }
                super::resident::cached_planes(&held.gpu, &held.tex, held.geometry, held.desc.BindFlags != 0)
            });
            if complete && storage.cpu.is_some() {
                storage.device = None;
            }
        }
        match self.views.get() {
            Some(Some(views)) => views,
            _ => &(),
        }
    }
    fn download(&self) -> Result<Planes, String> {
        let mut storage = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(planes) = &storage.cpu {
            return Ok(planes.clone());
        }
        let held = storage.device.as_ref().ok_or("missing decoder copy")?;
        ensure_com()?;
        let result = held
            .readback
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_texture(&held.gpu, &held.tex, 0, &held.desc, |b| biplanar::to_frame(b, &held.geometry));
        let frame = result.inspect_err(|_| held.gpu.note_failure())?;
        let PixelData::Yuv8 { planes, .. } = frame.data else { return Err("unexpected deferred format".into()) };
        MF_MATERIALIZED.fetch_add(1, Relaxed);
        storage.cpu = Some(planes.clone());
        if self.views.get().is_some() || !super::resident::vulkan_enabled() {
            storage.device = None;
        }
        Ok(planes)
    }
}

#[test]
fn transient_import_retries_without_replacing_completed_views() {
    use super::resident::Import;
    let views = std::sync::OnceLock::new();
    assert!(!prepare_views(&views, || Import::Retry));
    assert!(prepare_views(&views, || Import::Complete(Some(7))));
    assert!(prepare_views(&views, || panic!("duplicate import")));
    assert_eq!(views.get(), Some(&Some(7)));
    let failed = std::sync::OnceLock::<Option<u8>>::new();
    assert!(prepare_views(&failed, || Import::Complete(None)));
    assert!(prepare_views(&failed, || panic!("permanent failure retried")));
}
