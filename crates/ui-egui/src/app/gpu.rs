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
                    size: (0, 0),
                    last_ms: 0.0,
                    broken,
                    max_texture,
                    resident_nv12: None,
                });
            }
            _ => {
                // A driver that cannot compile the compositor's shaders (the DX12 path on some
                // Adreno drivers) is not "no GPU": the window is drawn by one. Say so in the UI as
                // well as the log, or the preview simply renders on the CPU and looks like the app
                // never saw the graphics card.
                let info = rs.adapter.get_info();
                log::error!("GPU compositor failed to initialise on {:?} ({:?}, {:?}); compositing on the CPU", info.name, info.backend, info.driver);
                self.ui.status = tl!("GPU acceleration is unavailable; preview renders on the CPU").to_string();
            }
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

    /// Composite a plan on the GPU and return the egui texture showing it.
    pub fn gpu_present(&mut self, key: FrameKey, plan: &frames::GpuPlan) -> Option<(egui::TextureId, (u32, u32))> {
        self.drop_broken_gpu();
        let g = self.gpu.as_mut()?;
        if g.last_key == Some(key)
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
        g.size = size;
        Some((id, size))
    }
}

#[cfg(test)]
mod status_visibility_tests {
    use super::FilmcraftApp;

    #[test]
    fn cpu_fallback_status_is_painted_and_respects_hidden_bar() {
        let app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe(move |_| app);
        h.run_steps(4);
        let project = h.state().session.project.clone();
        let playheads = h.state().session.state.playheads.clone();
        h.state_mut().ui.show_status_bar = true;
        let expected = tl!("GPU acceleration is unavailable; preview renders on the CPU").to_string();
        // Simulate the message written by the compositor-initialization failure arm.
        h.state_mut().ui.status = expected.clone();
        h.step();
        assert_eq!(h.state().ui.status, expected);
        assert!(h.state().gpu.is_none());
        assert!(std::sync::Arc::ptr_eq(&h.state().session.project, &project));
        assert_eq!(h.state().session.state.playheads, playheads);

        fn visible_status(shape: &egui::Shape, clip: egui::Rect, expected: &str) -> bool {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == expected => {
                    let visible = shape.visual_bounding_rect().intersect(clip);
                    visible.is_positive() && visible.top() >= 780.0 && visible.bottom() <= 800.0
                }
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| visible_status(shape, clip, expected)),
                _ => false,
            }
        }
        assert!(h.output().shapes.iter().any(|s| visible_status(&s.shape, s.clip_rect, &expected)), "fallback status must paint inside the status bar");
        h.state_mut().ui.show_status_bar = false;
        h.step();
        assert!(!h.output().shapes.iter().any(|s| visible_status(&s.shape, s.clip_rect, &expected)));
    }
}
