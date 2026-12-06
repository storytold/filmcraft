//! GPU-resident trace images for the Video Scopes and Reference panels.
//! The numeric scope/automation API continues to use the count grids in `filmcraft_scopes`.

mod signal;
pub use signal::SignalTexture;

/// The display-encoded premultiplied scope image registered with the UI renderer.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

use crate::{BINS, MAX_H, MAX_W, ParadeType, Params, ScopeKind, VECTOR_EXTENT, WaveformType};

#[derive(Clone, Copy, Debug)]
pub struct ScopeSettings {
    pub kind: ScopeKind,
    pub waveform: WaveformType,
    pub parade: ParadeType,
    pub params: Params,
    pub gain: f32,
    /// Plot SDR code values on the PQ levels axis. The vectorscopes always use the input signal.
    pub sdr_to_pq: bool,
}

/// Premultiplied display-encoded RGBA8. The caller can keep the UI registration while its size is unchanged.
pub struct ScopeTexture {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

pub struct GpuScopes {
    layout: wgpu::BindGroupLayout,
    columns: wgpu::ComputePipeline,
    accumulate: wgpu::ComputePipeline,
    paint: wgpu::ComputePipeline,
    uniforms: wgpu::Buffer,
    scratch: wgpu::Buffer,
}

impl GpuScopes {
    pub fn new(device: &wgpu::Device) -> Option<Self> {
        let limits = device.limits();
        if limits.max_compute_invocations_per_workgroup < 64
            || limits.max_compute_workgroup_size_x < 64
            || limits.max_compute_workgroup_size_y < 8
            || limits.max_compute_workgroup_storage_size < 4096
            || limits.max_storage_textures_per_shader_stage == 0
            || limits.max_storage_buffers_per_shader_stage == 0
        {
            return None;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video scopes"),
            source: wgpu::ShaderSource::Wgsl(include_str!("gpu/scopes.wgsl").into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, ty, visibility: wgpu::ShaderStages::COMPUTE, count: None };
        let buffer = |ty| wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video scopes"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: OUTPUT_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                entry(2, buffer(wgpu::BufferBindingType::Uniform)),
                entry(3, buffer(wgpu::BufferBindingType::Storage { read_only: false })),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video scopes"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Some(Self {
            columns: pipeline("columns"),
            accumulate: pipeline("accumulate"),
            paint: pipeline("paint"),
            layout,
            uniforms: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("video scope settings"),
                size: 96,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            scratch: scratch_buffer(device, 4),
        })
    }

    /// Sample input texels in their original code space. Accepts the compositor's RGBA8 view
    /// or a floating-point signal texture. Returns false for sizes outside the device or panel limits.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        input: &wgpu::TextureView,
        input_size: (u32, u32),
        settings: ScopeSettings,
        output: &mut Option<ScopeTexture>,
    ) -> bool {
        let (w, h) = input_size;
        if w == 0 || h == 0 || w > input.texture().width() || h > input.texture().height() {
            return false;
        }
        let step = (w.div_ceil(MAX_W as u32), h.div_ceil(MAX_H as u32));
        let (sw, sh) = (w.div_ceil(step.0), h.div_ceil(step.1));
        let p = settings.params;
        // IDs select the corresponding signal/paint branches in scopes.wgsl.
        let (mode, traces) = match settings.kind {
            ScopeKind::Waveform => match settings.waveform {
                WaveformType::Rgb => (0u32, 3),
                WaveformType::Luma => (1, 1),
                WaveformType::Yc => (2, 2),
                WaveformType::YcNoChroma => (3, 1),
            },
            ScopeKind::Parade => match settings.parade {
                ParadeType::Rgb => (4, 3),
                ParadeType::Yuv => (5, 3),
                ParadeType::RgbWhite => (6, 4),
            },
            ScopeKind::Histogram => (7, 3),
            ScopeKind::VectorscopeYuv => (8, 1),
            ScopeKind::VectorscopeHls => (9, 1),
        };
        let gap = (sw / 24).max(2);
        let (ow, oh, words) = match settings.kind {
            ScopeKind::Waveform | ScopeKind::Parade => {
                if p.rows > 256 {
                    return false;
                } // Four traces share the workgroup's 1024 bins.
                let width = if settings.kind == ScopeKind::Parade { sw * traces + gap * (traces - 1) } else { sw };
                (width, p.rows.max(2) as u32, 1)
            }
            ScopeKind::Histogram => (BINS as u32, BINS as u32, 3 * BINS as u64 + 1),
            ScopeKind::VectorscopeYuv | ScopeKind::VectorscopeHls => {
                let Ok(n) = u32::try_from(p.vector_size.max(2)) else { return false };
                (n, n, u64::from(n) * u64::from(n) + 1)
            }
        };
        let limits = device.limits();
        if ow.max(oh) > limits.max_texture_dimension_2d
            || words > limits.max_storage_buffer_binding_size / 4
            || words > limits.max_buffer_size / 4
            || sw.max(ow.div_ceil(8)).max(oh.div_ceil(8)) > limits.max_compute_workgroups_per_dimension
        {
            return false;
        }
        let bytes = words * 4;
        if self.scratch.size() < bytes {
            self.scratch = scratch_buffer(device, bytes);
        }
        if output.as_ref().is_none_or(|o| (o.texture.width(), o.texture.height()) != (ow, oh)) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video scope image"),
                size: wgpu::Extent3d { width: ow, height: oh, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            *output = Some(ScopeTexture { texture, view });
        }
        let Some(out) = output.as_ref() else { return false };
        let (kr, kb) = p.matrix.kr_kb();
        let (lo, hi) = p.range();
        let (tint_r, tint_b) = crate::Matrix::Bt709.kr_kb();
        let settings_words = [
            sw,
            sh,
            step.0,
            step.1,
            mode,
            traces,
            ow,
            oh,
            u32::from(p.clamp),
            u32::from(settings.sdr_to_pq && mode < 8),
            gap,
            0,
            kr.to_bits(),
            (1.0 - kr - kb).to_bits(),
            kb.to_bits(),
            crate::red_angle(p.matrix).to_bits(),
            settings.gain.to_bits(),
            lo.to_bits(),
            hi.to_bits(),
            VECTOR_EXTENT.to_bits(),
            tint_r.to_bits(),
            tint_b.to_bits(),
            0,
            0,
        ];
        queue.write_buffer(&self.uniforms, 0, bytemuck::cast_slice(&settings_words));
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video scope frame"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(input) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&out.view) },
                wgpu::BindGroupEntry { binding: 2, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.scratch.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("video scopes") });
        if mode >= 7 {
            encoder.clear_buffer(&self.scratch, 0, Some(bytes));
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("video scopes"), timestamp_writes: None });
            pass.set_bind_group(0, &group, &[]);
            if mode < 7 {
                pass.set_pipeline(&self.columns);
                pass.dispatch_workgroups(sw, 1, 1);
            } else {
                pass.set_pipeline(&self.accumulate);
                pass.dispatch_workgroups(sw, 1, 1);
                pass.set_pipeline(&self.paint);
                pass.dispatch_workgroups(ow.div_ceil(8), oh.div_ceil(8), 1);
            }
        }
        queue.submit([encoder.finish()]);
        true
    }
}

fn scratch_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("video scope counts"),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}
