//! Reduced thumbnail readback for the background image cache.

/// Read the entire thumbnail texture as tightly packed RGBA8.
/// The view must belong to this device. Call off the UI thread after submitting the resize.
pub fn thumbnail_rgba(device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView, w: u32, h: u32) -> Option<Vec<u8>> {
    let texture = view.texture();
    let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    if w == 0
        || h == 0
        || texture.size() != extent
        || texture.dimension() != wgpu::TextureDimension::D2
        || texture.mip_level_count() != 1
        || texture.sample_count() != 1
        || texture.format() != crate::OUTPUT_FORMAT
        || !texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
    {
        return None;
    }

    let row = w.checked_mul(4)?;
    let pitch = row.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)?;
    let size = u64::from(pitch) * u64::from(h);
    if size > device.limits().max_buffer_size || size > isize::MAX as u64 {
        return None;
    }
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(row as usize * h as usize).ok()?;
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("thumbnail-readback"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: Some(h) };
    encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &staging, layout }, extent);
    let submission = queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    crate::wait_submission_mapped(device, Some(submission), &rx)?;
    let mapped = slice.get_mapped_range().ok()?;
    for line in mapped.chunks_exact(pitch as usize) {
        rgba.extend_from_slice(line.get(..row as usize)?);
    }
    drop(mapped);
    staging.unmap();
    Some(rgba)
}
