//! FilmCraft's host for third-party audio effect plug-ins: VST3, CLAP, LV2 and, on macOS, Audio
//! Units (`docs/audio-plugins.md`, ADR 0003).
//!
//! It implements [`filmcraft_render::plugins::PluginHost`]; the apps call [`register`] once at
//! start-up, and from then on the renderer runs plug-in effects in playback and export and the
//! engine's `plugins.scan` finds them.
//!
//! Plug-ins run in FilmCraft's process: a plug-in that crashes takes FilmCraft with it. Only
//! effects are listed (instruments are skipped). On Linux with an X11 display the CLAP, VST3 and
//! LV2 plug-ins' own editor windows open ([`filmcraft_render::plugins::PluginHost::open_editor`]),
//! each on an instance apart from the ones that process; everywhere else Effect Controls shows
//! their parameters.
//!
//! `unsafe` is denied crate-wide and allowed only in the FFI modules (`vst3`, `clap`, `lv2::ffi`, `au`),
//! each block with a `// SAFETY:` comment; the public API is safe. On `wasm32` the crate
//! has nothing to host and [`register`] does nothing.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use filmcraft_project::plugin::{PluginDescriptor, PluginFormat};
    #[cfg(target_os = "linux")]
    use filmcraft_render::plugins::{EditorEvents, EditorWindow};
    use filmcraft_render::plugins::{PluginHost, PluginInstance, ScanReport, ScanWatch};

    /// A scan nobody watches.
    struct Unwatched;

    impl ScanWatch for Unwatched {
        fn reading(&mut self, _: &Path) -> Option<String> {
            None
        }
        fn read(&mut self) {}
    }

    /// The host [`register`] installs.
    pub struct Host;

    /// Why a plug-in the local scan does not know is not started.
    const NOT_SCANNED: &str = "not in your scanned plug-ins: add its folder and rescan to use it";

    /// Scans one bundle, catching a panic in our own code (a plug-in that crashes is not caught).
    /// The effects of one bundle, and why each one it holds but cannot run was left out.
    fn scan_one(format: PluginFormat, path: &Path) -> Result<(Vec<PluginDescriptor>, Vec<String>), String> {
        let run = || match format {
            PluginFormat::Vst3 => crate::vst3::scan(path).map(|found| (found, Vec::new())),
            PluginFormat::Clap => crate::clap::scan(path),
            PluginFormat::Lv2 => crate::lv2::scan(path),
            // Audio Units are found through the component registry (see `Host::scan`)
            PluginFormat::AudioUnit => Ok((Vec::new(), Vec::new())),
        };
        std::panic::catch_unwind(run).unwrap_or_else(|_| Err("the scan failed".into()))
    }

    /// The scan's entry for `plugin`, when it may be run. Native code is loaded only from what the
    /// local scan found (the user's plug-in folders): the caller's descriptor may come from a
    /// project file, whose path is a reference, not authority to load a library from it.
    fn trusted(plugin: &PluginDescriptor) -> Result<PluginDescriptor, String> {
        let Some(local) = filmcraft_project::plugin::scanned_descriptor(&plugin.effect_id()) else {
            return Err(NOT_SCANNED.into());
        };
        // the caller's parameter indexes are those of the entry it resolved: a rescan that
        // replaced it in between must not start a plug-in with another layout
        if local != *plugin {
            return Err(filmcraft_render::plugins::LIST_CHANGED.into());
        }
        // a library still loaded from an earlier scan must not make an uninstalled plug-in look present
        if local.format != PluginFormat::AudioUnit && !Path::new(&local.path).exists() {
            return Err(format!("not found at {}", local.path));
        }
        Ok(local)
    }

    impl PluginHost for Host {
        fn formats(&self) -> Vec<PluginFormat> {
            let mut formats = vec![PluginFormat::Vst3, PluginFormat::Clap, PluginFormat::Lv2];
            if cfg!(target_os = "macos") {
                formats.push(PluginFormat::AudioUnit);
            }
            formats
        }

        fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)> {
            self.formats().into_iter().flat_map(|f| crate::folders::defaults(f).into_iter().map(move |p| (f, p))).collect()
        }

        fn scan(&self, folders: &[(PluginFormat, PathBuf)]) -> ScanReport {
            self.scan_watched(folders, &mut Unwatched)
        }

        fn scan_watched(&self, folders: &[(PluginFormat, PathBuf)], watch: &mut dyn ScanWatch) -> ScanReport {
            let mut report = ScanReport { folders: folders.to_vec(), ..ScanReport::default() };
            // by format too: one library may be both a `.clap` and a `.vst3` (links to one file)
            let mut seen: Vec<(PluginFormat, PathBuf)> = Vec::new();
            for (format, folder) in folders {
                if *format == PluginFormat::AudioUnit {
                    continue;
                }
                let (bundles, unreadable) = crate::folders::find(*format, folder);
                for (dir, why) in unreadable {
                    log::warn!("audio plug-in scan: {}: {why}", dir.display());
                    report.failures.push((dir, why));
                }
                for bundle in bundles {
                    if seen.iter().any(|(f, b)| f == format && *b == bundle) {
                        continue;
                    }
                    seen.push((*format, bundle.clone()));
                    if let Some(why) = watch.reading(&bundle) {
                        log::warn!("audio plug-in scan: {}: {why}", bundle.display());
                        report.failures.push((bundle, why));
                        continue;
                    }
                    let read = scan_one(*format, &bundle);
                    watch.read();
                    match read {
                        Ok((found, refused)) => {
                            report.plugins.extend(found);
                            for why in refused {
                                log::warn!("audio plug-in scan: {}: {why}", bundle.display());
                                report.failures.push((bundle.clone(), why));
                            }
                        }
                        Err(why) => {
                            log::warn!("audio plug-in scan: {}: {why}", bundle.display());
                            report.failures.push((bundle, why));
                        }
                    }
                }
            }
            #[cfg(target_os = "macos")]
            if folders.iter().any(|(f, _)| *f == PluginFormat::AudioUnit) {
                // the system knows every registered unit, wherever its bundle is
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::au::scan(watch))) {
                    Ok((found, failed)) => {
                        report.plugins.extend(found);
                        for (uid, why) in failed {
                            log::warn!("audio plug-in scan: Audio Unit {uid}: {why}");
                            report.failures.push((PathBuf::from(format!("Audio Unit {uid}")), why));
                        }
                    }
                    Err(_) => report.failures.push((PathBuf::from("Audio Units"), "the scan failed".into())),
                }
            }
            report
        }

        fn instantiate(
            &self,
            plugin: &PluginDescriptor,
            sample_rate: f32,
            channels: usize,
            max_block: usize,
            offline: bool,
        ) -> Result<Box<dyn PluginInstance>, String> {
            if !(sample_rate.is_finite() && sample_rate > 0.0) || channels == 0 || max_block == 0 {
                return Err("bad processing set-up".into());
            }
            let local = trusted(plugin)?;
            let plugin = &local;
            let run = || match plugin.format {
                PluginFormat::Vst3 => crate::vst3::instantiate(plugin, sample_rate, channels, max_block, offline),
                PluginFormat::Clap => crate::clap::instantiate(plugin, sample_rate, channels, max_block, offline),
                PluginFormat::Lv2 => crate::lv2::instantiate(plugin, sample_rate, channels, max_block, offline),
                #[cfg(target_os = "macos")]
                PluginFormat::AudioUnit => crate::au::instantiate(plugin, sample_rate, channels, max_block, offline),
                #[cfg(not(target_os = "macos"))]
                PluginFormat::AudioUnit => Err("Audio Units are hosted on macOS only".into()),
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("starting the plug-in failed".into()))
        }

        #[cfg(target_os = "linux")]
        fn has_editor(&self, plugin: &PluginDescriptor) -> bool {
            // asked every frame: each plug-in is looked at once per scan
            static SEEN: std::sync::Mutex<Vec<(String, u64, bool)>> = std::sync::Mutex::new(Vec::new());
            if !crate::clap::x11::available() {
                return false;
            }
            let (id, generation) = (plugin.effect_id(), filmcraft_project::plugin::generation());
            let seen = |list: &[(String, u64, bool)]| list.iter().find(|s| s.0 == id && s.1 == generation).map(|s| s.2);
            if let Some(has) = seen(&SEEN.lock().unwrap_or_else(|e| e.into_inner())) {
                return has;
            }
            let has = trusted(plugin).is_ok_and(|d| {
                let probe = || match d.format {
                    PluginFormat::Clap => crate::clap::editor::probe(&d),
                    PluginFormat::Vst3 => crate::vst3::editor::probe(&d),
                    PluginFormat::Lv2 => crate::lv2::has_editor(&d),
                    PluginFormat::AudioUnit => false,
                };
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe)).unwrap_or(false)
            });
            let mut list = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|s| s.1 == generation);
            list.push((id, generation, has));
            has
        }

        #[cfg(target_os = "linux")]
        fn open_editor(&self, plugin: &PluginDescriptor, title: &str, values: &[f64], events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
            let d = trusted(plugin)?;
            if !crate::clap::x11::available() {
                return Err("no X11 display".into());
            }
            let run = || match d.format {
                PluginFormat::Clap => crate::clap::editor::open(&d, title, values, events),
                PluginFormat::Vst3 => crate::vst3::editor::open(&d, title, values, events),
                PluginFormat::Lv2 => crate::lv2::open_editor(&d, title, values, events),
                PluginFormat::AudioUnit => Err("this plug-in has no editor here".into()),
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("opening the editor failed".into()))
        }

        fn executable_identity(&self, plugin: &PluginDescriptor) -> Option<(String, u64, u128)> {
            match plugin.format {
                PluginFormat::Vst3 => crate::vst3::executable_identity(Path::new(&plugin.path)),
                PluginFormat::Clap => crate::clap::executable_identity(Path::new(&plugin.path)),
                PluginFormat::Lv2 => crate::lv2::executable_identity(plugin),
                PluginFormat::AudioUnit => None,
            }
        }
    }

    /// Keeps editor windows off the screen (`false`), for tests.
    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub fn set_editor_windows_shown(shown: bool) {
        crate::clap::x11::set_shown(shown);
    }

    /// Installs the host into the renderer (call once at start-up).
    pub fn register() {
        filmcraft_render::plugins::install(Arc::new(Host));
    }
}

#[cfg(target_os = "linux")]
pub use native::set_editor_windows_shown;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{Host, register};

/// Nothing to host on the web.
#[cfg(target_arch = "wasm32")]
pub fn register() {}

/// Fills channel `i` of a plug-in's `width`-channel main input from the clip's `channels`. A mono
/// plug-in hears the average of a stereo pair, so neither side is lost.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn feed(dst: &mut [f32], channels: &[&mut [f32]], i: usize, width: usize) {
    match channels {
        [] => dst.fill(0.0),
        [l, r, ..] if width == 1 => {
            for ((d, l), r) in dst.iter_mut().zip(l.iter()).zip(r.iter()) {
                *d = 0.5 * (l + r);
            }
        }
        all => {
            for (d, s) in dst.iter_mut().zip(all[i.min(all.len() - 1)].iter()) {
                *d = *s;
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod au;
#[cfg(not(target_arch = "wasm32"))]
mod bundle;
#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
mod clap;
#[cfg(target_os = "linux")]
mod editor;
#[cfg(not(target_arch = "wasm32"))]
mod folders;
#[cfg(not(target_arch = "wasm32"))]
mod lv2;
#[cfg(not(target_arch = "wasm32"))]
mod ui_thread;
#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
mod vst3;
