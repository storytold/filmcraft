//! Linux NVDEC pictures handed to the Program Monitor's Vulkan device.

use ash::{khr, vk};
use filmcraft_frame::{Nv12Surface, PixelData, VideoFrame};
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use wgpu::hal::api::Vulkan;

use super::cuvid::{mapped_layout, status};
use crate::biplanar::{Biplanar, Geometry, to_frame};

type Result<T> = std::result::Result<T, String>;

const OPAQUE_FD: i32 = 1;
const CUDA_TIMELINE_FD: i32 = 9;

// CUDA Driver API 13, Linux LP64. The FD shares a union with two pointers.
#[repr(C)]
struct CudaMemoryDesc {
    kind: i32,
    handle: CudaHandle,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C, align(8))]
struct CudaHandle {
    fd: i32,
    padding: [i32; 3],
}

impl CudaHandle {
    fn new(fd: &OwnedFd) -> Self {
        Self { fd: fd.as_raw_fd(), padding: [0; 3] }
    }
}

#[repr(C)]
struct CudaBufferDesc {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct CudaSemaphoreDesc {
    kind: i32,
    handle: CudaHandle,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct CudaSignalParams {
    params: [u64; 9],
    flags: u32,
    reserved: [u32; 16],
}

type ImportMemory = unsafe extern "C" fn(*mut *mut c_void, *const CudaMemoryDesc) -> i32;
type MapMemory = unsafe extern "C" fn(*mut u64, *mut c_void, *const CudaBufferDesc) -> i32;
type ImportSemaphore = unsafe extern "C" fn(*mut *mut c_void, *const CudaSemaphoreDesc) -> i32;
#[repr(C)]
struct CudaWaitParams {
    params: [u64; 9],
    flags: u32,
    reserved: [u32; 16],
}

type Wait = unsafe extern "C" fn(*const *mut c_void, *const CudaWaitParams, u32, *mut c_void) -> i32;
type Signal = unsafe extern "C" fn(*const *mut c_void, *const CudaSignalParams, u32, *mut c_void) -> i32;
type DeviceCopy = unsafe extern "C" fn(u64, u64, usize, *mut c_void) -> i32;
type CreateStream = unsafe extern "C" fn(*mut *mut c_void, u32) -> i32;
type Destroy = unsafe extern "C" fn(*mut c_void) -> i32;
type Free = unsafe extern "C" fn(u64) -> i32;

struct Cuda {
    import_memory: ImportMemory,
    map_memory: MapMemory,
    import_semaphore: ImportSemaphore,
    signal: Signal,
    wait: Wait,
    copy: DeviceCopy,
    create_stream: CreateStream,
    synchronize: Destroy,
    destroy_stream: Destroy,
    destroy_memory: Destroy,
    destroy_semaphore: Destroy,
    free: Free,
    uuid: [u8; 16],
    _library: libloading::Library,
}

impl Cuda {
    fn current() -> Result<Self> {
        type CurrentDevice = unsafe extern "C" fn(*mut i32) -> i32;
        type GetUuid = unsafe extern "C" fn(*mut [u8; 16], i32) -> i32;
        // SAFETY: the NVDEC operation pushed a context on this thread. All symbols
        // use the public CUDA Driver API signatures and the library is retained.
        unsafe {
            let library = libloading::Library::new("libcuda.so.1").map_err(message)?;
            let current = library.get::<CurrentDevice>(b"cuCtxGetDevice\0").map_err(message)?;
            let uuid_symbol = library.get::<GetUuid>(b"cuDeviceGetUuid_v2\0").map_err(message)?;
            let mut ordinal = 0;
            let mut uuid = [0; 16];
            status(current(&mut ordinal), "cuCtxGetDevice")?;
            status(uuid_symbol(&mut uuid, ordinal), "cuDeviceGetUuid_v2")?;
            Ok(Self {
                import_memory: *library.get(b"cuImportExternalMemory\0").map_err(message)?,
                map_memory: *library.get(b"cuExternalMemoryGetMappedBuffer\0").map_err(message)?,
                import_semaphore: *library.get(b"cuImportExternalSemaphore\0").map_err(message)?,
                signal: *library.get(b"cuSignalExternalSemaphoresAsync\0").map_err(message)?,
                wait: *library.get(b"cuWaitExternalSemaphoresAsync\0").map_err(message)?,
                copy: *library.get(b"cuMemcpyDtoDAsync_v2\0").map_err(message)?,
                create_stream: *library.get(b"cuStreamCreate\0").map_err(message)?,
                synchronize: *library.get(b"cuStreamSynchronize\0").map_err(message)?,
                destroy_stream: *library.get(b"cuStreamDestroy_v2\0").map_err(message)?,
                destroy_memory: *library.get(b"cuDestroyExternalMemory\0").map_err(message)?,
                destroy_semaphore: *library.get(b"cuDestroyExternalSemaphore\0").map_err(message)?,
                free: *library.get(b"cuMemFree_v2\0").map_err(message)?,
                uuid,
                _library: library,
            })
        }
    }

    fn import(self: &Arc<Self>, memory_fd: OwnedFd, semaphore_fd: OwnedFd, allocation_size: u64, size: usize) -> Result<CudaImport> {
        let mut imported = CudaImport {
            cuda: self.clone(),
            context: crate::nvenc::device::Device::new()?,
            memory: std::ptr::null_mut(),
            semaphore: std::ptr::null_mut(),
            stream: std::ptr::null_mut(),
            address: 0,
        };
        let memory = CudaMemoryDesc { kind: OPAQUE_FD, handle: CudaHandle::new(&memory_fd), size: allocation_size, flags: 1, reserved: [0; 16] };
        let buffer = CudaBufferDesc { offset: 0, size: size as u64, flags: 0, reserved: [0; 16] };
        let semaphore = CudaSemaphoreDesc { kind: CUDA_TIMELINE_FD, handle: CudaHandle::new(&semaphore_fd), flags: 0, reserved: [0; 16] };
        // SAFETY: CUDA owns each FD only after its successful import. The mapped
        // range fits the dedicated Vulkan allocation; it stays alive through use.
        unsafe {
            status((self.import_memory)(&mut imported.memory, &memory), "cuImportExternalMemory")?;
            let _ = memory_fd.into_raw_fd();
            status((self.map_memory)(&mut imported.address, imported.memory, &buffer), "cuExternalMemoryGetMappedBuffer")?;
            status((self.import_semaphore)(&mut imported.semaphore, &semaphore), "cuImportExternalSemaphore")?;
            let _ = semaphore_fd.into_raw_fd();
            // A blocking stream (flags 0): NVDEC finishes the mapped picture on the
            // legacy default stream, which a non-blocking stream would not wait for.
            status((self.create_stream)(&mut imported.stream, 0), "cuStreamCreate")?;
        }
        Ok(imported)
    }
}

struct CudaImport {
    cuda: Arc<Cuda>,
    context: crate::nvenc::device::Device,
    stream: *mut c_void,
    memory: *mut c_void,
    semaphore: *mut c_void,
    address: u64,
}

impl CudaImport {
    fn write(&self, source: u64, bytes: usize, released: u64) -> Result<()> {
        // SAFETY: source remains mapped by NVDEC, destination is the CUDA mapping
        // of the Vulkan allocation, and both hold this many bytes. Signal the
        // semaphore on the copy stream. Drain that stream before
        // the caller can unmap the NVDEC source, including on an error.
        unsafe {
            let mut wait = CudaWaitParams { params: [0; 9], flags: 0, reserved: [0; 16] };
            wait.params[0] = released;
            status((self.cuda.wait)(&self.semaphore, &wait, 1, self.stream), "cuWaitExternalSemaphoresAsync")?;
            let copy = (self.cuda.copy)(self.address, source, bytes, self.stream);
            if copy != 0 {
                let _ = (self.cuda.synchronize)(self.stream);
                return status(copy, "cuMemcpyDtoDAsync_v2");
            }
            let mut params = CudaSignalParams { params: [0; 9], flags: 0, reserved: [0; 16] };
            params.params[0] = released + 1;
            let signal = (self.cuda.signal)(&self.semaphore, &params, 1, self.stream);
            status((self.cuda.synchronize)(self.stream), "cuStreamSynchronize")?;
            status(signal, "cuSignalExternalSemaphoresAsync")
        }
    }
}

impl Drop for CudaImport {
    fn drop(&mut self) {
        let Ok(_current) = self.context.push_current() else { return };
        // SAFETY: the retained importing context is current. Each nonzero handle
        // represents one successful import/map, and write synchronizes before exit.
        unsafe {
            if !self.stream.is_null() {
                (self.cuda.destroy_stream)(self.stream);
            }
            if self.address != 0 {
                (self.cuda.free)(self.address);
            }
            if !self.semaphore.is_null() {
                (self.cuda.destroy_semaphore)(self.semaphore);
            }
            if !self.memory.is_null() {
                (self.cuda.destroy_memory)(self.memory);
            }
        }
    }
}

fn message(err: impl std::fmt::Display) -> String {
    err.to_string()
}

pub fn open_device(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Result<Option<(wgpu::Device, wgpu::Queue)>> {
    // SAFETY: the HAL guard keeps the adapter alive. Vulkan queries only use its
    // instance and physical device. Add only advertised extensions and keep
    // wgpu's requested feature set, queues and required extensions intact.
    unsafe {
        let Some(hal) = adapter.as_hal::<Vulkan>() else { return Ok(None) };
        let vk = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        if device_uuid(vk, physical) != open_cuda()?.uuid {
            return Ok(None);
        }
        let extensions = vk.enumerate_device_extension_properties(physical).map_err(message)?;
        let extra = [khr::external_memory_fd::NAME, khr::external_semaphore_fd::NAME];
        if extra.iter().any(|name| !extensions.iter().any(|ext| ext.extension_name_as_c_str().ok() == Some(*name))) {
            return Ok(None);
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(move |args| {
                    for name in extra {
                        if !args.extensions.contains(&name) {
                            args.extensions.push(name);
                        }
                    }
                })),
            )
            .map_err(message)?;
        drop(hal);
        let (device, queue) = adapter.create_device_from_hal::<Vulkan>(open, desc).map_err(message)?;
        Ok(Some((device, queue)))
    }
}

struct SharedBuffer {
    device: ash::Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    semaphore: vk::Semaphore,
    allocation_size: u64,
    family: u32,
}

impl SharedBuffer {
    fn new(device: &wgpu::Device, bytes: usize) -> Result<Self> {
        // SAFETY: the HAL guard supplies the live Vulkan device and physical adapter.
        // Each partially constructed object is initially null and is cleaned up by
        // Drop. The returned object is owned by a buffer tied to the same wgpu device.
        unsafe {
            let hal = device.as_hal::<Vulkan>().ok_or("NVDEC destination is not Vulkan")?;
            let vk = hal.shared_instance().raw_instance();
            let raw = hal.raw_device();
            let mut shared = Self {
                device: raw.clone(),
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                semaphore: vk::Semaphore::null(),
                allocation_size: 0,
                family: hal.queue_family_index(),
            };
            let memory_kind = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            let semaphore_kind = vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD;
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(memory_kind);
            let buffer = vk::BufferCreateInfo::default().size(bytes as u64).usage(vk::BufferUsageFlags::TRANSFER_SRC).push_next(&mut external);
            shared.buffer = raw.create_buffer(&buffer, None).map_err(message)?;
            let requirements = raw.get_buffer_memory_requirements(shared.buffer);
            let properties = vk.get_physical_device_memory_properties(hal.raw_physical_device());
            let index = properties
                .memory_types_as_slice()
                .iter()
                .enumerate()
                .position(|(i, m)| requirements.memory_type_bits & (1 << i) != 0 && m.property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .ok_or("No device-local Vulkan memory for the NVDEC picture")?;
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(memory_kind);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(shared.buffer);
            let allocation = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(index as u32)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            shared.memory = raw.allocate_memory(&allocation, None).map_err(message)?;
            shared.allocation_size = requirements.size;
            raw.bind_buffer_memory(shared.buffer, shared.memory, 0).map_err(message)?;
            let mut export_semaphore = vk::ExportSemaphoreCreateInfo::default().handle_types(semaphore_kind);
            let mut timeline = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            shared.semaphore =
                raw.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut export_semaphore).push_next(&mut timeline), None).map_err(message)?;
            Ok(shared)
        }
    }

    fn export(&self, device: &wgpu::Device) -> Result<(OwnedFd, OwnedFd)> {
        // SAFETY: self owns the allocation and timeline semaphore created by this wgpu device.
        unsafe {
            let hal = device.as_hal::<Vulkan>().ok_or("NVDEC destination is not Vulkan")?;
            let vk = hal.shared_instance().raw_instance();
            let raw = hal.raw_device();
            let memory_kind = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            let semaphore_kind = vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD;
            let memory_fd = khr::external_memory_fd::Device::new(vk, raw)
                .get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(self.memory).handle_type(memory_kind))
                .map_err(message)?;
            let memory_fd = OwnedFd::from_raw_fd(memory_fd);
            let semaphore_fd = khr::external_semaphore_fd::Device::new(vk, raw)
                .get_semaphore_fd(&vk::SemaphoreGetFdInfoKHR::default().semaphore(self.semaphore).handle_type(semaphore_kind))
                .map_err(message)?;
            Ok((memory_fd, OwnedFd::from_raw_fd(semaphore_fd)))
        }
    }
}

impl Drop for SharedBuffer {
    fn drop(&mut self) {
        // SAFETY: either construction failed before submission or wgpu retired
        // the HAL buffer that owned the allocation. CUDA imports are already gone.
        unsafe {
            self.device.destroy_semaphore(self.semaphore, None);
            self.device.destroy_buffer(self.buffer, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// The UUID Vulkan reports for `physical`. CUDA reports the same UUID for the same GPU.
///
/// # Safety
/// `physical` is a live physical device from `instance`.
unsafe fn device_uuid(instance: &ash::Instance, physical: vk::PhysicalDevice) -> [u8; 16] {
    let mut id = vk::PhysicalDeviceIDProperties::default();
    // SAFETY: the caller supplies a live adapter and the properties chain is live and writable.
    unsafe { instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id)) };
    id.device_uuid
}

fn open_cuda() -> Result<Cuda> {
    let device = crate::nvenc::device::Device::new()?;
    let _current = device.push_current()?;
    Cuda::current()
}

struct Scratch {
    import: CudaImport,
    buffer: Option<wgpu::Buffer>,
    raw: Arc<SharedBuffer>,
    bytes: usize,
    released: u64,
}

impl Scratch {
    fn new(device: &wgpu::Device, cuda: &Arc<Cuda>, bytes: usize) -> Result<Self> {
        let raw = Arc::new(SharedBuffer::new(device, bytes)?);
        let (memory, semaphore) = raw.export(device)?;
        let import = cuda.import(memory, semaphore, raw.allocation_size, bytes)?;
        Ok(Self { import, buffer: None, raw, bytes, released: 0 })
    }

    fn initialized_buffer(&mut self, device: &wgpu::Device) -> &wgpu::Buffer {
        self.buffer.get_or_insert_with(|| {
            let allocation = Arc::clone(&self.raw);
            // SAFETY: this buffer belongs to device and CUDA has initialized the
            // whole range. wgpu retains the allocation through its last use.
            unsafe {
                let buffer = wgpu::hal::vulkan::Buffer::from_raw_externally_owned(self.raw.buffer, Box::new(move || drop(allocation)));
                device.create_buffer_from_hal::<Vulkan>(
                    buffer,
                    &wgpu::BufferDescriptor {
                        label: Some("NVDEC shareable picture"),
                        size: self.bytes as u64,
                        usage: wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    },
                )
            }
        })
    }

    fn ownership(&self, device: &wgpu::Device, acquire: bool) -> Result<wgpu::CommandBuffer> {
        let mut commands = device.create_command_encoder(&Default::default());
        let (src, dst, src_access, dst_access, src_stage, dst_stage) = if acquire {
            (
                vk::QUEUE_FAMILY_EXTERNAL,
                self.raw.family,
                vk::AccessFlags::empty(),
                vk::AccessFlags::TRANSFER_READ,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
            )
        } else {
            (
                self.raw.family,
                vk::QUEUE_FAMILY_EXTERNAL,
                vk::AccessFlags::TRANSFER_READ,
                vk::AccessFlags::empty(),
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            )
        };
        let barrier = vk::BufferMemoryBarrier::default()
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .src_queue_family_index(src)
            .dst_queue_family_index(dst)
            .buffer(self.raw.buffer)
            .size(self.bytes as u64);
        // SAFETY: this raw-only command buffer targets the live Vulkan allocation.
        // The middle command buffer in the same submission retains the buffer.
        unsafe {
            commands.as_hal_mut::<Vulkan, _, _>(|encoder| {
                let encoder = encoder.ok_or("NVDEC command encoder is not Vulkan")?;
                self.raw.device.cmd_pipeline_barrier(encoder.raw_handle(), src_stage, dst_stage, vk::DependencyFlags::empty(), &[], &[barrier], &[]);
                Ok::<_, String>(())
            })?;
        }
        Ok(commands.finish())
    }
}

struct Bridge {
    device: wgpu::Device,
    queue: wgpu::Queue,
    cuda: Arc<Cuda>,
    enabled: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct Transfer(Option<Scratch>);

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

/// Whether `hal` can create the timeline semaphore CUDA imports. wgpu enables the
/// timeline feature when the device is Vulkan 1.2 or has the extension enabled, and
/// it advertises the extension and reports the feature.
fn shares_timeline(hal: &wgpu::hal::vulkan::Device) -> bool {
    let vk = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    // SAFETY: these queries only read properties of the live device's physical adapter.
    let (version, extensions) = unsafe { (vk.get_physical_device_properties(physical).api_version, vk.enumerate_device_extension_properties(physical)) };
    let advertised = extensions.is_ok_and(|list| list.iter().any(|ext| ext.extension_name_as_c_str().ok() == Some(khr::timeline_semaphore::NAME)));
    if !advertised || (version < vk::API_VERSION_1_2 && !hal.enabled_device_extensions().contains(&khr::timeline_semaphore::NAME)) {
        return false;
    }
    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut kind = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
    let info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD).push_next(&mut kind);
    let mut external = vk::ExternalSemaphoreProperties::default();
    // SAFETY: both queries only fill the given structures for the live device's physical adapter.
    unsafe {
        vk.get_physical_device_features2(physical, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut timeline));
        vk.get_physical_device_external_semaphore_properties(physical, &info, &mut external);
    }
    timeline.timeline_semaphore == vk::TRUE && external.external_semaphore_features.contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
}

/// Enable resident NV12 only for the initialized desktop device and its own queue.
/// Devices without the external-handle extensions or an exportable timeline
/// semaphore keep using the normal decoder output, and so do devices on another
/// GPU than the CUDA device NVDEC decodes on.
pub fn install(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Arc<AtomicBool>> {
    install_with(device, queue, open_cuda)
}

/// `install` with a mismatched CUDA device UUID, which a single-GPU machine cannot provide.
#[cfg(test)]
pub(super) fn install_on_other_gpu(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Arc<AtomicBool>> {
    install_with(device, queue, || {
        open_cuda().map(|mut cuda| {
            cuda.uuid[0] ^= 0xff;
            cuda
        })
    })
}

fn install_with(device: &wgpu::Device, queue: &wgpu::Queue, cuda: impl FnOnce() -> Result<Cuda>) -> Option<Arc<AtomicBool>> {
    // SAFETY: this only queries extensions, features and the UUID of the live Vulkan
    // device and compares it with the device that owns the queue.
    let uuid = unsafe { device.as_hal::<Vulkan>().zip(queue.as_hal::<Vulkan>()) }.and_then(|(hal, queue)| {
        let enabled = hal.enabled_device_extensions().contains(&khr::external_memory_fd::NAME)
            && hal.enabled_device_extensions().contains(&khr::external_semaphore_fd::NAME)
            && queue.raw_device().handle() == hal.raw_device().handle()
            && shares_timeline(&hal);
        // SAFETY: the HAL guard keeps the device and its physical adapter alive.
        enabled.then(|| unsafe { device_uuid(hal.shared_instance().raw_instance(), hal.raw_physical_device()) })
    })?;
    let cuda = cuda().ok()?;
    // The bridge is bound once per process: a device on another GPU must not take it.
    if uuid != cuda.uuid {
        return None;
    }
    let cuda = Arc::new(cuda);
    let bridge = BRIDGE.get_or_init(|| Bridge { device: device.clone(), queue: queue.clone(), cuda, enabled: Arc::new(AtomicBool::new(true)) });
    (bridge.device == *device).then(|| bridge.enabled.clone())
}

pub(super) fn receive(transfer: &mut Transfer, source: u64, pitch: u32, coded: (u32, u32), geometry: Geometry) -> Option<VideoFrame> {
    let (x, y, width, height) = geometry.crop;
    let bridge = BRIDGE.get()?;
    if !bridge.enabled.load(Ordering::Relaxed)
        || geometry.bits != 8
        || x != 0
        || y != 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || !pitch.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
    {
        return None;
    }
    let (chroma, bytes) = mapped_layout(coded, geometry.bits, pitch).ok()?;
    let limits = bridge.device.limits();
    if width.max(height) > limits.max_texture_dimension_2d || bytes as u64 > limits.max_buffer_size {
        return None;
    }
    match bridge.copy(transfer, source, pitch, chroma, bytes, geometry) {
        Ok(surface) => Some(VideoFrame {
            width,
            height,
            data: PixelData::Nv12(Arc::new(surface)),
            color: geometry.color,
            par: geometry.par,
            pts: filmcraft_time::Tick::ZERO,
        }),
        Err(err) => {
            if bridge.enabled.swap(false, Ordering::Relaxed) {
                log::warn!("NVDEC Vulkan interop disabled: {err}");
                #[cfg(test)]
                eprintln!("NVDEC Vulkan interop disabled: {err}");
            }
            None
        }
    }
}

impl Bridge {
    fn copy(&self, transfer: &mut Transfer, source: u64, pitch: u32, chroma: usize, bytes: usize, geometry: Geometry) -> Result<Resident> {
        let mut scratch = match transfer.0.take() {
            Some(s) if s.bytes == bytes => s,
            _ => Scratch::new(&self.device, &self.cuda, bytes)?,
        };
        let (_, _, width, height) = geometry.crop;
        let y = self.plane(width, height, wgpu::TextureFormat::R8Unorm);
        let uv = self.plane(width / 2, height / 2, wgpu::TextureFormat::Rg8Unorm);
        scratch.import.write(source, bytes, scratch.released)?;

        let acquire = scratch.ownership(&self.device, true)?;
        let release = scratch.ownership(&self.device, false)?;
        let source = scratch.initialized_buffer(&self.device);
        let mut commands = self.device.create_command_encoder(&Default::default());
        for (plane, offset) in [(&y, 0), (&uv, chroma as u64)] {
            commands.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer: source, layout: wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(pitch), rows_per_image: None } },
                plane.as_image_copy(),
                plane.size(),
            );
        }
        // SAFETY: the semaphore belongs to this queue's device and its lifetime
        // is tied to the buffer retained by the copy. An intervening submit on
        // the same queue may consume the wait, which also orders later commands.
        unsafe {
            self.queue.as_hal::<Vulkan>().ok_or("NVDEC queue is not Vulkan")?.add_wait_semaphore(
                scratch.raw.semaphore,
                Some(scratch.released + 1),
                vk::PipelineStageFlags::TOP_OF_PIPE,
            );
        }
        let submission = self.queue.submit([acquire, commands.finish(), release]);
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(std::time::Duration::from_secs(3)) }).map_err(message)?;
        // Host signaling is safe after the completed Vulkan release. CUDA then waits
        // for this value before overwriting the shared memory. Vulkan only read it.
        // SAFETY: queue completion established the release and the signal is newer than its CUDA value.
        unsafe {
            scratch
                .raw
                .device
                .signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(scratch.raw.semaphore).value(scratch.released + 2))
                .map_err(message)?;
        }
        scratch.released += 2;
        transfer.0 = Some(scratch);
        let textures =
            filmcraft_gpu::Nv12Textures { device: self.device.clone(), y: y.create_view(&Default::default()), uv: uv.create_view(&Default::default()) };
        Ok(Resident { textures, y, uv, queue: self.queue.clone(), geometry, cpu: OnceLock::new() })
    }

    fn plane(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("NVDEC plane"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }
}

#[derive(Debug)]
struct Resident {
    textures: filmcraft_gpu::Nv12Textures,
    y: wgpu::Texture,
    uv: wgpu::Texture,
    queue: wgpu::Queue,
    geometry: Geometry,
    cpu: OnceLock<Result<[Arc<Vec<u8>>; 3]>>,
}

impl Nv12Surface for Resident {
    // The Program worker and occlusion planner may rely on these views
    // only while the bridge that imported them is still active.
    fn has_gpu_views(&self) -> bool {
        BRIDGE.get().is_some_and(|bridge| bridge.enabled.load(Ordering::Acquire) && self.textures.device == bridge.device)
    }

    fn textures(&self) -> &dyn std::any::Any {
        &self.textures
    }

    fn download(&self) -> Result<[Arc<Vec<u8>>; 3]> {
        self.cpu.get_or_init(|| self.readback()).clone()
    }
}

impl Resident {
    fn readback(&self) -> Result<[Arc<Vec<u8>>; 3]> {
        let device = &self.textures.device;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let pitch = self.y.width().div_ceil(alignment) * alignment;
        let luma = pitch as u64 * self.y.height() as u64;
        let size = luma + pitch as u64 * self.uv.height() as u64;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("NVDEC CPU picture"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut commands = device.create_command_encoder(&Default::default());
        for (plane, offset) in [(&self.y, 0), (&self.uv, luma)] {
            commands.copy_texture_to_buffer(
                plane.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(pitch), rows_per_image: None },
                },
                plane.size(),
            );
        }
        let submission = self.queue.submit([commands.finish()]);
        let slice = staging.slice(..);
        let (send, receive) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(std::time::Duration::from_secs(3)) }).map_err(message)?;
        receive.recv().map_err(message)?.map_err(message)?;
        let data = slice.get_mapped_range().map_err(message)?;
        let (luma, chroma) = data.split_at(luma as usize);
        let cpu = to_frame(&Biplanar { luma, chroma, stride: pitch as usize, chroma_stride: pitch as usize, rows: self.y.height() as usize }, &self.geometry)?;
        let PixelData::Yuv8 { planes, .. } = cpu.data else { return Err("NVDEC readback returned an unexpected pixel format".into()) };
        Ok(planes)
    }
}
