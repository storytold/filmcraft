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

/// Use an interop-capable Vulkan device when the Linux NVDEC preview is enabled.
/// Preserve the normal graphics setup if the selected adapter cannot share frames.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn enable_nvdec_vulkan(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::{WgpuSetup, wgpu};

    if std::env::var_os("FILMCRAFT_NVDEC_VULKAN").as_deref() != Some(std::ffi::OsStr::new("1")) || std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_some() {
        return;
    }
    let setup = &options.wgpu_options.wgpu_setup;
    let WgpuSetup::CreateNew(create) = setup else { return };
    if !create.instance_descriptor.backends.contains(wgpu::Backends::VULKAN) {
        return;
    }
    let instance = pollster::block_on(setup.new_instance());
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    for adapter in adapters.into_iter().filter(|a| a.get_info().vendor == 0x10de) {
        let desc = (create.device_descriptor)(&adapter);
        match filmcraft_platform::nvdec::vulkan::open_device(&adapter, &desc) {
            Ok(Some((device, queue))) => {
                options.wgpu_options.wgpu_setup = eframe::egui_wgpu::WgpuSetupExisting { instance, adapter, device, queue }.into();
                return;
            }
            Ok(None) => {}
            Err(err) => log::warn!("NVDEC Vulkan device unavailable: {err}"),
        }
    }
}

/// Request Win32 external memory for standalone playback. A linked monitor
/// already owns a compatible device, so keep its queue and project intact.
#[cfg(windows)]
pub fn enable_mf_vulkan(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};
    if std::env::var_os("FILMCRAFT_MF_VULKAN").as_deref() != Some(std::ffi::OsStr::new("1")) || std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_some() {
        return;
    }
    let setup = &options.wgpu_options.wgpu_setup;
    let WgpuSetup::CreateNew(create) = setup else { return };
    if !create.instance_descriptor.backends.contains(wgpu::Backends::VULKAN) {
        return;
    }
    let instance = pollster::block_on(setup.new_instance());
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    let Ok(adapter) = filmcraft_gpu::adapter::pick(&adapters, None, create.power_preference) else { return };
    let info = adapter.get_info();
    if info.vendor == 0x8086 && info.device_type == wgpu::DeviceType::IntegratedGpu && filmcraft_gpu::adapter::intel_gen9_to_gen11(info.device) {
        return;
    }
    let desc = (create.device_descriptor)(&adapter);
    match filmcraft_platform::media_foundation::open_vulkan(&adapter, &desc) {
        Ok((device, queue)) => options.wgpu_options.wgpu_setup = WgpuSetupExisting { instance, adapter, device, queue }.into(),
        Err(reason) => log::warn!("Media Foundation Vulkan import unavailable: {reason}"),
    }
}

#[cfg(all(windows, feature = "linked-preview"))]
pub(super) type LinkedPreview = Result<(Vec<craft_gpu_link::Client>, std::path::PathBuf), String>;

/// The host chooses the integration at startup. An external worker can
/// only service the separate parameter-only template.
#[cfg(all(windows, feature = "linked-preview"))]
pub(super) enum LinkSource {
    Renderer(eframe::egui_wgpu::wgpu::Adapter, craft_gpu_link::OpenRenderer),
    Worker(std::path::PathBuf),
}

#[cfg(all(windows, feature = "linked-preview"))]
pub(super) fn linked_worker(source: &LinkSource, project: &Path) -> Result<craft_gpu_link::Source, String> {
    let worker = match source {
        LinkSource::Renderer(adapter, open) => {
            if !project.is_absolute() || !project.is_file() {
                return Err("invalid absolute composition path".into());
            }
            return Ok(craft_gpu_link::Source::Resident { adapter: adapter.clone(), open: *open, project: project.into() });
        }
        LinkSource::Worker(path) => path,
    };
    if !worker.is_absolute() || !project.is_absolute() || !worker.is_file() || !project.is_file() {
        return Err("linked preview requires absolute worker and composition paths".into());
    }
    let mut command = std::process::Command::new(worker);
    command
        .arg("--linked-preview-worker")
        .arg(project)
        .env_remove("FILMCRAFT_CONTROL_TOKEN")
        .env_remove("EFFECTCRAFT_CONTROL_TOKEN")
        .env_remove("FILMCRAFT_LINK_TIMING")
        .env_remove("FILMCRAFT_LINK_EXPORT_TIMING");
    Ok(command.into())
}

/// Keep the same physical adapter for initial preview, export and resumed preview.
#[cfg(all(windows, feature = "linked-preview"))]
#[derive(Clone, Copy)]
pub(super) struct LinkAdapter {
    luid: Option<[u8; 8]>,
    integrated: bool,
}

#[cfg(all(windows, feature = "linked-preview"))]
impl LinkAdapter {
    pub(super) fn parallel_foreground_admission(self) -> impl FnOnce(u64) -> Result<(usize, std::sync::Arc<dyn Send + Sync>), String> {
        move |frame| {
            let free = craft::platform::usage::sample().map(|s| s.available.saturating_sub(s.used));
            if parallel_foreground_fits_ram(free, frame) {
                filmcraft_platform::media_foundation::reserve_parallel_foreground_export(self.luid, self.integrated, frame)
            } else {
                self.foreground_admission()(frame, false)
            }
        }
    }

    pub(super) fn foreground_admission(self) -> impl FnOnce(u64, bool) -> Result<(usize, std::sync::Arc<dyn Send + Sync>), String> {
        move |frame, double| filmcraft_platform::media_foundation::reserve_foreground_export(self.luid, self.integrated, frame, double)
    }

    pub(super) fn admission(self) -> impl FnOnce((u64, u64), bool, bool) -> Result<(usize, std::sync::Arc<dyn Send + Sync>), String> {
        move |sizes, export, double| {
            let double = double && (export || std::env::var("FILMCRAFT_LINK_PREVIEW_SLOTS").as_deref() != Ok("1"));
            filmcraft_platform::media_foundation::reserve_link(self.luid, self.integrated, sizes, export, double)
        }
    }
}

// Each headless renderer can retain 1 GiB of media plus working images.
// Leave half the available physical memory for the project, host and other caches.
#[cfg(all(windows, feature = "linked-preview"))]
fn parallel_foreground_fits_ram(free: Option<u64>, frame: u64) -> bool {
    let both = (2_u64 << 30).saturating_add(frame.saturating_mul(4));
    free.is_some_and(|bytes| both <= bytes / 2)
}

/// Use only explicitly supplied local paths. Never start a program named by a project.
#[cfg(all(windows, feature = "linked-preview"))]
pub fn linked_preview(options: &mut eframe::NativeOptions, mode: Mode, requested: Option<&Path>) -> Option<LinkedPreview> {
    use craft_gpu_link::{Client, Host};
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};
    let project = requested.map(Path::to_path_buf).or_else(|| std::env::var_os("FILMCRAFT_LINK_PROJECT").map(Into::into))?;
    Some((|| {
        if mode != Mode::Default || std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_some() {
            return Err("GPU preview unavailable in this graphics mode".into());
        }
        let setup = &options.wgpu_options.wgpu_setup;
        let WgpuSetup::CreateNew(create) = setup else { return Err("custom device already in use".into()) };
        if !create.instance_descriptor.backends.contains(wgpu::Backends::VULKAN) {
            return Err("Vulkan disabled".into());
        }
        let instance = pollster::block_on(setup.new_instance());
        let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        if let Ok(name) = std::env::var("WGPU_ADAPTER_NAME") {
            let name = name.trim().to_lowercase();
            adapters.retain(|a| a.get_info().name.to_lowercase().contains(&name));
        }
        let adapter = filmcraft_gpu::adapter::pick(&adapters, None, create.power_preference)?;
        let info = adapter.get_info();
        if info.vendor == 0x8086 && info.device_type == wgpu::DeviceType::IntegratedGpu && filmcraft_gpu::adapter::intel_gen9_to_gen11(info.device) {
            return Err("unsupported legacy Intel Vulkan driver".into());
        }
        let desc = (create.device_descriptor)(&adapter);
        let worker = match super::RENDERER.get() {
            Some(open) => LinkSource::Renderer(adapter.clone(), *open),
            None => LinkSource::Worker(std::env::var_os("FILMCRAFT_LINK_WORKER").ok_or("missing local worker")?.into()),
        };
        let command = linked_worker(&worker, &project)?;
        // Only the video paths need Win32 memory import.
        let video = ["FILMCRAFT_MF_VULKAN", "FILMCRAFT_NVENC_VULKAN", "FILMCRAFT_AMF_VULKAN"].iter().any(|key| std::env::var(key).as_deref() == Ok("1"));
        let selected = LinkAdapter { luid: filmcraft_platform::amf::vulkan_luid(&adapter), integrated: info.device_type == wgpu::DeviceType::IntegratedGpu };
        let request = || pollster::block_on(adapter.request_device(&desc)).map_err(|e| e.to_string());
        let (device, queue) = if video {
            filmcraft_platform::media_foundation::open_vulkan(&adapter, &desc).or_else(|reason| {
                log::warn!("Vulkan video import unavailable: {reason}");
                request()
            })?
        } else {
            request()?
        };
        let host = Host::new(device.clone(), queue.clone()).with_timing(std::env::var_os("FILMCRAFT_LINK_TIMING").map(Into::into));
        let clients = Client::connect_preview_cancellable(host.clone(), command, || false, selected.admission()).map_err(|e| e.to_string())?;
        if let Some(luid) = selected.luid {
            filmcraft_platform::media_foundation::select_video_adapter(luid)?;
        }
        if filmcraft_export::linked_composition_required() {
            super::linked_export::install(host, selected, worker, project.clone());
        }
        options.wgpu_options.wgpu_setup = WgpuSetupExisting { instance, adapter, device, queue }.into();
        Ok((clients, project))
    })())
}

#[cfg(test)]
mod tests;
