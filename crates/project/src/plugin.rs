//! Third-party audio plug-ins as FilmCraft audio effects (`docs/audio-plugins.md`).
//!
//! A plug-in found on this computer ([`PluginDescriptor`], from a scan by the host in
//! `filmcraft-plugin-host`) becomes an audio effect with the id `plugin:<format>:<uid>`. Its
//! definition is built from the descriptor at run time and registered here, so [`crate::find_effect`]
//! finds it: `effects.apply`, `effects.setParam`, keyframes and Effect Controls treat it as any other
//! audio effect. The parameters are the plug-in's own, in its own units, stored in the instance's
//! `params` like every effect's, so they take keyframes. A VST3 parameter's own value is normalized
//! (0–1); when the plug-in's text for it reads as numbers, the descriptor keeps that text's numbers
//! ([`PluginParam::display`]) and the project stores and shows the number the plug-in would show
//! (−24 dB, not 0.0), mapped back to 0–1 for the plug-in.
//!
//! An applied instance also keeps a copy of the descriptor ([`crate::EffectInstance::plugin`]): the
//! project then knows the plug-in's format, id, location, name and parameters on a computer that
//! does not have it, so Effect Controls still shows its parameters and says it is missing, and the
//! audio passes through unchanged.
//!
//! Definitions are `&'static` like the built-in ones: each distinct descriptor is leaked once (the
//! leak is bounded by the plug-ins installed and the projects opened).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::effect::{EffectDef, EffectKind, ParamDef, ParamKind};
use crate::keyframe::ParamValue;

/// Prefix of every plug-in effect id: `plugin:<format>:<uid>`.
pub const ID_PREFIX: &str = "plugin:";

/// The Effects panel's top folder for plug-ins, and the first part of their category.
pub const FOLDER: &str = "Audio Plug-ins";

/// A plug-in format FilmCraft can host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginFormat {
    Vst3,
    Clap,
    Lv2,
    /// Audio Units (version 2), macOS only.
    #[serde(rename = "au")]
    AudioUnit,
}

impl PluginFormat {
    pub const ALL: [PluginFormat; 4] = [PluginFormat::Vst3, PluginFormat::Clap, PluginFormat::Lv2, PluginFormat::AudioUnit];

    /// The key in effect ids and automation (`vst3`, `clap`, `lv2`, `au`).
    pub fn key(self) -> &'static str {
        match self {
            PluginFormat::Vst3 => "vst3",
            PluginFormat::Clap => "clap",
            PluginFormat::Lv2 => "lv2",
            PluginFormat::AudioUnit => "au",
        }
    }

    pub fn from_key(key: &str) -> Option<PluginFormat> {
        PluginFormat::ALL.into_iter().find(|f| f.key().eq_ignore_ascii_case(key))
    }

    /// The format's name, shown as the Effects panel's sub-folder.
    pub fn name(self) -> &'static str {
        match self {
            PluginFormat::Vst3 => "VST3",
            PluginFormat::Clap => "CLAP",
            PluginFormat::Lv2 => "LV2",
            PluginFormat::AudioUnit => "Audio Units",
        }
    }

    fn category(self) -> &'static [&'static str] {
        match self {
            PluginFormat::Vst3 => &[FOLDER, "VST3"],
            PluginFormat::Clap => &[FOLDER, "CLAP"],
            PluginFormat::Lv2 => &[FOLDER, "LV2"],
            PluginFormat::AudioUnit => &[FOLDER, "Audio Units"],
        }
    }
}

/// How a plug-in parameter is edited.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum PluginParamKind {
    /// A number between `min` and `max`.
    Number {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        unit: String,
        /// Whole numbers only.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        integer: bool,
    },
    /// Off (`min`) or on (`max`).
    Toggle,
    /// One of a list of labelled values in the plug-in's units.
    Choice { options: Vec<(String, f64)> },
}

/// One parameter of a plug-in, in the plug-in's own units.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginParam {
    /// The plug-in's id for it (VST3 / CLAP / Audio Units: its number; LV2: its symbol or URI).
    pub id: String,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub kind: PluginParamKind,
    /// For a number: the value the plug-in shows at evenly spaced plug-in values from `min` to
    /// `max` (at least two, strictly rising or falling), read from its own text at scan time. When
    /// present, the project value is the shown value, from the first to the last, and [`Self::plain`]
    /// maps it back to the plug-in's value between the samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub display: Vec<f64>,
}

impl PluginParam {
    /// The [`Self::display`] table, when it is usable.
    fn curve(&self) -> Option<&[f64]> {
        let d = self.display.as_slice();
        // strictly one way: a flat step could not be read back (two plug-in values, one shown number)
        let rising = d.windows(2).all(|w| w[1] > w[0]);
        let falling = d.windows(2).all(|w| w[1] < w[0]);
        (d.len() >= 2 && d.iter().all(|v| v.is_finite()) && (rising || falling) && self.min.is_finite() && self.max.is_finite()).then_some(d)
    }

    /// The range of the project value (lowest, highest).
    pub fn range(&self) -> (f64, f64) {
        match self.curve() {
            Some(d) => {
                let (a, b) = (d[0], d[d.len() - 1]);
                (a.min(b), a.max(b))
            }
            None => (self.min.min(self.max), self.max.max(self.min)),
        }
    }

    /// The project value of a number for the plug-in value `plain`.
    pub fn shown(&self, plain: f64) -> f64 {
        let Some(d) = self.curve() else { return plain };
        let span = self.max - self.min;
        let t = if span == 0.0 { 0.0 } else { ((plain - self.min) / span).clamp(0.0, 1.0) * (d.len() - 1) as f64 };
        let i = (t.floor() as usize).min(d.len() - 2);
        d[i] + (d[i + 1] - d[i]) * (t - i as f64)
    }

    /// The project value a new instance starts with.
    pub fn default_value(&self) -> ParamValue {
        self.project_value(self.default)
    }

    /// The project value for the plug-in value `plain`, the reverse of [`Self::plain`]: what an edit
    /// made in the plug-in's own editor becomes.
    pub fn project_value(&self, plain: f64) -> ParamValue {
        match &self.kind {
            PluginParamKind::Number { .. } => ParamValue::Float(self.shown(plain)),
            PluginParamKind::Toggle => ParamValue::Bool(plain > (self.min + self.max) * 0.5),
            PluginParamKind::Choice { options } => ParamValue::Choice(nearest_option(options, plain) as u32),
        }
    }

    /// The plug-in value for a project value read as a number (`ParamValue::as_f64`: a toggle is
    /// 0 or 1, a choice its index).
    pub fn plain(&self, project: f64) -> f64 {
        match &self.kind {
            PluginParamKind::Number { integer, .. } => {
                let v = match self.curve() {
                    None => project.clamp(self.min.min(self.max), self.max.max(self.min)),
                    Some(d) => {
                        let (lo, hi) = self.range();
                        let v = project.clamp(lo, hi);
                        let rising = d[d.len() - 1] > d[0];
                        // the segment holding `v`, and where in it
                        let i = (0..d.len() - 1).find(|&i| if rising { v <= d[i + 1] } else { v >= d[i + 1] }).unwrap_or(d.len() - 2);
                        let width = d[i + 1] - d[i];
                        let f = if width == 0.0 { 0.0 } else { ((v - d[i]) / width).clamp(0.0, 1.0) };
                        self.min + (self.max - self.min) * (i as f64 + f) / (d.len() - 1) as f64
                    }
                };
                // a whole-number parameter takes whole numbers, between keyframes too
                let (lo, hi) = (self.min.min(self.max).ceil(), self.max.max(self.min).floor());
                if *integer && lo <= hi { v.round().clamp(lo, hi) } else { v }
            }
            PluginParamKind::Toggle => {
                if project >= 0.5 {
                    self.max
                } else {
                    self.min
                }
            }
            PluginParamKind::Choice { options } => {
                let i = project.round().max(0.0) as usize;
                options.get(i).or(options.last()).map_or(self.default, |o| o.1)
            }
        }
    }
}

fn nearest_option(options: &[(String, f64)], value: f64) -> usize {
    options.iter().enumerate().min_by(|a, b| (a.1.1 - value).abs().total_cmp(&(b.1.1 - value).abs())).map_or(0, |(i, _)| i)
}

/// A plug-in found on this computer (or remembered by a project).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    pub format: PluginFormat,
    /// The format's unique id for the plug-in (VST3: class id in hex; CLAP: its id; LV2: its URI;
    /// Audio Units: `type:subtype:manufacturer`).
    pub uid: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// The bundle or file it was found in (empty for Audio Units, which the system finds).
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub params: Vec<PluginParam>,
    /// Main audio input and output channels (0 when not known).
    #[serde(default)]
    pub inputs: u32,
    #[serde(default)]
    pub outputs: u32,
    /// What the host started the plug-in from at scan time, beyond what is described above
    /// (LV2: every port's index, type, direction and role): a library edited since is not run
    /// with the ports it now declares. Empty where the format has nothing more to compare.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native_layout: String,
}

impl PluginDescriptor {
    /// Its effect id, `plugin:<format>:<uid>`.
    pub fn effect_id(&self) -> String {
        format!("{ID_PREFIX}{}:{}", self.format.key(), self.uid)
    }

    pub fn param(&self, id: &str) -> Option<&PluginParam> {
        self.params.iter().find(|p| p.id == id)
    }
}

/// Whether `effect` is a plug-in effect id.
pub fn is_plugin_id(effect: &str) -> bool {
    effect.starts_with(ID_PREFIX)
}

/// The format and uid inside a plug-in effect id.
pub fn split_id(effect: &str) -> Option<(PluginFormat, &str)> {
    let rest = effect.strip_prefix(ID_PREFIX)?;
    let (format, uid) = rest.split_once(':')?;
    Some((PluginFormat::from_key(format)?, uid))
}

// ------------------------------------------------------------------ the registry

#[derive(Default)]
struct Registry {
    /// The last scan's plug-ins, in a stable order.
    scanned: Vec<PluginDescriptor>,
    /// Descriptors known from projects (plug-ins that may be missing here), by effect id.
    remembered: HashMap<String, PluginDescriptor>,
    /// Bumped whenever the scanned list changes.
    generation: u64,
}

fn registry() -> &'static RwLock<Registry> {
    static R: OnceLock<RwLock<Registry>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Leaked definitions, one per distinct descriptor (a rescan of the same plug-ins leaks nothing).
fn defs() -> &'static Mutex<HashMap<String, (PluginDescriptor, &'static EffectDef)>> {
    static D: OnceLock<Mutex<HashMap<String, (PluginDescriptor, &'static EffectDef)>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

/// Load failures by effect id (the host could not open or start the plug-in).
fn failures() -> &'static Mutex<HashMap<String, String>> {
    static F: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// Replaces the plug-ins found on this computer (a scan's result, or the saved list at start-up).
pub fn set_scanned(mut plugins: Vec<PluginDescriptor>) {
    // one entry per plug-in (the first found), whatever its names: then the display order
    let mut seen = std::collections::HashSet::new();
    plugins.retain(|p| seen.insert((p.format, p.uid.clone())));
    plugins.sort_by(|a, b| (a.format, a.name.to_lowercase(), &a.uid).cmp(&(b.format, b.name.to_lowercase(), &b.uid)));
    // the definitions and the list change together (the registry lock is taken first, then the
    // definitions'): a project read meanwhile never installs its older definition over a scanned one
    let mut r = registry().write().unwrap_or_else(|e| e.into_inner());
    for p in &plugins {
        define(p);
    }
    r.scanned = plugins;
    r.generation += 1;
    failures().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The plug-ins found by the last scan.
pub fn scanned() -> Vec<PluginDescriptor> {
    registry().read().unwrap_or_else(|e| e.into_inner()).scanned.clone()
}

/// Changes whenever [`set_scanned`] runs, so a panel can rebuild its rows.
pub fn generation() -> u64 {
    registry().read().unwrap_or_else(|e| e.into_inner()).generation
}

/// Remembers the descriptor a project carries, so its effect has a definition even where the
/// plug-in is not installed.
pub fn remember(descriptor: &PluginDescriptor) {
    let id = descriptor.effect_id();
    let mut r = registry().write().unwrap_or_else(|e| e.into_inner());
    if r.scanned.iter().any(|p| p.effect_id() == id) || r.remembered.get(&id) == Some(descriptor) {
        return;
    }
    r.remembered.insert(id, descriptor.clone());
    // defined under the registry lock: a scan cannot publish between the check and this
    define(descriptor);
}

/// Reads an effect instance's saved descriptor and [`remember`]s it.
pub(crate) fn read_saved<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Box<PluginDescriptor>>, D::Error> {
    let saved = <Option<Box<PluginDescriptor>> as serde::Deserialize>::deserialize(de)?;
    if let Some(d) = &saved {
        remember(d);
    }
    Ok(saved)
}

/// The descriptor for an effect id: the scanned plug-in first, else one a project remembered, else
/// the one its definition was made from.
pub fn descriptor(effect: &str) -> Option<PluginDescriptor> {
    let known = {
        let r = registry().read().unwrap_or_else(|e| e.into_inner());
        r.scanned.iter().find(|p| p.effect_id() == effect).cloned().or_else(|| r.remembered.get(effect).cloned())
    };
    known.or_else(|| defs().lock().unwrap_or_else(|e| e.into_inner()).get(effect).map(|(d, _)| d.clone()))
}

/// The plug-in the last scan found for this effect id: the only descriptor whose code may be
/// loaded. A project's saved descriptor is a portable reference (name, parameters, where it was
/// found on the computer that saved it), never authority to load a library from its path.
pub fn scanned_descriptor(effect: &str) -> Option<PluginDescriptor> {
    scanned_descriptor_at(effect).0
}

/// [`scanned_descriptor`] with the [`generation`] of the list it was read from (one read of the
/// registry: a rescan cannot fall between them).
pub fn scanned_descriptor_at(effect: &str) -> (Option<PluginDescriptor>, u64) {
    let r = registry().read().unwrap_or_else(|e| e.into_inner());
    (r.scanned.iter().find(|p| p.effect_id() == effect).cloned(), r.generation)
}

/// Whether the last scan found this plug-in.
pub fn is_scanned(effect: &str) -> bool {
    registry().read().unwrap_or_else(|e| e.into_inner()).scanned.iter().any(|p| p.effect_id() == effect)
}

/// The definition of a plug-in effect (see the module docs).
pub fn find_def(effect: &str) -> Option<&'static EffectDef> {
    if !is_plugin_id(effect) {
        return None;
    }
    if let Some((_, d)) = defs().lock().unwrap_or_else(|e| e.into_inner()).get(effect) {
        return Some(*d);
    }
    // looked up and defined under the registry lock, so a scan publishing meanwhile wins
    let r = registry().read().unwrap_or_else(|e| e.into_inner());
    let known = r.scanned.iter().find(|p| p.effect_id() == effect).or_else(|| r.remembered.get(effect)).cloned();
    known.map(|d| define(&d))
}

/// A plug-in effect whose name is `name` (case-insensitive), the scanned ones first.
pub fn find_def_by_name(name: &str) -> Option<&'static EffectDef> {
    let found = {
        let r = registry().read().unwrap_or_else(|e| e.into_inner());
        r.scanned.iter().chain(r.remembered.values()).find(|p| p.name.eq_ignore_ascii_case(name)).map(PluginDescriptor::effect_id)
    };
    found.and_then(|id| find_def(&id))
}

/// Records that the host could not load this plug-in (`None` clears it).
pub fn set_failure(effect: &str, reason: Option<String>) {
    let mut f = failures().lock().unwrap_or_else(|e| e.into_inner());
    match reason {
        Some(r) => {
            f.insert(effect.to_string(), r);
        }
        None => {
            f.remove(effect);
        }
    }
}

/// [`set_failure`] for a start made under scan `generation` ([`generation`]): ignored when the
/// list changed since, so a late answer about a retired entry never overwrites (or clears) what
/// is known of its replacement.
pub fn set_failure_at(effect: &str, generation: u64, reason: Option<String>) {
    // the registry lock is held while the failure is written: a scan, which clears the failures
    // under it, comes wholly before or after
    let r = registry().read().unwrap_or_else(|e| e.into_inner());
    if r.generation == generation {
        set_failure(effect, reason);
    }
}

/// Why this plug-in effect cannot run here, `None` when it can (as far as is known before it runs):
/// the host failed to load it, or the last scan did not find it. Only scanned plug-ins run, so a
/// file at the path a project saved is not enough (see [`scanned_descriptor`]).
///
/// It never touches the path a project saved: the project chooses it (on Windows a UNC path would
/// reach out to another computer), and Effect Controls asks on every draw.
pub fn missing_reason(effect: &str, saved: Option<&PluginDescriptor>) -> Option<String> {
    if let Some(r) = failures().lock().unwrap_or_else(|e| e.into_inner()).get(effect) {
        return Some(r.clone());
    }
    if is_scanned(effect) {
        return None;
    }
    // a saved copy naming another plug-in says nothing about this one
    let Some(d) = saved.filter(|d| d.effect_id() == effect).cloned().or_else(|| descriptor(effect)) else {
        return Some(format!("{effect} is not in your scanned plug-ins"));
    };
    Some(if d.path.is_empty() {
        format!("{} ({}) is not installed on this computer", d.name, d.format.name())
    } else if d.format == PluginFormat::AudioUnit {
        format!("{} ({}) was not found at {}", d.name, d.format.name(), d.path)
    } else {
        format!("{} ({}) is not in your scanned plug-ins: add its folder and rescan to use it", d.name, d.format.name())
    })
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

/// The definition of descriptor `d` (one per distinct descriptor, see [`define`]).
///
/// Unlike [`define`], it leaves the effect id's current definition alone: an instance saved with
/// an older descriptor reads its own, while new instances keep the scanned one.
pub fn def_for(d: &PluginDescriptor) -> &'static EffectDef {
    {
        let map = defs().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((known, def)) = map.get(&d.effect_id())
            && known == d
        {
            return def;
        }
    }
    variant(d)
}

/// Every definition leaked so far, by effect id: a descriptor seen before (two projects that
/// alternate between two versions of a plug-in) reuses its definition.
fn variants() -> &'static Mutex<HashMap<String, Vec<(PluginDescriptor, &'static EffectDef)>>> {
    static V: OnceLock<Mutex<HashMap<String, Vec<(PluginDescriptor, &'static EffectDef)>>>> = OnceLock::new();
    V.get_or_init(Default::default)
}

/// The descriptor definition `def` was made from (its defaults and ranges are that descriptor's),
/// whatever a rescan has published since; `None` for a built-in effect.
pub(crate) fn descriptor_of_def(def: &EffectDef) -> Option<PluginDescriptor> {
    if !is_plugin_id(def.id) {
        return None;
    }
    let made =
        variants().lock().unwrap_or_else(|e| e.into_inner()).get(def.id).and_then(|v| v.iter().find(|(_, d)| std::ptr::eq(*d, def)).map(|(p, _)| p.clone()));
    made.or_else(|| descriptor(def.id))
}

/// The definition for `d`, leaked once per distinct descriptor.
fn define(d: &PluginDescriptor) -> &'static EffectDef {
    let id = d.effect_id();
    let mut map = defs().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((known, def)) = map.get(&id)
        && known == d
    {
        return def;
    }
    let def = variant(d);
    map.insert(id, (d.clone(), def));
    def
}

/// The definition of descriptor `d`, made (and leaked) the first time it is seen.
fn variant(d: &PluginDescriptor) -> &'static EffectDef {
    let id = d.effect_id();
    let mut seen = variants().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, def)) = seen.get(&id).and_then(|v| v.iter().find(|(known, _)| known == d)) {
        return def;
    }
    let params = d
        .params
        .iter()
        .map(|p| {
            let kind = match &p.kind {
                PluginParamKind::Number { unit, integer } => {
                    let (min, max) = p.range();
                    let decimals = if *integer {
                        0
                    } else if max - min > 100.0 {
                        1
                    } else if max - min > 10.0 {
                        2
                    } else {
                        3
                    };
                    ParamKind::Float { min, max, soft_min: min, soft_max: max, unit: leak(unit), decimals }
                }
                PluginParamKind::Toggle => ParamKind::Bool,
                PluginParamKind::Choice { options } => {
                    let labels: Vec<&'static str> = options.iter().map(|o| leak(&o.0)).collect();
                    ParamKind::Choice(Box::leak(labels.into_boxed_slice()))
                }
            };
            ParamDef { id: leak(&p.id), label: leak(&p.name), kind, default: p.default_value(), animatable: true, group: None }
        })
        .collect();
    let def: &'static EffectDef = Box::leak(Box::new(EffectDef {
        id: leak(&id),
        name: leak(&d.name),
        kind: EffectKind::Audio,
        category: d.format.category(),
        params,
        intrinsic: false,
        accelerated: false,
        float32: true,
        yuv: false,
    }));
    seen.entry(id).or_default().push((d.clone(), def));
    def
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry is process-wide: tests that replace the scanned list take turns.
    fn turn() -> std::sync::MutexGuard<'static, ()> {
        static T: Mutex<()> = Mutex::new(());
        T.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn gain(uid: &str) -> PluginDescriptor {
        PluginDescriptor {
            format: PluginFormat::Clap,
            uid: uid.into(),
            name: format!("Test Gain {uid}"),
            vendor: String::new(),
            version: String::new(),
            path: "/nonexistent/test-gain.clap".into(),
            params: vec![
                PluginParam {
                    id: "0".into(),
                    name: "Gain".into(),
                    min: -24.0,
                    max: 12.0,
                    default: 0.0,
                    kind: PluginParamKind::Number { unit: "dB".into(), integer: false },
                    display: Vec::new(),
                },
                PluginParam {
                    id: "1".into(),
                    name: "Mode".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 1.0,
                    kind: PluginParamKind::Choice { options: vec![("Soft".into(), 0.0), ("Hard".into(), 1.0)] },
                    display: Vec::new(),
                },
            ],
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        }
    }

    #[test]
    fn a_scanned_plugin_is_an_audio_effect_with_its_parameters() {
        let _turn = turn();
        set_scanned(vec![gain("scanned")]);
        let def = crate::find_effect("plugin:clap:scanned").expect("registered");
        assert_eq!(def.kind, EffectKind::Audio);
        let inst = def.instance();
        assert!(inst.plugin.is_some(), "a new instance remembers its plug-in");
        assert_eq!(inst.params.get("1").map(|p| p.value.clone()), Some(ParamValue::Choice(1)));
        assert!(missing_reason("plugin:clap:scanned", None).is_none());
    }

    #[test]
    fn a_remembered_plugin_that_is_not_here_is_missing_but_keeps_its_parameters() {
        let d = gain("remembered");
        remember(&d);
        let def = crate::find_effect(&d.effect_id()).expect("a definition from the project's copy");
        assert!(def.param("0").is_some());
        assert!(missing_reason(&d.effect_id(), Some(&d)).is_some());
    }

    #[test]
    fn a_saved_path_is_not_looked_at_to_say_why_a_plugin_is_missing() {
        let _turn = turn();
        set_scanned(Vec::new());
        // nothing is at this path: only a look at the file system could tell, and none is made
        let gone = std::env::temp_dir().join(format!("fc-never-there-{}", std::process::id())).join("gain.clap");
        let d = PluginDescriptor { path: gone.to_string_lossy().into_owned(), ..gain("unscanned-path") };
        let reason = missing_reason(&d.effect_id(), Some(&d)).unwrap_or_default();
        assert!(reason.contains("is not in your scanned plug-ins"), "{reason}");
        assert!(!reason.contains(&d.path), "{reason}");
    }

    #[test]
    fn choices_and_toggles_map_to_plugin_values() {
        let d = gain("map");
        let mode = d.param("1").unwrap();
        assert!(mode.plain(0.0) < mode.plain(1.0));
        let toggle = PluginParam { id: "t".into(), name: "On".into(), min: 0.0, max: 1.0, default: 0.0, kind: PluginParamKind::Toggle, display: Vec::new() };
        assert!(toggle.plain(1.0) > toggle.plain(0.0));
        let n = d.param("0").unwrap();
        assert!(n.plain(100.0) <= n.max, "numbers stay in range");
    }

    #[test]
    fn a_normalized_number_with_the_plugins_own_numbers_is_shown_and_stored_in_them() {
        // a VST3 gain: 0..1 shows as −24..+12 dB, not evenly (0.5 shows 0 dB)
        let p = PluginParam {
            id: "7".into(),
            name: "Output".into(),
            min: 0.0,
            max: 1.0,
            default: 0.5,
            kind: PluginParamKind::Number { unit: "dB".into(), integer: false },
            display: vec![-24.0, -12.0, 0.0, 6.0, 12.0],
        };
        assert_eq!(p.range(), (-24.0, 12.0));
        assert_eq!(p.default_value(), ParamValue::Float(0.0));
        assert!((p.plain(0.0) - 0.5).abs() < 1e-9);
        assert!((p.plain(-18.0) - 0.125).abs() < 1e-9);
        assert!((p.plain(9.0) - 0.875).abs() < 1e-9);
        assert_eq!((p.plain(-100.0), p.plain(100.0)), (0.0, 1.0));
        for v in [0.0, 0.1, 0.37, 0.5, 0.9, 1.0] {
            assert!((p.plain(p.shown(v)) - v).abs() < 1e-9, "{v} round-trips");
        }
        // falling numbers work the same way; a table that is not monotonic is ignored
        let falling = PluginParam { display: vec![10.0, 0.0], ..p.clone() };
        assert!((falling.plain(2.5) - 0.75).abs() < 1e-9);
        let broken = PluginParam { display: vec![0.0, 1.0, 0.5], ..p.clone() };
        assert_eq!((broken.range(), broken.plain(0.3)), ((0.0, 1.0), 0.3));
        // a flat step could not be read back (0.25 would show 0 and go back as 0): it is ignored
        let flat = PluginParam { display: vec![0.0, 0.0, 1.0, 1.0, 1.0], default: 0.25, ..p };
        assert_eq!(flat.plain(flat.shown(0.25)), 0.25);
    }

    #[test]
    fn whole_number_parameters_take_whole_numbers() {
        let p = PluginParam {
            id: "n".into(),
            name: "Taps".into(),
            min: 0.0,
            max: 1000.0,
            default: 1.0,
            kind: PluginParamKind::Number { unit: String::new(), integer: true },
            display: Vec::new(),
        };
        assert_eq!((p.plain(12.5), p.plain(12.4), p.plain(2000.0)), (13.0, 12.0, 1000.0));
    }

    #[test]
    fn a_saved_instance_reads_back_with_its_plugin_and_values() {
        let _turn = turn();
        set_scanned(vec![gain("saved")]);
        let mut inst = crate::find_effect("plugin:clap:saved").unwrap().instance();
        inst.params.get_mut("0").unwrap().value = ParamValue::Float(-12.0);
        let json = serde_json::to_string(&inst).unwrap();
        // on another computer, where the plug-in is not installed
        set_scanned(Vec::new());
        let read: crate::effect::EffectInstance = serde_json::from_str(&json).unwrap();
        assert_eq!(read.params.get("0").map(|p| p.value.clone()), Some(ParamValue::Float(-12.0)));
        assert_eq!(read.plugin.as_ref().map(|d| d.uid.as_str()), Some("saved"));
        assert!(crate::find_effect("plugin:clap:saved").is_some_and(|d| d.param("1").is_some()), "reading it remembered the plug-in");
        assert!(missing_reason("plugin:clap:saved", read.plugin.as_deref()).is_some(), "and it is reported missing");
    }

    #[test]
    fn alternating_versions_of_a_plugin_reuse_their_definitions() {
        let _turn = turn();
        let v1 = PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "alternating".into(),
            name: "Alternating".into(),
            vendor: String::new(),
            version: "1".into(),
            path: String::new(),
            params: Vec::new(),
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        let v2 = PluginDescriptor { version: "2".into(), ..v1.clone() };
        let (a, b) = (define(&v1), define(&v2));
        assert!(!std::ptr::eq(a, b), "two versions, two definitions");
        for _ in 0..3 {
            assert!(std::ptr::eq(define(&v1), a) && std::ptr::eq(define(&v2), b), "no new definition per switch");
        }
    }

    #[test]
    fn a_plugin_listed_twice_under_two_names_is_kept_once() {
        let _turn = turn();
        let one = |uid: &str, name: &str| PluginDescriptor {
            format: PluginFormat::Clap,
            uid: uid.into(),
            name: name.into(),
            vendor: String::new(),
            version: String::new(),
            path: format!("/p/{name}.clap"),
            params: Vec::new(),
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        // the same plug-in found through two folders with two names, another one sorting between
        set_scanned(vec![one("dup", "Zeta"), one("mid", "Mid"), one("dup", "Alpha")]);
        let listed = scanned();
        assert_eq!(listed.iter().filter(|p| p.uid == "dup").count(), 1, "{listed:?}");
        assert_eq!(scanned_descriptor("plugin:clap:dup").map(|d| d.name), Some("Zeta".into()), "the first found");
        set_scanned(Vec::new());
    }

    #[test]
    fn a_plugin_is_found_by_its_id_never_by_a_name_an_import_gives() {
        let _turn = turn();
        let d = PluginDescriptor {
            format: PluginFormat::Clap,
            uid: "named".into(),
            name: "Gaussian Reverb".into(),
            vendor: String::new(),
            version: String::new(),
            path: "/p/named.clap".into(),
            params: Vec::new(),
            inputs: 2,
            outputs: 2,
            native_layout: String::new(),
        };
        set_scanned(vec![d]);
        assert!(crate::effect::find_effect_by_name("Gaussian Reverb").is_none(), "a foreign effect's name selects no plug-in");
        assert!(crate::effect::find_effect_by_name("plugin:clap:named").is_some(), "its own id does");
        set_scanned(Vec::new());
    }

    #[test]
    fn reading_an_instance_saved_with_an_older_descriptor_leaves_the_scanned_definition() {
        let _turn = turn();
        let scanned_one = gain("revised");
        let mut older = scanned_one.clone();
        older.params.truncate(1);
        older.params[0].name = "Old Gain".into();
        set_scanned(vec![scanned_one.clone()]);
        let id = scanned_one.effect_id();
        let inst = crate::effect::EffectInstance { plugin: Some(Box::new(older.clone())), ..crate::find_effect(&id).unwrap().instance() };
        let own = inst.def().unwrap();
        assert_eq!(own.params[0].label, "Old Gain", "the instance reads its own saved parameters");
        let current = crate::find_effect(&id).unwrap();
        assert_eq!(current.params.len(), scanned_one.params.len(), "new instances keep the scanned definition");
        assert_ne!(current.params[0].label, "Old Gain");
        set_scanned(Vec::new());
    }

    #[test]
    fn a_start_answered_after_a_rescan_says_nothing_about_the_new_entry() {
        let _turn = turn();
        set_scanned(vec![gain("late")]);
        let tried = generation();
        let id = gain("late").effect_id();
        set_scanned(vec![gain("late")]); // a rescan while the start was in flight
        set_failure_at(&id, tried, Some("the old entry did not start".into()));
        assert!(missing_reason(&id, None).is_none(), "the new entry is not marked failed");
        set_failure_at(&id, generation(), Some("it did not start".into()));
        assert!(missing_reason(&id, None).is_some(), "a start under the current list is recorded");
        set_scanned(Vec::new());
    }

    #[test]
    fn an_instance_carries_the_descriptor_its_defaults_come_from() {
        let _turn = turn();
        let old = gain("snapshot");
        set_scanned(vec![old.clone()]);
        let def = crate::find_effect(&old.effect_id()).unwrap();
        // a rescan publishes another version while the definition is held
        let mut new = old.clone();
        new.params[0].min = 0.0;
        new.params[0].max = 1.0;
        new.params[0].default = 0.5;
        set_scanned(vec![new]);
        let inst = def.instance();
        assert_eq!(inst.plugin.as_deref(), Some(&old), "the descriptor of the defaults");
        set_scanned(Vec::new());
    }
}
