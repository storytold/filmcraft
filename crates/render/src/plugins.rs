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

/// `path` absolute with every link resolved: the form a scan saves a plug-in's path in, and the
/// one a saved scan's entry must still have where it is read back, so a link redirected since the
/// scan never makes it name another library. On Windows (where links and junctions are resolved
/// too) without the `\\?\` prefix, unless the path needs it.
pub fn canonical_path(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(path)?;
    if !cfg!(windows) {
        return Ok(c);
    }
    // the plain form, when Windows reads it as the same path (not too long, no name it rewrites)
    let plain = c.to_str().and_then(without_verbatim_prefix).map(PathBuf::from);
    Ok(match plain {
        Some(p) if p.as_os_str().len() < 260 && std::path::absolute(&p).is_ok_and(|a| a == p) => p,
        _ => c,
    })
}

/// `\\?\C:\x` as `C:\x`, `\\?\UNC\server\share\x` as `\\server\share\x`; `None` for anything else.
fn without_verbatim_prefix(s: &str) -> Option<String> {
    let rest = s.strip_prefix(r"\\?\")?;
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return Some(format!(r"\\{unc}"));
    }
    let b = rest.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\').then(|| rest.to_string())
}

/// Told of each file a scan reads, before and after, so a scan a plug-in crashes can be traced to
/// it (the process ends with it).
pub trait ScanWatch {
    /// `file` is about to be read. `Some(why)`: leave it alone, and list it as failed with that.
    fn reading(&mut self, file: &std::path::Path) -> Option<String>;
    /// It has been read, whether or not that worked.
    fn read(&mut self);
}

/// Loads and runs plug-ins (implemented by `filmcraft-plugin-host`).
pub trait PluginHost: Send + Sync {
    /// The formats this build can host on this system.
    fn formats(&self) -> Vec<PluginFormat>;
    /// The system's standard plug-in folders (and the format's environment variables), per format.
    fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)>;
    /// Finds the plug-ins in `folders` (Audio Units come from the system's registry whatever the folders).
    fn scan(&self, folders: &[(PluginFormat, PathBuf)]) -> ScanReport;
    /// [`Self::scan`], telling `watch` of every file it reads.
    fn scan_watched(&self, folders: &[(PluginFormat, PathBuf)], watch: &mut dyn ScanWatch) -> ScanReport {
        let _ = watch;
        self.scan(folders)
    }
    /// Starts an instance of `plugin` for `channels` channels, processing at most `max_block` frames a call.
    /// Only a plug-in the local scan found is started, and from the scanned library: `plugin` may be a
    /// project's saved reference, whose path must never be loaded on its own authority
    /// ([`filmcraft_project::plugin::scanned_descriptor`]). `offline`: the audio is written out, not
    /// heard while it renders, and the plug-in is told so (its format's offline mode).
    fn instantiate(
        &self,
        plugin: &PluginDescriptor,
        sample_rate: f32,
        channels: usize,
        max_block: usize,
        offline: bool,
    ) -> Result<Box<dyn PluginInstance>, String>;
    /// The executable this process runs for `plugin`: its path, size and modification time
    /// (nanoseconds since the epoch) as it was loaded, or as it is on disk while it is not loaded
    /// (what loading it would take). `None` when that cannot be told (an Audio Unit, which the
    /// system resolves). A preview made with the plug-in is keyed on it.
    fn executable_identity(&self, _plugin: &PluginDescriptor) -> Option<(String, u64, u128)> {
        None
    }
    /// Whether `plugin` has an editor window of its own that this host can open here. Cheap after
    /// the first call for a plug-in (the UI asks every frame).
    fn has_editor(&self, _plugin: &PluginDescriptor) -> bool {
        false
    }
    /// Opens `plugin`'s own editor in a window titled `title`, showing `values` (in the plug-in's
    /// units, by parameter index of `plugin`). The editor runs an instance of its own, never one
    /// that processes audio. Edits made in it are told to `events`; dropping the window closes it.
    /// The same trust rules as [`Self::instantiate`] apply.
    fn open_editor(&self, _plugin: &PluginDescriptor, _title: &str, _values: &[f64], _events: Arc<dyn EditorEvents>) -> Result<Box<dyn EditorWindow>, String> {
        Err("this plug-in has no editor here".into())
    }
}

/// What a plug-in's own editor window reports, by the descriptor's parameter index; values are in
/// the plug-in's units, as [`PluginInstance::set_param`] takes them.
///
/// Called on the host's editor thread while the app may be waiting on that thread: implementations
/// only queue what they are told and wake the app.
pub trait EditorEvents: Send + Sync {
    /// The user started a gesture on a parameter (a knob was pressed).
    fn begin(&self, index: usize);
    fn value(&self, index: usize, value: f64);
    /// The gesture ended.
    fn end(&self, index: usize);
    /// The plug-in says its values changed on their own (a preset loaded in its editor): take
    /// `value`, without recording it as automation.
    fn sync(&self, index: usize, value: f64);
    /// The window was closed by the user or the plug-in (not by dropping it).
    fn closed(&self);
}

/// An open editor window. None of its methods wait for the editor thread.
pub trait EditorWindow: Send {
    /// A value changed elsewhere (undo, keyframes, the Parameters rows): show it.
    fn set_param(&mut self, index: usize, value: f64);
    fn is_open(&self) -> bool;
    fn raise(&mut self);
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
    /// How long it goes on sounding after its input stops, in samples, with the values it has now.
    /// `None`: it does not say, or its tail never ends.
    fn tail(&self) -> Option<usize> {
        None
    }
    /// Reads again what its values may have changed (its latency), after a block that delivered
    /// them: the renderer calls it when it settles new values, before it reads [`Self::latency`].
    fn refresh_latency(&mut self) {}
    /// Whether another clip may take this instance over: false once it can no longer run (a
    /// failed restart), so it is shut down instead of waiting in the pool.
    fn reusable(&self) -> bool {
        true
    }
    /// Whether values it was given still wait to reach the plug-in (more than one block carries):
    /// [`PluginEffect::settle`] runs blocks until they have, before the latency is read.
    fn values_pending(&self) -> bool {
        false
    }
    /// How many channels of a bus it writes (a mono plug-in fills a pair); those past it pass
    /// through undelayed, so with latency they would be out of sync with the rest.
    fn output_channels(&self) -> usize {
        usize::MAX
    }
    /// Why the last [`Self::process`] call left its input as it was (the plug-in failed that block,
    /// for now: a later block may run). `None` when it processed.
    fn block_failure(&self) -> Option<&str> {
        None
    }
    /// Why it no longer processes (a failed restart): its audio passes through for good. `None`
    /// while it runs.
    fn failure(&self) -> Option<&str> {
        None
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

/// Least pre-roll for a fresh chain, in seconds, and all of it for a plug-in that does not say how
/// long its tail is (or says it never ends).
pub const PREROLL_S: f64 = 0.5;

/// Longest tail a plug-in is run up for, in seconds.
pub const MAX_TAIL_S: f64 = 10.0;

/// Plug-in, path, sample rate, channel count, the scan's generation, the parameter layout and
/// whether it was started offline.
type PoolKey = (String, String, u32, usize, u64, u64, bool);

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
    /// Why it passes through: told to the render it runs in, every block
    /// ([`AudioEffect::passing_through`], [`report_pass_throughs`]), so a render that reuses a
    /// chain another render built still reports the plug-in that did not run.
    why: Option<String>,
    /// It no longer processes in this chain: the instance stopped for good
    /// ([`PluginInstance::failure`]), its audio passing through like a missing plug-in's, or
    /// (with [`Self::width_refused`]) its values gave it a latency its audio's width cannot have.
    failed: bool,
    /// [`Self::failed`] for a latency on audio wider than it writes: decided by its values, so the
    /// chain is built again (with this instance, from the pool) when they change
    /// ([`AudioEffect::refused_for_values`]); the instance works and is pooled.
    width_refused: bool,
    /// Room for the reason of [`Self::failed`], made with the effect, so noting a failure while
    /// processing does not allocate.
    failure_text: String,
    /// A block was left unprocessed since the render was last told
    /// ([`AudioEffect::take_dry_block`]), and why (written into room made beforehand).
    dry_pending: bool,
    dry_text: String,
}

/// Writes `name: why` into `text` within the room it has (cut at a character boundary rather
/// than grown: called while processing, where nothing allocates).
fn write_reason(text: &mut String, name: &str, why: &str) {
    text.clear();
    let room = text.capacity();
    for part in [name, ": ", why] {
        let left = room - text.len();
        let end = (0..=part.len().min(left)).rev().find(|&i| part.is_char_boundary(i)).unwrap_or(0);
        text.push_str(&part[..end]);
    }
}

impl PluginEffect {
    /// Whether a plug-in instance runs (false: the audio passes through).
    pub fn is_running(&self) -> bool {
        self.instance.is_some() && !self.failed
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
        // values one block could not carry: more silent blocks (bounded) until every one arrived
        for _ in 0..MAX_SETTLE_BLOCKS {
            if !inst.values_pending() {
                break;
            }
            inst.process(&mut part[..width]);
        }
        inst.refresh_latency();
        self.note_failure();
        self.refuse_partial_width();
    }

    /// A plug-in with latency that writes fewer channels than its bus has (a stereo plug-in on a
    /// 5.1 clip) would leave the others undelayed, out of sync with what it wrote: its audio
    /// passes through instead, with the reason (written into room made beforehand, as
    /// [`Self::note_failure`]). The instance is kept (it works) and pooled when the chain ends.
    fn refuse_partial_width(&mut self) {
        if self.failed {
            return;
        }
        let Some(inst) = self.instance.as_ref() else { return };
        if inst.latency() == 0 || inst.output_channels() >= self.key.3 {
            return;
        }
        let name = filmcraft_project::find_effect(&self.key.0).map_or(self.key.0.as_str(), |d| d.name);
        let mut text = std::mem::take(&mut self.failure_text);
        write_reason(&mut text, name, "it has latency but writes fewer channels than this audio has, which would leave the others out of sync");
        self.why = Some(text);
        self.failed = true;
        self.width_refused = true;
    }

    /// Takes the instance's permanent failure, once, as the reason it passes through. Called
    /// from `process`: written into room made beforehand, so it does not allocate.
    fn note_failure(&mut self) {
        if self.failed {
            return;
        }
        let Some(why) = self.instance.as_ref().and_then(|i| i.failure()) else { return };
        let name = filmcraft_project::find_effect(&self.key.0).map_or(self.key.0.as_str(), |d| d.name);
        let mut text = std::mem::take(&mut self.failure_text);
        write_reason(&mut text, name, why);
        self.why = Some(text);
        self.failed = true;
    }
}

/// Frames of the silent block [`PluginEffect::settle`] runs.
const SETTLE_FRAMES: usize = 64;

/// Most extra blocks [`PluginEffect::settle`] runs for values still waiting.
const MAX_SETTLE_BLOCKS: usize = 256;

impl Drop for PluginEffect {
    fn drop(&mut self) {
        if let Some(inst) = self.instance.take() {
            retire(&self.key, inst);
        }
    }
}

/// Puts an instance a chain is done with back in the pool, reset, or shuts it down when it can no
/// longer run (here, outside the pool lock: never handed to another clip).
fn retire(key: &PoolKey, mut inst: Box<dyn PluginInstance>) {
    if !inst.reusable() {
        return;
    }
    inst.reset();
    if !inst.reusable() {
        return; // its reset failed (a VST3 that did not start again): shut down, not pooled
    }
    let mut p = pool().lock().unwrap_or_else(|e| e.into_inner());
    let idle = p.entry(key.clone()).or_default();
    if idle.len() < POOL_PER_KEY {
        idle.push(inst);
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
        if self.failed {
            return;
        }
        self.process_blocks(channels);
        self.note_failure();
        self.refuse_partial_width();
    }
    fn latency(&self) -> usize {
        if self.failed {
            return 0;
        }
        self.instance.as_ref().map_or(0, |i| i.latency())
    }
    fn tail(&self) -> usize {
        if !self.is_running() {
            return 0;
        }
        let sr = f64::from(self.key.2);
        let (least, most) = ((PREROLL_S * sr).ceil() as usize, (MAX_TAIL_S * sr) as usize);
        self.instance.as_ref().and_then(|i| i.tail()).map_or(least, |t| t.clamp(least, most))
    }
    fn bypass(&mut self, why: &str) -> bool {
        // out of this chain: back to the pool (it works; only its latency did not fit), so a chain
        // built again for other values takes it instead of starting the plug-in anew
        let Some(inst) = self.instance.take() else { return false };
        retire(&self.key, inst);
        let name = filmcraft_project::find_effect(&self.key.0).map_or(self.key.0.as_str(), |d| d.name);
        self.why = Some(format!("{name}: {why}"));
        true
    }
    fn passing_through(&self) -> Option<(&str, &str)> {
        if self.instance.is_some() && !self.failed {
            return None;
        }
        self.why.as_deref().map(|why| (self.key.0.as_str(), why))
    }
    fn hosted_effect(&self) -> Option<&str> {
        Some(&self.key.0)
    }
    fn refused_for_values(&self) -> bool {
        self.width_refused
    }
    fn take_dry_block(&mut self) -> Option<(&str, &str)> {
        if !std::mem::take(&mut self.dry_pending) {
            return None;
        }
        Some((self.key.0.as_str(), self.dry_text.as_str()))
    }
}

impl PluginEffect {
    fn process_blocks(&mut self, channels: &mut [&mut [f32]]) {
        let Some(inst) = self.instance.as_mut() else { return };
        let (dry_pending, dry_text) = (&mut self.dry_pending, &mut self.dry_text);
        let key = &self.key.0;
        let mut note_dry = |inst: &dyn PluginInstance| {
            if let Some(why) = inst.block_failure()
                && !*dry_pending
            {
                let name = filmcraft_project::find_effect(key).map_or(key.as_str(), |d| d.name);
                write_reason(dry_text, name, why);
                *dry_pending = true;
            }
        };
        let n = channels.iter().map(|c| c.len()).min().unwrap_or(0);
        if n == 0 {
            return;
        }
        if channels.iter().all(|c| c.len() == n) && n <= MAX_BLOCK {
            // the chain's own blocks: as they are
            inst.process(channels);
            note_dry(inst.as_ref());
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
            note_dry(inst.as_ref());
            at = end;
        }
    }
}

/// Tells `sources` (the render it serves) about each effect of `chain` that passed audio through.
/// Also tells it of each block a running plug-in left unprocessed since the last report.
pub(crate) fn report_pass_throughs(chain: &mut [Box<dyn AudioEffect>], sources: &dyn crate::SourceProvider) {
    for d in chain.iter_mut() {
        if let Some((effect, why)) = d.passing_through() {
            sources.plugin_passed_through(effect, why);
        } else if let Some((effect, why)) = d.take_dry_block() {
            sources.plugin_passed_through(effect, why);
        }
    }
}

/// Tells `sources` that the plug-in effects among `effects` (effect ids) did not run: the chain or
/// graph they are in was refused for its latency (and is silent). A render that keeps its audio
/// (Render Audio) then does not keep this silence as theirs.
pub(crate) fn report_refused<'a>(effects: impl IntoIterator<Item = &'a str>, sources: &dyn crate::SourceProvider) {
    for effect in effects.into_iter().filter(|e| filmcraft_project::plugin::is_plugin_id(e)) {
        let name = filmcraft_project::find_effect(effect).map_or(effect, |d| d.name);
        sources.plugin_passed_through(
            effect,
            &format!(
                "{name}: the effects with it add more latency than the {} s FilmCraft compensates, so that audio is silent",
                crate::mixer::MAX_GRAPH_LATENCY_S
            ),
        );
    }
}

/// The prefix of the effect id under which a render is told a plug-in's audio may be out of
/// sync ([`report_out_of_sync`]), rather than not run.
pub const OUT_OF_SYNC: &str = "out-of-sync:";

/// Tells `sources` that the hosted plug-ins of `chain` returned audio whose compensation did not
/// hold: their latency changed again in the request rendered again for it.
pub(crate) fn report_out_of_sync(chain: &[Box<dyn AudioEffect>], sources: &dyn crate::SourceProvider) {
    for effect in chain.iter().filter_map(|d| d.hosted_effect()) {
        let name = filmcraft_project::find_effect(effect).map_or(effect, |d| d.name);
        sources.plugin_passed_through(
            &format!("{OUT_OF_SYNC}{effect}"),
            &format!("{name}: its latency changed again while this part rendered, so its audio may be out of sync"),
        );
    }
}

/// A render attempt's provider: what it is told about plug-ins is held, and passed on only for
/// the attempt whose audio is kept ([`Self::commit`]); an attempt rendered again says nothing.
pub(crate) struct Deferred<'a> {
    inner: &'a dyn crate::SourceProvider,
    held: Mutex<Vec<(String, String)>>,
}

impl<'a> Deferred<'a> {
    pub(crate) fn new(inner: &'a dyn crate::SourceProvider) -> Self {
        Deferred { inner, held: Mutex::new(Vec::new()) }
    }
    /// Passes on what this attempt was told.
    pub(crate) fn commit(self) {
        for (effect, why) in self.held.into_inner().unwrap_or_else(|e| e.into_inner()) {
            self.inner.plugin_passed_through(&effect, &why);
        }
    }
}

impl crate::SourceProvider for Deferred<'_> {
    fn source(&self, item: filmcraft_project::ItemId) -> Option<filmcraft_media::SharedSource> {
        self.inner.source(item)
    }
    fn renders_offline(&self) -> bool {
        self.inner.renders_offline()
    }
    fn plugin_passed_through(&self, effect: &str, why: &str) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        // allocates only the first time per effect
        if !held.iter().any(|(e, _)| e == effect) {
            held.push((effect.to_string(), why.to_string()));
        }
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

/// [`descriptor_of`] with the scan generation of the list it comes from, read together.
fn descriptor_at(e: &EffectInstance) -> (Option<PluginDescriptor>, u64) {
    filmcraft_project::plugin::scanned_descriptor_at(&e.effect)
}

/// Starts `d` through the host. The host starts only the scan's current entry for `d` and refuses
/// a `d` that no longer is that entry (a rescan in between): then the current entry is resolved
/// and started once more, so the instance's parameter indexes are always those of `d` returned.
/// Also returns the scan generation of the descriptor tried last (`generation`, `d`'s, unless the
/// retry resolved a newer entry): what is learned is about that entry.
fn start(
    h: &dyn PluginHost,
    e: &EffectInstance,
    d: PluginDescriptor,
    generation: u64,
    sample_rate: u32,
    channels: usize,
    offline: bool,
) -> (PluginDescriptor, u64, Result<Box<dyn PluginInstance>, String>) {
    let first = h.instantiate(&d, sample_rate as f32, channels, MAX_BLOCK, offline);
    match first {
        Err(why) if why == LIST_CHANGED => {
            // the entry and its list's generation, read together as `instantiate` does
            let (now, now_generation) = descriptor_at(e);
            match now {
                Some(now) => {
                    let again = h.instantiate(&now, sample_rate as f32, channels, MAX_BLOCK, offline);
                    (now, now_generation, again)
                }
                None => (d, now_generation, Err(why)),
            }
        }
        r => (d, generation, r),
    }
}

/// What a host answers when the descriptor it was given is no longer the scan's entry.
pub const LIST_CHANGED: &str = "the plug-in list changed while starting it";

/// The chain effect for a plug-in effect instance: a running instance, or a pass-through that
/// records why the plug-in could not run. For a realtime render: [`instantiate_for`] takes the mode.
pub fn instantiate(e: &EffectInstance, sample_rate: u32, channels: usize) -> PluginEffect {
    instantiate_for(e, sample_rate, channels, false)
}

/// [`instantiate`] for a render that is `offline` ([`crate::SourceProvider::renders_offline`]) or not.
pub fn instantiate_for(e: &EffectInstance, sample_rate: u32, channels: usize, offline: bool) -> PluginEffect {
    // the entry and the list it is from, read together: what is learned about the entry is
    // recorded only while that list is still the current one
    let (exec, mut generation) = descriptor_at(e);
    // reuse only what a fresh start would allow: the plug-in is still scanned and its file is there
    let reusable = exec.as_ref().is_some_and(|d| d.format == PluginFormat::AudioUnit || std::path::Path::new(&d.path).exists());
    let (pooled, retired) = {
        let mut p = pool().lock().unwrap_or_else(|x| x.into_inner());
        // instances from before the last rescan are never taken again
        let old: Vec<PoolKey> = p.keys().filter(|k| k.4 != generation).cloned().collect();
        let retired: Vec<Vec<Box<dyn PluginInstance>>> = old.iter().filter_map(|k| p.remove(k)).collect();
        let pooled = exec.as_ref().filter(|_| reusable).and_then(|d| {
            let key = (e.effect.clone(), d.path.clone(), sample_rate, channels, generation, layout(&d.params), offline);
            p.get_mut(&key).and_then(Vec::pop)
        });
        (pooled, retired)
    };
    // stopped outside the lock: stopping a plug-in may wait for its main thread
    drop(retired);
    let mut why_passing: Option<String> = None;
    let (layout_desc, instance) = match (pooled, exec) {
        (Some(inst), Some(d)) => (Some(d), Some(inst)),
        (_, None) => {
            // not scanned: pass through, and say so now (the scan may change before anyone asks)
            let why = filmcraft_project::plugin::missing_reason(&e.effect, saved_descriptor(e))
                .unwrap_or_else(|| format!("{} is not in your scanned plug-ins", e.effect));
            why_passing = Some(why);
            (saved_descriptor(e).cloned().or_else(|| filmcraft_project::plugin::descriptor(&e.effect)), None)
        }
        (None, Some(d)) => match host() {
            None => {
                let why = format!("{} ({}): plug-ins cannot be hosted in this build", d.name, d.format.name());
                why_passing = Some(why.clone());
                filmcraft_project::plugin::set_failure_at(&e.effect, generation, Some(why));
                (Some(d), None)
            }
            Some(h) => match start(&*h, e, d, generation, sample_rate, channels, offline) {
                (d, tried, Ok(inst)) => {
                    filmcraft_project::plugin::set_failure_at(&e.effect, tried, None);
                    generation = tried; // the instance belongs to the list it was started from
                    (Some(d), Some(inst))
                }
                (d, tried, Err(why)) => {
                    log::warn!("audio plug-in {}: {why}", d.name);
                    let why = format!("{} ({}): {why}", d.name, d.format.name());
                    why_passing = Some(why.clone());
                    filmcraft_project::plugin::set_failure_at(&e.effect, tried, Some(why));
                    generation = tried;
                    (Some(d), None)
                }
            },
        },
    };
    let layout_params = layout_desc.as_ref().map(|d| d.params.clone()).unwrap_or_default();
    let path = layout_desc.as_ref().map(|d| d.path.clone()).unwrap_or_default();
    let key = (e.effect.clone(), path, sample_rate, channels, generation, layout(&layout_params), offline);
    let index = layout_params.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
    let sent = layout_params.iter().map(|p| p.default).collect();
    // values are read in the units the project saved them in
    let saved = saved_descriptor(e);
    let params = layout_params.into_iter().map(|p| saved.and_then(|s| s.param(&p.id)).cloned().unwrap_or(p)).collect();
    let room = filmcraft_project::find_effect(&key.0).map_or(key.0.len(), |d| d.name.len()) + 160;
    let mut fx = PluginEffect {
        key,
        params,
        index,
        sent,
        instance,
        why: why_passing,
        failed: false,
        width_refused: false,
        failure_text: String::with_capacity(room),
        dry_pending: false,
        dry_text: String::with_capacity(room),
    };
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
        d.set_param_f64(id, p.scalar_at(t));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use filmcraft_project::plugin::{PluginParam, PluginParamKind};

    use super::*;

    #[test]
    fn a_windows_canonical_path_loses_only_a_verbatim_prefix_it_does_not_need() {
        assert_eq!(without_verbatim_prefix(r"\\?\C:\Plug-ins\Gain.clap").as_deref(), Some(r"C:\Plug-ins\Gain.clap"));
        assert_eq!(without_verbatim_prefix(r"\\?\UNC\server\share\Gain.clap").as_deref(), Some(r"\\server\share\Gain.clap"));
        assert_eq!(without_verbatim_prefix(r"\\?\GLOBALROOT\Device\x"), None, "not a drive or share path");
        assert_eq!(without_verbatim_prefix(r"C:\Plug-ins\Gain.clap"), None, "not verbatim");
    }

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
            key: (String::new(), String::new(), 48_000, 2, 0, 0, false),
            params: vec![wide],
            index: [("count".to_string(), 0)].into_iter().collect(),
            sent: vec![0.0],
            instance: Some(Box::new(Recorder(sent.clone()))),
            why: None,
            failed: false,
            width_refused: false,
            failure_text: String::new(),
            dry_pending: false,
            dry_text: String::new(),
        };
        let mut e = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        e.params.clear();
        e.params.insert("count".into(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Float(16_777_217.0)));
        apply(&mut fx, &e, filmcraft_time::Tick::ZERO);
        assert_eq!(*sent.lock().unwrap(), vec![16_777_217.0]);
    }

    #[test]
    fn a_pass_through_tells_the_render_it_serves_on_every_block() {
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
        let mut chain: Vec<Box<dyn AudioEffect>> = vec![Box::new(instantiate(&e, 48_000, 2))]; // not scanned
        struct Render(Mutex<Vec<(String, String)>>);
        impl crate::SourceProvider for Render {
            fn source(&self, _: filmcraft_project::ItemId) -> Option<filmcraft_media::SharedSource> {
                None
            }
            fn plugin_passed_through(&self, effect: &str, why: &str) {
                self.0.lock().unwrap().push((effect.into(), why.into()));
            }
        }
        // two renders run the same (cached) chain: each hears of it, whichever built it
        for _ in 0..2 {
            let render = Render(Mutex::new(Vec::new()));
            report_pass_throughs(&mut chain, &render);
            let told = render.0.into_inner().unwrap();
            assert!(told.len() == 1 && told[0].0 == e.effect && told[0].1.contains("not in your scanned plug-ins"), "{told:?}");
        }
    }
}
