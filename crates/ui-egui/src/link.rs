//! FilmCraft's view of a linked composition. The desktop host supplies the
//! implementation, including the renderer, transport and GPU allocations.
use eframe::wgpu;
use std::time::{Duration, Instant};

/// Only a temporary handoff refusal can be retried after export. Invalid
/// projects, device failures and cancellation must not start a retry loop.
#[derive(Debug)]
pub enum OpenError {
    Busy(String),
    Failed(String),
}

impl From<String> for OpenError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

impl OpenError {
    pub fn message(self) -> String {
        match self {
            Self::Busy(s) | Self::Failed(s) => s,
        }
    }
}

pub type Client = Box<dyn Lane>;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
/// Request sent, renderer replied, GPU work submitted.
pub type Times = (Instant, Instant, Instant);
pub type WorkerPass = Box<dyn FnOnce(&wgpu::Buffer) -> bool + Send>;

/// Image traffic observed by this lane, excluding control messages and timestamps.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfers {
    pub ipc_image_bytes: u64,
    pub host_upload_bytes: u64,
    pub renderer_readback_bytes: u64,
    pub renderer_upload_bytes: u64,
    pub renderer_gpu_frames: u64,
    pub renderer_cpu_frames: u64,
    pub frame_cache_hits: u64,
}

impl Transfers {
    pub(crate) fn add(&mut self, other: Self) {
        self.ipc_image_bytes += other.ipc_image_bytes;
        self.host_upload_bytes += other.host_upload_bytes;
        self.renderer_readback_bytes += other.renderer_readback_bytes;
        self.renderer_upload_bytes += other.renderer_upload_bytes;
        self.renderer_gpu_frames += other.renderer_gpu_frames;
        self.renderer_cpu_frames += other.renderer_cpu_frames;
        self.frame_cache_hits += other.frame_cache_hits;
    }
}

/// One outstanding picture per lane. All access to the borrowed buffers must
/// be submitted on the shared queue before the corresponding callback returns.
/// Completion means the producer has submitted its commands.
pub trait Lane: Send {
    fn receives_frames(&self) -> bool;
    fn transfers(&self) -> Transfers;
    fn last_transfers(&self) -> Transfers;

    fn on_preview_ready(&mut self, notify: Box<dyn Fn() + Send + Sync>);
    /// Discard the result but keep polling until the lane is free again.
    fn cancel_preview(&mut self);
    /// Publish a video input and return the active image size.
    fn begin(&mut self, tick: i64, revision: u64, write: &mut dyn FnMut(&wgpu::Buffer) -> Option<(u32, u32)>) -> Result<(u32, u32)>;
    /// Queue the host input and display passes around the composition render.
    fn begin_preview_on_worker(&mut self, tick: i64, revision: u64, size: (u32, u32), write: WorkerPass, finish: WorkerPass) -> Result<()>;
    /// A discarded request can complete without invoking either callback.
    fn poll_timed(&mut self, read: &mut dyn FnMut(&wgpu::Buffer), ready: &mut dyn FnMut(Times)) -> Result<bool>;

    /// Request the full-size foreground for blending by FilmCraft.
    fn begin_foreground_export(&mut self, tick: i64, revision: u64, size: (u32, u32)) -> Result<()>;
    fn finish_cancellable(&mut self, cancelled: &dyn Fn() -> bool, read: Box<dyn FnOnce(&wgpu::Buffer) + '_>) -> Result<(Duration, Duration)>;
}
