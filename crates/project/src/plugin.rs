//! Third-party audio plug-ins as FilmCraft audio effects (`docs/audio-plugins.md`).
//!
//! A plug-in found on this computer ([`PluginDescriptor`], from a scan by the host in
//! `filmcraft-plugin-host`) becomes an audio effect with the id `plugin:<format>:<uid>`. Its
//! definition is built from the descriptor at run time and registered here, so [`crate::find_effect`]
//! finds it: `effects.apply`, `effects.setParam`, keyframes and Effect Controls treat it as any other
//! audio effect. The parameters are the plug-in's own, in its own units (VST3: its normalized 0–1
//! values), stored in the instance's `params` like every effect's, so they take keyframes.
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
}

impl PluginParam {
    /// The project value a new instance starts with.
    pub fn default_value(&self) -> ParamValue {
        match &self.kind {
            PluginParamKind::Number { .. } => ParamValue::Float(self.default),
            PluginParamKind::Toggle => ParamValue::Bool(self.default > (self.min + self.max) * 0.5),
            PluginParamKind::Choice { options } => ParamValue::Choice(nearest_option(options, self.default) as u32),
        }
    }

    /// The plug-in value for a project value read as a number (`ParamValue::as_f64`: a toggle is
    /// 0 or 1, a choice its index).
    pub fn plain(&self, project: f64) -> f64 {
        match &self.kind {
            PluginParamKind::Number { .. } => project.clamp(self.min.min(self.max), self.max.max(self.min)),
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
    plugins.sort_by(|a, b| (a.format, a.name.to_lowercase(), &a.uid).cmp(&(b.format, b.name.to_lowercase(), &b.uid)));
    plugins.dedup_by(|a, b| a.format == b.format && a.uid == b.uid);
    for p in &plugins {
        define(p);
    }
    let mut r = registry().write().unwrap_or_else(|e| e.into_inner());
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
    drop(r);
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
    descriptor(effect).map(|d| define(&d))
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

/// Why this plug-in effect cannot run here, `None` when it can (as far as is known before it runs):
/// the host failed to load it, or the last scan did not find it and its file is gone.
pub fn missing_reason(effect: &str, saved: Option<&PluginDescriptor>) -> Option<String> {
    if let Some(r) = failures().lock().unwrap_or_else(|e| e.into_inner()).get(effect) {
        return Some(r.clone());
    }
    if is_scanned(effect) {
        return None;
    }
    let d = saved.cloned().or_else(|| descriptor(effect))?;
    if d.format != PluginFormat::AudioUnit && !d.path.is_empty() && std::path::Path::new(&d.path).exists() {
        return None;
    }
    Some(if d.path.is_empty() {
        format!("{} ({}) is not installed on this computer", d.name, d.format.name())
    } else {
        format!("{} ({}) was not found at {}", d.name, d.format.name(), d.path)
    })
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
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
    let params = d
        .params
        .iter()
        .map(|p| {
            let kind = match &p.kind {
                PluginParamKind::Number { unit, integer } => {
                    let (min, max) = (p.min.min(p.max), p.max.max(p.min));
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
    map.insert(id, (d.clone(), def));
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
                },
                PluginParam {
                    id: "1".into(),
                    name: "Mode".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 1.0,
                    kind: PluginParamKind::Choice { options: vec![("Soft".into(), 0.0), ("Hard".into(), 1.0)] },
                },
            ],
            inputs: 2,
            outputs: 2,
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
    fn choices_and_toggles_map_to_plugin_values() {
        let d = gain("map");
        let mode = d.param("1").unwrap();
        assert!(mode.plain(0.0) < mode.plain(1.0));
        let toggle = PluginParam { id: "t".into(), name: "On".into(), min: 0.0, max: 1.0, default: 0.0, kind: PluginParamKind::Toggle };
        assert!(toggle.plain(1.0) > toggle.plain(0.0));
        let n = d.param("0").unwrap();
        assert!(n.plain(100.0) <= n.max, "numbers stay in range");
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
}
