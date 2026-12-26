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
//!   tails and the graph latency. With a Ducking a render continues a state only when what the
//!   Ducking listens to is still the same; playback continues it through an edit, without a jump.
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
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_audio_dsp::AudioEffect;
use filmcraft_audio_dsp::channels::{self as chans, Layout, Mixdown, Pan51};
use filmcraft_frame::AudioBuffer;
use filmcraft_project::mixer::{
    DUCKING_EFFECT, LANE_MUTE, LANE_PAN, LANE_PAN51_CENTER, LANE_PAN51_LFE, LANE_PAN51_X, LANE_PAN51_Y, LANE_VOLUME, ducking_listen, fx_lane, send_lane,
};
use filmcraft_project::{AudioChannels, EffectInstance, InputMap, Param, ParamValue, Project, Sequence, Track, TrackId};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::SourceProvider;
use crate::audio::{MixScope, Window, pan_gains, track_input_at};
use crate::audio_fx::{DUCKED_STATES, Mapping, duck_number, mapping};
use crate::preview::{Fnv128, hash_listened};

/// Strip id of the Mix (master) track in [`LiveMix`] and commands.
pub const MASTER: TrackId = filmcraft_project::mixer::MASTER_STRIP;
/// Effect parameters update on this absolute sample grid.
pub const PARAM_BLOCK: i64 = 64;
/// Longest pre-roll for a fresh graph (seconds).
const MAX_PREROLL_S: f64 = 3.0;

/// Most latency (seconds) the inserts of one graph may add up to, and most samples its route
/// compensation delays may hold together. Real graphs are milliseconds; a project can chain
/// thousands of latency-bearing inserts, each with its own delay ring and warm-up window.
const MAX_GRAPH_LATENCY_S: usize = 10;
const MAX_COMPENSATION_SAMPLES: usize = 1 << 25;

// ------------------------------------------------------------------------------------- live state

/// A control held (or just released) on the mixer while playing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Override {
    pub value: f64,
    /// Released at `.0`; the value ramps back to the automation over `.1` (Touch).
    pub release: Option<(Tick, Tick)>,
}

/// Whether `track` is silent for the whole mix, `live` being its held Mute if any: Mute on and no Mute automation read,
/// or a live Mute held on. A track muted only for a while (Mute automation in a reading mode, a released live Mute) can
/// still sound. A Ducking does not listen to a track muted throughout; the mixer, `mixer.inspect` and the Audio Track
/// Mixer all use this one test.
pub fn muted_throughout(track: &Track, live: Option<Override>) -> bool {
    match live {
        Some(Override { value, release: None }) => value >= 0.5,
        Some(_) => false,
        None => track.muted && !(track.mixer.mode.reads() && track.lane(LANE_MUTE).is_some_and(Param::is_animated)),
    }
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
    /// Ducking only: what it listens to.
    key: Option<KeyTap>,
}

/// The key of a Ducking insert: the level of other tracks' clips, read ahead of the sound it turns down.
struct KeyTap {
    /// The listened tracks, as indexes into the sequence's audio tracks: the ones that exist, are not the
    /// insert's own strip and are not muted.
    tracks: Vec<usize>,
    /// The effect's plain Attack (ms): the key is read this far ahead, so the sound is down when the voice starts
    /// and no strip is delayed. The ducker counts its attack from the same value.
    attack_ms: f32,
}

/// The key of a tap for `frames` samples from timeline sample `start`: one level per sample.
type KeyFn<'a> = dyn Fn(&KeyTap, i64, usize) -> Vec<f32> + Sync + 'a;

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
            Insert { slot, effect, map, key: None }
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
                        mapping(&e.effect).map(|map| Insert {
                            slot,
                            effect: if reads { Cow::Borrowed(e) } else { Cow::Owned(strip_keyframes(e)) },
                            map,
                            key: None,
                        })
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
        // what each Ducking listens to (after the live overrides, so a held Attack is the one in use). A track muted
        // throughout is not listened to; one muted for a while is, and its key is silenced while it is muted
        // (`mix_graph_at`). Only a Ducking asks, so a mix without one reads no Mute lanes for it.
        let has_ducking = strips.iter().any(|s| s.pre.iter().chain(s.post.iter()).any(|i| i.effect.effect == DUCKING_EFFECT));
        let muted: Vec<bool> = if has_ducking {
            seq.audio_tracks.iter().map(|t| muted_throughout(t, ovs.get(&(t.id, LANE_MUTE.to_string())).copied())).collect()
        } else {
            Vec::new()
        };
        for (si, s) in strips.iter_mut().enumerate() {
            for ins in s.pre.iter_mut().chain(s.post.iter_mut()).filter(|i| i.effect.effect == DUCKING_EFFECT) {
                let tracks = ducking_listen(&ins.effect)
                    .into_iter()
                    .filter_map(|id| seq.audio_tracks.iter().position(|t| t.id == id))
                    .filter(|&ti| ti != si && !muted[ti])
                    .collect();
                ins.key = Some(KeyTap { tracks, attack_ms: duck_number(&ins.effect, "attack") });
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
        let mut plan = Plan { strips, routes };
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
        for s in &self.strips {
            s.track.id.hash(&mut h);
            s.kind.hash(&mut h);
            s.width.hash(&mut h);
            for (side, v) in [(0u8, &s.pre), (1u8, &s.post)] {
                for i in v.iter() {
                    (side, i.slot, &i.effect.effect, i.map.dsp).hash(&mut h);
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

    /// Whether a Ducking has a track to listen to.
    fn ducks(&self) -> bool {
        self.strips.iter().flat_map(|s| s.pre.iter().chain(&s.post)).any(|i| i.key.as_ref().is_some_and(|k| !k.tracks.is_empty()))
    }

    /// What a state whose Duckings have read their keys up to about sample `to` depends on: their settings, and what
    /// sounds on the tracks they listen to in the last seconds before that (a ducker's level depends on no more than
    /// the longest pre-roll). `None` for playback, which goes on through edits, so no render may take its state.
    /// Without a Ducking always the same.
    fn heard(&self, project: &Project, seq: &Sequence, to: i64, sr: u32, live: bool) -> Option<u128> {
        let mut h = Fnv128::new();
        let mut listened = BTreeSet::new();
        let mut ducking = false;
        for (si, s) in self.strips.iter().enumerate() {
            for (i, tap) in s.pre.iter().chain(&s.post).filter_map(|i| Some((i, i.key.as_ref()?))) {
                if live {
                    return None;
                }
                ducking = true;
                h.json(&(si, i.slot, &i.effect.params, &tap.tracks));
                listened.extend(tap.tracks.iter().copied());
            }
        }
        if !ducking {
            return Some(0);
        }
        let ahead = filmcraft_audio_dsp::ducking::lookahead_samples(filmcraft_audio_dsp::ducking::ATTACK_MS.1, sr as f32) as i64;
        let back = (MAX_PREROLL_S * sr as f64).ceil() as i64;
        let range = filmcraft_time::TimeRange::from_bounds(Tick::from_units(to - back, sr as i64), Tick::from_units(to + ahead, sr as i64));
        for (ti, tr) in listened.into_iter().filter_map(|ti| Some((ti, seq.audio_tracks.get(ti)?))) {
            h.json(&(tr.channels, tr.muted, tr.mixer.mode, tr.mixer.input_map, tr.lane(LANE_MUTE)));
            hash_listened(&mut h, project, (ti, tr), Some(range));
        }
        Some(h.value())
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
    /// Latency of the strip's input (bus alignment).
    in_lat: usize,
    /// Compensation delay per outgoing route (same order as the plan's routes from this strip).
    delays: Vec<DelayLine>,
}

struct GraphState {
    next_out: i64,
    /// [`Plan::heard`] at `next_out`.
    heard: Option<u128>,
    strips: Vec<StripState>,
    latency: usize,
}

/// The graph's state, or None when its latency or compensation delays are past the limits above.
fn build_state(plan: &Plan, sr: u32) -> Option<GraphState> {
    let mk = |v: &[Insert], w: usize| -> Vec<Box<dyn AudioEffect>> {
        v.iter().filter_map(|i| filmcraft_audio_dsp::create_effect(i.map.dsp, sr as f32, w)).collect()
    };
    let mut strips: Vec<StripState> = plan
        .strips
        .iter()
        .map(|s| {
            let pre = mk(&s.pre, s.width);
            let post = mk(&s.post, s.width);
            let lat_pre = pre.iter().map(|d| d.latency()).sum();
            let lat_post = post.iter().map(|d| d.latency()).sum();
            StripState { pre, post, lat_pre, lat_post, in_lat: 0, delays: Vec::new() }
        })
        .collect();
    let tap_lat = |s: &StripState, tap: Tap| s.in_lat + if tap == Tap::Pre { s.lat_pre } else { s.lat_pre + s.lat_post };
    // strips are in topological order (routes only go forward)
    let max_latency = (sr as usize).saturating_mul(MAX_GRAPH_LATENCY_S);
    for i in 0..strips.len() {
        let in_lat = plan.routes.iter().filter(|r| r.target == i).map(|r| tap_lat(&strips[r.src], r.tap)).max().unwrap_or(0);
        strips[i].in_lat = in_lat;
        if in_lat.saturating_add(strips[i].lat_pre).saturating_add(strips[i].lat_post) > max_latency {
            return None;
        }
    }
    // the whole compensation is checked before any ring is allocated, so a refused graph costs nothing
    let delay_of = |strips: &[StripState], r: &RouteSpec| strips[r.target].in_lat - tap_lat(&strips[r.src], r.tap);
    let mut compensation = 0usize;
    for r in &plan.routes {
        compensation = compensation.saturating_add(delay_of(&strips, r).saturating_mul(plan.strips[r.target].width));
        if compensation > MAX_COMPENSATION_SAMPLES {
            return None;
        }
    }
    for r in &plan.routes {
        let d = delay_of(&strips, r);
        strips[r.src].delays.push(DelayLine::new(d, plan.strips[r.target].width));
    }
    let m = strips.len() - 1;
    let latency = strips[m].in_lat + strips[m].lat_pre + strips[m].lat_post;
    Some(GraphState { next_out: 0, heard: None, strips, latency })
}

fn cache() -> &'static Mutex<HashMap<u64, Vec<GraphState>>> {
    static C: OnceLock<Mutex<HashMap<u64, Vec<GraphState>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// How many states of the sequence's graph are saved (for tests).
#[cfg(test)]
pub(crate) fn saved_graphs(seq: &Sequence) -> usize {
    let key = Plan::build(seq, &HashMap::new()).structure_hash(crate::audio::bounded_sample_rate(seq.settings.sample_rate));
    lock(cache()).get(&key).map_or(0, Vec::len)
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
    build_state(&plan, seq.settings.sample_rate).map_or(0, |st| st.latency)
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

/// For each insert of `chain`, whose input starts at input-time sample `x0` after `lat` samples of latency: a Ducking's
/// tap and the timeline sample its key starts at. Its input holds timeline sample `x - l`, where `l` is the latency up
/// to it (`lat` and the effects before it in this chain); the key is the listened tracks one attack later than that.
fn key_starts<'a>(chain: &'a [Box<dyn AudioEffect>], ins: &'a [Insert<'a>], x0: i64, lat: usize, sr: u32) -> impl Iterator<Item = Option<(&'a KeyTap, i64)>> {
    let mut l = lat as i64;
    chain.iter().zip(ins).map(move |(d, e)| {
        let k = e.key.as_ref().filter(|tap| !tap.tracks.is_empty()).map(|tap| {
            let advance = filmcraft_audio_dsp::ducking::lookahead_samples(tap.attack_ms, sr as f32) as i64;
            (tap, x0 - l + advance)
        });
        l += d.latency() as i64;
        k
    })
}

/// Run `chain` over `buf` (input-time samples from `x0`) with parameters at content time
/// `x - lat` updated on the absolute [`PARAM_BLOCK`] grid. A Ducking insert gets its key from `key`.
fn run_inserts(chain: &mut [Box<dyn AudioEffect>], ins: &[Insert], buf: &mut Bus, x0: i64, lat: usize, sr: u32, key: &KeyFn<'_>) {
    if chain.is_empty() {
        return;
    }
    let n = buf[0].len();
    // the key of each Ducking for the whole buffer
    let keys: Vec<Option<Vec<f32>>> = key_starts(chain, ins, x0, lat, sr).map(|k| k.map(|(tap, start)| key(tap, start, n))).collect();
    // Reapply constant settings once per request (so live edits are picked up), not at every
    // 64-sample boundary. Animated inserts keep the absolute-grid evaluation below.
    let refresh: Vec<bool> = ins
        .iter()
        .map(|e| {
            !matches!(e.effect.effect.as_str(), "parametric_eq" | "dynamics" | "studio_reverb" | DUCKING_EFFECT)
                || e.effect.params.values().any(|p| !p.keyframes.is_empty())
        })
        .collect();
    let mut i = 0usize;
    while i < n {
        let pos = x0 + i as i64;
        let end = (((pos.div_euclid(PARAM_BLOCK) + 1) * PARAM_BLOCK - x0) as usize).min(n);
        // parameters of the whole grid block (also when a request starts mid-block)
        let t = Tick::from_units(pos.div_euclid(PARAM_BLOCK) * PARAM_BLOCK - lat as i64, sr as i64);
        for ((d, e), refresh) in chain.iter_mut().zip(ins).zip(&refresh) {
            if i == 0 || *refresh {
                (e.map.apply)(d.as_mut(), &e.effect, t);
            }
        }
        let mut ch: Vec<&mut [f32]> = buf.iter_mut().map(|c| &mut c[i..end]).collect();
        for (d, k) in chain.iter_mut().zip(&keys) {
            match k {
                Some(k) => d.process_keyed(&mut ch, &k[i..end]),
                None => d.process(&mut ch),
            }
        }
        i = end;
    }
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

/// Where in time a strip is run: first sample, samples to skip, sample rate, live overrides, and where a
/// Ducking insert gets its key.
struct StripRun<'a> {
    x0: i64,
    skip: usize,
    sr: u32,
    ovs: &'a HashMap<(TrackId, String), Override>,
    key: &'a KeyFn<'a>,
}

/// What a track takes of the two sides of its clips: its input map, then the fold of a mono track. A wider signal keeps
/// its channels.
fn fold_input(tr: &Track, buf: &mut [Vec<f32>]) {
    let [l, r] = buf else { return };
    let mut map = tr.mixer.input_map;
    match map {
        InputMap::Stereo | InputMap::Mono => {}
        InputMap::Left => r.copy_from_slice(l),
        InputMap::Right => l.copy_from_slice(r),
        InputMap::Swap => std::mem::swap(l, r),
    }
    if tr.channels == AudioChannels::Mono {
        map = InputMap::Mono;
    }
    if map == InputMap::Mono {
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            let m = (*a + *b) * 0.5;
            *a = m;
            *b = m;
        }
    }
}

fn run_strip(plan: &Plan, si: usize, st: &mut StripState, mut buf: Bus, run: StripRun<'_>) -> StripOut {
    let StripRun { x0, skip, sr, ovs, key } = run;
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
    if s.kind != Kind::Master {
        fold_input(tr, &mut buf);
    }
    let lat_a = st.in_lat;
    run_inserts(&mut st.pre, &s.pre, &mut buf, x0, lat_a, sr, key);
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
    run_inserts(&mut st.post, &s.post, &mut buf, x0, lat_b, sr, key);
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
            return pool.install(|| mix_graph_at(project, seq, start, frames, sources, live, MixScope::default()));
        }
    }
    mix_graph_at(project, seq, start, frames, sources, live, MixScope::default())
}

/// [`mix_graph`] for a sequence that is mixed for another one, in that one's `scope`.
pub(crate) fn mix_graph_at(
    project: &Project,
    seq: &Sequence,
    start: i64,
    frames: usize,
    sources: &dyn SourceProvider,
    live: Option<&LiveMix>,
    scope: MixScope,
) -> AudioBuffer {
    // the same bounded clock `audio::nested_mix` sizes its requests with: a damaged rate (1 Hz)
    // would otherwise multiply every nested request by the clamp at each level
    let sr = crate::audio::bounded_sample_rate(seq.settings.sample_rate);
    let ovs = live.filter(|l| l.is_active()).map(LiveMix::overrides).unwrap_or_default();
    let plan = Plan::build(seq, &ovs);
    let key = plan.structure_hash(sr);
    let states = if plan.ducks() { DUCKED_STATES } else { scope.states };
    let scope = MixScope { states, live: scope.live || live.is_some(), ..scope };
    // the same for every state under this key: it follows from the structure the key hashes
    let latency = lock(cache()).get(&key).and_then(|v| v.first()).map(|g| g.latency);
    let taken = latency.and_then(|latency| {
        let heard = plan.heard(project, seq, start + latency as i64, sr, scope.live);
        let mut c = lock(cache());
        let v = c.get_mut(&key)?;
        // the newest: an older one at the same sample can be from before an edit
        let i = v.iter().rposition(|g| g.next_out == start && (scope.live || g.heard == heard))?;
        Some(v.remove(i))
    });
    let (mut st, skip) = match taken {
        Some(st) => (st, 0usize),
        None => {
            // refused: silence in the Mix's own width (6 channels for a 5.1 Mix)
            let refused = || AudioBuffer::silence(sr, plan.strips.last().map_or(2, |s| s.width), frames);
            // a refused graph is remembered by its key, so every block does not rebuild all its DSP states to refuse it again
            if lock(refused_graphs()).contains(&key) {
                return refused();
            }
            let Some(st) = build_state(&plan, sr) else {
                let mut r = lock(refused_graphs());
                if r.len() >= 64 {
                    r.clear();
                }
                r.insert(key);
                return refused();
            };
            let pre = plan.preroll(Tick::from_units(start, sr as i64), sr);
            // The graph starts `skip` samples before its first output, and an insert with little latency before it is
            // warmed up for the graph's latency less than that. A ducker is only right after its whole pre-roll, so
            // with one the latency comes on top.
            let skip = if plan.ducks() { pre + st.latency } else { pre.max(st.latency) };
            (st, skip)
        }
    };
    let lat = st.latency as i64;
    let x0 = start + lat - skip as i64;
    let total = skip + frames;
    let ns = plan.strips.len();
    let mut bus: Vec<Option<Bus>> = (0..ns).map(|_| None).collect();
    let mut meters: Vec<(TrackId, Vec<f32>)> = Vec::new();
    let range = filmcraft_time::TimeRange::from_bounds(Tick::from_units(x0, sr as i64), Tick::from_units(x0 + total as i64, sr as i64));
    // The key of a Ducking insert: the loudest sample, over all channels, of the listened tracks' clips (after clip
    // gain, clip effects and clip Volume, and through the track's input map and mono fold, which decide what of them is
    // heard; before the track's own effects, fader and pan). It is worked out from the
    // clips at each request, so it is right after any edit. Each track is read once for each window asked, here,
    // before the strips run: Duckings that listen to one voice share the read where they ask for the same samples, and
    // the number of reads (each goes on with a saved state of the voice clips' effects) is the same in every request,
    // however the strips are spread over threads.
    let mut windows: Vec<(usize, i64)> = Vec::new();
    for (s, ss) in plan.strips.iter().zip(&st.strips) {
        let pre = key_starts(&ss.pre, &s.pre, x0, ss.in_lat, sr);
        let post = key_starts(&ss.post, &s.post, x0, ss.in_lat + ss.lat_pre, sr);
        for (tap, at) in pre.chain(post).flatten() {
            windows.extend(tap.tracks.iter().map(|&ti| (ti, at)));
        }
    }
    windows.sort_unstable();
    windows.dedup();
    let span = |start: i64| filmcraft_time::TimeRange::from_bounds(Tick::from_units(start, sr as i64), Tick::from_units(start + total as i64, sr as i64));
    let track_keys: HashMap<(usize, i64), Vec<f32>> = windows
        .into_par_iter()
        .filter_map(|(ti, at)| {
            let tr = seq.audio_tracks.get(ti)?;
            // nothing to hear: no clip and no transition (which plays a disabled clip too) in the window
            let range = span(at);
            if !tr.items.iter().any(|i| i.enabled && i.range().overlaps(&range)) && !tr.transitions.iter().any(|x| x.range().overlaps(&range)) {
                return None;
            }
            let mut input = track_input_at(project, tr, Window { start: at, frames: total, sr }, sources, &ovs, scope);
            fold_input(tr, &mut input.channels);
            let mut peaks = vec![0.0f32; total];
            for c in &input.channels {
                for (k, s) in peaks.iter_mut().zip(c) {
                    *k = k.max(s.abs());
                }
            }
            Some(((ti, at), peaks))
        })
        .collect();
    let key_of = |tap: &KeyTap, start: i64, frames: usize| -> Vec<f32> {
        let mut key = vec![0.0f32; frames];
        for (ti, tr) in tap.tracks.iter().filter_map(|&ti| Some((ti, seq.audio_tracks.get(ti)?))) {
            // not there: nothing to hear in the window
            let Some(peaks) = track_keys.get(&(ti, start)) else { continue };
            // a track muted for a while (Mute automation read, a live Mute let go) is not heard then, so it does
            // not duck then either: the same Mute test as the track's own output, at the same timeline samples
            let mute = Lane::new(tr, tr.id, LANE_MUTE, &ovs);
            let mut open = vec![1.0f32; frames];
            if let Some(g) = mute.fill(start, sr, &mut open, |m| if m >= 0.5 { 0.0 } else { 1.0 }) {
                open.fill(g);
            }
            for ((k, s), g) in key.iter_mut().zip(peaks).zip(&open) {
                *k = k.max(*s * g);
            }
        }
        key
    };
    // A strip that is not heard (Mute, or another strip's Solo) still runs its Duckings, over silence: a ducker's
    // level follows what it listens to, so it has to go on listening to be at the right level when the strip is
    // heard again. Nothing of that run is delivered. One with nothing to listen to now (its tracks muted too) runs as
    // well: it hears silence and lets go, so it does not come back with the dip it had when the strip was muted.
    let ducks = |si: usize| plan.strips[si].pre.iter().chain(plan.strips[si].post.iter()).any(|i| i.key.is_some());
    // tracks: independent, in parallel
    let ntr = plan.strips.iter().take_while(|s| s.kind == Kind::Track).count();
    let (track_states, rest) = st.strips.split_at_mut(ntr);
    let track_outs: Vec<Option<StripOut>> = track_states
        .par_iter_mut()
        .enumerate()
        .map(|(si, ss)| {
            let s = &plan.strips[si];
            if s.silent {
                if ducks(si) {
                    run_strip(&plan, si, ss, silent(s.width, total), StripRun { x0, skip, sr, ovs: &ovs, key: &key_of });
                }
                ss.delays.iter_mut().for_each(DelayLine::clear);
                return None;
            }
            let has_clips = s.track.items.iter().any(|i| i.enabled && i.range().overlaps(&range));
            if !has_clips && s.pre.is_empty() && s.post.is_empty() && ss.delays.iter().all(DelayLine::is_empty) {
                return None;
            }
            let input = if has_clips {
                let mut v = track_input_at(project, &s.track, Window { start: x0, frames: total, sr }, sources, &ovs, scope).channels;
                v.resize(s.width, vec![0.0; total]);
                v
            } else {
                silent(s.width, total)
            };
            Some(run_strip(&plan, si, ss, input, StripRun { x0, skip, sr, ovs: &ovs, key: &key_of }))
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
            if ducks(si) {
                run_strip(&plan, si, ss, silent(s.width, total), StripRun { x0, skip, sr, ovs: &ovs, key: &key_of });
            }
            ss.delays.iter_mut().for_each(DelayLine::clear);
            continue;
        }
        let input = bus[si].take().unwrap_or_else(|| silent(s.width, total));
        let o = run_strip(&plan, si, ss, input, StripRun { x0, skip, sr, ovs: &ovs, key: &key_of });
        if let Some(fin) = deliver(o, si, &mut bus, &mut meters) {
            out = fin;
        }
    }
    st.next_out = start + frames as i64;
    st.heard = plan.heard(project, seq, st.next_out + lat, sr, scope.live);
    {
        let mut c = lock(cache());
        let v = c.entry(key).or_default();
        v.push(st);
        v.drain(..v.len().saturating_sub(scope.states));
        if c.len() > 64 {
            c.clear();
        }
    }
    if let Some(l) = live {
        l.post_meters(&meters);
    }
    AudioBuffer { sample_rate: sr, channels: out.into_iter().map(|c| c[skip..].to_vec()).collect() }
}
