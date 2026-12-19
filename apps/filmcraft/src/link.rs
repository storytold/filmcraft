//! FilmCraft's desktop embedding boundary. The launcher owns the protocol
//! implementation. Only a host registration can supply GPU lanes.
use eframe::wgpu;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::graphics::LinkAdapter;
pub use filmcraft_platform::transfers::record_link_wait;
pub use filmcraft_ui_egui::link::*;

/// Use the same device budget for ordinary timeline composition sources and
/// the optional full-session foreground.
pub fn composition_budget(adapter: &wgpu::Adapter) -> LinkAdapter {
    #[cfg(windows)]
    if adapter.get_info().backend == wgpu::Backend::Vulkan {
        return LinkAdapter::new(filmcraft_platform::amf::vulkan_luid(adapter), adapter.get_info().device_type == wgpu::DeviceType::IntegratedGpu);
    }
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    if adapter.get_info().backend == wgpu::Backend::Vulkan {
        return LinkAdapter::vulkan(adapter);
    }
    let _ = adapter;
    LinkAdapter::unmeasured()
}

/// One RAM sample for a potential additional native composition renderer.
pub fn available_ram() -> Option<u64> {
    craft::platform::usage::sample().map(|s| s.available.saturating_sub(s.used))
}

pub enum Source<'a> {
    Composition { adapter: &'a wgpu::Adapter, project: &'a Path },
    Parameters(std::process::Command),
}

#[derive(Clone, Copy)]
pub enum Operation {
    Preview,
    /// A background reopen after exporting. Startup stays on the immediate path.
    ResumePreview,
    Export {
        double: bool,
    },
    Foreground {
        double: bool,
    },
    ParallelForeground,
}

pub struct Request<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub source: Source<'a>,
    pub operation: Operation,
    /// Exact saved project selected for this export. Preview may follow edits.
    pub expected: Option<Arc<[u8]>>,
    pub budget: LinkAdapter,
    /// Free physical RAM for a second renderer, sampled at admission time.
    pub available_ram: fn() -> Option<u64>,
    pub cancelled: &'a dyn Fn() -> bool,
}

pub type Connect = fn(Request<'_>) -> std::result::Result<Vec<Client>, OpenError>;

pub(crate) struct Host {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub adapter: wgpu::Adapter,
    pub budget: LinkAdapter,
    pub worker: Option<PathBuf>,
    pub connect: Connect,
}

impl Host {
    pub fn open(
        &self,
        project: &Path,
        operation: Operation,
        expected: Option<Arc<[u8]>>,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<Vec<Client>, OpenError> {
        let export = !matches!(operation, Operation::Preview | Operation::ResumePreview);
        if export != expected.is_some() {
            return Err(OpenError::Failed("invalid linked project revision".into()));
        }
        let source = source(&self.adapter, project, self.worker.as_deref(), export)?;
        let clients = (self.connect)(Request {
            device: &self.device,
            queue: &self.queue,
            source,
            operation,
            expected,
            budget: self.budget.clone(),
            available_ram,
            cancelled,
        })?;
        validate_slots(operation, clients.len())?;
        Ok(clients)
    }
}

fn validate_slots(operation: Operation, count: usize) -> std::result::Result<(), String> {
    if matches!(operation, Operation::Preview | Operation::ResumePreview) && !(1..=2).contains(&count) {
        return Err("invalid linked preview slot count".into());
    }
    Ok(())
}

#[test]
fn preview_refuses_empty_or_unusable_lane_sets_before_installation() {
    for mode in [Operation::Preview, Operation::ResumePreview] {
        assert!(validate_slots(mode, 0).is_err());
        assert!(validate_slots(mode, 3).is_err());
        assert!(validate_slots(mode, 1).is_ok() && validate_slots(mode, 2).is_ok());
    }
}

fn source<'a>(adapter: &'a wgpu::Adapter, project: &'a Path, worker: Option<&Path>, export: bool) -> std::result::Result<Source<'a>, String> {
    if !project.is_absolute() || !project.is_file() {
        return Err("invalid absolute composition path".into());
    }
    let Some(worker) = worker else { return Ok(Source::Composition { adapter, project }) };
    if !worker.is_absolute() || !worker.is_file() {
        return Err("linked preview requires an absolute worker path".into());
    }
    let mut command = std::process::Command::new(worker);
    command
        .arg(if export { "--linked-export-worker" } else { "--linked-preview-worker" })
        .arg(project)
        .env_remove("FILMCRAFT_CONTROL_TOKEN")
        .env_remove("EFFECTCRAFT_CONTROL_TOKEN")
        .env_remove("FILMCRAFT_LINK_TIMING")
        .env_remove("FILMCRAFT_LINK_EXPORT_TIMING");
    Ok(Source::Parameters(command))
}
