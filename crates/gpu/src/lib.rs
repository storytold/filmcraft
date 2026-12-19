//! The wgpu compositor.
//!
//! Executes a [`FramePlan`] on the GPU: every layer's source is
//! uploaded as textures (Y/Cb/Cr planes stay YUV — conversion to linear RGB happens per pixel in
//! the shader), drawn as a transformed quad with premultiplied "over" blending into a Rgba16Float
//! accumulator, then resolved over black into a gamma-encoded `Rgba8Unorm` texture that the UI
//! registers as a native texture. Uploads are cached by pixel-buffer identity, so a paused frame or
//! a still costs nothing.
//!
//! Every blend mode of [`filmcraft_render::Blend`] runs here. Normal and Dissolve (whose per-pixel
//! pattern is the CPU's 64-bit hash, reproduced in WGSL) use fixed-function "over" blending. The
//! other 25 modes need the colour under the layer: before such a layer is drawn, the accumulator
//! region under its quad is copied into a backdrop texture, and the fragment shader composites
//! with the CPU reference's math (`filmcraft_render::blend::composite`: sRGB-encoded straight
//! colour, W3C formulas, back to linear) and writes the result. Only those layers pay the copy.
//!
//! A layer carrying standard effects ([`filmcraft_render::plan::LayerFx`]) goes through the
//! effect stage ([`fx`]) first: its source is drawn into an `Rgba32Float` working image, the
//! effects run as compute passes in WGSL with the CPU reference's math
//! (`filmcraft_render::gpufx::FxOp::apply`), and the result is drawn like any RGBA layer. Layers
//! without effects take the single draw above.
//!
//! Layers that need converting before upload (linear f32 RGBA from CPU-rendered layers, 16-bit
//! YUV such as ProRes) are converted to half floats by [`prepare`], which frame workers run off the
//! UI thread; [`GpuCompositor::composite_prepared`] then only copies bytes into textures.
//!
//! The CPU plan executor (`filmcraft_render::plan::execute_cpu`) is the oracle; tests compare.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::collections::HashMap;
use std::sync::Arc;

use rayon::prelude::*;

use filmcraft_color::{Matrix, Range, Transfer};
use filmcraft_frame::{Chroma, PixelData, VideoFrame};
use filmcraft_render::Blend;
use filmcraft_render::plan::{DeviceCaps, FramePlan, PlanLayer, PlanStep};

pub mod adapter;
pub mod export_renderer;
pub mod fx;
mod linear;
pub use linear::{CompositionTarget, LinkedFrame};
pub mod lut;
pub mod mask;
pub mod thumbnail;
mod thumbnail_readback;
pub use thumbnail_readback::thumbnail_rgba;
mod timestamps;
mod transition;
pub use export_renderer::{ExportPicture, ExportRenderer};
pub use lut::GpuLut;
pub use mask::GpuMask;

/// Output texture format: gamma-encoded RGBA8 (what egui expects of native textures); the resolve
/// shader applies the sRGB encoding.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const ACCUM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Every plane that affects the upload participates in its identity. A mask or
/// chroma edit can share the original Y plane. Uploaded keeps all these Arcs alive.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct UploadKey {
    size: (u32, u32),
    pixels: PixelKey,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PixelKey {
    Composition(usize),
    Nv12(usize),
    Rgba8(usize),
    RgbaF32(usize),
    Yuv8([usize; 3], Option<usize>, Chroma),
    Yuv16([usize; 3], Option<usize>, Chroma, u32),
}

impl UploadKey {
    fn new(frame: &VideoFrame) -> Self {
        fn id<T: ?Sized>(data: &Arc<T>) -> usize {
            Arc::as_ptr(data).cast::<()>() as usize
        }
        let pixels = match &frame.data {
            PixelData::Composition(picture) => PixelKey::Composition(id(picture)),
            PixelData::Nv12(surface) => PixelKey::Nv12(id(surface.texture_owner().unwrap_or(surface))),
            PixelData::Rgba8(data) => PixelKey::Rgba8(id(data)),
            PixelData::RgbaF32(data) => PixelKey::RgbaF32(id(data)),
            PixelData::Yuv8 { planes, alpha, chroma } => PixelKey::Yuv8(planes.each_ref().map(id), alpha.as_ref().map(id), *chroma),
            PixelData::Yuv16 { planes, alpha, chroma, bits } => PixelKey::Yuv16(planes.each_ref().map(id), alpha.as_ref().map(id), *chroma, *bits),
        };
        Self { size: (frame.width, frame.height), pixels }
    }
}

struct Uploaded {
    /// Y, Cb, Cr (or the RGBA texture) and the alpha plane (the dummy texture when there is none).
    views: [wgpu::TextureView; 4],
    kind: u32,
    code_scale: f32,
    /// Multiplier from the alpha texture's sample to alpha 0..1; 0 when the frame has no alpha plane.
    alpha_scale: f32,
    chroma: (u32, u32),
    last_used: u64,
    /// The uploaded pixel buffers, kept alive while cached: the cache key is the buffer address,
    /// and a freed buffer's address can be reused by a different frame (stale texture).
    _pixels: PixelData,
}

/// Immutable GPU objects built together on one device. Each worker clones only
/// handles and allocates its own writable uniforms, texture pools and counters.
#[derive(Clone)]
struct CompositorPrograms {
    adapter: Option<wgpu::Adapter>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    layer_pipeline: wgpu::RenderPipeline,
    /// Blend modes that read the destination: `fs_blend`, no fixed-function blending.
    blend_pipeline: wgpu::RenderPipeline,
    final_pipeline: wgpu::RenderPipeline,
    poster_pipeline: wgpu::RenderPipeline,
    layer_bgl: wgpu::BindGroupLayout,
    blend_bgl: wgpu::BindGroupLayout,
    final_bgl: wgpu::BindGroupLayout,
    export_pipeline: wgpu::RenderPipeline,
    export_bgl: wgpu::BindGroupLayout,
    srgb_lut_buf: wgpu::Buffer,
    dummy: wgpu::TextureView,
    fx: Option<fx::FxPrograms>,
    transition: transition::TransitionProgram,
}

pub struct GpuCompositor {
    composition: Option<CompositionTarget>,
    pub composition_frames: u64,
    pub composition_upload_bytes: u64,
    pub composition_fallbacks: u64,
    composition_failed: bool,
    layer_clock: Option<timestamps::Clock>,
    layer_uniforms: Option<LayerUniforms>,
    linear: Option<linear::Transfer>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    layer_pipeline: wgpu::RenderPipeline,
    /// Blend modes that read the destination: `fs_blend`, no fixed-function blending.
    blend_pipeline: wgpu::RenderPipeline,
    final_pipeline: wgpu::RenderPipeline,
    poster_pipeline: wgpu::RenderPipeline,
    layer_bgl: wgpu::BindGroupLayout,
    blend_bgl: wgpu::BindGroupLayout,
    final_bgl: wgpu::BindGroupLayout,
    export_pipeline: wgpu::RenderPipeline,
    export_bgl: wgpu::BindGroupLayout,
    srgb_lut_buf: wgpu::Buffer,
    accum: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    /// Copy of the accumulator under a blend-mode layer (allocated on first use).
    backdrop: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    output: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    accum_readback_buf: Option<(wgpu::Buffer, u64)>,
    /// Staging buffer of [`render_export_rgba8_prepared`](Self::render_export_rgba8_prepared).
    output_readback_buf: Option<(wgpu::Buffer, u64)>,
    uploads: HashMap<UploadKey, Uploaded>,
    clock: u64,
    dummy: wgpu::TextureView,
    /// The effect stage (None on devices without compute shaders or storage textures: layers
    /// with effects are then rendered on the CPU here).
    fx: Option<fx::FxStage>,
    transition: transition::TransitionStage,
    transition_inputs: [Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>; 2],
    /// A transition with a non-Normal blend is drawn here before blending over the canvas.
    transition_result: Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
    pub gpu_transitions: u64,
    pub cpu_transitions: u64,
    /// Adjustment layers ([`PlanStep::Adjust`]) run by the effect stage, and frames with one that
    /// were composited on the CPU here instead: a plan made for another device ([`Self::caps`]), or
    /// the effect stage declining it. Planning with this device's caps keeps the second at zero.
    pub gpu_adjustments: u64,
    pub cpu_adjustments: u64,
    /// Reused source textures and actual plane writes (one frame can have several planes).
    pub upload_hits: u64,
    pub plane_uploads: u64,
    // Completed staging transfers, excluding row padding and CPU format conversion.
    readbacks: std::sync::atomic::AtomicU64,
    readback_bytes: std::sync::atomic::AtomicU64,
    /// Total bytes uploaded (stats).
    pub uploaded_bytes: u64,
    /// Layers drawn straight from a decoder's device-resident NV12 planes (stats).
    pub resident_layers: u64,
    /// 16-bit Y'CbCr planes upload as they are (`R16Unorm`, [`OPTIONAL_FEATURES`]) instead of
    /// being converted to half floats first.
    raw16: bool,
}

/// Device features the compositor uses when the adapter has them; request them with
/// [`optional_features`]. `TEXTURE_FORMAT_16BIT_NORM`: 10- and 12-bit Y'CbCr planes upload as
/// their 16-bit codes, with no per-sample conversion on the CPU.
pub const OPTIONAL_FEATURES: wgpu::Features = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;

/// The supported optional features, including timestamps only during GPU tracing.
pub fn optional_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    let mut features = OPTIONAL_FEATURES;
    if timestamps::enabled() {
        features |= wgpu::Features::TIMESTAMP_QUERY;
    }
    adapter.features() & features
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// f32 → IEEE half (round to nearest even), no dependency needed.
pub fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let mant = x & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - e);
        let round = (m >> 12) & 1;
        return sign | (((m >> 13) + round) as u16);
    }
    let m = mant >> 13;
    let round_bits = mant & 0x1fff;
    let mut h = (sign as u32) | ((e as u32) << 10) | m;
    if round_bits > 0x1000 || (round_bits == 0x1000 && (m & 1) == 1) {
        h += 1;
    }
    h as u16
}

/// IEEE half → f32 (the inverse of [`f32_to_f16`]), for reading `Rgba16Float` textures back.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x03ff) as u32;
    let bits = match exp {
        0 => {
            if mant == 0 {
                sign
            } else {
                // Half subnormal: value = mant × 2⁻²⁴ = (1 + frac) × 2^(b−24) with b the mantissa's
                // highest set bit — renormalise into an f32.
                let b = 31 - mant.leading_zeros();
                let frac = (mant ^ (1 << b)) << (23 - b);
                sign | ((103 + b) << 23) | frac
            }
        }
        0x1f => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | ((exp + 112) << 23) | (mant << 13),
    };
    f32::from_bits(bits)
}

/// [`f16_to_f32`] with a branch-light path for normal numbers and zeros (the bulk of read-back
/// data); subnormals, infinities and NaNs take the general path. Same result for every input.
#[inline(always)]
pub fn f16_to_f32_fast(h: u16) -> f32 {
    let u = u32::from(h);
    let sign = (u & 0x8000) << 16;
    let abs = u & 0x7fff;
    if (0x0400..0x7c00).contains(&abs) {
        // rebias the exponent (127 - 15 = 112) and widen the mantissa
        f32::from_bits(sign | ((abs + (112 << 10)) << 13))
    } else if abs == 0 {
        f32::from_bits(sign)
    } else {
        f16_to_f32(h)
    }
}

/// Half-float texel data for one frame (one byte vector per plane), converted off the UI thread.
/// 8-bit frames need no conversion and have none.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    planes: Vec<Vec<u8>>,
}

impl Prepared {
    pub fn bytes(&self) -> usize {
        self.planes.iter().map(Vec::len).sum()
    }
}

/// [`Prepared`] data for every layer of a plan (index-aligned with its layers), or for the
/// fallback image of a [`FramePlan::Image`].
#[derive(Clone, Debug, Default)]
pub struct PreparedPlan {
    layers: Vec<Option<Arc<Prepared>>>,
    /// Storage allocated by this layer run, excluding shares from earlier runs.
    converted_bytes: usize,
    image: Option<Prepared>,
    children: Vec<PreparedPlan>,
}

impl PreparedPlan {
    pub fn bytes(&self) -> usize {
        self.converted_bytes + self.image.as_ref().map_or(0, Prepared::bytes) + self.children.iter().map(Self::bytes).sum::<usize>()
    }
}

/// Values per parallel chunk when converting.
const CHUNK: usize = 1 << 15;

fn uninterrupted() -> Result<(), std::convert::Infallible> {
    Ok(())
}

// The frame worker owns the cancellation flag. Rayon helpers cannot rely
// on thread-local decoder state. Check once per chunk, never per sample.
fn half_bytes<T: Sync, E: Send>(values: &[T], convert: impl Fn(&T) -> [u8; 2] + Sync, check: &(impl Fn() -> Result<(), E> + Sync)) -> Result<Vec<u8>, E> {
    check()?;
    let mut out = vec![0u8; values.len() * 2];
    out.par_chunks_mut(CHUNK * 2).zip(values.par_chunks(CHUNK)).try_for_each(|(o, s)| {
        check()?;
        for (dst, x) in o.as_chunks_mut::<2>().0.iter_mut().zip(s) {
            dst.copy_from_slice(&convert(x));
        }
        Ok(())
    })?;
    Ok(out)
}

fn f32_to_f16_bytes(v: &[f32]) -> Vec<u8> {
    let Ok(bytes) = half_bytes(v, |x| f32_to_f16(*x).to_le_bytes(), &uninterrupted);
    bytes
}

/// Half floats of `code / 2^bits` for every 16-bit code (built once per bit depth).
fn code_table(bits: u32) -> &'static [[u8; 2]] {
    static TABLES: [std::sync::OnceLock<Vec<[u8; 2]>>; 17] = [const { std::sync::OnceLock::new() }; 17];
    let bits = bits.min(16);
    TABLES[bits as usize].get_or_init(|| {
        let scale = (1u32 << bits) as f32;
        (0..=u16::MAX as u32).map(|c| f32_to_f16(c as f32 / scale).to_le_bytes()).collect()
    })
}

/// `code / 2^bits` as half floats, through a per-code table (same values as converting each sample).
fn codes_to_f16_bytes(v: &[u16], bits: u32) -> Vec<u8> {
    let table = code_table(bits);
    let Ok(bytes) = half_bytes(v, |c| table[*c as usize], &uninterrupted);
    bytes
}

/// Sampleable planes of a native NV12 picture on one wgpu device.
#[derive(Debug)]
pub struct Nv12Textures {
    pub device: wgpu::Device,
    pub y: wgpu::TextureView,
    pub uv: wgpu::TextureView,
}

/// Convert a frame's texels for upload (None when it uploads as it is).
pub fn prepare_frame(f: &VideoFrame) -> Option<Prepared> {
    let Ok(frame) = checked_frame(f, &uninterrupted);
    frame
}

fn checked_frame<E: Send>(f: &VideoFrame, check: &(impl Fn() -> Result<(), E> + Sync)) -> Result<Option<Prepared>, E> {
    let planes = match &f.data {
        PixelData::RgbaF32(d) => vec![half_bytes(d, |x| f32_to_f16(*x).to_le_bytes(), check)?],
        PixelData::Yuv16 { planes, bits, alpha, .. } => {
            let table = code_table(*bits);
            planes.iter().chain(alpha.as_ref()).map(|p| half_bytes(p, |c| table[*c as usize], check)).collect::<Result<_, _>>()?
        }
        PixelData::Rgba8(_) | PixelData::Yuv8 { .. } | PixelData::Nv12(_) | PixelData::Composition(_) => return Ok(None),
    };
    Ok(Some(Prepared { planes }))
}

/// Convert every layer of a plan for upload. Thread-safe and GPU-free: run it on a worker.
pub fn prepare(plan: &FramePlan) -> PreparedPlan {
    prepare_with(plan, false)
}

/// [`prepare`] for a compositor that uploads 16-bit planes as they are
/// ([`GpuCompositor::uploads_raw_16bit`]): those are left unconverted. A mismatch is harmless:
/// a converted plane uploads as half floats on any device, an unconverted one is converted at
/// upload where the device has no 16-bit normalized textures.
pub fn prepare_with(plan: &FramePlan, raw16: bool) -> PreparedPlan {
    let Ok(prepared) = checked_plan(plan, raw16, uninterrupted);
    prepared
}

/// Like [`prepare_with`], but stop converting a superseded preview. A
/// cancelled conversion never returns partial planes or unaligned layers.
pub fn prepare_cancellable(plan: &FramePlan, raw16: bool, cancel: &std::sync::atomic::AtomicBool) -> Option<PreparedPlan> {
    checked_plan(plan, raw16, || if cancel.load(std::sync::atomic::Ordering::Relaxed) { Err(()) } else { Ok(()) }).ok()
}

fn checked_plan<E: Send>(plan: &FramePlan, raw16: bool, check: impl Fn() -> Result<(), E> + Sync) -> Result<PreparedPlan, E> {
    use std::collections::hash_map::Entry;

    check()?;
    // A clip may occur on both sides of a transition, or in several layer runs.
    // Share converted planes for the lifetime of this plan, never across edits.
    let mut converted = HashMap::new();
    let mut prepare_layers = |layers: &[PlanLayer]| -> Result<PreparedPlan, E> {
        let mut prepared = PreparedPlan { layers: Vec::with_capacity(layers.len()), ..Default::default() };
        for layer in layers {
            check()?;
            let f = &layer.frame;
            if !matches!(f.data, PixelData::RgbaF32(_)) && (raw16 || !matches!(f.data, PixelData::Yuv16 { .. })) {
                prepared.layers.push(None);
                continue;
            }
            let data = match converted.entry(UploadKey::new(f)) {
                Entry::Occupied(entry) => Some(Arc::clone(entry.get())),
                Entry::Vacant(entry) => {
                    let data = checked_frame(f, &check)?.map(Arc::new);
                    if let Some(data) = &data {
                        prepared.converted_bytes += data.bytes();
                        entry.insert(data.clone());
                    }
                    data
                }
            };
            prepared.layers.push(data);
        }
        Ok(prepared)
    };
    match plan {
        FramePlan::Layers { layers, .. } => prepare_layers(layers),
        FramePlan::Image(img) => {
            let pixels = half_bytes(&img.px, |x| f32_to_f16(*x).to_le_bytes(), &check)?;
            Ok(PreparedPlan { image: Some(Prepared { planes: vec![pixels] }), ..Default::default() })
        }
        FramePlan::Composite { steps, .. } => {
            let mut children = Vec::with_capacity(steps.len());
            for step in steps {
                match step {
                    PlanStep::Layers(layers) => children.push(prepare_layers(layers)?),
                    PlanStep::Transition { inputs, .. } => {
                        for layers in inputs {
                            children.push(prepare_layers(layers)?);
                        }
                    }
                    PlanStep::Adjust { .. } => {}
                }
            }
            Ok(PreparedPlan { children, ..Default::default() })
        }
    }
}

/// Export resolve pass: converts the `Rgba16Float` accumulator to `Rgba8Unorm` over black through
/// [`filmcraft_color::linear_to_srgb_u8_table`] (4096 entries, index `clamp(v, 0.0, 1.0) * 4095.0 + 0.5`,
/// `NaN` -> `0`), matching [`filmcraft_render::Image::over_black_rgba8`].
const EXPORT_RESOLVE_WGSL: &str = "
@group(0) @binding(0) var accum: texture_2d<f32>;
@group(0) @binding(1) var<uniform> srgb_lut: array<vec4<u32>, 256>;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

fn srgb_lut_channel(v: f32) -> f32 {
    let bits = bitcast<u32>(v);
    var idx = 0u;
    if bits > 0u && bits <= 0x7f800000u {
        if bits >= 0x3f800000u {
            idx = 4095u;
        } else {
            idx = u32(v * 4095.0 + 0.5);
        }
    }
    let word = srgb_lut[idx >> 4u][(idx >> 2u) & 3u];
    let code = (word >> ((idx & 3u) * 8u)) & 0xffu;
    return f32(code) / 255.0;
}

@fragment
fn fs_export(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(accum, vec2<i32>(pos.xy), 0).rgb;
    return vec4(srgb_lut_channel(c.r), srgb_lut_channel(c.g), srgb_lut_channel(c.b), 1.0);
}
";

impl CompositorPrograms {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::with_fx_source(device, queue, include_str!("fx.wgsl"))
    }

    fn with_fx_source(device: &wgpu::Device, queue: &wgpu::Queue, fx_source: &str) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-composite"),
            source: wgpu::ShaderSource::Wgsl(include_str!("composite.wgsl").into()),
        });
        let export_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-export-resolve"),
            source: wgpu::ShaderSource::Wgsl(EXPORT_RESOLVE_WGSL.into()),
        });
        let layer_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                tex_entry(5),
            ],
        });
        let blend_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blend-layer"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
                tex_entry(5),
            ],
        });
        let final_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("final"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, ..tex_entry(0) }],
        });
        let export_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("export-resolve"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, ..tex_entry(0) },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let srgb_lut_table = filmcraft_color::linear_to_srgb_u8_table();
        let srgb_lut_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("export-srgb-lut"),
            size: srgb_lut_table.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&srgb_lut_buf, 0, srgb_lut_table);
        let pl =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("layer"), bind_group_layouts: &[Some(&layer_bgl)], immediate_size: 0 });
        let layer_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("layer"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: ACCUM_FORMAT,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let bpl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blend-layer"),
            bind_group_layouts: &[Some(&blend_bgl)],
            immediate_size: 0,
        });
        let blend_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blend-layer"),
            layout: Some(&bpl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_blend"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: ACCUM_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let fpl =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("final"), bind_group_layouts: &[Some(&final_bgl)], immediate_size: 0 });
        let resolve = |label, write_mask| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&fpl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_full"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: OUTPUT_FORMAT, blend: None, write_mask })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let epl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("export-resolve"),
            bind_group_layouts: &[Some(&export_bgl)],
            immediate_size: 0,
        });
        let export_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("export-resolve"),
            layout: Some(&epl),
            vertex: wgpu::VertexState { module: &export_shader, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &export_shader,
                entry_point: Some("fs_export"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: OUTPUT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy = dummy_tex.create_view(&Default::default());
        // The effect stage's pipelines can still fail on a device that passes the limits check:
        // Rgba32Float is not renderable everywhere (e.g. software Vulkan/GL), and the backend's
        // shader compiler can reject them. Those errors would panic, so they are captured: without
        // the stage, effects render on the CPU.
        let fx = fx::FxPrograms::supported(device).then(|| capture_fx_errors(device, || fx::FxPrograms::new(device, fx_source, &shader, &layer_bgl))).flatten();
        Self {
            adapter: None,
            device: device.clone(),
            queue: queue.clone(),
            layer_pipeline,
            blend_pipeline,
            // The resolve pass clears to opaque black. Monitors keep that alpha
            // while sequence posters store the accumulator's coverage.
            final_pipeline: resolve("final", wgpu::ColorWrites::COLOR),
            poster_pipeline: resolve("poster", wgpu::ColorWrites::ALL),
            layer_bgl,
            blend_bgl,
            final_bgl,
            export_pipeline,
            export_bgl,
            srgb_lut_buf,
            dummy,
            fx,
            transition: transition::TransitionProgram::new(device),
        }
    }
}

enum DrawOutput<'a> {
    Internal { resolve: bool },
    Export(&'a mut Option<wgpu::CommandEncoder>),
    Monitor,
    Linked(&'a wgpu::Buffer),
}

impl GpuCompositor {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let mut compositor = Self::from_programs(CompositorPrograms::new(device, queue));
        compositor.layer_clock = timestamps::Clock::preview(device, queue);
        compositor
    }

    fn shared_programs(&self) -> CompositorPrograms {
        CompositorPrograms {
            adapter: self.composition.as_ref().map(|t| t.adapter.clone()),
            device: self.device.clone(),
            queue: self.queue.clone(),
            layer_pipeline: self.layer_pipeline.clone(),
            blend_pipeline: self.blend_pipeline.clone(),
            final_pipeline: self.final_pipeline.clone(),
            poster_pipeline: self.poster_pipeline.clone(),
            layer_bgl: self.layer_bgl.clone(),
            blend_bgl: self.blend_bgl.clone(),
            final_bgl: self.final_bgl.clone(),
            export_pipeline: self.export_pipeline.clone(),
            export_bgl: self.export_bgl.clone(),
            srgb_lut_buf: self.srgb_lut_buf.clone(),
            dummy: self.dummy.clone(),
            fx: self.fx.as_ref().map(|stage| stage.programs.clone()),
            transition: self.transition.program.clone(),
        }
    }

    /// Share the monitor's device, queue and immutable programs. Scratch images,
    /// uniforms, upload caches and transfer statistics belong to the worker.
    /// Timestamp totals continue to appear in the monitor's preview counters.
    pub fn playback_worker(&self) -> Self {
        let mut worker = Self::from_programs(self.shared_programs());
        worker.layer_clock = self.layer_clock.as_ref().and_then(|clock| clock.playback_worker(&self.device, &self.queue));
        worker
    }

    /// Cumulative layer timings on this monitor, empty if timestamps are unavailable.
    /// Gaps between consecutive layer batches include pacing, resolves and unrelated GPU work.
    pub fn preview_timing_counters(&self) -> Vec<(&'static str, u64)> {
        self.layer_clock.as_ref().map_or_else(Vec::new, timestamps::Clock::preview_counters)
    }

    #[cfg(all(test, windows))]
    fn with_fx_source(device: &wgpu::Device, queue: &wgpu::Queue, source: &str) -> Self {
        Self::from_programs(CompositorPrograms::with_fx_source(device, queue, source))
    }

    fn from_programs(p: CompositorPrograms) -> Self {
        Self {
            composition: p.adapter.map(|a| CompositionTarget::new(a, &p.device, &p.queue)),
            composition_frames: 0,
            composition_upload_bytes: 0,
            composition_fallbacks: 0,
            composition_failed: false,
            layer_pipeline: p.layer_pipeline,
            blend_pipeline: p.blend_pipeline,
            final_pipeline: p.final_pipeline,
            poster_pipeline: p.poster_pipeline,
            layer_bgl: p.layer_bgl,
            blend_bgl: p.blend_bgl,
            final_bgl: p.final_bgl,
            export_pipeline: p.export_pipeline,
            export_bgl: p.export_bgl,
            srgb_lut_buf: p.srgb_lut_buf,
            accum: None,
            backdrop: None,
            output: None,
            accum_readback_buf: None,
            output_readback_buf: None,
            uploads: HashMap::new(),
            clock: 0,
            dummy: p.dummy,
            fx: p.fx.map(fx::FxStage::new),
            transition: transition::TransitionStage::new(&p.device, p.transition),
            transition_inputs: [None, None],
            transition_result: None,
            gpu_transitions: 0,
            cpu_transitions: 0,
            gpu_adjustments: 0,
            cpu_adjustments: 0,
            upload_hits: 0,
            layer_clock: None,
            layer_uniforms: None,
            linear: None,
            plane_uploads: 0,
            readbacks: Default::default(),
            readback_bytes: Default::default(),
            uploaded_bytes: 0,
            resident_layers: 0,
            raw16: p.device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            device: p.device,
            queue: p.queue,
        }
    }

    /// Whether 16-bit Y'CbCr planes upload as they are (the device has 16-bit normalized
    /// textures): pass it to [`prepare_with`].
    pub fn uploads_raw_16bit(&self) -> bool {
        self.raw16
    }

    fn target(
        device: &wgpu::Device,
        slot: &mut Option<(wgpu::Texture, wgpu::TextureView, (u32, u32))>,
        w: u32,
        h: u32,
        format: wgpu::TextureFormat,
        extra: wgpu::TextureUsages,
    ) -> wgpu::TextureView {
        if let Some(s) = slot.as_ref().filter(|s| s.2 == (w, h)) {
            return s.1.clone();
        }
        let t = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("filmcraft-target"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | extra,
            view_formats: &[],
        });
        let v = t.create_view(&Default::default());
        *slot = Some((t, v.clone(), (w, h)));
        v
    }

    fn plane_texture(&mut self, w: u32, h: u32, format: wgpu::TextureFormat, bytes: &[u8], bpp: u32) -> wgpu::TextureView {
        let t = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("filmcraft-plane"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * bpp), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.plane_uploads += 1;
        self.uploaded_bytes += u64::from(w) * u64::from(h) * u64::from(bpp);
        t.create_view(&Default::default())
    }

    /// Completed compositor readbacks and their unpadded GPU payload in bytes.
    pub fn readback_stats(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.readbacks.load(Relaxed), self.readback_bytes.load(Relaxed))
    }

    fn note_readback(&self, width: u32, height: u32, pixel_bytes: u64) {
        self.note_readback_bytes(u64::from(width) * u64::from(height) * pixel_bytes);
    }

    fn note_readback_bytes(&self, bytes: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        self.readbacks.fetch_add(1, Relaxed);
        self.readback_bytes.fetch_add(bytes, Relaxed);
    }

    /// Upload (or reuse) the textures of a frame, using `prep` when it was converted beforehand.
    fn upload(&mut self, f: &VideoFrame, prep: Option<&Prepared>) -> UploadKey {
        let key = UploadKey::new(f);
        self.clock += 1;
        if let Some(u) = self.uploads.get_mut(&key) {
            self.upload_hits += 1;
            u.last_used = self.clock;
            return key;
        }
        let (w, h) = (f.width, f.height);
        let d0 = self.dummy.clone();
        let dummy = || d0.clone();
        let up = match &f.data {
            PixelData::Composition(picture) => {
                if let Some(view) = self.composition_view(picture.as_ref(), w, h) {
                    Uploaded {
                        views: [view, dummy(), dummy(), dummy()],
                        kind: 1,
                        code_scale: 1.0,
                        alpha_scale: 0.0,
                        chroma: (w, h),
                        last_used: self.clock,
                        _pixels: f.data.clone(),
                    }
                } else {
                    self.composition_fallbacks += 1;
                    match f.cpu_pixels() {
                        Ok(cpu) => return self.upload(&cpu, None),
                        Err(error) => {
                            log::error!("Composition frame unavailable: {error}");
                            self.composition_failed = true;
                            return self.upload(&VideoFrame::transparent_f32(1, 1), None);
                        }
                    }
                }
            }
            PixelData::Nv12(surface) => {
                let textures = surface.textures().downcast_ref::<Nv12Textures>().filter(|v| v.device == self.device);
                if let Some(v) = textures {
                    Uploaded {
                        views: [v.y.clone(), v.uv.clone(), dummy(), dummy()],
                        kind: 3,
                        code_scale: 255.0,
                        alpha_scale: 0.0,
                        chroma: (w / 2, h / 2),
                        last_used: self.clock,
                        // Retain the keyed decoder surface without pinning a plan's CPU recovery closure.
                        _pixels: PixelData::Nv12(surface.texture_owner().unwrap_or(surface).clone()),
                    }
                } else if let Ok(cpu) = f.cpu_pixels() {
                    return self.upload(&cpu, None);
                } else {
                    log::error!("Resident NV12 picture could not be sampled or downloaded");
                    return self.upload(&VideoFrame::transparent_f32(1, 1), None);
                }
            }
            PixelData::Rgba8(d) => {
                let v = self.plane_texture(w, h, wgpu::TextureFormat::Rgba8UnormSrgb, d, 4);
                Uploaded {
                    views: [v, dummy(), dummy(), dummy()],
                    kind: 0,
                    code_scale: 1.0,
                    alpha_scale: 0.0,
                    chroma: (w, h),
                    last_used: self.clock,
                    _pixels: f.data.clone(),
                }
            }
            PixelData::RgbaF32(d) => {
                let owned;
                let half = match prep {
                    Some(p) => &p.planes[0],
                    None => {
                        owned = f32_to_f16_bytes(d);
                        &owned
                    }
                };
                let v = self.plane_texture(w, h, wgpu::TextureFormat::Rgba16Float, half, 8);
                Uploaded {
                    views: [v, dummy(), dummy(), dummy()],
                    kind: 1,
                    code_scale: 1.0,
                    alpha_scale: 0.0,
                    chroma: (w, h),
                    last_used: self.clock,
                    _pixels: f.data.clone(),
                }
            }
            PixelData::Yuv8 { planes, chroma, alpha } => {
                let (sx, sy) = chroma.shifts();
                let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
                let y = self.plane_texture(w, h, wgpu::TextureFormat::R8Unorm, &planes[0], 1);
                let u = self.plane_texture(cw, ch, wgpu::TextureFormat::R8Unorm, &planes[1], 1);
                let v = self.plane_texture(cw, ch, wgpu::TextureFormat::R8Unorm, &planes[2], 1);
                let a = alpha.as_ref().map(|a| self.plane_texture(w, h, wgpu::TextureFormat::R8Unorm, a, 1));
                let alpha_scale = if a.is_some() { 1.0 } else { 0.0 };
                Uploaded {
                    views: [y, u, v, a.unwrap_or_else(dummy)],
                    kind: 2,
                    code_scale: 255.0,
                    alpha_scale,
                    chroma: (cw, ch),
                    last_used: self.clock,
                    _pixels: f.data.clone(),
                }
            }
            PixelData::Yuv16 { planes, chroma, bits, alpha } => {
                let (sx, sy) = chroma.shifts();
                let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
                let scale = (1u32 << bits) as f32;
                // (full-resolution alpha plane: its codes span 0..2^bits - 1, hence its scale)
                let (y, u, v, a, code_scale, alpha_scale) = if prep.is_none() && self.raw16 {
                    // the codes as they are: R16Unorm samples are code / 65535
                    let plane = |s: &mut Self, w, h, p: &[u16]| s.plane_texture(w, h, wgpu::TextureFormat::R16Unorm, bytemuck::cast_slice(p), 2);
                    let y = plane(self, w, h, &planes[0]);
                    let u = plane(self, cw, ch, &planes[1]);
                    let v = plane(self, cw, ch, &planes[2]);
                    let a = alpha.as_ref().map(|a| plane(self, w, h, a));
                    (y, u, v, a, 65535.0, 65535.0 / (scale - 1.0))
                } else {
                    let owned;
                    let p = match prep {
                        Some(p) => p,
                        None => {
                            owned = Prepared { planes: planes.iter().chain(alpha.as_ref()).map(|p| codes_to_f16_bytes(p, *bits)).collect() };
                            &owned
                        }
                    };
                    let y = self.plane_texture(w, h, wgpu::TextureFormat::R16Float, &p.planes[0], 2);
                    let u = self.plane_texture(cw, ch, wgpu::TextureFormat::R16Float, &p.planes[1], 2);
                    let v = self.plane_texture(cw, ch, wgpu::TextureFormat::R16Float, &p.planes[2], 2);
                    let a = alpha.as_ref().and_then(|_| p.planes.get(3)).map(|b| self.plane_texture(w, h, wgpu::TextureFormat::R16Float, b, 2));
                    (y, u, v, a, scale, scale / (scale - 1.0))
                };
                let alpha_scale = if a.is_some() { alpha_scale } else { 0.0 };
                let _ = Chroma::C420;
                Uploaded {
                    views: [y, u, v, a.unwrap_or_else(dummy)],
                    kind: 2,
                    code_scale,
                    alpha_scale,
                    chroma: (cw, ch),
                    last_used: self.clock,
                    _pixels: f.data.clone(),
                }
            }
        };
        // A rendered composition owns a full-size float view and a live source.
        // Bind groups hold earlier views until submission. Do not retain a
        // sequence of these pictures in the ordinary decoder texture LRU.
        if matches!(key.pixels, PixelKey::Composition(_)) {
            self.uploads.retain(|k, _| !matches!(k.pixels, PixelKey::Composition(_)));
        }
        self.uploads.insert(key, up);
        self.evict_uploads();
        key
    }

    /// Keep the most recent uploads (enough for several stacked layers + playback lookahead).
    fn evict_uploads(&mut self) {
        if self.uploads.len() > 24 {
            let mut v: Vec<(u64, UploadKey)> = self.uploads.iter().map(|(k, u)| (u.last_used, *k)).collect();
            v.sort_unstable_by_key(|(clock, _)| *clock);
            for (_, k) in v.into_iter().take(self.uploads.len() - 24) {
                self.uploads.remove(&k);
            }
        }
    }

    /// The source description of an uploaded frame.
    fn src_info(&self, f: &VideoFrame, key: UploadKey) -> Option<SrcInfo> {
        let up = self.uploads.get(&key)?;
        let code_levels = match &f.data {
            PixelData::Yuv8 { .. } | PixelData::Nv12(_) => 256.0,
            PixelData::Yuv16 { bits, .. } => (*bits as f32).exp2(),
            _ => 1.0,
        };
        Some(SrcInfo {
            kind: up.kind,
            code_scale: up.code_scale,
            code_levels,
            alpha: up.alpha_scale,
            chroma: up.chroma,
            size: (f.width, f.height),
            color: f.color,
            input: None,
        })
    }

    /// The uniforms drawing `frame` onto `fx`'s working image: box-decimated, then turned.
    fn fx_source_uniforms(src: &SrcInfo, frame: &VideoFrame, fx: &filmcraft_render::plan::LayerFx) -> [f32; UNIFORM_FLOATS] {
        let n = fx.decimation.max(1) as f64;
        let m = filmcraft_geom::Affine::scale(1.0 / n, 1.0 / n).then_apply(&filmcraft_render::plan::quarter_turns(
            fx.turns,
            frame.width as f64,
            frame.height as f64,
        ));
        let mut su = Self::uniforms(src, &m, 1.0, Blend::Normal, (fx.size.0.max(1), fx.size.1.max(1)));
        // Effect sources use the working pixel center, avoiding interpolated vertex coordinates.
        su[26] = n as f32;
        su[27] = (fx.turns % 4) as f32;
        su
    }

    fn uniforms(src: &SrcInfo, m: &filmcraft_geom::Affine, opacity: f32, blend: Blend, out: (u32, u32)) -> [f32; UNIFORM_FLOATS] {
        let (kr, kb) = src.color.matrix.kr_kb();
        let bits_scale = src.code_levels / 256.0; // 2^(bits - 8), independent of texture encoding
        let (yo, ys, co, cs) = match (src.color.range, src.kind) {
            (Range::Limited, 2 | 3) => (16.0 * bits_scale, 219.0 * bits_scale, 128.0 * bits_scale, 224.0 * bits_scale),
            (Range::Full, 2 | 3) => (0.0, src.code_levels - 1.0, src.code_levels / 2.0, src.code_levels - 1.0),
            _ => (0.0, 1.0, 0.0, 1.0),
        };
        let transfer = match src.color.transfer {
            Transfer::Linear => 1.0,
            Transfer::Pq => 2.0,
            Transfer::Hlg => 3.0,
            _ => 0.0,
        };
        // source pixels per output pixel → supersampling taps
        let sx = (m.a * m.a + m.b * m.b).sqrt();
        let sy = (m.c * m.c + m.d * m.d).sqrt();
        let footprint = (1.0 / sx.min(sy).max(1e-6)) as f32;
        let taps = if footprint > 1.25 { footprint.ceil().min(4.0) } else { 1.0 };
        let _ = Matrix::Bt709;
        // colour management (q0..q6), stage by stage as `InputTransform::apply`
        let q = src.input.map_or([0.0; 28], |p| {
            let curve = match p.curve {
                filmcraft_color::GpuCurve::Sdr => 0.0,
                filmcraft_color::GpuCurve::Linear => 1.0,
                filmcraft_color::GpuCurve::Pq => 2.0,
                filmcraft_color::GpuCurve::Hlg => 3.0,
            };
            let (hl, hk, he) = p.hlg.unwrap_or(([0.0; 3], 0.0, 0.0));
            let mx = p.matrix.unwrap_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
            let (method, sp, dp) = match p.tone {
                None => (0.0, 0.0, 0.0),
                Some(filmcraft_color::GpuToneMap::Bt2390 { source_peak_nits, target_peak_nits }) => (1.0, source_peak_nits, target_peak_nits),
                Some(filmcraft_color::GpuToneMap::Bt2446A) => (2.0, 1000.0, 100.0),
            };
            let dl = p.desaturate.unwrap_or([0.0; 3]);
            let on = |b: bool| if b { 1.0 } else { 0.0 };
            #[rustfmt::skip]
            let q = [
                1.0, curve, hk, filmcraft_color::REFERENCE_WHITE_NITS as f32,
                hl[0], hl[1], hl[2], on(p.matrix.is_some()),
                mx[0][0], mx[0][1], mx[0][2], method,
                mx[1][0], mx[1][1], mx[1][2], sp,
                mx[2][0], mx[2][1], mx[2][2], dp,
                dl[0], dl[1], dl[2], on(p.desaturate.is_some()),
                he, 0.0, 0.0, 0.0,
            ];
            q
        });
        let base = [
            m.a as f32,
            m.b as f32,
            m.c as f32,
            m.d as f32,
            m.e as f32,
            m.f as f32,
            out.0 as f32,
            out.1 as f32,
            src.size.0 as f32,
            src.size.1 as f32,
            src.chroma.0 as f32,
            src.chroma.1 as f32,
            opacity,
            src.kind as f32,
            taps,
            transfer,
            yo,
            ys,
            co,
            cs,
            kr,
            kb,
            src.code_scale,
            footprint.max(1.0),
            blend.index() as f32,
            src.alpha,
            0.0,
            0.0,
        ];
        let mut u = [0.0; UNIFORM_FLOATS];
        u[..28].copy_from_slice(&base);
        u[28..].copy_from_slice(&q);
        u
    }

    fn uniform_buffer(&self, u: &[f32; UNIFORM_FLOATS]) -> wgpu::Buffer {
        let bytes: Vec<u8> = u.iter().flat_map(|v| v.to_le_bytes()).collect();
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer-u"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buf, 0, &bytes);
        buf
    }

    /// Composite a plan; returns the output view (sRGB, over black) and its size.
    pub fn composite(&mut self, plan: &FramePlan) -> (wgpu::TextureView, (u32, u32)) {
        self.composite_prepared(plan, None)
    }

    /// [`composite`](Self::composite) with texel conversions already done by [`prepare`] (the
    /// result is identical; only the upload work on this thread differs).
    pub fn composite_prepared(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>) -> (wgpu::TextureView, (u32, u32)) {
        self.draw_plan(plan, prep, true, DrawOutput::Monitor)
    }

    /// Submit a prepared plan of resident video layers and hand its texture
    /// to the display. Later draws reuse the accumulator without overwriting the view.
    pub fn composite_playback(&mut self, plan: &FramePlan, prep: &PreparedPlan) -> (wgpu::TextureView, (u32, u32)) {
        // Admission covers this plan, not the previous shot's working set
        // alongside it. Retire obsolete sizes before allocating replacements.
        if let FramePlan::Layers { width, height, layers } = plan {
            let size = (*width as u32, *height as u32);
            if self.accum.as_ref().is_some_and(|a| a.2 != size) {
                self.accum = None;
            }
            if self.backdrop.as_ref().is_some_and(|b| b.2 != size || !layers.iter().any(|l| l.blend.reads_destination())) {
                self.backdrop = None;
            }
            if let Some(stage) = &mut self.fx {
                stage.retain_targets(|size| layers.iter().any(|l| l.fx.as_ref().is_some_and(|fx| fx.size == size)));
            }
        }
        let frame = self.composite_prepared(plan, Some(prep));
        self.output = None;
        // The decoder already caches these planes. Submitted commands retain
        // their own references until the queue finishes sampling them.
        self.uploads.clear();
        frame
    }

    /// Return the worker's frame storage when playback yields to export.
    /// Already submitted commands and views held by the display stay valid.
    pub fn release_playback_frames(&mut self) {
        if let Some(target) = &mut self.composition {
            target.workspace = None;
            target.output = None;
        }
        self.accum = None;
        self.backdrop = None;
        self.output = None;
        self.transition_inputs = [None, None];
        self.transition_result = None;
        self.layer_uniforms = None;
        self.uploads.clear();
        if let Some(stage) = &mut self.fx {
            stage.release_targets();
        }
    }

    fn render_plan(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>, clear: bool, resolve: bool) -> (wgpu::TextureView, (u32, u32)) {
        self.draw_plan(plan, prep, clear, DrawOutput::Internal { resolve })
    }

    fn draw_plan(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>, clear: bool, output: DrawOutput<'_>) -> (wgpu::TextureView, (u32, u32)) {
        let preview = matches!(output, DrawOutput::Monitor | DrawOutput::Linked(_));
        let resolve = matches!(output, DrawOutput::Monitor | DrawOutput::Internal { resolve: true });
        let owned;
        let (w, h, layers): (u32, u32, &[PlanLayer]) = match plan {
            FramePlan::Layers { width, height, layers } => (*width as u32, *height as u32, layers.as_slice()),
            FramePlan::Image(img) => {
                let frame = match prep.and_then(|p| p.image.as_ref()) {
                    // The texels come from `prep`; the frame only carries size and colour.
                    Some(_) => VideoFrame {
                        width: img.w as u32,
                        height: img.h as u32,
                        data: PixelData::RgbaF32(Arc::new(Vec::new())),
                        ..VideoFrame::rgba_f32(1, 1, vec![0.0; 4])
                    },
                    None => VideoFrame::rgba_f32(img.w as u32, img.h as u32, img.px.clone()),
                };
                owned =
                    [PlanLayer { frame: Arc::new(frame), matrix: filmcraft_geom::Affine::IDENTITY, opacity: 1.0, blend: Blend::Normal, fx: None, input: None }];
                (img.w as u32, img.h as u32, &owned[..])
            }
            FramePlan::Composite { width, height, steps } => {
                // Multiple submissions per frame. Never count the children as independent frames.
                if preview && let Some(clock) = &self.layer_clock {
                    clock.skip_preview();
                }
                let (view, size) = self.composite_steps(*width, *height, steps, prep, resolve);
                if let DrawOutput::Linked(buffer) = output {
                    self.pack_linear(&view, size.0, size.1, buffer);
                }
                return (view, size);
            }
        };
        let (w, h) = (w.max(1), h.max(1));
        if clear
            && let Some(target) = &mut self.composition
            && target.workspace.is_some()
            && !layers.iter().any(|layer| matches!(layer.frame.data, PixelData::Composition(_)))
        {
            target.workspace = None;
            self.uploads.retain(|key, _| !matches!(key.pixels, PixelKey::Composition(_)));
        }
        let accum_view = Self::target(&self.device, &mut self.accum, w, h, ACCUM_FORMAT, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST);
        let backdrop_view = if layers.iter().any(|l| l.blend.reads_destination()) {
            Some(Self::target(&self.device, &mut self.backdrop, w, h, ACCUM_FORMAT, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC))
        } else {
            None
        };
        let out_view = Self::target(&self.device, &mut self.output, w, h, OUTPUT_FORMAT, wgpu::TextureUsages::COPY_SRC);
        // Layers whose effects the GPU stage can't run (no stage on this device, or a working image
        // larger than a texture) are rendered on the CPU here and drawn as plain RGBA layers.
        let max_side = self.device.limits().max_texture_dimension_2d;
        let cpu_fx: Vec<Option<PlanLayer>> = layers
            .iter()
            .map(|l| {
                let lfx = l.fx.as_ref()?;
                if self.fx.is_some() && lfx.size.0.max(lfx.size.1) <= max_side {
                    return None;
                }
                let img = filmcraft_render::plan::effect_image(&l.frame, lfx);
                Some(PlanLayer::new(Arc::new(VideoFrame::rgba_f32(img.w as u32, img.h as u32, img.px)), l.matrix, l.opacity, l.blend))
            })
            .collect();
        let resolved: Vec<&PlanLayer> = layers.iter().zip(&cpu_fx).map(|(l, c)| c.as_ref().unwrap_or(l)).collect();
        let layers = resolved;
        // Keep residency with the binding. The optional region describes
        // destination reads, with Some(None) for a layer off the output.
        let mut bind_groups = Vec::with_capacity(layers.len());
        let mut uniforms = LayerUniforms::begin(&self.device, &mut self.layer_uniforms, layers.len());
        // the effect stage of each layer with effects (recorded right before its draw)
        let mut jobs: Vec<Option<fx::FxJob>> = Vec::with_capacity(layers.len());
        if let Some(f) = self.fx.as_mut() {
            f.begin_frame();
        }
        for (i, l) in layers.iter().enumerate() {
            // Bind each upload before the next insertion can evict it. The
            // bind group owns its views through submission, including stacks
            // deeper than the inter-frame LRU.
            let p = prep.and_then(|p| if matches!(plan, FramePlan::Image(_)) { p.image.as_ref() } else { p.layers.get(i).and_then(Option::as_deref) });
            // Preconverted texels only belong to the plan's own frame.
            let p = if cpu_fx.get(i).is_some_and(Option::is_some) { None } else { p };
            let key = self.upload(&l.frame, p);
            let src = self.src_info(&l.frame, key).unwrap_or(SrcInfo {
                kind: 1,
                code_scale: 1.0,
                code_levels: 1.0,
                alpha: 0.0,
                chroma: (1, 1),
                size: (l.frame.width, l.frame.height),
                color: l.frame.color,
                input: None,
            });
            // HDR / wide-gamut Y'CbCr: the planner's input transform, in the shader (#965)
            let src = SrcInfo { input: l.input.as_ref().filter(|_| matches!(src.kind, 2 | 3)).and_then(|t| t.gpu_params()), ..src };
            let views = self.uploads.get(&key).map_or_else(|| std::array::from_fn(|_| self.dummy.clone()), |up| up.views.clone());
            let job = match &l.fx {
                Some(lfx) => {
                    // the source drawn onto the working image (box-decimated by n, as the CPU decodes)
                    let su = Self::fx_source_uniforms(&src, &l.frame, lfx);
                    let sbuf = self.uniform_buffer(&su);
                    let sbg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("fx-source"),
                        layout: &self.layer_bgl,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: sbuf.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[2]) },
                            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&views[3]) },
                        ],
                    });
                    match self.fx.as_mut() {
                        Some(f) => f.job(&self.device, &self.queue, lfx, sbg, &self.dummy),
                        None => None,
                    }
                }
                None => None,
            };
            // what the layer draws: the effect result (linear premultiplied RGBA) or the frame
            let (u, tex) = match &job {
                Some(j) => {
                    let s =
                        SrcInfo { kind: 1, code_scale: 1.0, code_levels: 1.0, alpha: 0.0, chroma: l.size(), size: l.size(), color: l.frame.color, input: None };
                    (Self::uniforms(&s, &l.matrix, l.opacity, l.blend, (w, h)), [j.result.clone(), self.dummy.clone(), self.dummy.clone(), self.dummy.clone()])
                }
                None => {
                    // (a layer with effects only gets here if its job failed, which the CPU
                    // fallback above rules out; it is then drawn without them, where the working
                    // image would be)
                    let m = match &l.fx {
                        Some(lfx) => {
                            let n = 1.0 / lfx.decimation.max(1) as f64;
                            l.matrix.then_apply(&filmcraft_geom::Affine::scale(n, n)).then_apply(&filmcraft_render::plan::quarter_turns(
                                lfx.turns,
                                l.frame.width as f64,
                                l.frame.height as f64,
                            ))
                        }
                        None => l.matrix,
                    };
                    (Self::uniforms(&src, &m, l.opacity, l.blend, (w, h)), views)
                }
            };
            jobs.push(job);
            let buf;
            let binding = if let Some(batch) = &mut uniforms {
                batch.push(&u)
            } else {
                buf = self.uniform_buffer(&u);
                buf.as_entire_binding()
            };
            let mut entries = vec![
                wgpu::BindGroupEntry { binding: 0, resource: binding },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&tex[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&tex[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&tex[2]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&tex[3]) },
            ];
            let (layout, region) = match (&backdrop_view, l.blend.reads_destination()) {
                (Some(b), true) => {
                    entries.push(wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(b) });
                    (&self.blend_bgl, Some(quad_bounds(l, w, h)))
                }
                _ => (&self.layer_bgl, None),
            };
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("layer"), layout, entries: &entries });
            bind_groups.push((bg, region, src.kind == 3));
        }
        // Each compositor submits or discards its frame before starting the
        // next one. Queue writes are ordered after prior draws, even when
        // another compositor flushes them. Never share across compositors.
        if let Some(batch) = uniforms {
            self.queue.write_buffer(&batch.buffer, 0, &batch.bytes);
            self.layer_uniforms = Some(batch);
        }
        if let Some(f) = self.fx.as_mut() {
            f.end_frame();
        }
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-composite") });
        let mut times = timestamps::Batch::new(self.layer_clock.as_ref(), preview);
        // Runs of fixed-function layers draw in one pass. A layer that reads the destination
        // ends it, copies the accumulator under its quad into the backdrop and draws on its own.
        let accum_tex = self.accum.as_ref().map(|a| a.0.clone());
        let backdrop_tex = self.backdrop.as_ref().map(|b| b.0.clone());
        let mut cleared = !clear;
        let mut i = 0;
        let mut resident_drawn = 0;
        while i < bind_groups.len() || !cleared {
            // a layer's effects run right before it is drawn (pooled working textures are reused
            // by the next layer with effects)
            if let (Some(Some(job)), Some(f)) = (jobs.get(i), self.fx.as_ref()) {
                f.record(&mut enc, job);
            }
            if let Some((bg, Some(region), resident)) = bind_groups.get(i) {
                i += 1;
                let (Some(rect), Some(src), Some(dst)) = (region, &accum_tex, &backdrop_tex) else { continue };
                if !cleared {
                    timed_accum_pass(&mut enc, &accum_view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), times.writes());
                    cleared = true;
                }
                let origin = wgpu::Origin3d { x: rect.0, y: rect.1, z: 0 };
                enc.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo { texture: src, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    wgpu::TexelCopyTextureInfo { texture: dst, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                    wgpu::Extent3d { width: rect.2, height: rect.3, depth_or_array_layers: 1 },
                );
                let mut pass = timed_accum_pass(&mut enc, &accum_view, wgpu::LoadOp::Load, times.writes());
                pass.set_pipeline(&self.blend_pipeline);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..6, 0..1);
                resident_drawn += u64::from(*resident);
                continue;
            }
            // a run of fixed-function layers, up to the next one that reads the destination or
            // has effects to run first
            let breaks = |j: &usize| bind_groups.get(*j).is_some_and(|(_, r, _)| r.is_some()) || jobs.get(*j).is_some_and(Option::is_some);
            let end = (i + 1..bind_groups.len()).find(breaks).unwrap_or(bind_groups.len()).max(i);
            let load = if cleared { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) };
            let mut pass = timed_accum_pass(&mut enc, &accum_view, load, times.writes());
            cleared = true;
            pass.set_pipeline(&self.layer_pipeline);
            for (bg, _, resident) in bind_groups.get(i..end).unwrap_or_default() {
                resident_drawn += u64::from(*resident);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..6, 0..1);
            }
            i = end;
        }
        self.resident_layers += resident_drawn;
        if resolve {
            self.resolve_monitor(&mut enc, &accum_view, &out_view);
        }
        // The linked slot is already acquired. Pack directly after the last
        // draw, without a second submit or changing the ownership handoff.
        if let DrawOutput::Linked(buffer) = output {
            Self::record_pack(&self.device, &mut self.linear, &mut enc, &accum_view, w, h, buffer);
        }
        times.record(&mut enc);
        if let DrawOutput::Export(pending) = output {
            *pending = Some(enc);
        } else {
            self.queue.submit([enc.finish()]);
        }
        (if resolve { out_view } else { accum_view }, (w, h))
    }

    /// Reuse exactly the monitor transform for linked and local pictures.
    fn resolve_monitor(&self, enc: &mut wgpu::CommandEncoder, accum_view: &wgpu::TextureView, out_view: &wgpu::TextureView) {
        let final_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("final"),
            layout: &self.final_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(accum_view) }],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("resolve"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.final_pipeline);
        pass.set_bind_group(0, &final_bg, &[]);
        pass.draw(0..3, 0..1);
    }

    fn composite_steps(
        &mut self,
        width: usize,
        height: usize,
        steps: &[PlanStep],
        prep: Option<&PreparedPlan>,
        resolve: bool,
    ) -> (wgpu::TextureView, (u32, u32)) {
        let cpu = |c: &mut Self| {
            let plan = FramePlan::Composite { width, height, steps: steps.to_vec() };
            c.render_plan(&FramePlan::Image(filmcraft_render::plan::execute_cpu(&plan)), None, true, resolve)
        };
        if steps.iter().any(|s| matches!(s, PlanStep::Transition { effect, .. } if !filmcraft_render::plan::gpu_transition(&effect.effect))) {
            self.cpu_transitions += 1;
            return cpu(self);
        }
        // plan_frame makes Adjust steps only for this device's caps, so the monitor and the export
        // never get here; a plan made for another device still gets the right picture
        if steps.iter().any(|s| matches!(s, PlanStep::Adjust { .. })) && !self.caps().adjusts(width, height) {
            self.cpu_adjustments += 1;
            return cpu(self);
        }
        // one frame for the effect stage's pool: the adjustment steps' working textures stay
        // pooled with those of the layers between them
        if let Some(f) = self.fx.as_mut() {
            f.begin_frame();
        }
        let empty = FramePlan::Layers { width, height, layers: Vec::new() };
        let (canvas, dims) = self.render_plan(&empty, None, true, false);
        let mut children = prep.map(|p| p.children.iter());
        // counted once the frame is done on the GPU: a frame that falls back to the CPU half way
        // throws away the steps drawn so far
        let (mut transitions, mut adjustments) = (0u64, 0u64);
        for step in steps {
            match step {
                PlanStep::Layers(layers) => {
                    let p = children.as_mut().and_then(Iterator::next);
                    self.render_plan(&FramePlan::Layers { width, height, layers: layers.clone() }, p, false, false);
                }
                PlanStep::Transition { inputs, effect, progress, scale, blend } => {
                    let mut views = [self.dummy.clone(), self.dummy.clone()];
                    for (index, layers) in inputs.iter().enumerate() {
                        let p = children.as_mut().and_then(Iterator::next);
                        // Isolate each clip; queued draws keep the parent accumulator and blend order.
                        std::mem::swap(&mut self.accum, &mut self.transition_inputs[index]);
                        let (view, _) = self.render_plan(&FramePlan::Layers { width, height, layers: layers.clone() }, p, true, false);
                        std::mem::swap(&mut self.accum, &mut self.transition_inputs[index]);
                        views[index] = view;
                    }
                    let result = if *blend == Blend::Normal {
                        None
                    } else {
                        Some(Self::target(&self.device, &mut self.transition_result, dims.0, dims.1, ACCUM_FORMAT, wgpu::TextureUsages::empty()))
                    };
                    let target = result.as_ref().map_or((&canvas, wgpu::LoadOp::Load), |view| (view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)));
                    self.transition.draw((&self.device, &self.queue), target, [&views[0], &views[1]], dims, effect, (*progress, *scale));
                    if let Some(result) = result {
                        self.blend_transition_result(&canvas, &result, dims, *blend);
                    }
                    transitions += 1;
                }
                PlanStep::Adjust { ops } => {
                    if self.adjust(&canvas, dims, ops).is_none() {
                        if let Some(f) = self.fx.as_mut() {
                            f.end_frame();
                        }
                        self.cpu_adjustments += 1;
                        return cpu(self);
                    }
                    adjustments += 1;
                }
            }
        }
        self.gpu_transitions += transitions;
        self.gpu_adjustments += adjustments;
        let out = self.render_plan(&empty, None, false, resolve);
        if let Some(f) = self.fx.as_mut() {
            f.end_frame();
        }
        out
    }

    /// Blend the already-rendered, linear premultiplied transition as one full-frame layer.
    fn blend_transition_result(&mut self, canvas: &wgpu::TextureView, result: &wgpu::TextureView, (w, h): (u32, u32), blend: Blend) {
        let rgba = SrcInfo {
            kind: 1,
            code_scale: 1.0,
            code_levels: 1.0,
            alpha: 0.0,
            chroma: (w, h),
            size: (w, h),
            color: filmcraft_color::ColorInfo::SRGB_FULL,
            input: None,
        };
        let buf = self.uniform_buffer(&Self::uniforms(&rgba, &filmcraft_geom::Affine::IDENTITY, 1.0, blend, (w, h)));
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(result) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.dummy) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&self.dummy) },
        ];
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("transition-blend") });
        let backdrop = blend
            .reads_destination()
            .then(|| Self::target(&self.device, &mut self.backdrop, w, h, ACCUM_FORMAT, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC));
        let (layout, pipeline) = if let (Some(view), Some((src, ..)), Some((dst, ..))) = (&backdrop, &self.accum, &self.backdrop) {
            enc.copy_texture_to_texture(src.as_image_copy(), dst.as_image_copy(), wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
            entries.push(wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(view) });
            (&self.blend_bgl, &self.blend_pipeline)
        } else {
            (&self.layer_bgl, &self.layer_pipeline)
        };
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("transition-blend"), layout, entries: &entries });
        {
            let mut pass = accum_pass(&mut enc, canvas, wgpu::LoadOp::Load);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..6, 0..1);
        }
        self.queue.submit([enc.finish()]);
    }

    /// What this device runs, for planning its frames ([`filmcraft_render::plan::plan_frame`]):
    /// adjustment layers up to its texture limit when it has an effect stage.
    pub fn caps(&self) -> DeviceCaps {
        DeviceCaps { adjust_side: if self.fx.is_some() { self.device.limits().max_texture_dimension_2d } else { 0 }, ..DeviceCaps::NONE }
    }

    /// The adjustment layer `ops` on the accumulator (`canvas`, of size `w`×`h`): it is drawn
    /// into the effect stage's working image as a linear premultiplied RGBA source, the effects
    /// run there, and the result replaces the accumulator. None when the stage can't run them
    /// (nothing is drawn then).
    fn adjust(&mut self, canvas: &wgpu::TextureView, (w, h): (u32, u32), ops: &[filmcraft_render::gpufx::FxOp]) -> Option<()> {
        let rgba = SrcInfo {
            kind: 1,
            code_scale: 1.0,
            code_levels: 1.0,
            alpha: 0.0,
            chroma: (w, h),
            size: (w, h),
            color: filmcraft_color::ColorInfo::SRGB_FULL,
            input: None,
        };
        let identity = filmcraft_geom::Affine::IDENTITY;
        let mut su = Self::uniforms(&rgba, &identity, 1.0, Blend::Normal, (w, h));
        // (the effect source draw's integer decimation: the canvas is the working image)
        su[26] = 1.0;
        let sbuf = self.uniform_buffer(&su);
        let sbg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("adjust-source"),
            layout: &self.layer_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: sbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(canvas) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.dummy) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&self.dummy) },
            ],
        });
        let lfx = filmcraft_render::plan::LayerFx { size: (w, h), decimation: 1, turns: 0, ops: ops.to_vec() };
        let job = self.fx.as_mut()?.job(&self.device, &self.queue, &lfx, sbg, &self.dummy)?;
        let buf = self.uniform_buffer(&Self::uniforms(&rgba, &identity, 1.0, Blend::Normal, (w, h)));
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("adjust-result"),
            layout: &self.layer_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&job.result) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.dummy) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&self.dummy) },
            ],
        });
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-adjust") });
        self.fx.as_ref()?.record(&mut enc, &job);
        {
            // cleared, then drawn "over" nothing: the adjusted picture replaces the canvas
            let mut pass = accum_pass(&mut enc, canvas, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT));
            pass.set_pipeline(&self.layer_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..6, 0..1);
        }
        self.queue.submit([enc.finish()]);
        Some(())
    }

    // Keep an ordinary layer draw in the encoder that will resolve, convert
    // and copy the frame. Multi-step plans still submit at stage boundaries
    // because transition parameters and scratch images are reused there.
    fn encode_export(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>) -> wgpu::CommandEncoder {
        let mut pending = None;
        export_renderer::timing::render(self, |c| {
            c.draw_plan(plan, prep, true, DrawOutput::Export(&mut pending));
        });
        if let Some(enc) = pending {
            export_renderer::timing::combined_draw();
            enc
        } else {
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-export-resolve") })
        }
    }

    /// Export rendering: `plan` composited into the linear float accumulator and read back as
    /// premultiplied RGBA f32 (the sRGB resolve is skipped). Layer plans and composites
    /// (`plan_frame` composites only the transitions and adjustment layers the device draws);
    /// None on a failed read-back.
    pub fn render_export_prepared(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>) -> Option<(u32, u32, Vec<f32>)> {
        let t = std::time::Instant::now();
        let mut enc = self.encode_export(plan, prep);
        let size = self.copy_accumulator(&mut enc)?;
        let submission = self.queue.submit([enc.finish()]);
        export_renderer::timing::add_submit(t.elapsed());
        self.map_accumulator(size, submission)
    }

    /// Run the effect stage of a layer alone: `frame` decoded into its working image and `fx`
    /// applied, read back as linear premultiplied RGBA f32 (what `LayerFx` ops produce on the
    /// CPU from the same frame). None when the working image does not fit in a texture.
    pub fn effect_image(&mut self, frame: &VideoFrame, fx: &filmcraft_render::plan::LayerFx) -> Option<(u32, u32, Vec<f32>)> {
        let key = self.upload(frame, None);
        let src = self.src_info(frame, key)?;
        let views = self.uploads.get(&key)?.views.clone();
        let (w, h) = (fx.size.0.max(1), fx.size.1.max(1));
        let su = Self::fx_source_uniforms(&src, frame, fx);
        let sbuf = self.uniform_buffer(&su);
        let sbg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fx-source"),
            layout: &self.layer_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: sbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[2]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&views[3]) },
            ],
        });
        let stage = self.fx.as_mut()?;
        stage.begin_frame();
        let Some(job) = stage.job(&self.device, &self.queue, fx, sbg, &self.dummy) else {
            stage.end_frame();
            return None;
        };
        let row = (w * 16).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fx-readback"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        stage.record(&mut enc, &job);
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &job.result_texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let submission = self.queue.submit([enc.finish()]);
        stage.end_frame();
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        wait_submission_mapped(&self.device, Some(submission), &rx)?;
        let data = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        let mut line = Vec::with_capacity((w * 16) as usize);
        for y in 0..h {
            let r = data.get((y * row) as usize..(y * row + w * 16) as usize)?;
            copy_mapped(r, &mut line);
            out.extend(line.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
        }
        drop(data);
        buf.unmap();
        self.note_readback(w, h, 16);
        Some((w, h, out))
    }

    /// Read the **linear float accumulator** back as premultiplied RGBA f32 (export rendering):
    /// the display texture this crate's [`read_output`](Self::read_output) resolves is sRGB 8-bit
    /// and would clip the working-space data HDR exports need. The accumulator must have been
    /// composited first ([`composite`](Self::composite) / [`composite_prepared`](Self::composite_prepared)).
    pub fn read_accumulator(&mut self) -> Option<(u32, u32, Vec<f32>)> {
        let mut enc = self.device.create_command_encoder(&Default::default());
        let size = self.copy_accumulator(&mut enc)?;
        let submission = self.queue.submit([enc.finish()]);
        self.map_accumulator(size, submission)
    }

    /// Record a copy of the accumulator into the staging buffer (grown when too small, reused
    /// otherwise); returns its width, height and row pitch in bytes.
    fn copy_accumulator(&mut self, enc: &mut wgpu::CommandEncoder) -> Option<(u32, u32, u32)> {
        let (_, _, (w, h)) = self.accum.as_ref()?;
        let (w, h) = (*w, *h);
        let row = w.checked_mul(8)?.div_ceil(256).checked_mul(256)?;
        let needed = u64::from(row) * u64::from(h);
        if self.accum_readback_buf.as_ref().is_none_or(|(_, size)| *size < needed) {
            let b = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("accum-readback"),
                size: needed,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.accum_readback_buf = Some((b, needed));
        }
        let (tex, _, _) = self.accum.as_ref()?;
        let (buf, _) = self.accum_readback_buf.as_ref()?;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        Some((w, h, row))
    }

    /// Wait for the staging buffer filled by [`copy_accumulator`](Self::copy_accumulator) and
    /// convert its half floats to f32.
    fn map_accumulator(&mut self, dimensions: (u32, u32, u32), submission: wgpu::SubmissionIndex) -> Option<(u32, u32, Vec<f32>)> {
        self.map_accumulator_with_wait(dimensions, |device, rx| wait_submission_mapped(device, Some(submission), rx))
    }

    /// Keep the wait injectable so failure cleanup can be checked without stalling a driver.
    fn map_accumulator_with_wait(
        &mut self,
        (w, h, row): (u32, u32, u32),
        wait: impl FnOnce(&wgpu::Device, &std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>) -> Option<()>,
    ) -> Option<(u32, u32, Vec<f32>)> {
        if w == 0 || h == 0 {
            return None;
        }
        let t = std::time::Instant::now();
        // A failed map may already be unmapped; public unmap would report another error.
        // Own the staging buffer for this attempt and cache it again only after success.
        // Otherwise drop it so the next copy creates fresh storage instead of reusing it.
        let (buf, capacity) = self.accum_readback_buf.take()?;
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        wait(&self.device, &rx)?;
        export_renderer::timing::add_map_wait(t.elapsed());
        let t = std::time::Instant::now();
        let (width, row) = (w as usize, row as usize);
        let mut out = filmcraft_frame::pool::take_f32_overwritten(width.checked_mul(h as usize)?.checked_mul(4)?);
        let data = slice.get_mapped_range().ok()?;
        // every row must be there: the pooled output holds stale values until written
        let converted = f16_rows_to_f32(&data, &mut out, width, row);
        drop(data);
        if !converted {
            return None;
        }
        buf.unmap();
        self.note_readback(w, h, 8);
        export_renderer::timing::readback(w, h, 8, row);
        self.accum_readback_buf = Some((buf, capacity));
        export_renderer::timing::add_convert(t.elapsed());
        Some((w, h, out))
    }

    /// Export rendering of a frame the export only needs as opaque 8-bit sRGB: `plan` composited
    /// into the linear float accumulator and resolved over black into the output texture through
    /// [`filmcraft_color::linear_to_srgb_u8_table`] (the 4096-entry LUT that
    /// [`Image::over_black_rgba8`](filmcraft_render::Image::over_black_rgba8) uses on the
    /// [`render_export_prepared`] floats), then read back as RGBA8 rows for half the read-back
    /// bytes and no conversion on the CPU. Layer plans and composites (`plan_frame` composites
    /// only the transitions and adjustment layers the device draws); `None` on a failed read-back.
    ///
    /// [`render_export_prepared`]: Self::render_export_prepared
    pub fn render_export_rgba8_prepared(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>) -> Option<(u32, u32, Vec<u8>)> {
        let t = std::time::Instant::now();
        let mut enc = self.encode_export(plan, prep);
        self.resolve_export_rgba8(&mut enc)?;
        let size = self.copy_output(&mut enc)?;
        let submission = self.queue.submit([enc.finish()]);
        export_renderer::timing::add_submit(t.elapsed());
        self.map_output(size, submission)
    }

    /// As `render_export_rgba8_prepared`, with the resolved texture handed to the caller in
    /// place of a readback. A later render gets its own output texture.
    fn render_export_rgba8_texture(&mut self, plan: &FramePlan, prep: Option<&PreparedPlan>) -> Option<wgpu::Texture> {
        let t = std::time::Instant::now();
        let mut enc = self.encode_export(plan, prep);
        self.resolve_export_rgba8(&mut enc)?;
        let (texture, _, _) = self.output.take()?;
        self.queue.submit([enc.finish()]);
        export_renderer::timing::add_submit(t.elapsed());
        Some(texture)
    }

    /// Resolve `accum` (`Rgba16Float`) over black into `output` (`Rgba8Unorm`) through the
    /// 4096-entry sRGB LUT (`filmcraft_color::linear_to_srgb_u8_table`).
    pub(crate) fn resolve_export_rgba8(&self, enc: &mut wgpu::CommandEncoder) -> Option<()> {
        let (_, accum_view, _) = self.accum.as_ref()?;
        let (_, out_view, _) = self.output.as_ref()?;
        let bg = self.export_resolve_binding(accum_view);
        self.draw_export_resolve(enc, out_view, &bg);
        Some(())
    }

    fn export_resolve_binding(&self, accum_view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("export-resolve"),
            layout: &self.export_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(accum_view) },
                wgpu::BindGroupEntry { binding: 1, resource: self.srgb_lut_buf.as_entire_binding() },
            ],
        })
    }

    fn draw_export_resolve(&self, enc: &mut wgpu::CommandEncoder, out_view: &wgpu::TextureView, bg: &wgpu::BindGroup) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("export-resolve"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.export_pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Record a copy of the output texture into its staging buffer (grown when too small, reused
    /// otherwise); returns its width, height and row pitch in bytes.
    fn copy_output(&mut self, enc: &mut wgpu::CommandEncoder) -> Option<(u32, u32, u32)> {
        let (_, _, (w, h)) = self.output.as_ref()?;
        let (w, h) = (*w, *h);
        let row = w.checked_mul(4)?.div_ceil(256).checked_mul(256)?;
        let needed = u64::from(row) * u64::from(h);
        if self.output_readback_buf.as_ref().is_none_or(|(_, size)| *size < needed) {
            let b = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("output-readback"),
                size: needed,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.output_readback_buf = Some((b, needed));
        }
        let (tex, _, _) = self.output.as_ref()?;
        let (buf, _) = self.output_readback_buf.as_ref()?;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        Some((w, h, row))
    }

    /// Wait for the staging buffer filled by [`copy_output`](Self::copy_output) and copy its rows
    /// out without their padding.
    fn map_output(&mut self, dimensions: (u32, u32, u32), submission: wgpu::SubmissionIndex) -> Option<(u32, u32, Vec<u8>)> {
        self.map_output_with_wait(dimensions, |device, rx| wait_submission_mapped(device, Some(submission), rx))
    }

    /// Keep the wait injectable so failure cleanup can be checked without stalling a driver.
    fn map_output_with_wait(
        &mut self,
        (w, h, row): (u32, u32, u32),
        wait: impl FnOnce(&wgpu::Device, &std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>) -> Option<()>,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if w == 0 || h == 0 {
            return None;
        }
        let t = std::time::Instant::now();
        let (buf, capacity) = self.output_readback_buf.take()?;
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        wait(&self.device, &rx)?;
        export_renderer::timing::add_map_wait(t.elapsed());
        let t = std::time::Instant::now();
        let (width, row) = ((w as usize).checked_mul(4)?, row as usize);
        let mut out = Vec::with_capacity(width.checked_mul(h as usize)?);
        let data = slice.get_mapped_range().ok()?;
        // every row must be there: a short frame is not handed on
        let complete = (0..h as usize).all(|y| {
            let start = y.saturating_mul(row);
            let Some(src) = data.get(start..start.saturating_add(width)) else { return false };
            out.extend_from_slice(src);
            true
        });
        drop(data);
        if !complete {
            return None;
        }
        buf.unmap();
        self.note_readback(w, h, 4);
        export_renderer::timing::readback(w, h, 4, row);
        self.output_readback_buf = Some((buf, capacity));
        export_renderer::timing::add_convert(t.elapsed());
        Some((w, h, out))
    }

    /// Read the output back as RGBA8 (tests / screenshots / thumbnails).
    pub fn read_output(&self) -> Option<(u32, u32, Vec<u8>)> {
        let (texture, _, _) = self.output.as_ref()?;
        let (w, h, _, out) = read_rgba8_texture(&self.device, &self.queue, texture, |_| {})?;
        self.note_readback(w, h, 4);
        Some((w, h, out))
    }
}

fn read_rgba8_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    record_wait: impl FnOnce(std::time::Duration),
) -> Option<(u32, u32, u32, Vec<u8>)> {
    let size = texture.size();
    let bytes = size.width.checked_mul(4)?;
    let pitch = bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT).checked_mul(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)?;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rgba8-readback"),
        size: u64::from(pitch) * u64::from(size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch), rows_per_image: Some(size.height) },
        },
        size,
    );
    let submission = queue.submit([enc.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    let mapping = std::time::Instant::now();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    wait_submission_mapped(device, Some(submission), &rx)?;
    record_wait(mapping.elapsed());
    let data = slice.get_mapped_range().ok()?;
    let mut out = Vec::with_capacity((bytes as usize).checked_mul(size.height as usize)?);
    for row in data.chunks_exact(pitch as usize) {
        out.extend_from_slice(row.get(..bytes as usize)?);
    }
    drop(data);
    buffer.unmap();
    Some((size.width, size.height, pitch, out))
}

/// Convert read-back `Rgba16Float` rows (`row` bytes apart, `width` pixels each) into `out` as
/// f32; false when a row is missing (the caller then renders the frame on the CPU).
fn f16_rows_to_f32(bytes: &[u8], out: &mut [f32], width: usize, row: usize) -> bool {
    let row_len = width.saturating_mul(4);
    if row_len == 0 {
        return false;
    }
    let mut line = Vec::with_capacity(width.saturating_mul(8));
    out.chunks_exact_mut(row_len).enumerate().all(|(y, d)| {
        let start = y.saturating_mul(row);
        let Some(src) = bytes.get(start..start.saturating_add(width.saturating_mul(8))) else { return false };
        copy_mapped(src, &mut line);
        for (d, s) in d.iter_mut().zip(line.as_chunks::<2>().0) {
            *d = f16_to_f32_fast(u16::from_le_bytes(*s));
        }
        true
    })
}

/// How long a GPU read-back waits, for the poll and then for the callback. Eight seconds is far
/// longer than a healthy map.
const MAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Wait for the last submission and take its `map_async` callback, within a bound.
///
/// Export readback used `PollType::wait_indefinitely`. On radv that can never return after a failed
/// hardware-encode attempt (#1058), so the export never finishes. Giving the poll an eight second
/// timeout is not a bound on its own, though, and that is why an export could still stop for good: a
/// fence that has not signalled inside the timeout is reported to wgpu as `Ok(false)`, and wgpu
/// deliberately ignores it (`Device::maintain`: "we do not care if the wait succeeded or not, and
/// the `Ok(bool)` variant is ignored"), so `poll` returns `Ok(…)` and a GPU that has not finished
/// looks exactly like one that has. The callback then never arrives, and the blocking `recv` that
/// follows parks the export thread forever — no progress, no CPU, no error.
///
/// So the callback is taken with a timeout of our own. Anything late is `None`: the CPU renderer
/// takes the frame, which is what the poll's timeout was always meant to arrange.
fn wait_mapped<T>(device: &wgpu::Device, rx: &std::sync::mpsc::Receiver<Result<(), T>>) -> Option<()> {
    wait_submission_mapped(device, None, rx)
}

/// Wait for `submission_index` (or the latest submission when `None`) and take its `map_async`
/// callback within [`MAP_TIMEOUT`]. Only the caller's own submission when known: export renderers
/// share one device, and waiting for the device's latest submission made each renderer wait for
/// the frames the others had queued.
fn wait_submission_mapped<T>(
    device: &wgpu::Device,
    submission_index: Option<wgpu::SubmissionIndex>,
    rx: &std::sync::mpsc::Receiver<Result<(), T>>,
) -> Option<()> {
    device.poll(wgpu::PollType::Wait { submission_index, timeout: Some(MAP_TIMEOUT) }).ok()?;
    rx.recv_timeout(MAP_TIMEOUT).ok()?.ok()
}

/// Copy a row of a mapped read-back buffer into `line` (ordinary memory) in one go, before
/// anything reads it sample by sample. Mapped staging memory can be uncached (Mesa's Intel driver
/// maps it so): reading a 1080p half-float frame there two bytes at a time took 650 ms, a bulk copy
/// of it 85 ms; on cached memory the copy of a row that stays in the CPU cache costs next to nothing.
pub(crate) fn copy_mapped(src: &[u8], line: &mut Vec<u8>) {
    line.clear();
    line.extend_from_slice(src);
}

/// Shader source: kind (0 RGBA8 sRGB, 1 linear premultiplied RGBA, 2 YUV), sampling scales, dimensions, color.
struct SrcInfo {
    kind: u32,
    /// Texture sample -> code units: 255 for R8Unorm, 2^bits for R16Float, 65535 for R16Unorm.
    code_scale: f32,
    /// YUV quantization levels: 2^bits; R8Unorm's decoding scale is one less.
    code_levels: f32,
    /// Alpha texture sample → alpha (0: the frame has no alpha plane).
    alpha: f32,
    chroma: (u32, u32),
    size: (u32, u32),
    color: filmcraft_color::ColorInfo,
    /// Colour management beyond the default decode (a Y'CbCr layer's [`PlanLayer::input`]).
    input: Option<filmcraft_color::GpuInputParams>,
}

/// Floats in a layer's uniform block (`U` in `composite.wgsl`: 14 vec4).
const UNIFORM_FLOATS: usize = 56;

/// One aligned slice per layer of a single submission. Each bind
/// group sees only its own block, without changing pipeline layouts.
struct LayerUniforms {
    buffer: wgpu::Buffer,
    bytes: Vec<u8>,
    stride: usize,
}

impl LayerUniforms {
    const BLOCK: u64 = size_of::<[f32; UNIFORM_FLOATS]>() as u64;

    fn begin(device: &wgpu::Device, cache: &mut Option<Self>, layers: usize) -> Option<Self> {
        let limits = device.limits();
        let stride = Self::BLOCK.next_multiple_of(u64::from(limits.min_uniform_buffer_offset_alignment.max(1)));
        let needed = stride.checked_mul(layers as u64)?;
        // Bound retained memory. Larger batches keep the per-layer path.
        if needed == 0 || needed > limits.max_buffer_size.min(64 * 1024) {
            return None;
        }
        if let Some(mut batch) = cache.take()
            && batch.buffer.size() >= needed
        {
            batch.bytes.clear();
            return Some(batch);
        }
        let size = needed.next_power_of_two().min(limits.max_buffer_size);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer uniforms"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Some(Self { buffer, bytes: Vec::with_capacity(size as usize), stride: stride as usize })
    }

    fn push(&mut self, values: &[f32; UNIFORM_FLOATS]) -> wgpu::BindingResource<'_> {
        let offset = self.bytes.len();
        for value in values {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        self.bytes.resize(offset + self.stride, 0);
        wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &self.buffer, offset: offset as u64, size: wgpu::BufferSize::new(Self::BLOCK) })
    }
}

/// The effect stage from `build`, or `None` with the reason logged if wgpu reported an error while
/// building it. A scope only takes errors of its own kind, and wgpu reports a shader the backend's
/// compiler rejects as an internal error (though its text says "Validation Error").
fn capture_fx_errors(device: &wgpu::Device, build: impl FnOnce() -> fx::FxPrograms) -> Option<fx::FxPrograms> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let stage = build();
    let mut usable = true;
    // wgpu panics unless scopes pop innermost first
    for popped in [poll_now(validation.pop()), poll_now(internal.pop())] {
        match popped {
            Some(None) => {}
            Some(Some(e)) => {
                log::warn!("GPU effects unavailable on this device, rendering them on the CPU: {e}");
                usable = false;
            }
            None => usable = false,
        }
    }
    usable.then_some(stage)
}

/// Poll a future once: wgpu's native error scopes resolve immediately. `None` if it is still
/// pending (then the caller assumes the worst).
fn poll_now<F: std::future::Future>(f: F) -> Option<F::Output> {
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}

/// A render pass drawing into the accumulator.
fn accum_pass<'e>(enc: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPass<'e> {
    timed_accum_pass(enc, view, load, None)
}

fn timed_accum_pass<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("layers"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

/// The output pixels a layer's quad can touch, as (x, y, width, height) clamped to the `w`×`h`
/// output with a one-pixel margin; None when it touches none. A non-finite matrix covers it all.
fn quad_bounds(l: &PlanLayer, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    let m = &l.matrix;
    let (fw, fh) = (l.size().0 as f64, l.size().1 as f64);
    let pts = [(0.0, 0.0), (fw, 0.0), (0.0, fh), (fw, fh)].map(|(x, y)| (m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f));
    if pts.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return Some((0, 0, w, h));
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (x, y) in pts {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    // in range before the cast (`as` saturates anyway; NaN is excluded above)
    let px = |v: f64, hi: u32| v.max(0.0).min(hi as f64) as u32;
    let (x0, y0) = (px(x0.floor() - 1.0, w), px(y0.floor() - 1.0, h));
    let (x1, y1) = (px(x1.ceil() + 1.0, w), px(y1.ceil() + 1.0, h));
    (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

#[cfg(test)]
mod blend_tests;
#[cfg(test)]
mod fx_tests;
#[cfg(test)]
mod tests;
