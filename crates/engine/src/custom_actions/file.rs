//! `action.json`: one data-only action file, read as untrusted input.
//!
//! [`ActionFile::parse`] refuses a file that is too large, has too many parts, names a command
//! outside [`ALLOWED_COMMANDS`], or gives a file path as a parameter.

use filmcraft_project::EffectKind;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::commands::{self, NamedKeys};

/// The file format this version reads (`"schema": 1`).
pub const SCHEMA: u64 = 1;
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_ACTIONS: usize = 16;
pub const MAX_STEPS: usize = 32;
pub const MAX_NAME: usize = 80;
pub const MAX_DESCRIPTION: usize = 2000;
/// Longest text parameter.
pub const MAX_TEXT: usize = 1024;
const MAX_ID: usize = 64;
const MAX_PARAM_DEPTH: usize = 6;
const MAX_PARAM_VALUES: usize = 256;

/// The commands an action may run. Each one changes only the open project (clips, effects,
/// transitions, labels, markers): none opens, saves, deletes or exports a file, changes a
/// setting, quits the app, starts a job or runs an action. Everything else is refused.
pub const ALLOWED_COMMANDS: &[&str] = &[
    "sequence.applyVideoTransition",
    "sequence.applyAudioTransition",
    "effects.apply",
    "effects.remove",
    "effects.setParam",
    "edit.label",
    "clip.rename",
    "clip.enable",
    "clip.link",
    "clip.scaleToFrameSize",
    "clip.speedDuration",
    "clip.audioGain",
    "clip.frameHold",
    "markers.add",
];

/// Parameter names that mean a file, a folder or an address: refused.
const PATH_KEYS: &[&str] = &["path", "paths", "dir", "dirs", "directory", "folder", "file", "files", "filename", "url", "uri", "destination", "output"];
/// Parameter names the runner fills in itself from the selection.
const TARGET_KEYS: &[&str] = &["clip", "clips", "item", "items"];
/// Parameters that hold words for people (a clip's name, a marker's name and comment): free text,
/// refused only when it reads as a path.
const FREE_TEXT_KEYS: &[&str] = &["name", "comment"];
/// Names kept for the parts of a panel that lists the files: no file has one of them as its id.
const PANEL_PARTS: [&str; 4] = ["search", "reload", "openFolder", "broken"];
/// Names kept for the parts of each file in such a panel: no other file's id is `<id>.<part>`.
const FILE_PARTS: [&str; 2] = ["enabled", "reset"];

#[derive(Debug, Clone, PartialEq)]
pub struct ActionFile {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub id: String,
    /// Shown as the undo step; empty means the file's name.
    pub label: String,
    pub steps: Vec<Step>,
}

/// Which of the selected clips a step is run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Clips,
    VideoClips,
    AudioClips,
}

/// A rule about one edge of a clip: free (no clip touches it on its track) or touching one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    FreeStart,
    FreeEnd,
    TouchingStart,
    TouchingEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub command: &'static str,
    pub params: Map<String, Value>,
    pub target: Option<Target>,
    pub only: Option<Edge>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    schema: u64,
    id: String,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    /// Not read by this version: present only so the refusal can say so.
    #[serde(default)]
    controls: Value,
    #[serde(default)]
    actions: Vec<RawAction>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    steps: Vec<RawStep>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    command: String,
    #[serde(default)]
    params: Map<String, Value>,
    target: Option<String>,
    only: Option<String>,
    /// Not read by this version, like `controls`.
    #[serde(default)]
    when: Value,
}

impl ActionFile {
    /// Read an action file. The error is a short reason in plain words.
    pub fn parse(bytes: &[u8]) -> Result<ActionFile, String> {
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("action.json is larger than {} KB", MAX_FILE_BYTES / 1024));
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("action.json is not valid JSON (line {}, column {})", e.line(), e.column()))?;
        let Some(object) = value.as_object() else {
            return Err("action.json must be a JSON object".into());
        };
        match object.get("schema").and_then(Value::as_u64) {
            Some(SCHEMA) => {}
            Some(newer) if newer > SCHEMA => return Err(format!("made for a newer FilmCraft (schema {newer}; this version reads schema {SCHEMA})")),
            _ => return Err(format!("`schema` must be {SCHEMA}")),
        }
        // the reader quotes what it did not expect (a key, a wrong value): untrusted text, shown short and clean
        let raw: RawFile = serde_json::from_value(value).map_err(|e| format!("action.json: {}", shown(&e.to_string(), 200)))?;
        raw.check()
    }

    /// Whether `id` is the name a panel would give a part of this file.
    pub(crate) fn names_part(&self, id: &str) -> bool {
        id.strip_prefix(self.id.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.split('.').next())
            .is_some_and(|part| FILE_PARTS.contains(&part))
    }
}

impl RawFile {
    fn check(self) -> Result<ActionFile, String> {
        if self.schema != SCHEMA {
            return Err(format!("`schema` must be {SCHEMA}"));
        }
        check_id("id", &self.id)?;
        if PANEL_PARTS.contains(&self.id.as_str()) || self.id.starts_with("broken.") {
            return Err(format!("the id `{}` is reserved: choose another", self.id));
        }
        if !self.controls.is_null() {
            return Err("`controls` is not read by this version of FilmCraft".into());
        }
        check_text("name", &self.name, MAX_NAME, false)?;
        if self.name.trim().is_empty() {
            return Err("`name` is empty".into());
        }
        check_text("version", &self.version, MAX_NAME, false)?;
        check_text("description", &self.description, MAX_DESCRIPTION, true)?;
        check_text("author", &self.author, MAX_NAME, false)?;
        if self.actions.len() > MAX_ACTIONS {
            return Err(format!("more than {MAX_ACTIONS} actions"));
        }
        let mut actions: Vec<Action> = Vec::with_capacity(self.actions.len());
        for raw in self.actions {
            let action = raw.check()?;
            if actions.iter().any(|a| a.id == action.id) {
                return Err(format!("two actions are called `{}`", action.id));
            }
            actions.push(action);
        }
        Ok(ActionFile { id: self.id, name: self.name, version: self.version, description: self.description, author: self.author, actions })
    }
}

impl RawAction {
    fn check(self) -> Result<Action, String> {
        check_id("action id", &self.id)?;
        check_text(&format!("label of action `{}`", self.id), &self.label, MAX_NAME, false)?;
        if self.steps.len() > MAX_STEPS {
            return Err(format!("action `{}` has more than {MAX_STEPS} steps", self.id));
        }
        let steps = self.steps.into_iter().map(RawStep::check).collect::<Result<Vec<_>, _>>()?;
        Ok(Action { id: self.id, label: self.label, steps })
    }
}

impl RawStep {
    fn check(self) -> Result<Step, String> {
        let named = short(&self.command);
        let Some(command) = ALLOWED_COMMANDS.iter().copied().find(|c| *c == self.command) else {
            return Err(format!("the command `{named}` is not allowed in an action"));
        };
        let Some(spec) = commands::find(command) else {
            return Err(format!("the command `{named}` does not exist in this FilmCraft"));
        };
        if !self.when.is_null() {
            return Err(format!("step `{command}`: `when` is not read by this version of FilmCraft"));
        }
        let target = match self.target.as_deref() {
            None => None,
            Some("selectedClips") => Some(Target::Clips),
            Some("selectedVideoClips") => Some(Target::VideoClips),
            Some("selectedAudioClips") => Some(Target::AudioClips),
            Some(other) => return Err(format!("`target` is selectedClips, selectedVideoClips or selectedAudioClips, not `{}`", short(other))),
        };
        if target.is_some() && !spec.named.contains(NamedKeys::CLIP) && !spec.named.contains(NamedKeys::CLIPS) {
            return Err(format!("the command `{command}` cannot be given clips, so its step cannot have a `target`"));
        }
        let only = match self.only.as_deref() {
            None => None,
            Some("freeStart") => Some(Edge::FreeStart),
            Some("freeEnd") => Some(Edge::FreeEnd),
            Some("touchingStart") => Some(Edge::TouchingStart),
            Some("touchingEnd") => Some(Edge::TouchingEnd),
            Some(other) => return Err(format!("`only` is freeStart, freeEnd, touchingStart or touchingEnd, not `{}`", short(other))),
        };
        if only.is_some() && target.is_none() {
            return Err(format!("a step with `only` needs a `target` (step `{command}`)"));
        }
        let mut count = 0;
        for (key, value) in &self.params {
            if TARGET_KEYS.contains(&key.as_str()) {
                return Err(format!("step `{command}`: `{key}` is filled in from the selection (use `target`)"));
            }
            check_param(command, key, value, 1, &mut count)?;
        }
        // `effects.apply` hands a transition on to a command that takes its clips from the selection,
        // not from the list a step is given: `target` and `only` would be ignored
        if command == "effects.apply"
            && let Some(def) = self.params.get("effect").and_then(Value::as_str).and_then(|name| commands::effect_named(name, || false))
        {
            let instead = match def.kind {
                EffectKind::VideoTransition => Some("sequence.applyVideoTransition"),
                EffectKind::AudioTransition => Some("sequence.applyAudioTransition"),
                _ => None,
            };
            if let Some(instead) = instead {
                return Err(format!("step `{command}`: `{}` is a transition, which a step applies with `{instead}`", def.id));
            }
        }
        Ok(Step { command, params: self.params, target, only })
    }
}

/// Text that could name a file outside the current folder: a separator, a step to another folder, a drive, a home
/// folder. A letter and a colon before a space ("Q: What now?") is no drive, and a "~" before
/// several words ("~5 minutes") no home folder.
fn could_name_a_file(text: &str) -> bool {
    let t = text.trim();
    let b = t.as_bytes();
    let drive = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':') && b.get(2).is_none_or(|c| !c.is_ascii_whitespace());
    let home = t.starts_with('~') && !t.contains(char::is_whitespace);
    t.contains('/') || t.contains('\\') || t == "." || t == ".." || home || drive
}

/// Text that reads as a file, a folder or an address, also where free text is expected.
fn looks_like_path(text: &str) -> bool {
    let t = text.trim_start();
    let b = t.as_bytes();
    let drive = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':') && matches!(b.get(2), Some(b'\\' | b'/'));
    let home = t.starts_with('~') && (t.len() == 1 || t.contains('/') || t.contains('\\'));
    let rooted = t.starts_with('/') || t.starts_with('\\');
    let relative = ["./", "../", ".\\", "..\\"].iter().any(|p| t.starts_with(p));
    let address = t.contains("://") || t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"));
    drive || home || rooted || relative || address
}

fn path_refusal(key: &str) -> String {
    format!("`{key}` would be a file path or an address, and an action may not give one to a command")
}

/// Whether `text` holds `{id}`: kept for values that a later version puts in.
fn has_placeholder(text: &str) -> bool {
    text.split('{').skip(1).any(|after| after.split_once('}').is_some_and(|(name, _)| is_id(name)))
}

/// One text of a parameter: `key` is the parameter it sits under.
fn check_literal(key: &str, text: &str) -> Result<(), String> {
    check_text(&format!("the text of `{key}`"), text, MAX_TEXT, true)?;
    if has_placeholder(text) {
        return Err(format!("the text of `{key}` holds a `{{placeholder}}`, which this version of FilmCraft does not fill in"));
    }
    // outside the free texts a parameter names something (an effect, a label, an option), and such a
    // name has no separator: nothing with a folder, a drive or an address in it gets through
    let strict = !FREE_TEXT_KEYS.contains(&key) && could_name_a_file(text);
    if strict || looks_like_path(text) {
        return Err(path_refusal(key));
    }
    Ok(())
}

fn check_param(command: &str, key: &str, value: &Value, depth: usize, count: &mut usize) -> Result<(), String> {
    *count += 1;
    if depth > MAX_PARAM_DEPTH || *count > MAX_PARAM_VALUES {
        return Err(format!("the parameters of step `{command}` are too large"));
    }
    if PATH_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key)) {
        return Err(format!("step `{command}`: {}", path_refusal(&short(key))));
    }
    // commands echo a parameter name they do not know, so it is held to the limits of everything else that is shown
    check_text("a parameter name", key, MAX_ID, false).map_err(|e| format!("step `{command}`: {e}"))?;
    match value {
        Value::String(text) => check_literal(key, text).map_err(|e| format!("step `{command}`: {e}")),
        Value::Array(items) => items.iter().try_for_each(|v| check_param(command, key, v, depth + 1, count)),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| check_param(command, k, v, depth + 1, count)),
        _ => Ok(()),
    }
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_ID && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn check_id(what: &str, id: &str) -> Result<(), String> {
    if is_id(id) { Ok(()) } else { Err(format!("{what} `{}` must be 1 to {MAX_ID} letters, digits, dots, dashes or underscores", short(id))) }
}

/// Characters that hide or reorder text: refused in everything a file shows.
fn hidden(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

fn check_text(what: &str, text: &str, max: usize, lines: bool) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    if text.chars().any(|c| hidden(c) || (c.is_control() && !(lines && c == '\n'))) {
        return Err(format!("{what} has hidden or control characters"));
    }
    Ok(())
}

/// A piece of untrusted text short enough to show in a reason.
pub(crate) fn short(text: &str) -> String {
    shown(text, 60)
}

/// `text` without hidden and control characters, cut after `max` characters.
pub(crate) fn shown(text: &str, max: usize) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control() && !hidden(*c)).take(max).collect();
    if clean.chars().count() < text.chars().count() { format!("{clean}…") } else { clean }
}
