//! A decoded VideoToolbox picture drawn where the media engine left it: no copy.
//!
//! The decoder hands its IOSurface-backed pixel buffers on as [`filmcraft_frame::Surface`]s
//! (`videotoolbox::set_surface_frames`). Reading one out on the CPU faults in every page of the
//! picture (a 4K 10-bit 4:2:2 frame is 33 MB) and uploading the copy to the GPU writes it again.
//! Here each plane of the buffer becomes a Metal texture over the same memory (CoreVideo's texture
//! cache), wrapped as a wgpu texture with `wgpu::hal::metal::Device::texture_from_raw`: R8 / RG8
//! for 8-bit pictures, R16 / RG16 for 10-bit ones (the value in the high bits, as P010 / P210
//! hold it), so the compositor samples what the decoder wrote.
//!
//! The picture is held until wgpu destroys the texture, which it does only after the GPU has
//! finished every submission that read it, so the decoder's pool cannot hand the buffer out again
//! while a frame still draws from it.
//!
//! Whatever cannot be wrapped (a buffer that is not an IOSurface, a cache that refuses) says why,
//! and the caller reads the picture out instead.

use std::ffi::c_void;
use std::ptr::{NonNull, null};

use filmcraft_frame::Surface;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFRetained, CFType};
use objc2_metal::{MTLPixelFormat, MTLTexture, MTLTextureType};

type CFTypeRef = *const c_void;
type CVReturn = i32;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVMetalTextureCacheCreate(alloc: CFTypeRef, cache_attributes: CFTypeRef, device: *const c_void, texture_attributes: CFTypeRef, out: *mut CFTypeRef) -> CVReturn;
    fn CVMetalTextureCacheCreateTextureFromImage(
        alloc: CFTypeRef,
        cache: CFTypeRef,
        image: CFTypeRef,
        texture_attributes: CFTypeRef,
        format: usize,
        width: usize,
        height: usize,
        plane: usize,
        out: *mut CFTypeRef,
    ) -> CVReturn;
    fn CVMetalTextureCacheFlush(cache: CFTypeRef, options: u64);
    fn CVMetalTextureGetTexture(texture: CFTypeRef) -> *mut c_void;
}

/// An owned CoreFoundation reference, released on drop.
struct Cf(CFRetained<CFType>);

// SAFETY: CoreFoundation reference counting is atomic and a CVMetalTexture / cache may be released
// from any thread.
unsafe impl Send for Cf {}
// SAFETY: as above; the cache's own entry points are thread-safe.
unsafe impl Sync for Cf {}

impl Cf {
    /// Take over a "Create"-rule reference.
    fn own(raw: CFTypeRef) -> Option<Cf> {
        // SAFETY: the caller passes a +1 reference from a CoreVideo "Create" call.
        NonNull::new(raw as *mut CFType).map(|p| Cf(unsafe { CFRetained::from_raw(p) }))
    }

    fn raw(&self) -> CFTypeRef {
        CFRetained::as_ptr(&self.0).as_ptr() as CFTypeRef
    }
}

/// Turns decoded pictures into textures of one wgpu device.
pub struct TextureCache {
    cache: Cf,
}

/// The wgpu and Metal formats of a picture's two planes.
fn plane_formats(bits: u32) -> [(wgpu::TextureFormat, MTLPixelFormat); 2] {
    if bits == 8 {
        [(wgpu::TextureFormat::R8Unorm, MTLPixelFormat::R8Unorm), (wgpu::TextureFormat::Rg8Unorm, MTLPixelFormat::RG8Unorm)]
    } else {
        [(wgpu::TextureFormat::R16Unorm, MTLPixelFormat::R16Unorm), (wgpu::TextureFormat::Rg16Unorm, MTLPixelFormat::RG16Unorm)]
    }
}

impl TextureCache {
    /// A cache for `device`; an error where the device is not Metal, cannot sample 16-bit
    /// normalized textures, or CoreVideo will not make a cache for it.
    pub fn new(device: &wgpu::Device) -> Result<TextureCache, String> {
        if !device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
            return Err("the GPU device has no 16-bit normalized textures".into());
        }
        // SAFETY: the raw device is only read for the call, while `device` lives.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.ok_or("the GPU device is not a Metal device")?;
        let raw: *const c_void = Retained::as_ptr(hal.raw_device()).cast();
        let mut cache: CFTypeRef = null();
        // SAFETY: a texture cache over a live MTLDevice, which the cache retains.
        let status = unsafe { CVMetalTextureCacheCreate(null(), null(), raw, null(), &mut cache) };
        let cache = Cf::own(cache).filter(|_| status == 0).ok_or_else(|| format!("CoreVideo made no Metal texture cache (CVReturn {status})"))?;
        Ok(TextureCache { cache })
    }

    /// The picture as textures over its own memory: its luma plane and interleaved CbCr plane, or
    /// for a packed A, Y', Cb, Cr picture the one RGBA16 texture whose channels are those four.
    pub fn wrap(&self, device: &wgpu::Device, surface: &Surface) -> Result<Vec<wgpu::Texture>, String> {
        if surface.packed_alpha {
            let size = (surface.size.0 as usize, surface.size.1 as usize);
            let one = self.plane(device, surface, 0, (wgpu::TextureFormat::Rgba16Unorm, MTLPixelFormat::RGBA16Unorm), size)?;
            // SAFETY: a live cache.
            unsafe { CVMetalTextureCacheFlush(self.cache.raw(), 0) };
            return Ok(vec![one]);
        }
        let (w, h) = (surface.size.0 as usize, surface.size.1 as usize);
        let (_, sy) = surface.chroma.shifts();
        let sizes = [(w, h), (w.div_ceil(2), h.div_ceil(1 << sy))];
        let mut out = Vec::with_capacity(2);
        for (plane, (formats, size)) in plane_formats(surface.bits).into_iter().zip(sizes).enumerate() {
            out.push(self.plane(device, surface, plane, formats, size)?);
        }
        // the cache drops what it holds for textures already released
        // SAFETY: a live cache.
        unsafe { CVMetalTextureCacheFlush(self.cache.raw(), 0) };
        let uv = out.pop().ok_or("no chroma plane")?;
        let y = out.pop().ok_or("no luma plane")?;
        Ok(vec![y, uv])
    }

    fn plane(
        &self,
        device: &wgpu::Device,
        surface: &Surface,
        plane: usize,
        (fmt, mtl_fmt): (wgpu::TextureFormat, MTLPixelFormat),
        (pw, ph): (usize, usize),
    ) -> Result<wgpu::Texture, String> {
        let mut cv: CFTypeRef = null();
        // SAFETY: the cache is live and the surface's native handle is a live CVPixelBuffer (the
        // surface owns it); the out reference is +1.
        let status = unsafe {
            CVMetalTextureCacheCreateTextureFromImage(null(), self.cache.raw(), surface.source().native_handle(), null(), mtl_fmt.0 as usize, pw, ph, plane, &mut cv)
        };
        let cv = Cf::own(cv).filter(|_| status == 0).ok_or_else(|| format!("CoreVideo made no texture of plane {plane} (CVReturn {status})"))?;
        // SAFETY: the texture the CVMetalTexture owns (+0), retained here for wgpu.
        let raw = unsafe { Retained::retain(CVMetalTextureGetTexture(cv.raw()).cast::<ProtocolObject<dyn MTLTexture>>()) }
            .ok_or_else(|| format!("CoreVideo's texture of plane {plane} has no Metal texture"))?;
        // the CVMetalTexture and the picture live as long as wgpu keeps the texture, which outlasts
        // every submission reading it
        let held = surface.source().clone();
        let keep = move || {
            drop(cv);
            drop(held);
        };
        let size = wgpu::Extent3d { width: pw as u32, height: ph as u32, depth_or_array_layers: 1 };
        // SAFETY: `raw` is a 2D, one-level, one-layer texture of `fmt` and `size` on this device,
        // readable by shaders; it is kept alive by `keep`.
        let tex = unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                raw,
                fmt,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width: size.width, height: size.height, depth: 1 },
                Some(Box::new(keep)),
            );
            device.create_texture_from_hal::<wgpu::hal::api::Metal>(
                hal,
                &wgpu::TextureDescriptor {
                    label: Some("decoded plane"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: fmt,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                // decoded, and read by shaders from here on
                wgpu::wgt::TextureUses::RESOURCE,
            )
        };
        Ok(tex)
    }
}
