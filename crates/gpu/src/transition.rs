use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_render::transitions::wipe::HalftoneWipe;

fn push_style(effect: &EffectInstance) -> (u32, f32) {
    let value = effect.param("direction").map(|p| &p.value).or_else(|| effect.def().and_then(|d| d.param("direction")).map(|p| effect.missing_value(p)));
    let direction = match value {
        Some(ParamValue::Choice(v)) => *v,
        _ => 0,
    };
    let blur = effect.f64_at("motion_blur", Default::default()) as f32;
    let blur = if blur.is_finite() { (blur / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    (direction, blur)
}

#[test]
fn push_uniforms_keep_the_saved_entry_side_and_blur() {
    let mut effect = filmcraft_project::find_effect("push").unwrap().instance();
    assert_eq!(push_style(&effect), (1, 0.26));
    effect.params.remove("direction");
    assert_eq!(push_style(&effect), (3, 0.26));
    effect.params.clear();
    assert_eq!(push_style(&effect), (3, 0.5));
}

pub(crate) struct TransitionStage {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
}

impl TransitionStage {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("transition"),
            source: wgpu::ShaderSource::Wgsl(include_str!("transition.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("transition"),
            layout: None,
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: super::ACCUM_FORMAT,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("transition-params"),
            size: std::mem::size_of::<[f32; 8]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { pipeline, layout, uniform }
    }

    pub fn draw(
        &self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (canvas, load): (&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>),
        inputs: [&wgpu::TextureView; 2],
        size: (u32, u32),
        effect: &EffectInstance,
        (progress, scale): (f32, f32),
    ) {
        let progress = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
        let values = if effect.effect == "halftone_wipe" {
            let HalftoneWipe { spacing, radius, edge_half_width } = HalftoneWipe::new(effect, progress, scale);
            [size.0 as f32, size.1 as f32, progress, 1.0, spacing, radius, edge_half_width, 0.0]
        } else {
            let (direction, blur) = push_style(effect);
            [size.0 as f32, size.1 as f32, progress, 0.0, direction as f32, blur, 0.0, 0.0]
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
        {
            let mut pass = super::accum_pass(&mut encoder, canvas, load);
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}
