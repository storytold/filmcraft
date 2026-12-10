use std::sync::Arc;

use super::{FilmcraftApp, FrameKey, GpuState, SurfaceHdrInfo, frames, gpu_compositor_unsupported, hdr_monitor, plan_side};

impl SurfaceHdrInfo {
    /// Clone live surface HDR metadata handles from `rs`.
    pub fn from_render_state(rs: &eframe::egui_wgpu::RenderState) -> Self {
        Self {
            target_format: rs.target_format,
            hdr_color_space: rs.hdr_color_space,
            display_headroom: Arc::clone(&rs.display_headroom),
            display_headrooms: Arc::clone(&rs.display_headrooms),
            sdr_white_nits: Arc::clone(&rs.sdr_white_nits),
        }
    }

    /// Valid HDR headroom (`> 1.0` and finite) for `viewport_id`, falling back to the root headroom.
    pub fn viewport_headroom(&self, viewport_id: egui::ViewportId) -> Option<f32> {
        let raw = if let Some(&h) = self.display_headrooms.read().get(&viewport_id) { h } else { *self.display_headroom.read() };
        raw.filter(|h| h.is_finite() && *h > 1.0)
    }

    /// Valid display SDR reference white level in cd/m², when reported by the surface.
    pub fn sdr_white_nits(&self) -> Option<f32> {
        (*self.sdr_white_nits.read()).filter(|n| n.is_finite() && *n > 0.0)
    }
}

/// Process-lifetime cached value of `FILMCRAFT_HDR_DISPLAY` so repaints never poll `std::env`.
fn hdr_display_env_override() -> Option<&'static str> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ENV: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        ENV.get_or_init(|| std::env::var(filmcraft_engine::settings::HDR_DISPLAY_ENV).ok()).as_deref()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

impl FilmcraftApp {
    /// Record HDR surface metadata from `rs` independently of GPU compositing.
    pub fn set_surface_hdr(&mut self, rs: &eframe::egui_wgpu::RenderState) {
        self.surface_hdr = Some(SurfaceHdrInfo::from_render_state(rs));
    }

    /// Enable the GPU compositor on the eframe wgpu device.
    pub fn set_wgpu(&mut self, rs: eframe::egui_wgpu::RenderState) {
        self.set_surface_hdr(&rs);
        if let Some(why) = gpu_compositor_unsupported(&rs.adapter) {
            log::warn!("GPU compositor disabled ({why}); compositing on the CPU");
            // Say so instead of letting the preview quietly crawl: "GPU 0 %, CPU 100 %" with no
            // explanation read like a renderer bug when the machine simply has no GPU access.
            self.ui.status = format!("{} ({why})", tl!("GPU acceleration is unavailable; preview renders on the CPU"));
            return;
        }
        // wgpu's default reaction to a validation error or lost device is to panic, which closed
        // the app (or left the monitors blank) on GPUs the compositor doesn't suit. Log instead and
        // fall back to the CPU compositor.
        let broken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = broken.clone();
        rs.device.on_uncaptured_error(std::sync::Arc::new(move |e: eframe::wgpu::Error| {
            log::error!("GPU error, switching to the CPU compositor: {e}");
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }));
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let compositor = filmcraft_gpu::GpuCompositor::new(&rs.device, &rs.queue);
            let hdr_resources = hdr_monitor::HdrPresentResources::new(&rs.device, rs.target_format);
            (compositor, hdr_resources)
        }));
        match made {
            Ok((compositor, hdr_resources)) if !broken.load(std::sync::atomic::Ordering::Relaxed) => {
                let max_texture = rs.device.limits().max_texture_dimension_2d;
                rs.renderer.write().callback_resources.insert(hdr_resources);
                self.frames.set_raw_16bit(compositor.uploads_raw_16bit());
                self.gpu = Some(GpuState {
                    render_state: rs,
                    compositor,
                    texture: None,
                    last_key: None,
                    size: (0, 0),
                    program_hdr_view: None,
                    program_hdr_key: None,
                    program_hdr_size: (0, 0),
                    source_hdr_tex: filmcraft_gpu::hdr_present::HdrImageTexture::new(),
                    source_hdr_key: None,
                    source_hdr_size: (0, 0),
                    last_ms: 0.0,
                    broken,
                    max_texture,
                });
            }
            _ => log::error!("GPU compositor failed to initialise; compositing on the CPU"),
        }
    }

    /// Whether the wgpu render surface is configured for HDR output.
    pub fn hdr_surface_active(&self) -> bool {
        self.surface_hdr.as_ref().is_some_and(|s| s.hdr_color_space.is_some())
    }

    /// Live surface HDR headroom (`> 1.0`) for `viewport_id` regardless of GPU compositor state.
    pub fn hdr_surface_headroom(&self, viewport_id: egui::ViewportId) -> Option<f32> {
        let s = self.surface_hdr.as_ref()?;
        s.hdr_color_space?;
        s.viewport_headroom(viewport_id)
    }

    /// Active HDR display headroom (`> 1.0`) for `viewport_id` when GPU compositing is active, an
    /// HDR surface is live, Extended Dynamic Range monitoring is enabled, and the display reports
    /// headroom above SDR white.
    pub fn hdr_display_headroom(&self, viewport_id: egui::ViewportId) -> Option<f32> {
        self.gpu.as_ref()?;
        if !filmcraft_engine::settings::hdr_display_enabled(self.session.prefs.color.extended_dynamic_range, hdr_display_env_override()) {
            return None;
        }
        self.hdr_surface_headroom(viewport_id)
    }

    /// Current display SDR reference white level in cd/m², when reported by the OS/wgpu surface.
    pub fn hdr_sdr_white_nits(&self) -> Option<f32> {
        self.surface_hdr.as_ref().and_then(SurfaceHdrInfo::sdr_white_nits)
    }

    /// Drop the GPU compositor after a GPU error; the monitors composite on the CPU from then on.
    fn disable_gpu(&mut self, why: &str) {
        log::error!("GPU compositor disabled: {why}");
        self.frames.set_raw_16bit(false);
        if let Some(g) = self.gpu.take() {
            let mut renderer = g.render_state.renderer.write();
            if let Some(id) = g.texture {
                renderer.free_texture(&id);
            }
            renderer.callback_resources.remove::<hdr_monitor::HdrPresentResources>();
        }
        self.ui.status = tl!("Graphics problem: switched to software compositing").into();
    }

    /// Composite a plan on the GPU and return the egui texture showing it.
    pub fn gpu_present(&mut self, key: FrameKey, plan: &frames::GpuPlan) -> Option<(egui::TextureId, (u32, u32))> {
        if self.gpu.as_ref()?.broken.load(std::sync::atomic::Ordering::Relaxed) {
            self.disable_gpu("device error");
            return None;
        }
        let g = self.gpu.as_mut()?;
        if g.last_key == Some(key)
            && let Some(t) = g.texture
        {
            return Some((t, g.size));
        }
        if plan_side(&plan.plan) > g.max_texture as usize {
            self.disable_gpu("frame larger than the GPU's maximum texture size");
            return None;
        }
        let t0 = web_time::Instant::now();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (view, size) = g.compositor.composite_prepared(&plan.plan, Some(&plan.prepared));
            (view.clone(), size)
        }));
        let Ok((view, size)) = ran else {
            self.disable_gpu("compositor panicked");
            return None;
        };
        let g = self.gpu.as_mut()?;
        g.last_ms = t0.elapsed().as_secs_f32() * 1000.0;
        // `composite_prepared` overwrites the shared linear accumulator; invalidate any cached HDR view.
        g.program_hdr_view = None;
        g.program_hdr_key = None;
        let mut renderer = g.render_state.renderer.write();
        let id = match g.texture {
            Some(id) => {
                renderer.update_egui_texture_from_wgpu_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear, id);
                id
            }
            None => renderer.register_native_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear),
        };
        g.texture = Some(id);
        g.last_key = Some(key);
        g.size = size;
        Some((id, size))
    }

    /// Composite a plan into the linear `Rgba16Float` accumulator for direct HDR display presentation.
    pub fn gpu_present_hdr(&mut self, key: FrameKey, plan: &frames::GpuPlan) -> Option<(eframe::wgpu::TextureView, (u32, u32))> {
        if self.gpu.as_ref()?.broken.load(std::sync::atomic::Ordering::Relaxed) {
            self.disable_gpu("device error");
            return None;
        }
        let g = self.gpu.as_mut()?;
        if g.program_hdr_key == Some(key)
            && let Some(view) = g.program_hdr_view.clone()
        {
            return Some((view, g.program_hdr_size));
        }
        if plan_side(&plan.plan) > g.max_texture as usize {
            self.disable_gpu("frame larger than the GPU's maximum texture size");
            return None;
        }
        let t0 = web_time::Instant::now();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (view, size) = g.compositor.composite_prepared_linear(&plan.plan, Some(&plan.prepared));
            (view.clone(), size)
        }));
        let Ok((view, size)) = ran else {
            self.disable_gpu("compositor panicked");
            return None;
        };
        let g = self.gpu.as_mut()?;
        g.last_ms = t0.elapsed().as_secs_f32() * 1000.0;
        g.program_hdr_view = Some(view.clone());
        g.program_hdr_key = Some(key);
        g.program_hdr_size = size;
        Some((view, size))
    }

    /// Upload a linear premultiplied `f32` RGBA image into the reusable `Rgba16Float` texture for
    /// HDR Source monitor presentation.
    pub fn gpu_present_hdr_image(&mut self, key: FrameKey, img: &filmcraft_render::Image) -> Option<(eframe::wgpu::TextureView, (u32, u32))> {
        if self.gpu.as_ref()?.broken.load(std::sync::atomic::Ordering::Relaxed) {
            self.disable_gpu("device error");
            return None;
        }
        let g = self.gpu.as_mut()?;
        if g.source_hdr_key == Some(key)
            && let Some(view) = g.source_hdr_tex.view()
        {
            return Some((view, g.source_hdr_size));
        }
        let (Ok(w), Ok(h)) = (u32::try_from(img.w), u32::try_from(img.h)) else {
            return None;
        };
        let ran =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.source_hdr_tex.upload(&g.render_state.device, &g.render_state.queue, w, h, &img.px)));
        let Ok(uploaded) = ran else {
            self.disable_gpu("HDR image upload panicked");
            return None;
        };
        let view = uploaded?;
        let g = self.gpu.as_mut()?;
        g.source_hdr_key = Some(key);
        g.source_hdr_size = (w, h);
        Some((view, (w, h)))
    }
}
