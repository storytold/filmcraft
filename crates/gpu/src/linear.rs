//! Exchange the compositor's linear premultiplied image with another GPU stage.
//! No display transform, row padding, mapping, or wait for the GPU.
use super::{ACCUM_FORMAT, GpuCompositor, accum_pass, timed_accum_pass, timestamps};
use filmcraft_render::plan::FramePlan;

/// One device-local workspace per compositor. The native source may retain
/// its renderer here. Each call must publish a new result on the same queue.
pub struct CompositionTarget {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub workspace: Option<Box<dyn std::any::Any + Send + Sync>>,
    pub output: Option<wgpu::Buffer>,
}

impl CompositionTarget {
    pub(super) fn new(adapter: wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self { adapter, device: device.clone(), queue: queue.clone(), workspace: None, output: None }
    }
}

impl GpuCompositor {
    /// Supply the adapter that created the compositor device for native media.
    pub fn with_adapter(mut self, adapter: &wgpu::Adapter) -> Self {
        self.composition = Some(CompositionTarget::new(adapter.clone(), &self.device, &self.queue));
        self
    }

    pub(super) fn composition_view(&mut self, picture: &dyn filmcraft_frame::CompositionPicture, width: u32, height: u32) -> Option<wgpu::TextureView> {
        let target = self.composition.as_mut()?;
        let bytes = image_bytes(&target.device, width, height)?;
        target.output = None;
        let uploaded = match picture.render(target) {
            Ok(n) => n,
            Err(error) => {
                log::warn!("Using CPU composition frame: {error}");
                return None;
            }
        };
        let buffer = target.output.take().filter(|b| b.size() == bytes)?;
        // A clip is an independent layer. Never render it into the existing
        // timeline accumulator or overwrite another layer's sampled view.
        let timeline = self.accum.take();
        let view = self.composite_linear_buffer(width, height, &buffer);
        self.accum = timeline;
        let view = view?;
        self.composition_frames += 1;
        self.composition_upload_bytes = self.composition_upload_bytes.saturating_add(uploaded);
        Some(view)
    }
}

const SHADER: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> linear_pixels: array<vec4<f32>>;

@compute @workgroup_size(8, 8)
fn pack_image(@builtin(global_invocation_id) p: vec3<u32>) {
    let size = textureDimensions(source);
    if all(p.xy < size) {
        linear_pixels[p.y * size.x + p.x] = textureLoad(source, vec2<i32>(p.xy), 0);
    }
}

@group(0) @binding(2) var<storage, read> pixels: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> width: u32;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4(f32((i << 1u) & 2u) * 2.0 - 1.0, f32(i & 2u) * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return pixels[u32(p.y) * width + u32(p.x)];
}

// Match the shared composition pipeline. Hardware blending on a half-float
// attachment can round the foreground before evaluating the full expression.
@fragment
fn over(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let fg = pixels[u32(p.y) * textureDimensions(source).x + u32(p.x)];
    let video = textureLoad(source, vec2<i32>(p.xy), 0);
    return fg + (1.0 - fg.a) * video;
}
";

pub(super) struct Transfer {
    pack: wgpu::ComputePipeline,
    draw: wgpu::RenderPipeline,
    over: wgpu::RenderPipeline,
    width: wgpu::Buffer,
}

impl Transfer {
    fn new(device: &wgpu::Device) -> Self {
        let label = Some("filmcraft-linear");
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label, source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let pack = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label,
            layout: None,
            module: &module,
            entry_point: Some("pack_image"),
            compilation_options: Default::default(),
            cache: None,
        });
        let draw = |entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label,
                layout: None,
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: ACCUM_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let width = device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self { pack, draw: draw("fs"), over: draw("over"), width }
    }
}

fn image_bytes(device: &wgpu::Device, width: u32, height: u32) -> Option<u64> {
    let l = device.limits();
    let side = width.max(height);
    let bytes = u64::from(width).checked_mul(u64::from(height))?.checked_mul(16)?;
    (bytes != 0
        && bytes <= l.max_buffer_size.min(l.max_storage_buffer_binding_size)
        && side <= l.max_texture_dimension_2d
        && side.div_ceil(8) <= l.max_compute_workgroups_per_dimension
        && l.max_compute_workgroup_size_x.min(l.max_compute_workgroup_size_y) >= 8
        && l.max_compute_invocations_per_workgroup >= 64
        && l.max_storage_buffers_per_shader_stage != 0)
        .then_some(bytes)
}

/// One export frame prepared before acquiring a link lane. This exclusive
/// borrow keeps the underlying video intact until the foreground is drawn.
pub struct LinkedFrame<'a> {
    compositor: &'a mut GpuCompositor,
    video: wgpu::TextureView,
    size: (u32, u32),
    bytes: u64,
    // Keep recording and any nested CPU work outside the lane. The exclusive
    // borrow prevents reuse of scratch textures and uniforms until submit.
    video_commands: Option<wgpu::CommandEncoder>,
}

impl LinkedFrame<'_> {
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The parameter evaluator needs the video as its input. A resident
    /// foreground renderer is independent of the video and skips this pass.
    pub fn publish(&mut self, output: &wgpu::Buffer) -> Option<(u32, u32)> {
        if output.size() < self.bytes
            || output.size() > self.compositor.device.limits().max_storage_buffer_binding_size
            || !output.usage().contains(wgpu::BufferUsages::STORAGE)
        {
            return None;
        }
        super::export_renderer::timing::video_roundtrip(self.bytes);
        let c = &mut *self.compositor;
        if let Some(mut encoder) = self.video_commands.take() {
            GpuCompositor::record_pack(&c.device, &mut c.linear, &mut encoder, &self.video, self.size.0, self.size.1, output);
            c.queue.submit([encoder.finish()]);
        } else {
            c.pack_linear(&self.video, self.size.0, self.size.1, output);
        }
        Some(self.size)
    }

    /// Consume the returned complete frame, replacing the original video.
    pub fn replace(self, input: &wgpu::Buffer) -> bool {
        self.compositor.composite_linear_buffer(self.size.0, self.size.1, input).is_some()
    }

    /// Both images are premultiplied and linear. Preserve the existing
    /// accumulator and blend the full-resolution foreground exactly once.
    pub fn overlay(self, input: &wgpu::Buffer) -> bool {
        let c = self.compositor;
        let (w, h) = self.size;
        if input.size() < self.bytes || input.size() > c.device.limits().max_storage_buffer_binding_size || !input.usage().contains(wgpu::BufferUsages::STORAGE)
        {
            return false;
        }
        let transfer = c.linear.get_or_insert_with(|| Transfer::new(&c.device));
        let label = Some("filmcraft-export-foreground");
        let group = c.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout: &transfer.over.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.video) },
                wgpu::BindGroupEntry { binding: 2, resource: input.as_entire_binding() },
            ],
        });
        // The plan has finished using its backdrop. Write the new accumulator
        // there and exchange the handles, without copying the video texture.
        let out = GpuCompositor::target(&c.device, &mut c.backdrop, w, h, ACCUM_FORMAT, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST);
        let mut encoder = c.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label });
        let mut times = timestamps::Batch::foreground(c.layer_clock.as_ref());
        {
            let mut pass = timed_accum_pass(&mut encoder, &out, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), times.writes());
            pass.set_pipeline(&transfer.over);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        times.record(&mut encoder);
        // Resolve video timestamps before reusing the query set for the blend.
        // Submit both command buffers in order before returning the EC lane.
        let batched = self.video_commands.is_some();
        let video = self.video_commands.map(wgpu::CommandEncoder::finish);
        c.queue.submit(video.into_iter().chain([encoder.finish()]));
        std::mem::swap(&mut c.accum, &mut c.backdrop);
        super::export_renderer::timing::foreground(self.bytes, batched);
        true
    }
}

impl GpuCompositor {
    /// Render into a caller-owned linear premultiplied RGBA32F buffer, widening the
    /// working RGBA16F values in one pass. The caller synchronizes shared access.
    pub fn render_linear_into(&mut self, plan: &FramePlan, output: &wgpu::Buffer) -> Option<(u32, u32)> {
        self.render_linear_prepared(plan, None, output)
    }

    /// The active rectangle occupies a contiguous prefix of the shared allocation.
    /// A scaled monitor reuses the full-size allocation without resampling on the CPU.
    pub fn render_linear_prepared(&mut self, plan: &FramePlan, prep: Option<&super::PreparedPlan>, output: &wgpu::Buffer) -> Option<(u32, u32)> {
        let (w, h) = match plan {
            FramePlan::Layers { width, height, .. } | FramePlan::Composite { width, height, .. } => (*width, *height),
            FramePlan::Image(image) => (image.w, image.h),
        };
        let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
        let size = image_bytes(&self.device, w, h)?;
        if output.size() < size
            || output.size() > self.device.limits().max_storage_buffer_binding_size
            || !output.usage().contains(wgpu::BufferUsages::STORAGE)
            || plan.max_side() > self.device.limits().max_texture_dimension_2d as usize
        {
            return None;
        }
        self.draw_plan(plan, prep, true, super::DrawOutput::Linked(output));
        Some((w, h))
    }

    /// Prepare video before taking a link lane. A plain shot can share the
    /// consumer's submission. Submit complex plans early so their GPU work
    /// can overlap the foreground render and lane acquisition.
    pub fn prepare_linked_frame(&mut self, plan: &FramePlan) -> Option<LinkedFrame<'_>> {
        if plan.max_side() > self.device.limits().max_texture_dimension_2d as usize {
            return None;
        }
        let mut video_commands = None;
        let output = match plan {
            FramePlan::Layers { layers, .. } if layers.len() <= 1 && layers.iter().all(|l| l.fx.is_none() && !l.blend.reads_destination()) => {
                super::DrawOutput::Export(&mut video_commands)
            }
            _ => super::DrawOutput::Internal { resolve: false },
        };
        let (video, (w, h)) = self.draw_plan(plan, None, true, output);
        let bytes = image_bytes(&self.device, w, h)?;
        Some(LinkedFrame { compositor: self, video, size: (w, h), bytes, video_commands })
    }

    /// Compatibility path for callers expecting a separate video input.
    pub fn prepare_linear_export<'a>(&'a mut self, plan: &FramePlan) -> Option<impl FnOnce(&wgpu::Buffer) -> Option<(u32, u32)> + use<'a>> {
        let mut frame = self.prepare_linked_frame(plan)?;
        Some(move |output: &wgpu::Buffer| frame.publish(output))
    }

    pub(super) fn pack_linear(&mut self, source: &wgpu::TextureView, w: u32, h: u32, output: &wgpu::Buffer) {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-pack-linear") });
        Self::record_pack(&self.device, &mut self.linear, &mut encoder, source, w, h, output);
        self.queue.submit([encoder.finish()]);
    }

    pub(super) fn record_pack(
        device: &wgpu::Device,
        linear: &mut Option<Transfer>,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        w: u32,
        h: u32,
        output: &wgpu::Buffer,
    ) {
        let transfer = linear.get_or_insert_with(|| Transfer::new(device));
        let label = Some("filmcraft-pack-linear");
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout: &transfer.pack.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(source) },
                wgpu::BindGroupEntry { binding: 1, resource: output.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label, timestamp_writes: None });
        pass.set_pipeline(&transfer.pack);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
    }

    /// Apply the regular monitor's sRGB display transform to the returned linear image.
    pub fn display_linear_buffer(&mut self, width: u32, height: u32, input: &wgpu::Buffer) -> Option<wgpu::TextureView> {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-linked-monitor") });
        let accum = self.draw_linear(&mut encoder, width, height, input)?;
        let out = Self::target(&self.device, &mut self.output, width, height, super::OUTPUT_FORMAT, wgpu::TextureUsages::COPY_SRC);
        self.resolve_monitor(&mut encoder, &accum, &out);
        self.queue.submit([encoder.finish()]);
        Some(out)
    }

    /// Hand a linked playback frame to the monitor. The view owns its display
    /// texture while the worker reuses the linear accumulator for the next job.
    pub fn display_playback_buffer(&mut self, width: u32, height: u32, input: &wgpu::Buffer) -> Option<wgpu::TextureView> {
        let view = self.display_linear_buffer(width, height, input)?;
        self.output = None;
        self.uploads.clear();
        Some(view)
    }

    /// Draw a tightly packed linear premultiplied RGBA32F storage buffer from
    /// this device over transparent black. The returned RGBA16F view borrows the
    /// compositor's working image and its contents change on the next draw.
    pub fn composite_linear_buffer(&mut self, width: u32, height: u32, input: &wgpu::Buffer) -> Option<wgpu::TextureView> {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-composite-linear") });
        let view = self.draw_linear(&mut encoder, width, height, input)?;
        self.queue.submit([encoder.finish()]);
        Some(view)
    }

    fn draw_linear(&mut self, encoder: &mut wgpu::CommandEncoder, width: u32, height: u32, input: &wgpu::Buffer) -> Option<wgpu::TextureView> {
        let size = image_bytes(&self.device, width, height)?;
        if input.size() < size || input.size() > self.device.limits().max_storage_buffer_binding_size || !input.usage().contains(wgpu::BufferUsages::STORAGE) {
            return None;
        }
        let transfer = self.linear.get_or_insert_with(|| Transfer::new(&self.device));
        let view = Self::target(&self.device, &mut self.accum, width, height, ACCUM_FORMAT, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST);
        self.queue.write_buffer(&transfer.width, 0, &width.to_le_bytes());
        let label = Some("filmcraft-composite-linear");
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout: &transfer.draw.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 2, resource: input.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: transfer.width.as_entire_binding() },
            ],
        });
        {
            let mut pass = accum_pass(encoder, &view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT));
            pass.set_pipeline(&transfer.draw);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        Some(view)
    }
}
