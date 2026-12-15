// Modified from upstream egui-wgpu (storytold/egui@c4550042) for FilmCraft HDR display support
// (storytold/egui#101 + Windows DirectComposition / HDR headroom / premultiplied linear sRGB fixes).

use egui::ScreenshotCallback;
use epaint::ColorImage;
use std::sync::Arc;
use wgpu::{BindGroupLayout, MultisampleState, StoreOp};

/// One horizontal strip of a bounded screen-capture readback.
struct CaptureChunk {
    buffer: wgpu::Buffer,
    rows: u32,
}

/// Readback buffers covering a full [`CaptureState`] frame without exceeding the device's
/// `max_buffer_size` limit (a single buffer whenever the full frame fits, or bounded row strips
/// when e.g. an 8K `Rgba16Float` capture exceeds `max_buffer_size`).
pub struct CaptureReadback {
    format: wgpu::TextureFormat,
    extent: wgpu::Extent3d,
    padding: BufferPadding,
    chunks: Vec<CaptureChunk>,
}

/// Split `height` rows of `padded_bytes_per_row` bytes into chunks whose byte size never exceeds
/// `max_buffer_size`. Returns `None` if even a single row exceeds `max_buffer_size`.
fn chunk_row_counts(padded_bytes_per_row: u32, height: u32, max_buffer_size: u64) -> Option<Vec<u32>> {
    if height == 0 {
        return Some(Vec::new());
    }
    let row_bytes = u64::from(padded_bytes_per_row);
    if row_bytes == 0 || row_bytes > max_buffer_size {
        return None;
    }
    let max_rows = (max_buffer_size / row_bytes).min(u64::from(height)) as u32;
    let mut chunks = Vec::with_capacity(height.div_ceil(max_rows) as usize);
    let mut remaining = height;
    while remaining > 0 {
        let rows = remaining.min(max_rows);
        chunks.push(rows);
        remaining -= rows;
    }
    Some(chunks)
}

fn format_channel_order(format: wgpu::TextureFormat) -> Option<[usize; 4]> {
    match format {
        // (an scRGB HDR surface, `Rgba16Float`, is linear half floats: read back as sRGB below,
        // with HDR values clipped)
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba16Float => Some([0, 1, 2, 3]),
        wgpu::TextureFormat::Bgra8Unorm => Some([2, 1, 0, 3]),
        _ => None,
    }
}

fn decode_mapped_rows(
    mapped_range: &[u8],
    format: wgpu::TextureFormat,
    to_rgba: [usize; 4],
    padding: BufferPadding,
    pixels: &mut Vec<epaint::Color32>,
) {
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
}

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

        let padding = self.padding;
        let tex_extent = self.texture.size();
        let row_bytes = u64::from(padding.padded_bytes_per_row);
        let max_buffer_size = device.limits().max_buffer_size;
        let max_rows = if row_bytes > 0 {
            (max_buffer_size / row_bytes).clamp(1, u64::from(tex_extent.height)) as u32
        } else {
            tex_extent.height
        };
        if max_rows < tex_extent.height {
            log::error!(
                "Single-buffer screenshot ({}×{}, {:?}) needs {} bytes, exceeding device max_buffer_size ({}); clamping copy to {max_rows} rows (use copy_textures_bounded for full readback)",
                tex_extent.width,
                tex_extent.height,
                self.texture.format(),
                row_bytes.saturating_mul(u64::from(tex_extent.height)),
                max_buffer_size,
            );
        }
        let copy_extent = wgpu::Extent3d {
            height: max_rows,
            ..tex_extent
        };

        // It would be more efficient to reuse the Buffer, e.g. via some kind of ring buffer, but
        // for most screenshot use cases this should be fine. When taking many screenshots (e.g. for a video)
        // it might make sense to revisit this and implement a more efficient solution.
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("egui_screen_capture_buffer"),
            size: row_bytes.saturating_mul(u64::from(copy_extent.height)),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padding.padded_bytes_per_row),
                    rows_per_image: None,
                },
            },
            copy_extent,
        );

        if let Some(output) = output_frame {
            self.present(&output.texture, encoder);
        }
        buffer
    }

    /// Copies the [`CaptureState`] texture into one or more readback buffers bounded by
    /// `device.limits().max_buffer_size`, and presents to `output_frame` when provided.
    ///
    /// Uses a single buffer whenever the full frame fits, and splits into horizontal row strips
    /// when a large HDR capture (e.g. 8K `Rgba16Float`) exceeds `max_buffer_size`. Pass the
    /// returned [`CaptureReadback`] to [`CaptureState::read_screen_rgba_bounded`].
    pub fn copy_textures_bounded(
        &mut self,
        device: &wgpu::Device,
        output_frame: Option<&wgpu::SurfaceTexture>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Option<CaptureReadback> {
        self.copy_textures_with_limit(
            device,
            output_frame,
            encoder,
            device.limits().max_buffer_size,
        )
    }

    fn copy_textures_with_limit(
        &mut self,
        device: &wgpu::Device,
        output_frame: Option<&wgpu::SurfaceTexture>,
        encoder: &mut wgpu::CommandEncoder,
        max_buffer_size: u64,
    ) -> Option<CaptureReadback> {
        debug_assert!(
            output_frame.is_none_or(|frame| frame.texture.size() == self.texture.size()),
            "Texture sizes must match, `CaptureState::update` was probably not called"
        );

        let padding = self.padding;
        let tex_extent = self.texture.size();
        let format = self.texture.format();

        let Some(row_counts) =
            chunk_row_counts(padding.padded_bytes_per_row, tex_extent.height, max_buffer_size)
        else {
            log::error!(
                "Screen capture row ({} bytes for {}×{} {:?}) exceeds device max_buffer_size ({max_buffer_size})",
                padding.padded_bytes_per_row,
                tex_extent.width,
                tex_extent.height,
                format,
            );
            if let Some(output) = output_frame {
                self.present(&output.texture, encoder);
            }
            return None;
        };

        let mut chunks = Vec::with_capacity(row_counts.len());
        let mut row_offset = 0u32;
        for rows in row_counts {
            let size = u64::from(padding.padded_bytes_per_row) * u64::from(rows);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("egui_screen_capture_buffer"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: row_offset,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padding.padded_bytes_per_row),
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width: tex_extent.width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
            chunks.push(CaptureChunk { buffer, rows });
            row_offset += rows;
        }

        if let Some(output) = output_frame {
            self.present(&output.texture, encoder);
        }

        Some(CaptureReadback {
            format,
            extent: tex_extent,
            padding,
            chunks,
        })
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
        let extent = self.texture.size();
        self.read_screen_rgba_bounded(
            CaptureReadback {
                format: self.texture.format(),
                extent,
                padding: self.padding,
                chunks: vec![CaptureChunk {
                    buffer,
                    rows: extent.height,
                }],
            },
            callbacks,
        );
    }

    /// Reads back a [`CaptureReadback`] produced by [`CaptureState::copy_textures_bounded`] and
    /// delivers the assembled [`ColorImage`] to `callbacks`. Call after submitting the encoder.
    pub fn read_screen_rgba_bounded(
        &self,
        readback: CaptureReadback,
        callbacks: Vec<ScreenshotCallback>,
    ) {
        let CaptureReadback {
            format,
            extent: tex_extent,
            padding,
            mut chunks,
        } = readback;
        let Some(to_rgba) = format_channel_order(format) else {
            log::error!(
                "Screen can't be captured unless the surface format is Rgba8Unorm, Bgra8Unorm or Rgba16Float. Current surface format is {format:?}"
            );
            return;
        };

        if chunks.len() == 1
            && let Some(chunk) = chunks.pop()
        {
            #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
            let buffer = Arc::new(chunk.buffer);
            let buffer_clone = Arc::clone(&buffer);
            buffer_clone.slice(..).map_async(wgpu::MapMode::Read, move |result| {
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
                decode_mapped_rows(&mapped_range, format, to_rgba, padding, &mut pixels);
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
            return;
        }

        struct ChunkAssembly {
            strips: Vec<Option<Vec<epaint::Color32>>>,
            remaining: usize,
            failed: bool,
            callbacks: Option<Vec<ScreenshotCallback>>,
        }

        let chunk_count = chunks.len();
        if chunk_count == 0 {
            return;
        }
        let assembly = Arc::new(epaint::mutex::Mutex::new(ChunkAssembly {
            strips: vec![None; chunk_count],
            remaining: chunk_count,
            failed: false,
            callbacks: Some(callbacks),
        }));

        for (idx, chunk) in chunks.into_iter().enumerate() {
            #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
            let buffer = Arc::new(chunk.buffer);
            let buffer_clone = Arc::clone(&buffer);
            let assembly = Arc::clone(&assembly);
            let chunk_rows = chunk.rows;
            buffer_clone.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                let mut decoded = None;
                if let Err(err) = result {
                    log::error!("Failed to map capture chunk {idx} for reading: {err}");
                } else {
                    let slice = buffer.slice(..);
                    match slice.get_mapped_range() {
                        Ok(mapped_range) => {
                            let mut strip =
                                Vec::with_capacity((tex_extent.width * chunk_rows) as usize);
                            decode_mapped_rows(&mapped_range, format, to_rgba, padding, &mut strip);
                            drop(mapped_range);
                            buffer.unmap();
                            decoded = Some(strip);
                        }
                        Err(err) => {
                            log::error!("Failed to get mapped range for capture chunk {idx}: {err}");
                        }
                    }
                }

                let finished = {
                    let mut state = assembly.lock();
                    if let Some(strip) = decoded {
                        state.strips[idx] = Some(strip);
                    } else {
                        state.failed = true;
                    }
                    state.remaining = state.remaining.saturating_sub(1);
                    if state.remaining == 0 && !state.failed {
                        let mut pixels =
                            Vec::with_capacity((tex_extent.width * tex_extent.height) as usize);
                        let mut ok = true;
                        for strip in &mut state.strips {
                            if let Some(s) = strip.take() {
                                pixels.extend(s);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        ok.then(|| (pixels, state.callbacks.take().unwrap_or_default()))
                    } else {
                        None
                    }
                };

                if let Some((pixels, cbs)) = finished {
                    let image = Arc::new(ColorImage::new(
                        [tex_extent.width as usize, tex_extent.height as usize],
                        pixels,
                    ));
                    for callback in cbs {
                        callback.complete(Arc::clone(&image));
                    }
                }
            });
        }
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
            0,
            "padded bytes per row must stay aligned"
        );
    }

    #[test]
    fn chunk_row_counts_splits_8k_hdr_under_256_mib_and_keeps_small_single_buffer() {
        let max_buf = 256u64 * 1024 * 1024;
        // 8192×4320 Rgba16Float = 270 MiB -> must split into 2 chunks each <= 256 MiB.
        let hdr_8k = BufferPadding::new(8192, wgpu::TextureFormat::Rgba16Float);
        let chunks = chunk_row_counts(hdr_8k.padded_bytes_per_row, 4320, max_buf)
            .expect("8K HDR row fits in max_buffer_size");
        assert!(chunks.len() > 1, "8K Rgba16Float must split past 256 MiB limit: {chunks:?}");
        assert_eq!(
            chunks.iter().copied().sum::<u32>(),
            4320,
            "chunk row counts must sum to full image height"
        );
        for &rows in &chunks {
            assert!(
                u64::from(hdr_8k.padded_bytes_per_row) * u64::from(rows) <= max_buf,
                "each chunk must stay within max_buffer_size"
            );
        }

        // 3840×2160 Rgba16Float = ~63 MiB -> fits in one buffer (existing fast path).
        let hdr_4k = BufferPadding::new(3840, wgpu::TextureFormat::Rgba16Float);
        assert_eq!(
            chunk_row_counts(hdr_4k.padded_bytes_per_row, 2160, max_buf),
            Some(vec![2160]),
            "4K Rgba16Float must stay a single readback buffer"
        );

        // Single row larger than max_buffer_size fails gracefully instead of allocating invalid buffer.
        assert_eq!(
            chunk_row_counts(hdr_8k.padded_bytes_per_row, 10, 1024),
            None,
            "row larger than max_buffer_size must return None"
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn bounded_chunked_hdr_readback_matches_single_buffer_pixel_for_pixel() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("request device");
        let size = wgpu::Extent3d {
            width: 4,
            height: 6,
            depth_or_array_layers: 1,
        };
        let mut capture = CaptureState::new(&device, size, wgpu::TextureFormat::Rgba16Float);

        // Paint distinct linear RGBA16F rows through a render pass (CaptureState::texture carries
        // RENDER_ATTACHMENT | TEXTURE_BINDING | COPY_SRC without COPY_DST).
        let fill_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("test_fill_hdr_rows"),
            source: wgpu::ShaderSource::Wgsl(
                r"
@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    return vec4<f32>(pos[idx], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let y = u32(pos.y);
    if y == 0u { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }
    if y == 1u { return vec4<f32>(0.0, 1.0, 0.0, 1.0); }
    if y == 2u { return vec4<f32>(0.0, 0.0, 1.0, 1.0); }
    if y == 3u { return vec4<f32>(0.5, 0.5, 0.5, 1.0); }
    if y == 4u { return vec4<f32>(2.0, 0.5, 0.0, 1.0); }
    return vec4<f32>(0.5, 0.5, 0.5, 0.5);
}
"
                .into(),
            ),
        });
        let fill_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("test_fill_hdr_rows"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &fill_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &fill_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba16Float.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let expected = [
            epaint::Color32::from_rgba_premultiplied(255, 0, 0, 255),
            epaint::Color32::from_rgba_premultiplied(0, 255, 0, 255),
            epaint::Color32::from_rgba_premultiplied(0, 0, 255, 255),
            epaint::Color32::from_rgba_premultiplied(188, 188, 188, 255),
            epaint::Color32::from_rgba_premultiplied(255, 188, 0, 255),
            epaint::Color32::from_rgba_premultiplied(128, 128, 128, 128),
        ];

        // Force 3 chunks of 2 rows each by capping max_buffer_size to 2 padded rows.
        let limit = u64::from(capture.padding.padded_bytes_per_row) * 2;
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = capture.texture.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("test_fill_hdr_rows"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&fill_pipeline);
            pass.draw(0..3, 0..1);
        }
        let readback = capture
            .copy_textures_with_limit(&device, None, &mut encoder, limit)
            .expect("chunked readback succeeds");
        assert_eq!(readback.chunks.len(), 3, "6 rows at 2 rows/chunk must produce 3 chunks");
        queue.submit([encoder.finish()]);

        // Decode all 3 chunks on CPU directly via map_async + decode_mapped_rows (matching read_screen_rgba_bounded).
        let mut actual_pixels = Vec::with_capacity((size.width * size.height) as usize);
        let order = format_channel_order(readback.format).expect("Rgba16Float supported");
        for chunk in readback.chunks {
            let (tx, rx) = std::sync::mpsc::channel();
            chunk.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                tx.send(r).expect("channel open");
            });
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("GPU poll succeeds");
            rx.recv()
                .expect("map callback runs")
                .expect("chunk maps cleanly");
            let mapped = chunk
                .buffer
                .slice(..)
                .get_mapped_range()
                .expect("mapped range available");
            decode_mapped_rows(&mapped, readback.format, order, readback.padding, &mut actual_pixels);
            drop(mapped);
            chunk.buffer.unmap();
        }

        assert_eq!(actual_pixels.len(), 24, "all 4x6 pixels assembled");
        for (y, exp) in expected.iter().enumerate() {
            for x in 0..4 {
                assert_eq!(
                    actual_pixels[y * 4 + x],
                    *exp,
                    "chunked pixel mismatch at ({x}, {y})"
                );
            }
        }
    }
}
