//! Upload a scope worker's display-encoded or PQ signal when there is no matching monitor texture.

use filmcraft_scopes::Signal;

#[derive(Default)]
pub struct SignalTexture {
    texture: Option<wgpu::TextureView>,
    rgba: Vec<[f32; 4]>,
}

impl SignalTexture {
    /// Keep out-of-range and HDR code values intact. The scope shader uses textureLoad and
    /// does not require the optional float32-filterable feature.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, signal: &Signal) -> Option<&wgpu::TextureView> {
        let width = u32::try_from(signal.w).ok()?;
        let height = u32::try_from(signal.h).ok()?;
        if width == 0 || height == 0 || signal.w.checked_mul(signal.h)? != signal.rgb.len() {
            return None;
        }
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        if self.texture.as_ref().is_none_or(|v| v.texture().size() != size) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video scope signal"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.texture = Some(texture.create_view(&Default::default()));
        }
        let view = self.texture.as_ref()?;
        self.rgba.clear();
        self.rgba.extend(signal.rgb.iter().map(|&[r, g, b]| [r, g, b, 1.0]));
        queue.write_texture(
            view.texture().as_image_copy(),
            bytemuck::cast_slice(&self.rgba),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 16), rows_per_image: None },
            size,
        );
        Some(view)
    }

    pub fn view(&self) -> Option<&wgpu::TextureView> {
        self.texture.as_ref()
    }
}
