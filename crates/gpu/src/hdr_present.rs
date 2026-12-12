//! Dedicated GPU HDR monitor presenter pipeline and reusable linear `Rgba16Float` upload cache.
//!
//! Pure `wgpu` types only (no UI crate dependencies, keeping L3 layer isolation): the UI invokes
//! [`HdrPresentPipeline`] from its render-pass callback to draw linear premultiplied `Rgba16Float`
//! frames (either [`crate::GpuCompositor::composite_prepared_linear`]'s accumulator or a CPU-rendered
//! image uploaded through [`HdrImageTexture`]) straight into an HDR render target without 8-bit
//! quantization or sRGB gamma double-conversion.

/// Identity 3×3 gamut matrix for frames that are already in linear BT.709 / scRGB primaries.
pub const IDENTITY_GAMUT: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Byte size of the `Params` uniform block in `hdr_present.wgsl` (four `vec4<f32>` + one `vec4<u32>`).
const UNIFORM_SIZE: usize = 80;

/// Dynamic-range and gamut clamping policy applied by [`HdrPresentPipeline`] after the gamut
/// matrix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HdrPresentMode {
    /// Smooth hue-preserving highlight roll-off (`roll_off_hdr`) into `headroom` (HDR PQ/HLG).
    #[default]
    HdrRollOff,
    /// Per-channel Rec. 709 SDR clipping (`clamp(rgb, 0.0, 1.0)`) matching SDR Rec. 709 monitors
    /// and exports.
    SdrClip,
    /// Wide-gamut SDR clipping (`clamp` to `0.0..=1.0` in linear BT.2020 primaries, then back to
    /// linear scRGB): caps SDR white at `1.0` while preserving Display P3 and BT.2020 primaries
    /// (including negative and `> 1.0` scRGB components).
    WideGamutSdrClip,
}

/// Draw parameters for [`HdrPresentPipeline`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrPresentParams {
    /// Row-major 3×3 linear RGB gamut matrix applied before highlight roll-off
    /// ([`IDENTITY_GAMUT`] for frames already in scRGB primaries; working→BT.709 when presenting
    /// raw working-space frames).
    pub gamut_matrix: [[f32; 3]; 3],
    /// Display headroom relative to SDR reference white (`1.0`). Used by
    /// [`HdrPresentMode::HdrRollOff`]: values `<= 0.0` disable roll-off; values `>= 1.0` preserve
    /// `<= 1.0` untouched and roll off highlights smoothly above the knee.
    pub headroom: f32,
    /// Unclipped destination quad `[min_x, min_y, width, height]` in physical target pixels, used
    /// to derive exact texture UVs from `@builtin(position).xy` even when scrolled or zoomed past
    /// viewport edges.
    pub rect_px: [f32; 4],
    /// When `true`, output `alpha = 1.0` (composited over black; required for Windows DX12
    /// DirectComposition `PreMultiplied` swapchains). When `false`, preserve clamped premultiplied
    /// alpha for compositing over the transparency grid.
    pub opaque: bool,
    /// Clamping / highlight roll-off policy applied after the gamut matrix.
    pub mode: HdrPresentMode,
}

impl Default for HdrPresentParams {
    fn default() -> Self {
        Self { gamut_matrix: IDENTITY_GAMUT, headroom: 0.0, rect_px: [0.0, 0.0, 1.0, 1.0], opaque: true, mode: HdrPresentMode::HdrRollOff }
    }
}

impl HdrPresentParams {
    /// Convenience constructor for HDR frames already in linear BT.709 / scRGB primaries.
    pub fn scrgb(rect_px: [f32; 4], headroom: f32, opaque: bool) -> Self {
        Self { gamut_matrix: IDENTITY_GAMUT, headroom, rect_px, opaque, mode: HdrPresentMode::HdrRollOff }
    }

    /// Convenience constructor for ordinary Rec. 709 SDR frames presented on an HDR scRGB surface
    /// with per-channel `0.0..=1.0` clipping matching SDR Rec. 709 monitors and exports.
    pub fn sdr_scrgb(rect_px: [f32; 4], opaque: bool) -> Self {
        Self { gamut_matrix: IDENTITY_GAMUT, headroom: 1.0, rect_px, opaque, mode: HdrPresentMode::SdrClip }
    }

    /// Convenience constructor for wide-gamut SDR frames (Display P3 / BT.2020 SDR) presented on
    /// an HDR scRGB surface: keeps SDR white at `1.0` while preserving wide primaries outside
    /// BT.709.
    pub fn wide_gamut_sdr_scrgb(rect_px: [f32; 4], opaque: bool) -> Self {
        Self { gamut_matrix: IDENTITY_GAMUT, headroom: 1.0, rect_px, opaque, mode: HdrPresentMode::WideGamutSdrClip }
    }

    /// Build presentation parameters for a rendered scRGB frame classified by `content` on a
    /// display with `display_headroom`.
    pub fn for_content(content: filmcraft_color::DisplayContent, rect_px: [f32; 4], display_headroom: f32, opaque: bool) -> Self {
        match content {
            filmcraft_color::DisplayContent::Hdr => Self::scrgb(rect_px, display_headroom, opaque),
            filmcraft_color::DisplayContent::WideGamutSdr => Self::wide_gamut_sdr_scrgb(rect_px, opaque),
            filmcraft_color::DisplayContent::Sdr => Self::sdr_scrgb(rect_px, opaque),
        }
    }
}

/// Reusable GPU upload cache for linear premultiplied `f32` RGBA frames into `Rgba16Float`.
///
/// Reuses both the GPU texture (whenever `(width, height)` matches) and the CPU half-float
/// conversion scratch buffer, so Source Monitor and CPU-rendered HDR sequences present with zero
/// per-frame texture reallocation.
#[derive(Default)]
pub struct HdrImageTexture {
    slot: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    scratch: Vec<u8>,
    allocations: u64,
}

impl HdrImageTexture {
    pub fn new() -> Self {
        Self::default()
    }

    /// Upload a tightly packed linear premultiplied RGBA `f32` image (`width * height * 4` floats)
    /// into an `Rgba16Float` texture, reusing the existing allocation when `(width, height)`
    /// matches. Returns `None` if dimensions are zero, exceed the device texture limit, overflow,
    /// or do not match `linear_rgba_f32.len()`.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, width: u32, height: u32, linear_rgba_f32: &[f32]) -> Option<wgpu::TextureView> {
        let max_side = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_side || height > max_side {
            return None;
        }
        let expected_floats = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if linear_rgba_f32.len() != expected_floats {
            return None;
        }
        let bytes_per_row = width.checked_mul(8)?;
        if self.slot.as_ref().is_none_or(|(_, _, dims)| *dims != (width, height)) {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("filmcraft-hdr-image"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.slot = Some((tex, view, (width, height)));
            self.allocations += 1;
        }
        crate::f32_to_f16_bytes_into(linear_rgba_f32, &mut self.scratch);
        let (tex, view, _) = self.slot.as_ref()?;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &self.scratch,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        Some(view.clone())
    }

    /// Currently cached texture view, if any.
    pub fn view(&self) -> Option<wgpu::TextureView> {
        self.slot.as_ref().map(|(_, view, _)| view.clone())
    }

    /// Dimensions of the currently allocated texture, if any.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.slot.as_ref().map(|(_, _, dims)| *dims)
    }

    /// Number of GPU textures allocated over this cache's lifetime.
    pub fn allocations(&self) -> u64 {
        self.allocations
    }

    /// Release the cached GPU texture and scratch buffer.
    pub fn clear(&mut self) {
        self.slot = None;
        self.scratch.clear();
        self.scratch.shrink_to_fit();
    }
}

/// Pure-`wgpu` render pipeline that presents a linear premultiplied `Rgba16Float` frame into an
/// HDR render pass with optional gamut matrix conversion and smooth highlight roll-off.
pub struct HdrPresentPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    target_format: wgpu::TextureFormat,
}

impl HdrPresentPipeline {
    /// Build the presenter pipeline once for `target_format` (typically `Rgba16Float`).
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-hdr-present"),
            source: wgpu::ShaderSource::Wgsl(include_str!("hdr_present.wgsl").into()),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("filmcraft-hdr-present-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(UNIFORM_SIZE as u64),
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("filmcraft-hdr-present-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("filmcraft-hdr-present-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("filmcraft-hdr-present-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipeline, bind_group_layout, sampler, target_format }
    }

    /// Target texture format this pipeline was compiled for.
    pub fn target_format(&self) -> wgpu::TextureFormat {
        self.target_format
    }

    /// Allocate a uniform buffer sized for [`HdrPresentParams`].
    pub fn create_uniform_buffer(&self, device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("filmcraft-hdr-present-uniform"),
            size: UNIFORM_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Upload encoded [`HdrPresentParams`] into `buffer`.
    pub fn update_uniform_buffer(&self, queue: &wgpu::Queue, buffer: &wgpu::Buffer, params: &HdrPresentParams) {
        let bytes = encode_uniforms(params);
        queue.write_buffer(buffer, 0, &bytes);
    }

    /// Create a bind group pairing `source_view` with a uniform buffer populated by
    /// [`Self::update_uniform_buffer`].
    pub fn create_bind_group(&self, device: &wgpu::Device, source_view: &wgpu::TextureView, uniform_buf: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("filmcraft-hdr-present-bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(source_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniform_buf.as_entire_binding() },
            ],
        })
    }

    /// Convenience helper combining [`Self::create_uniform_buffer`] (lazily reusing `uniform_buf`),
    /// [`Self::update_uniform_buffer`], and [`Self::create_bind_group`].
    pub fn prepare_draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source_view: &wgpu::TextureView,
        params: &HdrPresentParams,
        uniform_buf: &mut Option<wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        let buf = uniform_buf.get_or_insert_with(|| self.create_uniform_buffer(device));
        self.update_uniform_buffer(queue, buf, params);
        self.create_bind_group(device, source_view, buf)
    }

    /// Record the fullscreen-triangle draw into `pass` using a bind group from
    /// [`Self::prepare_draw`] or [`Self::create_bind_group`].
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'_>, bind_group: &wgpu::BindGroup) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn sanitize_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn sanitize_matrix(m: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    m.map(|row| row.map(sanitize_f32))
}

fn encode_uniforms(params: &HdrPresentParams) -> [u8; UNIFORM_SIZE] {
    let g = sanitize_matrix(params.gamut_matrix);
    let headroom = sanitize_f32(params.headroom);
    let rect = params.rect_px.map(sanitize_f32);
    let opaque = u32::from(params.opaque);
    let mode_flag: u32 = match params.mode {
        HdrPresentMode::HdrRollOff => 0,
        HdrPresentMode::SdrClip => 1,
        HdrPresentMode::WideGamutSdrClip => 2,
    };
    let words: [u32; 20] = [
        g[0][0].to_bits(),
        g[0][1].to_bits(),
        g[0][2].to_bits(),
        headroom.to_bits(),
        g[1][0].to_bits(),
        g[1][1].to_bits(),
        g[1][2].to_bits(),
        0,
        g[2][0].to_bits(),
        g[2][1].to_bits(),
        g[2][2].to_bits(),
        0,
        rect[0].to_bits(),
        rect[1].to_bits(),
        rect[2].to_bits(),
        rect[3].to_bits(),
        opaque,
        mode_flag,
        0,
        0,
    ];
    let mut out = [0u8; UNIFORM_SIZE];
    for (dst, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        *dst = word.to_le_bytes();
    }
    out
}
