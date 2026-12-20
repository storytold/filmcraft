//! Adapt one shared renderer lane to FilmCraft's preview and export callbacks.
use eframe::wgpu;
use filmcraft::link::{Client, Lane, Result, Times, Transfers, WorkerPass};
use std::time::Duration;

struct Shared(craft_gpu_link::Client);

pub(super) fn wrap(client: craft_gpu_link::Client) -> Client {
    Box::new(Shared(client))
}

fn counters(t: craft_gpu_link::Transfers) -> Transfers {
    Transfers {
        ipc_image_bytes: t.ipc_image_bytes,
        host_upload_bytes: t.host_upload_bytes,
        renderer_readback_bytes: t.renderer_readback_bytes,
        renderer_upload_bytes: t.renderer_upload_bytes,
        renderer_gpu_frames: t.renderer_gpu_frames,
        renderer_cpu_frames: t.renderer_cpu_frames,
        frame_cache_hits: t.frame_cache_hits,
    }
}

impl Lane for Shared {
    fn receives_frames(&self) -> bool {
        self.0.receives_frames()
    }

    fn transfers(&self) -> Transfers {
        counters(self.0.transfers())
    }

    fn last_transfers(&self) -> Transfers {
        counters(self.0.last_transfers())
    }

    fn on_preview_ready(&mut self, notify: Box<dyn Fn() + Send + Sync>) {
        self.0.on_preview_ready(notify);
    }

    fn cancel_preview(&mut self) {
        self.0.cancel_preview();
    }

    fn begin(&mut self, tick: i64, revision: u64, write: &mut dyn FnMut(&wgpu::Buffer) -> Option<(u32, u32)>) -> Result<(u32, u32)> {
        self.0.begin(tick, revision, write)
    }

    fn begin_preview_on_worker(&mut self, tick: i64, revision: u64, size: (u32, u32), write: WorkerPass, finish: WorkerPass) -> Result<()> {
        self.0.begin_preview_on_worker(tick, revision, size, write, finish)
    }

    fn poll_timed(&mut self, read: &mut dyn FnMut(&wgpu::Buffer), ready: &mut dyn FnMut(Times)) -> Result<bool> {
        self.0.poll_timed(read, ready)
    }

    fn begin_foreground_export(&mut self, tick: i64, revision: u64, size: (u32, u32)) -> Result<()> {
        self.0.begin_foreground_export(tick, revision, size)
    }

    fn finish_cancellable(&mut self, cancelled: &dyn Fn() -> bool, read: Box<dyn FnOnce(&wgpu::Buffer) + '_>) -> Result<(Duration, Duration)> {
        self.0.finish_cancellable(cancelled, read)
    }
}
