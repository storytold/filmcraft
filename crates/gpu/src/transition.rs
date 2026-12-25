use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_render::transitions::wipe::HalftoneWipe;

pub(crate) struct TransitionStage {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Spreads a Push drawn in `drawn` over the gap between its samples (`transitions::smear`).
    smear: wgpu::RenderPipeline,
    smear_layout: wgpu::BindGroupLayout,
    drawn: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    uniform: wgpu::Buffer,
}

impl TransitionStage {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("transition"),
            source: wgpu::ShaderSource::Wgsl(include_str!("transition.wgsl").into()),
        });
        let stage = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("transition"),
                layout: None,
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: super::ACCUM_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let (pipeline, smear) = (stage("fs"), stage("smear"));
        let (layout, smear_layout) = (pipeline.get_bind_group_layout(0), smear.get_bind_group_layout(0));
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("transition-params"),
            size: std::mem::size_of::<[f32; 8]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { pipeline, layout, smear, smear_layout, drawn: None, uniform }
    }

    pub fn draw(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (canvas, load): (&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>),
        inputs: [&wgpu::TextureView; 2],
        size: (u32, u32),
        effect: &EffectInstance,
        (progress, scale, frames): (f32, f32, Option<f32>),
    ) {
        let progress = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
        let mut gap = None;
        let values = if effect.effect == "halftone_wipe" {
            let HalftoneWipe { spacing, radius, edge_half_width } = HalftoneWipe::new(effect, progress, scale);
            [size.0 as f32, size.1 as f32, progress, 1.0, spacing, radius, edge_half_width, 0.0]
        } else {
            let value = effect.param("direction").map(|p| &p.value).or_else(|| effect.def().and_then(|d| d.param("direction")).map(|p| &p.default));
            let direction = match value {
                Some(ParamValue::Choice(v)) => *v,
                _ => 0,
            };
            let (shutter, samples) = filmcraft_render::transitions::push_shutter(effect, progress, frames, size.0 as f32, size.1 as f32);
            gap = filmcraft_render::transitions::push_gap(effect, progress, frames, size.0 as f32, size.1 as f32);
            [size.0 as f32, size.1 as f32, progress, 0.0, direction as f32, gap.unwrap_or(0.0), shutter, samples as f32]
        };
        // Each draw submits before the next write, so queue order protects the shared buffer.
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&values.map(f32::to_le_bytes)));
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("transition"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(inputs[0]) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(inputs[1]) },
                wgpu::BindGroupEntry { binding: 2, resource: self.uniform.as_entire_binding() },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("transition") });
        // Where the samples land over a pixel apart, the Push is drawn on its own and then spread onto the canvas.
        let drawn =
            gap.is_some().then(|| super::GpuCompositor::target(device, &mut self.drawn, size.0, size.1, super::ACCUM_FORMAT, wgpu::TextureUsages::empty()));
        {
            let (view, load) = drawn.as_ref().map_or((canvas, load), |v| (v, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)));
            let mut pass = super::accum_pass(&mut encoder, view, load);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some(drawn) = &drawn {
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("transition-smear"),
                layout: &self.smear_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(drawn) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(drawn) },
                    wgpu::BindGroupEntry { binding: 2, resource: self.uniform.as_entire_binding() },
                ],
            });
            let mut pass = super::accum_pass(&mut encoder, canvas, load);
            pass.set_pipeline(&self.smear);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}
