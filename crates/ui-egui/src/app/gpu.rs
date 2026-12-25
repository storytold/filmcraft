use std::sync::mpsc::{TryRecvError, channel};

use super::{FilmcraftApp, FrameKey, GpuState, frames, gpu_compositor_unsupported, plan_side};
use crate::GpuBuild;

impl GpuBuild {
    /// Whether a device error has made the compositor useless before it was done.
    pub(crate) fn failed(&self) -> bool {
        self.broken.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl FilmcraftApp {
    /// Enable the GPU compositor on the eframe wgpu device. It is built in the background
    /// ([`Self::start_gpu_build`]); `ctx` is woken when it is ready.
    pub fn set_wgpu(&mut self, rs: eframe::egui_wgpu::RenderState, ctx: &egui::Context) {
        if let Some(why) = gpu_compositor_unsupported(&rs.adapter) {
            log::warn!("GPU compositor disabled ({why}); compositing on the CPU");
            // Say so instead of letting the preview quietly crawl: "GPU 0 %, CPU 100 %" with no
            // explanation read like a renderer bug when the machine simply has no GPU access.
            self.ui.status = format!("{} ({why})", tl!("GPU acceleration is unavailable; preview renders on the CPU"));
            return;
        }
        self.start_gpu_build(rs, ctx, filmcraft_gpu::GpuCompositor::new);
    }

    /// Build the compositor on a thread of its own. DirectX 12's shader compiler (FXC) needs seconds for its
    /// pipelines and nothing keeps its output, so building them here held back the window on every start. The
    /// monitors composite on the CPU until [`Self::poll_gpu_build`] takes the result.
    fn start_gpu_build(
        &mut self,
        rs: eframe::egui_wgpu::RenderState,
        ctx: &egui::Context,
        build: impl FnOnce(&eframe::wgpu::Device, &eframe::wgpu::Queue) -> filmcraft_gpu::GpuCompositor + Send + 'static,
    ) {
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
        let (done, built) = channel();
        let (device, queue, wake) = (rs.device.clone(), rs.queue.clone(), ctx.clone());
        let work = move || {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(&device, &queue))) {
                Ok(compositor) => {
                    let _ = done.send(compositor);
                }
                // Closed before the wake-up below, so the pass it causes sees that the build failed.
                Err(_) => drop(done),
            }
            wake.request_repaint();
        };
        self.gpu_build = Some(GpuBuild { render_state: rs, broken, built, resident_nv12: None });
        #[cfg(target_arch = "wasm32")]
        {
            work();
            self.poll_gpu_build();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = std::thread::Builder::new().name("gpu-compositor-build".into()).spawn(work) {
            log::error!("can't start the GPU compositor's build thread: {e}");
        }
    }

    /// Take the compositor [`Self::start_gpu_build`] made, once it is there.
    pub(super) fn poll_gpu_build(&mut self) {
        let Some(build) = self.gpu_build.take() else { return };
        let made = build.built.try_recv();
        // one whose device failed is of no use, so it is not waited for
        if matches!(made, Err(TryRecvError::Empty)) && !build.failed() {
            self.gpu_build = Some(build);
            return;
        }
        let GpuBuild { render_state: rs, broken, resident_nv12, .. } = build;
        match made {
            Ok(compositor) if !broken.load(std::sync::atomic::Ordering::Relaxed) => {
                let max_texture = rs.device.limits().max_texture_dimension_2d;
                self.frames.set_raw_16bit(compositor.uploads_raw_16bit());
                self.gpu = Some(GpuState {
                    render_state: rs,
                    compositor,
                    texture: None,
                    last_key: None,
                    size: (0, 0),
                    last_ms: 0.0,
                    broken,
                    max_texture,
                    resident_nv12,
                });
            }
            _ => log::error!("GPU compositor failed to initialise; compositing on the CPU"),
        }
    }

    /// The desktop's hardware decoder can publish NV12 on the monitor's device.
    pub fn set_resident_nv12(&mut self, enabled: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if let Some(gpu) = &mut self.gpu {
            gpu.resident_nv12 = Some(enabled);
        } else if let Some(build) = &mut self.gpu_build {
            build.resident_nv12 = Some(enabled);
        }
    }

    /// The adapter the compositor runs on, or is being built for.
    pub(crate) fn gpu_adapter(&self) -> Option<eframe::wgpu::AdapterInfo> {
        let ready = self.gpu.as_ref().map(|g| (&g.render_state, &g.broken));
        let (rs, broken) = ready.or_else(|| self.gpu_build.as_ref().map(|b| (&b.render_state, &b.broken)))?;
        (!broken.load(std::sync::atomic::Ordering::Relaxed)).then(|| rs.adapter.get_info())
    }

    /// Drop the GPU compositor after a GPU error; the monitors composite on the CPU from then on.
    fn disable_gpu(&mut self, why: &str) {
        log::error!("GPU compositor disabled: {why}");
        self.frames.set_raw_16bit(false);
        if let Some(g) = self.gpu.take()
            && let Some(id) = g.texture
        {
            g.render_state.renderer.write().free_texture(&id);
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
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use eframe::egui_wgpu::{RendererOptions, WgpuSetup};
    use egui_kittest::wgpu::{create_render_state, default_wgpu_setup};

    use crate::FilmcraftApp;
    use crate::panels::monitor::Which;
    use crate::panels::monitor_view;

    /// A device to build on, or `None` on a machine without any graphics adapter.
    fn render_state() -> Option<eframe::egui_wgpu::RenderState> {
        let WgpuSetup::CreateNew(setup) = default_wgpu_setup() else { return None };
        let instance = eframe::wgpu::Instance::new(setup.instance_descriptor);
        let adapters = pollster::block_on(instance.enumerate_adapters(eframe::wgpu::Backends::all()));
        (!adapters.is_empty()).then(|| create_render_state(default_wgpu_setup(), RendererOptions::PREDICTABLE))
    }

    fn poll_until_built(app: &mut FilmcraftApp) {
        let end = Instant::now() + Duration::from_secs(120);
        while app.gpu_build.is_some() && Instant::now() < end {
            app.poll_gpu_build();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.gpu_build.is_none(), "the build ended");
    }

    /// The window must not wait for the compositor's shaders: the app runs without it while it is being built, says
    /// which adapter it is for, and takes it over, with the decoder's flag set in between, when it is done.
    #[test]
    fn the_app_runs_while_the_compositor_is_built_and_then_takes_it() {
        let Some(rs) = render_state() else { return };
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let (go, wait) = channel::<()>();
        app.start_gpu_build(rs, &ctx, move |device, queue| {
            wait.recv().unwrap();
            filmcraft_gpu::GpuCompositor::new(device, queue)
        });
        app.poll_gpu_build();
        assert!(app.gpu.is_none() && app.gpu_build.is_some(), "still building");
        assert!(app.gpu_adapter().is_some(), "not reported as a machine without a GPU");
        app.set_resident_nv12(Arc::new(AtomicBool::new(true)));
        go.send(()).unwrap();
        poll_until_built(&mut app);
        assert!(app.gpu.as_ref().is_some_and(|g| g.resident_nv12.is_some()));
    }

    /// The Program monitor keeps the picture the CPU drew until the compositor has one, instead of going blank.
    #[test]
    fn the_program_monitor_keeps_its_picture_while_the_gpu_takes_over() {
        let Some(rs) = render_state() else { return };
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            FilmcraftApp::new(session, &cc.egui_ctx)
        });
        let end = Instant::now() + Duration::from_secs(120);
        while h.state().program_picture().is_none() {
            assert!(Instant::now() < end, "the CPU draws the first picture");
            h.step();
        }
        let ctx = h.ctx.clone();
        h.state_mut().start_gpu_build(rs, &ctx, filmcraft_gpu::GpuCompositor::new);
        let gpu_controls = |app: &FilmcraftApp| monitor_view::meant_for_gpu_compositor(app, Which::Program, &app.ui.program);
        assert!(gpu_controls(h.state()), "a wider resolution menu later would shrink the picture");
        while h.state().gpu.as_ref().is_none_or(|g| g.last_key.is_none()) {
            assert!(Instant::now() < end, "the GPU takes over");
            h.step();
            assert!(h.state().program_picture().is_some(), "the monitor went blank");
            assert!(gpu_controls(h.state()));
        }
    }

    /// A device lost while the compositor is being built ends the build too: the app neither waits for it nor panics.
    #[test]
    fn a_device_lost_during_the_build_ends_it() {
        let Some(rs) = render_state() else { return };
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        app.start_gpu_build(rs, &ctx, |device, queue| {
            device.destroy();
            filmcraft_gpu::GpuCompositor::new(device, queue)
        });
        poll_until_built(&mut app);
        assert!(app.gpu.is_none() && app.gpu_adapter().is_none(), "the CPU compositor stays in charge");
    }

    /// A device error ends the wait for the compositor at once, and the monitor's controls name what the CPU draws.
    #[test]
    fn a_device_error_during_the_build_does_not_wait_for_it() {
        let Some(rs) = render_state() else { return };
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let (_building, wait) = channel::<()>();
        app.start_gpu_build(rs, &ctx, move |device, queue| {
            let _ = wait.recv();
            filmcraft_gpu::GpuCompositor::new(device, queue)
        });
        let gpu_controls = |app: &FilmcraftApp| monitor_view::meant_for_gpu_compositor(app, Which::Program, &app.ui.program);
        assert!(gpu_controls(&app));
        app.gpu_build.as_ref().unwrap().broken.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!gpu_controls(&app), "the controls still name the GPU's resolution");
        app.poll_gpu_build();
        assert!(app.gpu_build.is_none(), "still waiting for a compositor that can't be used");
    }

    /// A build that panics leaves the CPU compositor in charge.
    #[test]
    fn a_failed_build_leaves_the_cpu_compositor() {
        let Some(rs) = render_state() else { return };
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        app.start_gpu_build(rs, &ctx, |_, _| panic!("no pipelines"));
        poll_until_built(&mut app);
        assert!(app.gpu.is_none() && app.gpu_adapter().is_none());
    }
}
