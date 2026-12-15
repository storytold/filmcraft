//! Clip audio effects: project effect instances → `filmcraft-audio-dsp` processors.
//!
//! The mixer is pull-based (any sample range, any order), but most audio effects are stateful
//! (filters, dynamics, delay/reverb tails). A small cache keeps processed effect chains per clip
//! keyed by the next timeline sample they expect: sequential consumers (playback, export, meters)
//! continue their chain; any other request starts a fresh chain with enough pre-roll for the
//! chain's tails to build up. Latency (limiter look-ahead, STFT effects) is compensated by feeding
//! the chain ahead of its output.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use filmcraft_media::{MediaSource, SharedSource};

use filmcraft_audio_dsp::AudioEffect;
use filmcraft_project::{EffectInstance, TrackItem};
use filmcraft_time::Tick;

/// How a project effect maps onto a DSP effect.
pub(crate) struct Mapping {
    pub(crate) dsp: &'static str,
    /// Pre-roll (seconds) for a fresh chain; closures get the effect instance at the start time.
    pub(crate) preroll: fn(&EffectInstance, Tick) -> f64,
    /// Set DSP parameters from the (keyframed) project parameters at media time `mt`.
    pub(crate) apply: fn(&mut dyn AudioEffect, &EffectInstance, Tick),
}

fn ignore(_: bool) {}

fn f(e: &EffectInstance, id: &str, mt: Tick) -> f32 {
    e.f64_at(id, mt) as f32
}

// Both gain inserts start at unity. Run the Amplify smoother's 20 ms ramp
// (audio-dsp/effects/channel.rs) before returning samples from a fresh chain.
const GAIN_PREROLL_S: f64 = 0.020;

pub(crate) fn mapping(id: &str) -> Option<Mapping> {
    Some(match id {
        "amplify" => Mapping { dsp: "amplify", preroll: |_, _| GAIN_PREROLL_S, apply: |d, e, t| ignore(d.set_param("gain", f(e, "gain", t))) },
        "dynamics" => Mapping {
            dsp: "compressor",
            preroll: |e, t| (f(e, "release", t) as f64 / 1000.0 * 5.0).clamp(0.05, 3.0),
            apply: |d, e, t| {
                d.set_param("threshold", f(e, "threshold", t));
                d.set_param("ratio", f(e, "ratio", t));
                d.set_param("attack", f(e, "attack", t));
                d.set_param("release", f(e, "release", t));
            },
        },
        "hard_limiter" => Mapping {
            dsp: "limiter",
            preroll: |e, t| (f(e, "release", t) as f64 / 1000.0 * 5.0).clamp(0.05, 2.0),
            apply: |d, e, t| {
                d.set_param("ceiling", f(e, "max", t));
                d.set_param("input_gain", f(e, "boost", t));
                d.set_param("release", f(e, "release", t));
                set_if_changed(d, "lookahead", f(e, "lookahead", t)); // #905
                set_if_changed(d, "link", f(e, "link", t));
            },
        },
        "delay" => Mapping {
            dsp: "delay",
            preroll: |e, t| {
                // enough echoes to decay by ~80 dB
                let time = f(e, "delay", t).max(0.001) as f64;
                let fb = (f(e, "feedback", t) as f64 / 100.0).clamp(0.0, 0.95);
                let repeats = if fb > 0.001 { (-4.0 / fb.log10()).clamp(1.0, 60.0) } else { 1.0 };
                (time * repeats).min(8.0)
            },
            apply: |d, e, t| {
                d.set_param("time", f(e, "delay", t) * 1000.0);
                d.set_param("feedback", f(e, "feedback", t));
                d.set_param("mix", f(e, "mix", t));
            },
        },
        // Single-band filters via band 1 of the parametric EQ (types: see FILTER_TYPE_NAMES).
        "highpass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| pass(d, e, 4.0, f(e, "cutoff", t)) },
        "lowpass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| pass(d, e, 3.0, f(e, "cutoff", t)) },
        "bandpass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| band(d, 6.0, f(e, "center", t), f(e, "q", t)) },
        // Amount 0…100 % → 0…40 dB of reduction.
        "denoise" => Mapping { dsp: "denoise", preroll: |_, _| 1.0, apply: |d, e, t| ignore(d.set_param("reduction", f(e, "amount", t) * 0.4)) },
        // Gain is the notch depth: the wet/dry amount that leaves 10^(gain/20) of the hum.
        "dehummer" => Mapping {
            dsp: "dehum",
            preroll: |_, _| 0.2,
            apply: |d, e, t| {
                d.set_param("frequency", e.param("freq").and_then(|p| p.value_at(t).as_f64()).unwrap_or(1.0) as f32);
                d.set_param("amount", (1.0 - 10f32.powf(f(e, "gain", t).min(0.0) / 20.0)) * 100.0);
                set_if_changed(d, "harmonics", f(e, "harmonics", t));
                set_if_changed(d, "q", f(e, "q", t));
            },
        },
        "deesser" => Mapping {
            dsp: "deesser",
            preroll: |_, _| 0.1,
            apply: |d, e, t| {
                d.set_param("frequency", f(e, "frequency", t));
                d.set_param("threshold", f(e, "threshold", t));
                d.set_param("reduction", f(e, "reduction", t));
            },
        },
        "dereverb" => Mapping {
            dsp: "dereverb",
            preroll: |e, t| (f(e, "rt60", t) as f64 + 0.3).clamp(0.5, 3.0),
            apply: |d, e, t| {
                d.set_param("amount", f(e, "amount", t));
                d.set_param("rt60", f(e, "rt60", t));
            },
        },
        "speech_enhance" => Mapping {
            dsp: "speech_enhance",
            preroll: |_, _| 0.3,
            apply: |d, e, t| {
                d.set_param("mix", f(e, "mix", t));
                d.set_param("tone", e.param("tone").and_then(|p| p.value_at(t).as_f64()).unwrap_or(0.0) as f32);
            },
        },
        "stereo_width" => Mapping { dsp: "stereo_width", preroll: |_, _| 0.0, apply: |d, e, t| ignore(d.set_param("width", f(e, "width", t))) },
        "studio_reverb" => Mapping {
            dsp: "reverb",
            preroll: |e, t| 0.3 * 30f64.powf(f(e, "decay", t) as f64 / 100.0).min(8.0),
            apply: |d, e, t| {
                d.set_param("size", f(e, "room", t));
                d.set_param("decay", (0.3 * 30f32.powf(f(e, "decay", t) / 100.0)).clamp(0.1, 20.0));
                d.set_param("damping", f(e, "damping", t));
                let (dry, wet) = (f(e, "dry", t).max(0.0), f(e, "wet", t).max(0.0));
                d.set_param("mix", if dry + wet > 0.0 { wet / (dry + wet) * 100.0 } else { 0.0 });
            },
        },
        "invert_a" => Mapping { dsp: "invert", preroll: |_, _| 0.0, apply: |_, _, _| {} },
        "pitch_shifter" => Mapping {
            dsp: "pitch_shifter",
            preroll: |_, _| 0.1,
            apply: |d, e, t| ignore(d.set_param("semitones", (f(e, "semitones", t) + f(e, "cents", t) / 100.0).clamp(-12.0, 12.0))),
        },
        "single_band_compressor" => Mapping {
            dsp: "compressor",
            preroll: |e, t| (f(e, "release", t) as f64 / 1000.0 * 5.0).clamp(0.05, 3.0),
            apply: |d, e, t| {
                set_if_changed(d, "knee", 0.0);
                for id in ["threshold", "ratio", "attack", "release"] {
                    set_if_changed(d, id, f(e, id, t));
                }
                set_if_changed(d, "makeup", f(e, "output", t));
            },
        },
        "bass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| shelf(d, 1.0, 200.0, f(e, "boost", t)) },
        "treble" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| shelf(d, 2.0, 4000.0, f(e, "boost", t)) },
        "simple_notch" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.1, apply: |d, e, t| band(d, 5.0, f(e, "center", t), f(e, "q", t)) },
        "simple_eq" => Mapping {
            dsp: "parametric_eq",
            preroll: |_, _| 0.05,
            apply: |d, e, t| {
                band(d, 0.0, f(e, "center", t), f(e, "q", t));
                set_if_changed(d, "b1.gain", f(e, "boost", t));
            },
        },
        "volume_a" => Mapping {
            dsp: "amplify",
            preroll: |_, _| GAIN_PREROLL_S,
            apply: |d, e, t| {
                let bypass = e.f64_at("bypass", t) >= 0.5;
                set_if_changed(d, "gain", if bypass { 0.0 } else { f(e, "level", t).clamp(-96.0, 24.0) });
            },
        },
        "analog_delay" => Mapping {
            dsp: "analog_delay",
            preroll: |e, t| {
                let time = f(e, "delay", t).max(1.0) as f64 / 1000.0;
                let fb = (f(e, "feedback", t) as f64 / 100.0).clamp(0.0, 0.95);
                let repeats = if fb > 0.001 { (-4.0 / fb.log10()).clamp(1.0, 60.0) } else { 1.0 };
                (time * repeats).clamp(0.12, 8.0)
            },
            apply: direct,
        },
        "multitap_delay" => Mapping {
            dsp: "multitap_delay",
            preroll: |e, t| {
                let mut worst = 0.0f64;
                for k in 1..=4 {
                    let time = e.f64_at(["delay1", "delay2", "delay3", "delay4"][k - 1], t).max(1.0) / 1000.0;
                    let fb = (e.f64_at(["feedback1", "feedback2", "feedback3", "feedback4"][k - 1], t) / 100.0).clamp(0.0, 0.95);
                    let repeats = if fb > 0.001 { (-4.0 / fb.log10()).clamp(1.0, 60.0) } else { 1.0 };
                    worst = worst.max(time * repeats);
                }
                worst.clamp(0.12, 8.0)
            },
            apply: direct,
        },
        "convolution_reverb" => Mapping {
            dsp: "convolution_reverb",
            preroll: |e, t| {
                let rt = [0.45, 0.8, 1.9, 3.2, 1.6, 0.3, 0.2][(e.f64_at("impulse", t) as usize).min(6)];
                (rt * 1.1 * e.f64_at("room_size", t) / 100.0 + e.f64_at("predelay", t) / 1000.0).clamp(0.12, 4.0)
            },
            apply: direct,
        },
        // in DIRECT too (parameters and pre-roll); only the bells' Q depends on the instance (#6500)
        "parametric_eq" => Mapping { dsp: "parametric_eq_full", preroll: |e, _| direct_preroll(&e.effect), apply: |d, e, t| direct_with(d, e, t, peq_q) },
        "surround_reverb" => {
            Mapping { dsp: "surround_reverb", preroll: |e, t| (e.f64_at("decay", t) + e.f64_at("predelay", t) / 1000.0).clamp(0.12, 8.0), apply: direct }
        }
        _ => {
            let &(_, dsp, _) = DIRECT.iter().find(|(p, _, _)| *p == id)?;
            Mapping { dsp, preroll: |e, _| direct_preroll(&e.effect), apply: direct }
        }
    })
}

fn graphic_eq_dsp(e: &EffectInstance) -> Option<&'static str> {
    if !filmcraft_project::effect::reference_eq(e) {
        return None;
    }
    match e.effect.as_str() {
        "graphic_eq" => Some("graphic_eq_10_reference"),
        "graphic_eq_20" => Some("graphic_eq_20_reference"),
        "graphic_eq_30" => Some("graphic_eq_30_reference"),
        _ => None,
    }
}

/// [`mapping`] for one instance: an instance with [`filmcraft_project::effect::REFERENCE_EQ`] runs
/// the Graphic Equalizers' reference band shape (#6500), a separate DSP so saved instances stay as
/// they were and each DSP's latency is constant.
pub(crate) fn mapping_for(e: &EffectInstance) -> Option<Mapping> {
    let mut m = mapping(&e.effect)?;
    if let Some(dsp) = graphic_eq_dsp(e) {
        m.dsp = dsp;
    }
    Some(m)
}

/// Project effects whose parameters map one-to-one (same ids, same units) onto a DSP effect:
/// (project id, DSP id, pre-roll seconds for a fresh chain).
pub const DIRECT: &[(&str, &str, f64)] = &[
    ("channel_mixer_a", "channel_mixer", 0.0),
    ("channel_volume_a", "channel_volume", 0.0),
    ("dynamics_rack", "dynamics_rack", 1.0),
    ("multiband_compressor", "multiband_compressor", 1.0),
    ("tube_compressor", "tube_compressor", 1.5),
    ("fft_filter", "fft_filter", 0.1),
    ("graphic_eq", "graphic_eq_10", 0.1),
    ("graphic_eq_20", "graphic_eq_20", 0.1),
    ("graphic_eq_30", "graphic_eq_30", 0.1),
    ("notch", "notch_filter", 0.1),
    ("parametric_eq", "parametric_eq_full", 0.1),
    ("scientific_filter", "scientific_filter", 0.2),
    ("chorus_flanger", "chorus_flanger", 0.1),
    ("flanger", "flanger", 0.2),
    ("phaser", "phaser", 0.1),
    ("declicker", "click_remover", 0.05),
    ("binauralizer", "binauralizer", 0.01),
    ("distortion", "distortion", 0.05),
    ("fill_left", "fill_left", 0.0),
    ("fill_right", "fill_right", 0.0),
    ("swap_channels", "swap_channels", 0.0),
    ("guitar_suite", "guitar_suite", 0.2),
    ("loudness_radar", "loudness_meter", 0.0),
    ("mastering", "mastering", 2.0),
    ("panner_ambisonics", "ambisonics_panner", 0.0),
    ("vocal_enhancer", "vocal_enhancer", 0.3),
    ("stereo_expander", "stereo_expander", 0.0),
    ("balance_a", "balance", 0.0),
    ("mute", "mute", 0.0),
    ("analog_delay", "analog_delay", 0.0),
    ("multitap_delay", "multitap_delay", 0.0),
    ("convolution_reverb", "convolution_reverb", 0.0),
    ("surround_reverb", "surround_reverb", 0.0),
];

/// Pre-roll of a direct mapping: its own tail, and at least long enough for the DSP's
/// parameter smoothing (≤ 100 ms) to settle from the defaults to the clip's settings.
fn direct_preroll(id: &str) -> f64 {
    DIRECT.iter().find(|(p, _, _)| *p == id).map_or(0.0, |d| d.2).max(0.12)
}

/// Set a DSP parameter only when it changed (keeps parameter-dependent rebuilds — impulse
/// responses, filter designs — off the per-block path).
fn set_if_changed(d: &mut dyn AudioEffect, id: &str, v: f32) {
    if d.param(id) != Some(v) {
        d.set_param(id, v);
    }
}

/// Copy every scalar project parameter (Float / Choice / Bool) to the DSP parameter of the
/// same id.
fn direct(d: &mut dyn AudioEffect, e: &EffectInstance, t: Tick) {
    direct_with(d, e, t, |_, _, v| v);
}

/// [`direct`], with each value passed through `adjust(e, id, value)` first.
fn direct_with(d: &mut dyn AudioEffect, e: &EffectInstance, t: Tick, adjust: fn(&EffectInstance, &str, f64) -> f64) {
    let Some(def) = e.def() else { return };
    for p in &def.params {
        let v = e.params.get(p.id).map_or_else(|| p.default.as_f64().unwrap_or(0.0), |q| q.scalar_at(t));
        let v = adjust(e, p.id, v);
        // sanitise like the DSP would, so unchanged values compare equal
        let v = d.params().iter().find(|s| s.id == p.id).map_or(v as f32, |s| s.sanitize(v as f32));
        set_if_changed(d, p.id, v);
    }
}

/// A DSP instance configured like the project effect `e` at media time `t` (for the graphical
/// effect editors: [`AudioEffect::response_db`] / [`AudioEffect::transfer_db`]).
pub fn configured(e: &EffectInstance, t: Tick, sample_rate: u32) -> Option<Box<dyn AudioEffect>> {
    let m = mapping_for(e)?;
    let mut d = filmcraft_audio_dsp::create_effect(m.dsp, sample_rate as f32, 2)?;
    (m.apply)(d.as_mut(), e, t);
    Some(d)
}

/// Processing latency (samples) of a project audio effect instance at `sample_rate` (a Graphic
/// Equalizer with the reference shape has latency, a saved one none).
pub fn latency(e: &EffectInstance, sample_rate: u32) -> usize {
    mapping_for(e).and_then(|m| filmcraft_audio_dsp::create_effect(m.dsp, sample_rate as f32, 2)).map_or(0, |d| d.latency())
}

fn shelf(d: &mut dyn AudioEffect, kind: f32, freq: f32, gain: f32) {
    band(d, kind, freq, std::f32::consts::FRAC_1_SQRT_2);
    set_if_changed(d, "b1.gain", gain);
}

/// Whether a project audio effect has a DSP implementation (clip effects and mixer inserts).
pub fn supported(effect_id: &str) -> bool {
    mapping(effect_id).is_some()
}

/// The reference's bell is as wide as an RBJ peaking biquad with `REFERENCE_BELL_Q` times its Q
/// (#6500; fitted to its Parametric Equalizer at Q 0.5, 2 and 8).
const REFERENCE_BELL_Q: f64 = 0.53;

/// The Parametric Equalizer's five bell bands' Q, widened like the reference's on an instance with
/// [`filmcraft_project::effect::REFERENCE_EQ`]. The shelves' Q (their slope) is not changed.
fn peq_q(e: &EffectInstance, id: &str, q: f64) -> f64 {
    if !id.ends_with("_q") {
        return q;
    }
    let bell = matches!(id, "b1_q" | "b2_q" | "mid_q" | "b4_q" | "b5_q");
    // the DSP's floor is 0.05 for the scaled bells; every other Q clamps at 0.1 as it always did
    if bell && filmcraft_project::effect::reference_eq(e) { q * REFERENCE_BELL_Q } else { q.max(0.1) }
}

/// Highpass (`kind` 4) or Lowpass (3): one 2nd-order Butterworth section (-3 dB at the cutoff,
/// 12 dB/octave), or, on an instance with [`filmcraft_project::effect::REFERENCE_EQ`], the
/// reference's 4th-order Linkwitz-Riley: a second identical section in band 8 (-6 dB at the
/// cutoff, 24 dB/octave).
fn pass(d: &mut dyn AudioEffect, e: &EffectInstance, kind: f32, freq: f32) {
    band(d, kind, freq, 0.707);
    // set in both directions: a chain that ran a flagged instance and is now given a saved one
    // (same effect, same DSP, so the cached chain is kept) must lose the second section again
    let second = filmcraft_project::effect::reference_eq(e);
    set_if_changed(d, "b8.on", f32::from(u8::from(second)));
    if second {
        d.set_param("b8.type", kind);
        d.set_param("b8.freq", freq);
        d.set_param("b8.q", 0.707);
    }
}

fn band(d: &mut dyn AudioEffect, kind: f32, freq: f32, q: f32) {
    d.set_param("b1.on", 1.0);
    d.set_param("b1.type", kind);
    d.set_param("b1.freq", freq);
    d.set_param("b1.q", q);
}

/// The item's enabled, DSP-backed audio effects in rack order.
fn active(item: &TrackItem) -> Vec<(&EffectInstance, Mapping)> {
    item.effects.iter().filter(|e| e.enabled && !e.def().is_some_and(|d| d.intrinsic)).filter_map(|e| mapping_for(e).map(|m| (e, m))).collect()
}

/// Whether the item has audio effects that change its signal.
pub fn has_effects(item: &TrackItem) -> bool {
    !active(item).is_empty()
}

struct Chain {
    fx: Vec<Box<dyn AudioEffect>>,
    latency: usize,
    /// Racks with a reference Graphic EQ sample controls on each insert's output clock.
    /// Keep the previous input clock for existing projects without that EQ.
    output_clock: bool,
    /// Next timeline sample this chain will output.
    next_out: i64,
}

/// Retain the allocation identity without keeping the media source itself alive.
#[derive(Clone)]
struct SourceIdentity(Weak<dyn MediaSource>);

impl PartialEq for SourceIdentity {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SourceIdentity {}

impl Hash for SourceIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_ptr().cast::<()>().hash(state);
    }
}

type Key = (u64, u64, u32, usize, Option<SourceIdentity>);

fn cache() -> &'static Mutex<HashMap<Key, Vec<Chain>>> {
    static C: OnceLock<Mutex<HashMap<Key, Vec<Chain>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn structure_hash(item: &TrackItem) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (e, m) in active(item) {
        e.effect.hash(&mut h);
        m.dsp.hash(&mut h);
    }
    h.finish()
}

const BLOCK: usize = 256;

/// Run `input` (planar, `input[c].len()` samples starting at timeline sample `in0`) through the
/// chain, setting keyframed parameters per block.
fn run(chain: &mut Chain, item: &TrackItem, in0: i64, input: &mut [Vec<f32>], sr: u32) {
    let n = input[0].len();
    let mut start = in0;
    for ((e, m), d) in active(item).into_iter().zip(&mut chain.fx) {
        // Each processor removes its own delay from the timeline of the signal passed on
        if chain.output_clock {
            start -= d.latency() as i64;
        }
        let mut i = 0;
        while i < n {
            let pos = start + i as i64;
            let grid = pos.div_euclid(BLOCK as i64) * BLOCK as i64;
            let end = ((grid + BLOCK as i64 - start) as usize).min(n);
            let mt = item.source_time_at(Tick::from_units(grid, sr as i64));
            (m.apply)(d.as_mut(), e, mt);
            let mut chans: Vec<&mut [f32]> = input.iter_mut().map(|c| &mut c[i..end]).collect();
            d.process(&mut chans);
            i = end;
        }
    }
}

/// Process the item's audio for timeline samples `[a0, a0 + n)`. `read(x0, len)` returns the clip's
/// raw planar audio (2 channels, or 6 on a 5.1 track) for timeline samples `[x0, x0 + len)`
/// (silence outside the clip).
pub fn process(item: &TrackItem, a0: i64, n: usize, sr: u32, read: &dyn Fn(i64, usize) -> Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    process_for_source(item, a0, n, sr, read, None)
}

pub(crate) fn process_for_source(
    item: &TrackItem,
    a0: i64,
    n: usize,
    sr: u32,
    read: &dyn Fn(i64, usize) -> Vec<Vec<f32>>,
    source: Option<&SharedSource>,
) -> Vec<Vec<f32>> {
    let width = read(a0, 0).len().max(1);
    let key = (item.id.0, structure_hash(item), sr, width, source.map(|s| SourceIdentity(Arc::downgrade(s))));
    let taken = {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        c.get_mut(&key).and_then(|v| v.iter().position(|ch| ch.next_out == a0).map(|i| v.swap_remove(i)))
    };
    let (mut chain, mut input, skip) = match taken {
        Some(chain) => {
            let l = chain.latency as i64;
            (chain, read(a0 + l, n), 0usize)
        }
        None => {
            let act = active(item);
            let mt = item.source_time_at(Tick::from_units(a0, sr as i64));
            let pre_s = act.iter().map(|(e, m)| (m.preroll)(e, mt)).fold(0.0, f64::max);
            let pre = (pre_s * sr as f64).ceil() as usize;
            let mut fx: Vec<Box<dyn AudioEffect>> = Vec::new();
            for (_, m) in &act {
                if let Some(d) = filmcraft_audio_dsp::create_effect(m.dsp, sr as f32, width) {
                    fx.push(d);
                }
            }
            let latency = fx.iter().map(|d| d.latency()).sum::<usize>();
            let output_clock = act.iter().any(|(e, _)| graphic_eq_dsp(e).is_some());
            // Anchor the EQ partitions to the same absolute grid on a fresh seek as on playback.
            // At low sample rates the fixed partition delay can exceed the normal pre-roll.
            let x0 = if output_clock { (a0 - pre.max(latency) as i64).div_euclid(BLOCK as i64) * BLOCK as i64 } else { a0 - pre as i64 };
            let pre = (a0 - x0) as usize;
            let chain = Chain { fx, latency, output_clock, next_out: x0 };
            (chain, read(x0 + latency as i64, pre + n), pre)
        }
    };
    let in0 = chain.next_out + chain.latency as i64;
    run(&mut chain, item, in0, &mut input, sr);
    chain.next_out = a0 + n as i64;
    let out: Vec<Vec<f32>> = input.iter().map(|c| c[skip..].to_vec()).collect();
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    let v = c.entry(key).or_default();
    v.push(chain);
    if v.len() > 4 {
        v.remove(0);
    }
    if c.len() > 256 {
        c.clear();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_audio_dsp::Unit;
    use filmcraft_project::{EffectKind, ParamKind, effect_defs};

    #[test]
    fn every_audio_effect_has_dsp() {
        for d in effect_defs().iter().filter(|d| d.kind == EffectKind::Audio && !d.intrinsic) {
            let m = mapping(d.id).unwrap_or_else(|| panic!("{} has no DSP mapping", d.id));
            assert!(filmcraft_audio_dsp::effect_info(m.dsp).is_some(), "{} → unknown DSP {}", d.id, m.dsp);
            let inst = d.instance();
            let mut fx = configured(&inst, Tick::ZERO, 48000).unwrap();
            let mut l: Vec<f32> = (0..4800).map(|i| ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.5).collect();
            let mut r = l.clone();
            fx.process(&mut [&mut l, &mut r]);
            assert!(l.iter().chain(&r).all(|v| v.is_finite()), "{}", d.id);
        }
        assert_eq!(filmcraft_project::effect::PREMIERE_AUDIO_EFFECTS.len(), 53);
    }

    #[test]
    fn direct_mappings_match_dsp_parameters() {
        for &(pid, dsp, _) in DIRECT {
            let def = filmcraft_project::find_effect(pid).unwrap_or_else(|| panic!("{pid}"));
            let info = filmcraft_audio_dsp::effect_info(dsp).unwrap_or_else(|| panic!("{dsp}"));
            for p in &def.params {
                let s = info.params.iter().find(|s| s.id == p.id).unwrap_or_else(|| panic!("{pid}.{} missing in {dsp}", p.id));
                match &p.kind {
                    ParamKind::Float { min, max, .. } => {
                        assert!(*min >= s.min as f64 - 1e-3 && *max <= s.max as f64 + 1e-3, "{pid}.{}: range {min}..{max} vs {}..{}", p.id, s.min, s.max);
                        let dv = p.default.as_f64().unwrap();
                        assert!((dv - s.default as f64).abs() < 0.02, "{pid}.{}: default {dv} vs {}", p.id, s.default);
                    }
                    ParamKind::Choice(opts) => {
                        assert_eq!(s.unit, Unit::Choice, "{pid}.{}", p.id);
                        assert_eq!(opts.len(), s.choices.len(), "{pid}.{}", p.id);
                        assert_eq!(p.default.as_f64().unwrap(), s.default as f64, "{pid}.{}", p.id);
                    }
                    ParamKind::Bool => {
                        assert_eq!(s.unit, Unit::Toggle, "{pid}.{}", p.id);
                        assert_eq!(p.default.as_f64().unwrap(), s.default as f64, "{pid}.{}", p.id);
                    }
                    k => panic!("{pid}.{}: unsupported kind {k:?}", p.id),
                }
            }
        }
    }

    #[test]
    fn zero_compressor_times_reach_the_processor_across_block_sizes() {
        use filmcraft_project::ParamValue;
        for id in ["multiband_compressor", "tube_compressor"] {
            let mut inst = filmcraft_project::find_effect(id).unwrap().instance();
            let mut times = Vec::new();
            for p in &inst.def().unwrap().params {
                if p.id != "lim_release" && (p.id.ends_with("attack") || p.id.ends_with("release")) {
                    let ParamKind::Float { min, max, soft_min, soft_max, .. } = p.kind else { panic!("{}", p.id) };
                    let typed = 0.0_f64.clamp(min, max);
                    assert_eq!(typed.clamp(soft_min, soft_max), 0.0, "{id}.{}", p.id);
                    inst.param_mut(p.id).unwrap().value = ParamValue::Float(typed);
                    times.push(p.id);
                }
            }
            for rate in [44100, 96000] {
                let process = |block| {
                    let mut fx = configured(&inst, Tick::ZERO, rate).unwrap();
                    for &time in &times {
                        assert_eq!(fx.param(time), Some(0.0), "{id}.{time}");
                    }
                    let mut samples = vec![0.01; 4096];
                    samples[100..2100].fill(0.9);
                    let mut right = samples.clone();
                    for (l, r) in samples.chunks_mut(block).zip(right.chunks_mut(block)) {
                        fx.process(&mut [l, r]);
                    }
                    assert!(samples.iter().all(|x| x.is_finite()));
                    samples
                };
                assert_eq!(process(4096), process(37));
            }
        }
    }

    #[test]
    fn editor_curves_follow_project_parameters() {
        let def = filmcraft_project::find_effect("graphic_eq").unwrap();
        let mut inst = def.instance();
        inst.param_mut("b6").unwrap().value = filmcraft_project::ParamValue::Float(9.0);
        let fx = configured(&inst, Tick::ZERO, 48000).unwrap();
        assert!((fx.response_db(1000.0).unwrap() - 9.0).abs() < 1.0);
        let def = filmcraft_project::find_effect("dynamics_rack").unwrap();
        let fx = configured(&def.instance(), Tick::ZERO, 48000).unwrap();
        assert!((fx.transfer_db(0, 0.0).unwrap() + 10.0).abs() < 1e-3, "−20 dB threshold, 2:1");
        assert_eq!(latency(&filmcraft_project::find_effect("fft_filter").unwrap().instance(), 48000), 2048);
        assert_eq!(latency(&filmcraft_project::find_effect("amplify").unwrap().instance(), 48000), 0);
    }

    #[test]
    fn hard_limiter_link_controls_the_quiet_channel() {
        let clip = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
        for link in [None, Some(false), Some(true)] {
            let mut e = clip.clone();
            if let Some(linked) = link {
                e.param_mut("link").unwrap().value = filmcraft_project::ParamValue::Bool(linked);
            } else {
                e.params.remove("link");
            }
            let mut fx = configured(&e, Tick::ZERO, 48000).unwrap();
            let delay = fx.latency();
            let mut left = vec![0.0; delay * 3];
            let mut right = vec![0.1; left.len()];
            left[delay] = 2.0;
            fx.process(&mut [&mut left, &mut right]);
            assert!(left[delay * 2] > 0.0 && left[delay * 2] <= 1.0);
            let gain = if link == Some(false) { 1.0 } else { left[delay * 2] / 2.0 };
            assert!((right[delay * 2] - 0.1 * gain).abs() < 1e-5);
        }
    }

    #[test]
    fn parametric_eq_applies_every_control() {
        let def = filmcraft_project::find_effect("parametric_eq").unwrap();
        let resp = |id: &str, v: filmcraft_project::ParamValue, extra: Option<(&str, filmcraft_project::ParamValue)>| {
            let mut inst = def.instance();
            inst.param_mut(id).unwrap().value = v;
            if let Some((k, x)) = extra {
                inst.param_mut(k).unwrap().value = x;
            }
            configured(&inst, Tick::ZERO, 48000).unwrap().response_db(1000.0).unwrap()
        };
        use filmcraft_project::ParamValue::{Bool, Float};
        assert!((resp("master_gain", Float(-30.0), None) + 30.0).abs() < 1.0);
        for b in ["b1", "b2", "b4", "b5"] {
            let g = resp(&format!("{b}_gain"), Float(-24.0), Some((&format!("{b}_freq"), Float(1000.0))));
            assert!((g + 24.0).abs() < 1.0, "{b}: {g}");
        }
        assert!(resp("hp_on", Bool(true), Some(("hp_freq", Float(10000.0)))) < -20.0);
        assert!(resp("lp_on", Bool(true), Some(("lp_freq", Float(100.0)))) < -20.0);
    }

    /// Level change (dB) of a steady tone at `hz` through `e`, measured on the second half second.
    fn tone_db(e: &EffectInstance, hz: f64) -> f64 {
        let mut fx = configured(e, Tick::ZERO, 48000).unwrap();
        let n = 48000;
        let x: Vec<f32> = (0..n).map(|i| (0.25 * (std::f64::consts::TAU * hz * i as f64 / 48000.0).sin()) as f32).collect();
        let (mut l, mut r) = (x.clone(), x.clone());
        fx.process(&mut [&mut l, &mut r]);
        let rms = |v: &[f32]| (v.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
        20.0 * (rms(&l[n / 2..]) / rms(&x[n / 2..])).log10()
    }

    /// A new instance, and the same instance as a project saved before #6500 has it (no flag).
    fn new_and_saved(id: &str, set: &[(&str, f64)]) -> (EffectInstance, EffectInstance) {
        let mut new = filmcraft_project::find_effect(id).unwrap().instance();
        for (pid, v) in set {
            new.param_mut(pid).unwrap().value = filmcraft_project::ParamValue::Float(*v);
        }
        let mut saved = new.clone();
        saved.params.remove("reference_eq");
        (new, saved)
    }

    /// #6500: a new Highpass or Lowpass is 4th-order Linkwitz-Riley (-6 dB at the cutoff, 24 dB per
    /// octave); one saved before keeps its 2nd-order Butterworth (-3 dB, 12 dB per octave).
    #[test]
    fn new_pass_filters_fall_twice_as_steeply_as_saved_ones() {
        for (id, far) in [("highpass", 500.0), ("lowpass", 2000.0)] {
            let (new, saved) = new_and_saved(id, &[("cutoff", 1000.0)]);
            let (n_fc, s_fc) = (tone_db(&new, 1000.0), tone_db(&saved, 1000.0));
            assert!((n_fc + 6.0).abs() < 0.3 && (s_fc + 3.0).abs() < 0.3, "{id} at the cutoff: new {n_fc}, saved {s_fc}");
            // one octave out the slope is 24 dB per octave against 12 (plus what the corner already took)
            let (n_far, s_far) = (tone_db(&new, far), tone_db(&saved, far));
            assert!(n_far < s_far * 1.9 && s_far < -9.0, "{id} one octave out: new {n_far}, saved {s_far}");
            assert!((n_far + 24.0).abs() < 1.5, "{id}: {n_far}");
        }
    }

    /// #6500: a new Parametric Equalizer's bell is wider than a saved one's at the same Q.
    #[test]
    fn new_parametric_eq_bells_are_wider_than_saved_ones() {
        let (new, saved) = new_and_saved("parametric_eq", &[("mid_freq", 1000.0), ("mid_gain", 12.0), ("mid_q", 2.0)]);
        for e in [&new, &saved] {
            assert!((tone_db(e, 1000.0) - 12.0).abs() < 0.3, "the peak stays at its gain");
        }
        let (n, s) = (tone_db(&new, 700.0), tone_db(&saved, 700.0));
        assert!(n > s + 2.0, "700 Hz: new {n}, saved {s}");
        // the lowest Q the project allows still widens, not clamps
        let (low, _) = new_and_saved("parametric_eq", &[("mid_q", 0.1)]);
        assert!((configured(&low, Tick::ZERO, 48000).unwrap().param("mid_q").unwrap() - 0.053).abs() < 1e-3);
    }

    /// #6500: a new Graphic Equalizer runs the reference-shaped DSP, a saved one the biquad bells it
    /// always had.
    #[test]
    fn graphic_equalizers_pick_their_dsp_per_instance() {
        for (id, new_dsp, old_dsp) in [
            ("graphic_eq", "graphic_eq_10_reference", "graphic_eq_10"),
            ("graphic_eq_20", "graphic_eq_20_reference", "graphic_eq_20"),
            ("graphic_eq_30", "graphic_eq_30_reference", "graphic_eq_30"),
        ] {
            let (new, saved) = new_and_saved(id, &[("b6", 12.0)]);
            assert_eq!(mapping_for(&new).unwrap().dsp, new_dsp);
            assert_eq!(mapping_for(&saved).unwrap().dsp, old_dsp);
            assert!(configured(&new, Tick::ZERO, 48000).unwrap().latency() > 0);
            assert_eq!(configured(&saved, Tick::ZERO, 48000).unwrap().latency(), 0);
        }
    }

    /// #6500 review: a chain that has run a flagged Highpass and is then given a saved one (the same
    /// effect and DSP, so the cached chain stays) loses the second section again.
    #[test]
    fn a_saved_pass_filter_drops_the_second_section_of_a_flagged_one() {
        let (new, saved) = new_and_saved("highpass", &[("cutoff", 1000.0)]);
        let mut fx = configured(&new, Tick::ZERO, 48000).unwrap();
        (mapping_for(&saved).unwrap().apply)(fx.as_mut(), &saved, Tick::ZERO);
        assert_eq!(fx.param("b8.on"), Some(0.0));
        let fresh = configured(&saved, Tick::ZERO, 48000).unwrap();
        for id in ["b1.freq", "b1.q", "b8.on"] {
            assert_eq!(fx.param(id), fresh.param(id), "{id}");
        }
    }

    /// #6500 review: only the reference-scaled bells go below the old Q floor of 0.1.
    #[test]
    fn q_below_the_old_floor_only_reaches_the_scaled_bells() {
        let (new, saved) = new_and_saved("parametric_eq", &[("mid_q", 0.1)]);
        let q = |e: &EffectInstance, id: &str| peq_q(e, id, 0.06);
        assert!((q(&new, "mid_q") - 0.0318).abs() < 1e-3);
        assert_eq!(q(&new, "low_q"), 0.1);
        assert_eq!(q(&saved, "mid_q"), 0.1);
    }

    /// #6500: an instance saved before renders bit for bit as it did: the single pass section, the
    /// unscaled Q and the biquad graphic bank.
    #[test]
    fn saved_instances_render_as_before() {
        let sig = |n: usize| -> Vec<f32> { (0..n).map(|i| ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.4).collect() };
        let run = |mut fx: Box<dyn AudioEffect>| {
            let (mut l, mut r) = (sig(5000), sig(5000));
            fx.process(&mut [&mut l, &mut r]);
            l
        };
        for (id, set) in [("highpass", vec![("cutoff", 800.0)]), ("lowpass", vec![("cutoff", 3000.0)])] {
            let (_, saved) = new_and_saved(id, &set);
            let mut by_hand = filmcraft_audio_dsp::create_effect("parametric_eq", 48000.0, 2).unwrap();
            band(by_hand.as_mut(), if id == "highpass" { 4.0 } else { 3.0 }, set[0].1 as f32, 0.707);
            assert_eq!(run(configured(&saved, Tick::ZERO, 48000).unwrap()), run(by_hand), "{id}");
        }
        let (_, saved) = new_and_saved("parametric_eq", &[("mid_gain", 9.0), ("mid_q", 3.0), ("b1_gain", -6.0), ("b1_q", 0.5)]);
        let mut by_hand = filmcraft_audio_dsp::create_effect("parametric_eq_full", 48000.0, 2).unwrap();
        direct(by_hand.as_mut(), &saved, Tick::ZERO);
        assert_eq!(run(configured(&saved, Tick::ZERO, 48000).unwrap()), run(by_hand));
        let (_, saved) = new_and_saved("graphic_eq", &[("b4", 7.0)]);
        let mut by_hand = filmcraft_audio_dsp::create_effect("graphic_eq_10", 48000.0, 2).unwrap();
        direct(by_hand.as_mut(), &saved, Tick::ZERO);
        assert_eq!(run(configured(&saved, Tick::ZERO, 48000).unwrap()), run(by_hand));
    }
}
