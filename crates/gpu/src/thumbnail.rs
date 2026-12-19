//! Box-filter resident NV12 in linear light for small, opaque SDR thumbnails.
//! The caller checks project colour management before using this path.

use crate::{Nv12Textures, OUTPUT_FORMAT, poll_now};
use filmcraft_color::{ColorInfo, linear_to_srgb_u8_table, normalize_c, normalize_y, to_linear};
use filmcraft_frame::{PixelData, VideoFrame};
use std::sync::{Mutex, OnceLock};

const SHADER: &str = r#"
struct Tables {
    decode: array<f32,4096>,
    encode: array<f32,4096>,
    luma: array<f32,256>,
    chroma: array<vec4<f32>,256>,
    factor: vec4<f32>,
}
@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var uv_plane: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> lut: Tables;
@group(0) @binding(3) var dst: texture_storage_2d<rgba8unorm, write>;

fn quantize(v: vec3<f32>) -> vec3<u32> {
    return vec3<u32>(clamp(v, vec3(0.0), vec3(1.0)) * 4095.0 + vec3(0.5));
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(dst)) { return; }
    let size = textureDimensions(y_plane);
    let n = min(u32(lut.factor.x), max(size.x, size.y));
    var sum = vec3(0.0);
    for (var dy = 0u; dy < n; dy++) {
        for (var dx = 0u; dx < n; dx++) {
            let at = min(id.xy * n + vec2(dx, dy), size - vec2(1u));
            let y = lut.luma[u32(textureLoad(y_plane, at, 0).r * 255.0 + 0.5)];
            let uv = vec2<u32>(textureLoad(uv_plane, at / 2u, 0).rg * 255.0 + vec2(0.5));
            let cb = lut.chroma[uv.x].zw;
            let cr = lut.chroma[uv.y].xy;
            let code = quantize(vec3(y + cr.x, y - cr.y - cb.x, y + cb.y));
            sum += vec3(lut.decode[code.x], lut.decode[code.y], lut.decode[code.z]);
        }
    }
    let rgb = quantize(sum * (1.0 / f32(n * n)));
    textureStore(dst, id.xy, vec4(lut.encode[rgb.x], lut.encode[rgb.y], lut.encode[rgb.z], 1.0));
}
"#;

/// Each size retains only the most recent colour table, never a source frame.
pub struct Thumbnails {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: OnceLock<wgpu::ComputePipeline>,
    tables: [Mutex<Option<(ColorInfo, wgpu::Buffer)>>; 3],
}

impl Thumbnails {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self { device: device.clone(), queue: queue.clone(), pipeline: OnceLock::new(), tables: Default::default() }
    }

    fn checked<T>(&self, build: impl FnOnce() -> T) -> Option<T> {
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let internal = self.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let value = build();
        let errors = [poll_now(validation.pop()), poll_now(internal.pop()), poll_now(oom.pop())];
        if errors.iter().any(|e| !matches!(e, Some(None))) {
            log::warn!("GPU thumbnail unavailable: {errors:?}");
            return None;
        }
        Some(value)
    }

    fn pipeline(&self) -> Option<&wgpu::ComputePipeline> {
        if let Some(pipeline) = self.pipeline.get() {
            return Some(pipeline);
        }
        // A temporary allocation failure must not disable later thumbnails.
        let pipeline = self.checked(|| {
            let label = Some("FilmCraft NV12 thumbnail");
            let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor { label, source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label,
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        })?;
        Some(self.pipeline.get_or_init(|| pipeline))
    }

    fn table(&self, info: ColorInfo, n: usize) -> Option<wgpu::Buffer> {
        let slot = match n {
            4 => 0,
            8 => 1,
            16 => 2,
            _ => return None,
        };
        let mut cache = self.tables[slot].lock().ok()?;
        if let Some((key, buffer)) = cache.as_ref()
            && *key == info
        {
            return Some(buffer.clone());
        }
        // Match VideoFrame::convert_region, including its 12-bit transfer lookup.
        // Precompute chroma products to keep the shader from fusing multiply-adds.
        let (kr, kb) = info.matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let (r, b) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
        let mut values = Vec::with_capacity(2 * 4096 + 5 * 256 + 4);
        values.extend((0..4096).map(|i| to_linear(i as f32 / 4095.0, info.transfer)));
        values.extend(linear_to_srgb_u8_table().iter().map(|&v| f32::from(v) / 255.0));
        values.extend((0..256).map(|i| normalize_y(i, 8, info.range)));
        for i in 0..256 {
            let c = normalize_c(i, 8, info.range);
            values.extend([r * c, r * kr / kg * c, b * kb / kg * c, b * c]);
        }
        values.extend([n as f32, 0.0, 0.0, 0.0]);
        let bytes = bytemuck::cast_slice(&values);
        let buffer = self.checked(|| {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("FilmCraft thumbnail colour tables"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&buffer, 0, bytes);
            buffer
        })?;
        *cache = Some((info, buffer.clone()));
        Some(buffer)
    }

    /// Enqueue an opaque sRGB tile for egui at `frame.decimated_size(n)`.
    /// Unsupported factors, foreign planes and device errors return `None`.
    pub fn render(&self, frame: &VideoFrame, n: usize) -> Option<wgpu::TextureView> {
        let PixelData::Nv12(surface) = &frame.data else { return None };
        if !matches!(n, 4 | 8 | 16) || frame.width == 0 || frame.height == 0 {
            return None;
        }
        let planes = surface.textures().downcast_ref::<Nv12Textures>()?;
        let (y, uv) = (planes.y.texture(), planes.uv.texture());
        if planes.device != self.device || y.width() != frame.width || y.height() != frame.height {
            return None;
        }
        // The views can reference one multi-planar texture or two split textures.
        let native = y.format() == wgpu::TextureFormat::NV12 && y == uv;
        let split = y.format() == wgpu::TextureFormat::R8Unorm
            && uv.format() == wgpu::TextureFormat::Rg8Unorm
            && uv.width() == frame.width.div_ceil(2)
            && uv.height() == frame.height.div_ceil(2);
        if !native && !split {
            return None;
        }
        let pipeline = self.pipeline()?;
        let table = self.table(frame.color, n)?;
        let (w, h) = frame.decimated_size(n);
        let (width, height) = (w as u32, h as u32);
        let label = Some("FilmCraft thumbnail");
        let tile = self.checked(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label,
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        })?;
        self.checked(|| {
            let view = tile.create_view(&Default::default());
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&planes.y) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&planes.uv) },
                    wgpu::BindGroupEntry { binding: 2, resource: table.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view) },
                ],
            });
            let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label, timestamp_writes: None });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
            }
            self.queue.submit([encoder.finish()]);
            view
        })
    }
}

/// A background worker borrows only immutable monitor pipelines. It has its
/// own output, uniforms and command submissions, and never pins decoded frames.
pub struct Posters(crate::GpuCompositor);

impl crate::GpuCompositor {
    pub fn posters(&self) -> Posters {
        let mut programs = self.shared_programs();
        programs.final_pipeline = self.poster_pipeline.clone();
        Posters(Self::from_programs(programs))
    }
}

impl Posters {
    /// Return the small sequence image over black with its original alpha.
    /// The output belongs to this compositor, so copy it before the next job.
    pub fn render(&mut self, plan: &crate::FramePlan) -> Option<(u32, u32, Vec<u8>)> {
        let crate::FramePlan::Layers { width, height, layers } = plan else { return None };
        let c = &mut self.0;
        if *width == 0
            || *height == 0
            || width.saturating_mul(*height) > 256 * 256
            || (*width).max(*height) > c.device.limits().max_texture_dimension_2d as usize
            || layers.is_empty()
        {
            return None;
        }
        // The small final image does not bound a scaled or cropped source.
        // Reuse the monitor's existing programs only for small working sets.
        let mut remaining = 512_u32 * 512;
        for layer in layers {
            let PixelData::Nv12(surface) = &layer.frame.data else { return None };
            if let Some(fx) = &layer.fx {
                c.fx.as_ref()?;
                if fx.size.0.max(fx.size.1) > c.device.limits().max_texture_dimension_2d {
                    return None;
                }
                remaining = remaining.checked_sub(fx.size.0.checked_mul(fx.size.1)?)?;
            }
            if surface.textures().downcast_ref::<Nv12Textures>()?.device != c.device {
                return None;
            }
        }
        let (view, (w, h)) = c.composite(plan);
        c.uploads.clear();
        let px = crate::thumbnail_rgba(&c.device, &c.queue, &view, w, h)?;
        Some((w, h, px))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_color::{Matrix, Range, Transfer, linear_to_srgb_u8};
    use filmcraft_frame::{Chroma, Nv12Surface};
    use std::sync::Arc;

    #[derive(Debug)]
    struct Resident(Nv12Textures);

    impl Nv12Surface for Resident {
        fn textures(&self) -> &dyn std::any::Any {
            &self.0
        }

        fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
            panic!("thumbnail requested full CPU planes")
        }
    }

    #[test]
    fn resident_thumbnail_matches_linear_box_filter_and_never_downloads_the_source() {
        let Some((device, queue)) = crate::blend_tests::device() else { return };
        let mut gpu = crate::GpuCompositor::new(&device, &queue);
        let thumbnails = Thumbnails::new(&device, &queue);
        // Generated NV12 ramps exercise 65-wide rows, incomplete boxes and
        // factors larger than the short side or both sides of the picture.
        for (width, height) in [(262, 14), (6, 2)] {
            let pixels = (width * height) as usize;
            let ramp = |len, step| (0..len).map(|i: usize| i.wrapping_mul(step) as u8).collect::<Vec<_>>();
            let y = ramp(pixels, 37);
            let u = ramp(pixels / 4, 17);
            let v = ramp(pixels / 4, 131);
            let uv = u.iter().zip(&v).flat_map(|(&a, &b)| [a, b]).collect::<Vec<_>>();
            let surface = Arc::new(Resident(Nv12Textures {
                device: device.clone(),
                y: gpu.plane_texture(width, height, wgpu::TextureFormat::R8Unorm, &y, 1),
                uv: gpu.plane_texture(width / 2, height / 2, wgpu::TextureFormat::Rg8Unorm, &uv, 2),
            }));
            let mut frame = VideoFrame { width, height, data: PixelData::Nv12(surface), color: ColorInfo::REC709, par: (1, 1), pts: Default::default() };
            // The background renderer must use its own canvas and let go of
            // every source after returning the small image to the project bin.
            let layer = crate::PlanLayer::new(Arc::new(frame.clone()), filmcraft_geom::Affine::IDENTITY, 1.0, crate::Blend::Normal);
            let plan = crate::FramePlan::Layers { width: width as usize, height: height as usize, layers: vec![layer] };
            gpu.composite(&plan);
            let expected = gpu.read_output().expect("monitor pixels");
            let mut posters = gpu.posters();
            assert_eq!(posters.render(&plan).expect("sequence poster"), expected);
            assert!(posters.0.uploads.is_empty());
            if gpu.fx.is_some() {
                let mut adjusted = plan.clone();
                if let crate::FramePlan::Layers { layers, .. } = &mut adjusted {
                    layers[0].fx = Some(Arc::new(filmcraft_render::plan::LayerFx {
                        size: (width, height),
                        decimation: 1,
                        turns: 0,
                        ops: vec![filmcraft_render::gpufx::FxOp::HFlip],
                    }));
                }
                let flipped = posters.render(&adjusted).expect("existing GPU layer stage");
                assert_ne!(flipped, expected);
                assert_eq!(gpu.read_output().expect("unmodified monitor"), expected);
                gpu.composite(&adjusted);
                assert_eq!(flipped, gpu.read_output().expect("same adjustment on monitor"));
            } else {
                assert_eq!(gpu.read_output().expect("monitor still present"), expected);
            }
            let planes = [Arc::new(y), Arc::new(u), Arc::new(v)];
            // The sequence canvas is larger than the clip. Compare a translated,
            // partially transparent resident layer against the CPU poster and
            // verify that the monitor remains opaque over the uncovered area.
            let poster = |source| crate::FramePlan::Layers {
                width: width as usize + 2,
                height: height as usize + 2,
                layers: vec![crate::PlanLayer::new(Arc::new(source), filmcraft_geom::Affine::translate(1.0, 1.0), 0.6, crate::Blend::Normal)],
            };
            let partial = poster(frame.clone());
            let reference = poster(VideoFrame { data: PixelData::Yuv8 { planes: planes.clone(), chroma: Chroma::C420, alpha: None }, ..frame.clone() });
            let expected = filmcraft_render::plan::execute_cpu(&reference).over_black_with_alpha_rgba8();
            let actual = posters.render(&partial).expect("translated poster").2;
            assert_eq!(actual.len(), expected.len());
            assert!(actual.as_chunks::<4>().0.iter().zip(expected.as_chunks::<4>().0).all(|(a, b)| a[3].abs_diff(b[3]) <= 1));
            gpu.composite(&partial);
            assert!(gpu.read_output().unwrap().2.as_chunks::<4>().0.iter().all(|p| p[3] == 255));

            assert!(thumbnails.render(&frame, 2).is_none());
            for (matrix, range, transfer) in [
                (Matrix::Bt709, Range::Limited, Transfer::Bt709),
                (Matrix::Bt601, Range::Full, Transfer::Srgb),
                (Matrix::Bt2020Ncl, Range::Limited, Transfer::Linear),
            ] {
                frame.color = ColorInfo { matrix, range, transfer, ..ColorInfo::REC709 };
                let cpu = VideoFrame { data: PixelData::Yuv8 { planes: planes.clone(), chroma: Chroma::C420, alpha: None }, ..frame.clone() };
                for n in [4, 8, 16] {
                    let view = thumbnails.render(&frame, n).expect("resident thumbnail");
                    let (w, h, linear) = cpu.to_linear_f32_decimated(n);
                    let actual = crate::thumbnail_rgba(&device, &queue, &view, w as u32, h as u32).unwrap();
                    let expected: Vec<_> = linear.into_iter().map(linear_to_srgb_u8).collect();
                    assert_eq!(actual, expected, "{width}×{height}, factor {n}, {matrix:?} {range:?}");
                }
            }
        }
    }
}
