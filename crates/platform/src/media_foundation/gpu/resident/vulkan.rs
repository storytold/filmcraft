//! Import an immutable Media Foundation copy on the same Vulkan adapter.
//! The decoder can recycle its array slice immediately after the D3D11 fence.
use super::super::budget::{ImportCharge, reserve_planes};
use super::{Backend, Gpu, TARGET, Target, split::split};
use ash::{khr, vk};
use filmcraft_gpu::Nv12Textures;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{
    Arc, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use wgpu::hal::api::Vulkan;
use windows::Win32::Graphics::{
    Direct3D11::{D3D11_BOX, ID3D11Texture2D},
    Dxgi::{DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIDevice, IDXGIResource1},
};
use windows::core::Interface;

const KIND: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::D3D11_TEXTURE;
const FLAGS: vk::ImageCreateFlags = vk::ImageCreateFlags::empty();
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::SAMPLED;
fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Open the regular monitor device with Win32 memory import enabled.
pub fn open_vulkan(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Result<(wgpu::Device, wgpu::Queue), String> {
    // SAFETY: query only the guarded physical device and preserve wgpu's queues,
    // required features and extensions. Enable only an advertised extension.
    unsafe {
        let hal = adapter.as_hal::<Vulkan>().ok_or("expected Vulkan adapter")?;
        let inst = hal.shared_instance().raw_instance();
        let ext = khr::external_memory_win32::NAME;
        if !inst
            .enumerate_device_extension_properties(hal.raw_physical_device())
            .map_err(message)?
            .iter()
            .any(|e| e.extension_name_as_c_str().ok() == Some(ext))
        {
            return Err("no Vulkan Win32 memory import".into());
        }
        let open = hal
            .open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(move |args| {
                    if !args.extensions.contains(&ext) {
                        args.extensions.push(ext);
                    }
                })),
            )
            .map_err(message)?;
        drop(hal);
        adapter.create_device_from_hal::<Vulkan>(open, desc).map_err(message)
    }
}

/// Attach only a Vulkan queue from this device. The linked-preview device can
/// already import Win32 memory and need not be reopened.
pub fn install_vulkan(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Arc<AtomicBool>> {
    if std::env::var_os("FILMCRAFT_MF_VULKAN").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    // SAFETY: both guards live through the comparison. No raw handles escape.
    let supported = unsafe { device.as_hal::<Vulkan>().zip(queue.as_hal::<Vulkan>()) }.is_some_and(|(dev, q)| {
        dev.raw_device().handle() == q.raw_device().handle() && dev.enabled_device_extensions().contains(&khr::external_memory_win32::NAME)
    });
    if !supported {
        return None;
    }
    let mut slot = TARGET.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(current) = slot.as_ref().filter(|t| t.device == *device) {
        return Some(current.enabled.clone());
    }
    let enabled = Arc::new(AtomicBool::new(true));
    if let Some(old) = slot.replace(Arc::new(Target { device: device.clone(), backend: Backend::Vulkan(queue.clone()), enabled: enabled.clone() })) {
        old.enabled.store(false, Ordering::Release);
    }
    Some(enabled)
}

struct Imported {
    raw: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    _source: ID3D11Texture2D,
    _charge: Arc<ImportCharge<'static>>,
}

impl Drop for Imported {
    fn drop(&mut self) {
        // SAFETY: the HAL drop guard and queue completion retain this allocation
        // through all accesses. Null handles are valid on partial initialization.
        unsafe {
            self.raw.destroy_image(self.image, None);
            self.raw.free_memory(self.memory, None);
        }
    }
}

fn prepare(
    hal: &wgpu::hal::vulkan::Device,
    gpu: &Gpu,
    dst: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: vk::Format,
    charge: &Arc<ImportCharge<'static>>,
) -> Result<Option<Imported>, String> {
    let inst = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let raw = hal.raw_device();
    let dxgi: IDXGIDevice = gpu.device.cast().map_err(message)?;
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(KIND);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(USAGE)
        .flags(FLAGS)
        .push_next(&mut external);
    let mut output = vk::ExternalImageFormatProperties::default();
    let mut props = vk::ImageFormatProperties2::default().push_next(&mut output);
    // SAFETY: both APIs query their own live devices with valid output chains.
    let luid = unsafe {
        inst.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id));
        inst.get_physical_device_image_format_properties2(physical, &info, &mut props).map_err(message)?;
        dxgi.GetAdapter().and_then(|a| a.GetDesc()).map_err(message)?.AdapterLuid
    };
    if id.device_luid_valid == 0 || id.device_luid[..4] != luid.LowPart.to_le_bytes() || id.device_luid[4..] != luid.HighPart.to_le_bytes() {
        return Err("decoder and Vulkan device LUIDs differ".into());
    }
    let max = props.image_format_properties.max_extent;
    if width > max.width
        || height > max.height
        || !output.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
    {
        return Err("unsupported external NV12 image".into());
    }
    let resource: IDXGIResource1 = dst.cast().map_err(message)?;
    // SAFETY: private unnamed NT handle. Keep it through the import, then
    // release exactly once. Vulkan retains its own reference to the allocation.
    let owned = unsafe {
        OwnedHandle::from_raw_handle(resource.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, None).map_err(message)?.0)
    };
    let handle = owned.as_raw_handle() as isize;
    let api = khr::external_memory_win32::Device::new(inst, raw);
    let mut compat = vk::MemoryWin32HandlePropertiesKHR::default();
    let mut ext = vk::ExternalMemoryImageCreateInfo::default().handle_types(KIND);
    let create = vk::ImageCreateInfo::default()
        .push_next(&mut ext)
        .flags(FLAGS)
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D { width, height, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(USAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: NT handle and Vulkan image match the same LUID, extent and format.
    // Only compatible memory types are used and the whole allocation is dedicated.
    unsafe {
        api.get_memory_win32_handle_properties(KIND, handle, &mut compat).map_err(message)?;
        let image = raw.create_image(&create, None).map_err(message)?;
        let mut imported = Imported { raw: raw.clone(), image, memory: vk::DeviceMemory::null(), _source: dst, _charge: charge.clone() };
        let req = raw.get_image_memory_requirements(image);
        let logical = u64::from(width) * u64::from(height) * if format == vk::Format::R8_UNORM { 1 } else { 2 };
        if !charge.pad(req.size, logical) {
            return Ok(None);
        }
        let bits = req.memory_type_bits & compat.memory_type_bits;
        if bits == 0 {
            return Err("no compatible Vulkan memory type for NV12".into());
        }
        let mut link = vk::ImportMemoryWin32HandleInfoKHR::default().handle_type(KIND).handle(handle);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc =
            vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(bits.trailing_zeros()).push_next(&mut link).push_next(&mut dedicated);
        imported.memory = raw.allocate_memory(&alloc, None).map_err(|e| format!("import NV12: {e}"))?;
        raw.bind_image_memory(image, imported.memory, 0).map_err(message)?;
        Ok(Some(imported))
    }
}

pub(super) fn import(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    gpu: &Gpu,
    src: &ID3D11Texture2D,
    index: u32,
    area: &D3D11_BOX,
    sample_cached: bool,
) -> Result<Option<Nv12Textures>, String> {
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    // Account for both output planes before splitting the decoder sample.
    // The D3D11 and Vulkan handles refer to the same storage.
    let Some(charge) = reserve_planes(gpu, width, height) else { return Ok(None) };
    let (outputs, fence, direct) = split(gpu, src, index, area, sample_cached).map_err(|e| format!("split NV12: {e}"))?;
    // Import handles and record the acquire while the producer runs. Never
    // hold a HAL guard during the wait. Even on import failure, finish the
    // producer before allowing Media Foundation to reuse its sample.
    let prepared = prepare_acquire(device, gpu, outputs, width, height, &charge);
    fence.wait(true).map_err(message)?;
    drop(charge);
    if direct {
        crate::transfers::MF_DIRECT_SPLITS.fetch_add(1, Ordering::Relaxed);
    }
    let Some((planes, commands)) = prepared? else { return Ok(None) };
    let in_flight = planes.clone();
    queue.submit([commands]);
    queue.on_submitted_work_done(move || drop(in_flight));
    let [y, uv] = planes;
    Ok(Some(Nv12Textures {
        device: device.clone(),
        y: view(device, y, width, height, wgpu::TextureFormat::R8Unorm)?,
        uv: view(device, uv, width / 2, height / 2, wgpu::TextureFormat::Rg8Unorm)?,
    }))
}

fn prepare_acquire(
    device: &wgpu::Device,
    gpu: &Gpu,
    [y, uv]: [ID3D11Texture2D; 2],
    width: u32,
    height: u32,
    charge: &Arc<ImportCharge<'static>>,
) -> Result<Option<([Arc<Imported>; 2], wgpu::CommandBuffer)>, String> {
    // SAFETY: query this device under the HAL guard.
    let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("lost Vulkan device")?;
    let Some(y) = prepare(&hal, gpu, y, width, height, vk::Format::R8_UNORM, charge)? else { return Ok(None) };
    let Some(uv) = prepare(&hal, gpu, uv, width / 2, height / 2, vk::Format::R8G8_UNORM, charge)? else { return Ok(None) };
    let planes = [Arc::new(y), Arc::new(uv)];
    let family = hal.queue_family_index();
    drop(hal);
    let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
    let acquire = planes.each_ref().map(|allocation| {
        vk::ImageMemoryBarrier::default()
            .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .dst_queue_family_index(family)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .image(allocation.image)
            .subresource_range(range)
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    // SAFETY: one acquisition from the external writer after its fence. The
    // command buffer is recording on this device, exclusively through this callback.
    unsafe {
        encoder.as_hal_mut::<Vulkan, _, _>(|cmd| {
            let cmd = cmd.ok_or("missing Vulkan encoder")?;
            planes[0].raw.cmd_pipeline_barrier(
                cmd.raw_handle(),
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &acquire,
            );
            Ok::<_, String>(())
        })?;
    }
    Ok(Some((planes, encoder.finish())))
}

fn view(device: &wgpu::Device, allocation: Arc<Imported>, width: u32, height: u32, format: wgpu::TextureFormat) -> Result<wgpu::TextureView, String> {
    let desc = wgpu::TextureDescriptor {
        label: Some("MF Vulkan plane"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let native = wgpu::hal::TextureDescriptor {
        label: desc.label,
        size: desc.size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: desc.dimension,
        format: desc.format,
        usage: wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: vec![],
    };
    // SAFETY: same GPU, matching plane geometry and a completed D3D11 copy. The
    // acquire precedes all sampling on this queue. The callback keeps both the
    // D3D11 texture and the imported allocation alive until wgpu retires both views.
    unsafe {
        let hal = device.as_hal::<Vulkan>().ok_or("lost Vulkan device")?;
        let texture = hal.texture_from_raw(allocation.image, &native, Some(Box::new(move || drop(allocation))), wgpu::hal::vulkan::TextureMemory::External);
        drop(hal);
        Ok(device.create_texture_from_hal::<Vulkan>(texture, &desc, wgpu::TextureUses::RESOURCE).create_view(&Default::default()))
    }
}
