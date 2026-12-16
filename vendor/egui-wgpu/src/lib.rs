// Modified from upstream egui-wgpu (storytold/egui@c4550042) for FilmCraft HDR display support
// (storytold/egui#101 + Windows DirectComposition / HDR headroom / premultiplied linear sRGB fixes).

//! This crates provides bindings between [`egui`](https://github.com/emilk/egui) and [wgpu](https://crates.io/crates/wgpu).
//!
//! If you're targeting WebGL you also need to turn on the
//! `webgl` feature of the `wgpu` crate:
//!
//! ```toml
//! # Enable both WebGL and WebGPU backends on web.
//! wgpu = { version = "*", features = ["webgpu", "webgl"] }
//! ```
//!
//! You can control whether WebGL or WebGPU will be picked at runtime by configuring
//! [`WgpuConfiguration::wgpu_setup`].
//! The default is to prefer WebGPU and fall back on WebGL.
//!
//! ## Feature flags
#![doc = document_features::document_features!()]
//!

pub use wgpu;

/// Low-level painting of [`egui`](https://github.com/emilk/egui) on [`wgpu`].
mod renderer;

mod setup;

pub use renderer::*;
pub use setup::{
    EguiDisplayHandle, NativeAdapterSelectorMethod, WgpuSetup, WgpuSetupCreateNew,
    WgpuSetupExisting,
};

/// Helpers for capturing screenshots of the UI.
#[cfg(feature = "capture")]
pub mod capture;

/// Module for painting [`egui`](https://github.com/emilk/egui) with [`wgpu`] on [`winit`].
#[cfg(feature = "winit")]
pub mod winit;

#[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
mod wayland_hdr;

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use epaint::mutex::RwLock;

/// An error produced by egui-wgpu.
#[derive(thiserror::Error, Debug)]
pub enum WgpuError {
    #[error(transparent)]
    RequestAdapterError(#[from] wgpu::RequestAdapterError),

    #[error("Adapter selection failed: {0}")]
    CustomNativeAdapterSelectionError(String),

    #[error("There was no valid format for the surface at all.")]
    NoSurfaceFormatsAvailable,

    #[error(transparent)]
    RequestDeviceError(#[from] wgpu::RequestDeviceError),

    #[error(transparent)]
    CreateSurfaceError(#[from] wgpu::CreateSurfaceError),

    #[cfg(feature = "winit")]
    #[error(transparent)]
    HandleError(#[from] ::winit::raw_window_handle::HandleError),

    /// The device raised an error while a new window's surface was
    /// configured (see [`winit::catch_errors`]).
    #[cfg(feature = "winit")]
    #[error("The window's surface couldn't be configured: {0}")]
    ConfigureSurface(wgpu::Error),

    /// The device rejected renderer resources before the app was created.
    #[cfg(feature = "winit")]
    #[error("The egui renderer couldn't be created: {0}")]
    CreateRenderer(wgpu::Error),
}

/// Runtime-mutable subset of [`WgpuConfiguration`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceConfig {
    /// Present mode used for the primary surface.
    pub present_mode: wgpu::PresentMode,

    /// Desired maximum number of frames that the presentation engine should queue in advance.
    ///
    /// Use `1` for low-latency, and `2` for high-throughput.
    ///
    /// See [`wgpu::SurfaceConfiguration::desired_maximum_frame_latency`] for details.
    ///
    /// `None` => Let `wgpu` pick a default (currently `2`).
    pub desired_maximum_frame_latency: Option<u32>,
}

impl SurfaceConfig {
    /// Good default for GUIs with very little (or no) extra GPU work.
    pub const LOW_LATENCY: Self = Self {
        present_mode: wgpu::PresentMode::AutoVsync,

        desired_maximum_frame_latency: if cfg!(target_os = "ios") {
            None // The default is good on iOS, while `Some(1)` cuts FPS in half
        } else {
            Some(1)
        },
    };

    /// Good default for GUIs with a lot of extra GPU work,
    /// or that want to prioritize smoothness over latency.
    pub const HIGH_THROUGHPUT: Self = Self {
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: Some(2), // High-throughput.
    };
}

/// Access to the render state for egui.
#[derive(Clone)]
pub struct RenderState {
    /// Wgpu adapter used for rendering.
    pub adapter: wgpu::Adapter,

    /// All the available adapters.
    ///
    /// This is not available on web.
    /// On web, we always select WebGPU is available, then fall back to WebGL if not.
    #[cfg(not(target_arch = "wasm32"))]
    pub available_adapters: Vec<wgpu::Adapter>,

    /// Wgpu instance used for creating surfaces and adapters.
    pub instance: wgpu::Instance,

    /// Wgpu device used for rendering, created from the adapter.
    ///
    /// To be told when it is lost, use [`Self::set_device_lost_callback`]:
    /// on wgpu-core backends (native and WebGL), [`wgpu::Device::set_device_lost_callback`]
    /// replaces the callback that keeps [`Self::is_device_lost`] up to date.
    pub device: wgpu::Device,

    /// Wgpu queue used for rendering, created from the adapter.
    pub queue: wgpu::Queue,

    /// The target texture format used for presenting to the window.
    pub target_format: wgpu::TextureFormat,

    /// Color space of the HDR window, when the application requested one.
    pub hdr_color_space: Option<wgpu::SurfaceColorSpace>,

    /// Current peak luminance relative to SDR white for the root viewport.
    /// The native painter refreshes this while the HDR window is visible.
    pub display_headroom: Arc<RwLock<Option<f32>>>,

    /// Current peak luminance relative to SDR white for each viewport.
    /// The native painter refreshes this for every HDR viewport (root and floating).
    #[cfg(feature = "capture")]
    pub display_headrooms: Arc<RwLock<egui::ViewportIdMap<Option<f32>>>>,

    /// Current display SDR reference white level in nits for the root viewport, if reported.
    /// On Windows HDR, this tracks the OS SDR Content Brightness slider live.
    pub sdr_white_nits: Arc<RwLock<Option<f32>>>,

    /// Egui renderer responsible for drawing the UI.
    pub renderer: Arc<RwLock<Renderer>>,

    /// Set when [`Self::device`] is lost.
    device_lost: Arc<AtomicBool>,
}

async fn request_adapter(
    instance: &wgpu::Instance,
    power_preference: wgpu::PowerPreference,
    compatible_surface: Option<&wgpu::Surface<'_>>,
    available_adapters: &[wgpu::Adapter],
) -> Result<wgpu::Adapter, WgpuError> {
    profiling::function_scope!();

    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference,
            compatible_surface,
            // We don't expose this as an option right now since it's fairly rarely useful:
            // * only has an effect on native
            // * fails if there's no software rasterizer available
            // * can achieve the same with `native_adapter_selector`
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
        .inspect_err(|_err| {
            if cfg!(target_arch = "wasm32") {
                // Nothing to add here
            } else if available_adapters.is_empty() {
                if std::env::var("DYLD_LIBRARY_PATH").is_ok() {
                    // DYLD_LIBRARY_PATH can sometimes lead to loading dylibs that cause
                    // us to find zero adapters. Very strange.
                    // I don't want to debug this again.
                    // See https://github.com/rerun-io/rerun/issues/11351 for more
                    log::warn!(
                        "No wgpu adapter found. This could be because DYLD_LIBRARY_PATH causes dylibs to be loaded that interfere with Metal device creation. Try restarting with DYLD_LIBRARY_PATH=''"
                    );
                } else {
                    log::info!("No wgpu adapter found");
                }
            } else if available_adapters.len() == 1 {
                log::info!(
                    "The only available wgpu adapter was not suitable: {}",
                    adapter_info_summary(&available_adapters[0].get_info())
                );
            } else {
                log::info!(
                    "No suitable wgpu adapter found out of the {} available ones: {}",
                    available_adapters.len(),
                    describe_adapters(available_adapters)
                );
            }
        })?;

    if 1 < available_adapters.len() {
        log::info!(
            "There are {} available wgpu adapters: {}",
            available_adapters.len(),
            describe_adapters(available_adapters)
        );
    }

    Ok(adapter)
}

impl RenderState {
    /// Creates a new [`RenderState`], containing everything needed for drawing egui with wgpu.
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn create(
        config: &WgpuConfiguration,
        instance: &wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'static>>,
        options: RendererOptions,
    ) -> Result<Self, WgpuError> {
        Self::create_impl(config, instance, compatible_surface, None, options).await
    }

    /// Creates a [`RenderState`] before any presentation surface exists.
    ///
    /// For a renderer whose first window comes later, e.g. eframe's windowless root on Wayland,
    /// where any window would be a shell-visible toplevel. The adapter is selected exactly as by
    /// [`Self::create`] with no compatible surface (the configured backends, power preference and
    /// native adapter selector are respected). `target_format` then picks the render target
    /// format from the selected adapter, because every later surface must accept that format.
    ///
    /// Selection cannot consider presentation support. Attach each later window with a check,
    /// e.g. the winit `Painter::set_window_checked`.
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn create_without_surface(
        config: &WgpuConfiguration,
        instance: &wgpu::Instance,
        target_format: fn(&wgpu::AdapterInfo) -> wgpu::TextureFormat,
        options: RendererOptions,
    ) -> Result<Self, WgpuError> {
        Self::create_impl(config, instance, None, Some(target_format), options).await
    }

    async fn create_impl(
        config: &WgpuConfiguration,
        instance: &wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'static>>,
        target_format_for_adapter: Option<fn(&wgpu::AdapterInfo) -> wgpu::TextureFormat>,
        options: RendererOptions,
    ) -> Result<Self, WgpuError> {
        profiling::scope!("RenderState::create"); // async yield give bad names using `profile_function`

        // This is always an empty list on web.
        #[cfg(not(target_arch = "wasm32"))]
        let available_adapters = {
            let backends = if let WgpuSetup::CreateNew(create_new) = &config.wgpu_setup {
                create_new.instance_descriptor.backends
            } else {
                wgpu::Backends::all()
            };

            instance.enumerate_adapters(backends).await
        };

        let (instance, adapter, device, queue) = match config.wgpu_setup.clone() {
            WgpuSetup::CreateNew(WgpuSetupCreateNew {
                instance_descriptor: _,
                display_handle: _,
                power_preference,
                native_adapter_selector: _native_adapter_selector,
                device_descriptor,
            }) => {
                let adapter = {
                    #[cfg(target_arch = "wasm32")]
                    {
                        request_adapter(instance, power_preference, compatible_surface, &[]).await
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(native_adapter_selector) = _native_adapter_selector {
                        native_adapter_selector(&available_adapters, compatible_surface)
                            .map_err(WgpuError::CustomNativeAdapterSelectionError)
                    } else {
                        request_adapter(
                            instance,
                            power_preference,
                            compatible_surface,
                            &available_adapters,
                        )
                        .await
                    }
                }?;

                let (device, queue) = {
                    profiling::scope!("request_device");
                    let desc = (*device_descriptor)(&adapter);
                    #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
                    let with_metadata = config
                        .prefer_hdr
                        .then(|| wayland_hdr::open_device(&adapter, &desc))
                        .flatten();
                    #[cfg(not(all(target_os = "linux", feature = "wayland-hdr")))]
                    let with_metadata = None;
                    match with_metadata {
                        Some(pair) => pair,
                        None => adapter.request_device(&desc).await?,
                    }
                };

                (instance.clone(), adapter, device, queue)
            }
            WgpuSetup::Existing(WgpuSetupExisting {
                instance,
                adapter,
                device,
                queue,
            }) => (instance, adapter, device, queue),
        };

        log_adapter_info(&adapter.get_info());

        let capabilities = {
            profiling::scope!("get_capabilities");
            compatible_surface.map(|s| s.get_capabilities(&adapter))
        };
        let surface_formats = capabilities.as_ref().map_or_else(
            || vec![wgpu::TextureFormat::Rgba8Unorm],
            |c| c.formats.clone(),
        );
        let info = compatible_surface
            .filter(|_| config.prefer_hdr)
            .map(|s| s.display_hdr_info(&adapter));
        let headroom = info
            .as_ref()
            .and_then(wgpu::DisplayHdrInfo::tone_map_headroom);
        let sdr_white_nits = info
            .as_ref()
            .and_then(|i| i.luminance)
            .and_then(|l| l.sdr_white_nits)
            .filter(|n| n.is_finite() && *n > 0.0);
        let windows_hdr = info.as_ref().is_some_and(|i| {
            i.coarse
                .and_then(|c| c.high_dynamic_range)
                .unwrap_or_else(|| headroom.is_some_and(|h| h > 1.0))
        });
        // DWM can change the appearance of an FP16 window on SDR-only outputs.
        let hdr_color_space = capabilities
            .as_ref()
            .filter(|_| config.prefer_hdr && (!cfg!(windows) || windows_hdr))
            .and_then(hdr_color_space);
        let target_format = if let Some(select) = target_format_for_adapter {
            select(&adapter.get_info())
        } else if hdr_color_space.is_some() {
            wgpu::TextureFormat::Rgba16Float
        } else {
            crate::preferred_framebuffer_format(&surface_formats)?
        };

        // Return startup pipeline errors so eframe's caller can retry with another renderer.
        #[cfg(feature = "winit")]
        let renderer =
            winit::catch_errors(&device, || Renderer::new(&device, target_format, options))
                .await
                .map_err(WgpuError::CreateRenderer)?;
        #[cfg(not(feature = "winit"))]
        let renderer = Renderer::new(&device, target_format, options);

        #[cfg(feature = "capture")]
        let display_headrooms = {
            let mut map = egui::ViewportIdMap::default();
            if headroom.is_some() {
                map.insert(egui::ViewportId::ROOT, headroom);
            }
            Arc::new(RwLock::new(map))
        };

        // On wasm, depending on feature flags, wgpu objects may or may not implement sync.
        // It doesn't make sense to switch to Rc for that special usecase, so simply disable the lint.
        #[allow(clippy::allow_attributes, clippy::arc_with_non_send_sync)] // For wasm
        let render_state = Self {
            instance,
            adapter,
            #[cfg(not(target_arch = "wasm32"))]
            available_adapters,
            device,
            queue,
            target_format,
            hdr_color_space,
            display_headroom: Arc::new(RwLock::new(headroom)),
            #[cfg(feature = "capture")]
            display_headrooms,
            sdr_white_nits: Arc::new(RwLock::new(sdr_white_nits)),
            renderer: Arc::new(RwLock::new(renderer)),
            device_lost: Arc::new(AtomicBool::new(false)),
        };
        // A device the app brought may already have a device-lost callback of its own, which
        // is left in place.
        if matches!(config.wgpu_setup, WgpuSetup::CreateNew(_)) {
            render_state.set_device_lost_callback(|_, _| {});
        }
        Ok(render_state)
    }

    /// Current peak luminance relative to SDR white for `viewport_id`, if known.
    ///
    /// Falls back to [`Self::display_headroom`] when `viewport_id` has no per-viewport entry yet.
    #[cfg(feature = "capture")]
    pub fn viewport_headroom(&self, viewport_id: egui::ViewportId) -> Option<f32> {
        if let Some(&headroom) = self.display_headrooms.read().get(&viewport_id) {
            return headroom;
        }
        *self.display_headroom.read()
    }

    /// Whether [`Self::device`] has been lost.
    ///
    /// The device-lost callback that [`Self::create`] installs on a device it creates sets this,
    /// as does every callback installed with [`Self::set_device_lost_callback`]. It stays `false`
    /// after [`wgpu::Device::set_device_lost_callback`] replaces that callback on wgpu-core
    /// backends (native and WebGL), and for a device passed in with [`WgpuSetup::Existing`] until
    /// [`Self::set_device_lost_callback`] is called.
    ///
    /// The winit painter leaks the surfaces of a lost device instead of dropping them. wgpu's Vulkan
    /// backend panics when it drops a surface whose frame was presented after the device was lost.
    ///
    /// On wgpu-core backends (native and WebGL), an app that sets its own device-lost callback must
    /// use [`Self::set_device_lost_callback`], not [`wgpu::Device::set_device_lost_callback`].
    /// Otherwise this flag stays `false`, the winit painter drops those surfaces, and the Vulkan
    /// backend can still panic.
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Calls `callback` when [`Self::device`] is lost, after setting [`Self::is_device_lost`].
    ///
    /// On wgpu-core backends (native and WebGL), this replaces the device's earlier callback, like
    /// [`wgpu::Device::set_device_lost_callback`].
    ///
    /// On wgpu-core backends (native and WebGL), use this method instead of
    /// [`wgpu::Device::set_device_lost_callback`], which replaces the callback without setting
    /// [`Self::is_device_lost`]. With a device passed in with [`WgpuSetup::Existing`], call this
    /// method so that the painter leaks the surfaces of a lost device instead of dropping them.
    ///
    /// The flag belongs to this render state and its clones. On wgpu-core backends (native and
    /// WebGL), a device has one device-lost callback, so when two render states share a device,
    /// only the one that installed the callback last records the loss. The browser WebGPU backend
    /// runs every callback registered before the loss.
    pub fn set_device_lost_callback(
        &self,
        callback: impl Fn(wgpu::DeviceLostReason, String) + Send + 'static,
    ) {
        let device_lost = Arc::clone(&self.device_lost);
        self.device
            .set_device_lost_callback(move |reason, message| {
                device_lost.store(true, Ordering::Release);
                callback(reason, message);
            });
    }
}

fn describe_adapters(adapters: &[wgpu::Adapter]) -> String {
    if adapters.is_empty() {
        "(none)".to_owned()
    } else if adapters.len() == 1 {
        adapter_info_summary(&adapters[0].get_info())
    } else {
        adapters
            .iter()
            .map(|a| format!("{{{}}}", adapter_info_summary(&a.get_info())))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Specifies which action should be taken as a consequence of a surface error.
pub enum SurfaceErrorAction {
    /// Do nothing and skip the current frame.
    SkipFrame,

    /// Reconfigure the existing surface, then skip the current frame.
    ///
    /// Calls [`wgpu::Surface::configure`] on the current surface object.
    /// Use for [`wgpu::CurrentSurfaceTexture::Outdated`].
    Reconfigure,

    /// Drop the surface, create a new one via [`wgpu::Instance::create_surface`], configure it,
    /// then skip the current frame.
    ///
    /// Use for [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the same surface
    /// object cannot recover.
    RecreateSurface,
}

/// Configuration for using wgpu with eframe or the egui-wgpu winit feature.
#[derive(Clone)]
pub struct WgpuConfiguration {
    /// Runtime-mutable configuration for the surface (present mode, frame latency).
    pub surface: SurfaceConfig,

    /// How to create the wgpu adapter & device
    pub wgpu_setup: WgpuSetup,

    /// Callback for surface status changes.
    ///
    /// Called with the [`wgpu::CurrentSurfaceTexture`] result whenever acquiring a frame
    /// does not return [`wgpu::CurrentSurfaceTexture::Success`]. For
    /// [`wgpu::CurrentSurfaceTexture::Suboptimal`], egui uses the frame as-is and
    /// defers surface reconfiguration to the next frame — the callback is not invoked
    /// in that case either.
    pub on_surface_status:
        Arc<dyn Fn(&wgpu::CurrentSurfaceTexture) -> SurfaceErrorAction + Send + Sync>,

    /// Prefer a floating-point HDR window when the surface supports it. The native
    /// painter uses extended linear sRGB or, with `wayland-hdr`, BT.2100 PQ.
    /// On Windows this requires an HDR display at startup. The renderer reads this
    /// option once. Window screenshots use SDR sRGB and clip highlights above white.
    /// Defaults to `false`.
    pub prefer_hdr: bool,
}

// Compile-time check that `WgpuConfiguration` is `Send + Sync`.
// Deliberately not a `#[test]`: tests never run on wasm, but `cargo check` does.
// On wasm this only holds with `fragile-send-sync-non-atomic-wasm` and without threads;
// look at the feature flag for an explanation.
#[cfg(any(
    not(target_arch = "wasm32"),
    all(
        feature = "fragile-send-sync-non-atomic-wasm",
        not(target_feature = "atomics")
    ),
))]
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WgpuConfiguration>();
};

impl core::fmt::Debug for WgpuConfiguration {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Self {
            surface,
            wgpu_setup,
            on_surface_status: _,
            prefer_hdr,
        } = self;
        f.debug_struct("WgpuConfiguration")
            .field("surface", &surface)
            .field("wgpu_setup", &wgpu_setup)
            .field("prefer_hdr", &prefer_hdr)
            .finish_non_exhaustive()
    }
}

impl WgpuConfiguration {
    #[inline]
    pub fn with_surface_config(mut self, surface_config: SurfaceConfig) -> Self {
        self.surface = surface_config;
        self
    }
}

impl Default for WgpuConfiguration {
    fn default() -> Self {
        Self {
            surface: SurfaceConfig::HIGH_THROUGHPUT,

            // No display handle available at this point — callers should replace this with
            // `WgpuSetup::from_display_handle(...)` before creating the instance if one is available.
            wgpu_setup: WgpuSetup::without_display_handle(),
            on_surface_status: Arc::new(|status| match status {
                wgpu::CurrentSurfaceTexture::Outdated => {
                    // The compositor changed the surface (resize, scale, output, …). wgpu
                    // requires us to reconfigure before the next acquire. Skipping would mean
                    // we are stuck in `Outdated` forever.
                    log::trace!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::Reconfigure
                }
                wgpu::CurrentSurfaceTexture::Lost => {
                    // The underlying surface is gone and we need a fresh one from the `wgpu::Instance`.
                    log::debug!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::RecreateSurface
                }
                wgpu::CurrentSurfaceTexture::Occluded => {
                    // App is hidden (minimized / behind another window). Skip silently.
                    log::trace!("Skipping frame due to occlusion.");
                    SurfaceErrorAction::SkipFrame
                }
                _ => {
                    log::warn!("Dropped frame with error: {status:?}");
                    SurfaceErrorAction::SkipFrame
                }
            }),
            prefer_hdr: false,
        }
    }
}

/// Find the framebuffer format that egui prefers
///
/// # Errors
/// Returns [`WgpuError::NoSurfaceFormatsAvailable`] if the given list of formats is empty.
pub fn preferred_framebuffer_format(
    formats: &[wgpu::TextureFormat],
) -> Result<wgpu::TextureFormat, WgpuError> {
    for &format in formats {
        if matches!(
            format,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
        ) {
            return Ok(format);
        }
    }

    formats
        .first()
        .copied()
        .ok_or(WgpuError::NoSurfaceFormatsAvailable)
}

/// The HDR framebuffer format a surface with these capabilities offers, if any.
///
/// That is [`wgpu::TextureFormat::Rgba16Float`] in the extended linear sRGB color space (scRGB,
/// where `1.0` is SDR white and larger values are brighter). With [`wgpu::SurfaceColorSpace::Auto`] (the default), wgpu configures an `Rgba16Float` surface
/// in exactly that color space when it is supported. See [`WgpuConfiguration::prefer_hdr`].
pub fn preferred_hdr_framebuffer_format(
    capabilities: &wgpu::SurfaceCapabilities,
) -> Option<wgpu::TextureFormat> {
    let format = wgpu::TextureFormat::Rgba16Float;
    (capabilities.formats.contains(&format)
        && capabilities
            .color_spaces(format)
            .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR))
    .then_some(format)
}

fn hdr_color_space(capabilities: &wgpu::SurfaceCapabilities) -> Option<wgpu::SurfaceColorSpace> {
    if preferred_hdr_framebuffer_format(capabilities).is_some() {
        return Some(wgpu::SurfaceColorSpace::ExtendedSrgbLinear);
    }
    // Some Wayland compositors advertise PQ as their only HDR presentation space.
    let format = wgpu::TextureFormat::Rgba16Float;
    (cfg!(all(target_os = "linux", feature = "wayland-hdr"))
        && capabilities.formats.contains(&format)
        && capabilities
            .color_spaces(format)
            .contains(wgpu::SurfaceColorSpaces::BT2100_PQ))
    .then_some(wgpu::SurfaceColorSpace::Bt2100Pq)
}

/// Takes epi's depth/stencil bits and returns the corresponding wgpu format.
pub fn depth_format_from_bits(depth_buffer: u8, stencil_buffer: u8) -> Option<wgpu::TextureFormat> {
    match (depth_buffer, stencil_buffer) {
        (0, 8) => Some(wgpu::TextureFormat::Stencil8),
        (16, 0) => Some(wgpu::TextureFormat::Depth16Unorm),
        (24, 0) => Some(wgpu::TextureFormat::Depth24Plus),
        (24, 8) => Some(wgpu::TextureFormat::Depth24PlusStencil8),
        (32, 0) => Some(wgpu::TextureFormat::Depth32Float),
        (32, 8) => Some(wgpu::TextureFormat::Depth32FloatStencil8),
        _ => None,
    }
}

// ---------------------------------------------------------------------------

fn log_adapter_info(info: &wgpu::AdapterInfo) {
    let summary = adapter_info_summary(info);

    let is_test = cfg!(test); // Software rasterizers are expected (and preferred) during testing!

    if info.device_type == wgpu::DeviceType::Cpu && !is_test {
        log::warn!("Software rasterizer detected - loss of performance expected. {summary}");
    } else {
        log::debug!("wgpu adapter: {summary}");
    }
}

/// A human-readable summary about an adapter
pub fn adapter_info_summary(info: &wgpu::AdapterInfo) -> String {
    let wgpu::AdapterInfo {
        name,
        vendor,
        device,
        device_type,
        driver,
        driver_info,
        backend,
        device_pci_bus_id,
        subgroup_min_size,
        subgroup_max_size,
        transient_saves_memory,
        limit_bucket,
    } = &info;

    // Example values:
    // > name: "llvmpipe (LLVM 16.0.6, 256 bits)", device_type: Cpu, backend: Vulkan, driver: "llvmpipe", driver_info: "Mesa 23.1.6-arch1.4 (LLVM 16.0.6)"
    // > name: "Apple M1 Pro", device_type: IntegratedGpu, backend: Metal, driver: "", driver_info: ""
    // > name: "ANGLE (Apple, Apple M1 Pro, OpenGL 4.1)", device_type: IntegratedGpu, backend: Gl, driver: "", driver_info: ""

    use core::fmt::Write as _;

    let mut summary = format!("backend: {backend:?}, device_type: {device_type:?}");

    if !name.is_empty() {
        write!(summary, ", name: {name:?}").ok();
    }
    if !driver.is_empty() {
        write!(summary, ", driver: {driver:?}").ok();
    }
    if !driver_info.is_empty() {
        write!(summary, ", driver_info: {driver_info:?}").ok();
    }
    if *vendor != 0 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            write!(
                summary,
                ", vendor: {} (0x{vendor:04X})",
                parse_vendor_id(*vendor)
            )
            .ok();
        }
        #[cfg(target_arch = "wasm32")]
        {
            write!(summary, ", vendor: 0x{vendor:04X}").ok();
        }
    }
    if *device != 0 {
        write!(summary, ", device: 0x{device:02X}").ok();
    }
    if !device_pci_bus_id.is_empty() {
        write!(summary, ", pci_bus_id: {device_pci_bus_id:?}").ok();
    }
    if *subgroup_min_size != 0 || *subgroup_max_size != 0 {
        write!(
            summary,
            ", subgroup_size: {subgroup_min_size}..={subgroup_max_size}"
        )
        .ok();
    }
    write!(
        summary,
        ", transient_saves_memory: {transient_saves_memory:?}"
    )
    .ok();
    write!(summary, ", limit_bucket: {limit_bucket:?}").ok();

    summary
}

/// Tries to parse the adapter's vendor ID to a human-readable string.
#[cfg(not(target_arch = "wasm32"))]
pub fn parse_vendor_id(vendor_id: u32) -> &'static str {
    match vendor_id {
        wgpu::hal::auxil::db::amd::VENDOR => "AMD",
        wgpu::hal::auxil::db::apple::VENDOR => "Apple",
        wgpu::hal::auxil::db::arm::VENDOR => "ARM",
        wgpu::hal::auxil::db::broadcom::VENDOR => "Broadcom",
        wgpu::hal::auxil::db::imgtec::VENDOR => "Imagination Technologies",
        wgpu::hal::auxil::db::intel::VENDOR => "Intel",
        wgpu::hal::auxil::db::mesa::VENDOR => "Mesa",
        wgpu::hal::auxil::db::nvidia::VENDOR => "NVIDIA",
        wgpu::hal::auxil::db::qualcomm::VENDOR => "Qualcomm",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::{
        RenderState, RendererOptions, WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew,
        preferred_framebuffer_format, preferred_hdr_framebuffer_format,
    };

    fn capabilities(
        formats: &[(wgpu::TextureFormat, wgpu::SurfaceColorSpaces)],
    ) -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats: formats.iter().map(|(f, _)| *f).collect(),
            format_capabilities: formats
                .iter()
                .map(|(format, color_spaces)| wgpu::SurfaceFormatCapabilities {
                    format: *format,
                    color_spaces: *color_spaces,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn hdr_format_needs_rgba16float_in_extended_linear_srgb() {
        use wgpu::{SurfaceColorSpaces as Cs, TextureFormat as F};
        let hdr = capabilities(&[
            (F::Bgra8Unorm, Cs::SRGB),
            (F::Rgba16Float, Cs::SRGB | Cs::EXTENDED_SRGB_LINEAR),
        ]);
        assert_eq!(preferred_hdr_framebuffer_format(&hdr), Some(F::Rgba16Float));
        // fp16 offered, but not as scRGB: no HDR
        let srgb_only = capabilities(&[(F::Bgra8Unorm, Cs::SRGB), (F::Rgba16Float, Cs::SRGB)]);
        assert_eq!(preferred_hdr_framebuffer_format(&srgb_only), None);
        // an SDR surface
        let sdr = capabilities(&[(F::Bgra8Unorm, Cs::SRGB)]);
        assert_eq!(preferred_hdr_framebuffer_format(&sdr), None);
        // the 8-bit choice is unchanged either way
        assert_eq!(
            preferred_framebuffer_format(&hdr.formats).ok(),
            Some(F::Bgra8Unorm)
        );
    }

    fn noop_instance_descriptor() -> wgpu::InstanceDescriptor {
        wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions::enabled(),
                ..Default::default()
            },
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        }
    }

    fn render_state(wgpu_setup: WgpuSetup) -> RenderState {
        let config = WgpuConfiguration {
            wgpu_setup,
            ..Default::default()
        };
        let instance = pollster::block_on(config.wgpu_setup.new_instance());
        pollster::block_on(RenderState::create(
            &config,
            &instance,
            None,
            RendererOptions::default(),
        ))
        .expect("the noop backend creates a render state")
    }

    /// Destroys `device` and polls it, which calls its device-lost callback.
    fn lose(device: &wgpu::Device) {
        device.destroy();
        device.poll(wgpu::PollType::Poll).ok();
    }

    /// Installs a device-lost callback on `device` that counts its calls in the returned counter.
    fn count_losses(device: &wgpu::Device) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        device.set_device_lost_callback(move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        calls
    }

    #[test]
    fn a_created_device_reports_its_loss() {
        let render_state = render_state(
            WgpuSetupCreateNew {
                instance_descriptor: noop_instance_descriptor(),
                ..WgpuSetupCreateNew::without_display_handle()
            }
            .into(),
        );
        assert!(!render_state.is_device_lost(), "a new device is not lost");
        lose(&render_state.device);
        assert!(render_state.is_device_lost(), "the loss was not recorded");
        // Clones share the state.
        assert!(render_state.clone().is_device_lost(), "a clone missed it");
    }

    #[test]
    fn an_app_callback_runs_and_the_loss_is_still_recorded() {
        let render_state = render_state(
            WgpuSetupCreateNew {
                instance_descriptor: noop_instance_descriptor(),
                ..WgpuSetupCreateNew::without_display_handle()
            }
            .into(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        render_state.set_device_lost_callback(move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        lose(&render_state.device);
        assert_eq!(calls.load(Ordering::Relaxed), 1, "the callback did not run");
        assert!(render_state.is_device_lost(), "the loss was not recorded");
    }

    #[test]
    fn an_existing_device_keeps_the_apps_callback() {
        let instance = wgpu::Instance::new(noop_instance_descriptor());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("the noop backend has an adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("the noop adapter creates a device");
        let calls = count_losses(&device);
        let render_state = render_state(
            super::WgpuSetupExisting {
                instance,
                adapter,
                device,
                queue,
            }
            .into(),
        );
        lose(&render_state.device);
        let calls = calls.load(Ordering::Relaxed);
        assert_eq!(calls, 1, "the callback was replaced");
    }

    #[cfg(feature = "capture")]
    #[test]
    fn viewport_headroom_tracks_each_viewport_and_falls_back_to_root() {
        let render_state = render_state(
            WgpuSetupCreateNew {
                instance_descriptor: noop_instance_descriptor(),
                ..WgpuSetupCreateNew::without_display_handle()
            }
            .into(),
        );
        let floating = egui::ViewportId::from_hash_of("floating_monitor");

        assert_eq!(
            render_state.viewport_headroom(egui::ViewportId::ROOT),
            None,
            "initial root headroom is None on noop backend"
        );
        assert_eq!(
            *render_state.sdr_white_nits.read(),
            None,
            "initial sdr_white_nits is None on noop backend"
        );

        // Fallback to root `display_headroom` when viewport has no explicit entry.
        *render_state.display_headroom.write() = Some(1.5);
        assert_eq!(
            render_state.viewport_headroom(floating),
            Some(1.5),
            "unknown viewport falls back to root display_headroom"
        );

        // Per-viewport override takes precedence over root (e.g. HDR floating monitor vs SDR root).
        render_state
            .display_headrooms
            .write()
            .insert(egui::ViewportId::ROOT, Some(1.0));
        render_state
            .display_headrooms
            .write()
            .insert(floating, Some(2.5));
        assert_eq!(
            render_state.viewport_headroom(egui::ViewportId::ROOT),
            Some(1.0),
            "root entry overrides fallback"
        );
        assert_eq!(
            render_state.viewport_headroom(floating),
            Some(2.5),
            "floating viewport reports its own headroom"
        );

        // Explicit `None` entry for a viewport is respected instead of returning root's value.
        render_state
            .display_headrooms
            .write()
            .insert(floating, None);
        assert_eq!(
            render_state.viewport_headroom(floating),
            None,
            "explicit None per-viewport entry is preserved"
        );
    }
}
