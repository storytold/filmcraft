//! Opt-in Windows NV12 handoff. The render thread owns Vulkan until the
//! release fence completes. Only the encoder thread maps the exported handle.
use super::super::ffi::{
    Handle, NV_ENC_BUFFER_FORMAT_NV12, NV_ENC_INPUT_IMAGE, NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR, NV_ENC_MAP_INPUT_RESOURCE, NV_ENC_MAP_INPUT_RESOURCE_VER,
    NV_ENC_REGISTER_RESOURCE, NV_ENC_REGISTER_RESOURCE_VER, NV_ENC_SUCCESS,
};
use super::{Api, Device, Session, Submitted, status};
use filmcraft_gpu::export_renderer::Nv12Pass;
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

type Idle = Mutex<Vec<Surface>>;
/// Bounded cache shared by the renderers on one device. In-flight images live in the bounded export queue.
/// Only completed, unmapped Vulkan writes and finished CUDA reads can return.
#[derive(Default, Clone)]
pub struct DevicePool {
    idle: Arc<Idle>,
    disabled: bool,
}

struct Frame {
    surface: Mutex<Option<Surface>>,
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
    fn transfer(&self, dst: &mut cuda::Memory) -> Result<(), String> {
        let mut surface = self.surface.lock().map_err(|e| e.to_string())?.take().ok_or("already consumed device frame")?;
        let started = Instant::now();
        surface
            .device
            .poll(wgpu::PollType::Wait { submission_index: Some(self.submission.clone()), timeout: Some(Duration::from_secs(5)) })
            .map_err(|e| e.to_string())?;
        crate::transfers::NV_WAIT.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        if surface.imported.is_none() {
            surface.imported = Some(cuda::Imported::new(surface.handle.as_raw_handle(), surface.allocation, surface.bytes)?);
        }
        let started = Instant::now();
        dst.copy(surface.imported.as_ref().ok_or("no CUDA mapping")?)?;
        crate::transfers::NV_COPY.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        if let Some(owner) = self.owner.upgrade()
            && let Ok(mut pool) = owner.lock()
            && pool.len() < 8
            && pool.iter().map(|s| s.allocation).sum::<u64>().saturating_add(surface.allocation) <= 64 * 1024 * 1024
        {
            pool.push(surface);
        }
        Ok(())
    }
}

fn direct_requested() -> bool {
    matches!(crate::media_foundation::selected_vendor(), 0 | 0x10de)
        && std::env::var("FILMCRAFT_NVENC_VULKAN").as_deref() == Ok("1")
        && std::env::var("FILMCRAFT_GPU_NV12").as_deref() == Ok("1")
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
        !self.disabled && direct_requested()
    }
    pub fn frame(&mut self, pass: Nv12Pass<'_>) -> Option<filmcraft_export::Yuv420Frame> {
        let linked = pass.linked();
        let result = cuda::driver().and_then(|d| vulkan::export(pass, d.uuid, &self.idle));
        match result {
            Ok(frame) => {
                Some(filmcraft_export::Yuv420Frame::DeviceNv12 { linked, width: frame.width as usize, height: frame.height as usize, image: Box::new(frame) })
            }
            Err(e) => {
                self.disabled = true;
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
            if st != NV_ENC_SUCCESS || r.registeredResource.is_null() {
                return Err(status("registering CUDA NV12", st, encoder, api));
            }
            Ok(Self { api, encoder, memory, pitch: frame.pitch, registered: r.registeredResource, mapped: std::ptr::null_mut() })
        }
    }
    fn map(&mut self, frame: &Frame) -> Result<*mut c_void, String> {
        if self.mapped() || self.pitch != frame.pitch {
            return Err("NVENC slot busy or pitch changed".into());
        }
        let map = self.api.list.nvEncMapInputResource.ok_or("no map")?;
        frame.transfer(&mut self.memory)?;
        // SAFETY: the CUDA copy has completed and the registration belongs to this idle slot.
        unsafe {
            let mut m: NV_ENC_MAP_INPUT_RESOURCE = std::mem::zeroed();
            m.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
            m.registeredResource = self.registered;
            let st = map(self.encoder, &mut m);
            if st != NV_ENC_SUCCESS || m.mappedResource.is_null() {
                return Err(status("mapping CUDA NV12", st, self.encoder, self.api));
            }
            self.mapped = m.mappedResource;
            if m.mappedBufferFmt != NV_ENC_BUFFER_FORMAT_NV12 {
                self.unmap()?;
                return Err("unexpected NVENC input format".into());
            }
            Ok(self.mapped)
        }
    }
    pub(super) fn mapped(&self) -> bool {
        !self.mapped.is_null()
    }
    pub(super) fn unmap(&mut self) -> Result<(), String> {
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
}
impl Input {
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
    pub(in crate::nvenc) fn submit_device(&mut self, slot: usize, pts: u64, image: &(dyn std::any::Any + Send + Sync)) -> Result<Submitted, String> {
        let frame = image.downcast_ref::<Frame>().ok_or("foreign device input")?;
        if !matches!(self._device, Device::Cuda(_)) || self.fmt != NV_ENC_BUFFER_FORMAT_NV12 || self.size != (frame.width, frame.height) {
            return Err("wrong NVENC device, dimensions or format".into());
        }
        let started = Instant::now();
        let s = self.slots.get_mut(slot).ok_or("no device slot")?;
        if s.external.is_none() {
            s.external = Some(Input::new(self.api, self.enc, frame)?);
        }
        let input = s.external.as_mut().ok_or("missing device slot")?.map(frame)?;
        let output = s.output;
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
