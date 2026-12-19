use super::{FilmcraftApp, FrameKey, GpuState, frames, gpu_compositor_unsupported, plan_side};

impl FilmcraftApp {
    /// Enable the GPU compositor on the eframe wgpu device.
    pub fn set_wgpu(&mut self, rs: eframe::egui_wgpu::RenderState) {
        if let Some(why) = gpu_compositor_unsupported(&rs.adapter) {
            log::warn!("GPU compositor disabled ({why}); compositing on the CPU");
            // Say so instead of letting the preview quietly crawl: "GPU 0 %, CPU 100 %" with no
            // explanation read like a renderer bug when the machine simply has no GPU access.
            self.ui.status = format!("{} ({why})", tl!("GPU acceleration is unavailable; preview renders on the CPU"));
            return;
        }
        // wgpu's default reaction to a validation or internal error, or a lost device, is to panic,
        // which closed the app (or left the monitors blank) on GPUs the compositor doesn't suit. Log
        // instead and fall back to the CPU compositor. The effect stage captures its own errors, so
        // a failure there only sends effects to the CPU.
        let broken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = broken.clone();
        rs.device.on_uncaptured_error(std::sync::Arc::new(move |e: eframe::wgpu::Error| {
            log::error!("GPU error, switching to the CPU compositor: {e}");
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }));
        self.clear_native_tiles();
        self.frames.set_thumbnail_device(None);
        let made =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| filmcraft_gpu::GpuCompositor::new(&rs.device, &rs.queue).with_adapter(&rs.adapter)));
        match made {
            Ok(compositor) if !broken.load(std::sync::atomic::Ordering::Relaxed) => {
                let max_texture = rs.device.limits().max_texture_dimension_2d;
                self.frames.set_raw_16bit(compositor.uploads_raw_16bit());
                self.gpu = Some(GpuState {
                    #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
                    link: Default::default(),
                    render_state: rs,
                    compositor,
                    texture: None,
                    last_key: None,
                    size: (0, 0),
                    last_ms: 0.0,
                    bound_view: None,
                    broken,
                    max_texture,
                    resident_nv12: None,
                    tiles: Default::default(),
                    #[cfg(not(target_arch = "wasm32"))]
                    worker: None,
                });
            }
            _ => log::error!("GPU compositor failed to initialise; compositing on the CPU"),
        }
    }

    /// The desktop's hardware decoder can publish NV12 on the monitor's device.
    pub fn set_resident_nv12(&mut self, enabled: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if let Some(gpu) = &mut self.gpu {
            gpu.resident_nv12 = Some(enabled);
            self.frames.set_thumbnail_device(Some(gpu));
        }
    }

    /// Reuse the monitor device and queue, even without a hardware decoder.
    #[cfg(any(windows, all(not(target_arch = "wasm32"), feature = "linked-preview")))]
    pub fn window_export(&self) -> Option<filmcraft_gpu::export_renderer::WindowExport> {
        let gpu = self.gpu.as_ref()?;
        let rs = &gpu.render_state;
        let backend = rs.adapter.get_info().backend;
        if !matches!(backend, eframe::wgpu::Backend::Vulkan | eframe::wgpu::Backend::Metal) {
            return None;
        }
        Some(
            filmcraft_gpu::export_renderer::WindowExport::new(
                rs.device.clone(),
                rs.queue.clone(),
                backend, // A linked renderer can run on the window device even if the
                // decoder cannot import surfaces. Keep that capability disabled.
                gpu.resident_nv12.clone().unwrap_or_default(),
                gpu.broken.clone(),
            )
            .with_adapter(&rs.adapter),
        )
    }

    /// Drop the GPU compositor after a GPU error; the monitors composite on the CPU from then on.
    fn disable_gpu(&mut self, why: &str) {
        self.monitor_stats.gpu_failures += 1;
        log::error!("GPU compositor disabled: {why}");
        self.frames.set_raw_16bit(false);
        self.frames.set_thumbnail_device(None);
        self.clear_native_tiles();
        if let Some(g) = self.gpu.take() {
            if let Some(enabled) = g.resident_nv12 {
                enabled.store(false, std::sync::atomic::Ordering::Release);
            }
            if let Some(id) = g.texture {
                g.render_state.renderer.write().free_texture(&id);
            }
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
            self.monitor_stats.same_key_hits += 1;
            return Some((t, g.size));
        }
        if plan_side(&plan.plan) > g.max_texture as usize {
            self.disable_gpu("frame larger than the GPU's maximum texture size");
            return None;
        }
        let t0 = web_time::Instant::now();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.compositor.composite_prepared(&plan.plan, Some(&plan.prepared))));
        let Ok((view, size)) = ran else {
            self.disable_gpu("compositor panicked");
            return None;
        };
        self.bind_gpu_frame(key, view, size, t0.elapsed(), matches!(&plan.plan, filmcraft_render::plan::FramePlan::Image(_)))
    }

    pub(crate) fn bind_gpu_frame(
        &mut self,
        key: FrameKey,
        view: eframe::wgpu::TextureView,
        size: (u32, u32),
        elapsed: std::time::Duration,
        cpu: bool,
    ) -> Option<(egui::TextureId, (u32, u32))> {
        let g = self.gpu.as_mut()?;
        g.last_ms = elapsed.as_secs_f32() * 1000.0;
        let stats = &mut self.monitor_stats;
        stats.submits += 1;
        stats.submit_ns += elapsed.as_nanos() as u64;
        stats.cpu_images += u64::from(cpu);
        // Rendering changes the contents, not the native texture binding.
        // Match the actual view rather than just the dimensions.
        if let Some(id) = g.texture
            && g.bound_view.as_ref() == Some(&view)
        {
            stats.binding_reuses += 1;
            g.last_key = Some(key);
            g.size = size;
            return Some((id, size));
        }
        let started = web_time::Instant::now();
        let mut renderer = g.render_state.renderer.write();
        let id = match g.texture {
            Some(id) => {
                renderer.update_egui_texture_from_wgpu_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear, id);
                id
            }
            None => renderer.register_native_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear),
        };
        stats.bindings += 1;
        stats.binding_ns += started.elapsed().as_nanos() as u64;
        g.bound_view = Some(view);
        g.texture = Some(id);
        g.last_key = Some(key);
        g.size = size;
        Some((id, size))
    }
}
