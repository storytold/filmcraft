// Modified from upstream egui-wgpu (storytold/egui@c4550042) for FilmCraft HDR display support
// (storytold/egui#101 + Windows DirectComposition / HDR headroom / premultiplied linear sRGB fixes).

#![expect(clippy::missing_errors_doc)]
#![expect(clippy::undocumented_unsafe_blocks)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps
#![expect(unsafe_code)]

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{RendererOptions, capture::CaptureState};
use core::num::NonZeroU32;
use egui::{Context, ViewportId, ViewportIdMap, ViewportIdSet};
use std::sync::Arc;

mod hdr;

struct SurfaceState {
    hdr: hdr::WindowHdr,
    capture: Option<CaptureState>,
    surface: wgpu::Surface<'static>,
    // The window `surface` holds on to, if it holds one (not with `set_window_unsafe`).
    window: Option<Arc<winit::window::Window>>,
    alpha_mode: wgpu::CompositeAlphaMode,

    /// The surface's default configuration, asked for once when the surface is installed:
    /// the capability query behind it costs milliseconds on some drivers and its answer
    /// does not change with the window's size, so a resize only puts its own size in.
    default_config: wgpu::SurfaceConfiguration,
    width: u32,
    height: u32,
    // `width` and `height` are the size the surface is configured at,
    // which `surface_fit` keeps within the device's `max_texture_dimension_2d`; these are the
    // window's own size, and `render_scale` is how much smaller the surface is drawn.
    window_width: u32,
    window_height: u32,
    render_scale: f32,
    resizing: bool,
    needs_reconfigure: bool,
    needs_recreate: bool,
}

/// The size to configure a window's surface at, and the factor egui
/// draws it at, so that neither side exceeds `max_side` (the device's
/// `max_texture_dimension_2d`).
///
/// `Surface::configure` rejects a larger surface, and wgpu reports that as an uncaptured
/// validation error, which panics: a window bigger than the GPU's limit (restored at another
/// monitor's scale, stretched across monitors, …) closed the app before it opened. Both sides
/// shrink by the same factor and egui draws at that factor, so the whole window is drawn into
/// the surface. Where the swapchain is stretched over the window (DX12 uses
/// `DXGI_SCALING_STRETCH`) it fills the window and lines up with the pointer, only softer;
/// wgpu's GL backend copies it unscaled into a corner instead. Degraded either way, but not a
/// crash. A window within the limit is returned unchanged, with a factor of 1. The longer side
/// becomes exactly `max_side`, and a side that isn't zero never becomes zero (an empty surface
/// can't be configured either).
pub fn surface_fit(width: u32, height: u32, max_side: u32) -> (u32, u32, f32) {
    let max_side = max_side.max(1);
    if width <= max_side && height <= max_side {
        return (width, height, 1.0);
    }
    let longest = width.max(height);
    let scale = (f64::from(max_side) / f64::from(longest)).min(1.0);
    // `as` saturates and `scale` is finite and in (0, 1]: no overflow, NaN or panic. The longer
    // side is set rather than computed, so floating-point rounding can't leave it a pixel short.
    let fit = |side: u32| {
        if side == 0 {
            0
        } else if side == longest {
            max_side
        } else {
            ((f64::from(side) * scale).floor() as u32).clamp(1, max_side)
        }
    };
    (fit(width), fit(height), scale as f32)
}

/// Removes the entries of `surfaces` that `remove` selects and drops them, or, while
/// `device_lost`, calls `before_leak` on each and leaks it.
///
/// When a frame is presented after its device was lost, wgpu keeps the frame in the surface,
/// and wgpu's Vulkan backend panics when that surface is dropped (`Trying to destroy a
/// SwapchainAcquireSemaphore that is still in use by a SurfaceTexture`,
/// <https://github.com/gfx-rs/wgpu/issues/9277>).
///
/// Remove the leak once the oldest `wgpu` release this crate supports includes the fix for
/// wgpu#9277 (wgpu 30.0.2 does not).
fn remove_surfaces<T>(
    surfaces: &mut ViewportIdMap<T>,
    mut remove: impl FnMut(ViewportId) -> bool,
    device_lost: bool,
    mut before_leak: impl FnMut(&T),
) {
    let ids: Vec<ViewportId> = surfaces.keys().copied().filter(|id| remove(*id)).collect();
    for id in ids {
        let Some(surface) = surfaces.remove(&id) else {
            continue;
        };
        if device_lost {
            before_leak(&surface);
            #[expect(clippy::mem_forget, reason = "dropping it panics on a lost device")]
            core::mem::forget(surface);
        }
    }
}

/// Whether [`remove_surfaces`] leaks the surfaces it removes: only after the device was lost,
/// and only on Vulkan, the backend that panics when such a surface is dropped. On other
/// backends the surfaces are dropped and their windows released.
fn leaks_removed_surfaces(device_lost: bool, backend: wgpu::Backend) -> bool {
    device_lost && backend == wgpu::Backend::Vulkan
}

/// Runs `f` and returns an error it raises on `device`, instead of
/// handing it to wgpu's uncaptured-error handler, which panics by default.
///
/// eframe configures a window's surface before the app is created, so no app code can install
/// a handler in time, and a surface the device can't configure closed the app before its window
/// appeared: wgpu's GL backend on a 2015 Intel driver timed out waiting for the GPU to go idle
/// (`ConfigureSurfaceError::GpuWaitTimeout`). Returned as an error instead, eframe returns
/// `Error::Wgpu` and the app can fall back (for example to OpenGL).
///
/// Validation, out-of-memory and internal errors are caught, one scope each; each scope keeps
/// the first error of its kind, and a validation error is returned before an out-of-memory one,
/// which is returned before an internal one. Not caught: a lost device (wgpu reports that only
/// to the device-lost callback, so `f` seems to succeed), a panic inside `f`, and errors raised
/// on other threads (wgpu's error scopes belong to the calling thread).
pub async fn catch_errors<T>(
    device: &wgpu::Device,
    f: impl FnOnce() -> T,
) -> Result<T, wgpu::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    // Should `f` panic, the guards pop their scopes as they drop, innermost first.
    let value = f();
    // Popped innermost first, as wgpu requires; each pop takes effect at once.
    let internal = internal.pop();
    let out_of_memory = out_of_memory.pop();
    let validation = validation.pop();
    let (validation, out_of_memory, internal) =
        (validation.await, out_of_memory.await, internal.await);
    match validation.or(out_of_memory).or(internal) {
        Some(error) => Err(error),
        None => Ok(value),
    }
}

/// Everything you need to paint egui with [`wgpu`] on [`winit`].
///
/// Alternatively you can use [`crate::Renderer`] directly.
///
/// NOTE: all egui viewports share the same painter.
pub struct Painter {
    context: Context,
    config: WgpuConfiguration,
    options: RendererOptions,
    support_transparent_backbuffer: bool,

    /// Set once the transparency warning has been logged, so a window that opens often
    /// (a tooltip) does not log it each time.
    warned_no_transparency: bool,

    instance: wgpu::Instance,
    render_state: Option<RenderState>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,

    /// Viewports whose transparency differs from `support_transparent_backbuffer`
    /// ([`Self::set_viewport_transparent`]).
    transparent: ViewportIdMap<bool>,

    /// [`opaque_alpha_pipeline`], made the first time a composed non-transparent surface needs it.
    opaque_alpha: Option<wgpu::RenderPipeline>,
}

impl Painter {
    /// Manages [`wgpu`] state, including surface state, required to render egui.
    ///
    /// Only the [`wgpu::Instance`] is initialized here. Device selection and the initialization
    /// of render + surface state is deferred until the painter is given its first window target
    /// via [`set_window()`](Self::set_window). (Ensuring that a device that's compatible with the
    /// native window is chosen)
    ///
    /// Before calling [`paint_and_update_textures()`](Self::paint_and_update_textures) a
    /// [`wgpu::Surface`] must be initialized (and corresponding render state) by calling
    /// [`set_window()`](Self::set_window) once you have
    /// a [`winit::window::Window`] with a valid `.raw_window_handle()`
    /// associated.
    pub async fn new(
        context: Context,
        config: WgpuConfiguration,
        support_transparent_backbuffer: bool,
        options: RendererOptions,
    ) -> Self {
        let instance = config.wgpu_setup.new_instance().await;

        Self {
            context,
            config,
            options,
            support_transparent_backbuffer,
            warned_no_transparency: false,

            instance,
            render_state: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),
            transparent: Default::default(),
            opaque_alpha: None,
        }
    }

    /// Sets whether the surface of `viewport_id` has a transparent backbuffer; `None` takes the
    /// painter's own setting (the `support_transparent_backbuffer` given to [`Self::new`]).
    ///
    /// Call it before [`set_window`](Self::set_window) to create the surface with it. A surface
    /// that exists already is reconfigured before its next paint when its alpha mode changes.
    pub fn set_viewport_transparent(&mut self, viewport_id: ViewportId, transparent: Option<bool>) {
        let was = self.viewport_transparent(viewport_id);
        match transparent {
            Some(transparent) if transparent != self.support_transparent_backbuffer => {
                self.transparent.insert(viewport_id, transparent);
            }
            _ => {
                self.transparent.remove(&viewport_id);
            }
        }
        let now = self.viewport_transparent(viewport_id);
        if was == now {
            return;
        }
        let Some(render_state) = self.render_state.as_ref() else {
            return;
        };
        let Some(surface_state) = self.surfaces.get(&viewport_id) else {
            return;
        };
        let supported = surface_state
            .surface
            .get_capabilities(&render_state.adapter)
            .alpha_modes;
        let composed_opaque = prefer_composed_opaque(&render_state.adapter);
        let alpha_mode = self.alpha_mode(now, composed_opaque, &supported);
        if let Some(surface_state) = self.surfaces.get_mut(&viewport_id)
            && surface_state.alpha_mode != alpha_mode
        {
            surface_state.alpha_mode = alpha_mode;
            surface_state.needs_reconfigure = true;
        }
    }

    /// Whether the surface of `viewport_id` has a transparent backbuffer.
    pub fn viewport_transparent(&self, viewport_id: ViewportId) -> bool {
        self.transparent
            .get(&viewport_id)
            .copied()
            .unwrap_or(self.support_transparent_backbuffer)
    }

    /// The alpha mode of a surface that supports `supported`, logging the first time a
    /// transparent one has none with transparency.
    fn alpha_mode(
        &mut self,
        transparent: bool,
        prefer_composed_opaque: bool,
        supported: &[wgpu::CompositeAlphaMode],
    ) -> wgpu::CompositeAlphaMode {
        let alpha_mode = composite_alpha_mode(transparent, prefer_composed_opaque, supported);
        if transparent
            && alpha_mode == wgpu::CompositeAlphaMode::Auto
            && !self.warned_no_transparency
        {
            self.warned_no_transparency = true;
            log::warn!(
                "Transparent window was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
            );
        }
        alpha_mode
    }

    /// Get the [`RenderState`].
    ///
    /// Will return [`None`] if the render state has not been initialized yet.
    pub fn render_state(&self) -> Option<RenderState> {
        self.render_state.clone()
    }

    /// The surface configuration (present mode, frame latency) the surfaces are configured with.
    pub fn surface_config(&self) -> SurfaceConfig {
        self.config.surface
    }

    /// Change the surface configuration (present mode, frame latency) at runtime.
    ///
    /// All surfaces are reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_surface_config(&mut self, surface_config: SurfaceConfig) {
        if self.config.surface == surface_config {
            return;
        }

        self.config.surface = surface_config;

        #[expect(clippy::iter_over_hash_type)]
        for surface in self.surfaces.values_mut() {
            surface.needs_reconfigure = true;
        }
    }

    fn configure_surface(
        surface_state: &SurfaceState,
        render_state: &RenderState,
        config: &SurfaceConfig,
    ) {
        profiling::function_scope!();

        let SurfaceConfig {
            present_mode,
            desired_maximum_frame_latency,
        } = *config;

        // Transaction presentation can hold a drawable during AppKit live resize. Keep the
        // configured low-latency path normally, but use three Metal drawables while resizing.
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        let desired_maximum_frame_latency = if surface_state.resizing {
            Some(desired_maximum_frame_latency.unwrap_or(2).max(2))
        } else {
            desired_maximum_frame_latency
        };

        let width = surface_state.width;
        let height = surface_state.height;

        let mut surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: render_state.target_format,
            color_space: render_state.hdr_color_space.unwrap_or_default(),
            present_mode,
            alpha_mode: surface_state.alpha_mode,
            view_formats: vec![render_state.target_format],
            width,
            height,
            ..surface_state.default_config.clone()
        };

        if let Some(desired_maximum_frame_latency) = desired_maximum_frame_latency {
            surf_config.desired_maximum_frame_latency = desired_maximum_frame_latency;
        }

        surface_state
            .surface
            .configure(&render_state.device, &surf_config);
        #[cfg(all(target_os = "linux", feature = "wayland-hdr"))]
        if let Some(space) = render_state.hdr_color_space {
            surface_state
                .hdr
                .set_metadata(&render_state.device, &surface_state.surface, space);
        }
    }

    /// Drop the existing [`wgpu::Surface`] for `viewport_id` and create a fresh one for the
    /// given window via [`wgpu::Instance::create_surface`], then configure it.
    ///
    /// Used to recover from [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the
    /// existing surface object cannot recover.
    fn recreate_surface(
        &mut self,
        viewport_id: ViewportId,
        window: &Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        // A lost device can't configure a new surface, and its old one can't be dropped.
        if self.device_lost() {
            return Ok(());
        }
        let Some(old_state) = self.surfaces.remove(&viewport_id) else {
            return Ok(());
        };

        let surface = self.instance.create_surface(Arc::clone(window))?;
        // The window's size; `width` and `height` may have been fitted.
        self.install_surface(
            surface,
            Some(Arc::clone(window)),
            viewport_id,
            old_state.window_width,
            old_state.window_height,
            old_state.resizing,
        );
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`]
    ///
    /// This creates a [`wgpu::Surface`] for the given Window (as well as initializing render
    /// state if needed) that is used for egui rendering.
    ///
    /// This must be called before trying to render via
    /// [`paint_and_update_textures`](Self::paint_and_update_textures)
    ///
    /// # Portability
    ///
    /// _In particular it's important to note that on Android a it's only possible to create
    /// a window surface between `Resumed` and `Paused` lifecycle events, and Winit will panic on
    /// attempts to query the raw window handle while paused._
    ///
    /// On Android [`set_window`](Self::set_window) should be called with `Some(window)` for each
    /// `Resumed` event and `None` for each `Paused` event. Currently, on all other platforms
    /// [`set_window`](Self::set_window) may be called with `Some(window)` as soon as you have a
    /// valid [`winit::window::Window`].
    ///
    /// # Errors
    /// If the provided wgpu configuration does not match an available device.
    pub async fn set_window(
        &mut self,
        viewport_id: ViewportId,
        window: Option<Arc<winit::window::Window>>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = self.instance.create_surface(Arc::clone(&window))?;
                self.add_surface(surface, Some(window), viewport_id, size)
                    .await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
        }
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`] without taking ownership of the window.
    ///
    /// Like [`set_window`](Self::set_window) except:
    ///
    /// # Safety
    /// The user is responsible for ensuring that the window is alive for as long as it is set.
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = unsafe {
                    self.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(&window)?)?
                };
                self.add_surface(surface, None, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
        }
        Ok(())
    }

    /// Creates the render state with no window, if it does not exist yet.
    ///
    /// No surface is created or installed. See [`RenderState::create_without_surface`].
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn init_render_state_without_surface(
        &mut self,
        target_format: fn(&wgpu::AdapterInfo) -> wgpu::TextureFormat,
    ) -> Result<(), crate::WgpuError> {
        if self.render_state.is_none() {
            self.render_state = Some(
                RenderState::create_without_surface(
                    &self.config,
                    &self.instance,
                    target_format,
                    self.options,
                )
                .await?,
            );
        }
        Ok(())
    }

    /// Like [`Self::set_window`], but checks a new surface against the existing render state first.
    ///
    /// For render state created by [`Self::init_render_state_without_surface`], whose adapter and
    /// target format were chosen before any window existed. If the adapter cannot present to the
    /// window at all, or not in the render state's target format, this returns an error and
    /// keeps nothing for `viewport_id`, where [`Self::set_window`] could panic while configuring
    /// the surface. Without render state it behaves exactly like [`Self::set_window`] with
    /// `Some(window)`, which picks an adapter compatible with this window.
    ///
    /// # Errors
    /// [`crate::WgpuError::NoSurfaceFormatsAvailable`] if the adapter cannot present the window
    /// in the target format; otherwise the errors of [`Self::set_window`].
    pub async fn set_window_checked(
        &mut self,
        viewport_id: ViewportId,
        window: Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_checked");
        if self.surfaces.contains_key(&viewport_id) {
            return Ok(());
        }
        let size = window.inner_size();
        let surface = self.instance.create_surface(Arc::clone(&window))?;
        if let Some(render_state) = &self.render_state {
            let formats = surface.get_capabilities(&render_state.adapter).formats;
            if !formats.contains(&render_state.target_format) {
                log::warn!(
                    "The adapter cannot present this window in {:?}; supported formats: {formats:?}",
                    render_state.target_format
                );
                return Err(crate::WgpuError::NoSurfaceFormatsAvailable);
            }
        }
        self.add_surface(surface, Some(window), viewport_id, size)
            .await
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Result<(), crate::WgpuError> {
        // The device is kept for `catch_errors` below.
        let render_state = match self.render_state.take() {
            Some(render_state) => render_state,
            None => {
                RenderState::create(&self.config, &self.instance, Some(&surface), self.options)
                    .await?
            }
        };
        let device = render_state.device.clone();
        self.render_state = Some(render_state);
        // A surface the device can't configure is returned as an error
        // instead of wgpu's default handler panicking; for the root window at start-up, eframe
        // returns it as `Error::Wgpu` before the app is created, and the app can fall back.
        // Nothing is kept for the window. A window whose size is zero here is first configured
        // later, on resize, outside this.
        let installed = catch_errors(&device, || {
            self.install_surface(surface, window, viewport_id, size.width, size.height, false);
        })
        .await;
        if let Err(error) = installed {
            self.remove_surfaces(|id| id == viewport_id);
            self.depth_texture_view.remove(&viewport_id);
            self.msaa_texture_view.remove(&viewport_id);
            return Err(crate::WgpuError::ConfigureSurface(error));
        }
        Ok(())
    }

    /// Inserts a freshly created surface into [`Self::surfaces`] and configures it.
    ///
    /// Render state must already be initialised before calling this.
    // NOTE: The same assumption is already required by `resize_and_generate_depth_texture_view_and_msaa_view`.
    fn install_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
    ) {
        let alpha_mode = {
            let transparent = self.viewport_transparent(viewport_id);
            // Panic: We use the same failure mode as `resize_and_generate_depth_texture_view_and_msaa_view`
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            let composed_opaque = prefer_composed_opaque(&render_state.adapter);
            let supported_alpha_modes = if transparent || composed_opaque {
                surface.get_capabilities(&render_state.adapter).alpha_modes
            } else {
                Vec::new()
            };
            self.alpha_mode(transparent, composed_opaque, &supported_alpha_modes)
        };
        log::debug!("Surface for {viewport_id:?}: alpha mode {alpha_mode:?}");
        let default_config = {
            // Panic: as before, at the first configure; the same failure mode as `alpha_mode` above.
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            surface
                .get_default_config(&render_state.adapter, width.max(1), height.max(1))
                .expect("The surface isn't supported by this adapter")
        };
        // Store the fitted size, so nothing configures the window's own.
        // `render_scale` starts at 1 so that the resize below, which sets it, logs the fit once.
        let (fit_width, fit_height, _) = surface_fit(width, height, self.max_surface_side());
        self.surfaces.insert(
            viewport_id,
            SurfaceState {
                hdr: Default::default(),
                capture: None,
                surface,
                window,
                width: fit_width,
                height: fit_height,
                window_width: width,
                window_height: height,
                render_scale: 1.0,
                alpha_mode,
                default_config,
                resizing,
                needs_reconfigure: false,
                needs_recreate: false,
            },
        );
        let Some(width) = NonZeroU32::new(width) else {
            log::debug!("The window width was zero; skipping generate textures");
            return;
        };
        let Some(height) = NonZeroU32::new(height) else {
            log::debug!("The window height was zero; skipping generate textures");
            return;
        };
        self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height);
    }

    /// Returns the maximum texture dimension supported if known
    ///
    /// This API will only return a known dimension after `set_window()` has been called
    /// at least once, since the underlying device and render state are initialized lazily
    /// once we have a window (that may determine the choice of adapter/device).
    pub fn max_texture_side(&self) -> Option<usize> {
        self.render_state
            .as_ref()
            .map(|rs| rs.device.limits().max_texture_dimension_2d as usize)
    }

    /// The largest side a surface may be configured at, or no limit
    /// before the device exists (nothing is configured then).
    fn max_surface_side(&self) -> u32 {
        self.render_state
            .as_ref()
            .map_or(u32::MAX, |rs| rs.device.limits().max_texture_dimension_2d)
    }

    fn resize_and_generate_depth_texture_view_and_msaa_view(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        // Configure the surface, and size the depth and MSAA textures,
        // within the device's limit; `surface_fit` keeps a non-zero side non-zero.
        let max_side = self.max_surface_side();
        let (window_width, window_height) = (width_in_pixels.get(), height_in_pixels.get());
        let (width, height, render_scale) = surface_fit(window_width, window_height, max_side);

        let render_state = self.render_state.as_ref().unwrap();
        let surface_state = self.surfaces.get_mut(&viewport_id).unwrap();

        if render_scale < 1.0 && surface_state.render_scale >= 1.0 {
            log::warn!(
                "the window is {window_width} × {window_height} pixels, more than this GPU draws \
                 ({max_side} a side): drawing it at {width} × {height} and scaling it up"
            );
        }
        surface_state.width = width;
        surface_state.height = height;
        surface_state.window_width = window_width;
        surface_state.window_height = window_height;
        surface_state.render_scale = render_scale;

        Self::configure_surface(surface_state, render_state, &self.config.surface);

        if let Some(depth_format) = self.options.depth_stencil_format {
            self.depth_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_depth_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: depth_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[depth_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }

        if let Some(render_state) = (self.options.msaa_samples > 1)
            .then_some(self.render_state.as_ref())
            .flatten()
        {
            let texture_format = render_state.target_format;
            self.msaa_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_msaa_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[texture_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
    }

    /// Handles changes of the resizing state.
    ///
    /// Should be called prior to the first [`Painter::on_window_resized`] call and after the last in
    /// the chain. Used to apply platform-specific logic, e.g. OSX Metal window resize jitter fix.
    pub fn on_window_resize_state_change(&mut self, viewport_id: ViewportId, resizing: bool) {
        profiling::function_scope!();

        let Some(state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if state.resizing == resizing {
            if resizing {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call while resizing"
                );
            } else {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call after resizing"
                );
            }
            return;
        }

        // Set before reconfiguring so macOS live resize uses the temporary latency bump above.
        state.resizing = resizing;

        // Resizing is a bit tricky on macOS.
        // It requires enabling ["present_with_transaction"](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction)
        // flag to avoid jittering during the resize. Even though resize jittering on macOS
        // is common across rendering backends, the solution for wgpu/metal is known.
        //
        // See https://github.com/emilk/egui/issues/903
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        {
            // SAFETY: `as_hal::<Metal>()` returns `None` unless this surface is backed by wgpu's
            // Metal backend.
            unsafe {
                if let (Some(render_state), Some(hal_surface)) = (
                    self.render_state.as_ref(),
                    state.surface.as_hal::<wgpu::hal::api::Metal>(),
                ) {
                    hal_surface
                        .render_layer()
                        .lock()
                        .setPresentsWithTransaction(resizing);

                    Self::configure_surface(state, render_state, &self.config.surface);
                }
            }
        }
    }

    pub fn on_window_resized(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        if self.surfaces.contains_key(&viewport_id) {
            self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width_in_pixels,
                height_in_pixels,
            );
        } else {
            log::warn!(
                "Ignoring window resize notification with no surface created via Painter::set_window()"
            );
        }
    }

    /// Returns two things:
    ///
    /// The approximate number of seconds spent on vsync-waiting (if any),
    /// and the captures captured screenshot if it was requested.
    ///
    /// If `capture_data` isn't empty, a screenshot will be captured.
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> f32 {
        profiling::function_scope!();

        /// Guard to ensure that commands are always submitted to the renderer queue
        /// so that calls to [`write_buffer()`](https://docs.rs/wgpu/latest/wgpu/struct.Queue.html#method.write_buffer)
        /// are completed even if we take a codepath which doesn't submit commands and avoids
        /// internal buffers growing indefinitely.
        ///
        /// This may happen, for example, if no output frame is resolved.
        /// See <https://github.com/emilk/egui/pull/7928> for full context.
        struct RendererQueueGuard<'q> {
            queue: &'q wgpu::Queue,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                // Only submit an empty command buffer array if no commands were
                // explicitly submitted.
                if !self.commands_submitted {
                    self.queue.submit([]);
                }
            }
        }

        let capture = !capture_data.is_empty();
        let mut vsync_sec = 0.0;

        // If the previous frame produced `CurrentSurfaceTexture::Lost`, the action match
        // below set `needs_recreate`. Recreate the surface now, before re-borrowing
        // `self.render_state` / `self.surfaces` for the rest of the paint.
        if self
            .surfaces
            .get(&viewport_id)
            .is_some_and(|s| s.needs_recreate)
            && let Err(err) = self.recreate_surface(viewport_id, window)
        {
            log::error!("Failed to recreate surface for {viewport_id:?}: {err}");
            return vsync_sec;
        }

        let viewport_transparent = self.viewport_transparent(viewport_id);

        let Some(render_state) = self.render_state.as_mut() else {
            return vsync_sec;
        };

        let mut render_queue_guard = RendererQueueGuard {
            queue: &render_state.queue,
            commands_submitted: false,
        };

        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return vsync_sec;
        };

        // A surface that is premultiplied only so DirectComposition keeps it composed
        // (`install_surface`) stays opaque, as it would be with an opaque alpha mode.
        let keep_opaque = surface_state.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied
            && !viewport_transparent;
        let clear_color = if keep_opaque {
            [clear_color[0], clear_color[1], clear_color[2], 1.0]
        } else {
            clear_color
        };

        let white = if let Some(space) = render_state.hdr_color_space {
            let had_prior_read = surface_state.hdr.has_read();
            let prev_headroom = surface_state.hdr.headroom;
            let prev_white = surface_state.hdr.white;
            let prev_white_nits = surface_state.hdr.white_nits;
            surface_state
                .hdr
                .refresh(window, &surface_state.surface, render_state, space);

            let mut changed = prev_headroom != surface_state.hdr.headroom
                || prev_white != surface_state.hdr.white
                || prev_white_nits != surface_state.hdr.white_nits;

            {
                let mut headrooms = render_state.display_headrooms.write();
                if headrooms.get(&viewport_id).copied() != Some(surface_state.hdr.headroom) {
                    headrooms.insert(viewport_id, surface_state.hdr.headroom);
                    changed = true;
                }
            }
            if viewport_id == ViewportId::ROOT {
                let mut headroom = render_state.display_headroom.write();
                if *headroom != surface_state.hdr.headroom {
                    *headroom = surface_state.hdr.headroom;
                    changed = true;
                }
                let mut sdr_white = render_state.sdr_white_nits.write();
                if *sdr_white != surface_state.hdr.white_nits {
                    *sdr_white = surface_state.hdr.white_nits;
                    changed = true;
                }
            }
            if changed {
                self.context.request_repaint_of(viewport_id);
                if viewport_id != ViewportId::ROOT {
                    self.context.request_repaint_of(ViewportId::ROOT);
                }
            }
            self.context
                .request_repaint_after_for(hdr::REFRESH_INTERVAL, viewport_id);

            // Keep this frame's presentation white paired with the headroom that UI/callbacks
            // already read before painting; when `changed` is true, the requested repaint applies
            // the refreshed headroom and white together on the next frame.
            hdr::frame_presentation_white(had_prior_read, prev_white, surface_state.hdr.white)
        } else {
            surface_state.hdr.white
        };
        let pq = render_state.hdr_color_space == Some(wgpu::SurfaceColorSpace::Bt2100Pq);
        let transform_output = pq || white != 1.0;

        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });

        // Upload all resources for the GPU.
        // A surface fitted within the GPU's limit is drawn smaller.
        let screen_descriptor = renderer::ScreenDescriptor {
            size_in_pixels: [surface_state.width, surface_state.height],
            pixels_per_point: pixels_per_point * surface_state.render_scale,
        };

        let user_cmd_bufs = {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, image_deltas) in textures_delta.set.drain() {
                for image_delta in image_deltas {
                    renderer.update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &image_delta,
                    );
                }
            }

            renderer.update_buffers(
                &render_state.device,
                &render_state.queue,
                &mut encoder,
                clipped_primitives,
                &screen_descriptor,
            )
        };

        if surface_state.needs_reconfigure {
            Self::configure_surface(surface_state, render_state, &self.config.surface);
            surface_state.needs_reconfigure = false;
        }

        let output_frame = {
            profiling::scope!("get_current_texture");
            // This is what vsync-waiting happens on my Mac.
            let start = web_time::Instant::now();
            let output_frame = surface_state.surface.get_current_texture();
            vsync_sec += start.elapsed().as_secs_f32();
            output_frame
        };

        // `None` when there is no frame to present to. A capture is rendered to its own
        // texture and copied back to the cpu, so it is served even then — that is how a hidden
        // window, which the compositor gives no surface texture, is screenshotted at all.
        let output_frame = match output_frame {
            wgpu::CurrentSurfaceTexture::Success(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                surface_state.needs_reconfigure = true;
                Some(frame)
            }
            other => {
                match (*self.config.on_surface_status)(&other) {
                    SurfaceErrorAction::Reconfigure => {
                        Self::configure_surface(surface_state, render_state, &self.config.surface);
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::RecreateSurface => {
                        // Because of ownership, I could not find an easy way to do a full recovery here,
                        // as that would involve dropping the old surface and creating a new one.
                        // For now, we defer the recreation to the beginning of the next frame (which
                        // we ensure to arrive via `request_repaint_of`). A cleaner solution would be
                        // to untangle the ownership of `RenderState`.
                        surface_state.needs_recreate = true;
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::SkipFrame => {}
                }
                if !capture {
                    return vsync_sec;
                }
                None
            }
        };

        let mut capture_buffer = None;
        {
            let renderer = render_state.renderer.read();

            let target_texture = if capture || transform_output {
                // The frame we would have presented decides the capture, when there is one.
                // Without it we have only the surface we configured, which is the same thing
                // as long as no resize is in flight.
                let (size, format) = match &output_frame {
                    Some(output_frame) => {
                        (output_frame.texture.size(), output_frame.texture.format())
                    }
                    None => (
                        wgpu::Extent3d {
                            width: surface_state.width,
                            height: surface_state.height,
                            depth_or_array_layers: 1,
                        },
                        render_state.target_format,
                    ),
                };
                if size.width == 0 || size.height == 0 {
                    log::warn!("Cannot capture a screenshot of a zero-sized surface");
                    return vsync_sec;
                }

                let capture_state = surface_state
                    .capture
                    .get_or_insert_with(|| CaptureState::new(&render_state.device, size, format));
                capture_state.update(&render_state.device, size);
                capture_state.set_output(&render_state.queue, white, pq, keep_opaque);

                &capture_state.texture
            } else if let Some(output_frame) = &output_frame {
                &output_frame.texture
            } else {
                // Unreachable: without a frame to present to, and with nothing to capture,
                // we returned above.
                return vsync_sec;
            };
            let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

            let (view, resolve_target) = (self.options.msaa_samples > 1)
                .then_some(self.msaa_texture_view.get(&viewport_id))
                .flatten()
                .map_or((&target_view, None), |texture_view| {
                    (texture_view, Some(&target_view))
                });

            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: self.depth_texture_view.get(&viewport_id).map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_depth_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                // It is very unlikely that the depth buffer is needed after egui finished rendering
                                // so no need to store it. (this can improve performance on tiling GPUs like mobile chips or Apple Silicon)
                                store: wgpu::StoreOp::Discard,
                            }),
                        stencil_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_stencil_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0),
                                store: wgpu::StoreOp::Discard,
                            }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Forgetting the pass' lifetime means that we are no longer compile-time protected from
            // runtime errors caused by accessing the parent encoder before the render pass is dropped.
            // Since we don't pass it on to the renderer, we should be perfectly safe against this mistake here!
            let mut render_pass = render_pass.forget_lifetime();
            renderer.render(&mut render_pass, clipped_primitives, &screen_descriptor);
            // egui's blending keeps the opaque clear's alpha at 1, but a paint callback can write
            // less, and DirectComposition would show what is behind the window there.
            if keep_opaque
                && clipped_primitives
                    .iter()
                    .any(|p| matches!(p.primitive, epaint::Primitive::Callback(_)))
            {
                let pipeline = self.opaque_alpha.get_or_insert_with(|| {
                    opaque_alpha_pipeline(
                        &render_state.device,
                        render_state.target_format,
                        &self.options,
                    )
                });
                let [width, height] = screen_descriptor.size_in_pixels;
                render_pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
                render_pass.set_pipeline(pipeline);
                render_pass.draw(0..3, 0..1);
            }
            drop(render_pass);

            if capture && let Some(capture_state) = &mut surface_state.capture {
                capture_buffer = capture_state.copy_textures_bounded(
                    &render_state.device,
                    output_frame.as_ref(),
                    &mut encoder,
                );
            } else if transform_output
                && let Some(state) = &surface_state.capture
                && let Some(output) = &output_frame
            {
                state.present(&output.texture, &mut encoder);
            }
        }

        let encoded = {
            profiling::scope!("CommandEncoder::finish");
            encoder.finish()
        };

        // Submit the commands: both the main buffer and user-defined ones.
        {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
        };

        // Ensure that the queue guard does not do unnecessary work when dropped
        render_queue_guard.commands_submitted = true;

        // Free textures marked for destruction **after** queue submit since they might still be used in the current frame.
        // Calling `wgpu::Texture::destroy` on a texture that is still in use would invalidate the command buffer(s) it is used in.
        // However, once we called `wgpu::Queue::submit`, it is up for wgpu to determine how long the underlying gpu resource has to live.
        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for id in textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        }

        if let Some(capture_buffer) = capture_buffer
            && let Some(capture_state) = &mut surface_state.capture
        {
            capture_state.read_screen_rgba_bounded(capture_buffer, capture_data);
        }

        if let Some(output_frame) = output_frame {
            window.pre_present_notify();

            profiling::scope!("present");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state.queue.present(output_frame);
            vsync_sec += start.elapsed().as_secs_f32();
        }

        vsync_sec
    }

    pub fn gc_viewports(&mut self, active_viewports: &ViewportIdSet) {
        self.remove_surfaces(|id| !active_viewports.contains(&id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.transparent
            .retain(|id, _| active_viewports.contains(id));
        if let Some(render_state) = &self.render_state {
            render_state
                .display_headrooms
                .write()
                .retain(|id, _| active_viewports.contains(id));
        }
    }

    /// Whether the device has been lost; see [`RenderState::is_device_lost`].
    fn device_lost(&self) -> bool {
        self.render_state
            .as_ref()
            .is_some_and(RenderState::is_device_lost)
    }

    /// Removes the surfaces `remove` selects. On a lost Vulkan device they are leaked (see
    /// [`leaks_removed_surfaces`]), and their windows are hidden, since a leaked surface keeps
    /// its window open. Where winit can't hide a window (Wayland), it is minimized instead.
    fn remove_surfaces(&mut self, remove: impl FnMut(ViewportId) -> bool) {
        // `get_info` clones the adapter's strings, so it is only called on a lost device.
        let leak = self.render_state.as_ref().is_some_and(|render_state| {
            render_state.is_device_lost()
                && leaks_removed_surfaces(true, render_state.adapter.get_info().backend)
        });
        remove_surfaces(&mut self.surfaces, remove, leak, |state| {
            log::warn!("The graphics device was lost: leaking the surface of a closed window");
            if let Some(window) = &state.window {
                window.set_visible(false);
                // `is_visible` returns `None` where `set_visible` is unsupported.
                if window.is_visible().is_none() {
                    window.set_minimized(true);
                }
            }
        });
    }

    #[expect(clippy::needless_pass_by_ref_mut, clippy::unused_self)]
    pub fn destroy(&mut self) {
        // TODO(emilk): something here?
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        self.remove_surfaces(|_| true);
    }
}

/// Whether non-transparent surfaces on this adapter should prefer `PreMultiplied` so
/// Windows `DirectComposition` keeps them composed (preventing VRR/G-SYNC brightness shifts).
fn prefer_composed_opaque(adapter: &wgpu::Adapter) -> bool {
    cfg!(windows) && adapter.get_info().backend == wgpu::Backend::Dx12
}

/// The alpha mode of a surface that supports `supported`: one with transparency when
/// `transparent` and the surface has one (pre-multiplied before post-multiplied), or
/// `PreMultiplied` when `prefer_composed_opaque` and the surface offers it, otherwise
/// [`wgpu::CompositeAlphaMode::Auto`].
fn composite_alpha_mode(
    transparent: bool,
    prefer_composed_opaque: bool,
    supported: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
    if transparent {
        // Prefer pre multiplied over post multiplied!
        if supported.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else if supported.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
            wgpu::CompositeAlphaMode::PostMultiplied
        } else {
            wgpu::CompositeAlphaMode::Auto
        }
    } else if prefer_composed_opaque && supported.contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        // A DirectComposition swapchain (`WgpuSetupCreateNew`'s default on Windows). With
        // an opaque alpha mode DWM may still hand it to the display directly, and the
        // driver then runs it with a variable refresh rate; premultiplied keeps it composed.
        // `paint_and_update_textures` keeps alpha opaque, so it looks the same.
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        wgpu::CompositeAlphaMode::Auto
    }
}

/// A pipeline for egui's render pass that sets alpha to 1 across the viewport and leaves the
/// colour as it is: one triangle covering the target, writing alpha only.
fn opaque_alpha_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    options: &RendererOptions,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("egui_opaque_alpha"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs_main() -> @location(0) vec4<f32> {
                return vec4<f32>(0.0, 0.0, 0.0, 1.0);
            }"
            .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("egui_opaque_alpha"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        // The same attachments as egui's own pipeline (`Renderer::new`), so it fits its pass.
        depth_stencil: options
            .depth_stencil_format
            .map(|format| wgpu::DepthStencilState {
                format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
        multisample: wgpu::MultisampleState {
            count: options.msaa_samples.max(1),
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALPHA,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use egui::{ViewportId, ViewportIdMap};
    use wgpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

    use super::{composite_alpha_mode, leaks_removed_surfaces, remove_surfaces, surface_fit};

    #[test]
    fn only_a_lost_vulkan_device_leaks_removed_surfaces() {
        assert!(leaks_removed_surfaces(true, wgpu::Backend::Vulkan));
        assert!(!leaks_removed_surfaces(false, wgpu::Backend::Vulkan));
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Dx12,
            wgpu::Backend::Gl,
            wgpu::Backend::Noop,
        ] {
            assert!(
                !leaks_removed_surfaces(true, backend),
                "a lost {backend:?} device leaked its surfaces"
            );
        }
    }

    /// Counts its drops.
    struct Counted<'a>(&'a Cell<usize>);

    impl Drop for Counted<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    fn two_viewports(drops: &Cell<usize>) -> (ViewportIdMap<Counted<'_>>, ViewportId) {
        let closed = ViewportId::from_hash_of("closed");
        let mut surfaces = ViewportIdMap::default();
        surfaces.insert(ViewportId::ROOT, Counted(drops));
        surfaces.insert(closed, Counted(drops));
        (surfaces, closed)
    }

    #[test]
    fn removed_surfaces_are_dropped_while_the_device_works() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |_: &Counted<'_>| leaks.set(leaks.get() + 1);
        remove_surfaces(&mut surfaces, |id| id == closed, false, leak);
        assert_eq!(drops.get(), 1, "the closed surface was not dropped");
        assert_eq!(leaks.get(), 0, "a surface was leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");
    }

    #[test]
    fn removed_surfaces_of_a_lost_device_are_leaked() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |_: &Counted<'_>| leaks.set(leaks.get() + 1);
        remove_surfaces(&mut surfaces, |id| id == closed, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 1, "the closed surface was not leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");

        remove_surfaces(&mut surfaces, |_| true, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 2, "the remaining surface was not leaked");
        assert!(surfaces.is_empty(), "a surface was left behind");
    }

    #[test]
    fn a_transparent_surface_takes_an_alpha_mode_with_transparency() {
        assert_eq!(
            composite_alpha_mode(true, false, &[Opaque, PostMultiplied, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(
            composite_alpha_mode(true, false, &[Opaque, PostMultiplied]),
            PostMultiplied
        );
        // Nothing with transparency: the surface stays as an opaque one would be.
        assert_eq!(composite_alpha_mode(true, false, &[Opaque, Inherit]), Auto);
        assert_eq!(
            composite_alpha_mode(false, false, &[Opaque, PreMultiplied]),
            Auto
        );
        // Windows DX12 DirectComposition uses PreMultiplied for opaque windows when offered,
        // while `WGPU_DX12_PRESENTATION_SYSTEM=hwnd` only offers Opaque and falls back to Auto.
        assert_eq!(
            composite_alpha_mode(false, true, &[Opaque, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(composite_alpha_mode(false, true, &[Opaque]), Auto);
    }

    /// What a paint callback can leave behind (colour with alpha 0) comes out opaque with RGB
    /// untouched, on both SDR (`Rgba8Unorm`) and HDR (`Rgba16Float`, including values > 1 and < 0).
    #[test]
    fn opaque_alpha_makes_every_pixel_opaque_and_keeps_its_colour() {
        let setup = crate::WgpuSetup::from(crate::WgpuSetupCreateNew::without_display_handle());
        let instance = pollster::block_on(setup.new_instance());
        let config = crate::WgpuConfiguration {
            wgpu_setup: setup,
            ..Default::default()
        };
        let options = crate::RendererOptions::default();
        let Ok(state) = pollster::block_on(crate::RenderState::create(
            &config, &instance, None, options,
        )) else {
            return;
        };
        let (device, queue) = (&state.device, &state.queue);

        // 1. SDR `Rgba8Unorm` target.
        let size = 64u32; // 64 pixels * 4 bytes = 256 (copy alignment).
        let extent = wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(size * size * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let pipeline =
            super::opaque_alpha_pipeline(device, wgpu::TextureFormat::Rgba8Unorm, &options);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.2,
                            g: 0.6,
                            b: 0.4,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size * 4),
                    rows_per_image: None,
                },
            },
            extent,
        );
        queue.submit([encoder.finish()]);
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the copy finishes");
        let pixels = readback
            .slice(..)
            .get_mapped_range()
            .expect("the buffer is mapped");
        let first = [pixels[0], pixels[1], pixels[2]];
        assert!(
            first[1] > first[0] && first[1] > first[2],
            "the cleared colour survives: {first:?}"
        );
        for px in pixels.chunks_exact(4) {
            assert_eq!(px[3], 255, "every pixel is opaque");
            assert_eq!(px[..3], first, "the colour is untouched everywhere");
        }
        drop(pixels);

        // 2. HDR `Rgba16Float` target with highlights (> 1.0) and wide-gamut negative RGB (< 0.0).
        let hdr_size = 32u32; // 32 pixels * 8 bytes = 256 (copy alignment).
        let hdr_extent = wgpu::Extent3d {
            width: hdr_size,
            height: hdr_size,
            depth_or_array_layers: 1,
        };
        let hdr_target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: hdr_extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let hdr_view = hdr_target.create_view(&wgpu::TextureViewDescriptor::default());
        let hdr_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(hdr_size * hdr_size * 8),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let hdr_pipeline =
            super::opaque_alpha_pipeline(device, wgpu::TextureFormat::Rgba16Float, &options);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &hdr_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 3.5,
                            g: 2.0,
                            b: -0.25,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&hdr_pipeline);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            hdr_target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &hdr_readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(hdr_size * 8),
                    rows_per_image: None,
                },
            },
            hdr_extent,
        );
        queue.submit([encoder.finish()]);
        hdr_readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the HDR copy finishes");
        let hdr_pixels = hdr_readback
            .slice(..)
            .get_mapped_range()
            .expect("the HDR buffer is mapped");
        // IEEE 754 binary16 exact encodings: 3.5 = 0x4300, 2.0 = 0x4000, -0.25 = 0xb400, 1.0 = 0x3c00.
        for px in hdr_pixels.chunks_exact(8) {
            let r = u16::from_le_bytes([px[0], px[1]]);
            let g = u16::from_le_bytes([px[2], px[3]]);
            let b = u16::from_le_bytes([px[4], px[5]]);
            let a = u16::from_le_bytes([px[6], px[7]]);
            assert_eq!(
                [r, g, b, a],
                [0x4300, 0x4000, 0xb400, 0x3c00],
                "HDR RGB (3.5, 2.0, -0.25) must survive untouched and alpha must become 1.0"
            );
        }
    }

    /// A painter whose instance has no backends, so no driver is loaded.
    fn new_painter(support_transparent_backbuffer: bool) -> super::Painter {
        let mut config = crate::WgpuConfiguration::default();
        if let crate::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor.backends = wgpu::Backends::empty();
        }
        let mut future = core::pin::pin!(super::Painter::new(
            egui::Context::default(),
            config,
            support_transparent_backbuffer,
            crate::RendererOptions::default(),
        ));
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(painter) => painter,
            core::task::Poll::Pending => panic!("Painter::new did not finish at once"),
        }
    }

    #[test]
    fn one_viewport_is_transparent_while_the_others_are_not() {
        let popup = ViewportId::from_hash_of("popup");
        let other = ViewportId::from_hash_of("other");

        let mut painter = new_painter(false);
        painter.set_viewport_transparent(popup, Some(true));
        assert!(painter.viewport_transparent(popup));
        assert!(!painter.viewport_transparent(ViewportId::ROOT));
        assert!(!painter.viewport_transparent(other));
        painter.set_viewport_transparent(popup, None);
        assert!(!painter.viewport_transparent(popup));

        // And the other way round: an opaque window in a painter that is transparent.
        let mut painter = new_painter(true);
        painter.set_viewport_transparent(popup, Some(false));
        assert!(!painter.viewport_transparent(popup));
        assert!(painter.viewport_transparent(ViewportId::ROOT));

        // A viewport that is gone forgets its choice.
        painter.gc_viewports(&core::iter::once(ViewportId::ROOT).collect());
        assert!(painter.viewport_transparent(popup));
    }

    #[test]
    fn surface_fit_keeps_windows_within_the_limit() {
        assert_eq!(surface_fit(1920, 1080, 8192), (1920, 1080, 1.0));
        assert_eq!(surface_fit(8192, 100, 8192), (8192, 100, 1.0));

        let (w, h, scale) = surface_fit(16384, 4000, 8192);
        assert_eq!((w, h), (8192, 2000));
        assert!((scale - 0.5).abs() < 1e-6);

        // A thin side never becomes zero, and an empty side stays empty.
        assert_eq!(surface_fit(100_000, 1, 8192).1, 1);
        assert_eq!(surface_fit(100_000, 0, 8192).1, 0);
        // A zero limit is treated as one pixel.
        assert_eq!(surface_fit(10, 10, 0), (1, 1, 0.1));
    }
}
