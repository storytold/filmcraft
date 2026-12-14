//! Decoded pictures that stay where the platform decoder wrote them ([`filmcraft_frame::Surface`]),
//! sampled by the compositor as the planes of a biplanar Y'CbCr texture pair.
//!
//! Only VideoToolbox pictures exist today, so the wrapping is macOS-only
//! (`filmcraft_platform::metal_surface`); elsewhere nothing is ever wrapped and a surface frame
//! (there are none) would be read out like any other.

use filmcraft_frame::Surface;

/// The textures of a wrapped picture: luma and interleaved CbCr, or one packed A, Y', Cb, Cr texture.
pub(crate) type Planes = Vec<wgpu::Texture>;

#[cfg(target_os = "macos")]
pub(crate) struct Wrapper {
    cache: Option<Result<filmcraft_platform::metal_surface::TextureCache, String>>,
}

#[cfg(target_os = "macos")]
impl Wrapper {
    pub(crate) fn new() -> Self {
        Self { cache: None }
    }

    /// The picture's planes over its own memory, or why it must be read out instead (said once
    /// per device in the log).
    pub(crate) fn wrap(&mut self, device: &wgpu::Device, surface: &Surface) -> Option<Planes> {
        let cache = self.cache.get_or_insert_with(|| {
            let made = filmcraft_platform::metal_surface::TextureCache::new(device);
            if let Err(why) = &made {
                log::info!("decoded pictures are read out, not sampled in place: {why}");
            }
            made
        });
        match cache.as_ref().map(|c| c.wrap(device, surface)) {
            Ok(Ok(planes)) => Some(planes),
            Ok(Err(why)) => {
                log::debug!("a decoded picture is read out, not sampled in place: {why}");
                None
            }
            Err(_) => None,
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) struct Wrapper;

#[cfg(not(target_os = "macos"))]
impl Wrapper {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn wrap(&mut self, _device: &wgpu::Device, _surface: &Surface) -> Option<Planes> {
        None
    }
}
