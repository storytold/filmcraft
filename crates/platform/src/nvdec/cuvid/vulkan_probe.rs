//! Hardware oracle for the CUDA-to-Vulkan handoff. The only host mapping is
//! downstream of the Vulkan textures, where the test compares their contents.

use std::{
    cell::RefCell,
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    sync::{Arc, mpsc},
};

use ash::{khr, vk};
use wgpu::hal::api::Vulkan;

use super::{Geometry, Session, mapped_layout, status};
use filmcraft_codecs::{VideoDecoder, hw::NalStreamInfo};
use filmcraft_frame::PixelData;

#[path = "../../../tests/it/common/mod.rs"]
mod fixtures;

type Result<T> = std::result::Result<T, String>;

const OPAQUE_FD: i32 = 1;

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
type Signal = unsafe extern "C" fn(*const *mut c_void, *const CudaSignalParams, u32, *mut c_void) -> i32;
type DeviceCopy = unsafe extern "C" fn(u64, u64, usize) -> i32;
type Synchronize = unsafe extern "C" fn() -> i32;
type Destroy = unsafe extern "C" fn(*mut c_void) -> i32;
type Free = unsafe extern "C" fn(u64) -> i32;

struct Cuda {
    import_memory: ImportMemory,
    map_memory: MapMemory,
    import_semaphore: ImportSemaphore,
    signal: Signal,
    copy: DeviceCopy,
    synchronize: Synchronize,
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
                copy: *library.get(b"cuMemcpyDtoD_v2\0").map_err(message)?,
                synchronize: *library.get(b"cuCtxSynchronize\0").map_err(message)?,
                destroy_memory: *library.get(b"cuDestroyExternalMemory\0").map_err(message)?,
                destroy_semaphore: *library.get(b"cuDestroyExternalSemaphore\0").map_err(message)?,
                free: *library.get(b"cuMemFree_v2\0").map_err(message)?,
                uuid,
                _library: library,
            })
        }
    }

    fn import(&self, memory_fd: OwnedFd, semaphore_fd: OwnedFd, allocation_size: u64, size: usize) -> Result<CudaImport<'_>> {
        let mut imported = CudaImport { cuda: self, memory: std::ptr::null_mut(), semaphore: std::ptr::null_mut(), address: 0 };
        let memory = CudaMemoryDesc { kind: OPAQUE_FD, handle: CudaHandle::new(&memory_fd), size: allocation_size, flags: 1, reserved: [0; 16] };
        let buffer = CudaBufferDesc { offset: 0, size: size as u64, flags: 0, reserved: [0; 16] };
        let semaphore = CudaSemaphoreDesc { kind: OPAQUE_FD, handle: CudaHandle::new(&semaphore_fd), flags: 0, reserved: [0; 16] };
        // SAFETY: CUDA owns each FD only after its successful import. The mapped
        // range fits the dedicated Vulkan allocation; it stays alive through use.
        unsafe {
            status((self.import_memory)(&mut imported.memory, &memory), "cuImportExternalMemory")?;
            let _ = memory_fd.into_raw_fd();
            status((self.map_memory)(&mut imported.address, imported.memory, &buffer), "cuExternalMemoryGetMappedBuffer")?;
            status((self.import_semaphore)(&mut imported.semaphore, &semaphore), "cuImportExternalSemaphore")?;
            let _ = semaphore_fd.into_raw_fd();
        }
        Ok(imported)
    }
}

struct CudaImport<'a> {
    cuda: &'a Cuda,
    memory: *mut c_void,
    semaphore: *mut c_void,
    address: u64,
}

impl CudaImport<'_> {
    fn write(&self, source: u64, bytes: usize) -> Result<()> {
        // SAFETY: source remains mapped by NVDEC, destination is the CUDA mapping
        // of a fresh Vulkan allocation, and both hold this many bytes. Signal the
        // semaphore on the same legacy stream as the copy. Drain the stream before
        // the caller can unmap the NVDEC source, including on an error.
        unsafe {
            status((self.cuda.copy)(self.address, source, bytes), "cuMemcpyDtoD_v2")?;
            let params = CudaSignalParams { params: [0; 9], flags: 0, reserved: [0; 16] };
            let signal = (self.cuda.signal)(&self.semaphore, &params, 1, std::ptr::null_mut());
            status((self.cuda.synchronize)(), "cuCtxSynchronize")?;
            status(signal, "cuSignalExternalSemaphoresAsync")
        }
    }
}

impl Drop for CudaImport<'_> {
    fn drop(&mut self) {
        // SAFETY: the importing CUDA context is still current. Each nonzero handle
        // represents one successful import/map, and write synchronizes before exit.
        unsafe {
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

struct VulkanProbe {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl VulkanProbe {
    fn new(uuid: [u8; 16]) -> Result<Self> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        for adapter in adapters {
            if let Some(probe) = Self::open(&adapter, uuid)? {
                return Ok(probe);
            }
        }
        Err("No Vulkan adapter with the current CUDA device UUID and FD interop".into())
    }

    fn open(adapter: &wgpu::Adapter, uuid: [u8; 16]) -> Result<Option<Self>> {
        let desc = wgpu::DeviceDescriptor::default();
        // SAFETY: the HAL guard keeps the adapter alive. Vulkan queries only use its
        // instance and physical device. Add only advertised extensions and keep
        // wgpu's requested feature set, queues and required extensions intact.
        unsafe {
            let Some(hal) = adapter.as_hal::<Vulkan>() else { return Ok(None) };
            let vk = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            let mut id = vk::PhysicalDeviceIDProperties::default();
            vk.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id));
            if id.device_uuid != uuid {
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
            let (device, queue) = adapter.create_device_from_hal::<Vulkan>(open, &desc).map_err(message)?;
            Ok(Some(Self { device, queue }))
        }
    }

    fn read(&self, cuda: &Cuda, source: u64, pitch: u32, layout: PictureLayout) -> Result<Vec<u8>> {
        let (shared, memory_fd, semaphore_fd) = SharedBuffer::new(&self.device, layout.bytes)?;
        let shared = Arc::new(shared);
        let import = cuda.import(memory_fd, semaphore_fd, shared.allocation_size, layout.bytes)?;
        import.write(source, layout.bytes)?;
        let raw_buffer = shared.buffer;
        let semaphore = shared.semaphore;
        let raw_device = shared.device.clone();
        let family = shared.family;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("NVDEC oracle readback"),
            size: layout.bytes as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        // SAFETY: CUDA has filled the buffer and signaled the external semaphore.
        // Its Vulkan allocation stays owned by the HAL buffer until wgpu retires it.
        let buffer = unsafe {
            let allocation = Arc::clone(&shared);
            let hal = wgpu::hal::vulkan::Buffer::from_raw_externally_owned(raw_buffer, Box::new(move || drop(allocation)));
            self.device.create_buffer_from_hal::<Vulkan>(
                hal,
                &wgpu::BufferDescriptor {
                    label: Some("NVDEC shareable picture"),
                    size: layout.bytes as u64,
                    usage: wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            )
        };
        let mut ownership = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let acquire = vk::BufferMemoryBarrier::default()
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .dst_queue_family_index(family)
            .buffer(raw_buffer)
            .size(layout.bytes as u64);
        // SAFETY: record an external ownership acquire into the active Vulkan
        // encoder. The submitted work waits on the exportable semaphore below.
        // The wgpu buffer owns the raw resource for the rest of the submission.
        unsafe {
            ownership.as_hal_mut::<Vulkan, _, _>(|encoder| {
                let encoder = encoder.ok_or("NVDEC command encoder is not Vulkan")?;
                raw_device.cmd_pipeline_barrier(
                    encoder.raw_handle(),
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[acquire],
                    &[],
                );
                Ok::<_, String>(())
            })?;
        }
        let mut commands = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        copy_plane(
            &self.device,
            &mut commands,
            &buffer,
            &staging,
            Plane { format: wgpu::TextureFormat::R8Unorm, width: layout.width, height: layout.height, offset: 0, pitch },
        );
        copy_plane(
            &self.device,
            &mut commands,
            &buffer,
            &staging,
            Plane { format: wgpu::TextureFormat::Rg8Unorm, width: layout.width / 2, height: layout.height / 2, offset: layout.chroma as u64, pitch },
        );
        let commands = commands.finish();
        // SAFETY: the queue is from the same Vulkan device. Only this test owns
        // the queue, and submits the wait as part of the very next submission.
        unsafe {
            self.queue.as_hal::<Vulkan>().ok_or("NVDEC queue is not Vulkan")?.add_wait_semaphore(semaphore, None, vk::PipelineStageFlags::TOP_OF_PIPE);
        }
        let submission = self.queue.submit([ownership.finish(), commands]);
        let slice = staging.slice(..);
        let (send, receive) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        self.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None }).map_err(message)?;
        receive.recv().map_err(message)?.map_err(message)?;
        let bytes = slice.get_mapped_range().map_err(message)?.to_vec();
        // Finish the CUDA side before dropping wgpu's last buffer reference.
        drop(import);
        Ok(bytes)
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
    fn new(device: &wgpu::Device, bytes: usize) -> Result<(Self, OwnedFd, OwnedFd)> {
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
            shared.semaphore = raw.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut export_semaphore), None).map_err(message)?;
            let memory_fd = khr::external_memory_fd::Device::new(vk, raw)
                .get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(shared.memory).handle_type(memory_kind))
                .map_err(message)?;
            let memory_fd = OwnedFd::from_raw_fd(memory_fd);
            let semaphore_fd = khr::external_semaphore_fd::Device::new(vk, raw)
                .get_semaphore_fd(&vk::SemaphoreGetFdInfoKHR::default().semaphore(shared.semaphore).handle_type(semaphore_kind))
                .map_err(message)?;
            Ok((shared, memory_fd, OwnedFd::from_raw_fd(semaphore_fd)))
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

struct Plane {
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    offset: u64,
    pitch: u32,
}

fn copy_plane(device: &wgpu::Device, commands: &mut wgpu::CommandEncoder, shared: &wgpu::Buffer, staging: &wgpu::Buffer, plane: Plane) {
    let size = wgpu::Extent3d { width: plane.width, height: plane.height, depth_or_array_layers: 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("NVDEC plane"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: plane.format,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let layout = wgpu::TexelCopyBufferLayout { offset: plane.offset, bytes_per_row: Some(plane.pitch), rows_per_image: None };
    commands.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: shared, layout }, texture.as_image_copy(), size);
    commands.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: staging, layout }, size);
}

#[derive(Clone, Copy)]
struct PictureLayout {
    width: u32,
    height: u32,
    chroma: usize,
    bytes: usize,
}

#[derive(Default)]
struct Probe {
    bridge: Option<VulkanProbe>,
    expected: std::collections::VecDeque<(i64, filmcraft_frame::VideoFrame)>,
    frames: usize,
    device_copy_bytes: usize,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

// Drop wgpu while the test thread is still alive, even if an assertion fails.
// wgpu may consult its own thread-local state during destruction.
struct ProbeRun;

impl Drop for ProbeRun {
    fn drop(&mut self) {
        PROBE.with_borrow_mut(|probe| *probe = Probe::default());
    }
}

pub(super) fn receive(source: u64, pitch: u32, coded: (u32, u32), geometry: Geometry, pts: i64) -> Result<()> {
    let (x, y, width, height) = geometry.crop;
    if geometry.bits != 8
        || x != 0
        || y != 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || !pitch.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
    {
        return Err("The NV12 Vulkan oracle requires an even visible area starting at the origin and an aligned pitch".into());
    }
    let (chroma, bytes) = mapped_layout(coded, geometry.bits, pitch)?;
    PROBE.with_borrow_mut(|probe| {
        let cuda = Cuda::current()?;
        if probe.bridge.is_none() {
            probe.bridge = Some(VulkanProbe::new(cuda.uuid)?);
        }
        let layout = PictureLayout { width, height, chroma, bytes };
        let pixels = probe.bridge.as_ref().ok_or("No Vulkan probe")?.read(&cuda, source, pitch, layout)?;
        let (expected_pts, expected) = probe.expected.pop_front().ok_or("Unexpected resident frame")?;
        if pts != expected_pts || (width, height) != (expected.width, expected.height) {
            return Err(format!("Resident picture changed the timestamp or size at {pts}"));
        }
        let PixelData::Yuv8 { planes, .. } = expected.data else { return Err("NV12 reference is not YUV8".into()) };
        let width = width as usize;
        let pitch = pitch as usize;
        for (row, want) in pixels[..chroma].chunks_exact(pitch).zip(planes[0].chunks_exact(width)) {
            if &row[..width] != want {
                return Err(format!("Luma differs at PTS {pts}"));
            }
        }
        for (index, want) in planes[1].iter().zip(planes[2].iter()).enumerate() {
            let row = index / (width / 2);
            let column = index % (width / 2);
            let at = chroma + row * pitch + column * 2;
            if (pixels[at], pixels[at + 1]) != (*want.0, *want.1) {
                return Err(format!("Chroma differs at PTS {pts}"));
            }
        }
        probe.frames += 1;
        probe.device_copy_bytes += bytes;
        Ok(())
    })
}

#[test]
fn h264_4k_nvdec_feeds_vulkan_plane_textures_without_host_pixels() {
    if std::env::var_os("FILMCRAFT_TEST_NVDEC_VULKAN").is_none() {
        eprintln!("Set FILMCRAFT_TEST_NVDEC_VULKAN=1 on Linux with NVIDIA to require the hardware oracle");
        return;
    }
    let _run = ProbeRun;
    let ffmpeg = filmcraft_testkit::ffmpeg().expect("ffmpeg required for the NVDEC oracle");
    // FilmCraft-generated test pattern, two closed GOPs with B-pictures and Rec.709 tags.
    let path = fixtures::fixture(
        &ffmpeg,
        "nvdec_vulkan_4k.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=3840x2160:r=60",
            "-frames:v",
            "16",
            "-c:v",
            "libx264",
            "-threads",
            "4",
            "-preset",
            "veryfast",
            "-profile:v",
            "high",
            "-x264-params",
            "bframes=2:keyint=8:min-keyint=8:scenecut=0",
            "-pix_fmt",
            "yuv420p",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ],
    )
    .expect("4K H.264 fixture");
    let stream = fixtures::read_stream(&path);
    let mut reference = crate::nvdec::NvDecoder::new(NalStreamInfo::from_entry(&stream.entry).unwrap().unwrap()).expect("NVDEC reference");
    let info = NalStreamInfo::from_entry(&stream.entry).unwrap().unwrap();
    let geometry = Geometry { crop: info.crop, bits: info.bit_depth_luma, color: info.color, par: info.par };
    let mut candidate = Session::new(info.codec, info.coded, geometry, info.reorder).expect("NVDEC Vulkan candidate");
    candidate.state().probe_vulkan = true;
    for start in [0, stream.sync.iter().enumerate().skip(1).find(|(_, sync)| **sync).expect("second GOP").0, 0] {
        let samples = &stream.samples[start..];
        reference.reset();
        let expected = fixtures::decode_all(&mut reference, samples);
        assert_eq!(expected.len(), samples.len());
        PROBE.with_borrow_mut(|probe| probe.expected = expected.into_iter().map(|frame| (frame.pts, frame.frame)).collect());
        for (i, (sample, pts)) in samples.iter().enumerate() {
            let annex_b = crate::annexb::to_annex_b(&info, sample, i == 0).unwrap();
            assert!(candidate.feed(&annex_b, *pts).expect("NVDEC Vulkan sample").is_empty());
        }
        assert!(candidate.flush().expect("NVDEC Vulkan flush").is_empty());
        PROBE.with_borrow(|probe| assert!(probe.expected.is_empty(), "Missing resident frames after flush"));
    }
    PROBE.with_borrow(|probe| {
        assert_eq!(probe.frames, 40);
        assert!(probe.device_copy_bytes > 0);
        eprintln!("NVDEC to Vulkan: {} bit-exact 4K pictures, {} GPU-to-GPU bytes", probe.frames, probe.device_copy_bytes);
    });
}
