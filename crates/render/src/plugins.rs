//! Third-party audio plug-ins in the audio effect chain: the seam between the renderer and the
//! host that loads them (`docs/audio-plugins.md`, ADR 0003).
//!
//! The renderer stays free of FFI: `filmcraft-plugin-host` (layer L5) implements [`PluginHost`]
//! and the apps [`install`] it at start-up, as they register hardware decoders. Without a host
//! (the web build, a test that installs none) plug-in effects pass their audio through and say
//! why ([`filmcraft_project::plugin::missing_reason`]).
//!
//! A plug-in instance is an [`AudioEffect`] in the clip's or track's effect chain
//! ([`crate::audio_fx`]), so playback, export and meters run it like the built-in effects: the same
//! block-aligned parameter updates, latency compensation and pre-roll. A fresh chain (after a seek)
//! takes an idle instance of the same plug-in from a small pool and resets it instead of loading
//! the plug-in again.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use filmcraft_audio_dsp::{AudioEffect, ParamSpec};
use filmcraft_project::EffectInstance;
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam};

/// What a scan found.
#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub plugins: Vec<PluginDescriptor>,
    /// Files that looked like plug-ins but could not be read, with the reason.
    pub failures: Vec<(PathBuf, String)>,
    /// The folders that were searched, per format.
    pub folders: Vec<(PluginFormat, PathBuf)>,
}

/// Loads and runs plug-ins (implemented by `filmcraft-plugin-host`).
pub trait PluginHost: Send + Sync {
    /// The formats this build can host on this system.
    fn formats(&self) -> Vec<PluginFormat>;
    /// The system's standard plug-in folders (and the format's environment variables), per format.
    fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)>;
    /// Finds the plug-ins in `folders` (Audio Units come from the system's registry whatever the folders).
    fn scan(&self, folders: &[(PluginFormat, PathBuf)]) -> ScanReport;
    /// Starts an instance of `plugin` for `channels` channels, processing at most `max_block` frames a call.
    /// Only a plug-in the local scan found is started, and from the scanned library: `plugin` may be a
    /// project's saved reference, whose path must never be loaded on its own authority
    /// ([`filmcraft_project::plugin::scanned_descriptor`]).
    fn instantiate(&self, plugin: &PluginDescriptor, sample_rate: f32, channels: usize, max_block: usize) -> Result<Box<dyn PluginInstance>, String>;
}

/// A running plug-in instance. Values are in the plug-in's units ([`PluginParam::plain`]).
pub trait PluginInstance: Send {
    /// Sets the parameter at `index` of the descriptor the instance was made from.
    fn set_param(&mut self, index: usize, value: f64);
    /// Processes planar channels in place; every slice is at most `max_block` long.
    fn process(&mut self, channels: &mut [&mut [f32]]);
    /// Forgets the sound it holds (delay lines, tails), as after a seek.
    fn reset(&mut self);
    /// Processing latency in samples.
    fn latency(&self) -> usize {
        0
    }
}

fn slot() -> &'static RwLock<Option<Arc<dyn PluginHost>>> {
    static H: OnceLock<RwLock<Option<Arc<dyn PluginHost>>>> = OnceLock::new();
    H.get_or_init(|| RwLock::new(None))
}

/// Installs the plug-in host (the apps do it once at start-up).
pub fn install(host: Arc<dyn PluginHost>) {
    *slot().write().unwrap_or_else(|e| e.into_inner()) = Some(host);
}

/// The installed host, `None` where plug-ins cannot be hosted.
pub fn host() -> Option<Arc<dyn PluginHost>> {
    slot().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The largest block handed to a plug-in (the chain runs 256-frame blocks; tests may pass more).
pub const MAX_BLOCK: usize = 1024;

/// The most channels handed to a plug-in (every format here runs at most stereo; a 7.1.4 bed fits).
pub const MAX_CHANNELS: usize = 16;

/// Pre-roll for a fresh chain, in seconds: plug-ins don't say how long their tails are.
pub const PREROLL_S: f64 = 0.5;

/// Plug-in, path, sample rate, channel count, the scan's generation and the parameter layout.
type PoolKey = (String, String, u32, usize, u64, u64);

/// Idle instances by [`PoolKey`]: an instance is reused only for the scan it was started under (a
/// rescan may have removed the plug-in or changed its parameters) and the same parameter layout
/// (indexes mean the same parameters).
fn pool() -> &'static Mutex<HashMap<PoolKey, Vec<Box<dyn PluginInstance>>>> {
    static P: OnceLock<Mutex<HashMap<PoolKey, Vec<Box<dyn PluginInstance>>>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

/// Idle instances kept per key.
const POOL_PER_KEY: usize = 4;

/// The plug-in effect in a chain: an instance, or a pass-through when the plug-in is missing.
pub struct PluginEffect {
    key: PoolKey,
    params: Vec<PluginParam>,
    index: HashMap<String, usize>,
    /// The value last sent per parameter (plug-in units), so unchanged values are not sent again.
    sent: Vec<f64>,
    instance: Option<Box<dyn PluginInstance>>,
}

impl PluginEffect {
    /// Whether a plug-in instance runs (false: the audio passes through).
    pub fn is_running(&self) -> bool {
        self.instance.is_some()
    }
}

impl Drop for PluginEffect {
    fn drop(&mut self) {
        if let Some(mut inst) = self.instance.take() {
            inst.reset();
            let mut p = pool().lock().unwrap_or_else(|e| e.into_inner());
            let idle = p.entry(self.key.clone()).or_default();
            if idle.len() < POOL_PER_KEY {
                idle.push(inst);
            }
        }
    }
}

impl AudioEffect for PluginEffect {
    fn id(&self) -> &'static str {
        "plugin"
    }
    fn params(&self) -> &'static [ParamSpec] {
        &[]
    }
    /// `value` is the project value read as a number (a toggle 0 or 1, a choice its index).
    fn set_param(&mut self, id: &str, value: f32) -> bool {
        let Some(&i) = self.index.get(id) else { return false };
        let Some(p) = self.params.get(i) else { return false };
        let plain = p.plain(f64::from(value));
        if self.sent.get(i).is_some_and(|s| *s == plain) {
            return true;
        }
        if let Some(s) = self.sent.get_mut(i) {
            *s = plain;
        }
        if let Some(inst) = self.instance.as_mut() {
            inst.set_param(i, plain);
        }
        true
    }
    fn param(&self, id: &str) -> Option<f32> {
        self.index.get(id).and_then(|&i| self.sent.get(i)).map(|v| *v as f32)
    }
    fn reset(&mut self) {
        if let Some(inst) = self.instance.as_mut() {
            inst.reset();
        }
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let Some(inst) = self.instance.as_mut() else { return };
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0);
        if n == 0 {
            return;
        }
        if channels.iter().all(|c| c.len() == n) && n <= MAX_BLOCK {
            // the chain's own blocks: as they are
            inst.process(channels);
            return;
        }
        // longer or uneven: MAX_BLOCK pieces of the shortest length, the slices on the stack (no
        // allocation on the audio thread); channels past MAX_CHANNELS pass through
        let width = channels.len().min(MAX_CHANNELS);
        let mut at = 0;
        while at < n {
            let end = (at + MAX_BLOCK).min(n);
            let mut part: [&mut [f32]; MAX_CHANNELS] = Default::default();
            for (slot, c) in part.iter_mut().zip(channels.iter_mut()) {
                *slot = &mut c[at..end];
            }
            inst.process(&mut part[..width]);
            at = end;
        }
    }
    fn latency(&self) -> usize {
        self.instance.as_ref().map_or(0, |i| i.latency())
    }
}

/// The descriptor an instance runs: the scanned plug-in (it may have moved or gained parameters
/// since the project was saved), else the copy the project keeps.
pub fn descriptor_of(e: &EffectInstance) -> Option<PluginDescriptor> {
    filmcraft_project::plugin::descriptor(&e.effect)
        .filter(|_| filmcraft_project::plugin::is_scanned(&e.effect))
        .or_else(|| e.plugin.as_deref().cloned())
        .or_else(|| filmcraft_project::plugin::descriptor(&e.effect))
}

/// The chain effect for a plug-in effect instance: a running instance, or a pass-through that
/// records why the plug-in could not run.
pub fn instantiate(e: &EffectInstance, sample_rate: u32, channels: usize) -> PluginEffect {
    let desc = descriptor_of(e);
    let params = desc.as_ref().map(|d| d.params.clone()).unwrap_or_default();
    let generation = filmcraft_project::plugin::generation();
    let path = desc.as_ref().map(|d| d.path.clone()).unwrap_or_default();
    let key = (e.effect.clone(), path, sample_rate, channels, generation, layout(&params));
    let index = params.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
    let sent = params.iter().map(|p| p.default).collect();
    // reuse only what a fresh start would allow: the plug-in is still scanned and its file is there
    let reusable = desc
        .as_ref()
        .is_some_and(|d| filmcraft_project::plugin::is_scanned(&e.effect) && (d.format == PluginFormat::AudioUnit || std::path::Path::new(&d.path).exists()));
    let (pooled, retired) = {
        let mut p = pool().lock().unwrap_or_else(|x| x.into_inner());
        // instances from before the last rescan are never taken again
        let old: Vec<PoolKey> = p.keys().filter(|k| k.4 != generation).cloned().collect();
        let retired: Vec<Vec<Box<dyn PluginInstance>>> = old.iter().filter_map(|k| p.remove(k)).collect();
        (if reusable { p.get_mut(&key).and_then(Vec::pop) } else { None }, retired)
    };
    // stopped outside the lock: stopping a plug-in may wait for its main thread
    drop(retired);
    let instance = match (pooled, &desc) {
        (Some(inst), _) => Some(inst),
        (None, None) => {
            filmcraft_project::plugin::set_failure(&e.effect, Some(format!("{} is not a known plug-in", e.effect)));
            None
        }
        (None, Some(d)) => match host() {
            None => {
                filmcraft_project::plugin::set_failure(&e.effect, Some(format!("{} ({}): plug-ins cannot be hosted in this build", d.name, d.format.name())));
                None
            }
            Some(h) => match h.instantiate(d, sample_rate as f32, channels, MAX_BLOCK) {
                Ok(inst) => {
                    filmcraft_project::plugin::set_failure(&e.effect, None);
                    Some(inst)
                }
                Err(why) => {
                    log::warn!("audio plug-in {}: {why}", d.name);
                    filmcraft_project::plugin::set_failure(&e.effect, Some(format!("{} ({}): {why}", d.name, d.format.name())));
                    None
                }
            },
        },
    };
    let mut fx = PluginEffect { key, params, index, sent, instance };
    // a pooled instance holds another clip's values: send every value again
    if let Some(inst) = fx.instance.as_mut() {
        for (i, v) in fx.sent.iter().enumerate() {
            inst.set_param(i, *v);
        }
    }
    fx
}

/// The parameter layout an instance's indexes refer to.
fn layout(params: &[PluginParam]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in params {
        (&p.id, p.min.to_bits(), p.max.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// Sets every parameter from the (keyframed) project values at media time `t`.
pub(crate) fn apply(d: &mut dyn AudioEffect, e: &EffectInstance, t: filmcraft_time::Tick) {
    for (id, p) in &e.params {
        d.set_param(id, p.f64_at(t) as f32);
    }
}
