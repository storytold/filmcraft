//! A single-use DX11 NV12 texture imported on the same Vulkan adapter.
//! The transfer buffer remains available to the fallback until AMF submission.
use super::{Frame, message};
use ash::{khr, vk};
use filmcraft_gpu::export_renderer::Nv12Pass;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use wgpu::hal::api::Vulkan;
use windows::Win32::Graphics::{
    Direct3D11::{D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Texture2D},
    Dxgi::{
        Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
        DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIDevice, IDXGIResource1,
    },
};
use windows::core::Interface;

const KIND: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::D3D11_TEXTURE;
const FORMAT: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::TRANSFER_DST;

/// Bind the first headless export renderer's actual Vulkan adapter before
/// encoder negotiation. A preselected window or non-AMD adapter wins.
pub fn select_export_adapter(adapter: &wgpu::Adapter) -> Result<(), String> {
    if !crate::amf::device_input_requested() || crate::media_foundation::selected_vendor() != 0 || adapter.get_info().vendor != 0x1002 {
        return Ok(());
    }
    let luid = vulkan_luid(adapter).ok_or("AMF export adapter has no LUID")?;
    crate::media_foundation::select_video_adapter(luid)
}

/// The Windows identity of this Vulkan physical device, independent of its vendor.
pub fn vulkan_luid(adapter: &wgpu::Adapter) -> Option<[u8; 8]> {
    let mut id = vk::PhysicalDeviceIDProperties::default();
    // SAFETY: query only the guarded Vulkan adapter and a local output chain.
    unsafe {
        let hal = adapter.as_hal::<Vulkan>()?;
        hal.shared_instance()
            .raw_instance()
            .get_physical_device_properties2(hal.raw_physical_device(), &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id));
    }
    (id.device_luid_valid != 0).then_some(id.device_luid)
}

struct Allocation {
    raw: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    texture: ID3D11Texture2D,
    family: u32,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: held through queue completion. The native texture remains
        // live until after both handles are released, including partial setup.
        unsafe {
            self.raw.destroy_image(self.image, None);
            self.raw.free_memory(self.memory, None);
        }
    }
}

fn import(hal: &wgpu::hal::vulkan::Device, dx: &ID3D11Device, width: u32, height: u32) -> Result<Allocation, String> {
    if !hal.enabled_device_extensions().contains(&khr::external_memory_win32::NAME) {
        return Err("Vulkan Win32 memory import is disabled".into());
    }
    let raw = hal.raw_device();
    let inst = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let dxgi: IDXGIDevice = dx.cast().map_err(message)?;
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut ext = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(KIND);
    let query = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(FORMAT)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(USAGE)
        .push_next(&mut ext);
    let mut capabilities = vk::ExternalImageFormatProperties::default();
    let mut props = vk::ImageFormatProperties2::default().push_next(&mut capabilities);
    // SAFETY: live devices and correctly typed synchronous query chains.
    let adapter = unsafe {
        inst.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id));
        inst.get_physical_device_image_format_properties2(physical, &query, &mut props).map_err(|e| format!("Vulkan/DX11 NV12 capability: {e}"))?;
        dxgi.GetAdapter().and_then(|a| a.GetDesc()).map_err(message)?
    };
    let luid = adapter.AdapterLuid;
    if adapter.VendorId != 0x1002
        || id.device_luid_valid == 0
        || id.device_luid[..4] != luid.LowPart.to_le_bytes()
        || id.device_luid[4..] != luid.HighPart.to_le_bytes()
    {
        return Err("AMF / Vulkan device mismatch".into());
    }
    let max = props.image_format_properties.max_extent;
    let support = capabilities.external_memory_properties;
    if width > max.width
        || height > max.height
        || !support.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        || !support.compatible_handle_types.contains(KIND)
    {
        return Err("no importable DX11 NV12 texture of this size".into());
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED.0) as u32,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: the device receives a valid descriptor and one local out pointer.
    unsafe { dx.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(|e| format!("shared DX11 NV12 texture: {e}"))?;
    let texture = texture.ok_or("no shared DX11 texture")?;
    let resource: IDXGIResource1 = texture.cast().map_err(message)?;
    // SAFETY: this new, unnamed NT handle is owned until import completes.
    let owned = unsafe {
        OwnedHandle::from_raw_handle(resource.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0, None).map_err(message)?.0)
    };
    let handle = owned.as_raw_handle() as isize;
    let api = khr::external_memory_win32::Device::new(inst, raw);
    let mut compat = vk::MemoryWin32HandlePropertiesKHR::default();
    let mut kind = vk::ExternalMemoryImageCreateInfo::default().handle_types(KIND);
    let info = vk::ImageCreateInfo::default()
        .push_next(&mut kind)
        .image_type(vk::ImageType::TYPE_2D)
        .format(FORMAT)
        .extent(vk::Extent3D { width, height, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(USAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: dedicated import of an identically sized NV12 image on the
    // selected device, restricted to types supported by both APIs.
    unsafe {
        api.get_memory_win32_handle_properties(KIND, handle, &mut compat).map_err(message)?;
        let image = raw.create_image(&info, None).map_err(message)?;
        let mut a = Allocation { raw: raw.clone(), image, memory: vk::DeviceMemory::null(), texture, family: hal.queue_family_index() };
        let req = raw.get_image_memory_requirements(image);
        let bits = req.memory_type_bits & compat.memory_type_bits;
        if bits == 0 {
            return Err("incompatible DX11 memory for NV12".into());
        }
        let mut link = vk::ImportMemoryWin32HandleInfoKHR::default().handle_type(KIND).handle(handle);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc =
            vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(bits.trailing_zeros()).push_next(&mut link).push_next(&mut dedicated);
        a.memory = raw.allocate_memory(&alloc, None).map_err(|e| format!("import DX11 NV12: {e}"))?;
        raw.bind_image_memory(image, a.memory, 0).map_err(message)?;
        Ok(a)
    }
}

pub(super) fn export(pass: Nv12Pass<'_>) -> Result<Frame, String> {
    let (width, height, stride) = pass.dimensions();
    let y = u64::from(stride) * u64::from(height);
    let size = y.checked_add(y / 2).ok_or("NV12 size overflow")?;
    let device = pass.device();
    let queue = pass.queue();
    if width == 0 || height == 0 || (width | height) & 1 != 0 || stride < width || !stride.is_multiple_of(4) || size > device.limits().max_buffer_size {
        return Err("invalid device NV12 layout".into());
    }
    let dx = crate::media_foundation::encoder_device()?;
    // SAFETY: the HAL guard lives through import on this device.
    let allocation = unsafe {
        let hal = device.as_hal::<Vulkan>().ok_or("AMF device input needs Vulkan")?;
        Arc::new(import(&hal, &dx, width, height)?)
    };
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("AMF device NV12"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let copy = pass.copy(&buffer)?;
    let mut commands = device.create_command_encoder(&Default::default());
    let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
    let image = vk::ImageMemoryBarrier::default().image(allocation.image).subresource_range(range);
    let acquire = image
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
        .dst_queue_family_index(allocation.family)
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
    let release = image
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(allocation.family)
        .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE);
    let region = |aspect, offset, scale| {
        vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .buffer_row_length(stride / scale)
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
            .image_extent(vk::Extent3D { width: width / scale, height: height / scale, depth: 1 })
    };
    let copies = [region(vk::ImageAspectFlags::PLANE_0, 0, 1), region(vk::ImageAspectFlags::PLANE_1, y, 2)];
    // SAFETY: the private buffer is only read here after wgpu's plane copies.
    // The UV stride is measured in two-byte texels. No padding is sampled.
    // Both resources are retained through completion even if the job is cancelled.
    unsafe {
        let source = buffer.as_hal::<Vulkan>().ok_or("no native Vulkan buffer")?;
        let src = source.raw_handle();
        commands.as_hal_mut::<Vulkan, _, _>(|encoder| {
            let cmd = encoder.ok_or("no Vulkan encoder")?.raw_handle();
            let ready = vk::BufferMemoryBarrier::default()
                .buffer(src)
                .size(size)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
            let transfer = vk::PipelineStageFlags::TRANSFER;
            allocation.raw.cmd_pipeline_barrier(cmd, transfer, transfer, vk::DependencyFlags::empty(), &[], &[ready], &[acquire]);
            allocation.raw.cmd_copy_buffer_to_image(cmd, src, allocation.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &copies);
            allocation.raw.cmd_pipeline_barrier(cmd, transfer, vk::PipelineStageFlags::BOTTOM_OF_PIPE, vk::DependencyFlags::empty(), &[], &[], &[release]);
            Ok::<_, String>(())
        })?;
    }
    let texture = allocation.texture.clone();
    let keep = buffer.clone();
    let submitted = queue.submit([copy, commands.finish()]);
    queue.on_submitted_work_done(move || drop((allocation, keep)));
    Ok(Frame { texture, width, height, stride, device: device.clone(), queue: queue.clone(), buffer, submitted })
}
