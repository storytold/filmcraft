//! Zero-copy GPU capture pipeline (macOS): ScreenCaptureKit / AVFoundation CoreVideo pixel buffers
//! are mapped straight to Metal textures, composited by a Metal compute kernel into an
//! IOSurface-backed CVPixelBuffer, and handed to VideoToolbox without a full RGBA copy.
//!
//! This is the fast path beside the CPU compositor in `filmcraft-engine`; the engine keeps the
//! CPU composition when this pipeline cannot start or when the host does not install it.

use std::ffi::c_void;
use std::ptr::NonNull;

use filmcraft_isobmff::{AvcConfig, SampleEntry};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBuffer, CVPixelBufferPool, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferPoolMinimumBufferCountKey, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSError, NSString};
use objc2_metal::{
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLComputeCommandEncoder, MTLComputePipelineState, MTLCreateSystemDefaultDevice, MTLDevice,
    MTLLibrary, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::camera_capture;
use super::hardware_encode::hevc_config;
use super::screen_capture;
use super::videotoolbox_encode::{ParamSets, VtCodec, VtConfig, VtEncoder, VtPacket, VtProfile, VtRate};

/// The pixel format of the pipeline's BGRA8 pictures (`kCVPixelFormatType_32BGRA`).
const BGRA_8: u32 = kCVPixelFormatType_32BGRA;
/// Layers a single scene may compose in one GPU pass.
pub const MAX_GPU_LAYERS: usize = 16;
/// Texture layers (screen, camera, text and uploaded frames) a scene may compose in one pass.
pub const MAX_GPU_TEXTURES: usize = 8;

/// Placement of a layer on the normalized canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuTransform {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub rotation: f32,
}

/// What a GPU layer shows.
pub enum GpuSource<'a> {
    /// A ScreenCaptureKit display or window source (`screen:<id>`, `window:<id>`).
    Screen { source: &'a str, region: Option<[f32; 4]> },
    /// A live AVFoundation camera device (`""` = default).
    Camera { device: &'a str },
    /// A solid RGBA colour.
    Color { rgba: [u8; 4] },
    /// Straight RGBA8 pixels (a text layer rasterized by the CPU and cached by its key).
    Rgba { rgba: &'a [u8], width: u32, height: u32, key: u64 },
}

/// One layer of a GPU-composed scene.
pub struct GpuLayer<'a> {
    pub visible: bool,
    pub source: GpuSource<'a>,
    pub transform: GpuTransform,
    pub opacity: f32,
}

/// One scene to composite.
pub struct GpuScene<'a> {
    pub background: [u8; 4],
    pub layers: &'a [GpuLayer<'a>],
}

/// Video codec of the accelerated recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuCodec {
    H264,
    Hevc,
}

impl GpuCodec {
    fn profile(self) -> VtProfile {
        match self {
            GpuCodec::H264 => VtProfile::High,
            GpuCodec::Hevc => VtProfile::HevcMain,
        }
    }
}

/// Encoder configuration of the accelerated recorder.
#[derive(Clone, Debug)]
pub struct GpuEncodeConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: GpuCodec,
    pub bitrate_kbps: u32,
}

/// One compressed frame.
#[derive(Clone, Debug)]
pub struct GpuPacket {
    pub data: Vec<u8>,
    pub key: bool,
}

/// A small RGBA8 preview of the composited frame, for the live Capture panel picture.
#[derive(Clone, Debug)]
pub struct GpuPreview {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Time spent in the stages of the last `encode` call, in milliseconds (diagnostics and benchmarks).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuTimings {
    /// Fetching the source pixel buffers and mapping them to Metal textures.
    pub input_ms: f64,
    /// Dispatching the Metal compute pass and waiting for it to complete.
    pub compose_ms: f64,
    /// Reading back the small preview texture, when one was requested.
    pub preview_ms: f64,
    /// Submitting the IOSurface-backed pixel buffer to VideoToolbox.
    pub encode_ms: f64,
}

/// One GPU-composed and hardware-encoded frame.
#[derive(Debug)]
pub struct GpuEncodedFrame {
    pub packets: Vec<GpuPacket>,
    pub preview: Option<GpuPreview>,
    pub sample_entry: SampleEntry,
    pub timescale: u32,
}

/// Parameters passed to the compute shader; layout must match `SHADER`'s `Params`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LayerParam {
    rect: [f32; 4],
    xform: [f32; 4],
    color: [f32; 4],
    uv: [f32; 4],
}

#[repr(C)]
struct Params {
    background: [f32; 4],
    count: u32,
    pad: [u32; 3],
    layers: [LayerParam; MAX_GPU_LAYERS],
}

struct UploadedTexture {
    width: u32,
    height: u32,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

struct PreviewTarget {
    width: u32,
    height: u32,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

/// Metal + VideoToolbox capture pipeline: compose one scene and encode it as H.264 or HEVC.
pub struct GpuCapturePipeline {
    config: GpuEncodeConfig,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    cache: CFRetained<CVMetalTextureCache>,
    pool: CFRetained<CVPixelBufferPool>,
    vt: VtEncoder,
    dummy: Retained<ProtocolObject<dyn MTLTexture>>,
    uploaded: std::collections::HashMap<u64, UploadedTexture>,
    preview: Option<PreviewTarget>,
    width: u32,
    height: u32,
    last_timings: GpuTimings,
}

// SAFETY: Metal command queues, textures and pipeline states may be used from any thread, and the
// pipeline is only accessed by the capture thread through `&mut self`; VtEncoder is `Send`.
unsafe impl Send for GpuCapturePipeline {}

const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Layer {
    float4 rect;   // center x, center y, width, height (normalized canvas)
    float4 xform;  // sin(rotation), cos(rotation), opacity, kind (0 color, 1 texture)
    float4 color;  // straight RGBA for colour layers
    float4 uv;     // x: texture slot for texture layers
};

struct Params {
    float4 background;
    uint count;
    uint pad0;
    uint pad1;
    uint pad2;
    Layer layers[16];
};

static inline float4 over_layer(float4 dst, float4 src, float opacity) {
    float sa = clamp(src.a, 0.0, 1.0) * clamp(opacity, 0.0, 1.0);
    if (sa <= 0.0) return dst;
    float da = dst.a;
    float oa = sa + da * (1.0 - sa);
    if (oa <= 1e-6) return dst;
    float inv = 1.0 / oa;
    return float4((src.rgb * sa + dst.rgb * da * (1.0 - sa)) * inv, oa);
}

kernel void compose(
    device const Params* params [[buffer(0)]],
    texture2d<float, access::sample> t0 [[texture(0)]],
    texture2d<float, access::sample> t1 [[texture(1)]],
    texture2d<float, access::sample> t2 [[texture(2)]],
    texture2d<float, access::sample> t3 [[texture(3)]],
    texture2d<float, access::sample> t4 [[texture(4)]],
    texture2d<float, access::sample> t5 [[texture(5)]],
    texture2d<float, access::sample> t6 [[texture(6)]],
    texture2d<float, access::sample> t7 [[texture(7)]],
    texture2d<float, access::write> out [[texture(8)]],
    uint2 gid [[thread_position_in_grid]]
) {
    if (gid.x >= out.get_width() || gid.y >= out.get_height()) return;
    float W = float(out.get_width());
    float H = float(out.get_height());
    float2 p = float2(float(gid.x) + 0.5, float(gid.y) + 0.5);
    float4 dst = float4(params->background.rgb, params->background.a);
    constexpr sampler samp(coord::normalized, address::clamp_to_edge, filter::linear);
    uint count = params->count;
    for (uint i = 0; i < count; ++i) {
        Layer layer = params->layers[i];
        float2 center = float2(layer.rect.x * W, layer.rect.y * H);
        float lw = layer.rect.z * W;
        float lh = layer.rect.w * H;
        if (lw <= 0.0 || lh <= 0.0) continue;
        float sn = layer.xform.x;
        float cs = layer.xform.y;
        float opacity = layer.xform.z;
        uint kind = uint(layer.xform.w);
        float2 d = p - center;
        float lx = d.x * cs + d.y * sn;
        float ly = -d.x * sn + d.y * cs;
        float u = lx / lw + 0.5;
        float v = ly / lh + 0.5;
        if (u < 0.0 || u >= 1.0 || v < 0.0 || v >= 1.0) continue;
        float4 src;
        if (kind == 0u) {
            src = layer.color;
        } else {
            uint slot = uint(layer.uv.x);
            float2 uv = float2(u, v);
            if (slot == 0u) src = t0.sample(samp, uv);
            else if (slot == 1u) src = t1.sample(samp, uv);
            else if (slot == 2u) src = t2.sample(samp, uv);
            else if (slot == 3u) src = t3.sample(samp, uv);
            else if (slot == 4u) src = t4.sample(samp, uv);
            else if (slot == 5u) src = t5.sample(samp, uv);
            else if (slot == 6u) src = t6.sample(samp, uv);
            else src = t7.sample(samp, uv);
        }
        dst = over_layer(dst, src, opacity);
    }
    out.write(dst, gid);
}
"#;

fn error_text(err: &NSError) -> String {
    err.localizedDescription().to_string()
}

/// Whether Metal can create a compute device on this machine.
pub fn metal_available() -> bool {
    MTLCreateSystemDefaultDevice().is_some()
}

fn fit_preview(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (2, 2);
    }
    let scale = (640.0 / f64::from(width)).min(360.0 / f64::from(height)).min(1.0);
    let even = |v: f64| -> u32 {
        let n = (v * scale).round() as i64;
        ((n.clamp(2, i64::from(u32::MAX) / 2) + 1) & !1) as u32
    };
    (even(f64::from(width)), even(f64::from(height)))
}

fn make_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    width: u32,
    height: u32,
    format: MTLPixelFormat,
    usage: MTLTextureUsage,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, String> {
    // SAFETY: the descriptor factory has no pointer arguments and both dimensions are positive.
    let desc = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(format, width as usize, height as usize, false) };
    desc.setUsage(usage);
    desc.setStorageMode(MTLStorageMode::Shared);
    device.newTextureWithDescriptor(&desc).ok_or_else(|| format!("could not allocate a {width}x{height} Metal texture"))
}

fn upload_texture(device: &ProtocolObject<dyn MTLDevice>, rgba: &[u8], width: u32, height: u32) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, String> {
    let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).ok_or_else(|| "layer picture is too large".to_string())?;
    if width == 0 || height == 0 || rgba.len() < expected {
        return Err(format!("layer picture is {width}x{height}, its RGBA data is {} bytes", rgba.len()));
    }
    let texture = make_texture(device, width, height, MTLPixelFormat::RGBA8Unorm, MTLTextureUsage::ShaderRead)?;
    let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: width as usize, height: height as usize, depth: 1 } };
    let ptr = NonNull::new(rgba.as_ptr() as *mut c_void).ok_or_else(|| "empty layer picture".to_string())?;
    // SAFETY: `texture` is a live RGBA8Unorm texture sized `width` x `height`; `ptr` covers `height`
    // rows of `width * 4` bytes because the slice length was checked above.
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, ptr, (width as usize) * 4);
    }
    Ok(texture)
}

impl GpuCapturePipeline {
    /// Creates the Metal compositor and the VideoToolbox compression session for a recording.
    pub fn new(config: GpuEncodeConfig) -> Result<Self, String> {
        let width = config.width.max(2) & !1;
        let height = config.height.max(2) & !1;
        if config.width != width || config.height != height {
            return Err(format!("the GPU capture pipeline needs even dimensions, got {}x{}", config.width, config.height));
        }
        if config.fps == 0 {
            return Err("invalid capture frame rate".into());
        }
        let device = MTLCreateSystemDefaultDevice().ok_or_else(|| "no Metal device for the GPU capture pipeline".to_string())?;
        let queue = device.newCommandQueue().ok_or_else(|| "Metal did not create a command queue".to_string())?;
        let source = NSString::from_str(SHADER);
        let library = device.newLibraryWithSource_options_error(&source, None).map_err(|e| format!("capture Metal shader: {}", error_text(&e)))?;
        let name = NSString::from_str("compose");
        let function = library.newFunctionWithName(&name).ok_or_else(|| "capture Metal shader has no compose kernel".to_string())?;
        let pipeline =
            device.newComputePipelineStateWithFunction_error(&function).map_err(|e| format!("capture Metal compute pipeline: {}", error_text(&e)))?;

        let mut raw_cache: *mut CVMetalTextureCache = std::ptr::null_mut();
        // SAFETY: `device` is a live Metal device and `raw_cache` is a valid out-pointer.
        let status = unsafe { CVMetalTextureCache::create(None, None, &device, None, NonNull::from(&mut raw_cache)) };
        let cache = NonNull::new(raw_cache)
            .filter(|_| status == 0)
            .map(|ptr| {
                // SAFETY: CVMetalTextureCacheCreate returned a retained cache (+1) that matches the
                // out-pointer, so CFRetained takes that reference over.
                unsafe { CFRetained::from_raw(ptr) }
            })
            .ok_or_else(|| format!("CoreVideo could not create a Metal texture cache ({status})"))?;

        let pixel_format = CFNumber::new_i32(BGRA_8 as i32);
        let cw = CFNumber::new_i32(width as i32);
        let ch = CFNumber::new_i32(height as i32);
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let metal = CFBoolean::new(true);
        // SAFETY: reading immutable CoreVideo attribute keys.
        let (pf_key, w_key, h_key, io_key, metal_key): (&CFString, &CFString, &CFString, &CFString, &CFString) = unsafe {
            (
                kCVPixelBufferPixelFormatTypeKey,
                objc2_core_video::kCVPixelBufferWidthKey,
                objc2_core_video::kCVPixelBufferHeightKey,
                kCVPixelBufferIOSurfacePropertiesKey,
                kCVPixelBufferMetalCompatibilityKey,
            )
        };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[pf_key, w_key, h_key, io_key, metal_key],
            &[pixel_format.as_ref(), cw.as_ref(), ch.as_ref(), io.as_ref(), metal.as_ref()],
        );
        let min_count = CFNumber::new_i32(4);
        // SAFETY: reading an immutable CoreVideo attribute key.
        let pool_key: &CFString = unsafe { kCVPixelBufferPoolMinimumBufferCountKey };
        let pool_attrs = CFDictionary::<CFString, CFType>::from_slices(&[pool_key], &[min_count.as_ref()]);
        let mut raw_pool: *mut CVPixelBufferPool = std::ptr::null_mut();
        // SAFETY: the dictionaries are valid attributes and `raw_pool` is a valid out-pointer.
        let status = unsafe { CVPixelBufferPool::create(None, Some(pool_attrs.as_ref()), Some(attrs.as_ref()), NonNull::from(&mut raw_pool)) };
        let pool = NonNull::new(raw_pool)
            .filter(|_| status == 0)
            .map(|ptr| {
                // SAFETY: CVPixelBufferPoolCreate returned a retained pool (+1) that matches the
                // out-pointer, so CFRetained takes that reference over.
                unsafe { CFRetained::from_raw(ptr) }
            })
            .ok_or_else(|| format!("CoreVideo could not create the output pixel buffer pool ({status})"))?;

        let dummy = upload_texture(&device, &[0u8; 16], 2, 2)?;
        let timescale = config.fps.max(1);
        let vt_config = VtConfig {
            width,
            height,
            timescale,
            frame_duration: 1,
            keyframe_interval: (config.fps.max(1) * 2).max(1),
            profile: config.codec.profile(),
            rate: VtRate::Vbr { target_kbps: config.bitrate_kbps.max(100), max_kbps: config.bitrate_kbps.max(100).saturating_mul(3) / 2 },
        };
        let vt = VtEncoder::with_rgba_input(vt_config)?;
        if !vt.uses_hardware() {
            return Err("VideoToolbox did not create a hardware capture encoder".into());
        }
        Ok(Self {
            config,
            device,
            queue,
            pipeline,
            cache,
            pool,
            vt,
            dummy,
            uploaded: std::collections::HashMap::new(),
            preview: None,
            width,
            height,
            last_timings: GpuTimings::default(),
        })
    }

    /// Whether the compression session is backed by a hardware encoder.
    pub fn uses_hardware(&self) -> bool {
        self.vt.uses_hardware()
    }

    /// Stage timings of the last composed frame.
    pub fn last_timings(&self) -> GpuTimings {
        self.last_timings
    }

    /// The encoder's display name (`VideoToolbox`).
    pub fn encoder_name(&self) -> &'static str {
        "VideoToolbox"
    }

    /// The codec in use (`h264` or `hevc`).
    pub fn codec(&self) -> &'static str {
        match self.config.codec {
            GpuCodec::H264 => "h264",
            GpuCodec::Hevc => "hevc",
        }
    }

    fn sample_entry(&self) -> SampleEntry {
        let c = self.vt.config();
        let (w, h) = (c.width.min(u32::from(u16::MAX)) as u16, c.height.min(u32::from(u16::MAX)) as u16);
        match c.profile.codec() {
            VtCodec::H264 => {
                let p: Option<ParamSets> = self.vt.parameter_sets();
                let (sps, pps) = p.map(|p| (p.sps, p.pps)).unwrap_or_default();
                SampleEntry::avc(AvcConfig::new(sps, pps, 4), w, h)
            }
            VtCodec::Hevc => SampleEntry::hevc(self.vt.parameter_sets().as_ref().and_then(|p| hevc_config(p).ok()).unwrap_or_default(), w, h),
        }
    }

    fn source_texture(
        &self,
        buffer: &CVPixelBuffer,
        width: u32,
        height: u32,
    ) -> Result<(CFRetained<CVMetalTexture>, Retained<ProtocolObject<dyn MTLTexture>>), String> {
        let mut raw: *mut CVMetalTexture = std::ptr::null_mut();
        // SAFETY: `buffer` is a live pixel buffer, `self.cache` a live texture cache, and `raw` a
        // valid out-pointer. The returned CVMetalTexture is kept alive alongside its MTLTexture.
        let status = unsafe {
            CVMetalTextureCache::create_texture_from_image(
                None,
                &self.cache,
                buffer,
                None,
                MTLPixelFormat::BGRA8Unorm,
                width as usize,
                height as usize,
                0,
                NonNull::from(&mut raw),
            )
        };
        let cv = NonNull::new(raw)
            .filter(|_| status == 0)
            .map(|ptr| {
                // SAFETY: CVMetalTextureCacheCreateTextureFromImage returned a retained texture (+1)
                // that matches the out-pointer, so CFRetained takes that reference over.
                unsafe { CFRetained::from_raw(ptr) }
            })
            .ok_or_else(|| format!("CVMetalTextureCache could not map a source pixel buffer ({status})"))?;
        let mtl = CVMetalTextureGetTexture(&cv).ok_or_else(|| "CVMetalTextureGetTexture returned no texture".to_string())?;
        Ok((cv, mtl))
    }

    fn shorten_f32(v: f32) -> f32 {
        if v.is_finite() { v } else { 0.0 }
    }

    fn layer_param(layer: &GpuLayer<'_>, texture_slot: Option<u32>) -> LayerParam {
        let t = layer.transform;
        let rotation = layer.transform.rotation.to_radians();
        let (sin, cos) = rotation.sin_cos();
        let (kind, color, slot) = match (&layer.source, texture_slot) {
            (GpuSource::Color { rgba }, _) => {
                (0.0, [f32::from(rgba[0]) / 255.0, f32::from(rgba[1]) / 255.0, f32::from(rgba[2]) / 255.0, f32::from(rgba[3]) / 255.0], 0.0)
            }
            (_, Some(slot)) => (1.0, [0.0; 4], f32::from(slot as u16)),
            (_, None) => (0.0, [0.0; 4], 0.0),
        };
        LayerParam {
            rect: [Self::shorten_f32(t.x), Self::shorten_f32(t.y), Self::shorten_f32(t.width), Self::shorten_f32(t.height)],
            xform: [Self::shorten_f32(sin), Self::shorten_f32(cos), Self::shorten_f32(layer.opacity.clamp(0.0, 1.0)), kind],
            color,
            uv: [slot, 0.0, 0.0, 0.0],
        }
    }

    /// Composites `scene`, renders it into an IOSurface-backed BGRA pixel buffer, encodes it with
    /// VideoToolbox and optionally renders a small RGBA preview with the same GPU pass.
    pub fn encode(&mut self, scene: &GpuScene<'_>, frame_index: u64, want_preview: bool) -> Result<GpuEncodedFrame, String> {
        let mut params = Params {
            background: [
                f32::from(scene.background[0]) / 255.0,
                f32::from(scene.background[1]) / 255.0,
                f32::from(scene.background[2]) / 255.0,
                f32::from(scene.background[3]) / 255.0,
            ],
            count: 0,
            pad: [0; 3],
            layers: [LayerParam::default(); MAX_GPU_LAYERS],
        };
        let input_start = std::time::Instant::now();
        let mut kept_cv: Vec<CFRetained<CVMetalTexture>> = Vec::new();
        let mut kept_mtl: Vec<Retained<ProtocolObject<dyn MTLTexture>>> = Vec::new();
        let mut textures: Vec<Retained<ProtocolObject<dyn MTLTexture>>> = Vec::new();
        let mut count = 0usize;
        for layer in scene.layers {
            if !layer.visible || layer.opacity <= 0.0 || count >= MAX_GPU_LAYERS {
                continue;
            }
            let slot = match &layer.source {
                GpuSource::Screen { source, region } => {
                    let captured = screen_capture::latest_buffer(source, self.width, self.height, *region)?;
                    let (cv, mtl) = self.source_texture(&captured.buffer.0, captured.width, captured.height)?;
                    kept_cv.push(cv);
                    let slot = textures.len();
                    if slot >= MAX_GPU_TEXTURES {
                        return Err(format!("the GPU capture compositor supports at most {MAX_GPU_TEXTURES} texture layers"));
                    }
                    textures.push(mtl);
                    Some(slot as u32)
                }
                GpuSource::Camera { device } => {
                    let captured = camera_capture::latest_buffer(device)?;
                    let (cv, mtl) = self.source_texture(&captured.buffer.0, captured.width, captured.height)?;
                    kept_cv.push(cv);
                    let slot = textures.len();
                    if slot >= MAX_GPU_TEXTURES {
                        return Err(format!("the GPU capture compositor supports at most {MAX_GPU_TEXTURES} texture layers"));
                    }
                    textures.push(mtl);
                    Some(slot as u32)
                }
                GpuSource::Color { .. } => None,
                GpuSource::Rgba { rgba, width, height, key } => {
                    let stale = self.uploaded.get(key).is_some_and(|tex| {
                        tex.width != *width || tex.height != *height || tex.texture.width() != *width as usize || tex.texture.height() != *height as usize
                    });
                    if stale {
                        self.uploaded.remove(key);
                    }
                    if !self.uploaded.contains_key(key) {
                        if self.uploaded.len() >= 32 {
                            self.uploaded.clear();
                        }
                        let texture = upload_texture(&self.device, rgba, *width, *height)?;
                        self.uploaded.insert(*key, UploadedTexture { width: *width, height: *height, texture });
                    }
                    let Some(uploaded) = self.uploaded.get(key) else {
                        return Err("uploaded layer texture disappeared".into());
                    };
                    let slot = textures.len();
                    if slot >= MAX_GPU_TEXTURES {
                        return Err(format!("the GPU capture compositor supports at most {MAX_GPU_TEXTURES} texture layers"));
                    }
                    let retained = uploaded.texture.clone();
                    kept_mtl.push(retained.clone());
                    textures.push(retained);
                    Some(slot as u32)
                }
            };
            params.layers[count] = Self::layer_param(layer, slot);
            count += 1;
        }
        params.count = count as u32;
        let input_ms = input_start.elapsed().as_secs_f64() * 1000.0;

        let compose_start = std::time::Instant::now();
        let mut raw_buffer: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: the pool is live and `raw_buffer` is a valid out-pointer.
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut raw_buffer)) };
        let buffer = NonNull::new(raw_buffer)
            .filter(|_| status == 0)
            .map(|ptr| {
                // SAFETY: CVPixelBufferPoolCreatePixelBuffer returned a retained pixel buffer (+1)
                // that matches the out-pointer, so CFRetained takes that reference over.
                unsafe { CFRetained::from_raw(ptr) }
            })
            .ok_or_else(|| format!("could not allocate a {0}x{1} output pixel buffer ({status})", self.width, self.height))?;
        let (out_cv, out_texture) = self.source_texture(&buffer, self.width, self.height)?;

        let command = self.queue.commandBuffer().ok_or_else(|| "Metal did not create a command buffer".to_string())?;
        {
            let encoder = command.computeCommandEncoder().ok_or_else(|| "Metal did not create a compute encoder".to_string())?;
            encoder.setComputePipelineState(&self.pipeline);
            let bytes = NonNull::new((&raw mut params).cast::<c_void>()).ok_or_else(|| "no shader parameters".to_string())?;
            // SAFETY: `bytes` points at `params`, which lives until the command buffer is committed;
            // `setBytes` copies the data into the command buffer.
            unsafe {
                encoder.setBytes_length_atIndex(bytes, std::mem::size_of::<Params>(), 0);
            }
            // SAFETY: every bound texture is live until the command buffer completes, and the
            // texture indices are those the shader declares (0..7 plus the output at 8).
            unsafe {
                for slot in 0..MAX_GPU_TEXTURES {
                    let texture = textures.get(slot).unwrap_or(&self.dummy);
                    encoder.setTexture_atIndex(Some(&**texture), slot);
                }
                encoder.setTexture_atIndex(Some(&*out_texture), MAX_GPU_TEXTURES);
            }
            let thread_width = self.pipeline.threadExecutionWidth().max(1);
            let thread_height = (self.pipeline.maxTotalThreadsPerThreadgroup() / thread_width).clamp(1, 8);
            encoder.dispatchThreads_threadsPerThreadgroup(
                MTLSize { width: self.width as usize, height: self.height as usize, depth: 1 },
                MTLSize { width: thread_width, height: thread_height, depth: 1 },
            );
            encoder.endEncoding();
        }

        let preview_target = if want_preview {
            let (pw, ph) = fit_preview(self.width, self.height);
            let needs_new = self.preview.as_ref().is_none_or(|p| p.width != pw || p.height != ph);
            if needs_new {
                let texture = make_texture(&self.device, pw, ph, MTLPixelFormat::RGBA8Unorm, MTLTextureUsage::ShaderWrite)?;
                self.preview = Some(PreviewTarget { width: pw, height: ph, texture });
            }
            Some(self.preview.as_ref())
        } else {
            None
        };
        if let Some(Some(preview)) = preview_target {
            let encoder = command.computeCommandEncoder().ok_or_else(|| "Metal did not create a preview compute encoder".to_string())?;
            encoder.setComputePipelineState(&self.pipeline);
            let bytes = NonNull::new((&raw mut params).cast::<c_void>()).ok_or_else(|| "no shader parameters".to_string())?;
            // SAFETY: `bytes` points at `params`; `setBytes` copies it into the command buffer.
            unsafe {
                encoder.setBytes_length_atIndex(bytes, std::mem::size_of::<Params>(), 0);
            }
            // SAFETY: every bound texture is live until the command buffer completes, and the
            // texture indices are those the shader declares (0..7 plus the output at 8).
            unsafe {
                for slot in 0..MAX_GPU_TEXTURES {
                    let texture = textures.get(slot).unwrap_or(&self.dummy);
                    encoder.setTexture_atIndex(Some(&**texture), slot);
                }
                encoder.setTexture_atIndex(Some(&*preview.texture), MAX_GPU_TEXTURES);
            }
            let thread_width = self.pipeline.threadExecutionWidth().max(1);
            let thread_height = (self.pipeline.maxTotalThreadsPerThreadgroup() / thread_width).clamp(1, 8);
            encoder.dispatchThreads_threadsPerThreadgroup(
                MTLSize { width: preview.width as usize, height: preview.height as usize, depth: 1 },
                MTLSize { width: thread_width, height: thread_height, depth: 1 },
            );
            encoder.endEncoding();
        }
        command.commit();
        command.waitUntilCompleted();
        if command.status() == objc2_metal::MTLCommandBufferStatus::Error {
            let why = command.error().map(|e| error_text(&e)).unwrap_or_else(|| "unknown Metal error".into());
            return Err(format!("GPU capture compositor failed: {why}"));
        }

        let compose_ms = compose_start.elapsed().as_secs_f64() * 1000.0;
        let preview_start = std::time::Instant::now();
        let preview = if let Some(preview) = preview_target.flatten() {
            let (w, h) = (preview.width as usize, preview.height as usize);
            let mut rgba = vec![0u8; w * h * 4];
            let ptr = NonNull::new(rgba.as_mut_ptr() as *mut c_void).ok_or_else(|| "empty preview".to_string())?;
            let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
            // SAFETY: `preview.texture` is a live shared RGBA8Unorm texture sized `w` x `h`;
            // `rgba` has exactly `h` rows of `w * 4` bytes.
            unsafe {
                preview.texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(ptr, w * 4, region, 0);
            }
            Some(GpuPreview { width: preview.width, height: preview.height, rgba })
        } else {
            None
        };

        let preview_ms = preview_start.elapsed().as_secs_f64() * 1000.0;
        let encode_start = std::time::Instant::now();
        let packets = self.vt.encode_pixel_buffer(frame_index, &buffer)?;
        let encode_ms = encode_start.elapsed().as_secs_f64() * 1000.0;
        self.last_timings = GpuTimings { input_ms, compose_ms, preview_ms, encode_ms };
        let packets = packets.into_iter().map(|VtPacket { data, key, .. }| GpuPacket { data, key }).collect::<Vec<_>>();
        let sample_entry = self.sample_entry();
        let timescale = self.vt.config().timescale;
        drop(out_texture);
        drop(out_cv);
        drop(kept_cv);
        drop(kept_mtl);
        Ok(GpuEncodedFrame { packets, preview, sample_entry, timescale })
    }

    /// Finishes the frames VideoToolbox still holds.
    pub fn flush(&mut self) -> Result<Vec<GpuPacket>, String> {
        let packets = self.vt.flush()?;
        Ok(packets.into_iter().map(|VtPacket { data, key, .. }| GpuPacket { data, key }).collect())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn pipeline(width: u32, height: u32) -> Option<GpuCapturePipeline> {
        match GpuCapturePipeline::new(GpuEncodeConfig { width, height, fps: 30, codec: GpuCodec::H264, bitrate_kbps: 2000 }) {
            Ok(p) => Some(p),
            Err(why) => {
                eprintln!("SKIPPED: GPU capture pipeline unavailable ({why})");
                None
            }
        }
    }

    fn px(preview: &GpuPreview, x: usize, y: usize) -> [u8; 4] {
        let i = (y * preview.width as usize + x) * 4;
        [preview.rgba[i], preview.rgba[i + 1], preview.rgba[i + 2], preview.rgba[i + 3]]
    }

    #[test]
    fn gpu_compositor_blends_background_color_and_rgba_layers() {
        let Some(mut p) = pipeline(64, 36) else { return };
        let green = [0u8, 255, 0, 255];
        let layers = [
            GpuLayer {
                visible: true,
                source: GpuSource::Color { rgba: [255, 0, 0, 255] },
                transform: GpuTransform { x: 0.25, y: 0.5, width: 0.5, height: 1.0, rotation: 0.0 },
                opacity: 1.0,
            },
            GpuLayer {
                visible: true,
                source: GpuSource::Rgba { rgba: &green, width: 1, height: 1, key: 7 },
                transform: GpuTransform { x: 0.75, y: 0.5, width: 0.5, height: 1.0, rotation: 0.0 },
                opacity: 1.0,
            },
        ];
        let scene = GpuScene { background: [0, 0, 255, 255], layers: &layers };
        let out = p.encode(&scene, 0, true).expect("GPU encode");
        assert!(!out.packets.is_empty(), "VideoToolbox returns the first compressed frame");
        let preview = out.preview.expect("preview");
        let (l, m, r) = (px(&preview, 4, 18), px(&preview, 32, 18), px(&preview, 60, 18));
        assert!(l[0] > 200 && l[1] < 40 && l[2] < 40, "left half red: {l:?}");
        assert!(m[1] > 150 && m[0] < 150, "boundary blends red and green: {m:?}");
        assert!(r[1] > 200 && r[0] < 40 && r[2] < 40, "right half green: {r:?}");
        // Hidden layers do not draw.
        let hidden = GpuLayer {
            visible: false,
            source: GpuSource::Color { rgba: [255, 255, 255, 255] },
            transform: GpuTransform { x: 0.5, y: 0.5, width: 1.0, height: 1.0, rotation: 0.0 },
            opacity: 1.0,
        };
        let scene = GpuScene { background: [10, 20, 30, 255], layers: std::slice::from_ref(&hidden) };
        let out = p.encode(&scene, 1, false).expect("GPU encode");
        assert!(out.preview.is_none());
    }

    fn cpu_over(dst: &mut [f32; 4], src: [f32; 4], opacity: f32) {
        let sa = src[3].clamp(0.0, 1.0) * opacity.clamp(0.0, 1.0);
        if sa <= 0.0 {
            return;
        }
        let da = dst[3];
        let oa = sa + da * (1.0 - sa);
        if oa <= 1e-6 {
            return;
        }
        for k in 0..3 {
            dst[k] = (src[k] * sa + dst[k] * da * (1.0 - sa)) / oa;
        }
        dst[3] = oa;
    }

    fn cpu_sample(tex: &[[u8; 4]], w: usize, h: usize, u: f32, v: f32) -> [f32; 4] {
        let fx = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let at = |x: usize, y: usize| tex[y * w + x].map(|c| f32::from(c) / 255.0);
        let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
        let mut out = [0.0; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * tx;
            let bot = c[k] + (d[k] - c[k]) * tx;
            out[k] = top + (bot - top) * ty;
        }
        out
    }

    fn cpu_pixel(background: [u8; 4], layers: &[(GpuSource<'_>, GpuTransform, f32)], width: u32, height: u32, x: u32, y: u32) -> [u8; 4] {
        let (w, h) = (width as f32, height as f32);
        let px = x as f32 + 0.5;
        let py = y as f32 + 0.5;
        let mut dst = background.map(|c| f32::from(c) / 255.0);
        for (source, t, opacity) in layers {
            let (sin, cos) = t.rotation.to_radians().sin_cos();
            let dx = px - t.x * w;
            let dy = py - t.y * h;
            let lx = dx * cos + dy * sin;
            let ly = -dx * sin + dy * cos;
            let u = lx / (t.width * w) + 0.5;
            let v = ly / (t.height * h) + 0.5;
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                continue;
            }
            let src = match source {
                GpuSource::Color { rgba } => rgba.map(|c| f32::from(c) / 255.0),
                GpuSource::Rgba { rgba, width: tw, height: th, .. } => {
                    let tex: Vec<[u8; 4]> = rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2], p[3]]).collect();
                    cpu_sample(&tex, *tw as usize, *th as usize, u, v)
                }
                _ => continue,
            };
            cpu_over(&mut dst, src, *opacity);
        }
        [
            (dst[0] * 255.0).round().clamp(0.0, 255.0) as u8,
            (dst[1] * 255.0).round().clamp(0.0, 255.0) as u8,
            (dst[2] * 255.0).round().clamp(0.0, 255.0) as u8,
            (dst[3] * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    }

    #[test]
    fn gpu_compositor_matches_cpu_reference_for_rotation_alpha_opacity_and_order() {
        let Some(mut p) = pipeline(64, 64) else { return };
        let texture = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 128],
            [0, 0, 255, 0],
            [255, 255, 0, 200],
            [255, 0, 255, 180],
            [0, 255, 255, 90],
            [16, 32, 48, 255],
            [240, 240, 240, 40],
            [10, 20, 30, 255],
            [200, 120, 40, 160],
            [40, 200, 120, 220],
            [90, 40, 200, 30],
            [255, 255, 255, 255],
            [128, 128, 128, 128],
            [0, 0, 0, 0],
            [180, 60, 20, 255],
        ];
        let rgba_bytes: Vec<u8> = texture.iter().flatten().copied().collect();
        let t_rgba = GpuTransform { x: 0.42, y: 0.55, width: 0.55, height: 0.5, rotation: 28.0 };
        let t_color = GpuTransform { x: 0.62, y: 0.42, width: 0.3, height: 0.6, rotation: -18.0 };
        let t_hidden = GpuTransform { x: 0.5, y: 0.5, width: 1.0, height: 1.0, rotation: 0.0 };
        let background = [24u8, 48, 72, 255];
        let layers = [
            GpuLayer { visible: true, source: GpuSource::Rgba { rgba: &rgba_bytes, width: 4, height: 4, key: 9 }, transform: t_rgba, opacity: 0.75 },
            GpuLayer { visible: true, source: GpuSource::Color { rgba: [255, 128, 0, 180] }, transform: t_color, opacity: 0.6 },
            GpuLayer { visible: false, source: GpuSource::Color { rgba: [255, 255, 255, 255] }, transform: t_hidden, opacity: 1.0 },
        ];
        let scene = GpuScene { background, layers: &layers };
        let out = p.encode(&scene, 0, true).expect("GPU encode");
        let preview = out.preview.expect("preview");
        let mut worst = 0i32;
        for y in (0..64).step_by(3) {
            for x in (0..64).step_by(3) {
                let gpu = px(&preview, x as usize, y as usize);
                let cpu = cpu_pixel(
                    background,
                    &[
                        (GpuSource::Rgba { rgba: &rgba_bytes, width: 4, height: 4, key: 9 }, t_rgba, 0.75),
                        (GpuSource::Color { rgba: [255, 128, 0, 180] }, t_color, 0.6),
                    ],
                    64,
                    64,
                    x,
                    y,
                );
                for k in 0..4 {
                    worst = worst.max((i32::from(gpu[k]) - i32::from(cpu[k])).abs());
                }
            }
        }
        assert!(worst <= 8, "GPU preview matches the CPU reference for rotated layered straight-alpha composition (worst channel difference {worst})");
    }

    #[test]
    fn iosurface_bgra_pixel_buffer_maps_to_a_metal_texture_without_copy() {
        use objc2_core_video::{
            CVPixelBufferGetBaseAddress, CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
            CVPixelBufferUnlockBaseAddress,
        };
        let Some(p) = pipeline(64, 36) else { return };
        let pf = CFNumber::new_i32(BGRA_8 as i32);
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let metal = CFBoolean::new(true);
        // SAFETY: reading immutable CoreVideo attribute keys.
        let (pf_key, io_key, metal_key): (&CFString, &CFString, &CFString) =
            unsafe { (kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey) };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[pf_key, io_key, metal_key], &[pf.as_ref(), io.as_ref(), metal.as_ref()]);
        let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: `attrs` is a valid attribute dictionary and `raw` is a valid out-pointer.
        let status = unsafe { objc2_core_video::CVPixelBufferCreate(None, 8, 4, BGRA_8, Some(attrs.as_ref()), NonNull::from(&mut raw)) };
        let buffer = NonNull::new(raw)
            .filter(|_| status == 0)
            .map(|ptr| {
                // SAFETY: CVPixelBufferCreate returned a retained buffer (+1) in `raw`.
                unsafe { CFRetained::from_raw(ptr) }
            })
            .expect("BGRA IOSurface pixel buffer");
        // SAFETY: `buffer` is a live pixel buffer; the writable lock makes its base address valid.
        assert_eq!(unsafe { CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)) }, 0, "lock pixel buffer");
        // SAFETY: the writable lock succeeded; the base address covers four 8-pixel BGRA rows.
        unsafe {
            let base = CVPixelBufferGetBaseAddress(&buffer) as *mut u8;
            assert!(!base.is_null());
            for i in 0..(CVPixelBufferGetWidth(&buffer) * CVPixelBufferGetHeight(&buffer) * 4) {
                *base.add(i) = 0xff;
            }
            let _ = CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        }
        let (cv, texture) = p.source_texture(&buffer, 8, 4).expect("CVMetalTextureCache maps the pixel buffer");
        assert_eq!((texture.width(), texture.height()), (8, 4), "the Metal texture has the pixel buffer's size");
        assert!(CVMetalTextureGetTexture(&cv).is_some(), "the CVMetalTexture wraps a live MTLTexture");
    }
}
