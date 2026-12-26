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
        self.install_gpu_compositor(rs);
    }

    /// Install a device after desktop adapter selection. The GPU test harness
    /// provides its own device, including a software Vulkan adapter on CI.
    pub(crate) fn install_gpu_compositor(&mut self, rs: eframe::egui_wgpu::RenderState) {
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
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| filmcraft_gpu::GpuCompositor::new(&rs.device, &rs.queue)));
        match made {
            Ok(compositor) if !broken.load(std::sync::atomic::Ordering::Relaxed) => {
                let max_texture = rs.device.limits().max_texture_dimension_2d;
                self.frames.set_raw_16bit(compositor.uploads_raw_16bit());
                self.gpu = Some(GpuState {
                    scopes: Default::default(),
                    presented_view: None,
                    presented_epoch: self.session.document_epoch,
                    render_state: rs,
                    compositor,
                    texture: None,
                    last_key: None,
                    last_generation: None,
                    size: (0, 0),
                    last_ms: 0.0,
                    broken,
                    max_texture,
                    resident_nv12: None,
                });
            }
            _ => log::error!("GPU compositor failed to initialise; compositing on the CPU"),
        }
    }

    /// The desktop's hardware decoder can publish NV12 on the monitor's device.
    pub fn set_resident_nv12(&mut self, enabled: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if let Some(gpu) = &mut self.gpu {
            gpu.resident_nv12 = Some(enabled);
        }
    }

    /// Drop the GPU compositor after a GPU error; the monitors composite on the CPU from then on.
    fn disable_gpu(&mut self, why: &str) {
        log::error!("GPU compositor disabled: {why}");
        self.frames.set_raw_16bit(false);
        self.gpu = None;
        self.ui.status = tl!("Graphics problem: switched to software compositing").into();
    }

    pub(crate) fn drop_broken_gpu(&mut self) {
        if self.gpu.as_ref().is_some_and(|gpu| gpu.broken.load(std::sync::atomic::Ordering::Relaxed)) {
            self.disable_gpu("device error");
        }
    }

    /// Composite a plan on the GPU and return the egui texture showing it. `generation` is the
    /// plan's publication token from the same cache read as the plan.
    pub fn gpu_present(&mut self, key: FrameKey, plan: &frames::GpuPlan, generation: Option<u64>) -> Option<(egui::TextureId, (u32, u32))> {
        self.drop_broken_gpu();
        let g = self.gpu.as_mut()?;
        if g.last_key == Some(key)
            && g.last_generation == generation
            && g.presented_epoch == self.session.document_epoch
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
        let mut renderer = g.render_state.renderer.write();
        let id = match g.texture {
            Some(id) => {
                renderer.update_egui_texture_from_wgpu_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear, id);
                id
            }
            None => renderer.register_native_texture(&g.render_state.device, &view, eframe::wgpu::FilterMode::Linear),
        };
        g.texture = Some(id);
        g.presented_view = Some(view);
        g.presented_epoch = self.session.document_epoch;
        g.last_key = Some(key);
        g.last_generation = generation;
        g.size = size;
        Some((id, size))
    }
}
