//! FilmCraft's host for third-party audio effect plug-ins: VST3, CLAP and LV2
//! (`docs/audio-plugins.md`, ADR 0003). Audio Units (macOS) are not hosted yet.
//!
//! It implements [`filmcraft_render::plugins::PluginHost`]; the apps call [`register`] once at
//! start-up, and from then on the renderer runs plug-in effects in playback and export and the
//! engine's `plugins.scan` finds them.
//!
//! Plug-ins run in FilmCraft's process: a plug-in that crashes takes FilmCraft with it. Only
//! effects are listed (instruments are skipped), and only their processing runs: their own editor
//! windows are not opened; Effect Controls shows their parameters.
//!
//! `unsafe` is denied crate-wide and allowed only in the FFI modules (`vst3`, `clap`, `lv2::ffi`),
//! each block with a `// SAFETY:` comment; the public API is safe. On `wasm32` the crate
//! has nothing to host and [`register`] does nothing.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use filmcraft_project::plugin::{PluginDescriptor, PluginFormat};
    use filmcraft_render::plugins::{PluginHost, PluginInstance, ScanReport};

    /// The host [`register`] installs.
    pub struct Host;

    /// Scans one bundle, catching a panic in our own code (a plug-in that crashes is not caught).
    fn scan_one(format: PluginFormat, path: &Path) -> Result<Vec<PluginDescriptor>, String> {
        let run = || match format {
            PluginFormat::Vst3 => crate::vst3::scan(path),
            PluginFormat::Clap => crate::clap::scan(path),
            PluginFormat::Lv2 => crate::lv2::scan(path),
            PluginFormat::AudioUnit => Ok(Vec::new()),
        };
        std::panic::catch_unwind(run).unwrap_or_else(|_| Err("the scan failed".into()))
    }

    impl PluginHost for Host {
        fn formats(&self) -> Vec<PluginFormat> {
            vec![PluginFormat::Vst3, PluginFormat::Clap, PluginFormat::Lv2]
        }

        fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)> {
            self.formats().into_iter().flat_map(|f| crate::folders::defaults(f).into_iter().map(move |p| (f, p))).collect()
        }

        fn scan(&self, folders: &[(PluginFormat, PathBuf)]) -> ScanReport {
            let mut report = ScanReport { folders: folders.to_vec(), ..ScanReport::default() };
            let mut seen: Vec<PathBuf> = Vec::new();
            for (format, folder) in folders {
                for bundle in crate::folders::find(*format, folder) {
                    if seen.contains(&bundle) {
                        continue;
                    }
                    seen.push(bundle.clone());
                    match scan_one(*format, &bundle) {
                        Ok(found) => report.plugins.extend(found),
                        Err(why) => {
                            log::warn!("audio plug-in scan: {}: {why}", bundle.display());
                            report.failures.push((bundle, why));
                        }
                    }
                }
            }
            report
        }

        fn instantiate(&self, plugin: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize) -> Result<Box<dyn PluginInstance>, String> {
            if !(sample_rate.is_finite() && sample_rate > 0.0) || channels == 0 || max_block == 0 {
                return Err("bad processing set-up".into());
            }
            // a library still loaded from an earlier scan must not make an uninstalled plug-in look present
            if plugin.format != PluginFormat::AudioUnit && !Path::new(&plugin.path).exists() {
                return Err(format!("not found at {}", plugin.path));
            }
            let run = || match plugin.format {
                PluginFormat::Vst3 => crate::vst3::instantiate(plugin, sample_rate, channels, max_block),
                PluginFormat::Clap => crate::clap::instantiate(plugin, sample_rate, channels, max_block),
                PluginFormat::Lv2 => crate::lv2::instantiate(plugin, sample_rate, channels, max_block),
                PluginFormat::AudioUnit => Err("Audio Units are not hosted yet".into()),
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("starting the plug-in failed".into()))
        }
    }

    /// Installs the host into the renderer (call once at start-up).
    pub fn register() {
        filmcraft_render::plugins::install(Arc::new(Host));
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{Host, register};

/// Nothing to host on the web.
#[cfg(target_arch = "wasm32")]
pub fn register() {}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
mod clap;
#[cfg(not(target_arch = "wasm32"))]
mod folders;
#[cfg(not(target_arch = "wasm32"))]
mod lv2;
#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
mod vst3;
