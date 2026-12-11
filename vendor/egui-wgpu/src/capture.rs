// Modified from upstream egui-wgpu (storytold/egui@c4550042) for FilmCraft HDR display support
// (storytold/egui#101 + Windows DirectComposition / HDR headroom / premultiplied linear sRGB fixes).

use egui::ScreenshotCallback;
use epaint::ColorImage;
use std::sync::Arc;
use wgpu::{BindGroupLayout, MultisampleState, StoreOp};

/// A texture and a buffer for reading the rendered frame back to the cpu.
///
/// The texture is required since [`wgpu::TextureUsages::COPY_SRC`] is not an allowed
/// flag for the surface texture on all platforms. This means that anytime we want to
/// capture the frame, we first render it to this texture, and then we can copy it to
/// both the surface texture (via a render pass) and the buffer (via a texture to buffer copy),
/// from where we can pull it back
/// to the cpu.
///
/// Since the frame is rendered to this texture and not to the surface, a capture needs no
/// surface texture at all: an occluded or minimized window, which has none to give, can still
/// be captured.
pub struct CaptureState {
    padding: BufferPadding,
    output: wgpu::Buffer,
    pub texture: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
}

impl CaptureState {
    /// `size` and `format` are those of the surface we would otherwise render to.
    pub fn new(device: &wgpu::Device, size: wgpu::Extent3d, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("texture_copy.wgsl"));

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("texture_copy"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let bind_group_layout = pipeline.get_bind_group_layout(0);

        use wgpu::util::DeviceExt as _;
        let output = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("egui presentation transform"),
            contents: bytemuck::bytes_of(&[1.0f32, 0.0, 0.0, 0.0]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let (texture, padding, bind_group) =
            Self::create_texture(device, size, format, &bind_group_layout, &output);

        Self {
            padding,
            output,
            texture,
            pipeline,
            bind_group,
        }
    }

    fn create_texture(
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        format: wgpu::TextureFormat,
        layout: &BindGroupLayout,
        output: &wgpu::Buffer,
    ) -> (wgpu::Texture, BufferPadding, wgpu::BindGroup) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("egui_screen_capture_texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let padding = BufferPadding::new(size.width, format);

        let view = texture.create_view(&Default::default());

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
            label: None,
        });

        (texture, padding, bind_group)
    }

    /// Updates the [`CaptureState`] if the size of the surface has changed
    pub fn update(&mut self, device: &wgpu::Device, size: wgpu::Extent3d) {
        if self.texture.size() != size {
            let format = self.texture.format();
            let (new_texture, padding, bind_group) = Self::create_texture(
                device,
                size,
                format,
                &self.pipeline.get_bind_group_layout(0),
                &self.output,
            );
            self.texture = new_texture;
            self.padding = padding;
            self.bind_group = bind_group;
        }
    }

    /// Handles copying from the [`CaptureState`] texture to the buffer, and to the surface
    /// texture when there is one to present to.
    /// Pass the returned buffer to [`CaptureState::read_screen_rgba`] to read the data back to the cpu.
    pub fn copy_textures(
        &mut self,
        device: &wgpu::Device,
        output_frame: Option<&wgpu::SurfaceTexture>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> wgpu::Buffer {
        debug_assert!(
            output_frame.is_none_or(|frame| frame.texture.size() == self.texture.size()),
            "Texture sizes must match, `CaptureState::update` was probably not called"
        );

        // It would be more efficient to reuse the Buffer, e.g. via some kind of ring buffer, but
        // for most screenshot use cases this should be fine. When taking many screenshots (e.g. for a video)
        // it might make sense to revisit this and implement a more efficient solution.
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("egui_screen_capture_buffer"),
            size: (self.padding.padded_bytes_per_row * self.texture.height()) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let padding = self.padding;
        let tex = &mut self.texture;

        let tex_extent = tex.size();

        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padding.padded_bytes_per_row),
                    rows_per_image: None,
                },
            },
            tex_extent,
        );

        if let Some(output) = output_frame {
            self.present(&output.texture, encoder);
        }
        buffer
    }

    #[cfg(any(feature = "winit", all(test, not(target_arch = "wasm32"))))]
    pub(crate) fn set_output(&self, queue: &wgpu::Queue, white: f32, pq: bool, force_opaque: bool) {
        queue.write_buffer(
            &self.output,
            0,
            bytemuck::bytes_of(&[
                white,
                f32::from(u8::from(pq)),
                f32::from(u8::from(force_opaque)),
                0.0,
            ]),
        );
    }

    pub(crate) fn present(&self, output: &wgpu::Texture, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("texture_copy"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output.create_view(&Default::default()),
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });

        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Handles copying from the [`CaptureState`] texture to the surface texture and the cpu
    /// This function is non-blocking and will send the data to the given sender when it's ready.
    /// Pass in the buffer returned from [`CaptureState::copy_textures`].
    /// Make sure to call this after the encoder has been submitted.
    pub fn read_screen_rgba(&self, buffer: wgpu::Buffer, callbacks: Vec<ScreenshotCallback>) {
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        let buffer = Arc::new(buffer);
        let buffer_clone = Arc::clone(&buffer);
        let buffer_slice = buffer_clone.slice(..);
        let format = self.texture.format();
        let tex_extent = self.texture.size();
        let padding = self.padding;
        let to_rgba = match format {
            // (an scRGB HDR surface, `Rgba16Float`, is linear half floats: read back as sRGB below,
            // with HDR values clipped)
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba16Float => [0, 1, 2, 3],
            wgpu::TextureFormat::Bgra8Unorm => [2, 1, 0, 3],
            _ => {
                log::error!(
                    "Screen can't be captured unless the surface format is Rgba8Unorm, Bgra8Unorm or Rgba16Float. Current surface format is {format:?}"
                );
                return;
            }
        };
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            if let Err(err) = result {
                log::error!("Failed to map buffer for reading: {err}");
                return;
            }
            let buffer_slice = buffer.slice(..);

            let mut pixels = Vec::with_capacity((tex_extent.width * tex_extent.height) as usize);
            let mapped_range = match buffer_slice.get_mapped_range() {
                Ok(range) => range,
                Err(err) => {
                    log::error!("Failed to get mapped range for reading: {err}");
                    return;
                }
            };
            for padded_row in mapped_range.chunks(padding.padded_bytes_per_row as usize) {
                let row = &padded_row[..padding.unpadded_bytes_per_row as usize];
                if format == wgpu::TextureFormat::Rgba16Float {
                    pixels.extend(row.chunks_exact(8).map(linear_f16_to_color32));
                    continue;
                }
                for color in row.chunks(4) {
                    pixels.push(epaint::Color32::from_rgba_premultiplied(
                        color[to_rgba[0]],
                        color[to_rgba[1]],
                        color[to_rgba[2]],
                        color[to_rgba[3]],
                    ));
                }
            }
            drop(mapped_range);
            buffer.unmap();

            let image = Arc::new(ColorImage::new(
                [tex_extent.width as usize, tex_extent.height as usize],
                pixels,
            ));
            for callback in callbacks {
                callback.complete(Arc::clone(&image));
            }
        });
    }
}

#[derive(Copy, Clone)]
struct BufferPadding {
    unpadded_bytes_per_row: u32,
    padded_bytes_per_row: u32,
}

/// One `Rgba16Float` pixel (little-endian, linear, premultiplied) as a gamma-encoded,
/// premultiplied [`epaint::Color32`]; values outside `0..=1` (HDR highlights / negative
/// wide-gamut channels) are clipped.
///
/// For nonzero alpha, unpremultiplies linear RGB by `a`, encodes to sRGB gamma, and
/// re-premultiplies by `a` via [`epaint::Color32::from`] so translucent captures stay accurate;
/// `a == 0` avoids division by zero (transparent black stays `[0, 0, 0, 0]` and additive RGB
/// follows `epaint`'s convention).
fn linear_f16_to_color32(px: &[u8]) -> epaint::Color32 {
    let channel = |i: usize| {
        let bits = px
            .get(i..i + 2)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let value = f16_to_f32(bits);
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        }
    };
    let [r, g, b, a] = [channel(0), channel(2), channel(4), channel(6)];
    epaint::Color32::from(epaint::Rgba::from_rgba_premultiplied(r, g, b, a))
}

/// The value of an IEEE 754 half float.
fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let frac = f32::from(h & 0x3ff);
    match exp {
        0 => sign * frac * 2f32.powi(-24),
        31 => {
            if frac == 0.0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

impl BufferPadding {
    fn new(width: u32, format: wgpu::TextureFormat) -> Self {
        let bytes_per_pixel = if format == wgpu::TextureFormat::Rgba16Float {
            8
        } else {
            core::mem::size_of::<u32>() as u32
        };
        let unpadded_bytes_per_row = width * bytes_per_pixel;
        let padded_bytes_per_row =
            wgpu::util::align_to(unpadded_bytes_per_row, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        Self {
            unpadded_bytes_per_row,
            padded_bytes_per_row,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn hdr_blit_preserves_highlights_and_encodes_pq_after_composition() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("request device");
        let size = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let mut scene = CaptureState::new(&device, size, wgpu::TextureFormat::Rgba16Float);
        let original_texture = scene.texture.clone();
        scene.update(&device, size);
        assert!(
            scene.texture == original_texture,
            "CaptureState::update with the same size must reuse the existing texture"
        );
        let mut output = CaptureState::new(&device, size, wgpu::TextureFormat::Rgba16Float);
        for (white, pq, force_opaque, clear_alpha, expected) in [
            (2.0, false, false, 0.25, [4.0, 2.0, 1.0, 0.25]),
            (2.0, false, true, 0.0, [4.0, 2.0, 1.0, 1.0]),
            (100.0, true, true, 0.0, [0.556326, 0.514262, 0.452572, 1.0]),
        ] {
            scene.set_output(&queue, white, pq, force_opaque);
            let mut encoder = device.create_command_encoder(&Default::default());
            let view = scene.texture.create_view(&Default::default());
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 2.0,
                            g: 1.0,
                            b: 0.5,
                            a: clear_alpha,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            }));
            scene.present(&output.texture, &mut encoder);
            let readback = output.copy_textures(&device, None, &mut encoder);
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                tx.send(r).expect("channel open");
            });
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("GPU poll succeeds");
            rx.recv()
                .expect("map callback runs")
                .expect("buffer maps cleanly");
            let data = readback
                .slice(..)
                .get_mapped_range()
                .expect("mapped range available");
            for (bytes, expected) in data.chunks_exact(2).zip(expected) {
                let value = f16_to_f32(u16::from_le_bytes([bytes[0], bytes[1]]));
                assert!(
                    (value - expected).abs() < 0.001,
                    "{value} vs {expected} (PQ {pq}, force_opaque {force_opaque})"
                );
            }
        }
    }

    #[test]
    fn half_floats_decode() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0x4c00), 16.0);
        assert_eq!(f16_to_f32(0xbc00), -1.0);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24), "smallest subnormal");
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
        assert!(f16_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn scrgb_pixels_read_back_as_srgb() {
        let px = |r: u16, g: u16, b: u16, a: u16| {
            [r, g, b, a]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        // SDR white, an HDR highlight (16.0, clipped) and black, all opaque
        assert_eq!(
            linear_f16_to_color32(&px(0x3c00, 0x4c00, 0x0000, 0x3c00)),
            epaint::Color32::from_rgba_premultiplied(255, 255, 0, 255)
        );
        // linear 0.5 is about 188 in sRGB
        assert_eq!(
            linear_f16_to_color32(&px(0x3800, 0x3800, 0x3800, 0x3c00)).r(),
            188
        );
        // 50%-transparent linear white (premultiplied 0.5, 0.5, 0.5, 0.5) unpremultiplies to 1.0
        // before sRGB encoding and re-premultiplies to ~128 (not gamma(0.5) = 188)
        assert_eq!(
            linear_f16_to_color32(&px(0x3800, 0x3800, 0x3800, 0x3800)),
            epaint::Color32::from_rgba_premultiplied(128, 128, 128, 128),
            "50%-transparent white must preserve premultiplied sRGB alpha"
        );
        // 50%-transparent linear-0.5 grey (premultiplied 0.25 = 0x3400, a = 0.5 = 0x3800):
        // unpremultiplied 0.5 -> sRGB 188 -> re-premultiplied by 0.5 -> 94
        assert_eq!(
            linear_f16_to_color32(&px(0x3400, 0x3400, 0x3400, 0x3800)),
            epaint::Color32::from_rgba_premultiplied(94, 94, 94, 128),
            "translucent mid-grey must unpremultiply before gamma encoding"
        );
        // translucent HDR highlight (2.0 = 0x4000, a = 0.5) clips to premultiplied sRGB white
        assert_eq!(
            linear_f16_to_color32(&px(0x4000, 0x3400, 0x0000, 0x3800)),
            epaint::Color32::from_rgba_premultiplied(128, 94, 0, 128),
            "translucent HDR highlights must clip without exceeding alpha"
        );
        // fully transparent black avoids 0/0 division
        assert_eq!(
            linear_f16_to_color32(&px(0x0000, 0x0000, 0x0000, 0x0000)),
            epaint::Color32::TRANSPARENT,
            "fully transparent black must stay transparent"
        );
        // NaN (0x7e00) and negative wide-gamut (-1.0 = 0xbc00) clamp safely to 0
        assert_eq!(
            linear_f16_to_color32(&px(0x7e00, 0xbc00, 0x0000, 0x3c00)),
            epaint::Color32::from_rgba_premultiplied(0, 0, 0, 255),
            "NaN and negative scRGB channels must clamp to zero"
        );
        // a short slice reads as missing channels instead of panicking
        assert_eq!(
            linear_f16_to_color32(&[0x00, 0x3c]),
            epaint::Color32::from_rgba_premultiplied(255, 0, 0, 0)
        );
    }

    #[test]
    fn padding_counts_eight_bytes_per_half_float_pixel() {
        let rgba8 = BufferPadding::new(10, wgpu::TextureFormat::Rgba8Unorm);
        let rgba16f = BufferPadding::new(10, wgpu::TextureFormat::Rgba16Float);
        assert_eq!(rgba8.unpadded_bytes_per_row, 40);
        assert_eq!(rgba16f.unpadded_bytes_per_row, 80);
        assert_eq!(
            rgba16f.padded_bytes_per_row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
            0
        );
    }
}
