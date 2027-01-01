//! Built-in text animation presets for graphic layers, plus user-saved presets.
//!
//! Each preset writes keyframes on the layer's existing parameters (opacity, position, scale,
//! rotation, tracking, Source Text, gradient, blur, reveal or glyph progress) in one undo step.
//! No new renderer state is involved: the animations evaluate through the normal graphic keyframe
//! path, appear in Effect Controls and can be edited or removed like any other keyframes.
//!
//! Custom presets are named bundles of a built-in animation with its duration, delay, direction and
//! easing, saved in `<data dir>/text-animation-presets.json`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use filmcraft_geom::Vec2;
use filmcraft_project::graphic::TEXT_LAYER;
use filmcraft_project::keyframe::{Interpolation, Keyframe, Param, ParamValue};
use filmcraft_project::{EffectInstance, ItemKind, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, str_p};
use crate::graphics::{layer_effect_index, target_clip};
use crate::{EngineError, Result, Session};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationPlacement {
    Start,
    End,
}

impl AnimationPlacement {
    pub fn name(self) -> &'static str {
        match self {
            AnimationPlacement::Start => "start",
            AnimationPlacement::End => "end",
        }
    }
}

/// One built-in animation preset offered by `graphics.animation.list`.
#[derive(Clone, Copy, Debug)]
pub struct AnimationPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub placement: AnimationPlacement,
    pub default_duration: f64,
    pub needs_direction: bool,
    pub text_only: bool,
    pub default_direction: Option<&'static str>,
}

pub const PRESETS: &[AnimationPreset] = &[
    AnimationPreset {
        id: "fade-in",
        name: "Fade In",
        description: "Fade the layer in from transparent to its current opacity.",
        placement: AnimationPlacement::Start,
        default_duration: 0.6,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "fade-out",
        name: "Fade Out",
        description: "Fade the layer out from its current opacity to transparent.",
        placement: AnimationPlacement::End,
        default_duration: 0.6,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "slide-in",
        name: "Slide In",
        description: "Slide the layer in from the chosen side to its current position.",
        placement: AnimationPlacement::Start,
        default_duration: 0.7,
        needs_direction: true,
        text_only: false,
        default_direction: Some("left"),
    },
    AnimationPreset {
        id: "slide-out",
        name: "Slide Out",
        description: "Slide the layer out to the chosen side from its current position.",
        placement: AnimationPlacement::End,
        default_duration: 0.7,
        needs_direction: true,
        text_only: false,
        default_direction: Some("right"),
    },
    AnimationPreset {
        id: "pop-in",
        name: "Pop In",
        description: "Scale and fade the layer in with a soft overshoot.",
        placement: AnimationPlacement::Start,
        default_duration: 0.55,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "zoom-in",
        name: "Zoom In",
        description: "Grow the layer from 60% to its current scale.",
        placement: AnimationPlacement::Start,
        default_duration: 0.5,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "typewriter",
        name: "Typewriter",
        description: "Reveal the text one character at a time.",
        placement: AnimationPlacement::Start,
        default_duration: 1.5,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "word-reveal",
        name: "Word Reveal",
        description: "Reveal the text one word at a time.",
        placement: AnimationPlacement::Start,
        default_duration: 1.5,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "light-sweep",
        name: "Light Sweep",
        description: "Sweep a light gradient across the layer and back to its fill colour.",
        placement: AnimationPlacement::Start,
        default_duration: 1.2,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "neon-pulse",
        name: "Neon Pulse",
        description: "Add a neon stroke and glow to the layer and pulse the halo.",
        placement: AnimationPlacement::Start,
        default_duration: 1.4,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "zoom-blur-in",
        name: "Zoom Blur In",
        description: "Zoom the layer in while its blur clears.",
        placement: AnimationPlacement::Start,
        default_duration: 0.8,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "glitch",
        name: "Glitch",
        description: "Jitter the layer sideways and flicker its opacity like a brief signal glitch.",
        placement: AnimationPlacement::Start,
        default_duration: 0.6,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "glyph-cascade",
        name: "Cascade",
        description: "Rise and scale each glyph into place in a cascade.",
        placement: AnimationPlacement::Start,
        default_duration: 1.4,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "glyph-wave",
        name: "Wave",
        description: "Send a travelling wave through the glyphs.",
        placement: AnimationPlacement::Start,
        default_duration: 1.5,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "glyph-bounce",
        name: "Bounce",
        description: "Bounce each glyph into place from below.",
        placement: AnimationPlacement::Start,
        default_duration: 1.2,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "glyph-spin",
        name: "Spin",
        description: "Rotate each glyph into place around its centre.",
        placement: AnimationPlacement::Start,
        default_duration: 1.4,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "mask-reveal",
        name: "Mask Reveal",
        description: "Wipe the layer in from the chosen side with its own reveal mask.",
        placement: AnimationPlacement::Start,
        default_duration: 0.8,
        needs_direction: true,
        text_only: false,
        default_direction: Some("left"),
    },
    AnimationPreset {
        id: "tracking-in",
        name: "Tracking In",
        description: "Tighten the letter spacing from wide to its current tracking.",
        placement: AnimationPlacement::Start,
        default_duration: 0.7,
        needs_direction: false,
        text_only: true,
        default_direction: None,
    },
    AnimationPreset {
        id: "shake",
        name: "Shake",
        description: "Shake the layer around its current position.",
        placement: AnimationPlacement::Start,
        default_duration: 0.55,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "bounce-in",
        name: "Bounce In",
        description: "Bounce the layer into place from above.",
        placement: AnimationPlacement::Start,
        default_duration: 0.9,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "pulse",
        name: "Pulse",
        description: "Pulse the layer's scale once and return to its current scale.",
        placement: AnimationPlacement::Start,
        default_duration: 0.7,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
    AnimationPreset {
        id: "spin-in",
        name: "Spin In",
        description: "Rotate and fade the layer into place.",
        placement: AnimationPlacement::Start,
        default_duration: 0.75,
        needs_direction: false,
        text_only: false,
        default_direction: None,
    },
];

const ANIMATION_PRESET_FILE: &str = "text-animation-presets.json";
const ANIMATION_PRESET_FORMAT: &str = "filmcraft.text-animation-presets";
const MAX_CUSTOM_PRESETS: usize = 100;
const MAX_PRESET_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PRESET_NAME_CHARS: usize = 100;

/// A user-saved text animation: a built-in animation pattern with its timing and direction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAnimationPreset {
    pub id: String,
    pub name: String,
    /// Built-in animation id this preset applies.
    pub base: String,
    pub duration: f64,
    #[serde(default)]
    pub delay: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default = "default_animation_easing")]
    pub easing: String,
}

fn default_animation_easing() -> String {
    "easeInOut".into()
}

#[derive(Serialize, Deserialize)]
struct AnimationPresetFile {
    format: String,
    version: u32,
    presets: Vec<CustomAnimationPreset>,
}

/// User-created text animation presets persisted in the application data directory.
#[derive(Default)]
pub struct AnimationPresetLibrary {
    user: Vec<CustomAnimationPreset>,
    dir: Option<PathBuf>,
    load_error: Option<String>,
}

impl AnimationPresetLibrary {
    /// Load saved presets from the app data directory. Invalid files are left untouched and reported.
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        self.user.clear();
        self.load_error = None;
        let path = data_dir.join(ANIMATION_PRESET_FILE);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                log::warn!("{}: {e}", path.display());
                self.load_error = Some(e.to_string());
                return;
            }
        };
        let mut bytes = Vec::new();
        let read = file.take(MAX_PRESET_FILE_BYTES.saturating_add(1)).read_to_end(&mut bytes);
        if let Err(e) = read {
            log::warn!("{}: {e}", path.display());
            self.load_error = Some(e.to_string());
            return;
        }
        match if bytes.len() as u64 > MAX_PRESET_FILE_BYTES {
            Err("text animation preset file exceeds the 1 MiB limit".into())
        } else {
            parse_animation_presets(&bytes)
        } {
            Ok(presets) => self.user = presets,
            Err(e) => {
                log::warn!("{}: {e}", path.display());
                self.load_error = Some(e);
            }
        }
    }

    /// All user-saved animation presets.
    pub fn all(&self) -> &[CustomAnimationPreset] {
        &self.user
    }

    /// Find a saved preset by id or case-insensitive name.
    pub fn find(&self, key: &str) -> Option<CustomAnimationPreset> {
        let key = key.trim();
        self.user.iter().find(|preset| preset.id == key || preset.name.eq_ignore_ascii_case(key)).cloned()
    }

    /// Save or replace a preset by case-insensitive name, persisting before updating memory.
    pub fn save(&mut self, mut preset: CustomAnimationPreset) -> std::result::Result<CustomAnimationPreset, String> {
        let name = clean_animation_preset_name(&preset.name)?;
        preset.name = name;
        let base = find_preset(preset.base.trim()).ok_or_else(|| format!("unknown built-in animation `{}`", preset.base))?;
        preset.base = base.id.to_string();
        preset = clean_animation_values(preset, base)?;
        let mut next = self.user.clone();
        let key = preset.name.to_lowercase();
        if let Some(existing) = next.iter_mut().find(|p| p.name.to_lowercase() == key) {
            preset.id = existing.id.clone();
            *existing = preset.clone();
        } else {
            if next.len() >= MAX_CUSTOM_PRESETS {
                return Err(format!("text animation preset limit ({MAX_CUSTOM_PRESETS}) reached"));
            }
            preset.id = next_custom_animation_id(&next, &preset.name);
            next.push(preset.clone());
        }
        self.persist(&next)?;
        self.user = next;
        Ok(preset)
    }

    /// Delete a preset by id or case-insensitive name. Returns the deleted name.
    pub fn delete(&mut self, key: &str) -> std::result::Result<Option<String>, String> {
        let key = key.trim();
        let Some(index) = self.user.iter().position(|p| p.id == key || p.name.eq_ignore_ascii_case(key)) else { return Ok(None) };
        let mut next = self.user.clone();
        let removed = next.remove(index);
        self.persist(&next)?;
        self.user = next;
        Ok(Some(removed.name))
    }

    fn persist(&self, presets: &[CustomAnimationPreset]) -> std::result::Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(format!("cannot save text animation presets because the existing file failed to load: {error}"));
        }
        let Some(dir) = &self.dir else { return Err("text animation preset persistence is not configured".into()) };
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create text animation preset directory: {e}"))?;
        let bytes = animation_preset_file_bytes(presets)?;
        if bytes.len() as u64 > MAX_PRESET_FILE_BYTES {
            return Err("text animation presets would exceed the 1 MiB file limit".into());
        }
        filmcraft_format::atomic_write(&dir.join(ANIMATION_PRESET_FILE), &bytes).map_err(|e| e.to_string())
    }
}

fn clean_animation_preset_name(raw: &str) -> std::result::Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_PRESET_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!("preset name must be 1–{MAX_PRESET_NAME_CHARS} printable characters"));
    }
    Ok(name.to_string())
}

fn clean_animation_values(mut preset: CustomAnimationPreset, base: &AnimationPreset) -> std::result::Result<CustomAnimationPreset, String> {
    if !preset.duration.is_finite() || preset.duration <= 0.0 || preset.duration > 3600.0 {
        return Err("preset duration must be a finite number of seconds greater than 0 and at most 3600".into());
    }
    if !preset.delay.is_finite() || preset.delay < 0.0 || preset.delay > 3600.0 {
        return Err("preset delay must be a finite number of seconds between 0 and 3600".into());
    }
    let easing = Easing::parse(Some(preset.easing.as_str()), "graphics.animation").map_err(|_| format!("unknown easing `{}`", preset.easing))?;
    preset.easing = easing.name().to_string();
    if base.needs_direction {
        let direction = Direction::parse(preset.direction.as_deref(), base.default_direction.unwrap_or("left"), "graphics.animation")
            .map_err(|_| format!("unknown direction `{}`", preset.direction.as_deref().unwrap_or("")))?;
        preset.direction = Some(direction.name().to_string());
    } else {
        preset.direction = None;
    }
    Ok(preset)
}

fn animation_preset_slug(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("preset");
    }
    out.truncate(64);
    out
}

fn next_custom_animation_id(existing: &[CustomAnimationPreset], name: &str) -> String {
    let base = format!("custom-{}", animation_preset_slug(name));
    if !existing.iter().any(|p| p.id == base) {
        return base;
    }
    for n in 2u64.. {
        let candidate = format!("{base}-{n}");
        if !existing.iter().any(|p| p.id == candidate) {
            return candidate;
        }
    }
    base
}

fn animation_preset_file_bytes(presets: &[CustomAnimationPreset]) -> std::result::Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(&AnimationPresetFile { format: ANIMATION_PRESET_FORMAT.into(), version: 1, presets: presets.to_vec() })
        .map_err(|e| format!("could not serialize text animation presets: {e}"))
}

fn parse_animation_presets(bytes: &[u8]) -> std::result::Result<Vec<CustomAnimationPreset>, String> {
    if bytes.len() as u64 > MAX_PRESET_FILE_BYTES {
        return Err("text animation preset file exceeds the 1 MiB limit".into());
    }
    let file: AnimationPresetFile = serde_json::from_slice(bytes).map_err(|e| format!("invalid text animation preset file: {e}"))?;
    if file.format != ANIMATION_PRESET_FORMAT {
        return Err(format!("not a text animation preset file (format `{}`)", file.format));
    }
    if file.version != 1 {
        return Err(format!("unsupported text animation preset version {}", file.version));
    }
    if file.presets.len() > MAX_CUSTOM_PRESETS {
        return Err(format!("text animation preset file exceeds the {MAX_CUSTOM_PRESETS} preset limit"));
    }
    let mut ids = std::collections::HashSet::new();
    let mut names = std::collections::HashSet::new();
    let mut presets = Vec::with_capacity(file.presets.len());
    for mut preset in file.presets {
        let name = clean_animation_preset_name(&preset.name)?;
        if preset.id.is_empty() || preset.id.len() > 100 || !preset.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("text animation preset file contains an invalid preset id".into());
        }
        if !ids.insert(preset.id.clone()) {
            return Err("text animation preset file contains duplicate preset ids".into());
        }
        if !names.insert(name.to_lowercase()) {
            return Err("text animation preset file contains duplicate preset names".into());
        }
        preset.name = name.clone();
        let base = find_preset(preset.base.trim()).ok_or_else(|| format!("text animation preset `{name}` is based on unknown animation `{}`", preset.base))?;
        preset.base = base.id.to_string();
        preset = clean_animation_values(preset, base)?;
        presets.push(preset);
    }
    Ok(presets)
}

/// One entry of the animation picker: a built-in preset or a user-saved custom preset.
#[derive(Clone, Debug)]
pub struct AnimationPresetEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub placement: AnimationPlacement,
    pub default_duration: f64,
    pub default_delay: f64,
    pub needs_direction: bool,
    pub text_only: bool,
    pub default_direction: Option<String>,
    pub default_easing: String,
    pub custom: bool,
    pub base: Option<String>,
}

pub fn presets() -> &'static [AnimationPreset] {
    PRESETS
}

pub fn preset_entries(s: &Session) -> Vec<AnimationPresetEntry> {
    let mut out: Vec<AnimationPresetEntry> = PRESETS
        .iter()
        .map(|preset| AnimationPresetEntry {
            id: preset.id.into(),
            name: preset.name.into(),
            description: preset.description.into(),
            placement: preset.placement,
            default_duration: preset.default_duration,
            default_delay: 0.0,
            needs_direction: preset.needs_direction,
            text_only: preset.text_only,
            default_direction: preset.default_direction.map(str::to_string),
            default_easing: "easeInOut".into(),
            custom: false,
            base: None,
        })
        .collect();
    for custom in s.animation_presets.all() {
        let Some(base) = find_preset(&custom.base) else { continue };
        out.push(AnimationPresetEntry {
            id: custom.id.clone(),
            name: custom.name.clone(),
            description: base.description.into(),
            placement: base.placement,
            default_duration: custom.duration,
            default_delay: custom.delay,
            needs_direction: base.needs_direction,
            text_only: base.text_only,
            default_direction: custom.direction.clone().or_else(|| base.default_direction.map(str::to_string)),
            default_easing: custom.easing.clone(),
            custom: true,
            base: Some(base.id.into()),
        });
    }
    out
}

fn find_preset(key: &str) -> Option<&'static AnimationPreset> {
    PRESETS.iter().find(|preset| preset.id == key).or_else(|| PRESETS.iter().find(|preset| preset.name.eq_ignore_ascii_case(key)))
}

fn entry_json(entry: &AnimationPresetEntry) -> Value {
    json!({
        "id": entry.id,
        "name": entry.name,
        "description": entry.description,
        "placement": entry.placement.name(),
        "durationSeconds": entry.default_duration,
        "delaySeconds": entry.default_delay,
        "needsDirection": entry.needs_direction,
        "textOnly": entry.text_only,
        "defaultDirection": entry.default_direction,
        "defaultEasing": entry.default_easing,
        "custom": entry.custom,
        "basedOn": entry.base,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Easing {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
}

impl Easing {
    fn parse(value: Option<&str>, cmd: &str) -> Result<Self> {
        Self::parse_or(value, Easing::EaseInOut, cmd)
    }

    fn parse_or(value: Option<&str>, default: Easing, cmd: &str) -> Result<Self> {
        let Some(value) = value else { return Ok(default) };
        match value.to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "linear" => Ok(Easing::Linear),
            "easein" => Ok(Easing::EaseIn),
            "easeout" => Ok(Easing::EaseOut),
            "easeinout" => Ok(Easing::EaseInOut),
            other => Err(bad(cmd, format!("unknown easing `{other}`: use linear, easeIn, easeOut or easeInOut"))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Easing::Linear => "linear",
            Easing::EaseIn => "easeIn",
            Easing::EaseOut => "easeOut",
            Easing::EaseInOut => "easeInOut",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Left,
    Right,
    Top,
    Bottom,
}

impl Direction {
    fn parse(value: Option<&str>, default: &str, cmd: &str) -> Result<Self> {
        let value = value.unwrap_or(default).to_ascii_lowercase();
        match value.as_str() {
            "left" => Ok(Direction::Left),
            "right" => Ok(Direction::Right),
            "top" | "up" => Ok(Direction::Top),
            "bottom" | "down" => Ok(Direction::Bottom),
            other => Err(bad(cmd, format!("unknown direction `{other}`: use left, right, top or bottom"))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Top => "top",
            Direction::Bottom => "bottom",
        }
    }

    fn vector(self, frame: (u32, u32)) -> (f64, f64) {
        let horizontal = frame.0 as f64 * 0.25;
        let vertical = frame.1 as f64 * 0.25;
        match self {
            Direction::Left => (-horizontal, 0.0),
            Direction::Right => (horizontal, 0.0),
            Direction::Top => (0.0, -vertical),
            Direction::Bottom => (0.0, vertical),
        }
    }
}

fn default_param(effect: &str, id: &str) -> Option<ParamValue> {
    filmcraft_project::find_effect(effect)?.param(id).map(|param| param.default.clone())
}

fn base_param(e: &EffectInstance, id: &str) -> Option<ParamValue> {
    e.params.get(id).map(|param| param.value.clone()).or_else(|| default_param(&e.effect, id))
}

fn base_float(e: &EffectInstance, id: &str, fallback: f64) -> f64 {
    match base_param(e, id) {
        Some(ParamValue::Float(value)) => value,
        _ => fallback,
    }
}

fn base_position(e: &EffectInstance, frame: (u32, u32)) -> Vec2 {
    match base_param(e, "position") {
        Some(ParamValue::Vec2(position)) => {
            Vec2::new(if position.x.is_nan() { frame.0 as f64 / 2.0 } else { position.x }, if position.y.is_nan() { frame.1 as f64 / 2.0 } else { position.y })
        }
        _ => Vec2::new(frame.0 as f64 / 2.0, frame.1 as f64 / 2.0),
    }
}

fn param_mut<'a>(e: &'a mut EffectInstance, id: &str) -> Option<&'a mut Param> {
    if !e.params.contains_key(id) {
        let value = default_param(&e.effect, id)?;
        e.params.insert(id.to_string(), Param::new(value));
    }
    e.params.get_mut(id)
}

fn word_prefixes(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        let ends_word = !ch.is_whitespace() && chars.get(index + 1).is_none_or(|next| next.is_whitespace());
        if ends_word {
            out.push(chars[..=index].iter().collect());
        }
    }
    if out.last().is_none_or(|last| last != text) {
        out.push(text.to_string());
    }
    out
}

fn lighten_color(base: [f32; 4], amount: f32) -> [f32; 4] {
    let t = amount.clamp(0.0, 1.0);
    let mix = |a: f32, b: f32| a + (b - a) * t;
    [mix(base[0], 1.0), mix(base[1], 1.0), mix(base[2], 1.0), base[3]]
}

fn sheen_color(base: [f32; 4]) -> [f32; 4] {
    // Warm-white highlight: visible on dark fills and as a gentle warm tint on white fills.
    const LIGHT: [f32; 3] = [1.0, 0.92, 0.65];
    let mix = |a: f32, b: f32| a + (b - a) * 0.65;
    [mix(base[0], LIGHT[0]), mix(base[1], LIGHT[1]), mix(base[2], LIGHT[2]), base[3]]
}

fn timed_keys(start: Tick, duration: Tick, points: &[(f64, ParamValue)]) -> Vec<Keyframe> {
    let mut times: BTreeMap<Tick, ParamValue> = BTreeMap::new();
    for (fraction, value) in points {
        let fraction = fraction.clamp(0.0, 1.0);
        let offset = Tick((duration.0 as f64 * fraction).round() as i64);
        times.insert(start + offset, value.clone());
    }
    times.into_iter().map(|(time, value)| Keyframe::new(time, value)).collect()
}

fn ease_keys(keys: &mut [Keyframe], easing: Easing) {
    let count = keys.len();
    if count < 2 {
        return;
    }
    for key in keys.iter_mut() {
        key.interp = Interpolation::Linear;
    }
    if matches!(easing, Easing::EaseIn | Easing::EaseInOut) {
        keys[0].interp = Interpolation::EaseOut;
    }
    if matches!(easing, Easing::EaseOut | Easing::EaseInOut) {
        keys[count - 1].interp = Interpolation::EaseIn;
    }
}

fn frame_rate(s: &Session) -> FrameRate {
    s.active_sequence().map(|q| q.settings.frame_rate).unwrap_or(FrameRate::FPS_24)
}

fn canvas_size(s: &Session, it: &TrackItem) -> (u32, u32) {
    match s.project.item(it.item).map(|item| &item.kind) {
        Some(ItemKind::Graphic { width, height, .. }) => (*width, *height),
        _ => s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080)),
    }
}

fn duration_seconds(p: &Value, default_duration: f64, cmd: &str) -> Result<f64> {
    let value = p.get("duration").or_else(|| p.get("durationSeconds")).map(|value| value.as_f64()).unwrap_or(Some(default_duration));
    let value = value.ok_or_else(|| bad(cmd, "`duration` must be a number of seconds"))?;
    if !value.is_finite() || value <= 0.0 {
        return Err(bad(cmd, "`duration` must be a positive number of seconds"));
    }
    Ok(value)
}

fn delay_seconds(p: &Value, default_delay: f64, cmd: &str) -> Result<f64> {
    let value = p.get("delay").or_else(|| p.get("delaySeconds")).and_then(Value::as_f64).unwrap_or(default_delay);
    if !value.is_finite() || value < 0.0 {
        return Err(bad(cmd, "`delay` must be a non-negative number of seconds"));
    }
    Ok(value)
}

fn clip_bounds(duration: Tick, placement: AnimationPlacement, clip_start: Tick, clip_len: Tick, rate: FrameRate, delay_ticks: Tick) -> Result<(Tick, Tick)> {
    let frame = rate.frame_duration();
    if duration <= Tick::ZERO {
        return Err(bad("graphics.animation.apply", "the animation needs at least one frame"));
    }
    match placement {
        AnimationPlacement::Start => {
            if delay_ticks >= clip_len {
                return Err(bad("graphics.animation.apply", "`delay` leaves no time for the animation in the clip"));
            }
            let available = clip_len - delay_ticks;
            let duration = duration.min(available).max(frame.min(available));
            let start = clip_start + delay_ticks;
            Ok((start, duration))
        }
        AnimationPlacement::End => {
            if delay_ticks >= clip_len {
                return Err(bad("graphics.animation.apply", "`delay` leaves no time for the animation in the clip"));
            }
            let end = clip_start + clip_len - delay_ticks;
            let available = end - clip_start;
            let duration = duration.min(available).max(frame.min(available));
            let start = end - duration;
            Ok((start, duration))
        }
    }
}

struct BuiltProperty {
    id: &'static str,
    base: ParamValue,
    keys: Vec<Keyframe>,
}

struct BuildTiming {
    start: Tick,
    duration: Tick,
    duration_frames: i64,
    direction: Direction,
    easing: Easing,
}

fn build_preset(preset: &AnimationPreset, e: &EffectInstance, frame: (u32, u32), timing: BuildTiming, cmd: &str) -> Result<Vec<BuiltProperty>> {
    let BuildTiming { start, duration, duration_frames, direction, easing } = timing;
    let mut out: Vec<BuiltProperty> = Vec::new();
    let opacity_value = base_float(e, "opacity", 100.0);
    let opacity = ParamValue::Float(opacity_value);
    let scale = base_float(e, "scale", 100.0);
    let rotation = base_float(e, "rotation", 0.0);
    let position = base_position(e, frame);
    let mut push = |id: &'static str, base: ParamValue, mut keys: Vec<Keyframe>, ease: bool| {
        if ease {
            ease_keys(&mut keys, easing);
        }
        if !keys.is_empty() {
            out.push(BuiltProperty { id, base, keys });
        }
    };
    match preset.id {
        "fade-in" => {
            let end = opacity.clone();
            push("opacity", opacity.clone(), timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (1.0, end)]), true);
        }
        "fade-out" => {
            push("opacity", opacity.clone(), timed_keys(start, duration, &[(0.0, opacity), (1.0, ParamValue::Float(0.0))]), true);
        }
        "slide-in" => {
            let (dx, dy) = direction.vector(frame);
            let start_pos = Vec2::new(position.x + dx, position.y + dy);
            push(
                "position",
                ParamValue::Vec2(position),
                timed_keys(start, duration, &[(0.0, ParamValue::Vec2(start_pos)), (1.0, ParamValue::Vec2(position))]),
                true,
            );
        }
        "slide-out" => {
            let (dx, dy) = direction.vector(frame);
            let end_pos = Vec2::new(position.x + dx, position.y + dy);
            push(
                "position",
                ParamValue::Vec2(position),
                timed_keys(start, duration, &[(0.0, ParamValue::Vec2(position)), (1.0, ParamValue::Vec2(end_pos))]),
                true,
            );
        }
        "pop-in" => {
            push("opacity", opacity.clone(), timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (0.6, opacity.clone()), (1.0, opacity)]), true);
            push(
                "scale",
                ParamValue::Float(scale),
                timed_keys(
                    start,
                    duration,
                    &[(0.0, ParamValue::Float(scale * 0.55)), (0.65, ParamValue::Float(scale * 1.04)), (1.0, ParamValue::Float(scale))],
                ),
                true,
            );
        }
        "zoom-in" => {
            push(
                "scale",
                ParamValue::Float(scale),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(scale * 0.6)), (1.0, ParamValue::Float(scale))]),
                true,
            );
        }
        "tracking-in" => {
            let tracking = base_float(e, "tracking", 0.0);
            push(
                "tracking",
                ParamValue::Float(tracking),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(tracking + 200.0)), (1.0, ParamValue::Float(tracking))]),
                true,
            );
        }
        "typewriter" => {
            let text = match base_param(e, "text") {
                Some(ParamValue::Text(text)) => text,
                _ => String::new(),
            };
            let chars: Vec<char> = text.chars().collect();
            if chars.is_empty() {
                return Err(bad(cmd, "the text layer has no text to reveal"));
            }
            let steps = chars.len().min(duration_frames.max(1) as usize).max(1);
            let mut times: BTreeMap<Tick, ParamValue> = BTreeMap::new();
            for step in 0..=steps {
                let count = (chars.len() * step).div_ceil(steps);
                let time = start + Tick((duration.0 as f64 * step as f64 / steps as f64).round() as i64);
                times.insert(time, ParamValue::Text(chars[..count.min(chars.len())].iter().collect()));
            }
            let mut keys: Vec<Keyframe> = times.into_iter().map(|(time, value)| Keyframe::new(time, value)).collect();
            for key in &mut keys {
                key.interp = Interpolation::Hold;
            }
            push("text", ParamValue::Text(text), keys, false);
        }
        "word-reveal" => {
            let text = match base_param(e, "text") {
                Some(ParamValue::Text(text)) => text,
                _ => String::new(),
            };
            let words = word_prefixes(&text);
            if words.is_empty() || text.trim().is_empty() {
                return Err(bad(cmd, "the text layer has no text to reveal"));
            }
            let steps = words.len().min(duration_frames.max(1) as usize).max(1);
            let mut times: BTreeMap<Tick, ParamValue> = BTreeMap::new();
            for step in 0..=steps {
                let count = (words.len() * step).div_ceil(steps);
                let prefix = if count == 0 { String::new() } else { words[count.min(words.len()) - 1].clone() };
                let time = start + Tick((duration.0 as f64 * step as f64 / steps as f64).round() as i64);
                times.insert(time, ParamValue::Text(prefix));
            }
            let mut keys: Vec<Keyframe> = times.into_iter().map(|(time, value)| Keyframe::new(time, value)).collect();
            for key in &mut keys {
                key.interp = Interpolation::Hold;
            }
            push("text", ParamValue::Text(text), keys, false);
        }
        "light-sweep" => {
            push(
                "gradient_offset",
                ParamValue::Float(0.0),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(100.0)), (0.5, ParamValue::Float(-100.0)), (1.0, ParamValue::Float(100.0))]),
                true,
            );
        }
        "mask-reveal" => {
            push("reveal", ParamValue::Float(100.0), timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (1.0, ParamValue::Float(100.0))]), true);
        }
        "neon-pulse" => {
            push(
                "shadow_blur",
                ParamValue::Float(24.0),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(24.0)), (0.5, ParamValue::Float(58.0)), (1.0, ParamValue::Float(24.0))]),
                true,
            );
            push(
                "shadow_opacity",
                ParamValue::Float(65.0),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(65.0)), (0.5, ParamValue::Float(100.0)), (1.0, ParamValue::Float(65.0))]),
                true,
            );
        }
        "zoom-blur-in" => {
            let blur = base_float(e, "blur", 0.0);
            push(
                "blur",
                ParamValue::Float(blur),
                timed_keys(start, duration, &[(0.0, ParamValue::Float((blur + 28.0).min(1000.0))), (1.0, ParamValue::Float(blur))]),
                true,
            );
            push(
                "scale",
                ParamValue::Float(scale),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(scale * 1.18)), (1.0, ParamValue::Float(scale))]),
                true,
            );
            push("opacity", opacity.clone(), timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (1.0, opacity)]), true);
        }
        "glyph-cascade" | "glyph-wave" | "glyph-bounce" | "glyph-spin" => {
            push(
                "glyph_progress",
                ParamValue::Float(100.0),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (1.0, ParamValue::Float(100.0))]),
                true,
            );
        }
        "glitch" => {
            let amplitude = (frame.0 as f64 * 0.012).max(1.0);
            let pattern = [
                (0.0, 1.0, 0.30),
                (0.08, -0.65, 0.9),
                (0.16, 0.85, 0.45),
                (0.24, -0.5, 1.0),
                (0.32, 0.35, 0.65),
                (0.40, -0.18, 1.0),
                (0.48, 0.0, 1.0),
                (1.0, 0.0, 1.0),
            ];
            let hold = |points: Vec<(f64, ParamValue)>| -> Vec<Keyframe> {
                timed_keys(start, duration, &points)
                    .into_iter()
                    .map(|mut key| {
                        key.interp = Interpolation::Hold;
                        key
                    })
                    .collect()
            };
            let position_keys: Vec<(f64, ParamValue)> =
                pattern.iter().map(|&(fraction, dx, _)| (fraction, ParamValue::Vec2(Vec2::new(position.x + dx * amplitude, position.y)))).collect();
            let opacity_keys: Vec<(f64, ParamValue)> =
                pattern.iter().map(|&(fraction, _, multiplier)| (fraction, ParamValue::Float(opacity_value * multiplier))).collect();
            push("position", ParamValue::Vec2(position), hold(position_keys), false);
            push("opacity", opacity.clone(), hold(opacity_keys), false);
        }
        "shake" => {
            let amplitude = (frame.0.min(frame.1) as f64 * 0.025).max(1.0);
            let pattern = [
                (0.0, 0.0, 0.0),
                (0.14, -1.0, 0.5),
                (0.28, 1.0, -0.5),
                (0.42, -0.8, -0.4),
                (0.56, 0.6, 0.3),
                (0.70, -0.35, 0.2),
                (0.84, 0.15, -0.1),
                (1.0, 0.0, 0.0),
            ];
            let points: Vec<(f64, ParamValue)> = pattern
                .iter()
                .map(|&(fraction, dx, dy)| {
                    if fraction >= 1.0 {
                        (fraction, ParamValue::Vec2(position))
                    } else {
                        (fraction, ParamValue::Vec2(Vec2::new(position.x + dx * amplitude, position.y + dy * amplitude)))
                    }
                })
                .collect();
            push("position", ParamValue::Vec2(position), timed_keys(start, duration, &points), true);
        }
        "bounce-in" => {
            let drop = frame.1 as f64 * 0.12;
            let points = [
                (0.0, position.y - drop),
                (0.45, position.y),
                (0.62, position.y - drop * 0.28),
                (0.78, position.y),
                (0.90, position.y - drop * 0.10),
                (1.0, position.y),
            ];
            let values: Vec<(f64, ParamValue)> = points.iter().map(|&(fraction, y)| (fraction, ParamValue::Vec2(Vec2::new(position.x, y)))).collect();
            push("position", ParamValue::Vec2(position), timed_keys(start, duration, &values), true);
        }
        "pulse" => {
            push(
                "scale",
                ParamValue::Float(scale),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(scale)), (0.5, ParamValue::Float(scale * 1.12)), (1.0, ParamValue::Float(scale))]),
                true,
            );
        }
        "spin-in" => {
            push("opacity", opacity.clone(), timed_keys(start, duration, &[(0.0, ParamValue::Float(0.0)), (1.0, opacity)]), true);
            push(
                "rotation",
                ParamValue::Float(rotation),
                timed_keys(start, duration, &[(0.0, ParamValue::Float(rotation - 180.0)), (1.0, ParamValue::Float(rotation))]),
                true,
            );
        }
        other => return Err(bad(cmd, format!("unknown animation preset `{other}`"))),
    }
    Ok(out)
}

fn list_animations(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(Value::Array(preset_entries(s).iter().map(entry_json).collect()))
}

fn save_preset(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.animation.savePreset";
    let name = str_p(p, "name").ok_or_else(|| bad(cmd, "need `name`"))?;
    let base_key = str_p(p, "preset").or_else(|| str_p(p, "base")).ok_or_else(|| bad(cmd, "need `preset`"))?;
    let base = find_preset(base_key).ok_or_else(|| bad(cmd, format!("no built-in animation preset `{base_key}`")))?;
    let duration = duration_seconds(p, base.default_duration, cmd)?;
    let delay = delay_seconds(p, 0.0, cmd)?;
    let easing = Easing::parse(str_p(p, "easing"), cmd)?;
    let direction = if base.needs_direction {
        Some(Direction::parse(str_p(p, "direction"), base.default_direction.unwrap_or("left"), cmd)?.name().to_string())
    } else {
        None
    };
    let draft = CustomAnimationPreset {
        id: String::new(),
        name: name.to_string(),
        base: base.id.to_string(),
        duration,
        delay,
        direction,
        easing: easing.name().to_string(),
    };
    let saved = s.animation_presets.save(draft).map_err(|e| bad(cmd, e))?;
    let entry = preset_entries(s).into_iter().find(|entry| entry.id == saved.id);
    Ok(json!({"preset": entry.as_ref().map(entry_json).unwrap_or(Value::Null), "saved": true}))
}

fn delete_preset(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.animation.deletePreset";
    let key = str_p(p, "name").or_else(|| str_p(p, "preset")).or_else(|| str_p(p, "id")).ok_or_else(|| bad(cmd, "need `name`"))?;
    match s.animation_presets.delete(key).map_err(|e| bad(cmd, e))? {
        Some(name) => Ok(json!({"name": name, "deleted": true})),
        None => Err(bad(cmd, format!("no custom animation preset `{key}`"))),
    }
}

fn has_graphic(s: &Session) -> std::result::Result<(), String> {
    crate::commands::has_seq(s)?;
    target_clip(s, &Value::Null).map(|_| ()).ok_or_else(|| "select a graphic clip".into())
}

fn apply_animation(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.animation.apply";
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let (layer, eidx) = layer_effect_index(s, clip, p)?;
    let key = str_p(p, "preset").or_else(|| str_p(p, "animation")).ok_or_else(|| bad(cmd, "need `preset`"))?;
    let (preset, custom) = match find_preset(key) {
        Some(preset) => (preset, None),
        None => {
            let custom = s.animation_presets.find(key).ok_or_else(|| bad(cmd, format!("no animation preset `{key}`")))?;
            let base = find_preset(&custom.base)
                .ok_or_else(|| bad(cmd, format!("the custom preset `{}` is based on unknown animation `{}`", custom.name, custom.base)))?;
            (base, Some(custom))
        }
    };
    let rate = frame_rate(s);
    let (clip_start, clip_len, frame, e) = {
        let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let (_, it) = seq.find_item(clip).ok_or_else(|| bad(cmd, "no such clip"))?;
        let e = it.effects.get(eidx).ok_or_else(|| bad(cmd, "no such layer"))?;
        if preset.text_only && e.effect != TEXT_LAYER {
            return Err(bad(cmd, format!("animation preset `{}` only applies to text layers", preset.name)));
        }
        let clip_len = Tick((it.duration.0 as f64 * it.speed.abs()).round() as i64).max(Tick(1));
        let clip_start = it.source_in;
        let frame = canvas_size(s, it);
        (clip_start, clip_len, frame, e.clone())
    };
    let default_duration = custom.as_ref().map_or(preset.default_duration, |c| c.duration);
    let default_delay = custom.as_ref().map_or(0.0, |c| c.delay);
    let default_easing = custom.as_ref().and_then(|c| Easing::parse(Some(&c.easing), cmd).ok()).unwrap_or(Easing::EaseInOut);
    let default_direction = custom.as_ref().and_then(|c| c.direction.as_deref()).or(preset.default_direction).unwrap_or("left");
    let duration = duration_seconds(p, default_duration, cmd)?;
    let delay = delay_seconds(p, default_delay, cmd)?;
    let easing = Easing::parse_or(str_p(p, "easing"), default_easing, cmd)?;
    let direction = if preset.needs_direction { Direction::parse(str_p(p, "direction"), default_direction, cmd)? } else { Direction::Left };
    let fps = rate.as_f64();
    let requested_frames = ((duration * fps).round() as i64).max(1);
    let delay_frames = ((delay * fps).round() as i64).max(0);
    let delay_ticks = rate.tick_of(delay_frames);
    let duration_ticks = rate.tick_of(requested_frames);
    let (start, duration_tick) = clip_bounds(duration_ticks, preset.placement, clip_start, clip_len, rate, delay_ticks)?;
    let duration_frames = ((duration_tick.0 as f64 / rate.frame_duration().0 as f64).round() as i64).max(1);
    let built = build_preset(preset, &e, frame, BuildTiming { start, duration: duration_tick, duration_frames, direction, easing }, cmd)?;
    let fill_color = match base_param(&e, "fill_color") {
        Some(ParamValue::Color(fill)) => fill,
        _ => [1.0, 1.0, 1.0, 1.0],
    };
    let highlight_color = sheen_color(fill_color);
    let mut counts = serde_json::Map::new();
    let mut total = 0;
    s.edit_sequence("Apply Text Animation", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let e = it.effects.get_mut(eidx).ok_or_else(|| bad(cmd, "no such layer"))?;
        if preset.id == "light-sweep" {
            for (id, value) in [
                ("fill", ParamValue::Bool(true)),
                ("fill_kind", ParamValue::Choice(1)),
                ("gradient_start", ParamValue::Color(fill_color)),
                ("gradient_end", ParamValue::Color(highlight_color)),
                ("gradient_angle", ParamValue::Float(15.0)),
            ] {
                let param = param_mut(e, id).ok_or_else(|| bad(cmd, format!("the layer has no `{id}` property")))?;
                param.value = value;
                param.keyframes.clear();
            }
        }
        if preset.id == "neon-pulse" {
            let stroke_width = if e.effect == TEXT_LAYER { (base_float(e, "size", 100.0) * 0.03).clamp(2.0, 10.0) } else { 4.0 };
            for (id, value) in [
                ("stroke", ParamValue::Bool(true)),
                ("stroke_color", ParamValue::Color(lighten_color(fill_color, 0.5))),
                ("stroke_width", ParamValue::Float(stroke_width)),
                ("shadow", ParamValue::Bool(true)),
                ("shadow_color", ParamValue::Color(fill_color)),
                ("shadow_angle", ParamValue::Float(0.0)),
                ("shadow_distance", ParamValue::Float(0.0)),
                ("shadow_size", ParamValue::Float(0.0)),
                ("shadow_opacity", ParamValue::Float(65.0)),
                ("shadow_blur", ParamValue::Float(24.0)),
            ] {
                let param = param_mut(e, id).ok_or_else(|| bad(cmd, format!("the layer has no `{id}` property")))?;
                param.value = value;
                param.keyframes.clear();
            }
        }
        if preset.id.starts_with("glyph-") {
            let choice = match preset.id {
                "glyph-cascade" => 1,
                "glyph-wave" => 2,
                "glyph-bounce" => 3,
                "glyph-spin" => 4,
                _ => 0,
            };
            for (id, value) in [("glyph_anim", ParamValue::Choice(choice)), ("glyph_stagger", ParamValue::Float(40.0))] {
                let param = param_mut(e, id).ok_or_else(|| bad(cmd, format!("the layer has no `{id}` property")))?;
                param.value = value;
                param.keyframes.clear();
            }
        }
        if preset.id == "mask-reveal" {
            let choice = match direction {
                Direction::Left => 0,
                Direction::Right => 1,
                Direction::Top => 2,
                Direction::Bottom => 3,
            };
            let param = param_mut(e, "reveal_direction").ok_or_else(|| bad(cmd, "the layer has no `reveal_direction` property"))?;
            param.value = ParamValue::Choice(choice);
            param.keyframes.clear();
        }
        for property in &built {
            if property.id == "text"
                && matches!(&property.base, ParamValue::Text(text) if !text.is_empty())
                && let Some(name) = param_mut(e, "name")
                && matches!(&name.value, ParamValue::Text(text) if text.is_empty())
            {
                // Typewriter starts on an empty Source Text keyframe; keep the layer's shown name.
                name.value = property.base.clone();
            }
            let param = param_mut(e, property.id).ok_or_else(|| bad(cmd, format!("the layer has no `{}` property", property.id)))?;
            param.value = property.base.clone();
            param.keyframes = property.keys.clone();
            counts.insert(property.id.to_string(), json!(property.keys.len()));
            total += 1;
        }
        Ok(())
    })?;
    let start_seconds = (start.0 - clip_start.0) as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    let duration_seconds = duration_tick.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    let result_preset = custom.as_ref().map_or(preset.id, |c| c.id.as_str());
    let result_name = custom.as_ref().map_or(preset.name, |c| c.name.as_str());
    Ok(json!({
        "clip": clip.0, "layer": layer, "preset": result_preset, "name": result_name,
        "custom": custom.is_some(), "basedOn": custom.as_ref().map(|_| preset.id),
        "start": start.0, "end": (start + duration_tick).0, "durationSeconds": duration_seconds,
        "startSeconds": start_seconds.max(0.0), "direction": if preset.needs_direction { Some(direction.name()) } else { None },
        "easing": easing.name(),
        "properties": counts, "animatedProperties": total,
    }))
}

fn clear_animation(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.animation.clear";
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let (layer, eidx) = layer_effect_index(s, clip, p)?;
    let playhead = s.playhead();
    let mut cleared = 0usize;
    s.edit_sequence("Clear Text Animation", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let at = it.effect_time_at(playhead.clamp(it.start, (it.end() - Tick(1)).max(it.start)));
        let e = it.effects.get_mut(eidx).ok_or_else(|| bad(cmd, "no such layer"))?;
        for param in e.params.values_mut() {
            if param.is_animated() {
                param.toggle_animation(at);
                cleared += 1;
            }
        }
        Ok(())
    })?;
    Ok(json!({"clip": clip.0, "layer": layer, "cleared": cleared}))
}

fn spec(
    id: &'static str,
    label: &'static str,
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: fn(&mut Session, &Value) -> Result<Value>,
) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}

fn query(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal: false, named: crate::commands::NamedKeys::NONE }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        query("graphics.animation.list", "List Text Animations", "{}", list_animations),
        spec(
            "graphics.animation.apply",
            "Apply Text Animation",
            r#"{"clip":id?,"layer":n|name?,"preset":id|name,"duration":seconds?,"delay":seconds?,"direction":"left|right|top|bottom"?,"easing":"linear|easeIn|easeOut|easeInOut"?}"#,
            has_graphic,
            apply_animation,
        ),
        spec("graphics.animation.clear", "Clear Text Animation", r#"{"clip":id?,"layer":n|name?}"#, has_graphic, clear_animation),
        spec(
            "graphics.animation.savePreset",
            "Save Text Animation Preset",
            r#"{"name":str,"preset":id|name,"duration":seconds?,"delay":seconds?,"direction":"left|right|top|bottom"?,"easing":"linear|easeIn|easeOut|easeInOut"?}"#,
            always,
            save_preset,
        ),
        spec("graphics.animation.deletePreset", "Delete Text Animation Preset", r#"{"name"|"preset"|"id":str}"#, always, delete_preset),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use crate::media_test_util::tmp_dir;
    use filmcraft_project::graphic::layer_indices;
    use filmcraft_project::{ClipId, ParamValue};
    use serde_json::json;

    fn demo(dir: &str) -> Session {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.prefs_path = Some(tmp_dir(dir).join("prefs.json"));
        s.execute("playhead.set", json!({"seconds": 600})).unwrap();
        s
    }

    fn text_clip(s: &mut Session, text: &str) -> ClipId {
        ClipId(s.execute("graphics.newText", json!({"text": text, "position": [500, 500]})).unwrap()["clip"].as_u64().unwrap())
    }

    fn layer(s: &Session, clip: ClipId, index: usize) -> EffectInstance {
        let (_, item) = s.active_sequence().unwrap().find_item(clip).unwrap();
        let indices = layer_indices(&item.effects);
        item.effects[indices[index]].clone()
    }

    fn secs(v: f64) -> Tick {
        Tick::from_seconds_f64(v)
    }

    #[test]
    fn list_exposes_the_builtin_text_animations() {
        let mut s = demo("ga-list");
        let list = s.execute("graphics.animation.list", json!({})).unwrap();
        let ids: Vec<&str> = list.as_array().unwrap().iter().filter_map(|p| p["id"].as_str()).collect();
        for id in [
            "fade-in",
            "fade-out",
            "slide-in",
            "slide-out",
            "pop-in",
            "zoom-in",
            "typewriter",
            "word-reveal",
            "light-sweep",
            "neon-pulse",
            "zoom-blur-in",
            "glitch",
            "glyph-cascade",
            "glyph-wave",
            "glyph-bounce",
            "glyph-spin",
            "mask-reveal",
            "tracking-in",
            "shake",
            "bounce-in",
            "pulse",
            "spin-in",
        ] {
            assert!(ids.contains(&id), "{id} missing: {ids:?}");
        }
        let typewriter = list.as_array().unwrap().iter().find(|p| p["id"] == "typewriter").unwrap();
        assert_eq!(typewriter["textOnly"], json!(true));
        assert_eq!(typewriter["placement"], json!("start"));
        let slide = list.as_array().unwrap().iter().find(|p| p["id"] == "slide-in").unwrap();
        assert_eq!(slide["needsDirection"], json!(true));
        let reveal = list.as_array().unwrap().iter().find(|p| p["id"] == "mask-reveal").unwrap();
        assert_eq!(reveal["needsDirection"], json!(true));
        assert_eq!(reveal["defaultDirection"], json!("left"));
        assert!(slide["durationSeconds"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn text_animations_write_keyframes_in_one_undo_step_and_clear() {
        let mut s = demo("ga-apply");
        let clip = text_clip(&mut s, "Hello");
        s.execute("graphics.set", json!({"clip": clip.0, "layer": 0, "props": {"opacity": 80, "tracking": 5}})).unwrap();
        let rate = frame_rate(&s);
        let span = |seconds: f64| rate.tick_of(((seconds * rate.as_f64()).round() as i64).max(1));
        let one = span(1.0);

        // Fade In uses the current opacity as its resting value and linear easing has no flat handles.
        let undo = s.history.undo.len();
        let fade = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-in", "duration": 1.0, "easing": "linear"})).unwrap();
        assert_eq!(fade["properties"]["opacity"], json!(2), "{fade}");
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        let opacity = layer(&s, clip, 0).params["opacity"].clone();
        assert_eq!(opacity.keyframes.len(), 2);
        assert_eq!(opacity.keyframes[0].time, Tick::ZERO);
        assert_eq!(opacity.keyframes[1].time, one);
        assert_eq!(opacity.keyframes[0].interp, Interpolation::Linear);
        assert!(matches!(opacity.value_at(Tick::ZERO), ParamValue::Float(v) if v.abs() < 1e-6));
        assert!(matches!(opacity.value_at(Tick(one.0 / 2)), ParamValue::Float(v) if (v - 40.0).abs() < 0.01));
        assert!(matches!(opacity.value_at(one), ParamValue::Float(v) if (v - 80.0).abs() < 1e-6));

        // Slide In starts one quarter-frame to the left of the current position.
        let slide = s
            .execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "slide-in", "duration": 1.0, "direction": "left", "easing": "easeInOut"}))
            .unwrap();
        assert_eq!(slide["direction"], json!("left"), "{slide}");
        let position = layer(&s, clip, 0).params["position"].clone();
        assert_eq!(position.keyframes.len(), 2);
        assert_eq!(position.keyframes[0].interp, Interpolation::EaseOut);
        assert_eq!(position.keyframes[1].interp, Interpolation::EaseIn);
        assert!(matches!(position.value_at(Tick::ZERO), ParamValue::Vec2(p) if (p.x - (500.0 - 1920.0 * 0.25)).abs() < 1e-6 && (p.y - 500.0).abs() < 1e-6));
        assert!(matches!(position.value_at(one), ParamValue::Vec2(p) if (p.x - 500.0).abs() < 1e-6 && (p.y - 500.0).abs() < 1e-6));
    }

    #[test]
    fn typewriter_and_tracking_write_text_and_spacing_keys() {
        let mut s = demo("ga-apply-text");
        let clip = text_clip(&mut s, "Hello");
        s.execute("graphics.set", json!({"clip": clip.0, "layer": 0, "props": {"tracking": 5}})).unwrap();
        let rate = frame_rate(&s);
        let span = |seconds: f64| rate.tick_of(((seconds * rate.as_f64()).round() as i64).max(1));
        let one = span(1.0);

        // Typewriter reveals the characters with Hold keys and ends on the full text.
        let typing = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "typewriter", "duration": 1.0})).unwrap();
        assert_eq!(typing["properties"]["text"], json!(6), "{typing}");
        assert_eq!(filmcraft_project::graphic::layer_display_name(&layer(&s, clip, 0), 0), "Hello", "the layer keeps its shown name");
        let text = layer(&s, clip, 0).params["text"].clone();
        assert!(text.keyframes.iter().all(|k| k.interp == Interpolation::Hold));
        assert!(matches!(text.value_at(Tick::ZERO), ParamValue::Text(t) if t.is_empty()));
        assert!(matches!(text.value_at(one), ParamValue::Text(t) if t == "Hello"));

        // Tracking In widens the start and ends on the layer's current tracking.
        s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "tracking-in"})).unwrap();
        let tracking = layer(&s, clip, 0).params["tracking"].clone();
        assert!(matches!(tracking.value_at(Tick::ZERO), ParamValue::Float(v) if (v - 205.0).abs() < 1e-6));
        assert!(matches!(tracking.value_at(span(0.7)), ParamValue::Float(v) if (v - 5.0).abs() < 1e-6));
    }

    #[test]
    fn word_reveal_and_light_sweep_animate_text_and_gradient() {
        let mut s = demo("ga-word-sheen");
        let clip = text_clip(&mut s, "One two three");
        let rate = frame_rate(&s);
        let span = |seconds: f64| rate.tick_of(((seconds * rate.as_f64()).round() as i64).max(1));
        let typing = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "word-reveal", "duration": 1.0})).unwrap();
        assert_eq!(typing["properties"]["text"], json!(4), "{typing}");
        let text = layer(&s, clip, 0).params["text"].clone();
        assert!(text.keyframes.iter().all(|k| k.interp == Interpolation::Hold));
        assert!(matches!(text.value_at(Tick::ZERO), ParamValue::Text(t) if t.is_empty()));
        assert!(matches!(text.value_at(span(1.0 / 3.0)), ParamValue::Text(t) if t == "One"));
        assert!(matches!(text.value_at(span(1.0)), ParamValue::Text(t) if t == "One two three"));
        assert_eq!(filmcraft_project::graphic::layer_display_name(&layer(&s, clip, 0), 0), "One two three");
    }

    #[test]
    fn light_sweep_animates_the_gradient_position() {
        let mut s = demo("ga-sheen");
        let clip = text_clip(&mut s, "Animated");
        let rate = frame_rate(&s);
        let span = |seconds: f64| rate.tick_of(((seconds * rate.as_f64()).round() as i64).max(1));
        let sheen = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "light-sweep", "duration": 1.0})).unwrap();
        assert_eq!(sheen["properties"]["gradient_offset"], json!(3), "{sheen}");
        let e = layer(&s, clip, 0);
        assert_eq!(e.params["fill_kind"].value, ParamValue::Choice(1), "the layer uses a linear gradient");
        assert!(matches!(e.params["gradient_start"].value, ParamValue::Color(c) if c == [1.0, 1.0, 1.0, 1.0]));
        assert!(matches!(e.params["gradient_end"].value, ParamValue::Color(c) if c[0] == 1.0 && c[1] < 1.0 && c[1] > 0.9));
        let offset = e.params["gradient_offset"].clone();
        assert_eq!(offset.keyframes.len(), 3);
        assert!(matches!(offset.value_at(Tick::ZERO), ParamValue::Float(v) if (v - 100.0).abs() < 1e-6));
        assert!(matches!(offset.value_at(span(0.5)), ParamValue::Float(v) if (v + 100.0).abs() < 1e-6));
        assert!(matches!(offset.value_at(span(1.0)), ParamValue::Float(v) if (v - 100.0).abs() < 1e-6));
    }

    #[test]
    fn custom_animation_preset_saves_lists_and_applies_with_its_values() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = demo("ga-custom");
        s.animation_presets.set_dir(dir.path());
        let clip = text_clip(&mut s, "Hello");
        let saved = s
            .execute(
                "graphics.animation.savePreset",
                json!({"name": "Fast Slide", "preset": "slide-in", "duration": 0.5, "delay": 0.1, "direction": "top", "easing": "easeOut"}),
            )
            .unwrap();
        assert_eq!(saved["saved"], json!(true));
        let id = saved["preset"]["id"].as_str().unwrap().to_string();
        assert_eq!(saved["preset"]["custom"], json!(true));
        assert_eq!(saved["preset"]["basedOn"], json!("slide-in"));
        assert_eq!(saved["preset"]["durationSeconds"], json!(0.5));
        assert_eq!(saved["preset"]["delaySeconds"], json!(0.1));
        assert_eq!(saved["preset"]["defaultDirection"], json!("top"));
        assert_eq!(saved["preset"]["defaultEasing"], json!("easeOut"));
        let list = s.execute("graphics.animation.list", json!({})).unwrap();
        assert!(list.as_array().unwrap().iter().any(|preset| preset["id"] == id && preset["name"] == "Fast Slide"));
        let applied = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "Fast Slide"})).unwrap();
        assert_eq!(applied["custom"], json!(true));
        assert_eq!(applied["basedOn"], json!("slide-in"));
        assert_eq!(applied["name"], json!("Fast Slide"));
        assert_eq!(applied["direction"], json!("top"));
        assert_eq!(applied["easing"], json!("easeOut"));
        let seconds = applied["durationSeconds"].as_f64().unwrap();
        assert!(seconds > 0.4 && seconds <= 0.6);
        let position = layer(&s, clip, 0).params["position"].clone();
        assert_eq!(position.keyframes.len(), 2);
        assert!(matches!(position.value_at(Tick::ZERO), ParamValue::Vec2(p) if p.y < 500.0 && (p.x - 500.0).abs() < 1e-6), "top direction starts above");
        let applied2 = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": id, "duration": 0.2, "direction": "right"})).unwrap();
        assert_eq!(applied2["direction"], json!("right"), "explicit overrides still win");
    }

    #[test]
    fn custom_glyph_preset_keeps_its_base_settings() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = demo("ga-custom-glyph");
        s.animation_presets.set_dir(dir.path());
        let glyph = s
            .execute("graphics.animation.savePreset", json!({"name": "Glyph Wave Slow", "preset": "glyph-wave", "duration": 2.5, "easing": "linear"}))
            .unwrap();
        assert_eq!(glyph["preset"]["basedOn"], json!("glyph-wave"));
        let glyph_clip = text_clip(&mut s, "Wave");
        let glyph_applied = s.execute("graphics.animation.apply", json!({"clip": glyph_clip.0, "preset": "Glyph Wave Slow"})).unwrap();
        assert_eq!(glyph_applied["basedOn"], json!("glyph-wave"));
        assert_eq!(glyph_applied["easing"], json!("linear"));
        let glyph_layer = layer(&s, glyph_clip, 0);
        assert_eq!(glyph_layer.params["glyph_anim"].value, ParamValue::Choice(2));
        assert!(matches!(glyph_layer.params["glyph_progress"].value_at(Tick::ZERO), ParamValue::Float(v) if v.abs() < 1e-6));
    }

    #[test]
    fn custom_animation_presets_replace_delete_and_persist() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = demo("ga-custom-persist");
        s.animation_presets.set_dir(dir.path());
        let first = s.execute("graphics.animation.savePreset", json!({"name": "Fast Slide", "preset": "slide-in", "duration": 0.5})).unwrap();
        let id = first["preset"]["id"].as_str().unwrap().to_string();
        s.execute("graphics.animation.savePreset", json!({"name": "Glyph Wave Slow", "preset": "glyph-wave", "duration": 2.5})).unwrap();
        let mut reloaded = AnimationPresetLibrary::default();
        reloaded.set_dir(dir.path());
        assert_eq!(reloaded.all().len(), 2);
        assert!(reloaded.find("Fast Slide").is_some());
        let replaced = s.execute("graphics.animation.savePreset", json!({"name": "fast slide", "preset": "fade-in", "duration": 0.4})).unwrap();
        assert_eq!(replaced["preset"]["id"], json!(id), "replacing by case-insensitive name keeps the id");
        assert_eq!(replaced["preset"]["basedOn"], json!("fade-in"));
        assert_eq!(replaced["preset"]["name"], json!("fast slide"));
        let deleted = s.execute("graphics.animation.deletePreset", json!({"name": "Fast Slide"})).unwrap();
        assert_eq!(deleted["deleted"], json!(true));
        let mut after = AnimationPresetLibrary::default();
        after.set_dir(dir.path());
        assert_eq!(after.all().len(), 1);
        assert!(s.execute("graphics.animation.deletePreset", json!({"name": "Fast Slide"})).is_err());
    }

    #[test]
    fn custom_animation_presets_refuse_invalid_names_bases_and_values() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = demo("ga-custom-bad");
        s.animation_presets.set_dir(dir.path());
        let invalid = [
            json!({"name": "Bad", "preset": "nope", "duration": 1.0}),
            json!({"name": " ", "preset": "fade-in", "duration": 1.0}),
            json!({"name": "Bad", "preset": "fade-in", "duration": 0.0}),
            json!({"name": "Bad", "preset": "fade-in", "duration": 1.0, "easing": "bounce"}),
            json!({"name": "Bad", "preset": "fade-in", "duration": 1.0, "delay": -1.0}),
        ];
        for params in invalid {
            assert!(s.execute("graphics.animation.savePreset", params.clone()).is_err(), "{params} must be refused");
        }
        assert!(s.animation_presets.all().is_empty());
    }

    #[test]
    fn animation_preset_parser_survives_truncation_and_bit_flips() {
        let preset = CustomAnimationPreset {
            id: "custom-safe".into(),
            name: "Safe".into(),
            base: "slide-in".into(),
            duration: 0.5,
            delay: 0.0,
            direction: Some("left".into()),
            easing: "easeInOut".into(),
        };
        let valid = animation_preset_file_bytes(&[preset]).expect("valid preset serializes");
        let mut candidates: Vec<Vec<u8>> = (0..valid.len()).map(|length| valid[..length].to_vec()).collect();
        candidates.push(valid.clone());
        for index in 0..valid.len() {
            for bit in 0..8 {
                let mut changed = valid.clone();
                changed[index] ^= 1 << bit;
                candidates.push(changed);
            }
        }
        candidates.push(vec![b' '; MAX_PRESET_FILE_BYTES as usize + 1]);
        for candidate in candidates {
            let parsed = std::panic::catch_unwind(|| parse_animation_presets(&candidate));
            assert!(parsed.is_ok(), "malformed animation preset data must return an error instead of panicking");
        }
    }

    #[test]
    fn glyph_presets_set_the_mode_and_animate_the_progress() {
        let mut s = demo("ga-glyph");
        let clip = text_clip(&mut s, "Hello");
        let rate = frame_rate(&s);
        let one = rate.tick_of(((1.0 * rate.as_f64()).round() as i64).max(1));
        for (preset, mode) in [("glyph-cascade", 1), ("glyph-wave", 2), ("glyph-bounce", 3), ("glyph-spin", 4)] {
            let applied = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": preset, "duration": 1.0})).unwrap();
            assert_eq!(applied["properties"]["glyph_progress"], json!(2), "{applied}");
            let e = layer(&s, clip, 0);
            assert_eq!(e.params["glyph_anim"].value, ParamValue::Choice(mode), "{preset}");
            assert_eq!(e.params["glyph_stagger"].value, ParamValue::Float(40.0), "{preset}");
            assert!(e.params["glyph_stagger"].keyframes.is_empty(), "{preset}: stagger is static");
            let progress = e.params["glyph_progress"].clone();
            assert!(matches!(progress.value_at(Tick::ZERO), ParamValue::Float(v) if v.abs() < 1e-6));
            assert!(matches!(progress.value_at(Tick(one.0 / 2)), ParamValue::Float(v) if (v - 50.0).abs() < 0.01));
            assert!(matches!(progress.value_at(one), ParamValue::Float(v) if (v - 100.0).abs() < 1e-6));
        }
    }

    #[test]
    fn neon_pulse_preset_styles_the_layer_and_pulses_the_halo() {
        let mut s = demo("ga-neon");
        let clip = text_clip(&mut s, "Neon");
        let rate = frame_rate(&s);
        let one = rate.tick_of(((1.0 * rate.as_f64()).round() as i64).max(1));
        let glow = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "neon-pulse", "duration": 1.0, "easing": "linear"})).unwrap();
        assert_eq!(glow["properties"]["shadow_blur"], json!(3), "{glow}");
        assert_eq!(glow["properties"]["shadow_opacity"], json!(3), "{glow}");
        let e = layer(&s, clip, 0);
        assert_eq!(e.params["stroke"].value, ParamValue::Bool(true));
        assert_eq!(e.params["shadow"].value, ParamValue::Bool(true));
        assert_eq!(e.params["shadow_color"].value, e.params["fill_color"].value, "the halo uses the layer's fill colour");
        assert_eq!(e.params["shadow_distance"].value, ParamValue::Float(0.0));
        let blur = e.params["shadow_blur"].clone();
        assert!(matches!(blur.value_at(Tick::ZERO), ParamValue::Float(v) if (v - 24.0).abs() < 1e-6));
        assert!(matches!(blur.value_at(Tick(one.0 / 2)), ParamValue::Float(v) if (v - 58.0).abs() < 1e-6));
        assert!(matches!(blur.value_at(one), ParamValue::Float(v) if (v - 24.0).abs() < 1e-6));
    }

    #[test]
    fn zoom_blur_in_preset_clears_blur_while_zooming() {
        let mut s = demo("ga-zoom-blur");
        let clip = text_clip(&mut s, "Zoom");
        let rate = frame_rate(&s);
        let one = rate.tick_of(((1.0 * rate.as_f64()).round() as i64).max(1));
        let zoom = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "zoom-blur-in", "duration": 1.0, "easing": "linear"})).unwrap();
        assert_eq!(zoom["properties"]["blur"], json!(2), "{zoom}");
        let e = layer(&s, clip, 0);
        let blur = e.params["blur"].clone();
        assert!(matches!(blur.value_at(Tick::ZERO), ParamValue::Float(v) if (v - 28.0).abs() < 1e-6));
        assert!(matches!(blur.value_at(one), ParamValue::Float(v) if v.abs() < 1e-6));
        assert!(matches!(e.params["scale"].value_at(Tick::ZERO), ParamValue::Float(v) if (v - 118.0).abs() < 1e-6));
    }

    #[test]
    fn glitch_preset_jitters_position_and_flickers_opacity_with_hold_keys() {
        let mut s = demo("ga-glitch");
        let clip = text_clip(&mut s, "Glitch");
        let rate = frame_rate(&s);
        let one = rate.tick_of(((1.0 * rate.as_f64()).round() as i64).max(1));
        let glitch = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "glitch", "duration": 1.0})).unwrap();
        assert_eq!(glitch["properties"]["position"], json!(8), "{glitch}");
        let e = layer(&s, clip, 0);
        let position = e.params["position"].clone();
        assert!(position.keyframes.iter().all(|key| key.interp == Interpolation::Hold), "glitch jumps in Hold steps");
        assert!(matches!(position.value_at(Tick::ZERO), ParamValue::Vec2(p) if p.x > 500.0 && p.y == 500.0));
        assert!(matches!(position.value_at(one), ParamValue::Vec2(p) if (p.x - 500.0).abs() < 1e-6 && (p.y - 500.0).abs() < 1e-6));
        let opacity = e.params["opacity"].clone();
        assert!(opacity.keyframes.iter().all(|key| key.interp == Interpolation::Hold));
        assert!(matches!(opacity.value_at(Tick::ZERO), ParamValue::Float(v) if v < 100.0));
        assert!(matches!(opacity.value_at(one), ParamValue::Float(v) if (v - 100.0).abs() < 1e-6));
    }

    #[test]
    fn mask_reveal_animates_the_layer_reveal_and_sets_its_direction() {
        let mut s = demo("ga-mask-reveal");
        let clip = text_clip(&mut s, "Reveal");
        let rate = frame_rate(&s);
        let span = |seconds: f64| rate.tick_of(((seconds * rate.as_f64()).round() as i64).max(1));
        let one = span(1.0);
        let undo = s.history.undo.len();
        let applied = s
            .execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "mask-reveal", "duration": 1.0, "direction": "top", "easing": "linear"}))
            .unwrap();
        assert_eq!(applied["properties"]["reveal"], json!(2), "{applied}");
        assert_eq!(applied["direction"], json!("top"));
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
        let e = layer(&s, clip, 0);
        assert_eq!(e.params["reveal_direction"].value, ParamValue::Choice(2));
        assert!(e.params["reveal_direction"].keyframes.is_empty(), "the direction is static");
        let reveal = e.params["reveal"].clone();
        assert!(matches!(reveal.value_at(Tick::ZERO), ParamValue::Float(v) if v.abs() < 1e-6));
        assert!(matches!(reveal.value_at(Tick(one.0 / 2)), ParamValue::Float(v) if (v - 50.0).abs() < 0.01));
        assert!(matches!(reveal.value_at(one), ParamValue::Float(v) if (v - 100.0).abs() < 1e-6));
    }

    #[test]
    fn fade_out_and_clear_text_animation_keep_values_and_remove_keys() {
        let mut s = demo("ga-apply-clear");
        let clip = text_clip(&mut s, "Hello");
        s.execute("graphics.set", json!({"clip": clip.0, "layer": 0, "props": {"opacity": 80, "tracking": 5}})).unwrap();
        s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "tracking-in"})).unwrap();
        s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "slide-in"})).unwrap();

        // Fade Out sits at the end of the clip.
        let clip_end = {
            let (_, it) = s.active_sequence().unwrap().find_item(clip).unwrap();
            it.source_in + Tick((it.duration.0 as f64 * it.speed.abs()).round() as i64)
        };
        let fade_out = s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-out", "duration": 1.0})).unwrap();
        let fade_start = Tick(fade_out["start"].as_i64().unwrap());
        let fade_end = Tick(fade_out["end"].as_i64().unwrap());
        assert_eq!(fade_end, clip_end, "the fade ends at the clip's end: {fade_out}");
        let opacity = layer(&s, clip, 0).params["opacity"].clone();
        assert!(matches!(opacity.value_at(fade_start), ParamValue::Float(v) if (v - 80.0).abs() < 1e-6));
        assert!(matches!(opacity.value_at(fade_end), ParamValue::Float(v) if v.abs() < 1e-6));

        // Clear removes every animated property, keeping the value at the playhead.
        s.execute("playhead.set", json!({"seconds": 600.5})).unwrap();
        let expected_opacity = layer(&s, clip, 0).params["opacity"].value_at(secs(0.5));
        let cleared = s.execute("graphics.animation.clear", json!({"clip": clip.0})).unwrap();
        assert!(cleared["cleared"].as_u64().unwrap() >= 3, "{cleared}");
        let e = layer(&s, clip, 0);
        assert!(e.params.values().all(|p| !p.is_animated()));
        assert_eq!(e.params["opacity"].value_at(Tick::ZERO), expected_opacity);
    }

    #[test]
    fn text_animation_refuses_invalid_targets_parameters_and_clips() {
        let mut s = demo("ga-invalid");
        let clip = text_clip(&mut s, "Hello");
        let shape = ClipId(s.execute("graphics.newShape", json!({"shape": "rectangle"})).unwrap()["clip"].as_u64().unwrap());
        assert!(s.execute("graphics.animation.apply", json!({"clip": shape.0, "preset": "typewriter"})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": shape.0, "preset": "tracking-in"})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "missing"})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-in", "duration": 0.0})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-in", "delay": -1.0})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "slide-in", "direction": "diagonal"})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-in", "easing": "spring"})).is_err());
        assert!(s.execute("graphics.animation.apply", json!({"clip": clip.0, "preset": "fade-in", "delay": 6.0})).is_err());
        // A shape can still take the transform-only presets.
        let shape_fade = s.execute("graphics.animation.apply", json!({"clip": shape.0, "preset": "fade-in"})).unwrap();
        assert_eq!(shape_fade["properties"]["opacity"], json!(2), "{shape_fade}");
        // An empty text layer has nothing for Typewriter to reveal.
        let empty = ClipId(s.execute("graphics.newText", json!({"text": ""})).unwrap()["clip"].as_u64().unwrap());
        assert!(s.execute("graphics.animation.apply", json!({"clip": empty.0, "preset": "typewriter"})).is_err());
    }

    #[test]
    fn every_preset_builds_valid_keys() {
        for preset in PRESETS {
            let dir = format!("ga-all-{}", preset.id);
            let mut s = demo(&dir);
            let clip = text_clip(&mut s, "Animated");
            let result = s
                .execute(
                    "graphics.animation.apply",
                    json!({"clip": clip.0, "preset": preset.id, "duration": 2.0, "easing": if preset.id == "typewriter" { "linear" } else { "easeInOut" }}),
                )
                .unwrap();
            assert!(result["animatedProperties"].as_u64().unwrap() >= 1, "{}: {result}", preset.id);
            let e = layer(&s, clip, 0);
            for id in ["opacity", "position", "scale", "rotation", "tracking", "text"] {
                if let Some(param) = e.params.get(id)
                    && param.is_animated()
                {
                    assert!(param.keyframes.windows(2).all(|pair| pair[0].time < pair[1].time), "{} {id}: keys not strictly increasing", preset.id);
                    assert!(param.keyframes.len() >= 2, "{} {id}: too few keys", preset.id);
                }
            }
        }
    }
}
