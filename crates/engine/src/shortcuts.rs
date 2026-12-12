//! Keyboard shortcuts as data: the active key bindings, the saved sets and the `shortcuts.*`
//! commands (Edit ▸ Keyboard Shortcuts…, and the same operations for agents over MCP).
//!
//! The model is `craft::keymap`: a [`Keymap`] over the command catalog, the user's changes as
//! [`Overrides`], the saved sets as [`Profiles`] (one file, `Keyboard Shortcuts/profiles.json`), and
//! undo and redo as steps that keep the overrides with the set they belong to. A binding is a trigger in a scope: application-wide or for
//! one panel (panel shortcuts apply while that panel has focus and override application ones).
//!
//! Built-in sets: **FilmCraft Default** (each command's default plus the Premiere-default audit,
//! see [`Shortcuts::audit`]), **Premiere Pro Compatible**, **Final Cut Pro Compatible** and
//! **Avid Media Composer Compatible** ([`crate::shortcut_presets`]); each is the overrides that
//! apply its table to the defaults.
//!
//! Files written by earlier versions (`active.json` and one `PresetFile` per custom set) are read
//! once, when `profiles.json` is absent, and left in place. Preset files written for Windows
//! (`"platform": "windows"`) have their `Ctrl` read as the primary modifier (`Cmd`) and `Win`/`Meta`
//! as the macOS Control key.
//!
//! Commands the frontend owns (tools, transport, panels, workspaces) are registered with
//! [`Shortcuts::register_external`] so they can be listed, bound and resolved here too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use craft::keymap::{Active, Binding, CommandDef, CommandRef, ConflictKind, Keymap, Lookup, Overrides, Policy, Profiles, Scope, Scopes, Trigger};
pub use craft::keymap::{Chord, Platform};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, str_p};
use crate::shortcut_presets::{self as presets, Entry};
use crate::{EngineError, Session};

pub const APPLICATION: &str = "Application";

/// Panels that can have panel-specific shortcuts (the shortcut editor's "Commands" menu).
pub const PANELS: &[&str] = &[
    "Timeline",
    "Program",
    "Source",
    "Project",
    "Effect Controls",
    "Effects",
    "History",
    "Markers",
    "Media Browser",
    "Metadata",
    "Audio Track Mixer",
    "Audio Clip Mixer",
    "Essential Graphics",
    "Text",
    "Properties",
    "Color Grading",
    "Script",
];

/// A panel's shown name where it differs from its scope name: the scope name stays the shortcut id,
/// which bindings and saved presets keep.
pub fn panel_label(name: &str) -> &str {
    match name {
        "Script" => "Lined Script",
        other => other,
    }
}

pub const DEFAULT_PRESET: &str = "FilmCraft Default";
pub const PREMIERE_PRESET: &str = "Premiere Pro Compatible";
pub const FCP_PRESET: &str = "Final Cut Pro Compatible";
pub const AVID_PRESET: &str = "Avid Media Composer Compatible";
pub const BUILTIN_PRESETS: [&str; 4] = [DEFAULT_PRESET, PREMIERE_PRESET, FCP_PRESET, AVID_PRESET];

/// The `format` tag of the per-set files earlier versions wrote.
const FILE_FORMAT: &str = "filmcraft-keyboard-shortcuts";
const DIR_NAME: &str = "Keyboard Shortcuts";
const PROFILES_FILE: &str = "profiles.json";
/// Pointer gestures assigned in Controls, beside the sets (the keymap cannot hold a non-chord).
const GESTURES_FILE: &str = "gestures.json";
/// The earlier versions' active-set file, read when migrating.
const ACTIVE_FILE: &str = "active.json";

/// One binding of one command, flattened for conflict checks.
#[derive(Clone, Debug)]
pub struct FlatBinding {
    pub command: String,
    pub keys: String,
    /// The panel the binding applies in; `None` is application-wide.
    pub panel: Option<String>,
}

/// A command that can be bound (engine command or one registered by the frontend).
#[derive(Clone, Debug, Serialize)]
pub struct CommandInfo {
    pub id: String,
    pub label: String,
    pub category: String,
    pub menu: Vec<String>,
    /// Default bindings: (keys, panel).
    #[serde(skip)]
    pub defaults: Vec<(String, Option<String>)>,
}

impl CommandInfo {
    pub fn new(id: &str, label: &str, menu: &[&str], default: Option<&str>) -> Self {
        CommandInfo {
            id: id.into(),
            label: label.into(),
            category: category_of(id, menu),
            menu: menu.iter().map(|s| s.to_string()).collect(),
            defaults: default.map(|k| vec![(k.to_string(), None)]).unwrap_or_default(),
        }
    }
}

fn category_of(id: &str, menu: &[&str]) -> String {
    let prefix = id.split('.').next().unwrap_or("");
    match prefix {
        "tool" => "Tools".into(),
        "playback" => "Playback".into(),
        "playhead" => "Navigation".into(),
        "trim" => "Trimming".into(),
        "window" => "Window".into(),
        "view" => "View".into(),
        "app" | "help" | "mode" => "Application".into(),
        "captions" => "Captions".into(),
        // Keep legacy command ids stable without exposing their old feature name.
        "lumetri" => "Color Grading".into(),
        "tts" => "Text to Speech".into(),
        _ => menu.first().map(|s| s.to_string()).unwrap_or_else(|| {
            let mut c = prefix.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }),
    }
}

/// Engine commands worth binding: undoable actions that need no required parameters.
fn bindable(c: &CommandSpec) -> bool {
    if !c.journal || c.id.starts_with("shortcuts.") || c.id.starts_with("prefs.") || c.id == "trim.tick" {
        return false;
    }
    if c.shortcut.is_some() {
        return true;
    }
    let body = c.params.trim().trim_start_matches('{').trim_end_matches('}');
    if body.trim().is_empty() {
        return true;
    }
    let mut depth = 0;
    let mut fields = vec![String::new()];
    for ch in body.chars() {
        match ch {
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                fields.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(f) = fields.last_mut() {
            f.push(ch);
        }
    }
    fields.iter().all(|f| f.contains('?') || f.contains('='))
}

/// The scopes of the engine's shortcuts: the application and the panels. A panel's keys work only
/// with that panel focused.
fn scopes() -> Scopes {
    PANELS.iter().fold(Scopes::new().with_panel_fallthrough(false), |s, p| s.with_labelled_panel(p, panel_label(p)))
}

fn is_controls_gesture(gesture: &str) -> bool {
    if gesture.len() > 96 {
        return false;
    }
    // `Alt+Scroll` and `Alt + Scroll` name the same gesture; a lone `+` key is no pointer gesture.
    let spaced = gesture.split('+').map(str::trim).collect::<Vec<_>>().join(" + ");
    let mut parts = spaced.split(" + ").collect::<Vec<_>>();
    let modifiers = parts.iter().take_while(|part| matches!(**part, "Ctrl" | "Shift" | "Alt")).copied().collect::<Vec<_>>();
    for _ in 0..modifiers.len() {
        parts.remove(0);
    }
    if parts.is_empty() {
        return modifiers.len() >= 2 && modifiers.len() <= 3 && modifiers.iter().copied().collect::<HashSet<_>>().len() == modifiers.len();
    }
    let body = parts.join(" + ");
    matches!(
        body.as_str(),
        "Left Click"
            | "Right Click"
            | "Middle Click"
            | "Extra Click"
            | "Double Click"
            | "Triple Click"
            | "Middle Double Click"
            | "Middle Triple Click"
            | "Extra Double Click"
            | "Extra Triple Click"
            | "Scroll"
            | "Drag"
            | "Left Drag"
            | "Right Drag"
            | "Middle Drag"
    )
}

fn panel_opt(p: &str) -> Option<&str> {
    if p.is_empty() { None } else { Some(p) }
}

/// The binding of table text `keys` in `panel` (`None` = application-wide).
fn binding(keys: &str, panel: Option<&str>) -> Option<Binding> {
    let trigger = Trigger::parse(keys).ok()?;
    Some(match panel {
        None => Binding::new(trigger),
        Some(p) => Binding::in_scope(trigger, Scope::new(p)?),
    })
}

/// Off macOS the Control and Command keys are the same key. The built-in tables are written for
/// macOS, so a default on the Mac Control key (`⌃9`) can land on the same key as a Command default
/// (`⌘9`) in the same scope: the Command one wins and the Control one is left out there (that
/// command has no default key on that platform). macOS keeps both.
fn drop_control_collisions(defs: &mut [CommandDef], platform: Platform) {
    if platform.is_mac() {
        return;
    }
    let taken: Vec<(Option<String>, Trigger)> =
        defs.iter().flat_map(|d| d.defaults.iter()).filter(|b| !b.trigger.chord.mods.ctrl).map(|b| (panel_of(b), b.trigger.effective(platform))).collect();
    for d in defs.iter_mut() {
        d.defaults.retain(|b| !(b.trigger.chord.mods.ctrl && taken.iter().any(|(sc, t)| *sc == panel_of(b) && *t == b.trigger.effective(platform))));
    }
}

/// The panel a binding is for; `None` is application-wide.
fn panel_of(b: &Binding) -> Option<String> {
    b.scope.as_ref().filter(|s| !s.is_app()).map(|s| s.as_str().to_string())
}

/// The canonical text of a table's key text.
fn normal(keys: &str) -> String {
    Trigger::parse(keys).map(|t| t.portable()).unwrap_or_else(|_| keys.to_string())
}

/// `file.close` is File ▸ Close: the same action as `sequence.close` (Close Sequence).
fn shortcut_twins(id: &str) -> bool {
    id == "file.close" || id == "sequence.close"
}

/// The commands that count as `id` for queries, edits and clears (#773).
fn family(id: &str) -> Vec<CommandRef> {
    if shortcut_twins(id) { vec![CommandRef::new("file.close"), CommandRef::new("sequence.close")] } else { vec![CommandRef::new(id)] }
}

/// The twin and copy rules after an edit of `command`, from its family's bindings `before` the edit.
/// A panel binding on one of the family's application keys (New Bin's Cmd+B in the Project panel) is
/// a copy of that shortcut, so an application key the edit took goes from the panels too (#1333).
/// The twin (`file.close` for `sequence.close`) loses its bindings in every scope the edit took one
/// from (#773). Returns the number of bindings removed.
fn follow_twins(keymap: &mut Keymap, command: &CommandRef, before: &[Binding]) -> usize {
    let home = Scope::app();
    let family = family(&command.id);
    let after: Vec<Binding> = family.iter().flat_map(|c| keymap.bindings(c)).collect();
    let lost: Vec<&Binding> = before.iter().filter(|b| !after.iter().any(|a| a.trigger == b.trigger && a.scope_or(&home) == b.scope_or(&home))).collect();
    let lost_keys: Vec<&Trigger> = lost.iter().filter(|b| b.scope_or(&home).is_app()).map(|b| &b.trigger).collect();
    let lost_scopes: Vec<&Scope> = lost.iter().map(|b| b.scope_or(&home)).collect();
    let mut n = 0usize;
    for c in &family {
        for b in keymap.bindings(c) {
            let scope = b.scope_or(&home);
            let copy = !scope.is_app() && lost_keys.contains(&&b.trigger);
            let twin = c != command && lost_scopes.contains(&scope);
            if (copy || twin) && keymap.remove(c, &b) {
                n += 1;
            }
        }
    }
    n
}

/// The twin and copy rules of `shortcuts.set` and `shortcuts.clear` after an edit of `command` in the Keyboard
/// Shortcuts dialog, from the keymap `before` the edit: the dialog's rule after each edit of one command.
pub fn follow_twins_after_edit(keymap: &mut Keymap, command: &CommandRef, before: &Keymap) {
    let before: Vec<Binding> = family(&command.id).iter().flat_map(|c| before.bindings(c)).collect();
    follow_twins(keymap, command, &before);
}

fn platform_from_name(s: &str) -> Option<Platform> {
    match s.to_ascii_lowercase().as_str() {
        "mac" | "macos" | "osx" | "darwin" => Some(Platform::Mac),
        "windows" | "win" => Some(Platform::Windows),
        "linux" => Some(Platform::Linux),
        _ => None,
    }
}

fn check_panel(panel: Option<&str>) -> std::result::Result<Option<&'static str>, String> {
    match panel {
        None => Ok(None),
        Some(p) if p.is_empty() || p.eq_ignore_ascii_case(APPLICATION) => Ok(None),
        Some(p) => {
            let n = p.to_ascii_lowercase().replace([' ', '_', '-'], "");
            let alias = match n.as_str() {
                "programmonitor" => "program",
                "sourcemonitor" => "source",
                "projects" => "project",
                "timelines" => "timeline",
                "lumetricolor" | "colorgrade" => "colorgrading",
                _ => n.as_str(),
            };
            PANELS
                .iter()
                .copied()
                .find(|x| x.to_ascii_lowercase().replace(' ', "") == alias)
                .map(Some)
                .ok_or_else(|| format!("unknown panel `{p}` (one of {})", PANELS.join(", ")))
        }
    }
}

/// The overrides of each built-in set: its table applied to the catalog's defaults, so listed
/// commands get exactly the listed keys and a listed key is taken from whatever else had it.
fn builtin_sets(catalog: &[CommandDef], platform: Platform) -> Vec<(&'static str, Overrides)> {
    let tables: [(&'static str, Vec<Entry>); 3] =
        [(PREMIERE_PRESET, presets::premiere()), (FCP_PRESET, presets::FINAL_CUT.to_vec()), (AVID_PRESET, presets::AVID.to_vec())];
    let mut sets = vec![(DEFAULT_PRESET, Overrides::new())];
    for (name, table) in tables {
        let mut km = Keymap::new(catalog.to_vec(), scopes(), platform);
        let mut grouped: Vec<(&str, Vec<Binding>)> = Vec::new();
        for (id, keys, panel) in table {
            if km.bindable(&CommandRef::new(id)).is_none() {
                continue;
            }
            let Some(b) = binding(keys, panel_opt(panel)) else { continue };
            match grouped.iter_mut().find(|g| g.0 == id) {
                Some(g) => {
                    if !g.1.contains(&b) {
                        g.1.push(b);
                    }
                }
                None => grouped.push((id, vec![b])),
            }
        }
        for (id, bs) in grouped {
            // Steal: a key a listed command takes leaves its earlier holder
            let _ = km.set_bindings(&CommandRef::new(id), bs, Policy::Steal);
        }
        sets.push((name, km.overrides().clone()));
    }
    sets
}

/// A preset file an earlier version wrote: the whole set of bindings.
#[derive(Clone, Debug, Deserialize)]
struct PresetFile {
    format: String,
    name: String,
    /// The OS the key names were written for; None = canonical (FilmCraft) notation.
    #[serde(default)]
    platform: Option<String>,
    /// `active.json` only: the active set differs from the preset it started from.
    #[serde(default)]
    modified: bool,
    bindings: Vec<LegacyBinding>,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacyBinding {
    command: String,
    keys: String,
    #[serde(default)]
    panel: Option<String>,
}

/// The id an earlier version's file names, today.
fn legacy_id(id: &str) -> &str {
    match id {
        "projectPanel.thumbnailLarger" => "mediaBin.zoom_in",
        "projectPanel.thumbnailSmaller" => "mediaBin.zoom_out",
        _ => id,
    }
}

/// A file's key text in canonical notation: a Windows file's `Ctrl` is the primary modifier and
/// `Win`/`Meta` the macOS Control key.
fn legacy_trigger(keys: &str, windows: bool) -> Option<Trigger> {
    if !windows || keys.ends_with('+') {
        return Trigger::parse(keys).ok();
    }
    let mut parts: Vec<&str> = keys.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let mut text: Vec<&str> = parts
        .into_iter()
        .map(|p| match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "ctl" => "Cmd",
            "win" | "windows" | "meta" | "super" => "Ctrl",
            _ => p,
        })
        .collect();
    text.push(key);
    Trigger::parse(&text.join("+")).ok()
}

/// Largest keyboard shortcuts file read: a full set is a few hundred kilobytes.
const MAX_FILE: u64 = 8 << 20;

fn read_text(path: &Path) -> std::result::Result<String, String> {
    // at most one byte past the limit is read, whatever the file's size says now
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_FILE + 1), &mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("{}: too large for a keyboard shortcuts file", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{}: not a text file", path.display()))
}

fn read_legacy(path: &Path) -> std::result::Result<PresetFile, String> {
    let text = read_text(path)?;
    let f = serde_json::from_str::<PresetFile>(&text).map_err(|e| e.to_string())?;
    if f.format == FILE_FORMAT { Ok(f) } else { Err("not a FilmCraft keyboard shortcuts file".into()) }
}

/// The custom set an imported file becomes: the set's own name, else "Imported"; never a built-in
/// set's, which would hide it from the list (an exported "FilmCraft Default" imported again, #2489):
/// that one gets " (Imported)".
fn import_name(name: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "Imported" } else { name };
    if BUILTIN_PRESETS.contains(&name) { format!("{name} (Imported)") } else { name.to_string() }
}

fn write_text(path: &Path, text: &str) -> std::result::Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    filmcraft_format::atomic_write(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// The active key bindings, the saved sets and their editing history.
/// One step of `shortcuts.undo` / `redo`: the overrides and the set they belong to, so undoing a
/// switch between sets selects the earlier set again instead of storing its keys in the later one.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    overrides: Overrides,
    active: String,
    /// Pointer gestures assigned in Controls (they are not keyboard chords, so the keymap cannot hold them).
    gestures: BTreeMap<String, String>,
}

/// Undo steps kept; older ones are dropped.
const MAX_UNDO: usize = 500;

pub struct Shortcuts {
    /// The keymap in force: the committed one, or the Keyboard Shortcuts dialog's copy while it
    /// previews its edits ([`Self::preview`]; the committed one then waits in `before_preview`).
    keymap: Keymap,
    profiles: Profiles,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Bumped on every change (frontends rebuild key maps and menus).
    revision: u64,
    external: Vec<CommandInfo>,
    /// Overrides the app fixes for keys it owns itself; folded into [`Self::overrides_for_current`].
    fixed: Overrides,
    dir: Option<PathBuf>,
    /// Why the `profiles.json` in `dir` could not be read: it is left alone, so nothing is saved over it this session.
    unreadable: Option<String>,
    builtins: Vec<(&'static str, Overrides)>,
    /// What [`Self::overrides_for_current`] hands out; one `Arc` until the bindings change, because the
    /// runtime rebuilds its keymap when the `Arc` changes.
    current: Arc<Overrides>,
    /// The sets were migrated from earlier files before the frontend's commands were registered, so
    /// the first registration migrates again with the full catalog.
    legacy_pending: bool,
    /// The committed keymap while the Keyboard Shortcuts dialog's edited copy is in force
    /// ([`Self::preview`]). Commands edit and save this one, so Cancel keeps their changes.
    before_preview: Option<Keymap>,
    /// The committed overrides the open Keyboard Shortcuts dialog started from ([`Self::editing_copy`]): OK keeps what
    /// commands changed meanwhile for the keys the dialog left as they were.
    edit_base: Option<Overrides>,
    /// Pointer gestures assigned to commands through Controls, by command id.
    gestures: BTreeMap<String, String>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self::new()
    }
}

impl Shortcuts {
    pub fn new() -> Self {
        let keymap = Keymap::new(Vec::new(), scopes(), Platform::current());
        let mut s = Shortcuts {
            keymap,
            profiles: Profiles::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 0,
            external: Vec::new(),
            fixed: Overrides::new(),
            dir: None,
            unreadable: None,
            builtins: Vec::new(),
            current: Arc::new(Overrides::new()),
            legacy_pending: false,
            before_preview: None,
            edit_base: None,
            gestures: BTreeMap::new(),
        };
        s.rebuild();
        s
    }

    // ---------------------------------------------------------------- the model

    /// The commands as keymap definitions, each with its default bindings.
    pub fn catalog(&self) -> Vec<CommandDef> {
        self.catalog_for(self.keymap.platform())
    }

    /// A counter that moves whenever the bindings change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The keymap overrides now in force with the registered fixed ones folded in: what the runtime's
    /// keymap is built from.
    pub fn overrides_for_current(&self) -> Arc<Overrides> {
        Arc::clone(&self.current)
    }

    /// The keymap in force, for readers (menus show its bindings); edits go through [`Self::edit`].
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The keymap, the profiles and the built-in sets, for the shortcuts dialog to edit; it calls
    /// [`Self::notify_changed`] when it changes them.
    pub fn edit(&mut self) -> (&mut Keymap, &mut Profiles, &craft::keymap::Builtins<'static>) {
        let keymap = match &mut self.before_preview {
            Some(committed) => committed,
            None => &mut self.keymap,
        };
        (keymap, &mut self.profiles, &self.builtins)
    }

    /// The committed keymap: the one in force, or the one a preview set aside.
    fn committed(&self) -> &Keymap {
        self.before_preview.as_ref().unwrap_or(&self.keymap)
    }

    fn committed_mut(&mut self) -> &mut Keymap {
        match &mut self.before_preview {
            Some(committed) => committed,
            None => &mut self.keymap,
        }
    }

    /// The committed overrides and the set in use, as an undo step records them.
    fn step(&self) -> Step {
        Step { overrides: self.committed().overrides().clone(), active: self.profiles.active_name(&self.builtins).to_string(), gestures: self.gestures.clone() }
    }

    fn push_undo(&mut self, before: Step) {
        self.undo.push(before);
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }

    fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Runs one edit of the committed keymap; a change becomes an undo step and clears redo.
    fn edit_keys<R>(&mut self, f: impl FnOnce(&mut Keymap) -> R) -> R {
        let before = self.step();
        let out = f(self.committed_mut());
        if *self.committed().overrides() != before.overrides || self.gestures != before.gestures {
            self.push_undo(before);
            self.redo.clear();
        }
        out
    }

    /// [`Self::edit_keys`] that also changes the pointer gestures, as one undo step: `change` edits the gestures first.
    fn edit_keys_and_gestures<R>(&mut self, change: impl FnOnce(&mut BTreeMap<String, String>), f: impl FnOnce(&mut Keymap) -> R) -> R {
        let before = self.step();
        let depth = self.undo.len();
        change(&mut self.gestures);
        let gestures_changed = self.gestures != before.gestures;
        let out = self.edit_keys(f);
        if self.undo.len() > depth {
            // the keymap's step began after the gesture change: put the gestures from before it back in that step
            if let Some(last) = self.undo.last_mut() {
                last.gestures = before.gestures;
            }
        } else if gestures_changed {
            self.push_undo(before);
            self.redo.clear();
        }
        out
    }

    /// Copies of the keymap, the sets and the built-in sets, for the Keyboard Shortcuts dialog to edit on its own while
    /// it is open: [`Self::preview`] puts its keymap in force as it changes, OK hands its edits to [`Self::accept`] and
    /// Cancel calls [`Self::end_preview`].
    pub fn editing_copy(&mut self) -> (Keymap, Profiles, Vec<(&'static str, Overrides)>) {
        self.edit_base = Some(self.committed().overrides().clone());
        (self.committed().clone(), self.profiles.clone(), self.builtins.clone())
    }

    /// Put `keymap`, the dialog's edited copy, in force without saving it, so menus and the command list show its
    /// keys at once. The committed keymap is set aside, and commands meanwhile (`shortcuts.set` over the control
    /// channel) edit and save it, never the preview; it comes back with [`Self::end_preview`].
    pub fn preview(&mut self, keymap: &Keymap) {
        let shown = std::mem::replace(&mut self.keymap, keymap.clone());
        self.before_preview.get_or_insert(shown);
        self.refresh();
    }

    /// Put the committed keymap back in force (the dialog was cancelled), with what commands changed meanwhile.
    pub fn end_preview(&mut self) {
        self.edit_base = None;
        if let Some(keymap) = self.before_preview.take() {
            self.keymap = keymap;
            self.refresh();
        }
    }

    /// Keep the dialog's edited keymap and, when it showed them, its sets, and save them. A command that changed keys
    /// while the dialog was open (`shortcuts.set` over the control channel) keeps its change wherever the dialog left
    /// that command's keys as they were when it opened.
    pub fn accept(&mut self, keymap: Keymap, profiles: Option<Profiles>) {
        let mut keymap = keymap;
        if let Some(base) = self.edit_base.take() {
            let committed = self.committed().overrides();
            if *committed != base {
                let edited = keymap.overrides();
                let mut merged = committed.clone();
                let keys: std::collections::BTreeSet<&str> = base.iter().chain(edited.iter()).map(|(key, _)| key).collect();
                for key in keys {
                    if edited.get(key) != base.get(key) {
                        match edited.get(key) {
                            Some(texts) => {
                                merged.insert(key, texts.to_vec());
                            }
                            None => {
                                merged.remove(key);
                            }
                        }
                    }
                }
                keymap.set_overrides(merged);
            }
        }
        self.before_preview = None;
        self.keymap = keymap;
        if let Some(profiles) = profiles {
            self.profiles = profiles;
        }
        self.notify_changed();
    }

    /// `text` as a craft-keymap set: a preset file of an earlier version (told by its `format` tag) is converted
    /// into one, other text comes back as it is, for the dialog's own import to read.
    pub fn set_text(&self, text: &str) -> std::result::Result<String, String> {
        match serde_json::from_str::<PresetFile>(text) {
            Ok(f) if f.format == FILE_FORMAT => {
                let mut profiles = Profiles::default();
                profiles.reconcile(&self.builtins);
                let name = profiles.save_as(&import_name(&f.name), self.legacy_overrides(&f), &self.builtins).map_err(|e| e.to_string())?;
                profiles.export(&name, &self.builtins).map_err(|e| e.to_string())
            }
            _ => Ok(text.to_owned()),
        }
    }

    /// Register overrides the app fixes (F6 and Shift+F6 left for the pane moves).
    pub fn register_fixed(&mut self, fixed: Overrides) {
        self.fixed = fixed;
        self.refresh();
    }

    /// Tell the shortcut model that its keymap or sets changed: keeps the keymap's overrides in the
    /// active set (an edited built-in set is kept as a copy), saves the sets and bumps the revision.
    pub fn notify_changed(&mut self) {
        let overrides = self.committed().overrides().clone();
        if overrides != *self.profiles.active_overrides(&self.builtins) {
            let copy = format!("{} (Edited)", self.profiles.active_name(&self.builtins));
            if let Err(e) = self.profiles.store(overrides, &self.builtins, &copy) {
                log::warn!("keeping the edited keyboard shortcuts: {e}");
            }
        }
        self.persist();
        self.refresh();
    }

    fn refresh(&mut self) {
        self.revision += 1;
        let mut merged = self.keymap.overrides().clone();
        for (key, texts) in self.fixed.iter() {
            merged.insert(key, texts.to_vec());
        }
        self.current = Arc::new(merged);
    }

    /// Rebuild the catalog, the built-in sets and the keymap after the commands changed.
    fn rebuild(&mut self) {
        let platform = self.keymap.platform();
        let catalog = self.catalog_for(platform);
        self.builtins = builtin_sets(&catalog, platform);
        self.profiles.reconcile(&self.builtins);
        let active = self.profiles.active_overrides(&self.builtins).clone();
        self.keymap = Keymap::new(catalog, scopes(), platform).with_overrides(active);
        self.forget_history();
        self.refresh();
    }

    /// The keymap of the sets in force as it is on `platform`.
    pub(crate) fn keymap_for(&self, platform: Platform) -> Keymap {
        Keymap::new(self.catalog_for(platform), scopes(), platform).with_overrides(self.keymap.overrides().clone())
    }

    /// Make the keymap follow the active set and save the sets; one undoable step back to `before`
    /// (taken before the set changed) when the keys or the set in use differ.
    fn follow_profile(&mut self, before: Step) {
        let overrides = self.profiles.active_overrides(&self.builtins).clone();
        self.committed_mut().set_overrides(overrides);
        if self.step() != before {
            self.push_undo(before);
            self.redo.clear();
        }
        self.persist();
        self.refresh();
    }

    /// Take `profiles` as the sets, the keymap following the active one, with no undo history. Unless
    /// `save`, nothing is written: the sets are not final yet.
    fn adopt(&mut self, profiles: Profiles, save: bool) {
        self.profiles = profiles;
        self.profiles.reconcile(&self.builtins);
        let overrides = self.profiles.active_overrides(&self.builtins).clone();
        self.committed_mut().set_overrides(overrides);
        self.forget_history();
        if save {
            self.persist();
        }
        self.refresh();
    }

    // ---------------------------------------------------------------- commands

    /// Every bindable command (engine + frontend), in registry order.
    pub fn commands(&self) -> Vec<CommandInfo> {
        let mut v: Vec<CommandInfo> =
            crate::commands::command_specs().iter().filter(|c| bindable(c)).map(|c| CommandInfo::new(c.id, c.label, c.menu, c.shortcut)).collect();
        for e in &self.external {
            if !v.iter().any(|c| c.id == e.id) {
                v.push(e.clone());
            }
        }
        v
    }

    pub fn command(&self, id: &str) -> Option<CommandInfo> {
        self.commands().into_iter().find(|c| c.id == id)
    }

    fn known(&self, id: &str) -> bool {
        crate::commands::find(id).is_some() || self.external.iter().any(|c| c.id == id)
    }

    /// Commands owned by the frontend (tools, transport, panels…). The catalog and the built-in sets
    /// are rebuilt so their defaults appear.
    pub fn register_external(&mut self, cmds: Vec<CommandInfo>) {
        self.external = cmds;
        self.rebuild();
        if std::mem::take(&mut self.legacy_pending)
            && let Some(dir) = self.dir.clone()
            && let Some(p) = self.load_legacy(&dir)
        {
            // converted against the whole catalog now: this is the migration `profiles.json` keeps
            self.adopt(p, true);
        }
    }

    /// Default bindings of every known command, plus FilmCraft's panel shortcuts: (command, keys, panel).
    fn base_defaults(&self) -> Vec<(String, String, Option<String>)> {
        let mut out = Vec::new();
        for c in self.commands() {
            for (k, p) in &c.defaults {
                out.push((c.id.clone(), k.clone(), p.clone()));
            }
        }
        for (c, k, p) in presets::FILMCRAFT_PANEL.iter().chain(presets::PREMIERE_PANEL) {
            if self.known(c) {
                out.push((c.to_string(), k.to_string(), panel_opt(p).map(str::to_string)));
            }
        }
        out
    }

    /// Premiere-default entries FilmCraft Default adopts on this platform: commands with no shortcut
    /// of their own whose Premiere key is free in that context.
    pub fn audit(&self) -> Vec<(String, String, Option<String>)> {
        self.audit_for(&self.base_defaults(), self.keymap.platform())
    }

    /// [`Self::audit`] on `platform`. The Premiere table is Premiere's macOS keyboard: off macOS the
    /// Control and Command keys are the same key, so an entry whose key would collide there with one
    /// already taken (`⌃T` vs `⌘T`) is left out, and the command keeps no default key.
    fn audit_for(&self, base: &[(String, String, Option<String>)], platform: Platform) -> Vec<(String, String, Option<String>)> {
        let effective = |keys: &str| Trigger::parse(keys).ok().map(|t| t.effective(platform));
        let mut added: Vec<(String, String, Option<String>)> = Vec::new();
        for (c, k, p) in presets::PREMIERE {
            if !self.known(c) || base.iter().any(|b| b.0 == *c) {
                continue;
            }
            let panel = panel_opt(p);
            let key = effective(k);
            let taken =
                base.iter().chain(added.iter()).any(|o| o.2.as_deref().unwrap_or(APPLICATION) == panel.unwrap_or(APPLICATION) && effective(&o.1) == key);
            if !taken {
                added.push((c.to_string(), normal(k), panel.map(str::to_string)));
            }
        }
        added
    }

    /// The catalog on `platform`: every command with its defaults (its own, FilmCraft's panel keys
    /// and the audit's).
    fn catalog_for(&self, platform: Platform) -> Vec<CommandDef> {
        let base = self.base_defaults();
        let audit = self.audit_for(&base, platform);
        let mut by_id: HashMap<&str, Vec<&(String, String, Option<String>)>> = HashMap::new();
        for row in base.iter().chain(audit.iter()) {
            by_id.entry(row.0.as_str()).or_default().push(row);
        }
        let mut defs: Vec<CommandDef> = self
            .commands()
            .into_iter()
            .map(|c| {
                let path = if c.menu.is_empty() { vec![c.category.clone()] } else { c.menu.clone() };
                let mut def = CommandDef::new(CommandRef::new(c.id.as_str()), c.label.as_str(), Scope::app()).with_path(path);
                for row in by_id.get(c.id.as_str()).into_iter().flatten() {
                    if let Some(b) = binding(&row.1, row.2.as_deref())
                        && !def.defaults.contains(&b)
                    {
                        def = def.with_default(b);
                    }
                }
                def
            })
            .collect();
        drop_control_collisions(&mut defs, platform);
        defs
    }

    // ---------------------------------------------------------------- files

    fn profiles_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(DIR_NAME).join(PROFILES_FILE))
    }

    /// Write the sets to `profiles.json` (nothing without a data directory).
    fn write_profiles(&self) -> std::result::Result<(), String> {
        let Some(path) = self.profiles_path() else { return Ok(()) };
        if let Some(why) = &self.unreadable {
            return Err(format!("{} could not be read ({why}) and is left as it is; the change applies to this session only", path.display()));
        }
        let text = serde_json::to_string_pretty(&self.profiles).map_err(|e| e.to_string())?;
        write_text(&path, &text)
    }

    fn persist(&self) {
        if let Err(e) = self.write_profiles() {
            log::warn!("saving keyboard shortcuts: {e}");
        }
        if let Err(e) = self.write_gestures() {
            log::warn!("saving Controls gestures: {e}");
        }
    }

    fn gestures_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(DIR_NAME).join(GESTURES_FILE))
    }

    fn write_gestures(&self) -> std::result::Result<(), String> {
        let Some(path) = self.gestures_path() else { return Ok(()) };
        if self.gestures.is_empty() && !path.exists() {
            return Ok(());
        }
        write_text(&path, &serde_json::to_string_pretty(&self.gestures).map_err(|e| e.to_string())?)
    }

    /// The saved gesture assignments; anything that is not a Controls gesture (or a cleared binding) is dropped.
    fn load_gestures(&mut self) {
        let Some(path) = self.gestures_path() else { return };
        let Ok(bytes) = std::fs::read(&path) else { return };
        match serde_json::from_slice::<BTreeMap<String, String>>(&bytes) {
            Ok(saved) => self.gestures = saved.into_iter().filter(|(_, gesture)| gesture.is_empty() || is_controls_gesture(gesture)).collect(),
            Err(e) => log::warn!("{}: {e}", path.display()),
        }
    }

    /// Use the per-user data directory: loads the saved sets, or, when there is no `profiles.json`,
    /// migrates the files of earlier versions (which stay in place). A `profiles.json` that cannot be
    /// read is left alone: nothing is saved over it in this session, and the changes made meanwhile apply to the
    /// session only. The migration is written once the frontend's commands are registered
    /// ([`Self::register_external`]), so an interrupted start migrates again from the old files.
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        self.unreadable = None;
        self.load_gestures();
        let Some(path) = self.profiles_path() else { return };
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Profiles>(&bytes) {
                Ok(p) => self.adopt(p, true),
                Err(e) => {
                    log::warn!("{}: {e}", path.display());
                    self.unreadable = Some(e.to_string());
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(p) = self.load_legacy(data_dir) {
                    self.legacy_pending = true;
                    self.adopt(p, false);
                }
            }
            Err(e) => {
                log::warn!("{}: {e}", path.display());
                self.unreadable = Some(e.to_string());
            }
        }
    }

    // A method, not `fn load_legacy(dir: &Path)`: the converter needs the catalog to tell a cleared key from a default.
    /// The sets in the per-file layout of earlier versions: the user's preset files and the active
    /// set. `None` when there are none.
    fn load_legacy(&self, dir: &Path) -> Option<Profiles> {
        let folder = dir.join(DIR_NAME);
        let mut active = None;
        let mut users = Vec::new();
        for e in std::fs::read_dir(&folder).ok()?.flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| !x.eq_ignore_ascii_case("json")) {
                continue;
            }
            let Ok(f) = read_legacy(&path) else { continue };
            if e.file_name() == ACTIVE_FILE {
                active = Some(f);
            } else {
                users.push(f);
            }
        }
        if active.is_none() && users.is_empty() {
            return None;
        }
        users.sort_by(|a, b| a.name.cmp(&b.name));
        let mut profiles = Profiles::default();
        profiles.reconcile(&self.builtins);
        for f in &users {
            let name = f.name.trim();
            if name.is_empty() || BUILTIN_PRESETS.contains(&name) {
                continue;
            }
            let _ = profiles.save_as(name, self.legacy_overrides(f), &self.builtins);
        }
        // importing a set selects it; without an active file the earlier versions used the default
        let _ = profiles.select(DEFAULT_PRESET, &self.builtins);
        if let Some(a) = active {
            let name = a.name.trim().to_string();
            if !a.modified && profiles.get(&name, &self.builtins).is_some() {
                let _ = profiles.select(&name, &self.builtins);
            } else {
                // the set was edited since its preset: it stays a set of its own
                let _ = profiles.select(DEFAULT_PRESET, &self.builtins);
                let copy = if profiles.taken(&name, &self.builtins) { format!("{name} (Edited)") } else { name };
                if let Ok(n) = profiles.save_as(&copy, self.legacy_overrides(&a), &self.builtins) {
                    let _ = profiles.select(&n, &self.builtins);
                }
            }
        }
        Some(profiles)
    }

    /// The overrides that make the catalog's defaults into the set a legacy file holds: a command the
    /// file does not list has no key, one it lists has exactly the listed keys.
    fn legacy_overrides(&self, f: &PresetFile) -> Overrides {
        let windows = f.platform.as_deref().and_then(platform_from_name).is_some_and(|p| p != Platform::Mac);
        let mut km = Keymap::new(self.catalog(), scopes(), self.keymap.platform());
        let mut wanted: HashMap<String, Vec<Binding>> = HashMap::new();
        for b in &f.bindings {
            let id = legacy_id(&b.command);
            if km.bindable(&CommandRef::new(id)).is_none() {
                continue;
            }
            let Ok(panel) = check_panel(b.panel.as_deref()) else { continue };
            let Some(trigger) = legacy_trigger(&b.keys, windows) else { continue };
            let bound = match panel {
                None => Binding::new(trigger),
                Some(p) => match Scope::new(p) {
                    Some(s) => Binding::in_scope(trigger, s),
                    None => continue,
                },
            };
            let list = wanted.entry(id.to_string()).or_default();
            if !list.contains(&bound) {
                list.push(bound);
            }
        }
        let commands: Vec<CommandRef> = km.catalog().iter().map(|d| d.command.clone()).collect();
        for cmd in commands {
            let desired = wanted.remove(&cmd.id).unwrap_or_default();
            let defaults = km.default_bindings(&cmd);
            let same = desired.len() == defaults.len() && desired.iter().all(|d| defaults.contains(d));
            if !same {
                let _ = km.set_bindings(&cmd, desired, Policy::Keep);
            }
        }
        km.overrides().clone()
    }

    // ---------------------------------------------------------------- sets

    /// Make the saved set `name` the active one.
    pub fn load_preset(&mut self, name: &str) -> std::result::Result<(), String> {
        let before = self.step();
        self.profiles.select(name, &self.builtins).map_err(|e| e.to_string())?;
        self.follow_profile(before);
        Ok(())
    }

    /// Save the bindings in force as the set `name` (replacing a custom set of that name) and make it active.
    /// When the sets cannot be written, nothing changes and the error is returned.
    pub fn save_preset(&mut self, name: &str) -> std::result::Result<PathBuf, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a preset needs a name".into());
        }
        if BUILTIN_PRESETS.iter().any(|b| b.eq_ignore_ascii_case(name)) {
            return Err(format!("`{name}` is a built-in preset; choose another name"));
        }
        let path = self.profiles_path().ok_or("no data directory for custom presets")?;
        let before = self.step();
        let kept = self.profiles.clone();
        let overrides = self.committed().overrides().clone();
        let saved = self
            .put_set(name, overrides)
            .and_then(|saved| self.profiles.select(&saved, &self.builtins).map_err(|e| e.to_string()))
            .and_then(|()| self.write_profiles().map_err(|e| format!("saving keyboard shortcuts: {e}")));
        if let Err(e) = saved {
            self.profiles = kept;
            return Err(e);
        }
        self.follow_profile(before);
        Ok(path)
    }

    /// Store `overrides` as the custom set `name`, replacing one of that name.
    fn put_set(&mut self, name: &str, overrides: Overrides) -> std::result::Result<String, String> {
        if self.profiles.sets().contains_key(name) {
            self.profiles.delete(name, &self.builtins).map_err(|e| e.to_string())?;
        }
        self.profiles.save_as(name, overrides, &self.builtins).map_err(|e| e.to_string())
    }

    pub fn delete_preset(&mut self, name: &str) -> std::result::Result<(), String> {
        let before = self.step();
        self.profiles.delete(name, &self.builtins).map_err(|e| e.to_string())?;
        self.follow_profile(before);
        Ok(())
    }

    /// The active set as export text.
    pub fn export_text(&self) -> std::result::Result<String, String> {
        self.profiles.export(self.profiles.active_name(&self.builtins), &self.builtins).map_err(|e| e.to_string())
    }

    /// Import a set from craft-keymap profiles text or from a preset file of an earlier version
    /// (told by its `format` tag) and make it active; returns the set's name.
    pub fn import_text(&mut self, text: &str) -> std::result::Result<String, String> {
        self.import_as(text, true)
    }

    fn import_as(&mut self, text: &str, activate: bool) -> std::result::Result<String, String> {
        let before = self.step();
        let previous = before.active.clone();
        let name = match serde_json::from_str::<PresetFile>(text) {
            Ok(f) if f.format == FILE_FORMAT => {
                let overrides = self.legacy_overrides(&f);
                self.put_set(&import_name(&f.name), overrides)?
            }
            _ => self.profiles.import(text, &self.builtins).map_err(|e| e.to_string())?,
        };
        self.profiles.select(if activate { &name } else { &previous }, &self.builtins).map_err(|e| e.to_string())?;
        self.follow_profile(before);
        Ok(name)
    }

    // ---------------------------------------------------------------- editing

    /// Assign `keys` to `command`. Unless `add`, the command's other shortcuts in that context are
    /// replaced. Unless `keep_conflicts`, the key is taken away from any other command bound to it
    /// in the same context (returned as `reassigned`: command, keys, panel).
    pub fn set(
        &mut self,
        command: &str,
        keys: &str,
        panel: Option<&str>,
        add: bool,
        keep_conflicts: bool,
    ) -> std::result::Result<Vec<(String, String, Option<String>)>, String> {
        let cmd = CommandRef::new(command);
        if self.keymap.bindable(&cmd).is_none() {
            return Err(format!("unknown command `{command}`"));
        }
        let scope = match check_panel(panel)? {
            None => None,
            Some(p) => Some(Scope::new(p).ok_or_else(|| format!("bad panel `{p}`"))?),
        };
        let trigger = Trigger::parse(keys).map_err(|e| format!("{e}"))?;
        let bound = match &scope {
            None => Binding::new(trigger),
            Some(s) => Binding::in_scope(trigger, s.clone()),
        };
        let policy = if keep_conflicts { Policy::Keep } else { Policy::Steal };
        let family = family(command);
        let home = Scope::app();
        let ctx = scope.clone().unwrap_or_else(Scope::app);
        let replaces_gesture = !add && scope.is_none();
        let taken = self.edit_keys_and_gestures(
            |gestures| {
                if replaces_gesture {
                    gestures.remove(command);
                }
            },
            |k| -> std::result::Result<Vec<craft::keymap::Holder>, String> {
                let before: Vec<Binding> = family.iter().flat_map(|c| k.bindings(c)).collect();
                let assigned = k.assign(&cmd, bound.clone(), policy).map_err(|e| format!("{e:?}"))?;
                if !add {
                    // the key as the keymap compares it: off macOS `Cmd+K` and `Ctrl+K` are one key, which
                    // `assign` kept rather than add twice
                    let platform = k.platform();
                    let new_key = bound.trigger.effective(platform);
                    for c in &family {
                        for b in k.bindings(c) {
                            let is_new = *c == cmd && b.trigger.effective(platform) == new_key;
                            if b.scope_or(&home) == &ctx && !is_new {
                                k.remove(c, &b);
                            }
                        }
                    }
                }
                follow_twins(k, &cmd, &before);
                Ok(assigned.taken_from)
            },
        )?;
        self.notify_changed();
        Ok(taken.into_iter().map(|h| (h.command.id, h.binding.trigger.portable(), panel_of(&h.binding))).collect())
    }

    /// Remove shortcuts of `command` (one key, or all; in one context, or all).
    pub fn clear(&mut self, command: &str, keys: Option<&str>, panel: Option<&str>) -> std::result::Result<usize, String> {
        let trigger = keys.map(Trigger::parse).transpose().map_err(|e| format!("{e}"))?;
        let selected: Option<Option<Scope>> = match panel {
            None => None,
            Some(p) => Some(match check_panel(Some(p))? {
                None => None,
                Some(n) => Some(Scope::new(n).ok_or_else(|| format!("bad panel `{n}`"))?),
            }),
        };
        let cmd = CommandRef::new(command);
        let family = family(command);
        // File ▸ Close and Close Sequence share Cmd+W (app + Timeline). The editor's Clear always sends
        // the application scope; for this pair that means every scope, which is what frees the chord (#773).
        let twins = shortcut_twins(command);
        let home = Scope::app();
        // Clearing every application-wide key also unbinds the pointer gesture the command shows (an empty gesture
        // means unbound, so the declared default does not come back).
        let had_gesture = self.gestures.get(command).map_or_else(|| self.declared_gesture(command).is_some(), |g| !g.is_empty());
        let unbinds_gesture = had_gesture && trigger.is_none() && matches!(selected, None | Some(None));
        let removed = self.edit_keys_and_gestures(
            |gestures| {
                if unbinds_gesture {
                    gestures.insert(command.to_string(), String::new());
                }
            },
            |k| {
                let before: Vec<Binding> = family.iter().flat_map(|c| k.bindings(c)).collect();
                // the key as the keymap compares it, as `set` does: off macOS `Cmd+K` and `Ctrl+K` are one key
                let platform = k.platform();
                let key_ok = |b: &Binding| trigger.as_ref().is_none_or(|t| b.trigger.effective(platform) == t.effective(platform));
                let mut n = 0usize;
                for c in &family {
                    for b in k.bindings(c) {
                        let hit = key_ok(&b)
                            && match &selected {
                                None => true,
                                Some(None) if twins => true,
                                Some(s) => b.scope_or(&home) == s.as_ref().unwrap_or(&home),
                            };
                        if hit && k.remove(c, &b) {
                            n += 1;
                        }
                    }
                }
                n + follow_twins(k, &cmd, &before)
            },
        );
        if removed > 0 || unbinds_gesture {
            self.notify_changed();
        }
        Ok(removed)
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        let now = self.step();
        self.redo.push(now);
        self.restore(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        let now = self.step();
        self.push_undo(now);
        self.restore(step);
        true
    }

    /// Select the step's set again and put its keys in force. The keys are stored in that set, so a
    /// step from before a switch never lands in the set switched to; a set deleted since comes back.
    fn restore(&mut self, step: Step) {
        self.gestures = step.gestures.clone();
        if self.profiles.select(&step.active, &self.builtins).is_err()
            && let Err(e) = self.profiles.save_as(&step.active, step.overrides.clone(), &self.builtins)
        {
            log::warn!("restoring the keyboard shortcut set `{}`: {e}", step.active);
        }
        self.committed_mut().set_overrides(step.overrides);
        self.notify_changed();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// How many bindings the committed keymap holds, over every command and scope.
    fn binding_count(&self) -> usize {
        let km = self.committed();
        km.catalog().iter().map(|def| km.bindings(&def.command).len()).sum()
    }

    // ---------------------------------------------------------------- queries

    fn bindings_of(&self, id: &str) -> Vec<Binding> {
        family(id).iter().flat_map(|c| self.keymap.bindings(c)).collect()
    }

    /// Each binding of `id` as (keys text, panel name); `None` is application-wide.
    pub fn for_command(&self, id: &str) -> Vec<(String, Option<String>)> {
        self.bindings_of(id).iter().map(|b| (b.trigger.portable(), panel_of(b))).collect()
    }

    /// Every binding of every command, with the pointer gestures: what a conflict check compares against.
    pub fn flat_bindings(&self) -> Vec<FlatBinding> {
        let mut out = Vec::new();
        for info in self.commands() {
            for (keys, panel) in self.for_command(&info.id) {
                out.push(FlatBinding { command: info.id.to_string(), keys, panel });
            }
            if let Some(gesture) = self.gestures.get(info.id.as_str()).cloned().or_else(|| self.declared_gesture(&info.id)).filter(|g| !g.is_empty()) {
                out.push(FlatBinding { command: info.id.to_string(), keys: gesture, panel: None });
            }
        }
        out
    }

    /// The shortcut menus show: the first application-wide one.
    pub fn primary(&self, id: &str) -> Option<String> {
        if let Some(gesture) = self.gestures.get(id) {
            return Some(gesture.clone()).filter(|g| !g.is_empty());
        }
        None.or_else(|| self.bindings_of(id).iter().find(|b| panel_of(b).is_none()).map(|b| b.trigger.portable())).or_else(|| self.declared_gesture(id))
    }

    /// The pointer gesture a command declares as its default (Controls bindings), if it is one.
    fn declared_gesture(&self, id: &str) -> Option<String> {
        let info = self.command(id)?;
        info.defaults.iter().find(|(keys, panel)| panel.is_none() && is_controls_gesture(keys)).map(|(keys, _)| keys.clone())
    }

    /// Assign a pointer gesture to a command exposed by a Controls binding.
    /// Keyboard chords continue to use [`Self::set`], which validates them as `Chord`s.
    pub fn set_gesture(&mut self, command: &str, gesture: &str) -> std::result::Result<(), String> {
        if self.command(command).is_none() {
            return Err(format!("unknown command `{command}`"));
        }
        if !is_controls_gesture(gesture) {
            return Err(format!("invalid Controls gesture `{gesture}`"));
        }
        let gesture = gesture.trim().to_string();
        if self.primary(command).as_deref() == Some(gesture.as_str()) {
            return Ok(());
        }
        let before = self.step();
        for c in family(command) {
            for b in self.committed().bindings(&c) {
                if panel_of(&b).is_none() {
                    self.committed_mut().remove(&c, &b);
                }
            }
        }
        self.gestures.insert(command.to_string(), gesture);
        self.push_undo(before);
        self.redo.clear();
        self.notify_changed();
        Ok(())
    }

    /// Restore one command's declared default bindings, including pointer gestures that are not
    /// keyboard chords and therefore cannot be passed through [`Self::set`].
    pub fn reset_command_to_default(&mut self, command: &str) -> std::result::Result<(), String> {
        let info = self.command(command).ok_or_else(|| format!("unknown command `{command}`"))?;
        let before = self.step();
        let depth = self.undo.len();
        let mut changed = self.gestures.remove(command).is_some();
        for c in family(command) {
            for b in self.committed().bindings(&c) {
                self.committed_mut().remove(&c, &b);
                changed = true;
            }
        }
        for (keys, panel) in &info.defaults {
            if is_controls_gesture(keys) {
                continue;
            }
            if self.set(command, keys, panel.as_deref(), true, true).is_ok() {
                changed = true;
            }
        }
        if changed {
            // `set` pushed its own steps; fold them into the one undo step
            self.undo.truncate(depth);
            self.push_undo(before);
            self.redo.clear();
            self.notify_changed();
        }
        Ok(())
    }

    /// [`Self::primary`] in this OS's notation (`⇧⌘K` on macOS, `Ctrl+Shift+K` elsewhere).
    pub fn display(&self, id: &str) -> Option<String> {
        self.bindings_of(id).iter().find(|b| panel_of(b).is_none()).map(|b| b.trigger.display(self.keymap.platform()))
    }

    /// The command a chord runs with `panel` focused, and the panel its binding is in.
    fn resolve(&self, chord: &Chord, panel: Option<&str>, p: Platform) -> Option<(String, Option<String>)> {
        let km = self.keymap_for(p);
        let active = panel.map_or(Active::NONE, Active::panel);
        let Lookup::Run(cmd) = km.lookup(chord, false, &active) else { return None };
        let eff = chord.effective(p);
        let found: Vec<Option<String>> = km.bindings(&cmd).iter().filter(|b| b.trigger.chord.effective(p) == eff).map(panel_of).collect();
        let at = found.iter().find(|s| panel.is_some() && s.as_deref() == panel).or(found.first()).cloned().flatten();
        Some((cmd.id, at))
    }

    /// Pairs of commands on one key in one context on `platform`.
    fn conflicts_json(&self, p: Platform) -> Vec<Value> {
        let home = Scope::app();
        self.keymap_for(p)
            .conflicts()
            .into_iter()
            // A panel key over an application key works in both places: `panel_overrides_json` lists those.
            .filter(|c| c.kind == ConflictKind::Clash)
            .map(|c| json!({"context": c.a.1.scope_or(&home).as_str(), "keys": c.chord.portable(), "commands": [c.a.0.id, c.b.0.id]}))
            .collect()
    }

    /// Panel shortcuts that shadow an application shortcut while their panel has focus.
    fn panel_overrides_json(&self, p: Platform) -> Vec<Value> {
        let km = self.keymap_for(p);
        let mut app: Vec<(Trigger, String)> = Vec::new();
        let mut panels: Vec<(String, Binding, String)> = Vec::new();
        for def in km.catalog() {
            for b in km.bindings(&def.command) {
                match panel_of(&b) {
                    None => app.push((b.trigger.effective(p), def.command.id.clone())),
                    Some(panel) => panels.push((panel, b, def.command.id.clone())),
                }
            }
        }
        let mut out = Vec::new();
        for (panel, b, id) in panels {
            let eff = b.trigger.effective(p);
            if let Some((_, other)) = app.iter().find(|(t, c)| *t == eff && *c != id) {
                out.push(json!({"panel": panel, "keys": b.trigger.portable(), "command": id, "overrides": other}));
            }
        }
        out
    }

    /// Bindings on one key (any modifiers): the shortcut editor's "Key:" list.
    fn for_key(&self, key: &str) -> std::result::Result<Vec<(Binding, String)>, String> {
        let target = Chord::parse(key).map_err(|e| format!("{e}"))?.key;
        let mut v: Vec<(Binding, String)> = Vec::new();
        for def in self.keymap.catalog() {
            for b in self.keymap.bindings(&def.command) {
                if b.trigger.chord.key == target {
                    v.push((b, def.command.id.clone()));
                }
            }
        }
        v.sort_by_key(|(b, _)| b.trigger.portable());
        Ok(v)
    }
}

// ------------------------------------------------------------------ commands

fn platform_p(p: &Value) -> Platform {
    str_p(p, "platform").and_then(platform_from_name).unwrap_or_else(Platform::current)
}

fn err(cmd: &str) -> impl Fn(String) -> EngineError + '_ {
    move |m| bad(cmd, m)
}

fn binding_json(b: &Binding, p: Platform) -> Value {
    json!({"keys": b.trigger.portable(), "panel": panel_of(b), "display": b.trigger.display(p)})
}

fn presets_json(s: &Session) -> Value {
    let sc = &s.shortcuts;
    let custom: Vec<&String> = sc.profiles.sets().keys().collect();
    json!({"active": sc.profiles.active_name(&sc.builtins), "builtin": BUILTIN_PRESETS, "custom": custom, "canUndo": sc.can_undo(), "canRedo": sc.can_redo()})
}

fn list(s: &Session, p: &Value) -> Value {
    let sc = &s.shortcuts;
    let plat = platform_p(p);
    // Labels can be user-named in any script, so the match folds case beyond ASCII.
    let q = str_p(p, "query").map(str::to_lowercase);
    let assigned_only = bool_p(p, "assigned").unwrap_or(false);
    let panel = str_p(p, "panel").and_then(|x| check_panel(Some(x)).ok().flatten());
    let rows: Vec<Value> = sc
        .commands()
        .into_iter()
        .filter_map(|c| {
            let bs: Vec<Binding> = sc.bindings_of(&c.id).into_iter().filter(|b| panel.is_none() || panel_of(b).as_deref() == panel).collect();
            if assigned_only && bs.is_empty() {
                return None;
            }
            let label = crate::marker_color_commands::shortcut_label(s, &c.id).unwrap_or_else(|| c.label.clone());
            if let Some(q) = &q {
                let hit = label.to_lowercase().contains(q.as_str())
                    || c.label.to_lowercase().contains(q.as_str())
                    || c.id.to_lowercase().contains(q.as_str())
                    || bs.iter().any(|b| b.trigger.portable().to_lowercase().contains(q.as_str()) || b.trigger.display(plat).to_lowercase().contains(q.as_str()));
                if !hit {
                    return None;
                }
            }
            Some(json!({"id": c.id, "label": label, "category": c.category, "menu": c.menu, "shortcuts": bs.iter().map(|b| binding_json(b, plat)).collect::<Vec<_>>()}))
        })
        .collect();
    json!(rows)
}

pub fn commands() -> Vec<CommandSpec> {
    macro_rules! sc {
        ($id:literal, $label:literal, $params:literal, $journal:expr, $run:expr) => {
            CommandSpec {
                id: $id,
                label: $label,
                menu: &[],
                shortcut: None,
                params: $params,
                enabled: always,
                run: $run,
                journal: $journal,
                named: crate::commands::NamedKeys::NONE,
            }
        };
    }
    vec![
        sc!("shortcuts.list", "List Keyboard Shortcuts", r#"{"query":str?,"panel":str?,"assigned":bool?,"platform":"mac|windows|linux"?}"#, false, |s, p| Ok(
            list(s, p)
        )),
        sc!("shortcuts.get", "Get Shortcuts of a Command", r#"{"command":id,"platform":str?}"#, false, |s, p| {
            let id = str_p(p, "command").ok_or_else(|| bad("shortcuts.get", "need `command`"))?;
            let c = s.shortcuts.command(id).ok_or_else(|| bad("shortcuts.get", format!("unknown command `{id}`")))?;
            let plat = platform_p(p);
            let bs: Vec<Value> = s.shortcuts.bindings_of(id).iter().map(|b| binding_json(b, plat)).collect();
            let label = crate::marker_color_commands::shortcut_label(s, &c.id).unwrap_or(c.label);
            Ok(json!({"id": c.id, "label": label, "category": c.category, "shortcuts": bs}))
        }),
        sc!("shortcuts.set", "Assign Shortcut", r#"{"command":id,"keys":"Cmd+Shift+K","panel":str?,"add":bool?,"keepConflicts":bool?}"#, true, |s, p| {
            let id = str_p(p, "command").ok_or_else(|| bad("shortcuts.set", "need `command`"))?;
            let keys = str_p(p, "keys").ok_or_else(|| bad("shortcuts.set", "need `keys`"))?;
            let r = s
                .shortcuts
                .set(id, keys, str_p(p, "panel"), bool_p(p, "add").unwrap_or(false), bool_p(p, "keepConflicts").unwrap_or(false))
                .map_err(err("shortcuts.set"))?;
            let reassigned: Vec<Value> = r.into_iter().map(|(command, keys, panel)| json!({"command": command, "keys": keys, "panel": panel})).collect();
            let conflicts = s.shortcuts.conflicts_json(Platform::current());
            Ok(json!({"keys": normal(keys), "reassigned": reassigned, "conflicts": conflicts}))
        }),
        sc!("shortcuts.setGesture", "Assign Pointer Gesture", r#"{"command":id,"gesture":str}"#, true, |s, p| {
            let id = str_p(p, "command").ok_or_else(|| bad("shortcuts.setGesture", "need `command`"))?;
            let gesture = str_p(p, "gesture").ok_or_else(|| bad("shortcuts.setGesture", "need `gesture`"))?;
            s.shortcuts.set_gesture(id, gesture).map_err(err("shortcuts.setGesture"))?;
            Ok(json!({"command": id, "gesture": gesture}))
        }),
        sc!("shortcuts.resetCommandToDefault", "Reset Shortcut to Default", r#"{"command":id}"#, true, |s, p| {
            let id = str_p(p, "command").ok_or_else(|| bad("shortcuts.resetCommandToDefault", "need `command`"))?;
            s.shortcuts.reset_command_to_default(id).map_err(err("shortcuts.resetCommandToDefault"))?;
            Ok(json!({"command": id, "shortcuts": s.shortcuts.for_command(id).iter().map(|(keys, _)| keys.clone()).collect::<Vec<_>>()}))
        }),
        sc!("shortcuts.clear", "Clear Shortcut", r#"{"command":id,"keys":str?,"panel":str?}"#, true, |s, p| {
            let id = str_p(p, "command").ok_or_else(|| bad("shortcuts.clear", "need `command`"))?;
            let n = s.shortcuts.clear(id, str_p(p, "keys"), str_p(p, "panel")).map_err(err("shortcuts.clear"))?;
            Ok(json!({"removed": n}))
        }),
        sc!("shortcuts.undo", "Undo Shortcut Change", "{}", true, |s, _| Ok(json!({"undone": s.shortcuts.undo()}))),
        sc!("shortcuts.redo", "Redo Shortcut Change", "{}", true, |s, _| Ok(json!({"redone": s.shortcuts.redo()}))),
        sc!("shortcuts.conflicts", "Shortcut Conflicts", r#"{"platform":"mac|windows|linux"?}"#, false, |s, p| {
            let plat = platform_p(p);
            Ok(json!({"conflicts": s.shortcuts.conflicts_json(plat), "panelOverrides": s.shortcuts.panel_overrides_json(plat)}))
        }),
        sc!("shortcuts.forKey", "Shortcuts on a Key", r#"{"key":"K","platform":str?}"#, false, |s, p| {
            let k = str_p(p, "key").ok_or_else(|| bad("shortcuts.forKey", "need `key`"))?;
            let plat = platform_p(p);
            let rows = s.shortcuts.for_key(k).map_err(err("shortcuts.forKey"))?;
            Ok(json!(
                rows.iter()
                    .map(|(b, id)| json!({"keys": b.trigger.portable(), "display": b.trigger.display(plat), "command": id, "panel": panel_of(b)}))
                    .collect::<Vec<_>>()
            ))
        }),
        sc!("shortcuts.resolve", "Resolve Shortcut", r#"{"keys":str,"panel":str?,"platform":str?}"#, false, |s, p| {
            let keys = str_p(p, "keys").ok_or_else(|| bad("shortcuts.resolve", "need `keys`"))?;
            let c = Chord::parse(keys).map_err(|e| bad("shortcuts.resolve", format!("{e}")))?;
            let panel = check_panel(str_p(p, "panel")).map_err(err("shortcuts.resolve"))?;
            Ok(s.shortcuts.resolve(&c, panel, platform_p(p)).map(|(command, panel)| json!({"command": command, "panel": panel})).unwrap_or(Value::Null))
        }),
        sc!("shortcuts.presets", "Keyboard Shortcut Presets", "{}", false, |s, _| Ok(presets_json(s))),
        sc!("shortcuts.loadPreset", "Load Shortcut Preset", r#"{"name":str}"#, true, |s, p| {
            let n = str_p(p, "name").ok_or_else(|| bad("shortcuts.loadPreset", "need `name`"))?;
            s.shortcuts.load_preset(n).map_err(err("shortcuts.loadPreset"))?;
            Ok(presets_json(s))
        }),
        sc!("shortcuts.savePreset", "Save Shortcut Preset As", r#"{"name":str}"#, true, |s, p| {
            let n = str_p(p, "name").ok_or_else(|| bad("shortcuts.savePreset", "need `name`"))?;
            let path = s.shortcuts.save_preset(n).map_err(err("shortcuts.savePreset"))?;
            Ok(json!({"path": path, "presets": presets_json(s)}))
        }),
        sc!("shortcuts.deletePreset", "Delete Shortcut Preset", r#"{"name":str}"#, true, |s, p| {
            let n = str_p(p, "name").ok_or_else(|| bad("shortcuts.deletePreset", "need `name`"))?;
            s.shortcuts.delete_preset(n).map_err(err("shortcuts.deletePreset"))?;
            Ok(presets_json(s))
        }),
        sc!("shortcuts.export", "Export Keyboard Shortcuts", r#"{"path":str}"#, true, |s, p| {
            let path = str_p(p, "path").ok_or_else(|| bad("shortcuts.export", "need `path`"))?;
            let text = s.shortcuts.export_text().map_err(err("shortcuts.export"))?;
            write_text(Path::new(path), &text).map_err(err("shortcuts.export"))?;
            Ok(json!({"path": path, "bindings": s.shortcuts.binding_count(), "set": s.shortcuts.profiles.active_name(&s.shortcuts.builtins)}))
        }),
        sc!("shortcuts.import", "Import Keyboard Shortcuts", r#"{"path":str,"activate":bool=true}"#, true, |s, p| {
            let path = str_p(p, "path").ok_or_else(|| bad("shortcuts.import", "need `path`"))?;
            let path = Path::new(path);
            let activate = bool_p(p, "activate").unwrap_or(true);
            let name = read_text(path).and_then(|text| s.shortcuts.import_as(&text, activate)).map_err(|why| {
                // Premiere Pro's own shortcut files (#2489): say so, instead of a parse error
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("kys")) {
                    bad(
                        "shortcuts.import",
                        format!(
                            "{}: Premiere Pro .kys files can't be imported yet; choose the \"Premiere Pro Compatible\" preset for Premiere's default keys",
                            path.display()
                        ),
                    )
                } else {
                    bad("shortcuts.import", format!("{}: {why}", path.display()))
                }
            })?;
            Ok(json!({"name": name, "presets": presets_json(s)}))
        }),
        sc!("shortcuts.audit", "Shortcut Audit", "{}", false, |s, _| {
            let a: Vec<Value> =
                s.shortcuts.audit().into_iter().map(|(command, keys, panel)| json!({"command": command, "keys": keys, "panel": panel})).collect();
            Ok(json!({"count": a.len(), "assigned": a}))
        }),
    ]
}

#[cfg(test)]
mod naming_tests {
    use craft::keymap::{CommandRef, Keymap, Platform, Scope};

    use super::{CommandInfo, LegacyBinding, PresetFile, Shortcuts, check_panel, scopes};

    #[test]
    fn grading_shortcut_category_preserves_legacy_command_identity() {
        let command = CommandInfo::new("lumetri.setLook", "Set Creative Look", &[], Some("Cmd+Alt+L"));
        assert_eq!(command.category, "Color Grading");
        assert_eq!(command.id, "lumetri.setLook");
        assert_eq!(command.label, "Set Creative Look");
        assert!(command.menu.is_empty());
        assert_eq!(command.defaults, [("Cmd+Alt+L".to_string(), None)]);
    }

    #[test]
    fn grading_shortcuts_import_old_and_current_panel_names() {
        let mut s = Shortcuts::new();
        s.register_external(vec![CommandInfo::new("playback.toggle", "Play/Stop", &[], Some("Space"))]);
        for name in ["Lumetri Color", "Color Grade", "Color Grading"] {
            assert_eq!(check_panel(Some(name)).unwrap(), Some("Color Grading"));
            let file = PresetFile {
                format: super::FILE_FORMAT.into(),
                name: "Old".into(),
                platform: Some("mac".into()),
                modified: false,
                bindings: vec![LegacyBinding { command: "playback.toggle".into(), keys: "Cmd+1".into(), panel: Some(name.into()) }],
            };
            let km = Keymap::new(s.catalog_for(Platform::Mac), scopes(), Platform::Mac).with_overrides(s.legacy_overrides(&file));
            let bound = km.bindings(&CommandRef::new("playback.toggle"));
            assert_eq!(bound.len(), 1);
            assert_eq!(bound[0].scope.as_ref().map(Scope::as_str), Some("Color Grading"));
        }
    }
}

#[cfg(test)]
mod reset_default_tests {
    use super::{CommandInfo, Shortcuts};

    #[test]
    fn reset_command_restores_a_declared_pointer_gesture_and_is_undoable() {
        let mut shortcuts = Shortcuts::new();
        shortcuts.register_external(vec![CommandInfo::new("timeline.sliderCenter", "Center on Playhead", &["Timeline"], Some("Double Click"))]);
        shortcuts.set("timeline.sliderCenter", "Ctrl+K", None, false, true).expect("assign a keyboard shortcut");

        shortcuts.reset_command_to_default("timeline.sliderCenter").expect("restore the declared gesture default");
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Double Click"));
        assert!(shortcuts.undo(), "resetting a binding should remain undoable");
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Ctrl+K"));
    }

    #[test]
    fn reset_command_clears_bindings_when_the_declared_default_is_unbound() {
        let mut shortcuts = Shortcuts::new();
        shortcuts.register_external(vec![CommandInfo::new("timeline.fastScroll", "Fast Scroll", &["Timeline"], None)]);
        shortcuts.set("timeline.fastScroll", "Ctrl+K", None, false, true).expect("assign a keyboard shortcut");

        shortcuts.reset_command_to_default("timeline.fastScroll").expect("restore the unbound default");
        assert_eq!(shortcuts.primary("timeline.fastScroll"), None);
    }

    #[test]
    fn controls_can_assign_double_and_triple_click_gestures() {
        let mut shortcuts = Shortcuts::new();
        shortcuts.register_external(vec![CommandInfo::new("timeline.sliderCenter", "Center on Playhead", &["Timeline"], Some("Double Click"))]);
        shortcuts.set_gesture("timeline.sliderCenter", "Double Click").expect("keep the double-click gesture");
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Double Click"));
        shortcuts.set_gesture("timeline.sliderCenter", "Triple Click").expect("assign the triple-click gesture");
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Triple Click"));
        assert!(shortcuts.undo());
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Double Click"));
    }

    #[test]
    fn saved_gesture_assignments_survive_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let info = || {
            vec![
                CommandInfo::new("timeline.sliderCenter", "Center on Playhead", &["Timeline"], Some("Double Click")),
                CommandInfo::new("timeline.fastScroll", "Fast Scroll", &["Timeline"], None),
            ]
        };
        let mut shortcuts = Shortcuts::new();
        shortcuts.register_external(info());
        shortcuts.set_dir(dir.path());
        shortcuts.set_gesture("timeline.sliderCenter", "Triple Click").expect("assign the triple-click gesture");
        shortcuts.set("timeline.fastScroll", "Ctrl+Shift+K", None, false, true).expect("assign a keyboard chord");
        let chord = shortcuts.primary("timeline.fastScroll");

        let mut reloaded = Shortcuts::new();
        reloaded.register_external(info());
        reloaded.set_dir(dir.path());
        assert_eq!(reloaded.primary("timeline.sliderCenter").as_deref(), Some("Triple Click"), "the saved gesture is not discarded on load");
        assert_eq!(reloaded.primary("timeline.fastScroll"), chord, "a saved keyboard chord still loads beside the gesture");
    }

    #[test]
    fn controls_gesture_assignment_rejects_unrecognized_input() {
        let mut shortcuts = Shortcuts::new();
        shortcuts.register_external(vec![
            CommandInfo::new("timeline.sliderCenter", "Center on Playhead", &["Timeline"], Some("Double Click")),
            CommandInfo::new("timeline.fastScroll", "Fast Scroll", &["Timeline"], None),
        ]);
        assert!(shortcuts.set_gesture("timeline.sliderCenter", "Ctrl + Ctrl").is_err());
        assert!(shortcuts.set_gesture("timeline.sliderCenter", &"x".repeat(128)).is_err());
        shortcuts.set_gesture("timeline.sliderCenter", "Ctrl + Shift + Alt").expect("a modifiers-only shortcut can be saved");
        assert_eq!(shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Ctrl + Shift + Alt"));
        shortcuts.set_gesture("timeline.fastScroll", "Double Click").expect("a command without a default gesture can accept one");
        shortcuts.set_gesture("timeline.fastScroll", "Triple Click").expect("triple-click is available for Fast Scroll too");
        assert_eq!(shortcuts.primary("timeline.fastScroll").as_deref(), Some("Triple Click"));
    }
}
