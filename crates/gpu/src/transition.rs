use std::collections::HashMap;

use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_render::transitions::wipe::HalftoneWipe;

/// The parameters of one transition stage pass (Push, Halftone Wipe, Lens Blur, Blur Dissolve,
/// Flare, Zoom Blur, Directional Blur, Cross Zoom, Whip, Radial Blur or Earthquake).
#[derive(Clone, Copy)]
pub(crate) struct TransitionDraw<'a> {
    pub effect: &'a EffectInstance,
    pub progress: f32,
    pub scale: f32,
}

/// The Zoom Blur uniform slots: centre in working pixels and strength as 0..1,
/// computed exactly as the CPU does (centre non-finite components fall back to the frame
/// centre, non-finite strength to 0.0).
fn zoom_blur_params(effect: &EffectInstance, scale: f32, size: (u32, u32)) -> (f32, f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (wf, hf) = (size.0 as f32, size.1 as f32);
    let (cx, cy) = match effect.param("center").map(|p| p.value.clone()).or_else(|| effect.def().and_then(|d| d.param("center")).map(|p| p.default.clone())) {
        Some(ParamValue::Vec2(v)) => (if v.x.is_finite() { v.x as f32 * scale } else { wf / 2.0 }, if v.y.is_finite() { v.y as f32 * scale } else { hf / 2.0 }),
        _ => (wf / 2.0, hf / 2.0),
    };
    let strength = {
        let v = effect.f64_at("strength", filmcraft_time::Tick::ZERO) as f32;
        let v = if v.is_finite() { v } else { 0.0 };
        v / 100.0
    };
    (cx, cy, strength)
}

/// The angle parameter, clamped to 0.0 when non-finite — shared by Flare (packed raw as
/// degrees) and Directional Blur (precomputed in Rust from it).
fn angle_of(effect: &EffectInstance) -> f32 {
    let v = effect.f64_at("angle", filmcraft_time::Tick::ZERO) as f32;
    if v.is_finite() { v } else { 0.0 }
}

/// The Flare uniform slots: the amount as 0..1 and the linearized colour, read the same
/// as the CPU does (a non-finite amount becomes 0.0, a missing colour the default one).
fn flare_params(effect: &EffectInstance) -> (f32, [f32; 3]) {
    let amount = {
        let v = effect.f64_at("amount", filmcraft_time::Tick::ZERO) as f32;
        (if v.is_finite() { v } else { 0.0 }) / 100.0
    };
    let colour = {
        let raw = effect.param("color").map(|p| p.value.clone()).or_else(|| effect.def().and_then(|d| d.param("color")).map(|p| p.default.clone()));
        let raw = match raw {
            Some(ParamValue::Color(c)) => c,
            _ => [1.0; 4],
        };
        let lin = |v: f32| filmcraft_color::srgb_to_linear(v.clamp(0.0, 1.0));
        [lin(raw[0]), lin(raw[1]), lin(raw[2])]
    };
    (amount, colour)
}

/// The Cross Zoom uniform slots: the strength as 0..1 and the centre in working pixels,
/// read the same as the CPU does (a non-finite strength becomes 0.0, centre non-finite components
/// fall back to the frame centre).
fn cross_zoom_params(effect: &EffectInstance, scale: f32, size: (u32, u32)) -> (f32, f32, f32) {
    let strength = {
        let v = effect.f64_at("strength", filmcraft_time::Tick::ZERO) as f32;
        if v.is_finite() { v / 100.0 } else { 0.0 }
    };
    // Centre parameter: working-image pixels; NaN components fall back to the frame centre.
    let center = effect.param("center").map(|p| p.value.clone()).or_else(|| effect.def().and_then(|d| d.param("center")).map(|p| p.default.clone()));
    let (cx, cy) = match center {
        Some(ParamValue::Vec2(v)) => {
            let x = if v.x.is_finite() { v.x as f32 * scale } else { size.0 as f32 / 2.0 };
            let y = if v.y.is_finite() { v.y as f32 * scale } else { size.1 as f32 / 2.0 };
            (x, y)
        }
        _ => (size.0 as f32 / 2.0, size.1 as f32 / 2.0),
    };
    (strength, cx, cy)
}

/// The Whip uniform slot: the blur fraction, read the same as the CPU does (a fraction
/// 0..1 of the travel, no clamp — the CPU does the same); the shader multiplies it by the bell
/// curve and the travel.
fn whip_blur_of(effect: &EffectInstance) -> f32 {
    let v = effect.f64_at("blur", filmcraft_time::Tick::ZERO) as f32;
    if v.is_finite() { v / 100.0 } else { 0.0 }
}

/// The Radial Blur uniform slots: the angle in degrees and the centre in working
/// pixels, read the same as the CPU does (a non-finite angle becomes 0.0, centre components fall
/// back to the frame centre when missing or non-finite).
fn radial_blur_params(effect: &EffectInstance, scale: f32, size: (u32, u32)) -> (f32, f32, f32) {
    // The CPU reads angle (radians derived as num*to_radians, non-finite -> 0) and a
    // center in working pixels (finite components scaled, NaN components = frame centre).
    let angle = {
        let v = effect.f64_at("angle", filmcraft_time::Tick::ZERO) as f32;
        if v.is_finite() { v } else { 0.0 }
    };
    let value = effect.param("center").map(|p| p.value.clone()).or_else(|| effect.def().and_then(|d| d.param("center")).map(|p| p.default.clone()));
    let (nx, ny) = match value {
        Some(ParamValue::Vec2(v)) => (v.x, v.y),
        _ => (f64::NAN, f64::NAN),
    };
    let cx = if nx.is_finite() { nx as f32 * scale } else { size.0 as f32 * 0.5 };
    let cy = if ny.is_finite() { ny as f32 * scale } else { size.1 as f32 * 0.5 };
    (angle, cx, cy)
}

/// The Earthquake uniform slots: the shake in working pixels, the derived rotation,
/// the seed, the sample count and the shutter fraction — the same maths as
/// crates/render/src/transitions/grunge.rs `earthquake`.
fn earthquake_params(effect: &EffectInstance, scale: f32, size: (u32, u32)) -> (f32, f32, f32, u32, f32) {
    // Same maths as crates/render/src/transitions/grunge.rs `earthquake`: shake is a
    // pixel parameter in working-image pixels; rot is derived once from shake and the
    // working width (the CPU recomputes it per sample, with the same inputs).
    let shake = effect.f64_at("shake", filmcraft_time::Tick::ZERO) as f32;
    let shake = if shake.is_finite() { shake.max(0.0) } else { 0.0 } * scale;
    let seed = effect.f64_at("seed", filmcraft_time::Tick::ZERO) as f32;
    let seed = if seed.is_finite() { seed.max(0.0) } else { 0.0 };
    let mb = effect.f64_at("motion_blur", filmcraft_time::Tick::ZERO) as f32;
    let mb = if mb.is_finite() { (mb / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    let (shutter, count) = if mb <= 0.0 {
        (0.0, 1u32)
    } else {
        let count = (mb * 12.0).ceil() as u32;
        ((0.03 * mb), count.clamp(2, 12))
    };
    let rot = 0.04 * shake / (size.0 as f32).max(1.0) * 10.0;
    (shake, seed, rot, count, shutter)
}

/// The Earthquake uniform slots.
fn earthquake_slots((shake, seed, rot, count, shutter): (f32, f32, f32, u32, f32)) -> [f32; 9] {
    [shake, seed, 0.0, 0.0, 0.0, 0.0, rot, count as f32, shutter]
}

/// The Radial Blur uniform slots.
fn radial_blur_slots(blur: f32, (angle, cx, cy): (f32, f32, f32)) -> [f32; 9] {
    [blur, angle, cx, cy, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Whip uniform slots.
fn whip_slots(direction: u32, blur: f32) -> [f32; 9] {
    [blur, direction as f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Push uniform slots: motion blur in slot 3, direction in slot 4.
fn push_slots(direction: u32, blur: f32) -> [f32; 9] {
    [blur, direction as f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Lens Blur uniform slots.
fn lens_blur_slots(direction: u32, radius: f32) -> [f32; 9] {
    [radius, direction as f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The smoothstep the CPU's `blur_dissolve` uses (crates/render/src/transitions.rs).
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The Blur Dissolve side sigmas and the lerp factor in working pixels — the CPU's maths exactly
/// (crates/render/src/transitions/dissolve.rs): sigma = blur * scale * 0.5,
/// `sa = sigma * smoothstep(0.0, 0.6, p)`, `sb = sigma * (1.0 - smoothstep(0.4, 1.0, p))`,
/// `k = smoothstep(0.25, 0.75, p)`. The sides are blurred only while they still take part in the
/// blend (side A while `k < 1.0`, side B while `k > 0.0`). A non-finite blur reads as 0.0 and a
/// non-finite/non-positive scale as 1.0, as the CPU does.
pub(crate) fn blur_dissolve_sides(effect: &EffectInstance, progress: f32, scale: f32) -> (f32, f32, f32) {
    let v = effect.f64_at("blur", filmcraft_time::Tick::ZERO) as f32;
    let v = if v.is_finite() { v } else { 0.0 };
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let sigma = v.max(0.0) * scale * 0.5;
    let p = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
    let k = smoothstep(0.25, 0.75, p);
    (sigma * smoothstep(0.0, 0.6, p), sigma * (1.0 - smoothstep(0.4, 1.0, p)), k)
}

/// The box radii one Gaussian pass runs for one axis of `length` pixels at `sigma` — the same
/// numbers `filmcraft_render::effects::gaussian_boxes` yields for the same inputs (replicated
/// from it: a sigma past `length.max(8) * 2.0` is capped, and below 0.3 there
/// is no blur at all), plus the 3-pass budget the CPU runs per axis.
pub(crate) fn gaussian_radii(length: u32, sigma: f32) -> Vec<u32> {
    let sigma = if sigma.is_finite() { sigma.min(length.max(8) as f32 * 2.0) } else { 0.0 };
    if sigma <= 0.3 {
        return Vec::new();
    }
    let wideal = ((12.0 * sigma * sigma / 3.0) + 1.0).sqrt();
    let mut wl = wideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let mideal = (12.0 * sigma * sigma - (3 * wl * wl) as f32 - 4.0 * 3.0 * wl as f32 - 3.0 * 3.0) / (-4.0 * wl as f32 - 4.0);
    let m = mideal.round() as i32;
    (0..3).map(|i| (((if i < m { wl } else { wu }) - 1) / 2).max(0) as usize).map(|r| r.min(u32::MAX as usize) as u32).collect()
}

/// The Blur Dissolve uniform slots.
fn blur_dissolve_slots(direction: u32, sigma: f32) -> [f32; 9] {
    [sigma, direction as f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Flare uniform slots: angle packed raw (degrees) in slot 6, amount in slot 5.
fn flare_slots(direction: u32, angle: f32, amount: f32, colour: [f32; 3]) -> [f32; 9] {
    [0.0, direction as f32, amount, angle, 0.0, 0.0, colour[0], colour[1], colour[2]]
}

/// The Zoom Blur uniform slots.
fn zoom_blur_slots(blur: f32, (cx, cy, strength): (f32, f32, f32)) -> [f32; 9] {
    [blur, cx, cy, strength, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Directional Blur uniform slots.
fn directional_slots(direction: u32, len_base: f32, dx: f32, dy: f32) -> [f32; 9] {
    [len_base, direction as f32, dx, dy, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Cross Zoom uniform slots.
fn cross_zoom_slots((strength, cx, cy): (f32, f32, f32)) -> [f32; 9] {
    [strength, cx, cy, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The Halftone Wipe uniform slots.
fn halftone_wipe_slots(effect: &EffectInstance, progress: f32, scale: f32) -> [f32; 9] {
    let HalftoneWipe { spacing, radius, edge_half_width } = HalftoneWipe::new(effect, progress, scale);
    [0.0, spacing, radius, edge_half_width, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// The uniform array of one transition pass: size, progress, then the transition's own values — Push's
/// motion blur, Halftone Wipe's spacing/radius/edge, the Lens Blur radius, Blur Dissolve's sigma,
/// Directional Blur's line length and direction, Flare's angle/amount/colour, Zoom Blur's
/// centre/strength, Cross Zoom's strength/centre, Whip's blur, Radial
/// Blur's angle/centre or Earthquake's shake/seed/rotation/count/shutter.
fn transition_uniform_values(effect: &EffectInstance, progress: f32, scale: f32, size: (u32, u32)) -> [f32; 12] {
    let value = effect.param("direction").map(|p| p.value.clone()).or_else(|| effect.def().and_then(|d| d.param("direction")).map(|p| p.default.clone()));
    let direction = match value {
        Some(ParamValue::Choice(v)) => v,
        _ => 0,
    };
    let blur = effect.f64_at("motion_blur", filmcraft_time::Tick::ZERO) as f32;
    let blur = if blur.is_finite() { (blur / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    // Flare is resolution-independent; the angle (degrees) and the linearized colour are shared.
    let angle = angle_of(effect);
    let rad = angle.to_radians();
    let (dx, dy) = (rad.sin(), -rad.cos());
    // The CPU clamps a non-finite / non-positive scale to 1.0; pixel lengths are clamped to 0.0.
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let len_base = {
        let v = effect.f64_at("blur", filmcraft_time::Tick::ZERO) as f32;
        let v = if v.is_finite() { v } else { 0.0 };
        v.max(0.0) * scale
    };
    let radius = {
        let v = effect.f64_at("radius", filmcraft_time::Tick::ZERO) as f32;
        let v = if v.is_finite() { v } else { 0.0 };
        v.max(0.0) * scale
    };
    let blur_dissolve_sigma = {
        let v = effect.f64_at("blur", filmcraft_time::Tick::ZERO) as f32;
        let v = if v.is_finite() { v } else { 0.0 };
        v.max(0.0) * scale * 0.5
    };
    let progress = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
    let slots = match effect.effect.as_str() {
        "halftone_wipe" => halftone_wipe_slots(effect, progress, scale),
        "lens_blur" => lens_blur_slots(direction, radius),
        "blur_dissolve" => blur_dissolve_slots(direction, blur_dissolve_sigma),
        "flare" => {
            let (amount, colour) = flare_params(effect);
            flare_slots(direction, angle, amount, colour)
        }
        "zoom_blur" => zoom_blur_slots(blur, zoom_blur_params(effect, scale, size)),
        "directional_blur_transition" => directional_slots(direction, len_base, dx, dy),
        "cross_zoom" => cross_zoom_slots(cross_zoom_params(effect, scale, size)),
        "whip" => whip_slots(direction, whip_blur_of(effect)),
        "radial_blur" => radial_blur_slots(blur, radial_blur_params(effect, scale, size)),
        "earthquake" => earthquake_slots(earthquake_params(effect, scale, size)),
        _ => push_slots(direction, blur),
    };
    [size.0 as f32, size.1 as f32, progress, slots[0], slots[1], slots[2], slots[3], slots[4], slots[5], slots[6], slots[7], slots[8]]
}

/// The fragment entry point of transition.wgsl that draws the transition `effect` names.
fn entry_point(effect: &str) -> &'static str {
    match effect {
        "halftone_wipe" => "halftone_wipe",
        "lens_blur" => "lens_blur",
        "blur_dissolve" => "blur_dissolve",
        "flare" => "flare",
        "zoom_blur" => "zoom_blur",
        "directional_blur_transition" => "directional_blur",
        "cross_zoom" => "cross_zoom",
        "whip" => "whip",
        "radial_blur" => "radial_blur",
        "earthquake" => "earthquake",
        _ => "push",
    }
}

pub(crate) struct TransitionStage {
    shader: wgpu::ShaderModule,
    /// The pipelines of the transitions drawn so far, by entry point: each compiles when its
    /// transition is first drawn, so one never used costs nothing.
    pipelines: HashMap<&'static str, wgpu::RenderPipeline>,
    pipeline_layout: wgpu::PipelineLayout,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
}

impl TransitionStage {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("transition"),
            source: wgpu::ShaderSource::Wgsl(include_str!("transition.wgsl").into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        // Read texel by texel: a Blur Dissolve side is 32-bit float, which not every device filters.
        let input = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let params = wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("transition"),
            entries: &[entry(0, input), entry(1, input), entry(2, params)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transition"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("transition-params"),
            size: std::mem::size_of::<[f32; 12]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { shader, pipelines: HashMap::new(), pipeline_layout, layout, uniform }
    }

    /// The pipeline of the transition `effect`, compiled on its first use.
    fn pipeline(&mut self, device: &wgpu::Device, effect: &str) -> &wgpu::RenderPipeline {
        let name = entry_point(effect);
        self.pipelines.entry(name).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("transition"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState { module: &self.shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some(name),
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
        })
    }

    pub fn draw(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (canvas, load): (&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>),
        inputs: [&wgpu::TextureView; 2],
        size: (u32, u32),
        transition: &TransitionDraw<'_>,
    ) {
        let TransitionDraw { effect, progress, scale } = *transition;
        let values = transition_uniform_values(effect, progress, scale, size);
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
            pass.set_pipeline(self.pipeline(device, effect.effect.as_str()));
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}
