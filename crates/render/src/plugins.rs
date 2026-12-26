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
    /// Reads again what its values may have changed (its latency), after a block that delivered
    /// them: the renderer calls it when it settles new values, before it reads [`Self::latency`].
    fn refresh_latency(&mut self) {}
    /// Whether another clip may take this instance over: false once it can no longer run (a
    /// failed restart), so it is shut down instead of waiting in the pool.
    fn reusable(&self) -> bool {
        true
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
    /// Per parameter index of the running plug-in (its scanned layout): how a project value
    /// becomes the plug-in's value. The project's saved copy of the parameter when it has one
    /// (the values were set in its units), else the scanned one.
    params: Vec<PluginParam>,
    index: HashMap<String, usize>,
    /// The value last sent per parameter (plug-in units), so unchanged values are not sent again.
    sent: Vec<f64>,
    instance: Option<Box<dyn PluginInstance>>,
    /// A pass-through's entry in the record: marked used by every block it passes, so a render
    /// that reuses a cached chain still reports the plug-in that did not run.
    passing: Option<Arc<Used>>,
}

impl PluginEffect {
    /// Whether a plug-in instance runs (false: the audio passes through).
    pub fn is_running(&self) -> bool {
        self.instance.is_some()
    }

    /// Lets the values set so far take effect before the latency is read for compensation: a
    /// plug-in reports the latency its settings bring (a look-ahead, say) only once it has run, so
    /// one short silent block runs through it.
    pub fn settle(&mut self) {
        let Some(inst) = self.instance.as_mut() else { return };
        let width = self.key.3.clamp(1, MAX_CHANNELS);
        let mut silence = [[0.0f32; SETTLE_FRAMES]; MAX_CHANNELS];
        let mut part: [&mut [f32]; MAX_CHANNELS] = Default::default();
        for (slot, c) in part.iter_mut().zip(silence.iter_mut()) {
            *slot = &mut c[..];
        }
        inst.process(&mut part[..width]);
        inst.refresh_latency();
    }
}

/// Frames of the silent block [`PluginEffect::settle`] runs.
const SETTLE_FRAMES: usize = 64;

impl Drop for PluginEffect {
    fn drop(&mut self) {
        if let Some(mut inst) = self.instance.take() {
            if !inst.reusable() {
                return; // shut down here (outside the pool lock), never handed to another clip
            }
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
        self.set_param_f64(id, f64::from(value))
    }
    fn set_param_f64(&mut self, id: &str, value: f64) -> bool {
        let Some(&i) = self.index.get(id) else { return false };
        let Some(p) = self.params.get(i) else { return false };
        let plain = p.plain(value);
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
        let Some(inst) = self.instance.as_mut() else {
            if let Some(u) = &self.passing {
                u.mark(); // no lock, no allocation
            }
            return;
        };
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

/// The project's saved descriptor of `e`, when it describes the effect `e` names (a saved copy
/// naming another plug-in is ignored: it never decides what runs, nor how values read).
pub fn saved_descriptor(e: &EffectInstance) -> Option<&PluginDescriptor> {
    e.plugin.as_deref().filter(|d| d.effect_id() == e.effect)
}

/// The descriptor an instance of `e` runs: only the plug-in the local scan found for the effect
/// id `e` names (the project's copy is a reference, never authority to run anything).
pub fn descriptor_of(e: &EffectInstance) -> Option<PluginDescriptor> {
    filmcraft_project::plugin::scanned_descriptor(&e.effect)
}

/// Starts `d` through the host. The host starts only the scan's current entry for `d` and refuses
/// a `d` that no longer is that entry (a rescan in between): then the current entry is resolved
/// and started once more, so the instance's parameter indexes are always those of `d` returned.
fn start(
    h: &dyn PluginHost,
    e: &EffectInstance,
    d: PluginDescriptor,
    sample_rate: u32,
    channels: usize,
) -> (PluginDescriptor, Result<Box<dyn PluginInstance>, String>) {
    let first = h.instantiate(&d, sample_rate as f32, channels, MAX_BLOCK);
    match first {
        Err(why) if why == LIST_CHANGED => match descriptor_of(e) {
            Some(now) => {
                let again = h.instantiate(&now, sample_rate as f32, channels, MAX_BLOCK);
                (now, again)
            }
            None => (d, Err(why)),
        },
        r => (d, r),
    }
}

/// What a host answers when the descriptor it was given is no longer the scan's entry.
pub const LIST_CHANGED: &str = "the plug-in list changed while starting it";

/// The last time each plug-in effect was started as a pass-through (it did not run), with why:
/// what a render says about its own chains, whatever the scan says afterwards. One entry per
/// effect id, so a long render never loses its own record to others.
struct Outcomes {
    by_effect: HashMap<String, Arc<Used>>,
}

/// One effect's entry: when it last passed audio through (started or ran so), and why.
pub(crate) struct Used {
    at: std::sync::atomic::AtomicU64,
    why: Mutex<String>,
}

/// The record's clock: every start and every block passed through takes the next tick.
static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Used {
    fn mark(&self) {
        use std::sync::atomic::Ordering;
        self.at.store(CLOCK.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    }
}

fn outcomes() -> &'static Mutex<Outcomes> {
    static O: OnceLock<Mutex<Outcomes>> = OnceLock::new();
    O.get_or_init(|| Mutex::new(Outcomes { by_effect: HashMap::new() }))
}

fn passed_through(effect: &str, reason: String) -> Arc<Used> {
    let mut o = outcomes().lock().unwrap_or_else(|x| x.into_inner());
    let u = o
        .by_effect
        .entry(effect.to_string())
        .or_insert_with(|| Arc::new(Used { at: std::sync::atomic::AtomicU64::new(0), why: Mutex::new(String::new()) }))
        .clone();
    *u.why.lock().unwrap_or_else(|x| x.into_inner()) = reason;
    u.mark();
    u
}

/// A point in the pass-through record: [`passed_through_since`] it lists what passed audio
/// through after (started so, or ran so from a cached chain).
pub fn outcome_mark() -> u64 {
    CLOCK.load(std::sync::atomic::Ordering::Relaxed)
}

/// The plug-in effects that passed audio through since `mark`, as (effect id, latest why),
/// sorted by id.
pub fn passed_through_since(mark: u64) -> Vec<(String, String)> {
    let o = outcomes().lock().unwrap_or_else(|x| x.into_inner());
    let mut out: Vec<(String, String)> = o
        .by_effect
        .iter()
        .filter(|(_, u)| u.at.load(std::sync::atomic::Ordering::Relaxed) >= mark)
        .map(|(id, u)| (id.clone(), u.why.lock().unwrap_or_else(|x| x.into_inner()).clone()))
        .collect();
    out.sort();
    out
}

/// The chain effect for a plug-in effect instance: a running instance, or a pass-through that
/// records why the plug-in could not run.
pub fn instantiate(e: &EffectInstance, sample_rate: u32, channels: usize) -> PluginEffect {
    // the list this start is made under, read before its entry: what is learned about the entry
    // is recorded only while that list is still the current one
    let generation = filmcraft_project::plugin::generation();
    let exec = descriptor_of(e);
    // reuse only what a fresh start would allow: the plug-in is still scanned and its file is there
    let reusable = exec.as_ref().is_some_and(|d| d.format == PluginFormat::AudioUnit || std::path::Path::new(&d.path).exists());
    let (pooled, retired) = {
        let mut p = pool().lock().unwrap_or_else(|x| x.into_inner());
        // instances from before the last rescan are never taken again
        let old: Vec<PoolKey> = p.keys().filter(|k| k.4 != generation).cloned().collect();
        let retired: Vec<Vec<Box<dyn PluginInstance>>> = old.iter().filter_map(|k| p.remove(k)).collect();
        let pooled = exec.as_ref().filter(|_| reusable).and_then(|d| {
            let key = (e.effect.clone(), d.path.clone(), sample_rate, channels, generation, layout(&d.params));
            p.get_mut(&key).and_then(Vec::pop)
        });
        (pooled, retired)
    };
    // stopped outside the lock: stopping a plug-in may wait for its main thread
    drop(retired);
    let mut passing = None;
    let (layout_desc, instance) = match (pooled, exec) {
        (Some(inst), Some(d)) => (Some(d), Some(inst)),
        (_, None) => {
            // not scanned: pass through, and say so now (the scan may change before anyone asks)
            let why = filmcraft_project::plugin::missing_reason(&e.effect, saved_descriptor(e))
                .unwrap_or_else(|| format!("{} is not in your scanned plug-ins", e.effect));
            passing = Some(passed_through(&e.effect, why));
            (saved_descriptor(e).cloned().or_else(|| filmcraft_project::plugin::descriptor(&e.effect)), None)
        }
        (None, Some(d)) => match host() {
            None => {
                let why = format!("{} ({}): plug-ins cannot be hosted in this build", d.name, d.format.name());
                passing = Some(passed_through(&e.effect, why.clone()));
                filmcraft_project::plugin::set_failure_at(&e.effect, generation, Some(why));
                (Some(d), None)
            }
            Some(h) => match start(&*h, e, d, sample_rate, channels) {
                (d, Ok(inst)) => {
                    filmcraft_project::plugin::set_failure_at(&e.effect, generation, None);
                    (Some(d), Some(inst))
                }
                (d, Err(why)) => {
                    log::warn!("audio plug-in {}: {why}", d.name);
                    let why = format!("{} ({}): {why}", d.name, d.format.name());
                    passing = Some(passed_through(&e.effect, why.clone()));
                    filmcraft_project::plugin::set_failure_at(&e.effect, generation, Some(why));
                    (Some(d), None)
                }
            },
        },
    };
    let layout_params = layout_desc.as_ref().map(|d| d.params.clone()).unwrap_or_default();
    let path = layout_desc.as_ref().map(|d| d.path.clone()).unwrap_or_default();
    let key = (e.effect.clone(), path, sample_rate, channels, generation, layout(&layout_params));
    let index = layout_params.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
    let sent = layout_params.iter().map(|p| p.default).collect();
    // values are read in the units the project saved them in
    let saved = saved_descriptor(e);
    let params = layout_params.into_iter().map(|p| saved.and_then(|s| s.param(&p.id)).cloned().unwrap_or(p)).collect();
    let mut fx = PluginEffect { key, params, index, sent, instance, passing };
    // a pooled instance holds another clip's values: send every value again
    if let Some(inst) = fx.instance.as_mut() {
        for (i, v) in fx.sent.iter().enumerate() {
            inst.set_param(i, *v);
        }
    }
    fx
}

/// What decides how `e`'s values become plug-in values beyond the scan: the parameters the
/// project saved (their units). Part of the identity of a cached chain or graph, so one built for
/// another saved copy of the effect is not reused.
pub(crate) fn conversion_hash(e: &EffectInstance) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(d) = saved_descriptor(e) {
        serde_json::to_string(&d.params).unwrap_or_default().hash(&mut h);
    }
    h.finish()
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
        // in full precision: a stepped value past 2^24 is not rounded on its way to the plug-in
        d.set_param_f64(id, p.f64_at(t));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use filmcraft_project::plugin::{PluginParam, PluginParamKind};

    use super::*;

    /// Records what it is sent; runs nothing.
    struct Recorder(Arc<Mutex<Vec<f64>>>);

    impl PluginInstance for Recorder {
        fn set_param(&mut self, _index: usize, value: f64) {
            self.0.lock().unwrap().push(value);
        }
        fn process(&mut self, _channels: &mut [&mut [f32]]) {}
        fn reset(&mut self) {}
        fn reusable(&self) -> bool {
            false // never pooled by this test
        }
    }

    #[test]
    fn a_stepped_value_past_f32_precision_reaches_the_plugin_exactly() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let wide = PluginParam {
            id: "count".into(),
            name: "Count".into(),
            min: 0.0,
            max: 4_294_967_295.0,
            default: 16_777_217.0,
            kind: PluginParamKind::Number { unit: String::new(), integer: true },
            display: Vec::new(),
        };
        let mut fx = PluginEffect {
            key: (String::new(), String::new(), 48_000, 2, 0, 0),
            params: vec![wide],
            index: [("count".to_string(), 0)].into_iter().collect(),
            sent: vec![0.0],
            instance: Some(Box::new(Recorder(sent.clone()))),
            passing: None,
        };
        let mut e = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        e.params.clear();
        e.params.insert("count".into(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Float(16_777_217.0)));
        apply(&mut fx, &e, filmcraft_time::Tick::ZERO);
        assert_eq!(*sent.lock().unwrap(), vec![16_777_217.0]);
    }

    #[test]
    fn a_cached_pass_through_reports_every_render_it_passes_audio_through_for() {
        let d = filmcraft_project::plugin::PluginDescriptor {
            format: filmcraft_project::plugin::PluginFormat::Clap,
            uid: "render.cached.pass-through".into(),
            name: "Absent".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/absent.clap".into(),
            params: Vec::new(),
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        filmcraft_project::plugin::remember(&d);
        let e = filmcraft_project::find_effect(&d.effect_id()).unwrap().instance();
        let mut fx = instantiate(&e, 48_000, 2); // not scanned: a pass-through
        assert!(!fx.is_running());
        // a later render (an export) starts after the chain was built and reuses it
        let mark = outcome_mark();
        assert!(!passed_through_since(mark).iter().any(|(id, _)| *id == e.effect));
        let (mut l, mut r) = (vec![0.5f32; 256], vec![0.5f32; 256]);
        fx.process(&mut [&mut l, &mut r]);
        let reported = passed_through_since(mark);
        assert!(reported.iter().any(|(id, why)| *id == e.effect && !why.is_empty()), "{reported:?}");
    }
}
