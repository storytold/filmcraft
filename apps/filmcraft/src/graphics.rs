//! User-facing descriptions of graphics startup failures.

use craft::gpu::startup::{LADDER, Mode};
use std::path::Path;

/// The English name of a graphics mode, translated by the notice.
pub fn label(mode: Mode) -> String {
    match mode {
        Mode::Default => "default graphics",
        Mode::Dx12 => "DirectX 12 only",
        #[cfg(all(windows, not(target_arch = "x86")))]
        Mode::OpenGl => "OpenGL",
        Mode::LowPower => "integrated GPU",
        Mode::Software => "software rendering",
    }
    .to_string()
}

/// Describes the failed modes and how to select another one.
pub fn failure_message(error: &str, failed: &[(Mode, String)], log: Option<&Path>) -> String {
    failure_message_for(error, failed, log, LADDER)
}

fn failure_message_for(error: &str, failed: &[(Mode, String)], log: Option<&Path>, ladder: &[Mode]) -> String {
    let shorten = |text: &str| -> String {
        let text = text.trim();
        match text.char_indices().nth(400) {
            Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(text)),
            None => text.to_string(),
        }
    };
    let mut msg = format!("FilmCraft could not start its window: {}\n", shorten(error));
    if !failed.is_empty() {
        msg.push_str("\nGraphics modes tried:\n");
        for (mode, err) in failed {
            msg.push_str(&format!("• {} (--graphics {}): {}\n", label(*mode), mode.name(), shorten(err)));
        }
    }
    msg.push_str("\nUpdating the graphics driver usually fixes this.");
    if ladder.len() > 1 {
        let names: Vec<String> = ladder.iter().map(|m| format!("--graphics {}", m.name())).collect();
        msg.push_str(&format!(" To choose a graphics mode yourself, start FilmCraft with {}.", names.join(", ")));
    }
    msg.push_str(&format!("\n\nFilmCraft {} ({} {})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    if let Some(log) = log {
        msg.push_str(&format!("\nDetails are in {}", log.display()));
    }
    msg
}

/// Keep the selected adapter and graphics mode. If sharing is unavailable,
/// leave ordinary window creation and its driver fallback ladder intact.
#[cfg(any(windows, all(target_os = "linux", target_pointer_width = "64")))]
pub fn enable_video_vulkan(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};

    if std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_some() {
        return;
    }
    #[cfg(windows)]
    if std::env::var("FILMCRAFT_MF_DX12").as_deref() == Ok("1") && std::env::var_os("FILMCRAFT_MF_VULKAN").is_none() {
        return;
    }
    let setup = &options.wgpu_options.wgpu_setup;
    let WgpuSetup::CreateNew(create) = setup else { return };
    if !create.instance_descriptor.backends.contains(wgpu::Backends::VULKAN) {
        return;
    }
    let instance = pollster::block_on(setup.new_instance());
    let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    if let Ok(name) = std::env::var("WGPU_ADAPTER_NAME") {
        let name = name.trim().to_lowercase();
        adapters.retain(|a| a.get_info().name.to_lowercase().contains(&name));
    }
    let Ok(adapter) = filmcraft_gpu::adapter::pick(&adapters, None, create.power_preference) else { return };
    if filmcraft_ui_egui::gpu_compositor_unsupported(&adapter).is_some() {
        return;
    }
    #[cfg(windows)]
    {
        let info = adapter.get_info();
        if info.vendor == 0x8086 && info.device_type == wgpu::DeviceType::IntegratedGpu && filmcraft_gpu::adapter::intel_gen9_to_gen11(info.device) {
            return;
        }
    }
    let desc = (create.device_descriptor)(&adapter);
    #[cfg(windows)]
    let pair = filmcraft_platform::media_foundation::open_video_device(&adapter, &desc);
    #[cfg(target_os = "linux")]
    let pair = open_nvdec_device(&adapter, &desc);
    if let Some((device, queue)) = pair {
        options.wgpu_options.wgpu_setup = WgpuSetupExisting { instance, adapter, device, queue }.into();
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn open_nvdec_device(adapter: &eframe::wgpu::Adapter, desc: &eframe::wgpu::DeviceDescriptor<'_>) -> Option<(eframe::wgpu::Device, eframe::wgpu::Queue)> {
    if adapter.get_info().vendor != 0x10de || !filmcraft_gpu::adapter::video_interop_enabled("FILMCRAFT_NVDEC_VULKAN") {
        return None;
    }
    match filmcraft_platform::nvdec::vulkan::open_device(adapter, desc) {
        Ok(pair) => pair,
        Err(err) => {
            log::warn!("NVDEC Vulkan device unavailable: {err}");
            None
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
pub(super) type LinkedPreview = Result<(Vec<crate::link::Client>, std::path::PathBuf), String>;

#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
pub use filmcraft_platform::gpu_budget::Adapter as LinkAdapter;

/// Linked and standalone windows request the same video sharing extensions.
#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
fn open_link_device(adapter: &eframe::wgpu::Adapter, desc: &eframe::wgpu::DeviceDescriptor<'_>) -> Result<(eframe::wgpu::Device, eframe::wgpu::Queue), String> {
    #[cfg(windows)]
    if filmcraft_platform::media_foundation::vulkan_video_enabled(adapter) {
        match filmcraft_platform::media_foundation::open_vulkan(adapter, desc) {
            Ok(pair) => return Ok(pair),
            Err(reason) => log::warn!("Vulkan video import unavailable: {reason}"),
        }
    }
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    if let Some(pair) = open_nvdec_device(adapter, desc) {
        return Ok(pair);
    }
    pollster::block_on(adapter.request_device(desc)).map_err(|e| e.to_string())
}

/// Use only explicitly supplied local paths. Never start a program named by a project.
#[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
pub fn linked_preview(options: &mut eframe::NativeOptions, mode: Mode, requested: Option<&Path>) -> Option<LinkedPreview> {
    use crate::link::{Host, Operation};
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};
    let project = requested.map(Path::to_path_buf).or_else(|| std::env::var_os("FILMCRAFT_LINK_PROJECT").map(Into::into))?;
    Some((|| {
        if mode != Mode::Default || std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_some() {
            return Err("GPU preview unavailable in this graphics mode".into());
        }
        let setup = &options.wgpu_options.wgpu_setup;
        let WgpuSetup::CreateNew(create) = setup else { return Err("custom device already in use".into()) };
        let backends = create.instance_descriptor.backends & wgpu::Instance::enabled_backend_features() & (wgpu::Backends::VULKAN | wgpu::Backends::METAL);
        if backends.is_empty() {
            return Err("Linked preview requires Vulkan or Metal".into());
        }
        let instance = pollster::block_on(setup.new_instance());
        let mut adapters = pollster::block_on(instance.enumerate_adapters(backends));
        if let Ok(name) = std::env::var("WGPU_ADAPTER_NAME") {
            let name = name.trim().to_lowercase();
            adapters.retain(|a| a.get_info().name.to_lowercase().contains(&name));
        }
        let adapter = filmcraft_gpu::adapter::pick(&adapters, None, create.power_preference)?;
        // Opening a link on software would leave the Program monitor without
        // a GPU compositor and silently omit the requested foreground.
        if let Some(reason) = filmcraft_ui_egui::gpu_compositor_unsupported(&adapter) {
            return Err(format!("Linked preview unavailable: {reason}"));
        }
        #[cfg(windows)]
        let (selected, luid) = {
            let info = adapter.get_info();
            let integrated = info.device_type == wgpu::DeviceType::IntegratedGpu;
            if info.vendor == 0x8086 && integrated && filmcraft_gpu::adapter::intel_gen9_to_gen11(info.device) {
                return Err("unsupported legacy Intel Vulkan driver".into());
            }
            let luid = filmcraft_platform::amf::vulkan_luid(&adapter);
            (LinkAdapter::new(luid, integrated), luid)
        };
        #[cfg(not(windows))]
        let selected = crate::link::composition_budget(&adapter);
        let desc = (create.device_descriptor)(&adapter);
        let connect = *super::CONNECT.get().ok_or("no linked composition renderer registered")?;
        // A CLI composition always uses the built-in renderer. A separate
        // parameter worker requires explicit host environment configuration.
        let worker = if requested.is_none() { std::env::var_os("FILMCRAFT_LINK_WORKER").map(Into::into) } else { None };
        let (device, queue) = open_link_device(&adapter, &desc)?;
        let host = Host { device: device.clone(), queue: queue.clone(), adapter: adapter.clone(), budget: selected, worker, connect };
        let clients = host.open(&project, Operation::Preview, None, &|| false).map_err(crate::link::OpenError::message)?;
        #[cfg(windows)]
        if let Some(luid) = luid {
            filmcraft_platform::media_foundation::select_video_adapter(luid)?;
        }
        if filmcraft_export::linked_composition_required() {
            super::linked_export::install(host, project.clone());
        }
        options.wgpu_options.wgpu_setup = WgpuSetupExisting { instance, adapter, device, queue }.into();
        Ok((clients, project))
    })())
}

#[cfg(test)]
mod tests;
