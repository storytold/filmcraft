//! Dedicated Vulkan transfer buffer. A declined input can reacquire its
//! own bytes for host recovery without rerendering or copying on success.
use super::{Frame, Idle, Instant, Nv12Pass, OwnedHandle, Surface};
use ash::{khr, vk};
use std::{os::windows::io::FromRawHandle, sync::Arc};
use wgpu::hal::api::Vulkan;
const KIND: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_WIN32;
pub(super) struct Storage {
    dev: ash::Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    family: u32,
}
impl Drop for Storage {
    fn drop(&mut self) {
        // SAFETY: the last reference retires only after the queue and the CUDA
        // import are done. The HAL buffer or Frame keeps the device alive.
        unsafe {
            self.dev.destroy_buffer(self.buffer, None);
            self.dev.free_memory(self.memory, None);
        }
    }
}
fn msg(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn export(pass: Nv12Pass<'_>, uuid: [u8; 16], idle: &Arc<Idle>) -> Result<Frame, String> {
    let started = Instant::now();
    let (width, height, pitch) = pass.dimensions();
    let size = u64::from(pitch).checked_mul(u64::from(height)).and_then(|n| n.checked_add(n / 2)).ok_or("NV12 size overflow")?;
    if size == 0 || !size.is_multiple_of(4) || !width.is_multiple_of(2) || !height.is_multiple_of(2) || pitch < width {
        return Err("unsupported device NV12 layout".into());
    }
    let device = pass.device();
    let queue = pass.queue();
    let cached = idle.surfaces.lock().map_err(|e| e.to_string())?.pop().filter(|s| s.device == *device && s.bytes == size);
    let reuse = cached.is_some();
    let surface = if let Some(s) = cached {
        crate::transfers::NV_REUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        s
    } else {
        // SAFETY: query this guarded Vulkan device. Export only a supported,
        // device-local, dedicated transfer buffer on the selected CUDA adapter.
        let (raw, allocation, handle) = unsafe {
            let h = device.as_hal::<Vulkan>().ok_or("requires Vulkan")?;
            if !h.enabled_device_extensions().contains(&khr::external_memory_win32::NAME) {
                return Err("no Win32 export extension".into());
            }
            let inst = h.shared_instance().raw_instance();
            let physical = h.raw_physical_device();
            let d = h.raw_device();
            let mut id = vk::PhysicalDeviceIDProperties::default();
            inst.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id));
            if id.device_uuid != uuid {
                return Err("CUDA/Vulkan adapter mismatch".into());
            }
            let usage = vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC;
            let mut support = vk::ExternalBufferProperties::default();
            inst.get_physical_device_external_buffer_properties(
                physical,
                &vk::PhysicalDeviceExternalBufferInfo::default().usage(usage).handle_type(KIND),
                &mut support,
            );
            if !support.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE) {
                return Err("no opaque buffer export".into());
            }
            let mut info = vk::ExternalMemoryBufferCreateInfo::default().handle_types(KIND);
            let buffer = d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage).push_next(&mut info), None).map_err(msg)?;
            let mut r = Storage { dev: d.clone(), buffer, memory: vk::DeviceMemory::null(), family: h.queue_family_index() };
            let req = d.get_buffer_memory_requirements(buffer);
            let types = inst.get_physical_device_memory_properties(physical);
            let idx = (0..types.memory_type_count)
                .find(|j| {
                    req.memory_type_bits & (1 << j) != 0 && types.memory_types[*j as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .ok_or("no local memory")?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(KIND);
            let alloc = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(idx).push_next(&mut dedicated).push_next(&mut export);
            r.memory = d.allocate_memory(&alloc, None).map_err(msg)?;
            d.bind_buffer_memory(buffer, r.memory, 0).map_err(msg)?;
            let api = khr::external_memory_win32::Device::new(inst, d);
            let handle = api.get_memory_win32_handle(&vk::MemoryGetWin32HandleInfoKHR::default().memory(r.memory).handle_type(KIND)).map_err(msg)?;
            (Arc::new(r), req.size, OwnedHandle::from_raw_handle(handle as _))
        };
        Surface { storage: raw, allocation, handle, device: device.clone(), bytes: size, imported: None }
    };
    let mut init = device.create_command_encoder(&Default::default());
    let mut release = device.create_command_encoder(&Default::default());
    let dst = prepare(&surface, &mut init, Some((&mut release, reuse)))?.ok_or("missing encoder buffer")?;
    let copy = pass.copy(&dst)?;
    let submission = queue.submit([init.finish(), copy, release.finish()]);
    let guard = surface.storage.clone();
    queue.on_submitted_work_done(move || drop(guard));
    Ok(Frame {
        surface: std::sync::Mutex::new(Some(surface)),
        owner: Arc::downgrade(idle),
        buffer: dst,
        queue: queue.clone(),
        width,
        height,
        pitch,
        elapsed: started.elapsed(),
        submission,
    })
}

pub(super) fn reacquire(surface: &Surface) -> Result<wgpu::CommandBuffer, String> {
    let mut acquire = surface.device.create_command_encoder(&Default::default());
    prepare(surface, &mut acquire, None)?;
    Ok(acquire.finish())
}

fn prepare(surface: &Surface, init: &mut wgpu::CommandEncoder, write: Option<(&mut wgpu::CommandEncoder, bool)>) -> Result<Option<wgpu::Buffer>, String> {
    let raw = &surface.storage;
    let size = surface.bytes;
    let keep = raw.clone();
    // SAFETY: same queue, exact usage and size. The first command initializes
    // all padding before the plane writes. After release the only allowed use
    // is a recovery copy preceded by an acquire, after both the Vulkan fence
    // and any CUDA read have finished. The frame keeps the storage live.
    let dst = unsafe {
        init.as_hal_mut::<Vulkan, _, _>(|e| {
            let e = e.ok_or("no Vulkan encoder")?;
            if write.as_ref().is_none_or(|(_, reuse)| *reuse) {
                let acquire = vk::BufferMemoryBarrier::default()
                    .buffer(raw.buffer)
                    .size(size)
                    .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                    .dst_queue_family_index(raw.family)
                    .dst_access_mask(if write.is_some() { vk::AccessFlags::TRANSFER_WRITE } else { vk::AccessFlags::TRANSFER_READ });
                raw.dev.cmd_pipeline_barrier(
                    e.raw_handle(),
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[acquire],
                    &[],
                );
            }
            if write.is_none() {
                return Ok::<_, &str>(());
            }
            raw.dev.cmd_fill_buffer(e.raw_handle(), raw.buffer, 0, size, 0);
            let write = vk::AccessFlags::TRANSFER_WRITE;
            raw.dev.cmd_pipeline_barrier(
                e.raw_handle(),
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default().src_access_mask(write).dst_access_mask(write)],
                &[],
                &[],
            );
            Ok::<_, &str>(())
        })?;
        let Some((release, _)) = write else { return Ok(None) };
        release.as_hal_mut::<Vulkan, _, _>(|e| {
            let e = e.ok_or("no Vulkan encoder")?;
            let barrier = vk::BufferMemoryBarrier::default()
                .buffer(raw.buffer)
                .size(size)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .src_queue_family_index(raw.family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL);
            raw.dev.cmd_pipeline_barrier(
                e.raw_handle(),
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[barrier],
                &[],
            );
            Ok::<_, &str>(())
        })?;
        surface.device.create_buffer_from_hal::<Vulkan>(
            wgpu::hal::vulkan::Buffer::from_raw_externally_owned(raw.buffer, Box::new(move || drop(keep))),
            &wgpu::BufferDescriptor {
                label: Some("NV12 encoder handoff"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            },
        )
    };
    Ok(Some(dst))
}
