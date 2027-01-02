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
use filmcraft_project::effect::{REFERENCE_MODEL, has_reference_model};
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
        "highpass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| band(d, 4.0, f(e, "cutoff", t), 0.707) },
        "lowpass" => Mapping { dsp: "parametric_eq", preroll: |_, _| 0.05, apply: |d, e, t| band(d, 3.0, f(e, "cutoff", t), 0.707) },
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
                let preset = e.f64_at("impulse", t) as usize;
                let size = e.f64_at("room_size", t);
                let tail = if e.uses_convolution_room_decay() {
                    filmcraft_audio_dsp::effects::convolution_room_preroll(preset, size as f32)
                } else {
                    let rt = [0.45, 0.8, 1.9, 3.2, 1.6, 0.3, 0.2][preset.min(6)];
                    rt * 1.1 * size / 100.0
                };
                (tail + e.f64_at("predelay", t) / 1000.0).clamp(0.12, 4.0)
            },
            apply: |d, e, t| {
                direct(d, e, t);
                // a new instance convolves each channel with its own impulse channel (#6503); one saved before keeps the mono sum
                let stereo = matches!(e.param(filmcraft_project::effect::REFERENCE_STEREO).map(|p| &p.value), Some(filmcraft_project::ParamValue::Bool(true)));
                set_if_changed(d, "stereo_in", if stereo { 1.0 } else { 0.0 });
                set_if_changed(d, filmcraft_project::effect::CONVOLUTION_ROOM_DECAY, if e.uses_convolution_room_decay() { 1.0 } else { 0.0 });
            },
        },
        "chorus_flanger" => Mapping { dsp: "chorus_flanger", preroll: |e, _| chorus_preroll(e), apply: direct },
        "flanger" => Mapping { dsp: "flanger", preroll: flanger_preroll, apply: direct },
        "fft_filter" => Mapping {
            dsp: "fft_filter",
            preroll: |_, _| direct_preroll("fft_filter"),
            apply: |d, e, t| {
                direct(d, e, t);
                set_if_changed(d, filmcraft_project::effect::FFT_LINEAR_HZ, if e.uses_linear_fft_hz() { 1.0 } else { 0.0 });
            },
        },
        "surround_reverb" => {
            Mapping { dsp: "surround_reverb", preroll: |e, t| (e.f64_at("decay", t) + e.f64_at("predelay", t) / 1000.0).clamp(0.12, 8.0), apply: direct }
        }
        _ => {
            let &(_, dsp, _) = DIRECT.iter().find(|(p, _, _)| *p == id)?;
            Mapping { dsp, preroll: |e, _| direct_preroll(&e.effect), apply: direct }
        }
    })
}

/// Project effects whose parameters map one-to-one (same ids, same units) onto a DSP effect:
/// (project id, DSP id, pre-roll seconds for a fresh chain).
pub const DIRECT: &[(&str, &str, f64)] = &[
    ("channel_mixer_a", "channel_mixer", 0.0),
    ("channel_volume_a", "channel_volume", 0.0),
    ("dynamics_rack", "dynamics_rack", 1.0),
    ("multiband_compressor", "multiband_compressor", 1.0),
    ("tube_compressor", "tube_compressor", 1.5),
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

// The reference Chorus compares two envelopes for its transient boost. Give
// the slow one five 200 ms releases of active audio, even across a Mode change.
fn chorus_preroll(e: &EffectInstance) -> f64 {
    if uses_reference_model(e) && !e.flanger_mode_only() && (e.f64_at("transience", Tick::ZERO) > 0.0 || e.param("transience").is_some_and(|p| p.is_animated()))
    {
        5.0 * 0.2
    } else {
        direct_preroll("chorus_flanger")
    }
}

// Cover the first late tap and enough feedback loops for an 80 dB decay.
// The reference comb caps feedback at 95% and delay at 20 ms.
fn flanger_preroll(e: &EffectInstance, t: Tick) -> f64 {
    let base = direct_preroll("flanger");
    if !uses_reference_model(e) {
        return base;
    }
    let peak = |name| {
        let values = e.param(name).into_iter().flat_map(|p| &p.keyframes).filter_map(|k| k.value.as_f64());
        values.map(f64::abs).fold(e.f64_at(name, t).abs(), f64::max)
    };
    let delay = peak("initial_delay").max(peak("final_delay")).min(20.0) / 1000.0;
    let feedback = (peak("feedback") / 100.0).min(0.95);
    let echoes = if feedback > 0.0 { (-4.0 / feedback.log10()).ceil() } else { 0.0 };
    base.max(delay * (1.0 + echoes))
}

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
    let Some(def) = e.def() else { return };
    for p in &def.params {
        let v = e.params.get(p.id).map_or_else(|| e.missing_value(p).as_f64().unwrap_or(0.0), |q| q.scalar_at(t));
        // sanitise like the DSP would, so unchanged values compare equal
        let v = d.params().iter().find(|s| s.id == p.id).map_or(v as f32, |s| s.sanitize(v as f32));
        set_if_changed(d, p.id, v);
    }
}

/// Whether the instance carries the hidden [`REFERENCE_MODEL`] flag, so it runs the models fitted
/// to the reference's processing. An instance saved before those models existed has no flag and
/// keeps the processing it was made with.
pub(crate) fn uses_reference_model(e: &EffectInstance) -> bool {
    has_reference_model(&e.effect) && e.params.get(REFERENCE_MODEL).and_then(|p| p.value.as_bool()) == Some(true)
}

/// A new DSP instance for the project effect `e`, made for the model the instance asks for.
/// `warmup_s` is how long before the clip's first sample the chain's first sample lies (negative:
/// after it, when the render starts inside the clip), so the modulation's cycle starts at the
/// clip's first sample however the render was cut. Mixer inserts start with 0. For a
/// fresh seek, the mixer then restores the reference Flanger's phase on its own grid.
pub(crate) fn new_dsp(m: &Mapping, e: &EffectInstance, sample_rate: u32, channels: usize, warmup_s: f64) -> Option<Box<dyn AudioEffect>> {
    if !uses_reference_model(e) {
        return filmcraft_audio_dsp::create_effect(m.dsp, sample_rate as f32, channels);
    }
    // the Flanger's model has its own latency, so it is its own DSP effect; the others take a
    // model parameter
    let dsp = if m.dsp == "flanger" { "flanger_reference" } else { m.dsp };
    let mut d = filmcraft_audio_dsp::create_effect(dsp, sample_rate as f32, channels)?;
    d.set_param("model", 1.0);
    d.set_param("warmup", warmup_s as f32);
    Some(d)
}

/// A DSP instance configured like the project effect `e` at media time `t` (for the graphical
/// effect editors: [`AudioEffect::response_db`] / [`AudioEffect::transfer_db`]).
pub fn configured(e: &EffectInstance, t: Tick, sample_rate: u32) -> Option<Box<dyn AudioEffect>> {
    let m = mapping(&e.effect)?;
    let mut d = new_dsp(&m, e, sample_rate, 2, 0.0)?;
    (m.apply)(d.as_mut(), e, t);
    Some(d)
}

/// Processing latency (samples) of a project audio effect at `sample_rate`, for an instance saved
/// without the reference flag: the Flanger's reference model has its own latency, which [`configured`]
/// and the render paths report through the DSP they build.
pub fn latency(effect_id: &str, sample_rate: u32) -> usize {
    mapping(effect_id).and_then(|m| filmcraft_audio_dsp::create_effect(m.dsp, sample_rate as f32, 2)).map_or(0, |d| d.latency())
}

fn shelf(d: &mut dyn AudioEffect, kind: f32, freq: f32, gain: f32) {
    band(d, kind, freq, std::f32::consts::FRAC_1_SQRT_2);
    set_if_changed(d, "b1.gain", gain);
}

/// Whether a project audio effect has a DSP implementation (clip effects and mixer inserts).
pub fn supported(effect_id: &str) -> bool {
    mapping(effect_id).is_some()
}

fn band(d: &mut dyn AudioEffect, kind: f32, freq: f32, q: f32) {
    d.set_param("b1.on", 1.0);
    d.set_param("b1.type", kind);
    d.set_param("b1.freq", freq);
    d.set_param("b1.q", q);
}

/// The item's enabled, DSP-backed audio effects in rack order.
fn active(item: &TrackItem) -> Vec<(&EffectInstance, Mapping)> {
    item.effects.iter().filter(|e| e.enabled && !e.def().is_some_and(|d| d.intrinsic)).filter_map(|e| mapping(&e.effect).map(|m| (e, m))).collect()
}

/// Whether the item has audio effects that change its signal.
pub fn has_effects(item: &TrackItem) -> bool {
    !active(item).is_empty()
}

struct Chain {
    fx: Vec<Box<dyn AudioEffect>>,
    latency: usize,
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

fn structure_hash(item: &TrackItem, timing: &TrackItem) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (e, m) in active(item) {
        e.effect.hash(&mut h);
        m.dsp.hash(&mut h);
        uses_reference_model(e).hash(&mut h);
        if uses_reference_model(e) {
            // The sweep is summed over the stored clip's media time: a retimed or moved clip
            // starts a new chain.
            (timing.start.0, timing.duration.0, timing.source_in.0, timing.speed.to_bits(), timing.reverse, timing.frame_hold.map(|t| t.0)).hash(&mut h);
            // A contiguous cache hit keeps the phase accumulated under the previous automation.
            for id in ["rate", "speed", "mode"] {
                let Some(param) = e.param(id) else { continue };
                id.hash(&mut h);
                param.value.as_f64().map(f64::to_bits).hash(&mut h);
                param.keyframes.len().hash(&mut h);
                for key in &param.keyframes {
                    key.time.0.hash(&mut h);
                    key.value.as_f64().map(f64::to_bits).hash(&mut h);
                    std::mem::discriminant(&key.interp).hash(&mut h);
                    key.in_influence.to_bits().hash(&mut h);
                    key.out_influence.to_bits().hash(&mut h);
                }
            }
        }
        if e.effect == "convolution_reverb" {
            e.uses_convolution_room_decay().hash(&mut h);
        }
        if e.effect == "fft_filter" {
            e.uses_linear_fft_hz().hash(&mut h);
        }
    }
    h.finish()
}

const BLOCK: usize = 256;

/// Run `input` (planar, `input[c].len()` samples starting at timeline sample `in0`) through the
/// chain, setting keyframed parameters per block.
fn run(fx: &mut [Box<dyn AudioEffect>], act: &[(&EffectInstance, Mapping)], item: &TrackItem, timing: &TrackItem, in0: i64, input: &mut [Vec<f32>], sr: u32) {
    let n = input[0].len();
    let mut i = 0;
    while i < n {
        // absolute block grid: parameters update at the same samples however requests are cut
        let pos = in0 + i as i64;
        let end = (((pos.div_euclid(BLOCK as i64) + 1) * BLOCK as i64 - in0) as usize).min(n);
        let time = Tick::from_units(pos.div_euclid(BLOCK as i64) * BLOCK as i64, sr as i64);
        let classic = item.source_time_at(time);
        let fitted = timing.source_time_at(time);
        for ((e, m), d) in act.iter().zip(fx.iter_mut()) {
            (m.apply)(d.as_mut(), e, if uses_reference_model(e) { fitted } else { classic });
        }
        let mut chans: Vec<&mut [f32]> = input.iter_mut().map(|c| &mut c[i..end]).collect();
        for d in fx.iter_mut() {
            d.process(&mut chans);
        }
        i = end;
    }
}

/// Integrate on the same input grid as run. Outside the keyed interval the
/// rate is constant. Locate its near edge by media time, including on reverse clips.
fn sweep_cycles(rate: &filmcraft_project::Param, media: impl Fn(i64) -> Tick, hz: impl Fn(i64) -> f64, first: i64, seek: i64, sr: u32, block: i64) -> f64 {
    let (mut pos, end) = (first.min(seek), first.max(seek));
    let mut total = 0.0;
    if let (Some(a), Some(b)) = (rate.keyframes.first(), rate.keyframes.last())
        && a.time < b.time
        && pos < end
    {
        let reverse = media(pos) > media(end);
        let before = |x| if reverse { media(x) >= b.time } else { media(x) <= a.time };
        let mut lo = pos;
        let mut hi = end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if before(mid) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        total += hz(pos) * (lo - pos) as f64;
        pos = lo;
        while pos < end && media(pos) > a.time && media(pos) < b.time {
            let next = (pos + block - pos.rem_euclid(block)).min(end);
            total += hz(pos) * (next - pos) as f64;
            pos = next;
        }
    }
    total += hz(pos) * (end - pos) as f64;
    (if seek < first { -total } else { total }) / sr as f64
}

#[derive(Clone, Copy)]
struct SweepClock {
    sr: u32,
    first: i64,
    seek: i64,
    first_pre: i64,
}

fn mode_cuts(mode: &filmcraft_project::Param, media: impl Fn(i64) -> Tick, start: i64, limit: i64) -> Vec<i64> {
    let reverse = media(start) > media(limit);
    let mut cuts = vec![start, limit];
    for key in &mode.keyframes {
        let (mut lo, mut hi) = (start, limit);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if (media(mid) < key.time) != reverse {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        cuts.push(lo);
    }
    cuts.sort_unstable();
    cuts.dedup();
    // A ramped Mode (the Float keys `clipMixer.set` writes) switches between two keys, where
    // it crosses the half-way point the DSP rounds at: cut there too.
    let flanger = |pos: i64| mode.scalar_at(media(pos)) as f32 >= 0.5;
    let mut switches = Vec::new();
    for span in cuts.windows(2) {
        let (mut lo, mut hi) = (span[0], span[1] - 1);
        let last = flanger(hi);
        if flanger(lo) == last {
            continue;
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if flanger(mid) == last {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        switches.push(lo);
    }
    cuts.extend(switches);
    cuts.sort_unstable();
    cuts
}

/// Find each Mode change on run's absolute grid, including for reverse playback. The
/// reference chorus pauses during Flanger and latches its initial speed on its first
/// active block.
fn chorus_sweep(
    mode: &filmcraft_project::Param,
    media: impl Fn(i64) -> Tick,
    clock: &SweepClock,
    end: i64,
    cycles: impl Fn(i64, i64) -> f64,
) -> (i64, i64, f64) {
    let start = clock.first.min(clock.seek);
    let stop = clock.first.max(clock.seek);
    let limit = end.max(stop).saturating_add(1);
    let mut cuts = mode_cuts(mode, &media, start, limit);
    if let Err(index) = cuts.binary_search(&stop) {
        cuts.insert(index, stop);
    }
    let mut initial = None;
    let mut resumed = None;
    let mut total = 0.0;
    for span in cuts.windows(2) {
        let pos = span[0];
        if mode.scalar_at(media(pos)) as f32 >= 0.5 {
            continue;
        }
        if pos >= clock.first {
            initial.get_or_insert(pos);
        }
        if pos >= clock.seek {
            resumed.get_or_insert(pos);
        }
        if pos < stop {
            total += cycles(pos, span[1]);
        }
    }
    (initial.unwrap_or(clock.first), resumed.unwrap_or(clock.seek), if clock.seek < clock.first { -total } else { total })
}

fn seek_sweep(d: &mut dyn AudioEffect, e: &EffectInstance, item: &TrackItem, clock: &SweepClock, downstream: usize) {
    let control = match d.id() {
        "flanger_reference" | "phaser" => "rate",
        "chorus_flanger" if !e.flanger_mode_only() => "speed",
        _ => return,
    };
    if !uses_reference_model(e) {
        return;
    }
    let Some(spec) = d.params().iter().find(|s| s.id == control) else { return };
    let media = |pos: i64| item.source_time_at(Tick::from_units(pos.div_euclid(BLOCK as i64) * BLOCK as i64, clock.sr as i64));
    let rate = e.params.get(control);
    let hz = |pos| spec.sanitize(rate.map_or_else(|| f(e, control, media(pos)), |p| p.scalar_at(media(pos)) as f32)) as f64;
    let integrate = |from: i64, to: i64| {
        rate.map_or_else(|| hz(from) * (to - from) as f64 / clock.sr as f64, |rate| sweep_cycles(rate, media, hz, from, to, clock.sr, BLOCK as i64))
    };
    let (initial, resumed, cycles) = match e.param("mode") {
        Some(mode) if control == "speed" && !mode.keyframes.is_empty() => {
            chorus_sweep(mode, media, clock, item.end().to_units_floor(clock.sr as i64), integrate)
        }
        _ => (clock.first, clock.seek, integrate(clock.first, clock.seek)),
    };
    // This processor's first output precedes the final output by the remaining latency.
    let warmup = (clock.first_pre - downstream as i64) as f64 / clock.sr as f64;
    let seconds = filmcraft_audio_dsp::effects::sweep_warmup(d.id() == "flanger_reference", hz(initial), warmup as f32, cycles, hz(resumed));
    d.set_param("warmup", seconds);
}

/// Mixer inserts are timed on the sequence clock at the input of their pre/post rack.
pub(crate) fn seek_mixer_flanger(d: &mut dyn AudioEffect, e: &EffectInstance, sr: u32, first: i64, seek: i64, latency: usize) {
    use crate::mixer::PARAM_BLOCK;
    let Some(spec) = d.params().iter().find(|s| s.id == "rate") else { return };
    let media = |pos: i64| Tick::from_units(pos.div_euclid(PARAM_BLOCK) * PARAM_BLOCK - latency as i64, sr as i64);
    let hz = |pos| spec.sanitize(f(e, "rate", media(pos))) as f64;
    let cycles =
        e.param("rate").map_or_else(|| hz(first) * (seek - first) as f64 / sr as f64, |rate| sweep_cycles(rate, media, hz, first, seek, sr, PARAM_BLOCK));
    let seconds = filmcraft_audio_dsp::effects::sweep_warmup(true, hz(first), 0.0, cycles, hz(seek));
    d.set_param("warmup", seconds);
}

struct History<'a> {
    item: &'a TrackItem,
    timing: &'a TrackItem,
    read: &'a dyn Fn(i64, usize) -> Vec<Vec<f32>>,
    width: usize,
    pre: usize,
    latency: usize,
}

impl History<'_> {
    // The fitted Chorus freezes its delay line in Flanger mode. Collect only active
    // history, so a long pause cannot turn into a correspondingly large audio read.
    fn spans(&self, effect: &EffectInstance, clock: SweepClock) -> Vec<(i64, i64)> {
        if effect.effect != "chorus_flanger" || !uses_reference_model(effect) || clock.first >= clock.seek {
            return Vec::new();
        }
        let Some(mode) = effect.param("mode").filter(|p| p.is_animated()) else { return Vec::new() };
        let media = |pos: i64| self.timing.source_time_at(Tick::from_units(pos.div_euclid(BLOCK as i64) * BLOCK as i64, clock.sr as i64));
        let cuts = mode_cuts(mode, media, clock.first, clock.seek);
        let mut left = (chorus_preroll(effect) * clock.sr as f64).ceil() as i64;
        let mut spans = Vec::new();
        for pair in cuts.windows(2).rev() {
            if mode.scalar_at(media(pair[0])) as f32 >= 0.5 {
                continue;
            }
            let start = pair[0].max(pair[1] - left);
            spans.push((start, pair[1]));
            left -= pair[1] - start;
            if left == 0 {
                break;
            }
        }
        spans.reverse();
        spans
    }

    /// The paused insert needs the signal at its rack position. Warm up a separate
    /// prefix for each retained interval without advancing the live processors.
    fn input(&self, prefix: &[(&EffectInstance, Mapping)], clock: SweepClock, len: usize) -> Vec<Vec<f32>> {
        if prefix.is_empty() {
            return (self.read)(clock.seek, len);
        }
        let before = SweepClock { seek: clock.seek - self.pre as i64, ..clock };
        let mut upstream: Vec<_> = prefix.iter().filter_map(|(effect, mapping)| new_dsp(mapping, effect, clock.sr, self.width, 0.0)).collect();
        // the prefix's own paused inserts need their retained audio too; the prefix gets
        // shorter at every level, so this ends
        self.prime(prefix, &mut upstream, before);
        let mut input = (self.read)(before.seek, self.pre + len);
        run(&mut upstream, prefix, self.item, self.timing, before.seek, &mut input, clock.sr);
        input.into_iter().map(|channel| channel[self.pre..].to_vec()).collect()
    }

    fn prime(&self, act: &[(&EffectInstance, Mapping)], fx: &mut [Box<dyn AudioEffect>], clock: SweepClock) {
        let mut downstream = self.latency;
        for (index, ((effect, _), dsp)) in act.iter().zip(fx).enumerate() {
            downstream -= dsp.latency();
            let spans = self.spans(effect, clock);
            let origin = SweepClock { seek: spans.first().map_or(clock.seek, |s| s.0), ..clock };
            seek_sweep(dsp.as_mut(), effect, self.timing, &origin, downstream);
            for (start, end) in spans {
                let mut input = self.input(&act[..index], SweepClock { seek: start, ..clock }, (end - start) as usize);
                run(std::slice::from_mut(dsp), &act[index..=index], self.item, self.timing, start, &mut input, clock.sr);
            }
        }
    }
}

/// Process the item's audio for timeline samples `[a0, a0 + n)`. `read(x0, len)` returns the clip's
/// raw planar audio (2 channels, or 6 on a 5.1 track) for timeline samples `[x0, x0 + len)`
/// (silence outside the clip).
pub fn process(item: &TrackItem, a0: i64, n: usize, sr: u32, read: &dyn Fn(i64, usize) -> Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    process_for_source(item, item, crate::audio::Window { start: a0, frames: n, sr }, read, None, crate::mixer::MixContext::default())
}

pub(crate) fn process_for_source(
    item: &TrackItem,
    timing: &TrackItem,
    window: crate::audio::Window,
    read: &dyn Fn(i64, usize) -> Vec<Vec<f32>>,
    source: Option<&SharedSource>,
    context: crate::mixer::MixContext<'_>,
) -> Vec<Vec<f32>> {
    let crate::audio::Window { start: a0, frames: n, sr } = window;
    let anchor = timing.start;
    let width = read(a0, 0).len().max(1);
    let key = (item.id.0, structure_hash(item, timing), sr, width, source.map(|s| SourceIdentity(Arc::downgrade(s))));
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
            let tail = |time| {
                let classic = item.source_time_at(time);
                let fitted = timing.source_time_at(time);
                act.iter().map(|(e, m)| (m.preroll)(e, if uses_reference_model(e) { fitted } else { classic })).fold(0.0, f64::max)
            };
            let pre_s = tail(Tick::from_units(a0, sr as i64));
            let pre = (pre_s * sr as f64).ceil() as usize;
            // the chain's first sample lies `pre` before `a0`, and `a0` may be mid-clip (a seek or an In/Out range)
            // Transition handles extend source timing without moving the sweep origin.
            let start = anchor.to_units_floor(sr as i64);
            let into_clip = (a0 - start) as f64;
            let warmup_s = (pre as f64 - into_clip) / sr as f64;
            let mut fx: Vec<Box<dyn AudioEffect>> = Vec::new();
            for (e, m) in &act {
                if let Some(d) = new_dsp(m, e, sr, width, warmup_s) {
                    fx.push(d);
                }
            }
            let latency = fx.iter().map(|d| d.latency()).sum::<usize>();
            if act.iter().any(|(e, _)| uses_reference_model(e) && !e.flanger_mode_only()) {
                let first_tail = tail(anchor);
                let first_pre = (first_tail * sr as f64).ceil() as i64;
                let clock = SweepClock { sr, first: start + latency as i64 - first_pre, seek: a0 + latency as i64 - pre as i64, first_pre };
                History { item, timing, read, width, pre, latency }.prime(&act, &mut fx, clock);
            }
            let chain = Chain { fx, latency, next_out: a0 - pre as i64 };
            let x0 = a0 - pre as i64;
            (chain, read(x0 + latency as i64, pre + n), pre)
        }
    };
    let in0 = chain.next_out + chain.latency as i64;
    run(&mut chain.fx, &active(item), item, timing, in0, &mut input, sr);
    chain.next_out = a0 + n as i64;
    let out: Vec<Vec<f32>> = input.iter().map(|c| c[skip..].to_vec()).collect();
    // Discard the chain if any nested source read failed during pre-roll or processing.
    if context.error().is_some() {
        return out;
    }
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

    /// #6503: a new Convolution Reverb keeps a left-only source out of the right channel; one
    /// saved without the `reference_stereo` flag still hears the mono sum, as the DSP's own default.
    #[test]
    fn convolution_reverb_is_true_stereo_only_for_new_instances() {
        let new = filmcraft_project::find_effect("convolution_reverb").unwrap().instance();
        assert!(new.param(filmcraft_project::effect::REFERENCE_STEREO).is_some(), "a new instance has no flag");
        let mut saved = new.clone();
        saved.params.remove(filmcraft_project::effect::REFERENCE_STEREO);
        let left: Vec<f32> = (0..24_000).map(|i| if i < 2_000 { ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.5 } else { 0.0 }).collect();
        let run = |e: &EffectInstance| {
            let mut fx = configured(e, Tick::ZERO, 48000).unwrap();
            let (mut l, mut r) = (left.clone(), vec![0.0f32; left.len()]);
            fx.process(&mut [&mut l, &mut r]);
            (l, r)
        };
        let energy = |x: &[f32]| x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>();
        let (nl, nr) = run(&new);
        let (sl, sr) = run(&saved);
        assert!(energy(&nr) < energy(&nl) * 1e-9, "the new instance leaked the left source to the right");
        assert!(energy(&sr) > 1e-6, "the saved instance lost the mono sum");
        assert!(energy(&nr) < energy(&sr) * 1e-6, "the saved instance does not spread to the right");
        // the saved instance is the DSP's plain default
        let mut plain = filmcraft_audio_dsp::create_effect("convolution_reverb", 48000.0, 2).unwrap();
        plain.set_param("mix", 30.0);
        let (mut pl, mut pr) = (left.clone(), vec![0.0f32; left.len()]);
        plain.process(&mut [&mut pl, &mut pr]);
        assert!(pl.iter().zip(&sl).chain(pr.iter().zip(&sr)).all(|(a, b)| a.to_bits() == b.to_bits()), "a saved instance changed");
    }

    /// #6466: Room Size changes the late energy while preserving the early reflections.
    /// A saved effect keeps the earlier behavior of resampling the whole impulse.
    #[test]
    fn convolution_room_size_keeps_early_reflection_times() {
        use filmcraft_project::{ParamValue, effect::CONVOLUTION_ROOM_DECAY};

        let definition = filmcraft_project::find_effect("convolution_reverb").unwrap();
        let mut effect = definition.instance();
        effect.param_mut("impulse").unwrap().value = ParamValue::Choice(2);
        effect.param_mut("mix").unwrap().value = ParamValue::Float(100.0);
        let wet = |effect: &EffectInstance| {
            let mut dsp = configured(effect, Tick::ZERO, 48_000).unwrap();
            dsp.reset();
            let latency = dsp.latency();
            let mut signal = vec![0.0; 48_000];
            signal[0] = 1.0;
            dsp.process(&mut [&mut signal]);
            drop(signal.drain(..latency));
            signal
        };
        let full = wet(&effect);
        effect.param_mut("room_size").unwrap().value = ParamValue::Float(25.0);
        let small = wet(&effect);
        effect.params.remove(CONVOLUTION_ROOM_DECAY);
        let saved = wet(&effect);

        let energy = |x: &[f32]| x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        let difference_of_early_shapes = |left: &[f32], right: &[f32]| {
            let (left, right) = (&left[..2400], &right[..2400]);
            let scale = (energy(left) / energy(right)).sqrt();
            left.iter().zip(right).map(|(&l, &r)| (f64::from(l) - f64::from(r) * scale).powi(2)).sum::<f64>() / energy(left)
        };
        assert!(difference_of_early_shapes(&full, &small) < 1e-5, "early reflections kept their timings");
        assert!(energy(&small[14_400..]) < 0.6 * energy(&full[14_400..]), "a smaller room loses late energy");
        assert!(difference_of_early_shapes(&full, &saved) > 0.05, "an older instance still resamples the impulse");
    }

    /// #6500: the midpoint in Hz has the mean dB gain on a new linear curve.
    /// An old linear curve still measures its intervals on a logarithmic axis.
    #[test]
    fn fft_filter_new_linear_curve_interpolates_in_hertz() {
        use filmcraft_project::{ParamValue, effect::FFT_LINEAR_HZ};

        let mut effect = filmcraft_project::find_effect("fft_filter").unwrap().instance();
        effect.param_mut("p4_gain").unwrap().value = ParamValue::Float(6.0);
        effect.param_mut("p5_freq").unwrap().value = ParamValue::Float(2400.0);
        effect.param_mut("p5_gain").unwrap().value = ParamValue::Float(-12.0);
        let gain = |e: &EffectInstance, frequency| configured(e, Tick::ZERO, 48_000).unwrap().response_db(frequency).unwrap();
        let midpoint = gain(&effect, 1500.0);
        let mean = (gain(&effect, 600.0) + gain(&effect, 2400.0)) * 0.5;
        assert!((midpoint - mean).abs() < 0.01, "midpoint {midpoint}, end gains average {mean}");

        let mut saved = effect.clone();
        saved.params.remove(FFT_LINEAR_HZ);
        assert!(gain(&saved, 1500.0) < midpoint - 2.0);
        effect.param_mut("interp").unwrap().value = ParamValue::Choice(1);
        saved.params.remove("interp");
        assert_eq!(gain(&saved, 1500.0), gain(&effect, 1500.0), "saved instances missing Interpolation keep the earlier Smooth default");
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

    /// #6411, #6342: the hidden flag picks the model fitted to the reference; an instance saved
    /// without it gets the DSP it always had, with no latency and no warm-up.
    #[test]
    fn the_reference_flag_picks_the_model_and_a_saved_instance_keeps_the_classic_one() {
        for id in ["chorus_flanger", "flanger", "phaser", "analog_delay"] {
            let m = mapping(id).unwrap();
            let new = filmcraft_project::find_effect(id).unwrap().instance();
            assert!(uses_reference_model(&new), "{id}");
            let d = new_dsp(&m, &new, 48000, 2, 0.12).unwrap();
            if id == "flanger" {
                assert_eq!(d.id(), "flanger_reference");
                assert!(d.latency() > 0, "room for the early tap");
            } else {
                assert_eq!(d.id(), id);
                assert_eq!(d.param("model"), Some(1.0), "{id}");
                assert_eq!(d.latency(), 0, "{id}");
            }
            let mut saved = new.clone();
            saved.params.remove(REFERENCE_MODEL);
            assert!(!uses_reference_model(&saved));
            let c = new_dsp(&m, &saved, 48000, 2, 0.12).unwrap();
            assert_eq!(c.id(), id);
            assert_eq!(c.latency(), 0, "{id}");
            assert_ne!(c.param("model"), Some(1.0), "{id}");
        }
        // an effect with no model never takes the flag
        let mut other = filmcraft_project::find_effect("treble").unwrap().instance();
        other.params.insert(REFERENCE_MODEL.to_string(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Bool(true)));
        assert!(!uses_reference_model(&other));
    }

    #[test]
    fn chorus_latches_speed_only_when_active_and_skips_flanger_spans() {
        use filmcraft_project::{Param, ParamValue};
        let mut mode = Param::new(ParamValue::Choice(1));
        for (i, value) in [(0, 1), (256, 0), (512, 1), (1024, 0)] {
            mode.put_keyframe(Tick(i), ParamValue::Choice(value));
        }
        let media = |i: i64| Tick(i.div_euclid(256) * 256);
        let mut clock = SweepClock { sr: 48000, first: 0, seek: 704, first_pre: 0 };
        let duration = |a: i64, b: i64| (b - a) as f64;
        assert_eq!(chorus_sweep(&mode, media, &clock, 2048, duration), (256, 1024, 256.0));
        clock.seek = 1152;
        assert_eq!(chorus_sweep(&mode, media, &clock, 2048, duration), (256, 1152, 384.0));
        let reverse = |i| Tick(1024) - media(i);
        assert_eq!(chorus_sweep(&mode, reverse, &clock, 2048, duration).2, 512.0);
        // a Float ramp switches half-way between its keys, in both directions
        let mut ramp = Param::new(ParamValue::Float(0.0));
        ramp.put_keyframe(Tick(0), ParamValue::Float(0.0));
        ramp.put_keyframe(Tick(1024), ParamValue::Float(1.0));
        clock.seek = 1536;
        assert_eq!(chorus_sweep(&ramp, media, &clock, 2048, duration), (0, 1536, 512.0));
        assert_eq!(chorus_sweep(&ramp, reverse, &clock, 2048, duration), (768, 1536, 768.0));
    }

    #[test]
    fn constant_rate_tails_are_integrated_once_in_either_direction() {
        use filmcraft_project::{Param, ParamValue};
        let mut rate = Param::new(ParamValue::Float(1.0));
        rate.put_keyframe(Tick(0), ParamValue::Float(1.0));
        rate.put_keyframe(Tick(512), ParamValue::Float(2.0));
        for reverse in [false, true] {
            let count = std::cell::Cell::new(0);
            let media = |i: i64| {
                let grid = i.div_euclid(256) * 256;
                Tick(if reverse { 512 - grid } else { grid })
            };
            let hz = |i| {
                count.set(count.get() + 1);
                rate.scalar_at(media(i))
            };
            let end = 48_000 * 7200;
            let cycles = sweep_cycles(&rate, media, hz, 0, end, 48_000, BLOCK as i64);
            let expected = (hz(0) * 256.0 + hz(256) * 256.0 + hz(512) * (end - 512) as f64) / 48000.0;
            assert!((cycles - expected).abs() < 1e-8);
            assert!(count.get() < 10);
        }
    }

    #[test]
    fn reference_flanger_feedback_extends_the_classic_tail() {
        let mut e = filmcraft_project::find_effect("flanger").unwrap().instance();
        for (name, value) in [("initial_delay", 20.0), ("final_delay", 20.0), ("feedback", 95.0)] {
            e.param_mut(name).unwrap().value = filmcraft_project::ParamValue::Float(value);
        }
        let m = mapping("flanger").unwrap();
        assert!((m.preroll)(&e, Tick::ZERO) > 3.5);
        e.params.remove(REFERENCE_MODEL);
        assert_eq!((m.preroll)(&e, Tick::ZERO), 0.2);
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
    fn dynamics_keeps_its_compressor_time_limits() {
        // a saved Dynamics instance with times past the compressor's range renders as it did
        // at the range's ends: attack up to 300 ms, release up to 3000 ms
        use filmcraft_project::ParamValue;
        let render = |attack: f64, release: f64| {
            let mut inst = filmcraft_project::find_effect("dynamics").unwrap().instance();
            inst.param_mut("attack").unwrap().value = ParamValue::Float(attack);
            inst.param_mut("release").unwrap().value = ParamValue::Float(release);
            let mut fx = configured(&inst, Tick::ZERO, 48000).unwrap();
            let mut l = vec![0.01_f32; 48000];
            l[1000..24000].fill(0.9);
            let mut r = l.clone();
            fx.process(&mut [&mut l, &mut r]);
            l
        };
        assert_eq!(render(500.0, 5000.0), render(300.0, 3000.0));
    }

    /// Render a loud 6 kHz tone over low-level noise through `inst`.
    fn render_tone(inst: &EffectInstance) -> Vec<f32> {
        let mut fx = configured(inst, Tick::ZERO, 48000).unwrap();
        let mut l: Vec<f32> =
            (0..24000).map(|i| (i as f32 * std::f32::consts::TAU * 6000.0 / 48000.0).sin() * 0.8 + ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.02).collect();
        let mut r = l.clone();
        fx.process(&mut [&mut l, &mut r]);
        l
    }

    #[test]
    fn saved_dynamics_and_deesser_without_the_new_fields_keep_their_old_values() {
        use filmcraft_project::ParamValue::{Bool, Float};
        let strip = |id: &str, fields: &[&str], old: &[(&str, filmcraft_project::ParamValue)]| {
            let def = filmcraft_project::find_effect(id).unwrap();
            let mut saved = def.instance();
            for f in fields {
                saved.params.remove(*f);
            }
            let mut explicit = def.instance();
            for (k, v) in old {
                explicit.param_mut(k).unwrap().value = v.clone();
            }
            (def.instance(), saved, explicit)
        };
        let cases = [
            (
                "dynamics_rack",
                strip(
                    "dynamics_rack",
                    &["gate_threshold", "gate_attack", "gate_hold", "comp_on", "comp_ratio", "comp_attack", "comp_release", "exp_threshold", "exp_ratio"],
                    &[
                        ("gate_threshold", Float(-50.0)),
                        ("gate_attack", Float(2.0)),
                        ("gate_hold", Float(50.0)),
                        ("comp_on", Bool(true)),
                        ("comp_ratio", Float(2.0)),
                        ("comp_attack", Float(10.0)),
                        ("comp_release", Float(100.0)),
                        ("exp_threshold", Float(-60.0)),
                        ("exp_ratio", Float(2.0)),
                    ],
                ),
            ),
            ("deesser", strip("deesser", &["frequency", "threshold"], &[("frequency", Float(6000.0)), ("threshold", Float(-12.0))])),
        ];
        for (id, (fresh, saved, explicit)) in &cases {
            assert_eq!(render_tone(saved), render_tone(explicit), "{id}: absent fields render as before");
            assert_ne!(render_tone(saved), render_tone(fresh), "{id}: a new instance keeps the panel defaults");
        }
        // the saved Dynamics compressor still acts on a loud steady tone
        let peak = |v: &[f32]| v[12000..].iter().fold(0.0_f32, |m, x| m.max(x.abs()));
        assert!(peak(&render_tone(&cases[0].1.1)) < 0.8 * 0.9, "compressor on at 2:1 pulls the tone down");
    }

    #[test]
    fn editor_curves_follow_project_parameters() {
        let def = filmcraft_project::find_effect("graphic_eq").unwrap();
        let mut inst = def.instance();
        inst.param_mut("b6").unwrap().value = filmcraft_project::ParamValue::Float(9.0);
        let fx = configured(&inst, Tick::ZERO, 48000).unwrap();
        assert!((fx.response_db(1000.0).unwrap() - 9.0).abs() < 1.0);
        let def = filmcraft_project::find_effect("dynamics_rack").unwrap();
        let mut inst = def.instance();
        inst.param_mut("comp_on").unwrap().value = filmcraft_project::ParamValue::Bool(true);
        inst.param_mut("comp_ratio").unwrap().value = filmcraft_project::ParamValue::Float(2.0);
        let fx = configured(&inst, Tick::ZERO, 48000).unwrap();
        assert!((fx.transfer_db(0, 0.0).unwrap() + 10.0).abs() < 1e-3, "−20 dB threshold, 2:1");
        assert_eq!(latency("fft_filter", 48000), 2048);
        assert_eq!(latency("amplify", 48000), 0);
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

    /// #6411: a Scientific Filter, Chorus/Flanger, Flanger or Phaser saved before the defaults moved,
    /// without those fields, renders like one carrying the old values explicitly.
    #[test]
    fn saved_modulation_effects_keep_the_old_defaults() {
        use filmcraft_project::{
            Param,
            ParamValue::{Bool, Float},
        };
        let old: [(&str, Vec<(&str, filmcraft_project::ParamValue)>); 4] = [
            ("scientific_filter", vec![("order", Float(6.0)), ("cutoff", Float(1000.0)), ("gain", Float(0.0))]),
            ("chorus_flanger", vec![("speed", Float(0.8)), ("width", Float(50.0)), ("intensity", Float(30.0)), ("transience", Float(0.0))]),
            (
                "flanger",
                vec![
                    ("initial_delay", Float(1.0)),
                    ("final_delay", Float(5.0)),
                    ("stereo_phasing", Float(90.0)),
                    ("feedback", Float(50.0)),
                    ("rate", Float(0.5)),
                    ("sinusoidal", Bool(true)),
                    ("mix", Float(50.0)),
                ],
            ),
            (
                "phaser",
                vec![("stages", Float(4.0)), ("intensity", Float(100.0)), ("rate", Float(0.5)), ("phase_diff", Float(90.0)), ("upper_freq", Float(2500.0))],
            ),
        ];
        let render = |e: &EffectInstance| {
            let mut fx = configured(e, Tick::ZERO, 48000).unwrap();
            let mut l: Vec<f32> = (0..24000)
                .map(|i| (0.4 * (std::f32::consts::TAU * 330.0 * i as f32 / 48000.0).sin()) + 0.2 * (((i * 7919) % 1000) as f32 / 1000.0 - 0.5))
                .collect();
            let mut r = l.clone();
            fx.process(&mut [&mut l, &mut r]);
            l
        };
        for (id, fields) in old {
            let new = filmcraft_project::find_effect(id).unwrap().instance();
            let mut saved = new.clone();
            let mut explicit = new.clone();
            for (k, v) in fields {
                saved.params.remove(k);
                explicit.params.insert(k.into(), Param::new(v));
            }
            let kept = render(&saved);
            assert_eq!(kept, render(&explicit), "{id}: a saved instance renders like main's old defaults");
            assert_ne!(kept, render(&new), "{id}: a new instance uses the new defaults");
        }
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

    /// #6500: a new Notch Filter starts with its notches on and cuts 60 Hz hum; an instance saved
    /// before, without the on-fields, keeps passing it.
    #[test]
    fn new_notch_filter_cuts_hum_and_a_saved_one_does_not() {
        let new = filmcraft_project::find_effect("notch").unwrap().instance();
        let cut = tone_db(&new, 60.0);
        assert!(cut < -10.0, "60 Hz through a new Notch Filter: {cut} dB");
        let mut saved = new.clone();
        saved.params.retain(|k, _| !k.ends_with("_on"));
        let kept = tone_db(&saved, 60.0);
        assert!(kept > cut + 10.0 && kept.abs() < 1.0, "60 Hz through a saved Notch Filter: {kept} dB");
        // a saved preset that turns notch 2 on but omits where it sits keeps the old 120 Hz notch, not the new 180 Hz one
        let mut sparse = saved.clone();
        sparse.params.retain(|k, _| !k.starts_with('n'));
        sparse.params.insert("n2_on".into(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Bool(true)));
        let (at120, at180) = (tone_db(&sparse, 120.0), tone_db(&sparse, 180.0));
        assert!(at120 < at180 - 10.0, "sparse preset notch 2: {at120} dB at 120 Hz, {at180} dB at 180 Hz");
    }

    /// #6467: a GuitarSuite or Loudness Meter saved before the defaults moved, without those fields,
    /// still sounds (and aims) like the old defaults, not the new neutral ones.
    #[test]
    fn saved_guitar_suite_and_loudness_meter_keep_the_old_defaults() {
        use filmcraft_project::{Param, ParamValue};
        let render = |e: &EffectInstance| {
            let mut fx = configured(e, Tick::ZERO, 48000).unwrap();
            let mut l: Vec<f32> = (0..9600).map(|i| 0.6 * (std::f32::consts::TAU * 220.0 * i as f32 / 48000.0).sin()).collect();
            let mut r = l.clone();
            fx.process(&mut [&mut l, &mut r]);
            (l, fx.param("target"))
        };
        let new = filmcraft_project::find_effect("guitar_suite").unwrap().instance();
        let mut saved = new.clone();
        for id in ["compressor", "distortion", "amp"] {
            saved.params.remove(id);
        }
        let mut explicit = new.clone();
        explicit.params.insert("compressor".into(), Param::new(ParamValue::Float(30.0)));
        explicit.params.insert("distortion".into(), Param::new(ParamValue::Float(40.0)));
        explicit.params.insert("amp".into(), Param::new(ParamValue::Choice(1)));
        let (kept, _) = render(&saved);
        assert_eq!(kept, render(&explicit).0, "saved GuitarSuite renders like main's old defaults");
        assert_ne!(kept, render(&new).0, "a new GuitarSuite is neutral, so differs from a saved one");
        let meter = filmcraft_project::find_effect("loudness_radar").unwrap().instance();
        let mut saved = meter.clone();
        saved.params.remove("target");
        assert_eq!(render(&saved).1, Some(-23.0));
        assert_eq!(render(&meter).1, Some(-24.0));
    }
}
