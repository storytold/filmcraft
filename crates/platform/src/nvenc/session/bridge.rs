//! Windows NV12 handoff. The render thread owns Vulkan until the
//! release fence completes. Only the encoder thread maps the exported handle.
use super::super::ffi::{
    Handle, NV_ENC_BUFFER_FORMAT_NV12, NV_ENC_INPUT_IMAGE, NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR, NV_ENC_MAP_INPUT_RESOURCE, NV_ENC_MAP_INPUT_RESOURCE_VER,
    NV_ENC_REGISTER_RESOURCE, NV_ENC_REGISTER_RESOURCE_VER, NV_ENC_SUCCESS,
};
use super::{Api, Device, Session, Submitted, status};
use filmcraft_gpu::export_renderer::Nv12Pass;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::{
    ffi::c_void,
    os::windows::io::{AsRawHandle, OwnedHandle},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
mod cuda;
mod vulkan;

struct Surface {
    imported: Option<cuda::Imported>,
    handle: OwnedHandle,
    allocation: u64,
    bytes: u64,
    storage: Arc<vulkan::Storage>,
    device: wgpu::Device,
}

#[derive(Default)]
struct Idle {
    surfaces: Mutex<Vec<Surface>>,
    disabled: AtomicBool,
}
/// Bounded cache shared by the renderers on one device. In-flight images live in the bounded export queue.
/// Only completed, unmapped Vulkan writes and finished CUDA reads can return.
#[derive(Default, Clone)]
pub struct DevicePool {
    idle: Arc<Idle>,
}

struct Frame {
    surface: Mutex<Option<Surface>>,
    buffer: wgpu::Buffer,
    queue: wgpu::Queue,
    owner: Weak<Idle>,
    width: u32,
    height: u32,
    pitch: u32,
    elapsed: Duration,
    submission: wgpu::SubmissionIndex,
}

impl Frame {
    fn bytes(&self) -> u64 {
        u64::from(self.pitch) * u64::from(self.height) * 3 / 2
    }
    fn completed(&self) -> Result<Surface, String> {
        let surface = self.surface.lock().map_err(|e| e.to_string())?.take().ok_or("already consumed device frame")?;
        let started = Instant::now();
        surface
            .device
            .poll(wgpu::PollType::Wait { submission_index: Some(self.submission.clone()), timeout: Some(Duration::from_secs(5)) })
            .map_err(|e| e.to_string())?;
        crate::transfers::NV_WAIT.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(surface)
    }

    fn recycle(&self, surface: Surface) {
        if let Some(owner) = self.owner.upgrade()
            && let Ok(mut pool) = owner.surfaces.lock()
            && pool.len() < 8
            && pool.iter().map(|s| s.allocation).sum::<u64>().saturating_add(surface.allocation) <= 64 * 1024 * 1024
        {
            pool.push(surface);
        }
    }

    // Called only for a clean refusal before nvEncEncodePicture. Reacquire
    // the exact private buffer, including the linked image and original pitch.
    fn host(&self, surface: &Surface, session: &mut Session, slot: usize, pts: u64) -> Result<Submitted, String> {
        let device = &surface.device;
        let acquire = vulkan::reacquire(surface)?;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("NV12 encoder fallback"),
            size: self.bytes(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = device.create_command_encoder(&Default::default());
        commands.copy_buffer_to_buffer(&self.buffer, 0, &staging, 0, self.bytes());
        let index = self.queue.submit([acquire, commands.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_secs(5)) }).map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(2)).map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let data = staging.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        crate::transfers::NV_LATE_MAP.fetch_add(self.bytes(), Relaxed);
        let stride = self.pitch as usize;
        let (width, height) = (self.width as usize, self.height as usize);
        let (y, uv) = data.split_at_checked(stride.saturating_mul(height)).ok_or("short NV12 fallback buffer")?;
        let rows = craft_video::h264::Nv12Frame { y, uv, y_stride: stride, uv_stride: stride };
        if !super::super::valid_nv12(&rows, width, height) {
            return Err("invalid NV12 fallback layout".into());
        }
        let result = session.submit(slot, pts, |l| super::super::copy_nv12(l, &rows, width, height));
        drop(data);
        staging.unmap();
        result
    }
}

enum Refusal {
    Host(String),
    Fatal(String),
    Unsettled(String),
}

// Keep the ring reservation intact when a clean pre-submit refusal changes
// the source. No outcome of the single submit callback permits a replay.
fn submit_prepared<T>(
    slot: usize,
    pts: u64,
    prepared: Result<T, Refusal>,
    submit: impl FnOnce(usize, u64, Result<T, String>) -> Result<Submitted, String>,
) -> Result<Submitted, String> {
    match prepared {
        Ok(input) => submit(slot, pts, Ok(input)),
        Err(Refusal::Host(reason)) => submit(slot, pts, Err(reason)),
        Err(Refusal::Fatal(error) | Refusal::Unsettled(error)) => Err(error),
    }
}

fn import<T>(cached: &mut Option<T>, create: impl FnOnce() -> Result<T, String>) -> Result<&T, String> {
    if cached.is_none() {
        let start = Instant::now();
        let result = create();
        crate::transfers::NV_IMPORT.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        crate::transfers::NV_IMPORTS.fetch_add(1, Relaxed);
        *cached = Some(result?);
    }
    cached.as_ref().ok_or_else(|| "no CUDA mapping".into())
}

fn direct_requested() -> bool {
    matches!(crate::media_foundation::selected_vendor(), 0 | 0x10de)
        && filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_NVENC_VULKAN")
        && filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_GPU_NV12")
}

pub(super) fn requested() -> Option<usize> {
    if !direct_requested() {
        return None;
    }
    cuda::driver().ok().map(|d| d.context)
}

/// If device export is unavailable, the caller retains the mapped NV12 path.
impl DevicePool {
    pub fn enabled(&self) -> bool {
        !self.idle.disabled.load(Relaxed) && direct_requested()
    }
    pub fn frame(&mut self, pass: Nv12Pass<'_>) -> Option<filmcraft_export::Yuv420Frame> {
        let linked = pass.linked();
        let result = cuda::driver().and_then(|d| vulkan::export(pass, d.uuid, &self.idle));
        match result {
            Ok(frame) => {
                Some(filmcraft_export::Yuv420Frame::DeviceNv12 { linked, width: frame.width as usize, height: frame.height as usize, image: Box::new(frame) })
            }
            Err(e) => {
                self.idle.disabled.store(true, Relaxed);
                if crate::transfers::NV_DECLINED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                    eprintln!("NVENC device input unavailable, using mapped NV12: {e}");
                }
                None
            }
        }
    }
}

/// One allocation and registration per encoder ring slot. Never overwrite
/// until the preceding bitstream was unlocked and its mapping returned.
pub(super) struct Input {
    api: &'static Api,
    encoder: Handle,
    memory: cuda::Memory,
    pitch: u32,
    registered: *mut c_void,
    mapped: *mut c_void,
    uncertain: bool,
}

impl Input {
    fn new(api: &'static Api, encoder: Handle, frame: &Frame) -> Result<Self, String> {
        let register = api.list.nvEncRegisterResource.ok_or("no register")?;
        api.list.nvEncUnregisterResource.ok_or("no unregister")?;
        api.list.nvEncUnmapInputResource.ok_or("no unmap")?;
        let memory = cuda::Memory::allocate(frame.bytes())?;
        // SAFETY: this session was opened on the same CUDA context. The
        // allocation covers both pitched planes and outlives the registration.
        unsafe {
            let mut r: NV_ENC_REGISTER_RESOURCE = std::mem::zeroed();
            r.version = NV_ENC_REGISTER_RESOURCE_VER;
            r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
            r.bufferUsage = NV_ENC_INPUT_IMAGE;
            r.resourceToRegister = memory.pointer() as _;
            r.width = frame.width;
            r.height = frame.height;
            r.pitch = frame.pitch;
            r.bufferFormat = NV_ENC_BUFFER_FORMAT_NV12;
            let st = register(encoder, &mut r);
            if st != NV_ENC_SUCCESS && r.registeredResource.is_null() {
                return Err(status("registering CUDA NV12", st, encoder, api));
            }
            // A contradictory status and handle leave ownership unknown.
            // Keep the address through teardown without using either handle.
            let uncertain = st != NV_ENC_SUCCESS || r.registeredResource.is_null();
            Ok(Self { api, encoder, memory, pitch: frame.pitch, registered: r.registeredResource, mapped: std::ptr::null_mut(), uncertain })
        }
    }
    fn map(&mut self, frame: &Frame, surface: &mut Surface) -> Result<*mut c_void, Refusal> {
        if self.uncertain {
            return Err(Refusal::Fatal("unknown NVENC registration state".into()));
        }
        if self.mapped() || self.pitch != frame.pitch {
            return Err(Refusal::Fatal("NVENC slot busy or pitch changed".into()));
        }
        let map = self.api.list.nvEncMapInputResource.ok_or_else(|| Refusal::Host("no map".into()))?;
        let source =
            import(&mut surface.imported, || cuda::Imported::new(surface.handle.as_raw_handle(), surface.allocation, surface.bytes)).map_err(Refusal::Host)?;
        let started = Instant::now();
        self.memory.copy(source).map_err(Refusal::Unsettled)?;
        crate::transfers::NV_COPY.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        // SAFETY: the CUDA copy has completed and the registration belongs to this idle slot.
        unsafe {
            let mut m: NV_ENC_MAP_INPUT_RESOURCE = std::mem::zeroed();
            m.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
            m.registeredResource = self.registered;
            let st = map(self.encoder, &mut m);
            if st != NV_ENC_SUCCESS {
                let message = status("mapping CUDA NV12", st, self.encoder, self.api);
                self.uncertain = !m.mappedResource.is_null();
                return Err(if self.uncertain { Refusal::Fatal(message) } else { Refusal::Host(message) });
            }
            if m.mappedResource.is_null() {
                self.uncertain = true;
                return Err(Refusal::Fatal("NVENC reported success without a mapping".into()));
            }
            self.mapped = m.mappedResource;
            if m.mappedBufferFmt != NV_ENC_BUFFER_FORMAT_NV12 {
                self.unmap().map_err(Refusal::Fatal)?;
                return Err(Refusal::Host("unexpected NVENC input format".into()));
            }
            Ok(self.mapped)
        }
    }
    pub(super) fn mapped(&self) -> bool {
        !self.mapped.is_null()
    }
    pub(super) fn unmap(&mut self) -> Result<(), String> {
        if self.uncertain {
            return Err("unknown NVENC mapping state".into());
        }
        if self.mapped() {
            let unmap = self.api.list.nvEncUnmapInputResource.ok_or("no unmap")?;
            // SAFETY: this is the unique live mapping, after output or failed submit.
            let st = unsafe { unmap(self.encoder, self.mapped) };
            if st != NV_ENC_SUCCESS {
                return Err(status("unmapping CUDA NV12", st, self.encoder, self.api));
            }
            self.mapped = std::ptr::null_mut();
        }
        Ok(())
    }

    pub(super) fn retire(self) -> Option<Self> {
        retire(
            self,
            |input| input.unmap().is_ok(),
            |input| {
                let Some(unregister) = input.api.list.nvEncUnregisterResource else { return false };
                // SAFETY: the session is still alive and this registration has
                // no outstanding mapping. The allocation remains held on failure.
                unsafe { unregister(input.encoder, input.registered) == NV_ENC_SUCCESS }
            },
        )
    }
}

fn retire<T>(mut value: T, unmap: impl FnOnce(&mut T) -> bool, unregister: impl FnOnce(&T) -> bool) -> Option<T> {
    if unmap(&mut value) && unregister(&value) { None } else { Some(value) }
}

pub(super) fn finish_teardown<T>(unresolved: Vec<T>, destroyed: bool) {
    if !destroyed && !unresolved.is_empty() {
        // The driver may still own these addresses. Never free them without
        // either a successful unregister or a confirmed encoder destruction.
        log::error!("NVENC teardown incomplete, retaining {} registered inputs", unresolved.len());
        std::mem::forget(unresolved);
    }
}
impl Session {
    fn prepare_input(&mut self, slot: usize, frame: &Frame, surface: &mut Surface) -> Result<*mut c_void, Refusal> {
        let s = self.slots.get_mut(slot).ok_or_else(|| Refusal::Fatal("no device slot".into()))?;
        if s.external.is_none() {
            s.external = Some(Input::new(self.api, self.enc, frame).map_err(Refusal::Host)?);
        }
        s.external.as_mut().ok_or_else(|| Refusal::Fatal("missing device slot".into()))?.map(frame, surface)
    }

    pub(in crate::nvenc) fn submit_device(&mut self, slot: usize, pts: u64, image: &(dyn std::any::Any + Send + Sync)) -> Result<Submitted, String> {
        let frame = image.downcast_ref::<Frame>().ok_or("foreign device input")?;
        if self.fmt != NV_ENC_BUFFER_FORMAT_NV12 || self.size != (frame.width, frame.height) {
            return Err("wrong NVENC dimensions or format".into());
        }
        let started = Instant::now();
        let mut surface = frame.completed()?;
        // The producer can already have queued device frames when the
        // optional CUDA session is declined. Preserve their order and PTS.
        let prepared = match self._device {
            Device::Cuda(_) => self.prepare_input(slot, frame, &mut surface),
            Device::DirectX(_) => Err(Refusal::Host("session opened with Direct3D".into())),
        };
        if let Err(Refusal::Unsettled(error)) = prepared {
            // Unknown stream completion. Neither end of the pending
            // transfer can safely be reused, read back or freed.
            std::mem::forget(surface);
            std::mem::forget(self.slots[slot].external.take());
            return Err(error);
        }
        submit_prepared(slot, pts, prepared, |slot, pts, input| {
            let input = match input {
                Ok(input) => input,
                Err(reason) => {
                    if let Some(owner) = frame.owner.upgrade() {
                        owner.disabled.store(true, Relaxed);
                    }
                    crate::transfers::NV_DECLINED.fetch_add(1, Relaxed);
                    log::info!("NVENC device input declined before submission, recovering mapped NV12: {reason}");
                    // Still inside submit_using: same slot and PTS, oldest packet
                    // retained. Never attempt a second submit after a driver error.
                    return frame.host(&surface, self, slot, pts);
                }
            };
            frame.recycle(surface);
            let output = self.slots[slot].output;
            let elapsed = started.elapsed();
            let result = self.submit_input(input, output, frame.pitch, self.fmt, pts);
            if result.is_err() {
                if let Some(i) = self.slots[slot].external.as_mut() {
                    i.unmap()?;
                }
            } else {
                crate::transfers::device_encoded(frame.width, frame.height, frame.pitch, frame.elapsed, elapsed);
            }
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_refusal_preserves_slot_packet_order_and_one_submission() {
        use std::collections::VecDeque;
        // A two-picture mock ring. The oldest packet has already been
        // retired by the caller when a device import or map is declined.
        let mut ring = VecDeque::from([(0, 0), (1, 1)]);
        let mut packets = Vec::new();
        let mut hosts = Vec::new();
        for (index, prepared) in [Ok(()), Err(Refusal::Host("import".into())), Err(Refusal::Host("map".into())), Ok(())].into_iter().enumerate() {
            let (reserved, oldest) = ring.pop_front().unwrap();
            submit_prepared(reserved, index as u64 + 2, prepared, |slot, pts, source| {
                assert_eq!(slot, reserved);
                if source.is_err() {
                    hosts.push(pts);
                }
                ring.push_back((slot, pts));
                Ok(Submitted::Ready)
            })
            .unwrap();
            packets.push(oldest);
        }
        packets.extend(ring.into_iter().map(|(_, pts)| pts));
        assert_eq!(packets, (0..6).collect::<Vec<_>>());
        assert_eq!(hosts, [3, 4]);
        for error in [Refusal::Fatal("unmap".into()), Refusal::Unsettled("copy".into())] {
            assert!(submit_prepared::<()>(0, 0, Err(error), |_, _, _| panic!("unsafe replay")).is_err());
        }
        let mut calls = 0;
        assert!(
            submit_prepared(0, 0, Ok(()), |_, _, _| {
                calls += 1;
                Err("submission uncertain".into())
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn failed_import_can_retry_and_cached_surface_skips_import() {
        let mut cache = None;
        assert!(import(&mut cache, || Err("refused".into())).is_err());
        assert_eq!(*import(&mut cache, || Ok(42)).unwrap(), 42);
        assert_eq!(*import(&mut cache, || panic!("cache hit re-imported")).unwrap(), 42);
    }

    #[test]
    fn unregister_only_after_unmap_and_hold_failed_slots_through_teardown() {
        use std::{cell::Cell, rc::Rc};
        for (unmapped, unregistered) in [(false, true), (true, false), (true, true)] {
            let allocation = Rc::new(());
            let weak = Rc::downgrade(&allocation);
            let called = Cell::new(false);
            let pending = retire(
                allocation,
                |_| unmapped,
                |_| {
                    called.set(true);
                    unregistered
                },
            );
            assert_eq!(called.get(), unmapped);
            assert_eq!(weak.upgrade().is_some(), !(unmapped && unregistered));
            finish_teardown(pending.into_iter().collect(), true);
            assert!(weak.upgrade().is_none());
        }
    }
}
