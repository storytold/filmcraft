//! The audio mixer graph (Audio Track Mixer): tracks → submixes → Mix.
//!
//! Signal path of every strip, in Premiere's documented order:
//!
//! ```text
//! track input (clips: gain → clip effects → clip Volume / Channel Volume / Panner, transitions)
//!   → input map / mono fold → pre-fader inserts → pre-fader sends → mute → fader (volume)
//!   → meter → post-fader inserts → post-fader sends → pan / balance → output (submix or Mix)
//! submix: bus sum → the same strip path → output (Mix or a later submix)
//! Mix:    bus sum → pre-fader inserts → fader → meter → post-fader inserts → out
//! ```
//!
//! * **Sample accurate.** Automated lanes (volume, pan, mute, send levels) are evaluated per sample
//!   from their keyframes; effect parameters update on an absolute 64-sample grid. The output does
//!   not depend on how callers cut the timeline into requests.
//! * **Latency compensated.** Inserts that report latency (look-ahead limiter, STFT effects) delay
//!   their strip; every route into a bus gets a compensation delay so all inputs of a bus line up,
//!   and the whole graph is read ahead by its total latency, so the output is aligned with the
//!   timeline. Automation is evaluated at *content* time (input time minus the latency so far).
//! * **Stateful and pull-based.** Graph state (insert DSP, compensation delays) is cached per graph
//!   structure and keyed by the next sample it will produce. Sequential consumers (playback, export,
//!   meters) continue it; any other request starts fresh with a pre-roll long enough for effect
//!   tails and the graph latency.
//! * **Solo.** When any strip is soloed, a strip stays audible if it is soloed or solo-safe, feeds
//!   (directly or through submixes) a soloed or solo-safe strip, or is fed by one. Everything else
//!   is solo-muted (silent, sends included). Track mute sits after the pre-fader sends, so
//!   pre-fader sends of a muted track keep sending, as in Premiere.
//! * **Pan law.** Mono tracks pan with the −3 dB constant-power law (centre = −3 dB per side);
//!   stereo tracks and sends use balance (centre = unity, the far side follows the same
//!   constant-power curve normalised to the centre).
//! * **Channels.** Buses are 2 channels wide, or 6 (L, R, C, LFE, Ls, Rs) for 5.1 tracks, 5.1
//!   submixes and a 5.1 Mix (`SequenceSettings::audio_master`). A strip feeding a 5.1 bus pans with
//!   the 5.1 panner (lanes `pan51.x`, `pan51.y`, `pan51.center`, `pan51.lfe`;
//!   [`filmcraft_audio_dsp::channels::pan51_matrix`]); a 5.1 strip feeding a stereo bus is folded
//!   with the ITU-R BS.775 downmix and then balanced. Sends convert between widths with the same
//!   BS.775 matrices. [`mix_graph`] returns the Mix's width; [`crate::audio::mix_sequence`] always
//!   returns stereo.
//!
//! [`LiveMix`] carries what the UI does while playing: control overrides while a fader is held
//! (with Touch's ramp back to the automation), per-strip meters, and the newest project snapshot.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_audio_dsp::AudioEffect;
use filmcraft_audio_dsp::channels::{self as chans, Layout, Mixdown, Pan51};
use filmcraft_frame::AudioBuffer;
use filmcraft_project::mixer::{LANE_MUTE, LANE_PAN, LANE_PAN51_CENTER, LANE_PAN51_LFE, LANE_PAN51_X, LANE_PAN51_Y, LANE_VOLUME, fx_lane, send_lane};
use filmcraft_project::{AudioChannels, EffectInstance, InputMap, Param, ParamValue, Project, Sequence, Track, TrackId};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::SourceProvider;
use crate::audio::{pan_gains, track_input_at};
use crate::audio_fx::{Mapping, mapping};

/// Strip id of the Mix (master) track in [`LiveMix`] and commands.
pub const MASTER: TrackId = filmcraft_project::mixer::MASTER_STRIP;
/// Effect parameters update on this absolute sample grid.
pub const PARAM_BLOCK: i64 = 64;
/// Longest pre-roll for a fresh graph (seconds).
const MAX_PREROLL_S: f64 = 3.0;

/// Most latency (seconds) the inserts of one graph may add up to, and most samples its route
/// compensation delays may hold together. Real graphs are milliseconds; a project can chain
/// thousands of latency-bearing inserts, each with its own delay ring and warm-up window.
pub(crate) const MAX_GRAPH_LATENCY_S: usize = 10;
const MAX_COMPENSATION_SAMPLES: usize = 1 << 25;

// ------------------------------------------------------------------------------------- live state

/// A control held (or just released) on the mixer while playing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Override {
    pub value: f64,
    /// Released at `.0`; the value ramps back to the automation over `.1` (Touch).
    pub release: Option<(Tick, Tick)>,
}

/// What the live mixer UI feeds into playback (and reads back from it).
#[derive(Default)]
pub struct LiveMix {
    overrides: Mutex<HashMap<(TrackId, String), Override>>,
    active: AtomicBool,
    /// Moves on every change to the overrides.
    revision: AtomicU64,
    meters: Mutex<HashMap<TrackId, Vec<f32>>>,
    /// Peak levels of the recording input (voice-over), per input channel.
    input_meter: Mutex<Vec<f32>>,
    project: Mutex<Option<Arc<Project>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl LiveMix {
    pub fn new() -> Self {
        Self::default()
    }
    /// Hold a control at `value` (a fader or knob being touched/moved).
    pub fn hold(&self, strip: TrackId, lane: &str, value: f64) {
        lock(&self.overrides).insert((strip, lane.to_string()), Override { value, release: None });
        self.active.store(true, Ordering::Release);
        self.changed();
    }
    /// Release a held control at `at`: playback ramps from the held value back to the automation
    /// over `ramp` (zero = jump back immediately).
    pub fn release(&self, strip: TrackId, lane: &str, at: Tick, ramp: Tick) {
        let mut g = lock(&self.overrides);
        if ramp.0 <= 0 {
            g.remove(&(strip, lane.to_string()));
        } else if let Some(o) = g.get_mut(&(strip, lane.to_string())) {
            o.release = Some((at, ramp));
        }
        self.active.store(!g.is_empty(), Ordering::Release);
        self.changed();
    }
    pub fn clear(&self, strip: TrackId, lane: &str) {
        let mut g = lock(&self.overrides);
        g.remove(&(strip, lane.to_string()));
        self.active.store(!g.is_empty(), Ordering::Release);
        self.changed();
    }
    /// Renames the held lanes of `strip` as `new_name` says, dropping those it gives no name
    /// (inserts changed places or left).
    pub fn remap_lanes(&self, strip: TrackId, new_name: impl Fn(&str) -> Option<String>) {
        let mut g = lock(&self.overrides);
        *g = std::mem::take(&mut *g)
            .into_iter()
            .filter_map(|((s, lane), o)| {
                let lane = if s == strip { new_name(&lane)? } else { lane };
                Some(((s, lane), o))
            })
            .collect();
        self.active.store(!g.is_empty(), Ordering::Release);
        drop(g);
        self.changed();
    }
    pub fn clear_all(&self) {
        lock(&self.overrides).clear();
        self.active.store(false, Ordering::Release);
        self.changed();
    }
    /// A number that moves whenever a control is held, released or cleared: what a view caches its reading of the
    /// overrides against.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
    /// Whether any control is overridden (rendered audio previews are bypassed then).
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
    pub fn get(&self, strip: TrackId, lane: &str) -> Option<Override> {
        lock(&self.overrides).get(&(strip, lane.to_string())).copied()
    }
    pub fn overrides(&self) -> HashMap<(TrackId, String), Override> {
        lock(&self.overrides).clone()
    }
    /// Peak levels (linear, post-fader, one per channel of the strip: 2, or 6 for 5.1) per strip
    /// since the last call; [`MASTER`] is the Mix.
    pub fn take_meters(&self) -> HashMap<TrackId, Vec<f32>> {
        std::mem::take(&mut *lock(&self.meters))
    }
    fn post_meters(&self, m: &[(TrackId, Vec<f32>)]) {
        let mut g = lock(&self.meters);
        for (id, p) in m {
            let e = g.entry(*id).or_default();
            if e.len() < p.len() {
                e.resize(p.len(), 0.0);
            }
            for (a, b) in e.iter_mut().zip(p) {
                *a = a.max(*b);
            }
        }
    }
    /// Post the peak levels of the recording input (voice-over capture), per input channel.
    pub fn post_input_meter(&self, peaks: &[f32]) {
        let mut g = lock(&self.input_meter);
        if g.len() < peaks.len() {
            g.resize(peaks.len(), 0.0);
        }
        for (a, b) in g.iter_mut().zip(peaks) {
            *a = a.max(*b);
        }
    }
    /// Input peak levels since the last call (Audio Track Mixer ▸ Meter Input(s) Only).
    pub fn take_input_meter(&self) -> Vec<f32> {
        std::mem::take(&mut *lock(&self.input_meter))
    }
    /// Publish the newest project snapshot (playback picks up edits made while it runs).
    pub fn publish_project(&self, p: Arc<Project>) {
        *lock(&self.project) = Some(p);
    }
    pub fn project(&self) -> Option<Arc<Project>> {
        lock(&self.project).clone()
    }
}

impl Override {
    /// The value at `t` given the automation value `auto` there: the held value, or (after a
    /// Touch release) a linear ramp back to the automation.
    pub fn at(&self, t: Tick, auto: f64) -> f64 {
        match self.release {
            None => self.value,
            Some((r, d)) => {
                if t < r {
                    self.value
                } else if t >= r + d {
                    auto
                } else {
                    let u = (t - r).0 as f64 / d.0.max(1) as f64;
                    self.value + (auto - self.value) * u
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------- pan laws

/// −3 dB constant-power pan of a mono signal: (left, right) gains; centre = 0.7071 each.
pub fn pan_law_mono(pan: f32) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    (a.cos(), a.sin())
}

/// Stereo balance (centre = unity). Same curve as the clip Panner.
pub fn balance(pan: f32) -> (f32, f32) {
    pan_gains(pan.clamp(-1.0, 1.0))
}

#[inline]
fn db_gain(db: f64) -> f32 {
    if db <= filmcraft_project::mixer::FADER_MIN_DB { 0.0 } else { 10f64.powf(db / 20.0) as f32 }
}

// ------------------------------------------------------------------------------------- lanes

/// One automatable control of a strip, ready for per-sample evaluation.
struct Lane<'a> {
    param: Option<&'a Param>,
    stat: f64,
    ov: Option<Override>,
    /// Switch lanes (mute) hold between keyframes whatever their interpolation.
    hold: bool,
}

impl<'a> Lane<'a> {
    fn new(track: &'a Track, strip: TrackId, key: &str, ovs: &HashMap<(TrackId, String), Override>) -> Self {
        let reads = track.mixer.mode.reads();
        let param = track.lane(key).filter(|p| reads && p.is_animated());
        let hold = filmcraft_project::mixer::lane_info(key).is_some_and(|i| i.hold);
        Lane { param, stat: track.lane_static(key).unwrap_or(0.0), ov: ovs.get(&(strip, key.to_string())).copied(), hold }
    }
    fn auto(&self, t: Tick) -> f64 {
        match self.param {
            None => self.stat,
            Some(p) if self.hold => {
                let i = p.keyframes.partition_point(|k| k.time <= t);
                p.keyframes[i.saturating_sub(1)].value.as_f64().unwrap_or(0.0)
            }
            Some(p) => p.scalar_at(t),
        }
    }
    /// The value when it is the same at every sample.
    fn constant(&self) -> Option<f64> {
        match self.ov {
            Some(Override { value, release: None }) => Some(value),
            Some(_) => None,
            None => self.param.is_none().then_some(self.stat),
        }
    }
    fn at(&self, t: Tick) -> f64 {
        match self.ov {
            None => self.auto(t),
            Some(Override { value, release: None }) => value,
            Some(o) => o.at(t, self.auto(t)),
        }
    }
    /// Per-sample values for content samples `c0 ..`, mapped through `f`, into `out`.
    /// Returns the constant instead when the lane does not change.
    fn fill(&self, c0: i64, sr: u32, out: &mut [f32], f: impl Fn(f64) -> f32) -> Option<f32> {
        if let Some(v) = self.constant() {
            return Some(f(v));
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = f(self.at(Tick::from_units(c0 + i as i64, sr as i64)));
        }
        None
    }
}

// ------------------------------------------------------------------------------------- plan

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Track,
    Submix,
    Master,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Tap {
    /// After the pre-fader inserts.
    Pre,
    /// After the post-fader inserts (before pan).
    Post,
    /// The strip output (after pan).
    Out,
}

struct Insert<'a> {
    slot: usize,
    effect: Cow<'a, EffectInstance>,
    map: Mapping,
}

struct Strip<'a> {
    track: Cow<'a, Track>,
    kind: Kind,
    /// Bus width: 2, or 6 for 5.1.
    width: usize,
    pre: Vec<Insert<'a>>,
    post: Vec<Insert<'a>>,
    /// Silent (solo-muted, or muted with nothing tapping before the mute).
    silent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RouteSpec {
    src: usize,
    tap: Tap,
    /// Send index (sends), `None` for the main output.
    send: Option<usize>,
    target: usize,
}

struct Plan<'a> {
    strips: Vec<Strip<'a>>,
    routes: Vec<RouteSpec>,
    /// The render is written out ([`crate::SourceProvider::renders_offline`]): its plug-in
    /// inserts are started offline.
    offline: bool,
}

fn inserts<'a>(track: &'a Track, post: bool) -> Vec<Insert<'a>> {
    let reads = track.mixer.mode.reads();
    track
        .effects
        .iter()
        .enumerate()
        .take(filmcraft_project::mixer::MAX_INSERTS)
        .filter(|(_, e)| e.enabled && e.post_fader == post && !e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false))
        .filter_map(|(slot, e)| mapping(&e.effect).map(|m| (slot, e, m)))
        .map(|(slot, e, map)| {
            let effect = if reads { Cow::Borrowed(e) } else { Cow::Owned(strip_keyframes(e)) };
            Insert { slot, effect, map }
        })
        .collect()
}

fn strip_keyframes(e: &EffectInstance) -> EffectInstance {
    let mut c = e.clone();
    for p in c.params.values_mut() {
        p.keyframes.clear();
    }
    c
}

impl<'a> Plan<'a> {
    fn build(seq: &'a Sequence, ovs: &HashMap<(TrackId, String), Override>) -> Plan<'a> {
        let mut strips: Vec<Strip<'a>> = Vec::new();
        for t in &seq.audio_tracks {
            strips.push(Strip {
                track: Cow::Borrowed(t),
                kind: Kind::Track,
                width: width_of(t.channels),
                pre: inserts(t, false),
                post: inserts(t, true),
                silent: false,
            });
        }
        for t in &seq.submix_tracks {
            strips.push(Strip {
                track: Cow::Borrowed(t),
                kind: Kind::Submix,
                width: width_of(t.channels),
                pre: inserts(t, false),
                post: inserts(t, true),
                silent: false,
            });
        }
        let m = seq.master_strip();
        let mw = width_of(m.channels);
        strips.push(Strip { track: Cow::Owned(m), kind: Kind::Master, width: mw, pre: Vec::new(), post: Vec::new(), silent: false });
        let mi = strips.len() - 1;
        // master inserts borrow from the sequence (same effects as the owned copy)
        {
            let reads = seq.master_mixer.mode.reads();
            let mk = |post: bool| -> Vec<Insert<'a>> {
                seq.master_effects
                    .iter()
                    .enumerate()
                    .take(filmcraft_project::mixer::MAX_INSERTS)
                    .filter(|(_, e)| e.enabled && e.post_fader == post)
                    .filter_map(|(slot, e)| {
                        mapping(&e.effect).map(|map| Insert { slot, effect: if reads { Cow::Borrowed(e) } else { Cow::Owned(strip_keyframes(e)) }, map })
                    })
                    .collect()
            };
            strips[mi].pre = mk(false);
            strips[mi].post = mk(true);
        }
        // live overrides of effect parameters
        for s in strips.iter_mut() {
            let id = s.track.id;
            for ins in s.pre.iter_mut().chain(s.post.iter_mut()) {
                let slot = ins.slot;
                // declared parameters only: a hidden flag has no lane
                let pids: Vec<String> = ins.effect.params.keys().filter(|k| ins.effect.def().is_none_or(|d| d.param(k).is_some())).cloned().collect();
                for pid in pids {
                    if let Some(o) = ovs.get(&(id, fx_lane(slot, &pid))) {
                        let e = ins.effect.to_mut();
                        if let Some(p) = e.param_mut(&pid) {
                            p.value = ParamValue::Float(o.value);
                            p.keyframes.clear();
                        }
                    }
                }
            }
        }
        // routes
        let ntr = seq.audio_tracks.len();
        let index_of = |id: TrackId| seq.submix_tracks.iter().position(|t| t.id == id).map(|i| ntr + i);
        let mut routes = Vec::new();
        for (si, s) in strips.iter().enumerate() {
            if s.kind == Kind::Master {
                continue;
            }
            // submixes may only feed submixes after them (no feedback)
            let valid = |ti: usize| s.kind == Kind::Track || ti > si;
            for (k, snd) in s.track.mixer.sends.iter().enumerate().take(filmcraft_project::mixer::MAX_SENDS) {
                if let Some(ti) = index_of(snd.target).filter(|&ti| valid(ti)) {
                    routes.push(RouteSpec { src: si, tap: if snd.pre_fader { Tap::Pre } else { Tap::Post }, send: Some(k), target: ti });
                }
            }
            let target = s.track.mixer.output.and_then(index_of).filter(|&ti| valid(ti)).unwrap_or(mi);
            routes.push(RouteSpec { src: si, tap: Tap::Out, send: None, target });
        }
        let mut plan = Plan { strips, routes, offline: false };
        plan.solo(ovs);
        plan
    }

    /// Solo-mute and static-mute pruning.
    fn solo(&mut self, ovs: &HashMap<(TrackId, String), Override>) {
        let n = self.strips.len();
        let soloed: Vec<usize> = (0..n).filter(|&i| self.strips[i].kind != Kind::Master && self.strips[i].track.solo).collect();
        if !soloed.is_empty() {
            let mut keep: HashSet<usize> = soloed.iter().copied().collect();
            keep.extend((0..n).filter(|&i| self.strips[i].kind != Kind::Master && self.strips[i].track.mixer.solo_safe));
            let seeds: Vec<usize> = keep.iter().copied().collect();
            // downstream and upstream closures
            for &s in &seeds {
                let mut stack = vec![s];
                while let Some(x) = stack.pop() {
                    for r in self.routes.iter().filter(|r| r.src == x) {
                        if keep.insert(r.target) {
                            stack.push(r.target);
                        }
                    }
                }
                let mut stack = vec![s];
                while let Some(x) = stack.pop() {
                    for r in self.routes.iter().filter(|r| r.target == x) {
                        if keep.insert(r.src) {
                            stack.push(r.src);
                        }
                    }
                }
            }
            for (i, s) in self.strips.iter_mut().enumerate() {
                if s.kind != Kind::Master && !keep.contains(&i) {
                    s.silent = true;
                }
            }
        }
        // statically muted with nothing before the mute that is heard: skip entirely
        for (i, s) in self.strips.iter_mut().enumerate() {
            let id = s.track.id;
            let mute_static = Lane::new(&s.track, id, LANE_MUTE, ovs).constant().is_some_and(|m| m >= 0.5);
            let pre_sends = self.routes.iter().any(|r| r.src == i && r.tap == Tap::Pre);
            if s.kind != Kind::Master && mute_static && !pre_sends {
                s.silent = true;
            }
        }
    }

    fn structure_hash(&self, sr: u32) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sr.hash(&mut h);
        // an offline render's graph is not shared with realtime: its plug-ins are started so, and
        // built-in effects after them (a limiter's look-ahead) hold what they put out
        self.offline.hash(&mut h);
        for s in &self.strips {
            s.track.id.hash(&mut h);
            s.kind.hash(&mut h);
            s.width.hash(&mut h);
            // a silent strip's inserts are not built: unmuted, it needs a graph that has them
            s.silent.hash(&mut h);
            for (side, v) in [(0u8, &s.pre), (1u8, &s.post)] {
                for i in v.iter() {
                    (side, i.slot, &i.effect.effect, i.map.dsp).hash(&mut h);
                    if filmcraft_project::plugin::is_plugin_id(&i.effect.effect) {
                        // a rescan may install or remove the plug-in: the graph is built again;
                        // so does another saved copy of it (other units for its values)
                        filmcraft_project::plugin::generation().hash(&mut h);
                        crate::plugins::conversion_hash(&i.effect).hash(&mut h);
                    }
                    if i.effect.effect == "convolution_reverb" {
                        i.effect.uses_convolution_room_decay().hash(&mut h);
                    }
                    if i.effect.effect == "fft_filter" {
                        i.effect.uses_linear_fft_hz().hash(&mut h);
                    }
                }
            }
        }
        self.routes.hash(&mut h);
        h.finish()
    }

    /// The key a refusal of this graph starting at `at` is remembered under: the structure and
    /// the inserts' values there (an insert's latency, which decides a refusal, may follow a
    /// setting). `None` when a value is keyframed: the refusal may not hold at another time.
    fn refusal_key(&self, structure: u64, at: Tick) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        structure.hash(&mut h);
        for i in self.strips.iter().flat_map(|s| s.pre.iter().chain(&s.post)) {
            for (id, p) in &i.effect.params {
                if !p.keyframes.is_empty() {
                    return None;
                }
                (id, p.f64_at(at).to_bits()).hash(&mut h);
            }
        }
        Some(h.finish())
    }

    /// Longest pre-roll the inserts need for a fresh graph (samples).
    fn preroll(&self, t: Tick, sr: u32) -> usize {
        let s = self.strips.iter().flat_map(|s| s.pre.iter().chain(&s.post)).map(|i| (i.map.preroll)(&i.effect, t)).fold(0.0, f64::max);
        (s.min(MAX_PREROLL_S) * sr as f64).ceil() as usize
    }
}

// ------------------------------------------------------------------------------------- state

struct DelayLine {
    /// One ring per channel (all `len` long; empty = no delay).
    buf: Vec<Vec<f32>>,
    len: usize,
    pos: usize,
}

impl DelayLine {
    fn new(len: usize, channels: usize) -> Self {
        DelayLine { buf: if len == 0 { Vec::new() } else { vec![vec![0.0; len]; channels] }, len, pos: 0 }
    }
    fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Delay `x` in place.
    fn run(&mut self, x: &mut Bus) {
        if self.len == 0 {
            return;
        }
        let n = self.len;
        let m = x.first().map_or(0, Vec::len);
        let mut pos = self.pos;
        for (ring, ch) in self.buf.iter_mut().zip(x.iter_mut()) {
            pos = self.pos;
            for s in ch.iter_mut().take(m) {
                std::mem::swap(&mut ring[pos], s);
                pos = (pos + 1) % n;
            }
        }
        self.pos = pos;
    }
    fn clear(&mut self) {
        self.buf.iter_mut().for_each(|c| c.fill(0.0));
    }
}

struct StripState {
    pre: Vec<Box<dyn AudioEffect>>,
    post: Vec<Box<dyn AudioEffect>>,
    lat_pre: usize,
    lat_post: usize,
    /// Each pre- and post-fader insert's latency as compensated (they sum to `lat_pre`,
    /// `lat_post`): an insert's automation is read that far behind the ones ahead of it.
    each_pre: Vec<usize>,
    each_post: Vec<usize>,
    /// Latency of the strip's input (bus alignment).
    in_lat: usize,
    /// Compensation delay per outgoing route (same order as the plan's routes from this strip).
    delays: Vec<DelayLine>,
    /// An insert's latency differed from `lat_pre` / `lat_post` after a block of this request
    /// (also when it changed back by the end: the blocks between were not compensated for it).
    drifted: bool,
}

struct GraphState {
    next_out: i64,
    strips: Vec<StripState>,
    latency: usize,
    /// Set when [`fit_limits`] bypassed a plug-in: the inserts' values it decided on
    /// ([`Plan::refusal_key`]; `None` when keyframed). Other values may fit, so the graph is
    /// only continued while they are the same.
    bypassed_for: Option<Option<u64>>,
}

/// The graph's state, or None when its latency or compensation delays are past the limits above.
/// `at`: the timeline time the graph starts at, whose values the inserts start with (so their
/// latency is the one of those values).
fn build_state(plan: &Plan, sr: u32, at: Tick) -> Option<GraphState> {
    let mk = |v: &[Insert], w: usize| -> Vec<Box<dyn AudioEffect>> {
        v.iter().filter_map(|i| crate::audio_fx::create_at(&i.effect, &i.map, sr, w, at, plan.offline)).collect()
    };
    let mut strips: Vec<StripState> = plan
        .strips
        .iter()
        .map(|s| {
            // a silent strip is heard nowhere: its inserts are not built, so its latency (a
            // plug-in's too) neither delays nor refuses the graph
            let (pre, post) = if s.silent { (Vec::new(), Vec::new()) } else { (mk(&s.pre, s.width), mk(&s.post, s.width)) };
            let each_pre: Vec<usize> = pre.iter().map(|d| d.latency()).collect();
            let each_post: Vec<usize> = post.iter().map(|d| d.latency()).collect();
            let (lat_pre, lat_post) = (each_pre.iter().sum(), each_post.iter().sum());
            StripState { pre, post, lat_pre, lat_post, each_pre, each_post, in_lat: 0, delays: Vec::new(), drifted: false }
        })
        .collect();
    // a hosted plug-in whose latency takes the graph past the limits is bypassed (and says so,
    // like any plug-in that did not run) rather than the whole mix being refused
    let bypassed = fit_limits(plan, &mut strips, sr)?;
    // (a plug-in its values refused, a latency its strip's width cannot have, counts too: the
    // graph is built again when they change)
    let refused = strips.iter().any(|s| s.pre.iter().chain(&s.post).any(|d| d.refused_for_values()));
    let bypassed_for = (bypassed > 0 || refused).then(|| plan.refusal_key(plan.structure_hash(sr), at));
    let tap_lat = |s: &StripState, tap: Tap| s.in_lat + if tap == Tap::Pre { s.lat_pre } else { s.lat_pre + s.lat_post };
    let delay_of = |strips: &[StripState], r: &RouteSpec| strips[r.target].in_lat - tap_lat(&strips[r.src], r.tap);
    for r in &plan.routes {
        let d = delay_of(&strips, r);
        strips[r.src].delays.push(DelayLine::new(d, plan.strips[r.target].width));
    }
    let m = strips.len() - 1;
    let latency = strips[m].in_lat + strips[m].lat_pre + strips[m].lat_post;
    Some(GraphState { next_out: 0, strips, latency, bypassed_for })
}

/// Sets each strip's input latency; false when the graph's latency or compensation delays are
/// past the limits (checked before any ring is allocated, so a refused graph costs nothing).
fn within_limits(plan: &Plan, strips: &mut [StripState], sr: u32) -> bool {
    let tap_lat = |s: &StripState, tap: Tap| s.in_lat + if tap == Tap::Pre { s.lat_pre } else { s.lat_pre + s.lat_post };
    // strips are in topological order (routes only go forward)
    let max_latency = (sr as usize).saturating_mul(MAX_GRAPH_LATENCY_S);
    for i in 0..strips.len() {
        let in_lat = plan.routes.iter().filter(|r| r.target == i).map(|r| tap_lat(&strips[r.src], r.tap)).max().unwrap_or(0);
        strips[i].in_lat = in_lat;
        if in_lat.saturating_add(strips[i].lat_pre).saturating_add(strips[i].lat_post) > max_latency {
            return false;
        }
    }
    let mut compensation = 0usize;
    for r in &plan.routes {
        let delay = strips[r.target].in_lat - tap_lat(&strips[r.src], r.tap);
        compensation = compensation.saturating_add(delay.saturating_mul(plan.strips[r.target].width));
        if compensation > MAX_COMPENSATION_SAMPLES {
            return false;
        }
    }
    true
}

/// [`within_limits`], bypassing hosted plug-ins (the one with the most latency first) while the
/// graph is past them; the number bypassed, or `None` when it still is with every plug-in
/// bypassed (built-in effects alone).
fn fit_limits(plan: &Plan, strips: &mut [StripState], sr: u32) -> Option<usize> {
    let mut bypassed = 0;
    while !within_limits(plan, strips, sr) {
        let largest = strips
            .iter()
            .enumerate()
            .flat_map(|(si, s)| {
                s.pre.iter().enumerate().map(move |(k, d)| (si, false, k, d)).chain(s.post.iter().enumerate().map(move |(k, d)| (si, true, k, d)))
            })
            .filter(|(.., d)| d.id() == "plugin" && d.passing_through().is_none() && d.latency() > 0)
            .max_by_key(|(.., d)| d.latency())
            .map(|(si, post, k, _)| (si, post, k));
        let (si, post, k) = largest?;
        let st = &mut strips[si];
        let chain = if post { &mut st.post } else { &mut st.pre };
        bypass_for_latency(chain[k].as_mut(), sr);
        st.each_pre = st.pre.iter().map(|d| d.latency()).collect();
        st.each_post = st.post.iter().map(|d| d.latency()).collect();
        st.lat_pre = st.each_pre.iter().sum();
        st.lat_post = st.each_post.iter().sum();
        bypassed += 1;
    }
    Some(bypassed)
}

/// Bypasses a hosted plug-in whose latency is past what can be compensated, saying so.
pub(crate) fn bypass_for_latency(d: &mut dyn AudioEffect, sr: u32) {
    let seconds = d.latency() as f64 / f64::from(sr.max(1));
    d.bypass(&format!("its latency ({seconds:.1} s) is more than the mix can compensate ({MAX_GRAPH_LATENCY_S} s), so it is bypassed"));
}

fn cache() -> &'static Mutex<HashMap<u64, Vec<GraphState>>> {
    static C: OnceLock<Mutex<HashMap<u64, Vec<GraphState>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Keys of graphs [`build_state`] refused (same key and sample rate: same refusal).
fn refused_graphs() -> &'static Mutex<std::collections::HashSet<u64>> {
    static R: OnceLock<Mutex<std::collections::HashSet<u64>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Total latency (samples) of the sequence's mixer graph: how far ahead of the timeline the graph
/// is read so its output lines up.
pub fn graph_latency(seq: &Sequence) -> usize {
    let plan = Plan::build(seq, &HashMap::new());
    build_state(&plan, seq.settings.sample_rate, Tick::ZERO).map_or(0, |st| st.latency)
}

// ------------------------------------------------------------------------------------- processing

/// Planar bus signal (2 or 6 channels).
type Bus = Vec<Vec<f32>>;

fn silent(w: usize, n: usize) -> Bus {
    vec![vec![0.0; n]; w]
}

/// Internal bus width of a channel format: 6 for 5.1, 2 otherwise (mono strips carry the same
/// signal on both channels).
pub fn width_of(c: AudioChannels) -> usize {
    if c == AudioChannels::Surround51 { 6 } else { 2 }
}

/// The layout a strip's signal is positioned as by the 5.1 panner.
fn source_layout(tr: &Track, width: usize) -> Layout {
    match (width, tr.channels) {
        (6, _) => Layout::Surround51,
        (_, AudioChannels::Mono) => Layout::Mono,
        _ => Layout::Stereo,
    }
}

/// Convert a strip signal to a bus width (BS.775 matrices; a mono strip upmixes to the centre).
fn convert_width(buf: &Bus, layout: Layout, to: usize) -> Bus {
    if buf.len() == to {
        return buf.clone();
    }
    let n = buf.first().map_or(0, Vec::len);
    match (layout, to) {
        (Layout::Mono, 6) => {
            let mut v = silent(6, n);
            v[chans::C] = buf[0].clone();
            v
        }
        _ => {
            let refs: Vec<&[f32]> = buf.iter().map(Vec::as_slice).collect();
            chans::convert(&refs, Layout::from_channels(buf.len()), Layout::from_channels(to), Mixdown::FrontRear)
        }
    }
}

/// Run `chain` over `buf` (input-time samples from `x0`) with parameters at content time
/// `x - lat` updated on the absolute [`PARAM_BLOCK`] grid.
/// True when an insert's latency differed from `built` (each one's, as compensated) after a
/// block: also when they changed and the total did not (the times read behind them moved).
fn run_inserts(chain: &mut [Box<dyn AudioEffect>], ins: &[Insert], buf: &mut Bus, x0: i64, lat: usize, sr: u32, built: &[usize]) -> bool {
    if chain.is_empty() {
        return false;
    }
    let mut drifted = false;
    // an insert after ones with latency hears audio that much older (and the strip's input is
    // `lat` behind): its values are those of the time it hears
    let mut behind = Vec::with_capacity(chain.len());
    let mut sum = lat as i64;
    for l in built {
        behind.push(sum);
        sum += *l as i64;
    }
    let n = buf[0].len();
    // Reapply constant settings once per request (so live edits are picked up), not at every
    // 64-sample boundary. Animated inserts keep the absolute-grid evaluation below.
    let refresh: Vec<bool> = ins
        .iter()
        .map(|e| {
            !matches!(e.effect.effect.as_str(), "parametric_eq" | "dynamics" | "studio_reverb") || e.effect.params.values().any(|p| !p.keyframes.is_empty())
        })
        .collect();
    let mut i = 0usize;
    while i < n {
        let pos = x0 + i as i64;
        // the grid in each insert's own time (what it hears, after the latency ahead of it): a
        // piece ends where any insert's grid block does
        let end = behind.iter().map(|back| (((pos - back).div_euclid(PARAM_BLOCK) + 1) * PARAM_BLOCK + back - x0) as usize).min().unwrap_or(n).min(n);
        for (((d, e), refresh), back) in chain.iter_mut().zip(ins).zip(&refresh).zip(&behind) {
            // parameters of the whole grid block (also when a request starts mid-block)
            if i == 0 || (*refresh && (pos - back).rem_euclid(PARAM_BLOCK) == 0) {
                let t = (pos - back).div_euclid(PARAM_BLOCK) * PARAM_BLOCK;
                (e.map.apply)(d.as_mut(), &e.effect, Tick::from_units(t, sr as i64));
            }
        }
        let mut ch: Vec<&mut [f32]> = buf.iter_mut().map(|c| &mut c[i..end]).collect();
        for d in chain.iter_mut() {
            d.process(&mut ch);
        }
        drifted |= chain.iter().zip(built).any(|(d, l)| d.latency() != *l);
        i = end;
    }
    drifted
}

/// Multiply by a per-sample (or constant) gain pair.
fn apply_gain(buf: &mut Bus, g: Option<f32>, per: &[f32]) {
    match g {
        Some(1.0) => {}
        Some(g) => {
            for c in buf.iter_mut() {
                for s in c.iter_mut() {
                    *s *= g;
                }
            }
        }
        None => {
            for c in buf.iter_mut() {
                for (s, g) in c.iter_mut().zip(per) {
                    *s *= g;
                }
            }
        }
    }
}

/// Apply a pan/balance lane (values −100 … 100) with `law`.
fn apply_pan(buf: &mut Bus, lane: &Lane, c0: i64, sr: u32, law: fn(f32) -> (f32, f32), scratch: &mut [f32]) {
    match lane.fill(c0, sr, scratch, |v| v as f32) {
        Some(p) => {
            let (gl, gr) = law(p / 100.0);
            if gl != 1.0 || gr != 1.0 {
                buf[0].iter_mut().for_each(|s| *s *= gl);
                buf[1].iter_mut().for_each(|s| *s *= gr);
            }
        }
        None => {
            for (i, p) in scratch.iter().enumerate() {
                let (gl, gr) = law(p / 100.0);
                buf[0][i] *= gl;
                buf[1][i] *= gr;
            }
        }
    }
}

struct StripOut {
    /// (route index in the plan, delayed signal at the target's width)
    routes: Vec<(usize, Bus)>,
    meter: Vec<f32>,
    /// Final signal (Mix only).
    out: Option<Bus>,
}

/// The 5.1 panner of a strip feeding a 5.1 bus: `buf` (the strip's width) → 6 channels.
fn pan51(buf: &Bus, layout: Layout, tr: &Track, id: TrackId, ovs: &HashMap<(TrackId, String), Override>, c0: i64, sr: u32) -> Bus {
    let n = buf.first().map_or(0, Vec::len);
    let lanes = [LANE_PAN51_X, LANE_PAN51_Y, LANE_PAN51_CENTER, LANE_PAN51_LFE].map(|k| Lane::new(tr, id, k, ovs));
    let input: Vec<&[f32]> = if layout == Layout::Mono { vec![buf[0].as_slice()] } else { buf.iter().map(Vec::as_slice).collect() };
    let pan = |v: [f64; 4]| Pan51 { x: (v[0] / 100.0) as f32, y: (v[1] / 100.0) as f32, center: (v[2] / 100.0) as f32, lfe: db_gain(v[3]) };
    let consts: Vec<Option<f64>> = lanes.iter().map(Lane::constant).collect();
    if consts.iter().all(Option::is_some) {
        let m = chans::pan51_matrix(layout, pan([0, 1, 2, 3].map(|i| consts[i].unwrap_or(0.0))));
        return chans::apply_matrix(&m, &input);
    }
    let mut out = silent(6, n);
    for i in 0..n {
        let t = Tick::from_units(c0 + i as i64, sr as i64);
        let m = chans::pan51_matrix(layout, pan([0, 1, 2, 3].map(|k| consts[k].unwrap_or_else(|| lanes[k].at(t)))));
        for (o, row) in m.iter().enumerate() {
            let mut acc = 0.0f32;
            for (g, x) in row.iter().zip(&input) {
                acc += g * x[i];
            }
            out[o][i] = acc;
        }
    }
    out
}

/// Where in time a strip is run: first sample, samples to skip, sample rate and live overrides.
struct StripRun<'a> {
    x0: i64,
    skip: usize,
    sr: u32,
    ovs: &'a HashMap<(TrackId, String), Override>,
    /// The render served: told about inserts that passed audio through.
    sources: &'a dyn SourceProvider,
}

fn run_strip(plan: &Plan, si: usize, st: &mut StripState, mut buf: Bus, run: StripRun<'_>) -> StripOut {
    let StripRun { x0, skip, sr, ovs, sources } = run;
    let s = &plan.strips[si];
    let tr: &Track = &s.track;
    let id = tr.id;
    let n = buf[0].len();
    let my_routes: Vec<(usize, &RouteSpec)> = plan.routes.iter().enumerate().filter(|(_, r)| r.src == si).collect();
    let mut outs: Vec<(usize, Bus)> = Vec::new();
    let mut scratch = vec![0f32; n];
    // input map / mono fold (tracks; stereo-wide strips only)
    let mono = tr.channels == AudioChannels::Mono;
    let layout = source_layout(tr, s.width);
    if s.kind != Kind::Master && buf.len() == 2 {
        let (l, r) = buf.split_at_mut(1);
        let (l, r) = (&mut l[0], &mut r[0]);
        match tr.mixer.input_map {
            InputMap::Stereo => {}
            InputMap::Left => r.copy_from_slice(l),
            InputMap::Right => l.copy_from_slice(r),
            InputMap::Swap => std::mem::swap(l, r),
            InputMap::Mono => {
                for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                    let m = (*a + *b) * 0.5;
                    *a = m;
                    *b = m;
                }
            }
        }
        if mono && tr.mixer.input_map != InputMap::Mono {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                let m = (*a + *b) * 0.5;
                *a = m;
                *b = m;
            }
        }
    }
    let lat_a = st.in_lat;
    st.drifted |= run_inserts(&mut st.pre, &s.pre, &mut buf, x0, lat_a, sr, &st.each_pre);
    crate::plugins::report_pass_throughs(&mut st.pre, sources);
    let lat_b = st.in_lat + st.lat_pre;
    let c_b = x0 - lat_b as i64;
    let send = |tap: Tap, buf: &Bus, c0: i64, scratch: &mut [f32], st: &mut StripState, outs: &mut Vec<(usize, Bus)>| {
        for (k, (ri, r)) in my_routes.iter().enumerate() {
            if r.tap != tap {
                continue;
            }
            let tw = plan.strips[r.target].width;
            let mut sig = buf.clone();
            if let Some(si) = r.send {
                let snd = &tr.mixer.sends[si];
                if snd.muted {
                    sig = silent(tw, n);
                } else {
                    let lane = Lane::new(tr, id, &send_lane(si), ovs);
                    let g = lane.fill(c0, sr, scratch, db_gain);
                    apply_gain(&mut sig, g, scratch);
                    sig = convert_width(&sig, layout, tw);
                    let (gl, gr) = balance((snd.pan / 100.0) as f32);
                    if tw == 2 && (gl != 1.0 || gr != 1.0) {
                        sig[0].iter_mut().for_each(|x| *x *= gl);
                        sig[1].iter_mut().for_each(|x| *x *= gr);
                    }
                }
            }
            st.delays[k].run(&mut sig);
            outs.push((*ri, sig));
        }
    };
    send(Tap::Pre, &buf, c_b, &mut scratch, st, &mut outs);
    // mute → fader
    let mute = Lane::new(tr, id, LANE_MUTE, ovs);
    match mute.fill(c_b, sr, &mut scratch, |m| if m >= 0.5 { 0.0 } else { 1.0 }) {
        Some(g) => apply_gain(&mut buf, Some(g), &[]),
        None => apply_gain(&mut buf, None, &scratch),
    }
    let vol = Lane::new(tr, id, LANE_VOLUME, ovs);
    let g = vol.fill(c_b, sr, &mut scratch, db_gain);
    apply_gain(&mut buf, g, &scratch);
    let meter: Vec<f32> = buf.iter().map(|c| c[skip.min(n)..].iter().fold(0f32, |a, x| a.max(x.abs()))).collect();
    st.drifted |= run_inserts(&mut st.post, &s.post, &mut buf, x0, lat_b, sr, &st.each_post);
    crate::plugins::report_pass_throughs(&mut st.post, sources);
    let lat_c = lat_b + st.lat_post;
    let c_c = x0 - lat_c as i64;
    send(Tap::Post, &buf, c_c, &mut scratch, st, &mut outs);
    if s.kind == Kind::Master {
        return StripOut { routes: outs, meter, out: Some(buf) };
    }
    let out_w = my_routes.iter().find(|(_, r)| r.tap == Tap::Out).map(|(_, r)| plan.strips[r.target].width).unwrap_or(2);
    if out_w == 6 {
        buf = pan51(&buf, layout, tr, id, ovs, c_c, sr);
    } else {
        if buf.len() != 2 {
            buf = convert_width(&buf, layout, 2);
        }
        let pan = Lane::new(tr, id, LANE_PAN, ovs);
        apply_pan(&mut buf, &pan, c_c, sr, if mono { pan_law_mono } else { balance }, &mut scratch);
    }
    send(Tap::Out, &buf, c_c, &mut scratch, st, &mut outs);
    StripOut { routes: outs, meter, out: None }
}

/// Mix `frames` samples of the sequence starting at sample `start` through the mixer graph, at the
/// Mix's width (2 channels, or 6 in L, R, C, LFE, Ls, Rs order for a 5.1 Mix). `live` adds the UI's
/// held controls and receives the meters.
pub fn mix_graph(project: &Project, seq: &Sequence, start: i64, frames: usize, sources: &dyn SourceProvider, live: Option<&LiveMix>) -> AudioBuffer {
    // The desktop mix-ahead thread must not queue its track work behind video
    // renders (e.g. opacity masks). Nested mixes inherit this pool too. Leave
    // offline work on the caller's pool and web playback on its single thread.
    #[cfg(not(target_arch = "wasm32"))]
    if live.is_some() {
        static PLAYBACK: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
        let pool = PLAYBACK.get_or_init(|| {
            // Share a bounded pair of workers across plays, including scrubbing.
            rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .thread_name(|i| format!("filmcraft-audio-track-{i}"))
                .build()
                .inspect_err(|e| log::warn!("Live mixer using shared workers: {e}"))
                .ok()
        });
        if let Some(pool) = pool {
            return pool.install(|| mix_graph_at(project, seq, start, frames, sources, live, 0));
        }
    }
    mix_graph_at(project, seq, start, frames, sources, live, 0)
}

/// [`mix_graph`] for a sequence `depth` nests down from the one being mixed (see
/// [`crate::MAX_NEST_DEPTH`]).
pub(crate) fn mix_graph_at(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    live: Option<&LiveMix>,
    depth: u32,
) -> AudioBuffer {
    mix_graph_try(project, seq, start, frames, sources, live, depth, true)
}

/// [`mix_graph_at`]. An insert whose latency changed during the request leaves its samples
/// misaligned with the compensation the graph was built for: the request is mixed again by a
/// graph built for the new latencies, once. What the render is told about plug-ins comes from the
/// attempt whose audio is returned; when the latency changed in the second attempt too, its
/// plug-ins are reported out of sync ([`crate::plugins::OUT_OF_SYNC`]).
#[allow(clippy::too_many_arguments)]
fn mix_graph_try(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    live: Option<&LiveMix>,
    depth: u32,
    continue_cached: bool,
) -> AudioBuffer {
    if !continue_cached {
        // (a second attempt always returns its audio)
        let sr = crate::audio::bounded_sample_rate(seq.settings.sample_rate);
        return mix_graph_once(project, seq, start, frames, sources, live, depth, false).unwrap_or_else(|| AudioBuffer::silence(sr, 2, frames));
    }
    let held = crate::plugins::Deferred::new(sources);
    match mix_graph_once(project, seq, start, frames, &held, live, depth, true) {
        Some(out) => {
            held.commit();
            out
        }
        None => mix_graph_try(project, seq, start, frames, sources, live, depth, false),
    }
}

/// One attempt of [`mix_graph_try`]; `continue_cached`: a cached graph may continue the request
/// (false: a graph is built for it). `None`: an insert's latency changed during this first
/// attempt, which is to be mixed again.
#[allow(clippy::too_many_arguments)]
fn mix_graph_once(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    live: Option<&LiveMix>,
    depth: u32,
    continue_cached: bool,
) -> Option<AudioBuffer> {
    // the same bounded clock `audio::nested_mix` sizes its requests with: a damaged rate (1 Hz)
    // would otherwise multiply every nested request by the clamp at each level
    let sr = crate::audio::bounded_sample_rate(seq.settings.sample_rate);
    let ovs = live.filter(|l| l.is_active()).map(LiveMix::overrides).unwrap_or_default();
    let mut plan = Plan::build(seq, &ovs);
    plan.offline = sources.renders_offline();
    let key = plan.structure_hash(sr);
    let taken = if continue_cached {
        let mut c = lock(cache());
        c.get_mut(&key).and_then(|v| v.iter().position(|g| g.next_out == start).map(|i| v.swap_remove(i)))
    } else {
        None
    };
    // a graph that bypassed a plug-in for its latency continues only while the values it decided
    // on hold: another setting may fit the limits, and the plug-in then runs again
    let taken = taken.filter(|g| g.bypassed_for.is_none_or(|v| v.is_some() && v == plan.refusal_key(key, Tick::from_units(start, sr as i64))));
    let (mut st, skip) = match taken {
        Some(st) => (st, 0usize),
        None => {
            // refused: silence in the Mix's own width (6 channels for a 5.1 Mix)
            let refused = || AudioBuffer::silence(sr, plan.strips.last().map_or(2, |s| s.width), frames);
            // a refused graph is remembered by its structure and its inserts' values, so every
            // block does not rebuild all its DSP states to refuse it again, while a changed
            // setting (another latency) is tried again
            let at = Tick::from_units(start, sr as i64);
            let refusal = plan.refusal_key(key, at);
            // the plug-in inserts of a refused graph did not run: the render is told
            let report =
                || crate::plugins::report_refused(plan.strips.iter().flat_map(|s| s.pre.iter().chain(&s.post)).map(|i| i.effect.effect.as_str()), sources);
            if refusal.is_some_and(|k| lock(refused_graphs()).contains(&k)) {
                report();
                return Some(refused());
            }
            let Some(st) = build_state(&plan, sr, at) else {
                if let Some(k) = refusal {
                    let mut r = lock(refused_graphs());
                    if r.len() >= 64 {
                        r.clear();
                    }
                    r.insert(k);
                }
                report();
                return Some(refused());
            };
            // a plug-in insert's tail comes on top of the graph's latency, as in a clip's chain
            let tail = st.strips.iter().flat_map(|s| s.pre.iter().chain(&s.post)).map(|d| d.tail()).max().filter(|&t| t > 0);
            let pre = plan.preroll(Tick::from_units(start, sr as i64), sr).max(st.latency).max(tail.map_or(0, |t| t.saturating_add(st.latency)));
            (st, pre)
        }
    };
    let lat = st.latency as i64;
    let x0 = start + lat - skip as i64;
    let total = skip + frames;
    let ns = plan.strips.len();
    let mut bus: Vec<Option<Bus>> = (0..ns).map(|_| None).collect();
    let mut meters: Vec<(TrackId, Vec<f32>)> = Vec::new();
    let range = filmcraft_time::TimeRange::from_bounds(Tick::from_units(x0, sr as i64), Tick::from_units(x0 + total as i64, sr as i64));
    // tracks: independent, in parallel
    let ntr = plan.strips.iter().take_while(|s| s.kind == Kind::Track).count();
    let (track_states, rest) = st.strips.split_at_mut(ntr);
    let track_outs: Vec<Option<StripOut>> = track_states
        .par_iter_mut()
        .enumerate()
        .map(|(si, ss)| {
            let s = &plan.strips[si];
            if s.silent {
                ss.delays.iter_mut().for_each(DelayLine::clear);
                return None;
            }
            let has_clips = s.track.items.iter().any(|i| i.enabled && i.range().overlaps(&range));
            if !has_clips && s.pre.is_empty() && s.post.is_empty() && ss.delays.iter().all(DelayLine::is_empty) {
                return None;
            }
            let input = if has_clips {
                let mut v = track_input_at(project, &s.track, crate::audio::Window { start: x0, frames: total, sr }, sources, &ovs, depth).channels;
                v.resize(s.width, vec![0.0; total]);
                v
            } else {
                silent(s.width, total)
            };
            Some(run_strip(&plan, si, ss, input, StripRun { x0, skip, sr, ovs: &ovs, sources }))
        })
        .collect();
    let deliver = |o: StripOut, si: usize, bus: &mut Vec<Option<Bus>>, meters: &mut Vec<(TrackId, Vec<f32>)>| {
        meters.push((plan.strips[si].track.id, o.meter));
        for (ri, sig) in o.routes {
            let t = plan.routes[ri].target;
            let b = bus[t].get_or_insert_with(|| silent(plan.strips[t].width, total));
            for (bc, sc) in b.iter_mut().zip(&sig) {
                for (d, s) in bc.iter_mut().zip(sc) {
                    *d += *s;
                }
            }
        }
        o.out
    };
    for (si, o) in track_outs.into_iter().enumerate() {
        if let Some(o) = o {
            deliver(o, si, &mut bus, &mut meters);
        }
    }
    // submixes in order, then the Mix
    let mut out = silent(plan.strips[ns - 1].width, total);
    for (k, ss) in rest.iter_mut().enumerate() {
        let si = ntr + k;
        let s = &plan.strips[si];
        if s.silent {
            ss.delays.iter_mut().for_each(DelayLine::clear);
            continue;
        }
        let input = bus[si].take().unwrap_or_else(|| silent(s.width, total));
        let o = run_strip(&plan, si, ss, input, StripRun { x0, skip, sr, ovs: &ovs, sources });
        if let Some(fin) = deliver(o, si, &mut bus, &mut meters) {
            out = fin;
        }
    }
    st.next_out = start + frames as i64;
    // an insert whose latency changed (a setting, a restart) is compensated anew: the request is
    // mixed again (once) and the graph is built again, with routes and read-ahead for the new
    // latencies
    let latency_changed = st.strips.iter().any(|s| s.drifted);
    if latency_changed && continue_cached {
        return None;
    }
    if latency_changed {
        // changed again in the attempt made for it: returned, but said to be out of sync
        for s in &st.strips {
            if s.drifted {
                crate::plugins::report_out_of_sync(&s.pre, sources);
                crate::plugins::report_out_of_sync(&s.post, sources);
            }
        }
    } else {
        let mut c = lock(cache());
        let v = c.entry(key).or_default();
        v.push(st);
        if v.len() > 4 {
            v.remove(0);
        }
        if c.len() > 64 {
            c.clear();
        }
    }
    if let Some(l) = live {
        l.post_meters(&meters);
    }
    Some(AudioBuffer { sample_rate: sr, channels: out.into_iter().map(|c| c[skip..].to_vec()).collect() })
}

#[cfg(test)]
mod refusal_tests {
    use filmcraft_project::{ParamValue, Project, SequenceSettings};
    use filmcraft_time::Tick;

    use super::Plan;

    #[test]
    fn a_refusal_is_remembered_for_the_values_that_caused_it() {
        let mut p = Project::new("refusals");
        let seq = p.new_sequence("s", SequenceSettings::default(), 0, 1, None);
        let mut lim = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        let key = |p: &Project| {
            let plan = Plan::build(p.sequence(seq).unwrap(), &Default::default());
            let structure = plan.structure_hash(48_000);
            (structure, plan.refusal_key(structure, Tick::ZERO))
        };
        lim.param_mut("lookahead").unwrap().value = ParamValue::Float(2.0);
        p.sequence_mut(seq).unwrap().audio_tracks[0].effects.push(lim.clone());
        let (structure, two) = key(&p);
        lim.param_mut("lookahead").unwrap().value = ParamValue::Float(4.0);
        p.sequence_mut(seq).unwrap().audio_tracks[0].effects[0] = lim.clone();
        let (same_structure, four) = key(&p);
        assert_eq!(structure, same_structure, "a value is not part of the structure");
        assert!(two.is_some() && two != four, "another value (another latency) is tried again");
        lim.param_mut("lookahead").unwrap().keyframes =
            vec![filmcraft_project::Keyframe::new(Tick::ZERO, ParamValue::Float(1.0)), filmcraft_project::Keyframe::new(Tick(1), ParamValue::Float(2.0))];
        p.sequence_mut(seq).unwrap().audio_tracks[0].effects[0] = lim;
        assert_eq!(key(&p).1, None, "a keyframed value is not remembered at all");
    }

    #[test]
    fn a_graph_for_another_saved_copy_of_a_plugin_is_built_again() {
        use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
        let number = |display: Vec<f64>| PluginParam {
            id: "0".into(),
            name: "Gain".into(),
            min: 0.0,
            max: 1.0,
            default: 0.5,
            kind: PluginParamKind::Number { unit: "dB".into(), integer: false },
            display,
        };
        let saved = |display: Vec<f64>| PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "mixer.conversion.test".into(),
            name: "Conversion".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/conversion.clap".into(),
            params: vec![number(display)],
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        let (a, b) = (saved(vec![-24.0, 12.0]), saved(vec![-48.0, 6.0]));
        filmcraft_project::plugin::remember(&a);
        let mut p = Project::new("conversions");
        let seq = p.new_sequence("s", SequenceSettings::default(), 0, 1, None);
        let mut e = filmcraft_project::find_effect(&a.effect_id()).unwrap().instance();
        let mut structure = |d: &PluginDescriptor| {
            e.plugin = Some(Box::new(d.clone()));
            p.sequence_mut(seq).unwrap().audio_tracks[0].effects = vec![e.clone()];
            Plan::build(p.sequence(seq).unwrap(), &Default::default()).structure_hash(48_000)
        };
        let (ha, hb) = (structure(&a), structure(&b));
        assert_ne!(ha, hb, "other saved units, another graph");
        assert_eq!(ha, structure(&a));
    }

    #[test]
    fn two_inserts_trading_latency_count_as_a_drift_though_the_total_holds() {
        use crate::audio_fx::tests::Shifts;
        let mut chain: Vec<Box<dyn filmcraft_audio_dsp::AudioEffect>> = vec![Box::new(Shifts(0, 16, false)), Box::new(Shifts(16, 0, false))];
        let mut buf: super::Bus = vec![vec![0.0; 256]; 2];
        assert!(super::run_inserts(&mut chain, &[], &mut buf, 0, 0, 48_000, &[0, 16]));
        let mut chain: Vec<Box<dyn filmcraft_audio_dsp::AudioEffect>> = vec![Box::new(Shifts(0, 0, false)), Box::new(Shifts(16, 16, false))];
        assert!(!super::run_inserts(&mut chain, &[], &mut buf, 0, 0, 48_000, &[0, 16]));
    }

    thread_local! {
        static APPLIED: std::cell::RefCell<Vec<Tick>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    #[test]
    fn an_insert_behind_the_strips_latency_reads_its_values_on_the_grid_of_what_it_hears() {
        fn record(_: &mut dyn filmcraft_audio_dsp::AudioEffect, _: &filmcraft_project::EffectInstance, t: Tick) {
            APPLIED.with(|a| a.borrow_mut().push(t));
        }
        let e = filmcraft_project::find_effect("invert").unwrap().instance();
        let ins =
            [super::Insert { slot: 0, effect: std::borrow::Cow::Owned(e), map: crate::audio_fx::Mapping { dsp: "gain", preroll: |_, _| 0.0, apply: record } }];
        let mut chain: Vec<Box<dyn filmcraft_audio_dsp::AudioEffect>> = vec![Box::new(crate::audio_fx::tests::Shifts(0, 0, false))];
        // the strip's input is 32 behind: buffer sample 96 is content sample 64, a grid boundary
        let mut buf: super::Bus = vec![vec![0.0; 128]; 2];
        APPLIED.with(|a| a.borrow_mut().clear());
        super::run_inserts(&mut chain, &ins, &mut buf, 64, 32, 48_000, &[0]);
        let got = APPLIED.with(|a| a.borrow().clone());
        // (content 32..160: grid blocks 0, 64 and 128, changing at buffer samples 96 and 160)
        assert_eq!(got, [0, 64, 128].map(|t| Tick::from_units(t, 48_000)).to_vec());
    }

    /// A hosted plug-in stand-in with a fixed latency, which can be bypassed.
    struct Late(usize, Option<String>);

    impl filmcraft_audio_dsp::AudioEffect for Late {
        fn id(&self) -> &'static str {
            "plugin"
        }
        fn params(&self) -> &'static [filmcraft_audio_dsp::ParamSpec] {
            &[]
        }
        fn set_param(&mut self, _: &str, _: f32) -> bool {
            false
        }
        fn param(&self, _: &str) -> Option<f32> {
            None
        }
        fn reset(&mut self) {}
        fn process(&mut self, _: &mut [&mut [f32]]) {}
        fn latency(&self) -> usize {
            if self.1.is_some() { 0 } else { self.0 }
        }
        fn passing_through(&self) -> Option<(&str, &str)> {
            self.1.as_deref().map(|w| ("plugin:test", w))
        }
        fn bypass(&mut self, why: &str) -> bool {
            self.1 = Some(why.to_string());
            true
        }
    }

    #[test]
    fn a_plugin_the_mix_cannot_compensate_is_bypassed_not_the_whole_mix_refused() {
        let mut p = Project::new("budget");
        let seq = p.new_sequence("s", SequenceSettings::default(), 0, 2, None);
        let plan = Plan::build(p.sequence(seq).unwrap(), &Default::default());
        let sr = 48_000u32;
        let mut strips: Vec<super::StripState> = plan
            .strips
            .iter()
            .map(|_| super::StripState {
                pre: Vec::new(),
                post: Vec::new(),
                lat_pre: 0,
                lat_post: 0,
                each_pre: Vec::new(),
                each_post: Vec::new(),
                in_lat: 0,
                delays: Vec::new(),
                drifted: false,
            })
            .collect();
        // eleven seconds on A1 (past the ten the mix compensates), a millisecond on A2
        strips[0].pre.push(Box::new(Late(11 * sr as usize, None)));
        strips[0].lat_pre = 11 * sr as usize;
        strips[1].pre.push(Box::new(Late(48, None)));
        strips[1].lat_pre = 48;
        assert!(!super::within_limits(&plan, &mut strips, sr));
        assert_eq!(super::fit_limits(&plan, &mut strips, sr), Some(1), "the mix is kept");
        let why = strips[0].pre[0].passing_through().map(|(_, w)| w.to_string());
        assert!(why.as_deref().is_some_and(|w| w.contains("bypassed")), "{why:?}");
        assert!(strips[1].pre[0].passing_through().is_none(), "only the plug-in past the limit");
        assert_eq!((strips[0].lat_pre, strips[1].lat_pre), (0, 48));
    }
}
