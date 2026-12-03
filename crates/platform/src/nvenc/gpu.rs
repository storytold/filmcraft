//! Vulkan RGBA export input for a matching NVIDIA CUDA device.

use ash::{khr, vk};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;
use wgpu::hal::api::Vulkan;

use super::device::Device;

type Result<T> = std::result::Result<T, String>;
const EXTENSIONS: [&std::ffi::CStr; 2] = [khr::external_memory_fd::NAME, khr::external_semaphore_fd::NAME];
const CUDA_OPAQUE_FD: i32 = 1;
const CUDA_DEDICATED_MEMORY: u32 = 1;
const CUDA_TIMELINE_FD: i32 = 9;
const CUDA_NON_BLOCKING_STREAM: u32 = 1;
const CUDA_DEVICE_MEMORY: i32 = 2;

/// The completed RGBA8 resolve and the queue it was submitted to.
pub struct Frame {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub texture: wgpu::Texture,
}

pub(super) fn enabled() -> bool {
    !matches!(std::env::var("FILMCRAFT_NVENC_GPU_INPUT").as_deref(), Ok("off"))
}

/// Select the ordinary export adapter with the extensions needed for CUDA sharing, if supported.
pub fn open_device(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)> {
    if !enabled() || adapter.get_info().vendor != 0x10de {
        return None;
    }
    let cuda_uuid = Device::new().ok()?.uuid().ok()?;
    // SAFETY: the live Vulkan adapter supplies its instance and physical device. Only
    // advertised extensions are added, without removing wgpu's features or extensions.
    unsafe {
        let hal = adapter.as_hal::<Vulkan>()?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        if physical_uuid(instance, physical) != cuda_uuid {
            return None;
        }
        let extensions = instance.enumerate_device_extension_properties(physical).ok()?;
        if EXTENSIONS.iter().any(|name| !extensions.iter().any(|ext| ext.extension_name_as_c_str().ok() == Some(*name))) {
            return None;
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(|args| {
                    for name in EXTENSIONS {
                        if !args.extensions.contains(&name) {
                            args.extensions.push(name);
                        }
                    }
                })),
            )
            .ok()?;
        drop(hal);
        adapter.create_device_from_hal::<Vulkan>(open, desc).ok()
    }
}

/// # Safety
/// `physical` is a live physical device from `instance`.
unsafe fn physical_uuid(instance: &ash::Instance, physical: vk::PhysicalDevice) -> [u8; 16] {
    let mut id = vk::PhysicalDeviceIDProperties::default();
    // SAFETY: the caller supplies the adapter and the properties chain is live and writable.
    unsafe { instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id)) };
    id.device_uuid
}

struct Allocation {
    _owner: wgpu::Device,
    vk: ash::Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    semaphore: vk::Semaphore,
    family: u32,
}

impl Allocation {
    fn new(frame: &Frame, size: u64, cuda_uuid: [u8; 16]) -> Result<(Self, u64)> {
        // SAFETY: the HAL guards keep the Vulkan objects live. A partly built
        // allocation has null handles and its Drop releases every acquired object.
        unsafe {
            let hal = frame.device.as_hal::<Vulkan>().ok_or("export device is not Vulkan")?;
            let queue = frame.queue.as_hal::<Vulkan>().ok_or("export queue is not Vulkan")?;
            let raw = hal.raw_device();
            let instance = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            if raw.handle() != queue.raw_device().handle()
                || EXTENSIONS.iter().any(|extension| !hal.enabled_device_extensions().contains(extension))
                || physical_uuid(instance, physical) != cuda_uuid
            {
                return Err("Vulkan and NVENC do not share a compatible NVIDIA device".into());
            }
            // wgpu enables timeline semaphores as a core feature on Vulkan 1.2
            // and later. This bridge calls the core signal entry point.
            if hal.shared_instance().instance_api_version().min(instance.get_physical_device_properties(physical).api_version) < vk::API_VERSION_1_2 {
                return Err("NVENC GPU input requires core Vulkan timeline semaphores".into());
            }
            let mut timeline_feature = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
            instance.get_physical_device_features2(physical, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut timeline_feature));
            if timeline_feature.timeline_semaphore != vk::TRUE {
                return Err("the Vulkan device has no timeline semaphore".into());
            }
            let mut allocation = Self {
                _owner: frame.device.clone(),
                vk: raw.clone(),
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                semaphore: vk::Semaphore::null(),
                family: hal.queue_family_index(),
            };
            let kind = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            let usage = vk::BufferUsageFlags::TRANSFER_DST;
            let mut support = vk::ExternalBufferProperties::default();
            instance.get_physical_device_external_buffer_properties(
                physical,
                &vk::PhysicalDeviceExternalBufferInfo::default().usage(usage).handle_type(kind),
                &mut support,
            );
            if !support.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE) {
                return Err("the Vulkan transfer buffer is not exportable".into());
            }
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(kind);
            allocation.buffer = raw.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage).push_next(&mut external), None).map_err(message)?;
            let req = raw.get_buffer_memory_requirements(allocation.buffer);
            let properties = instance.get_physical_device_memory_properties(physical);
            let memory_index = properties
                .memory_types_as_slice()
                .iter()
                .enumerate()
                .position(|(i, m)| req.memory_type_bits & (1 << i) != 0 && m.property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .ok_or("no device-local Vulkan export memory")?;
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(kind);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(allocation.buffer);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(memory_index as u32)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            allocation.memory = raw.allocate_memory(&allocate, None).map_err(message)?;
            raw.bind_buffer_memory(allocation.buffer, allocation.memory, 0).map_err(message)?;
            let kind = vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD;
            let mut kind_query = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            let mut support = vk::ExternalSemaphoreProperties::default();
            instance.get_physical_device_external_semaphore_properties(
                physical,
                &vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(kind).push_next(&mut kind_query),
                &mut support,
            );
            if !support.external_semaphore_features.contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE) {
                return Err("the Vulkan timeline semaphore is not exportable".into());
            }
            let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(kind);
            let mut timeline = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            allocation.semaphore =
                raw.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut export).push_next(&mut timeline), None).map_err(message)?;
            Ok((allocation, req.size))
        }
    }

    fn export(&self, device: &wgpu::Device) -> Result<(OwnedFd, OwnedFd)> {
        // SAFETY: the owned Vulkan memory and semaphore are exportable and
        // belong to the still-live device and instance.
        unsafe {
            let hal = device.as_hal::<Vulkan>().ok_or("export device is not Vulkan")?;
            let instance = hal.shared_instance().raw_instance();
            let memory = khr::external_memory_fd::Device::new(instance, &self.vk)
                .get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(self.memory).handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD))
                .map_err(message)?;
            let memory = OwnedFd::from_raw_fd(memory);
            let semaphore = khr::external_semaphore_fd::Device::new(instance, &self.vk)
                .get_semaphore_fd(&vk::SemaphoreGetFdInfoKHR::default().semaphore(self.semaphore).handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD))
                .map_err(message)?;
            Ok((memory, OwnedFd::from_raw_fd(semaphore)))
        }
    }

    fn ownership(&self, device: &wgpu::Device, acquire: bool) -> Result<wgpu::CommandBuffer> {
        let mut commands = device.create_command_encoder(&Default::default());
        let transfer = vk::PipelineStageFlags::TRANSFER;
        let access = vk::AccessFlags::TRANSFER_WRITE;
        let (src, dst, from, to, start, end) = if acquire {
            (vk::QUEUE_FAMILY_EXTERNAL, self.family, vk::AccessFlags::empty(), access, vk::PipelineStageFlags::TOP_OF_PIPE, transfer)
        } else {
            (self.family, vk::QUEUE_FAMILY_EXTERNAL, access, vk::AccessFlags::empty(), transfer, vk::PipelineStageFlags::BOTTOM_OF_PIPE)
        };
        let barrier = vk::BufferMemoryBarrier::default()
            .src_queue_family_index(src)
            .dst_queue_family_index(dst)
            .src_access_mask(from)
            .dst_access_mask(to)
            .buffer(self.buffer)
            .size(vk::WHOLE_SIZE);
        // SAFETY: the barrier refers to this device's allocation. The wgpu
        // buffer owned by the transfer copy retains it through queue completion.
        unsafe {
            commands.as_hal_mut::<Vulkan, _, _>(|encoder| {
                let encoder = encoder.ok_or("NVENC command encoder is not Vulkan")?;
                self.vk.cmd_pipeline_barrier(encoder.raw_handle(), start, end, vk::DependencyFlags::empty(), &[], &[barrier], &[]);
                Ok::<_, String>(())
            })?;
        }
        Ok(commands.finish())
    }

    fn initialized_buffer(self: &Arc<Self>, frame: &Frame, size: u64) -> Result<wgpu::Buffer> {
        let mut commands = frame.device.create_command_encoder(&Default::default());
        // SAFETY: this new allocation belongs to the command encoder's device.
        // Fill it before calling create_buffer_from_hal, which requires initialized memory.
        unsafe {
            commands.as_hal_mut::<Vulkan, _, _>(|encoder| {
                let encoder = encoder.ok_or("NVENC command encoder is not Vulkan")?;
                self.vk.cmd_fill_buffer(encoder.raw_handle(), self.buffer, 0, size, 0);
                Ok::<_, String>(())
            })?;
        }
        let submitted = frame.queue.submit([commands.finish()]);
        let allocation = self.clone();
        frame.queue.on_submitted_work_done(move || drop(allocation));
        wait_for(&frame.device, submitted)?;
        let allocation = self.clone();
        // SAFETY: this buffer belongs to this device, has the requested size
        // and usage, and the fill above has completed. wgpu retains its allocation.
        Ok(unsafe {
            let raw = wgpu::hal::vulkan::Buffer::from_raw_externally_owned(self.buffer, Box::new(move || drop(allocation)));
            frame.device.create_buffer_from_hal::<Vulkan>(
                raw,
                &wgpu::BufferDescriptor { label: Some("NVENC shared RGBA"), size, usage: wgpu::BufferUsages::COPY_DST, mapped_at_creation: false },
            )
        })
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: raw-only initialization and every normal transfer retain the
        // allocation through GPU completion. CUDA releases its import first.
        unsafe {
            self.vk.destroy_semaphore(self.semaphore, None);
            self.vk.destroy_buffer(self.buffer, None);
            self.vk.free_memory(self.memory, None);
        }
    }
}

fn wait_for(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<()> {
    device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(std::time::Duration::from_secs(3)) }).map(|_| ()).map_err(message)
}

fn message(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// One synchronous Vulkan → CUDA staging buffer reused throughout the encode.
pub(super) struct Transfer {
    cuda: CudaImport,
    buffer: wgpu::Buffer,
    raw: Arc<Allocation>,
    rows: (u32, u32),
    pitch: u32,
    packed_pitch: u32,
    released: u64,
}

impl Transfer {
    pub fn new(frame: &Frame, cuda_uuid: [u8; 16]) -> Result<Self> {
        let rows = (frame.texture.width(), frame.texture.height());
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let packed_pitch = rows.0.checked_mul(4).ok_or("NVENC picture row size overflows")?;
        let pitch = packed_pitch.div_ceil(alignment).checked_mul(alignment).ok_or("NVENC Vulkan row pitch overflows")?;
        let size = u64::from(pitch) * u64::from(rows.1);
        if size == 0 || size > frame.device.limits().max_buffer_size {
            return Err("the NVENC picture does not fit the Vulkan device".into());
        }
        let (raw, alloc_size) = Allocation::new(frame, size, cuda_uuid)?;
        let raw = Arc::new(raw);
        let buffer = raw.initialized_buffer(frame, size)?;
        let (memory, semaphore) = raw.export(&frame.device)?;
        let cuda = CudaImport::new(memory, semaphore, alloc_size, size)?;
        Ok(Self { cuda, buffer, raw, rows, pitch, packed_pitch, released: 0 })
    }

    pub fn packed_pitch(&self) -> u32 {
        self.packed_pitch
    }

    pub fn packed_bytes(&self) -> usize {
        self.packed_pitch as usize * self.rows.1 as usize
    }

    pub fn copy_to(&mut self, frame: &Frame, destination: u64) -> Result<()> {
        if self.raw._owner != frame.device
            || self.rows != (frame.texture.width(), frame.texture.height())
            || frame.texture.format() != wgpu::TextureFormat::Rgba8Unorm
            || !frame.texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
        {
            return Err("NVENC GPU input requires the export device's RGBA8 texture".into());
        }
        // SAFETY: the queue guard keeps its device alive while comparing handles.
        let same_queue_device = unsafe { frame.queue.as_hal::<Vulkan>() }.is_some_and(|queue| queue.raw_device().handle() == self.raw.vk.handle());
        if !same_queue_device {
            return Err("NVENC GPU input needs the export device's own queue".into());
        }
        let acquire = (self.released != 0).then(|| self.raw.ownership(&frame.device, true)).transpose()?;
        let release = self.raw.ownership(&frame.device, false)?;
        let errors = frame.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut copy = frame.device.create_command_encoder(&Default::default());
        copy.copy_texture_to_buffer(
            frame.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.pitch), rows_per_image: None },
            },
            wgpu::Extent3d { width: self.rows.0, height: self.rows.1, depth_or_array_layers: 1 },
        );
        let copy = copy.finish();
        if let Some(err) = pollster::block_on(errors.pop()) {
            return Err(message(err));
        }
        if self.released != 0 {
            // SAFETY: the shared semaphore belongs to this queue, the copy
            // retains it, and CUDA already signalled the wait value.
            unsafe {
                frame.queue.as_hal::<Vulkan>().ok_or("NVENC export queue is not Vulkan")?.add_wait_semaphore(
                    self.raw.semaphore,
                    Some(self.released),
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                );
            }
        }
        let submitted = frame.queue.submit(acquire.into_iter().chain([copy, release]));
        let allocation = self.raw.clone();
        frame.queue.on_submitted_work_done(move || drop(allocation));
        wait_for(&frame.device, submitted)?;
        let next = self.released.checked_add(2).ok_or("NVENC semaphore value exhausted")?;
        let ready = next - 1;
        // SAFETY: the Vulkan transfer and release have completed. The signal
        // hands ownership to CUDA, which waits for this value before copying.
        unsafe {
            self.raw.vk.signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(self.raw.semaphore).value(ready)).map_err(message)?;
        }
        self.cuda.copy_to(destination, self.pitch as usize, self.packed_pitch as usize, self.rows.1 as usize, ready)?;
        self.released = next;
        Ok(())
    }
}

// CUDA Driver API external memory structs on Linux LP64. The handle is a
// 16-byte union and the semaphore's fence and keyed-mutex fields occupy 72 bytes.
#[repr(C, align(8))]
struct ExternalHandle {
    fd: i32,
    padding: [i32; 3],
}

impl ExternalHandle {
    fn new(fd: &OwnedFd) -> Self {
        Self { fd: fd.as_raw_fd(), padding: [0; 3] }
    }
}

#[repr(C)]
struct MemoryDesc {
    kind: i32,
    handle: ExternalHandle,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct BufferDesc {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct SemaphoreDesc {
    kind: i32,
    handle: ExternalHandle,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct SemaphoreParams {
    params: [u64; 9],
    flags: u32,
    reserved: [u32; 16],
}

// CUDA_MEMCPY2D as used by the v2 Driver API on Linux LP64.
#[repr(C)]
struct Copy2d {
    src_x: usize,
    src_y: usize,
    src_type: i32,
    src_host: *const c_void,
    src_device: u64,
    src_array: *mut c_void,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: i32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: *mut c_void,
    dst_pitch: usize,
    width: usize,
    height: usize,
}

type ImportMemory = unsafe extern "C" fn(*mut *mut c_void, *const MemoryDesc) -> i32;
type MapMemory = unsafe extern "C" fn(*mut u64, *mut c_void, *const BufferDesc) -> i32;
type ImportSemaphore = unsafe extern "C" fn(*mut *mut c_void, *const SemaphoreDesc) -> i32;
type SemaphoreOp = unsafe extern "C" fn(*const *mut c_void, *const SemaphoreParams, u32, *mut c_void) -> i32;
type Copy = unsafe extern "C" fn(u64, u64, usize, *mut c_void) -> i32;
type CopyRows = unsafe extern "C" fn(*const Copy2d) -> i32;
type CreateStream = unsafe extern "C" fn(*mut *mut c_void, u32) -> i32;
type HandleOp = unsafe extern "C" fn(*mut c_void) -> i32;
type Free = unsafe extern "C" fn(u64) -> i32;

struct CudaImport {
    context: Device,
    memory: *mut c_void,
    semaphore: *mut c_void,
    stream: *mut c_void,
    pointer: u64,
    wait: SemaphoreOp,
    signal: SemaphoreOp,
    copy: Copy,
    copy_rows: CopyRows,
    sync: HandleOp,
    destroy_stream: HandleOp,
    destroy_memory: HandleOp,
    destroy_semaphore: HandleOp,
    free: Free,
    _lib: libloading::Library,
}

impl CudaImport {
    fn new(memory: OwnedFd, semaphore: OwnedFd, allocation_size: u64, size: u64) -> Result<Self> {
        let context = Device::new()?;
        // SAFETY: these are CUDA Driver API symbols. The library remains live
        // until after partial or complete import cleanup. CUDA owns each fd
        // only after it reports successful import.
        unsafe {
            let library = libloading::Library::new("libcuda.so.1").map_err(message)?;
            let import_memory = *library.get::<ImportMemory>(b"cuImportExternalMemory\0").map_err(message)?;
            let map_memory = *library.get::<MapMemory>(b"cuExternalMemoryGetMappedBuffer\0").map_err(message)?;
            let import_semaphore = *library.get::<ImportSemaphore>(b"cuImportExternalSemaphore\0").map_err(message)?;
            let create_stream = *library.get::<CreateStream>(b"cuStreamCreate\0").map_err(message)?;
            let mut cuda = Self {
                context,
                memory: std::ptr::null_mut(),
                semaphore: std::ptr::null_mut(),
                stream: std::ptr::null_mut(),
                pointer: 0,
                wait: *library.get(b"cuWaitExternalSemaphoresAsync\0").map_err(message)?,
                signal: *library.get(b"cuSignalExternalSemaphoresAsync\0").map_err(message)?,
                copy: *library.get(b"cuMemcpyDtoDAsync_v2\0").map_err(message)?,
                copy_rows: *library.get(b"cuMemcpy2DUnaligned_v2\0").map_err(message)?,
                sync: *library.get(b"cuStreamSynchronize\0").map_err(message)?,
                destroy_stream: *library.get(b"cuStreamDestroy_v2\0").map_err(message)?,
                destroy_memory: *library.get(b"cuDestroyExternalMemory\0").map_err(message)?,
                destroy_semaphore: *library.get(b"cuDestroyExternalSemaphore\0").map_err(message)?,
                free: *library.get(b"cuMemFree_v2\0").map_err(message)?,
                _lib: library,
            };
            {
                let _current = cuda.context.push_current()?;
                let desc = MemoryDesc {
                    kind: CUDA_OPAQUE_FD,
                    handle: ExternalHandle::new(&memory),
                    size: allocation_size,
                    flags: CUDA_DEDICATED_MEMORY,
                    reserved: [0; 16],
                };
                check(import_memory(&mut cuda.memory, &desc), "importing Vulkan memory")?;
                let _ = memory.into_raw_fd();
                let range = BufferDesc { offset: 0, size, flags: 0, reserved: [0; 16] };
                check(map_memory(&mut cuda.pointer, cuda.memory, &range), "mapping Vulkan memory")?;
                let desc = SemaphoreDesc { kind: CUDA_TIMELINE_FD, handle: ExternalHandle::new(&semaphore), flags: 0, reserved: [0; 16] };
                check(import_semaphore(&mut cuda.semaphore, &desc), "importing the Vulkan timeline")?;
                let _ = semaphore.into_raw_fd();
                check(create_stream(&mut cuda.stream, CUDA_NON_BLOCKING_STREAM), "creating a CUDA copy stream")?;
            }
            Ok(cuda)
        }
    }

    fn copy_to(&self, destination: u64, src_pitch: usize, row_bytes: usize, rows: usize, ready: u64) -> Result<()> {
        let _current = self.context.push_current()?;
        let mut params = SemaphoreParams { params: [0; 9], flags: 0, reserved: [0; 16] };
        params.params[0] = ready;
        // SAFETY: CUDA owns the imported source at this timeline value, and the
        // destination is a free packed NVENC slot. Both allocations contain
        // every row at their respective pitches. Drain any queued work before
        // either allocation can be reused.
        unsafe {
            check((self.wait)(&self.semaphore, &params, 1, self.stream), "waiting for Vulkan on CUDA")?;
            let copy = if src_pitch == row_bytes {
                (self.copy)(destination, self.pointer, row_bytes * rows, self.stream)
            } else {
                // The unaligned 2D copy accepts Vulkan pitch and packs the
                // destination. It runs on CUDA's legacy default stream, so
                // complete the non-blocking semaphore wait before issuing it.
                check((self.sync)(self.stream), "completing the Vulkan wait")?;
                let mut desc: Copy2d = std::mem::zeroed();
                desc.src_type = CUDA_DEVICE_MEMORY;
                desc.src_device = self.pointer;
                desc.src_pitch = src_pitch;
                desc.dst_type = CUDA_DEVICE_MEMORY;
                desc.dst_device = destination;
                desc.dst_pitch = row_bytes;
                desc.width = row_bytes;
                desc.height = rows;
                let status = (self.copy_rows)(&desc);
                check((self.sync)(std::ptr::null_mut()), "completing the packed CUDA copy")?;
                status
            };
            let signal = if copy == 0 {
                params.params[0] = ready + 1;
                (self.signal)(&self.semaphore, &params, 1, self.stream)
            } else {
                0
            };
            check((self.sync)(self.stream), "completing the CUDA copy")?;
            check(copy, "copying pixels to NVENC input")?;
            check(signal, "releasing the Vulkan buffer from CUDA")
        }
    }
}

impl Drop for CudaImport {
    fn drop(&mut self) {
        let Ok(_current) = self.context.push_current() else { return };
        // SAFETY: all handles are from this current context and the copy
        // stream is drained before any successful or failed operation returns.
        unsafe {
            if !self.stream.is_null() {
                (self.destroy_stream)(self.stream);
            }
            if self.pointer != 0 {
                (self.free)(self.pointer);
            }
            if !self.semaphore.is_null() {
                (self.destroy_semaphore)(self.semaphore);
            }
            if !self.memory.is_null() {
                (self.destroy_memory)(self.memory);
            }
        }
    }
}

fn check(status: i32, operation: &str) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(format!("CUDA failed while {operation} ({status})")) }
}
