//! FilmCraft's panels and workspaces. craft-ui's docking owns the frame tree, the tab strips,
//! floating windows and gestures (`dock_ui.rs` draws it); this module names the
//! panels and builds the built-in workspaces.

use egui::{Rect, pos2, vec2};
use serde::{Deserialize, Serialize};

use craft::behavior::dock::SplitSize;
use craft::behavior::dock::{Action, Floating, NamedWorkspace, Node, WorkspaceDeletes, WorkspaceEdits, WorkspaceOrder, WorkspaceSet};
use craft::behavior::flow::Axis;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PanelKind {
    Project,
    MediaBrowser,
    Libraries,
    Info,
    Effects,
    Markers,
    History,
    Source,
    EffectControls,
    AudioClipMixer,
    Metadata,
    Program,
    Timeline,
    Tools,
    AudioMeters,
    AudioTrackMixer,
    LumetriColor,
    LumetriScopes,
    EssentialGraphics,
    EssentialSound,
    TextToSpeech,
    Properties,
    Text,
    Script,
    Events,
    Progress,
    ReferenceMonitor,
    Timecode,
    ProjectNotes,
    /// An extra bin panel opened from the Project panel, numbered by the panel's own counter; it
    /// is not in `ALL`.
    Bin(u32),
}

impl PanelKind {
    pub const ALL: [PanelKind; 29] = [
        PanelKind::Project,
        PanelKind::MediaBrowser,
        PanelKind::Libraries,
        PanelKind::Info,
        PanelKind::Effects,
        PanelKind::Markers,
        PanelKind::History,
        PanelKind::Source,
        PanelKind::EffectControls,
        PanelKind::AudioClipMixer,
        PanelKind::Metadata,
        PanelKind::Program,
        PanelKind::Timeline,
        PanelKind::Tools,
        PanelKind::AudioMeters,
        PanelKind::AudioTrackMixer,
        PanelKind::LumetriColor,
        PanelKind::LumetriScopes,
        PanelKind::EssentialGraphics,
        PanelKind::EssentialSound,
        PanelKind::TextToSpeech,
        PanelKind::Properties,
        PanelKind::Text,
        PanelKind::Script,
        PanelKind::Events,
        PanelKind::Progress,
        PanelKind::ReferenceMonitor,
        PanelKind::Timecode,
        PanelKind::ProjectNotes,
    ];
    pub fn title(self) -> &'static str {
        display_name(self.context_name())
    }
    /// Panel name used in saved shortcut contexts and control responses.
    pub fn context_name(self) -> &'static str {
        match self {
            PanelKind::Project => "Project",
            PanelKind::MediaBrowser => "Media Browser",
            PanelKind::Libraries => "Libraries",
            PanelKind::Info => "Info",
            PanelKind::Effects => "Effects",
            PanelKind::Markers => "Markers",
            PanelKind::History => "History",
            PanelKind::Source => "Source",
            PanelKind::EffectControls => "Effect Controls",
            PanelKind::AudioClipMixer => "Audio Clip Mixer",
            PanelKind::Metadata => "Metadata",
            PanelKind::Program => "Program",
            PanelKind::Timeline => "Timeline",
            PanelKind::Tools => "Tools",
            PanelKind::AudioMeters => "Audio Meters",
            PanelKind::AudioTrackMixer => "Audio Track Mixer",
            PanelKind::LumetriColor => "Color Grading",
            PanelKind::LumetriScopes => "Video Scopes",
            PanelKind::EssentialGraphics => "Essential Graphics",
            PanelKind::EssentialSound => "Essential Sound",
            PanelKind::TextToSpeech => "Text to Speech",
            PanelKind::Properties => "Properties",
            PanelKind::Text => "Text",
            PanelKind::Script => "Script",
            PanelKind::Events => "Events",
            PanelKind::Progress => "Progress",
            PanelKind::ReferenceMonitor => "Reference Monitor",
            PanelKind::Timecode => "Timecode",
            PanelKind::ProjectNotes => "Project Notes",
            PanelKind::Bin(_) => "Bin",
        }
    }
    pub fn id(self) -> String {
        match self {
            PanelKind::Bin(n) => format!("bin.{n}"),
            _ => format!("{self:?}"),
        }
    }
    pub fn from_name(s: &str) -> Option<PanelKind> {
        if let Some(n) = s.strip_prefix("bin.").and_then(|n| n.parse().ok()) {
            return Some(PanelKind::Bin(n));
        }
        let n = s.to_ascii_lowercase().replace([' ', '_', '-'], "");
        if n == "colorgrade" || n == "lumetricolor" {
            return Some(PanelKind::LumetriColor);
        }
        if n == "videoscopes" || n == "lumetriscopes" {
            return Some(PanelKind::LumetriScopes);
        }
        Self::ALL.iter().copied().find(|p| format!("{p:?}").to_ascii_lowercase() == n || p.title().to_ascii_lowercase().replace(' ', "") == n)
    }
    /// Window-menu shortcut (Premiere: Shift+1..9).
    pub fn window_shortcut(self) -> Option<&'static str> {
        match self {
            PanelKind::Project => Some("Shift+1"),
            PanelKind::Source => Some("Shift+2"),
            PanelKind::Timeline => Some("Shift+3"),
            PanelKind::Program => Some("Shift+4"),
            PanelKind::EffectControls => Some("Shift+5"),
            PanelKind::AudioClipMixer => Some("Shift+9"),
            PanelKind::Effects => Some("Shift+7"),
            PanelKind::MediaBrowser => Some("Shift+8"),
            PanelKind::AudioTrackMixer => Some("Shift+6"),
            _ => None,
        }
    }
}

/// A FilmCraft panel arrangement: craft-ui's frame tree and floating windows.
pub type Layout = craft::behavior::dock::Layout<PanelKind>;
/// What a saved workspace stores: its layout, closed panels and lock.
pub type Workspace = craft::behavior::dock::Workspace<PanelKind>;

/// The rect saved as `[x, y, width, height]`.
pub fn rect_of([x, y, width, height]: [f32; 4]) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(width, height))
}

/// `rect` as `[x, y, width, height]`, the form FilmCraft's own files keep.
pub fn array_of(rect: Rect) -> [f32; 4] {
    [rect.min.x, rect.min.y, rect.width(), rect.height()]
}

fn tabs(p: &[PanelKind], active: usize) -> Node<PanelKind> {
    Node::tabs(p.to_vec(), active)
}
fn hsplit(size: SplitSize, a: Node<PanelKind>, b: Node<PanelKind>) -> Node<PanelKind> {
    Node::split(Axis::X, size, a, b)
}
fn vsplit(size: SplitSize, a: Node<PanelKind>, b: Node<PanelKind>) -> Node<PanelKind> {
    Node::split(Axis::Y, size, a, b)
}

/// Display label for a panel or shortcut context.
pub fn display_name(name: &str) -> &str {
    filmcraft_engine::shortcuts::panel_label(name)
}

pub const WORKSPACES: [&str; 11] =
    ["Editing", "Assembly", "Color", "Effects", "Audio", "Captions and Graphics", "Lined Script", "Vertical", "Learning", "Review", "All Panels"];

/// The user's workspaces file, beside `preferences.json` in the data directory.
pub const WORKSPACES_FILE: &str = "workspaces.json";

/// Where a bin panel first floats, as `[x, y, width, height]`: the one rule for its window.
pub const BIN_WINDOW: [f32; 4] = [120.0, 120.0, 520.0, 360.0];

/// The size a bin panel floats at ([`BIN_WINDOW`]'s).
pub fn bin_float_size() -> egui::Vec2 {
    egui::vec2(BIN_WINDOW[2], BIN_WINDOW[3])
}

/// Window ▸ Workspaces: the user's own workspaces and saved changes to the built-in ones, and the
/// workspace in use (reopened at launch).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspacePrefs {
    pub saved: Vec<SavedWorkspace>,
    pub current: String,
    /// The layout in use when the app last closed (`name` is the workspace it belongs to): panel
    /// changes made without Save Changes to this Workspace come back at the next launch, as in
    /// Premiere (#2421). Reset to Saved Layout still returns to the saved layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<SavedWorkspace>,
    /// Written once the built-in Lined Script workspace exists. A file without it predates the
    /// built-in, so a saved `Lined Script` in it is the user's own workspace, not changes to the
    /// built-in. A missing field reads as false; new preferences start true.
    #[serde(default)]
    pub lined_script_builtin: bool,
    /// Written once the built-in workspaces fit the Tools panel to its tools. A file without it
    /// predates that, so a Tools panel in it at the old built-in width was never resized, and
    /// takes the new one. A missing field reads as false; new preferences start true.
    #[serde(default)]
    pub tools_width_fitted: bool,
}

impl Default for WorkspacePrefs {
    fn default() -> Self {
        Self { saved: Vec::new(), current: String::new(), last: None, lined_script_builtin: true, tools_width_fitted: true }
    }
}

/// The user's own workspace saved as `Lined Script` before the built-in took that name.
pub const RENAMED_CUSTOM_LINED_SCRIPT: &str = "Lined Script (custom)";

/// A named workspace. Each representation stays as JSON so one unreadable entry does not
/// lose the rest of the preferences. `workspace` is readable by the previous release, with
/// the complete new layout in a nested `filmcraftV4` field the previous preferences writer
/// carries through untouched entries. Older releases still read `layout` and `floating`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedWorkspace {
    pub name: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub workspace: serde_json::Value,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub layout: serde_json::Value,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub floating: serde_json::Value,
}

impl SavedWorkspace {
    pub fn new(name: &str, layout: &Layout) -> Result<Self, String> {
        let current = Workspace::new(layout.clone());
        current.validate().map_err(|e| e.to_string())?;
        let full = serde_json::to_value(&current).map_err(|e| e.to_string())?;
        let workspace = workspace_compat::write(layout, full);
        let (layout, floating) = legacy::write(layout).unwrap_or_default();
        Ok(SavedWorkspace { name: name.to_string(), workspace, layout, floating })
    }
}

impl WorkspacePrefs {
    const MAX_BYTES: u64 = 4 * 1024 * 1024;

    /// The saved file as a `WorkspaceSet` over `builtin` that keeps edits only until saved and lists its workspaces
    /// by name, as production's Window ▸ Workspaces and Edit Workspaces did: saved
    /// entries named like a built-in become its `overrides`, and `last` becomes the current
    /// workspace's edit. An entry that does not read back is left out.
    pub fn into_set(self, builtin: &[NamedWorkspace<PanelKind>]) -> WorkspaceSet<PanelKind> {
        let mut set = WorkspaceSet::new(builtin.to_vec()).edits(WorkspaceEdits::UntilSaved).order(WorkspaceOrder::ByName).deletes(WorkspaceDeletes::Current);
        let read = |entry: &SavedWorkspace| read_saved(entry).map(|workspace| if self.tools_width_fitted { workspace } else { fit_tools(workspace) });
        for entry in &self.saved {
            let Some(workspace) = read(entry) else { continue };
            if let Some(own) = set.builtin.iter().find(|w| w.name == entry.name) {
                let id = own.id.clone();
                set.overrides.insert(id, workspace);
            } else if !set.saved.iter().any(|w| w.name == entry.name) {
                let id = free_id(&set, &entry.name);
                set.saved.push(NamedWorkspace::new(id, entry.name.clone(), workspace));
            }
        }
        if let Some(id) = saved_name_id(&set, &self.current) {
            set.current = id;
        } else if !self.current.is_empty() {
            // a name that is no workspace stays as written, so closing does not erase it
            set.current = self.current.clone();
        }
        if let Some(last) = &self.last
            && let Some(workspace) = read(last)
            && let Some(id) = saved_name_id(&set, &last.name)
            && id == set.current
        {
            set.edited.insert(id, workspace);
        }
        set
    }

    /// The set as the saved file: saved workspaces, then the built-ins' overrides, the current
    /// workspace's name and its edit as `last`. `Bin(_)` panels are not saved.
    pub fn from_set(set: &WorkspaceSet<PanelKind>) -> WorkspacePrefs {
        let entry = |name: &str, workspace: &Workspace| SavedWorkspace::new(name, &without_bins(workspace.layout())).ok();
        let mut saved: Vec<SavedWorkspace> = set.saved.iter().filter_map(|w| entry(&w.name, &w.layout)).collect();
        saved.extend(set.builtin.iter().filter_map(|b| set.overrides.get(&b.id).and_then(|w| entry(&b.name, w))));
        let current = set.current();
        let last = current.and_then(|c| set.edited.get(&c.id).and_then(|w| entry(&c.name, w)));
        // the set holds the built-in Lined Script, so a saved one is changes to it
        WorkspacePrefs {
            saved,
            current: current.map_or_else(|| set.current.clone(), |c| c.name.clone()),
            last,
            lined_script_builtin: true,
            tools_width_fitted: true,
        }
    }

    /// Carries the entries of `on_disk` (the file as it is before this one replaces it) that this version cannot
    /// read and that no entry of `self` replaces: a workspace a newer version saved stays in the file, as the live
    /// set never held it to write back.
    pub fn keep_unreadable(&mut self, on_disk: &WorkspacePrefs) {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        let kept: Vec<SavedWorkspace> =
            on_disk.saved.iter().filter(|entry| read_saved(entry).is_none() && !self.saved.iter().any(|own| same(&own.name, &entry.name))).cloned().collect();
        self.saved.extend(kept);
    }

    pub fn load(path: &std::path::Path) -> Self {
        use std::io::Read as _;
        // Preferences are untrusted; bound reading before JSON can allocate from it.
        let Some(bytes) = std::fs::File::open(path).ok().and_then(|file| {
            let mut bytes = Vec::new();
            file.take(Self::MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() as u64 <= Self::MAX_BYTES).then_some(bytes)
        }) else {
            return Self::default();
        };
        let mut prefs: Self = serde_json::from_slice(&bytes).unwrap_or_default();
        prefs.keep_custom_lined_script();
        // Before #5364 the built-in Lined Script workspace was named `Script`. A file still on it
        // opens the restored built-in. A saved `Script` is the user's own workspace and stays theirs.
        if prefs.current == "Script" && !prefs.saved.iter().any(|entry| entry.name == "Script") {
            prefs.current = "Lined Script".into();
            if let Some(last) = prefs.last.as_mut().filter(|last| last.name == "Script") {
                last.name = prefs.current.clone();
            }
        }
        prefs
    }
    /// A file from before the built-in Lined Script may hold the user's own workspace whose menu
    /// command is the built-in's (`window.workspace.linedscript`): "Lined Script", or any name
    /// with the same slug. Keep its layout under a distinct name whose command is free, and keep
    /// it current if it was. Preferences already marked are left alone.
    fn keep_custom_lined_script(&mut self) {
        if self.lined_script_builtin {
            return;
        }
        self.lined_script_builtin = true;
        let builtin = slug("Lined Script");
        if !self.saved.iter().any(|entry| slug(&entry.name) == builtin) {
            return;
        }
        let taken = |saved: &[SavedWorkspace], name: &str| saved.iter().any(|entry| slug(&entry.name) == slug(name));
        let mut name = RENAMED_CUSTOM_LINED_SCRIPT.to_string();
        let mut n = 2;
        while taken(&self.saved, &name) {
            name = format!("{RENAMED_CUSTOM_LINED_SCRIPT} {n}");
            n += 1;
        }
        for entry in self.saved.iter_mut().filter(|entry| slug(&entry.name) == builtin) {
            entry.name = name.clone();
        }
        if slug(&self.current) == builtin {
            self.current = name.clone();
        }
        if let Some(last) = self.last.as_mut().filter(|last| slug(&last.name) == builtin) {
            last.name = name;
        }
    }
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        // Compatibility copies make the file bigger. Do not replace a readable file
        // with one we would reject at the next launch.
        if bytes.len() as u64 > Self::MAX_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "workspace preferences exceed the size limit"));
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, path)
    }
}

/// A workspace's command-id key: `Captions and Graphics` → `captionsandgraphics`.
pub fn slug(name: &str) -> String {
    name.to_ascii_lowercase().replace(' ', "")
}

pub fn is_builtin(name: &str) -> bool {
    WORKSPACES.contains(&name)
}

/// The id the workspace set gives a workspace named `name`: lower-case alphanumeric words joined
/// by dashes, as `WorkspaceSet::save` does.
fn id_slug(name: &str) -> String {
    let words: Vec<String> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    if words.is_empty() { name.to_string() } else { words.join("-") }
}

/// An id no workspace of `set` has, for a workspace named `name`.
fn free_id(set: &WorkspaceSet<PanelKind>, name: &str) -> String {
    let base = id_slug(name);
    let taken = |id: &str| set.find(id).is_some();
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap_or_default()
}

/// The built-in workspaces as the set's built-ins, in [`WORKSPACES`] order, each titled in the interface language.
/// The English name stays the workspace's name: saved files and lookups (`app.ui.workspace`, [`names`]) use it.
pub fn builtin_set() -> Vec<NamedWorkspace<PanelKind>> {
    WORKSPACES.iter().map(|name| NamedWorkspace::new(id_slug(name), *name, Workspace::new(workspace(name))).titled(crate::i18n::t(name))).collect()
}

/// Titles the built-ins of `set` in the interface language, after it changes; a user's workspace keeps its name.
pub fn retitle(set: &mut WorkspaceSet<PanelKind>) {
    for builtin in &mut set.builtin {
        let title = crate::i18n::t(&builtin.name).to_owned();
        builtin.set_title(title);
    }
}

/// `layout` without its `Bin(_)` panels, which are never saved.
fn without_bins(layout: &Layout) -> Layout {
    let mut layout = layout.clone();
    let bins: Vec<PanelKind> = layout.panels().into_iter().copied().filter(|p| matches!(p, PanelKind::Bin(_))).collect();
    for bin in bins {
        let _ = layout.apply(Action::close(bin));
    }
    layout
}

/// Every workspace, built-in and the user's own, in one alphabetical list (Premiere's Window ▸
/// Workspaces).
pub fn names(set: &WorkspaceSet<PanelKind>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for w in set.builtin.iter().chain(&set.saved) {
        if !v.contains(&w.name) {
            v.push(w.name.clone());
        }
    }
    v.sort_by_key(|n| n.to_lowercase());
    v
}

/// The id of the workspace called `query` (its id, or its name in any case with spaces optional).
pub fn workspace_id(set: &WorkspaceSet<PanelKind>, query: &str) -> Option<String> {
    set.builtin.iter().chain(&set.saved).find(|w| w.id == query || slug(&w.name) == slug(query)).map(|w| w.id.clone())
}

/// The id of the workspace a saved file names `name` (its `current` and `last.name`): the workspace of
/// that very name first, then one whose name matches it in any case with spaces optional. A saved name is
/// never an id, so a workspace named like another's id (`captions-and-graphics`) stays itself.
fn saved_name_id(set: &WorkspaceSet<PanelKind>, name: &str) -> Option<String> {
    let all = || set.builtin.iter().chain(&set.saved);
    all().find(|w| w.name == name).or_else(|| all().find(|w| slug(&w.name) == slug(name))).map(|w| w.id.clone())
}

/// The name of the workspace called `query` (see [`workspace_id`]).
pub fn find(set: &WorkspaceSet<PanelKind>, query: &str) -> Option<String> {
    workspace_id(set, query).and_then(|id| set.find(&id)).map(|w| w.name.clone())
}

/// A workspace as saved: the user's saved version, else the built-in default. An entry that
/// does not read or validate falls back to the default and stays in the file untouched.
pub fn saved_workspace(prefs: &WorkspacePrefs, name: &str) -> Workspace {
    prefs.saved.iter().find(|saved| saved.name == name).and_then(read_saved).unwrap_or_else(|| Workspace::new(workspace(name)))
}

/// A saved entry's workspace, or `None` when it does not read back or validate (an entry a newer
/// version wrote, or a damaged file): the caller falls back.
pub fn read_saved(saved: &SavedWorkspace) -> Option<Workspace> {
    let workspace = if saved.workspace.is_null() {
        Workspace::new(legacy::layout(&saved.layout, &saved.floating)?)
    } else if let Some(full) = saved.workspace.get("filmcraftV4") {
        serde_json::from_value::<Workspace>(full.clone()).ok()?
    } else {
        workspace_compat::read(saved.workspace.clone())?
    };
    workspace.validate().ok()?;
    Some(workspace)
}

/// `workspace` with each Tools panel still at the old built-in width at the present one. A Tools
/// panel the user resized, grouped with other panels, or docked above another, where the size is
/// its height, keeps its size.
fn fit_tools(workspace: Workspace) -> Workspace {
    fn fit(node: &mut Node<PanelKind>) {
        let Node::Split { axis, size, first, second, .. } = node else { return };
        let tools_first = matches!(&**first, Node::Tabs { panels, .. } if panels.as_slice() == [PanelKind::Tools]);
        if *axis == Axis::X && *size == SplitSize::FixedFirst(OLD_TOOLS_WIDTH) && tools_first {
            *size = SplitSize::FixedFirst(TOOLS_WIDTH);
        }
        fit(first);
        fit(second);
    }
    let mut layout = workspace.layout().clone();
    if let Some(root) = layout.root.as_mut() {
        fit(root);
    }
    Workspace::from_parts(layout, workspace.hidden().to_vec(), workspace.floated().to_vec())
}

/// The saved layout of a workspace (see [`saved_workspace`]).
pub fn saved_docking(prefs: &WorkspacePrefs, name: &str) -> Layout {
    saved_workspace(prefs, name).layout().clone()
}

/// Wire differences with the craft-ui v2 workspace used by the previous desktop app.
mod workspace_compat {
    use super::{Layout, Workspace, array_of};
    use serde::Deserialize;
    use serde_json::{Value, json};

    /// Make the old root readable: old splits use the original axis names, and the old dock expects
    /// a concrete width. The old and new tab/stack fields agree.
    fn old_root(node: &mut Value) {
        if let Some(split) = node.get_mut("Split") {
            if let Some(axis) = split.get_mut("axis") {
                match axis.as_str() {
                    Some("X") => *axis = json!("Horizontal"),
                    Some("Y") => *axis = json!("Vertical"),
                    _ => {}
                }
            }
            old_root(&mut split["first"]);
            old_root(&mut split["second"]);
        } else if let Some(columns) = node.get_mut("Dock").and_then(|dock| dock.get_mut("columns")).and_then(Value::as_array_mut) {
            for column in columns {
                if column["width"].is_null() {
                    // craft-ui 33be3562 DEFAULT_COLUMN_WIDTH, used for a new dock.
                    column["width"] = json!(240.0);
                }
            }
        }
    }

    pub(super) fn write(layout: &Layout, current: Value) -> Value {
        let mut root = current["layout"]["root"].clone();
        old_root(&mut root);
        let floating: Vec<_> = layout
            .floating
            .iter()
            .map(|window| {
                // The previous reader already accepts groups and reconstructs its own vertical
                // tree. It has no floating column rail, per-group minimized state or edge hint.
                let mut old = json!({"id": window.id, "groups": window.groups(), "rect": array_of(window.rect),
                "minimized": window.column.iconic});
                if let Some(p) = window.native.as_ref() {
                    if let Some([x, y]) = p.position() {
                        let [w, h] = p.normal.size;
                        old["native"] = json!([x, y, w, h]);
                    }
                    // The new monitor key has its dimensions and name but no desktop origin.
                    // Give the previous reader the size fallback, not a fabricated monitor rect.
                    if let Some(monitor) = p.monitor.as_ref() {
                        old["monitor_size"] = json!(monitor.size_px.map(|v| v as f32 / p.scale));
                    }
                }
                old
            })
            .collect();
        json!({"version": 2, "layout": {"root": root, "floating": floating}, "hidden": [], "filmcraftV4": current})
    }

    #[derive(Deserialize)]
    struct OldMonitor {
        name: Option<String>,
        rect: [f32; 4],
        scale: f32,
    }

    /// Carry over the logical content size, and use the old location as a desktop placement
    /// hint where a saved monitor tells us its scale. Old files do not store a native frame
    /// offset or a scale when only `monitor_size` was available.
    fn old_native(window: &Value) -> Option<Value> {
        let [x, y, w, h]: [f32; 4] = serde_json::from_value(window.get("native")?.clone()).ok()?;
        if ![x, y, w, h].iter().all(|v| v.is_finite()) || !(w > 0.0 && h > 0.0) {
            return None;
        }
        let monitor: Option<OldMonitor> = serde_json::from_value(window["monitor"].clone()).ok();
        let monitor = monitor.filter(|m| m.scale.is_finite() && m.scale > 0.0 && m.scale <= 16.0);
        let position = monitor.as_ref().and_then(|m| {
            // Bound before conversion, including hostile values near the signed pixel limit.
            let [px, py] = [x, y].map(|v| f64::from(v) * f64::from(m.scale));
            let fits = |v: f64| (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&v);
            (fits(px) && fits(py)).then(|| [px.round() as i32, py.round() as i32])
        });
        let key = monitor.as_ref().and_then(|m| {
            let [_, _, width, height] = m.rect;
            let size = [width, height].map(|v| f64::from(v) * f64::from(m.scale));
            let name = m.name.as_ref()?;
            size.iter().all(|v| (1.0..=f64::from(u32::MAX)).contains(v)).then(|| json!({"name": name, "size_px": size.map(|v| v.round() as u32)}))
        });
        Some(json!({"normal": {"pos": position.map_or([0.0, 0.0], |_| [x, y]), "size": [w, h]},
            "position_px": position, "scale": monitor.as_ref().map_or(1.0, |m| m.scale), "monitor": key}))
    }

    // A fixed vertical split between two tab groups has a directly representable
    // preferred height on its fixed child. Ratios (and nested split subtrees) have
    // no equivalent to the old divider proportions in next's one-column model.
    fn fixed_groups(root: &Value, minimized: bool) -> Option<Value> {
        let split = root.get("Split")?;
        if !matches!(split["axis"].as_str(), Some("Vertical" | "vertical")) {
            return None;
        }
        let first = split["size"].get("FixedFirst");
        let second = split["size"].get("FixedSecond");
        if first.is_none() && second.is_none() {
            return None;
        }
        let group = |child: &str, height: Option<&Value>| {
            let tab = split[child].get("Tabs")?;
            Some(json!({"panels": tab["panels"], "active": tab["active"], "height": height, "minimized": minimized}))
        };
        Some(json!([group("first", first)?, group("second", second)?]))
    }

    pub(super) fn read(mut old: Value) -> Option<Workspace> {
        if let Some(windows) = old.get_mut("layout").and_then(|layout| layout.get_mut("floating")).and_then(Value::as_array_mut) {
            for window in windows {
                if window["groups"].is_null()
                    && window["panels"].is_null()
                    && let Some(groups) = fixed_groups(&window["root"], window["minimized"].as_bool().unwrap_or_default())
                    && let Some(window) = window.as_object_mut()
                {
                    window.remove("root");
                    window.insert("groups".into(), groups);
                }
                if let Some(native) = old_native(window) {
                    // A side-by-side tree opens as several windows. Let the runtime place
                    // those from their individual layout rects rather than overlapping them
                    // all at an identical native position.
                    if !matches!(window["root"]["Split"]["axis"].as_str(), Some("Horizontal" | "horizontal" | "X")) {
                        window["native"] = native;
                    }
                }
            }
        }
        serde_json::from_value(old).ok()
    }
}

/// The frame tree and floating groups FilmCraft wrote before its workspaces were craft-ui
/// [`Workspace`]s.
mod legacy {
    use super::{Axis, Floating, Layout, Node, PanelKind, SplitSize, array_of, rect_of};
    use serde::{Deserialize, Serialize};

    const MAX_DEPTH: usize = 32;

    #[derive(Deserialize, Serialize)]
    enum Tree {
        /// `vertical`: children stacked top/bottom; else side by side.
        Split {
            vertical: bool,
            size: Size,
            a: Box<Tree>,
            b: Box<Tree>,
        },
        Tabs {
            panels: Vec<PanelKind>,
            active: usize,
        },
    }

    #[derive(Deserialize, Serialize)]
    enum Size {
        Ratio(f32),
        FixedA(f32),
        FixedB(f32),
    }

    #[derive(Deserialize, Serialize)]
    struct Group {
        panels: Vec<PanelKind>,
        active: usize,
        rect: [f32; 4],
    }

    fn node(tree: Tree, depth: usize) -> Option<Node<PanelKind>> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match tree {
            Tree::Tabs { panels, active } => Node::tabs(panels, active),
            Tree::Split { vertical, size, a, b } => Node::split(
                if vertical { Axis::Y } else { Axis::X },
                match size {
                    Size::Ratio(value) => SplitSize::Ratio(value),
                    Size::FixedA(value) => SplitSize::FixedFirst(value),
                    Size::FixedB(value) => SplitSize::FixedSecond(value),
                },
                node(*a, depth + 1)?,
                node(*b, depth + 1)?,
            ),
        })
    }

    fn tree(node: &Node<PanelKind>, depth: usize) -> Option<Tree> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match node {
            Node::Tabs { panels, active, .. } => Tree::Tabs { panels: panels.clone(), active: *active },
            Node::Split { axis, size, first, second, .. } => Tree::Split {
                vertical: *axis == Axis::Y,
                size: match *size {
                    SplitSize::Ratio(value) => Size::Ratio(value),
                    SplitSize::FixedFirst(value) => Size::FixedA(value),
                    SplitSize::FixedSecond(value) => Size::FixedB(value),
                    _ => return None,
                },
                a: Box::new(tree(first, depth + 1)?),
                b: Box::new(tree(second, depth + 1)?),
            },
            _ => return None,
        })
    }

    /// `layout` as the `layout` and `floating` fields earlier versions read; `None` when a
    /// floating window holds more than one tab group, which they can't represent.
    pub(super) fn write(layout: &Layout) -> Option<(serde_json::Value, serde_json::Value)> {
        let root = match &layout.root {
            Some(root) => tree(root, 0)?,
            None => Tree::Tabs { panels: Vec::new(), active: 0 },
        };
        let floating = layout
            .floating
            .iter()
            .map(|window| match window.groups() {
                [group] => Some(Group { panels: group.panels.clone(), active: group.active, rect: array_of(window.rect) }),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let floating = if floating.is_empty() { serde_json::Value::Null } else { serde_json::to_value(floating).ok()? };
        Some((serde_json::to_value(root).ok()?, floating))
    }

    pub(super) fn layout(root: &serde_json::Value, floating: &serde_json::Value) -> Option<Layout> {
        let tree: Tree = serde_json::from_value(root.clone()).ok()?;
        let floating: Vec<Group> = if floating.is_null() { vec![] } else { serde_json::from_value(floating.clone()).ok()? };
        let mut root = match node(tree, 0)? {
            Node::Tabs { panels, .. } if panels.is_empty() => None,
            root => Some(root),
        };
        if floating.is_empty()
            && let Some(root) = root.as_mut()
        {
            migrate_effects(root);
        }
        let mut layout = Layout::new(root, Vec::new());
        for group in floating {
            let id = layout.fresh_window_id();
            layout.floating.push(Floating::single(id, group.panels, group.active, rect_of(group.rect)));
        }
        Some(layout)
    }

    /// Effects workspaces saved by early versions held the Effect Controls panel twice: selected
    /// beside Source, and an inactive duplicate beside Essential Graphics. Remove only that known
    /// duplicate shape; other malformed saved layouts still fail validation.
    fn migrate_effects(root: &mut Node<PanelKind>) {
        fn count(node: &Node<PanelKind>) -> usize {
            match node {
                Node::Tabs { panels, .. } => panels.iter().filter(|panel| **panel == PanelKind::EffectControls).count(),
                Node::Split { first, second, .. } => count(first) + count(second),
                _ => 0,
            }
        }
        fn selected_source(node: &Node<PanelKind>) -> bool {
            match node {
                Node::Tabs { panels, active, .. } => {
                    panels.contains(&PanelKind::Source)
                        && panels.contains(&PanelKind::AudioClipMixer)
                        && panels.get(*active) == Some(&PanelKind::EffectControls)
                }
                Node::Split { first, second, .. } => selected_source(first) || selected_source(second),
                _ => false,
            }
        }
        fn remove_inactive(node: &mut Node<PanelKind>) {
            match node {
                Node::Tabs { panels, active, .. } if panels.as_slice() == [PanelKind::EffectControls, PanelKind::EssentialGraphics] && *active == 1 => {
                    panels.remove(0);
                    *active = 0;
                }
                Node::Split { first, second, .. } => {
                    remove_inactive(first);
                    remove_inactive(second);
                }
                _ => {}
            }
        }
        if count(root) == 2 && selected_source(root) {
            remove_inactive(root);
        }
    }
}

/// The width of the Tools panel in the built-in workspaces, in points: one column of tools, with the rail's padding
/// on both sides.
const TOOLS_WIDTH: f32 = 40.0;
/// What [`TOOLS_WIDTH`] was before the panel was fitted to its tools.
const OLD_TOOLS_WIDTH: f32 = 64.0;
/// The width of the Audio Meters in the built-in workspaces, in points.
const METERS_WIDTH: f32 = 116.0;

/// The default layout of a named workspace.
pub fn workspace(name: &str) -> Layout {
    Layout::new(Some(workspace_root(name)), Vec::new())
}

fn workspace_root(name: &str) -> Node<PanelKind> {
    use PanelKind::*;
    use SplitSize::Ratio;
    // Tools | Timeline | Audio Meters. Tools and the meters keep their widths as the window
    // resizes; the Timeline takes the rest.
    let bottom_editing = || {
        hsplit(
            SplitSize::FixedFirst(TOOLS_WIDTH),
            tabs(&[Tools], 0),
            hsplit(SplitSize::FixedSecond(METERS_WIDTH), tabs(&[Timeline], 0), tabs(&[AudioMeters], 0)),
        )
    };
    match name {
        "Assembly" => vsplit(
            Ratio(0.52),
            hsplit(
                Ratio(0.46),
                tabs(&[Project, MediaBrowser, Libraries, Info, Effects, Markers, History], 0),
                hsplit(Ratio(0.5), tabs(&[Source, EffectControls, AudioClipMixer, Metadata], 0), tabs(&[Program], 0)),
            ),
            bottom_editing(),
        ),
        "Color" => hsplit(
            Ratio(0.79),
            vsplit(
                Ratio(0.58),
                hsplit(Ratio(0.42), tabs(&[LumetriScopes, Source, EffectControls], 0), tabs(&[Program], 0)),
                hsplit(Ratio(0.3), tabs(&[Project, Info, Markers, History], 0), bottom_editing()),
            ),
            tabs(&[LumetriColor, Effects], 0),
        ),
        "Effects" => hsplit(
            Ratio(0.8),
            vsplit(
                Ratio(0.5),
                hsplit(Ratio(0.5), tabs(&[Source, EffectControls, AudioClipMixer], 1), tabs(&[Program], 0)),
                hsplit(Ratio(0.3), tabs(&[Project, MediaBrowser, Info, Markers, History], 0), bottom_editing()),
            ),
            vsplit(Ratio(0.5), tabs(&[Effects], 0), tabs(&[EssentialGraphics], 0)),
        ),
        "Audio" => hsplit(
            Ratio(0.8),
            vsplit(
                Ratio(0.5),
                hsplit(Ratio(0.5), tabs(&[AudioTrackMixer, Source, AudioClipMixer, EffectControls], 0), tabs(&[Program], 0)),
                hsplit(Ratio(0.3), tabs(&[Project, MediaBrowser, Effects, Markers, History], 0), bottom_editing()),
            ),
            tabs(&[EssentialSound, TextToSpeech], 0),
        ),
        "Captions and Graphics" => hsplit(
            Ratio(0.79),
            vsplit(
                Ratio(0.5),
                hsplit(Ratio(0.4), tabs(&[Text, Source, EffectControls], 0), tabs(&[Program], 0)),
                hsplit(Ratio(0.3), tabs(&[Project, MediaBrowser, Libraries], 0), bottom_editing()),
            ),
            tabs(&[EssentialGraphics, Properties], 0),
        ),
        // Lined Script: the script fills the upper left, the monitors and the project beside it, and the
        // timeline across the bottom
        "Lined Script" => vsplit(
            Ratio(0.76),
            hsplit(Ratio(0.67), tabs(&[Script], 0), vsplit(Ratio(0.58), tabs(&[Source, Program, Text], 0), tabs(&[Project, MediaBrowser], 0))),
            bottom_editing(),
        ),
        // Vertical (9:16 editing, #1822): the Program monitor runs the full height on the right, beside
        // the source and project panels and the timeline
        "Vertical" => hsplit(
            Ratio(0.78),
            vsplit(
                Ratio(0.5),
                hsplit(
                    Ratio(0.5),
                    tabs(&[Source, EffectControls, AudioClipMixer, Metadata], 0),
                    tabs(&[Project, MediaBrowser, Effects, Info, Markers, History], 0),
                ),
                bottom_editing(),
            ),
            tabs(&[Program], 0),
        ),
        "All Panels" => vsplit(
            Ratio(0.5),
            hsplit(
                Ratio(0.5),
                tabs(&[Source, EffectControls, AudioClipMixer, Metadata, LumetriScopes, Text], 0),
                hsplit(Ratio(0.6), tabs(&[Program], 0), tabs(&[LumetriColor, EssentialGraphics, EssentialSound, TextToSpeech, Properties, AudioTrackMixer], 0)),
            ),
            hsplit(Ratio(0.26), tabs(&[Project, MediaBrowser, Libraries, Info, Effects, Markers, History], 0), bottom_editing()),
        ),
        // Editing (default), Learning, Review — Premiere 26 factory layout:
        // top: Source group | Program | Properties; bottom: Project group | Tools | Timeline | Meters.
        _ => vsplit(
            Ratio(0.54),
            hsplit(
                Ratio(0.72),
                hsplit(Ratio(0.5), tabs(&[Source, EffectControls, AudioClipMixer, Metadata], 0), tabs(&[Program], 0)),
                tabs(&[Properties, EssentialGraphics, Text], 0),
            ),
            hsplit(Ratio(0.29), tabs(&[Project, MediaBrowser, Libraries, Info, Effects, Markers, History], 0), bottom_editing()),
        ),
    }
}

/// FilmCraft's queries and changes on a [`Layout`] beyond craft-ui's actions.
pub trait LayoutExt {
    /// Whether `panel` is the shown tab of its frame or floating window.
    fn is_visible(&self, panel: PanelKind) -> bool;
    /// Whether `panel` is in the frame tree, not a floating window.
    fn is_docked(&self, panel: PanelKind) -> bool;
    /// The shown panel of each frame in layout order, then of each floating window.
    fn visible_panels(&self) -> Vec<PanelKind>;
    /// Put the Timeline panel back where the workspaces keep it (left of the audio meters) after
    /// it was closed, so opening a sequence always has somewhere to show it.
    fn restore_timeline(&mut self);
    /// Add a panel as a tab next to `near` (else Project, Program or the first docked panel).
    fn open_near(&mut self, panel: PanelKind, near: PanelKind) -> Result<(), craft::behavior::dock::DockError>;
    /// Open a side panel outside the Program monitor's tab group when a suitable group exists.
    fn open_side_panel(&mut self, panel: PanelKind) -> Result<(), craft::behavior::dock::DockError>;
}

impl LayoutExt for Layout {
    fn is_visible(&self, panel: PanelKind) -> bool {
        self.panel_state(&panel) == craft::behavior::dock::PanelState::Front
    }

    fn is_docked(&self, panel: PanelKind) -> bool {
        Layout::new(self.root.clone(), Vec::new()).contains(&panel)
    }

    fn visible_panels(&self) -> Vec<PanelKind> {
        // Use the dock's front-panel rule for both docked and floating groups, including rails,
        // minimized groups and accordions, while retaining its layout traversal order.
        self.panels().into_iter().copied().filter(|&panel| self.is_visible(panel)).collect()
    }

    fn restore_timeline(&mut self) {
        if self.contains(&PanelKind::Timeline) {
            return;
        }
        fn beside_meters(n: &mut Node<PanelKind>) -> bool {
            match n {
                Node::Split { first, second, .. } => beside_meters(first) || beside_meters(second),
                Node::Tabs { panels, .. } if panels.as_slice() == [PanelKind::AudioMeters] => {
                    *n = hsplit(SplitSize::FixedSecond(METERS_WIDTH), tabs(&[PanelKind::Timeline], 0), tabs(&[PanelKind::AudioMeters], 0));
                    true
                }
                _ => false,
            }
        }
        if !self.root.as_mut().is_some_and(beside_meters) {
            let _ = self.open_near(PanelKind::Timeline, PanelKind::Project);
        }
    }

    fn open_near(&mut self, panel: PanelKind, near: PanelKind) -> Result<(), craft::behavior::dock::DockError> {
        let docked = Layout::new(self.root.clone(), Vec::new());
        let anchor = [near, PanelKind::Project, PanelKind::Program]
            .into_iter()
            .find(|candidate| docked.contains(candidate))
            .or_else(|| docked.panels().first().map(|first| **first));
        // The panel takes the last tab of its anchor's group, after the tabs already there, as production's dock opened
        // it (Text to Speech after Properties, Essential Graphics and Text): an anchored Open is a tab placed before none.
        self.apply(Action::open(panel, anchor)).map(|_| ())
    }

    fn open_side_panel(&mut self, panel: PanelKind) -> Result<(), craft::behavior::dock::DockError> {
        let program_place = self.place(&PanelKind::Program);
        let anchor = [
            PanelKind::Properties,
            PanelKind::EssentialSound,
            PanelKind::EssentialGraphics,
            PanelKind::LumetriColor,
            PanelKind::Project,
            PanelKind::Source,
            PanelKind::Effects,
            PanelKind::Timeline,
        ]
        .into_iter()
        .filter(|candidate| *candidate != panel && self.is_docked(*candidate))
        .find(|candidate| {
            let Some(place) = self.place(candidate) else { return false };
            if Some(&place) == program_place.as_ref() || self.opens_in_flyout(candidate) {
                return false;
            }
            self.group(&place).is_none_or(|group| !group.minimized)
        });

        if let Some(anchor) = anchor { self.open_near(panel, anchor) } else { self.open_at_edge(panel) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_workspace_gives_program_the_full_height() {
        // #1822: Program alone on the right of the root split, spanning the window's height
        let Some(Node::Split { axis: Axis::X, second, .. }) = workspace("Vertical").root else { panic!("a side-by-side root split") };
        assert!(matches!(*second, Node::Tabs { ref panels, .. } if panels == &[PanelKind::Program]), "{second:?}");
    }

    /// A panel opened beside one already docked takes the last tab of that panel's group, after the tabs already there,
    /// as production's dock opened it.
    #[test]
    fn a_panel_opened_near_another_takes_the_last_tab_of_its_group() {
        fn group_of(node: &Node<PanelKind>, panel: PanelKind) -> Option<Vec<PanelKind>> {
            match node {
                Node::Tabs { panels, .. } if panels.contains(&panel) => Some(panels.clone()),
                Node::Split { first, second, .. } => group_of(first, panel).or_else(|| group_of(second, panel)),
                _ => None,
            }
        }
        for w in WORKSPACES {
            let mut d = workspace(w);
            if !d.contains(&PanelKind::Properties) || d.contains(&PanelKind::TextToSpeech) {
                continue;
            }
            let before = d.root.as_ref().and_then(|root| group_of(root, PanelKind::Properties)).expect("Properties is docked");
            d.open_near(PanelKind::TextToSpeech, PanelKind::Properties).unwrap();
            let after = d.root.as_ref().and_then(|root| group_of(root, PanelKind::TextToSpeech)).expect("the panel opened in a group");
            assert_eq!(after[..after.len() - 1], before[..], "{w}: the group's tabs keep their order");
            assert_eq!(after.last(), Some(&PanelKind::TextToSpeech), "{w}: the opened panel is the group's last tab");
        }
    }

    #[test]
    fn side_panels_open_outside_program_group_and_preserve_program_when_alone() {
        fn same_group(node: &Node<PanelKind>, a: PanelKind, b: PanelKind) -> bool {
            match node {
                Node::Tabs { panels, .. } => panels.contains(&a) && panels.contains(&b),
                Node::Split { first, second, .. } => same_group(first, a, b) || same_group(second, a, b),
                _ => false,
            }
        }

        for panel in [PanelKind::Properties, PanelKind::EssentialSound, PanelKind::EssentialGraphics, PanelKind::LumetriColor, PanelKind::TextToSpeech] {
            let mut layout = Layout::new(Some(hsplit(SplitSize::Ratio(0.5), tabs(&[PanelKind::Program], 0), tabs(&[PanelKind::Project], 0))), Vec::new());
            layout.open_side_panel(panel).unwrap();
            let root = layout.root.as_ref().unwrap();
            assert!(!same_group(root, panel, PanelKind::Program), "{panel:?} must not replace Program in its tab group");
            assert!(layout.contains(&PanelKind::Program));
            assert!(layout.contains(&panel));
        }

        let mut same_group_anchor =
            Layout::new(Some(hsplit(SplitSize::Ratio(0.5), tabs(&[PanelKind::Program, PanelKind::Properties], 0), tabs(&[PanelKind::Project], 0))), Vec::new());
        same_group_anchor.open_side_panel(PanelKind::TextToSpeech).unwrap();
        assert!(!same_group(same_group_anchor.root.as_ref().unwrap(), PanelKind::TextToSpeech, PanelKind::Program));

        let mut program_only = Layout::new(Some(tabs(&[PanelKind::Program], 0)), Vec::new());
        program_only.open_side_panel(PanelKind::Properties).unwrap();
        assert!(program_only.contains(&PanelKind::Program));
        assert!(program_only.contains(&PanelKind::Properties));
        assert!(!same_group(program_only.root.as_ref().unwrap(), PanelKind::Program, PanelKind::Properties));
    }

    #[test]
    fn side_panels_skip_program_and_iconic_dock_groups_for_project() {
        let dock_root: Node<PanelKind> = serde_json::from_value(serde_json::json!({
            "Split": {
                "axis": "X",
                "size": {"Ratio": 0.5},
                "first": {"Dock": {"side": "Start", "columns": [{
                    "groups": [{"panels": ["Program", "Properties"], "active": 0}],
                    "iconic": false
                }]}},
                "second": {"Tabs": {"panels": ["Project"], "active": 0}}
            }
        }))
        .unwrap();
        let mut layout = Layout::new(Some(dock_root), Vec::new());
        layout.validate().unwrap();
        layout.open_side_panel(PanelKind::TextToSpeech).unwrap();
        layout.validate().unwrap();
        assert_eq!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Project));
        assert_ne!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Program));

        let iconic_root: Node<PanelKind> = serde_json::from_value(serde_json::json!({
            "Split": {
                "axis": "X",
                "size": {"Ratio": 0.5},
                "first": {"Dock": {"side": "Start", "columns": [{
                    "groups": [{"panels": ["Properties"], "active": 0}],
                    "iconic": true
                }]}},
                "second": {"Split": {
                    "axis": "Y",
                    "size": {"Ratio": 0.5},
                    "first": {"Tabs": {"panels": ["Program"], "active": 0}},
                    "second": {"Tabs": {"panels": ["Project"], "active": 0}}
                }}
            }
        }))
        .unwrap();
        let mut layout = Layout::new(Some(iconic_root), Vec::new());
        layout.validate().unwrap();
        layout.open_side_panel(PanelKind::TextToSpeech).unwrap();
        layout.validate().unwrap();
        assert_eq!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Project));
        assert_ne!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Properties));
        assert!(layout.opens_in_flyout(&PanelKind::Properties));
        assert!(layout.is_visible(PanelKind::Program));
        assert!(layout.is_visible(PanelKind::TextToSpeech));

        let minimized_root: Node<PanelKind> = serde_json::from_value(serde_json::json!({
            "Split": {
                "axis": "X",
                "size": {"Ratio": 0.5},
                "first": {"Dock": {"side": "Start", "columns": [{
                    "groups": [{"panels": ["Properties"], "active": 0, "minimized": true}],
                    "iconic": false
                }]}},
                "second": {"Split": {
                    "axis": "Y",
                    "size": {"Ratio": 0.5},
                    "first": {"Tabs": {"panels": ["Program"], "active": 0}},
                    "second": {"Tabs": {"panels": ["Project"], "active": 0}}
                }}
            }
        }))
        .unwrap();
        let mut layout = Layout::new(Some(minimized_root), Vec::new());
        layout.validate().unwrap();
        layout.open_side_panel(PanelKind::TextToSpeech).unwrap();
        layout.validate().unwrap();
        assert_eq!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Project));
        assert_ne!(layout.place(&PanelKind::TextToSpeech), layout.place(&PanelKind::Properties));
    }

    #[test]
    fn program_only_fallback_uses_validated_edge_open_around_an_iconic_dock() {
        let root: Node<PanelKind> = serde_json::from_value(serde_json::json!({
            "Split": {
                "axis": "X",
                "size": {"Ratio": 0.7},
                "first": {"Tabs": {"panels": ["Program"], "active": 0}},
                "second": {"Dock": {"side": "End", "columns": [{
                    "groups": [{"panels": ["Properties"], "active": 0}],
                    "iconic": true
                }]}}
            }
        }))
        .unwrap();
        let mut layout = Layout::new(Some(root), Vec::new());
        layout.validate().unwrap();
        layout.open_side_panel(PanelKind::TextToSpeech).unwrap();
        layout.validate().unwrap();
        assert!(layout.contains(&PanelKind::Program));
        assert!(layout.contains(&PanelKind::TextToSpeech));
        assert!(layout.opens_in_flyout(&PanelKind::Properties));
        assert_ne!(layout.place(&PanelKind::Program), layout.place(&PanelKind::TextToSpeech));
    }

    #[test]
    fn workspaces_contain_core_panels() {
        for w in WORKSPACES {
            let d = workspace(w);
            d.validate().unwrap();
            assert!(d.contains(&PanelKind::Timeline), "{w}");
            assert!(d.contains(&PanelKind::Program), "{w}");
        }
    }

    /// The fixed sizes of a tree's splits, depth first.
    fn fixed_splits(node: &Node<PanelKind>) -> Vec<SplitSize> {
        match node {
            Node::Split { size, first, second, .. } => {
                let mut out = if matches!(size, SplitSize::Ratio(_)) { vec![] } else { vec![*size] };
                out.extend(fixed_splits(first));
                out.extend(fixed_splits(second));
                out
            }
            _ => vec![],
        }
    }

    /// In every built-in workspace Tools and the Audio Meters keep their widths as the window
    /// resizes; every other group resizes with it.
    #[test]
    fn workspaces_fix_only_tools_and_meters() {
        for w in WORKSPACES {
            let layout = workspace(w);
            let fixed = layout.root.as_ref().map(fixed_splits).unwrap_or_default();
            assert_eq!(fixed, vec![SplitSize::FixedFirst(TOOLS_WIDTH), SplitSize::FixedSecond(METERS_WIDTH)], "{w}");
        }
    }

    /// A saved workspace keeps its docked fixed split sizes and ratios; a floating window saved
    /// split top and bottom loads as one window of those groups, top to bottom.
    #[test]
    fn saved_workspaces_keep_fixed_and_ratio_splits() {
        let workspace = serde_json::json!({"layout": {"root": {"Split": {"axis": "Horizontal", "size": {"FixedSecond": 450.0},
            "first": {"Split": {"axis": "Horizontal", "size": {"Ratio": 0.25},
                "first": {"Tabs": {"panels": ["Tools"], "active": 0}}, "second": {"Tabs": {"panels": ["Timeline"], "active": 0}}}},
            "second": {"Tabs": {"panels": ["AudioMeters"], "active": 0}}}},
            "floating": [{"root": {"Split": {"axis": "Vertical", "size": {"FixedFirst": 100.0},
                "first": {"Tabs": {"panels": ["Info"], "active": 0}}, "second": {"Tabs": {"panels": ["Effects"], "active": 0}}}},
                "rect": [10.0, 20.0, 300.0, 304.0]}]}, "hidden": []});
        let prefs = WorkspacePrefs {
            saved: vec![SavedWorkspace { name: "Mine".into(), workspace, ..Default::default() }],
            current: "Mine".into(),
            last: None,
            lined_script_builtin: true,
            tools_width_fitted: true,
        };
        let loaded = saved_docking(&prefs, "Mine");
        assert!(loaded.is_docked(PanelKind::Tools) && loaded.is_visible(PanelKind::Info) && loaded.is_visible(PanelKind::Effects), "{loaded:?}");
        let root = loaded.root.as_ref().unwrap();
        let Node::Split { size: SplitSize::FixedSecond(outer), first, .. } = root else { panic!("{root:?}") };
        assert_eq!(*outer, 450.0);
        let Node::Split { size: SplitSize::Ratio(inner), .. } = &**first else { panic!("{first:?}") };
        assert_eq!(*inner, 0.25);
        let floating: Vec<Vec<_>> = loaded.floating.iter().map(|window| window.groups().iter().map(|group| group.panels.clone()).collect()).collect();
        assert_eq!(floating, vec![vec![vec![PanelKind::Info], vec![PanelKind::Effects]]], "{:?}", loaded.floating);
    }

    /// #284: with Project and Program closed (or every panel closed) a panel still opens.
    #[test]
    fn open_near_falls_back_to_the_first_group() {
        let mut d = workspace("Editing");
        for p in d.panels().into_iter().copied().collect::<Vec<_>>() {
            d.apply(Action::close(p)).unwrap();
        }
        assert_eq!(d.root, None);
        d.open_near(PanelKind::Program, PanelKind::Project).unwrap();
        assert!(d.is_visible(PanelKind::Program));
        d.restore_timeline();
        assert!(d.is_visible(PanelKind::Timeline));
        // a tree without Project or Program: the panel joins the first group
        let mut d = Layout::new(Some(hsplit(SplitSize::Ratio(0.5), tabs(&[PanelKind::Effects], 0), tabs(&[PanelKind::Markers], 0))), Vec::new());
        d.open_near(PanelKind::Info, PanelKind::Source).unwrap();
        assert!(d.is_visible(PanelKind::Info));
        assert_eq!(d.root, Some(hsplit(SplitSize::Ratio(0.5), tabs(&[PanelKind::Effects, PanelKind::Info], 1), tabs(&[PanelKind::Markers], 0))));
    }

    /// A panel opened beside an anchor joins the anchor's group after every tab it holds, so the tabs already there
    /// keep their places.
    #[test]
    fn open_near_adds_the_panel_after_the_groups_tabs() {
        let mut d = Layout::new(Some(tabs(&[PanelKind::Project, PanelKind::MediaBrowser, PanelKind::Info], 0)), Vec::new());
        d.open_near(PanelKind::Events, PanelKind::Project).unwrap();
        assert_eq!(d.root, Some(tabs(&[PanelKind::Project, PanelKind::MediaBrowser, PanelKind::Info, PanelKind::Events], 3)));
    }

    /// A workspace file written before FilmCraft saved craft-ui workspaces still opens, and a
    /// saved workspace reads back as written.
    #[test]
    fn saved_workspaces_read_earlier_files_and_round_trip() {
        let legacy = serde_json::json!({"saved": [{"name": "Mine", "layout": {"Split": {"vertical": false, "size": {"FixedA": 300.0},
            "a": {"Tabs": {"panels": ["Project", "Info"], "active": 1}}, "b": {"Tabs": {"panels": ["Timeline"], "active": 0}}}},
            "floating": [{"panels": ["Effects"], "active": 0, "rect": [10.0, 20.0, 300.0, 200.0]}]},
            {"name": "Broken", "layout": {"Tabs": {"panels": ["NoSuchPanel"], "active": 0}}}], "current": "Mine"});
        let prefs: WorkspacePrefs = serde_json::from_value(legacy).unwrap();
        let mine = saved_docking(&prefs, "Mine");
        assert!(mine.is_visible(PanelKind::Info) && mine.is_visible(PanelKind::Timeline) && mine.is_visible(PanelKind::Effects));
        // the Project column keeps its fixed 300 pt
        let Some(Node::Split { size, .. }) = &mine.root else { panic!("{:?}", mine.root) };
        assert_eq!(*size, SplitSize::FixedFirst(300.0));
        assert_eq!(saved_docking(&prefs, "Broken"), workspace("Broken"));
        let saved = SavedWorkspace { name: "Mine".into(), workspace: serde_json::to_value(Workspace::new(mine.clone())).unwrap(), ..Default::default() };
        let prefs = WorkspacePrefs { saved: vec![saved], current: "Mine".into(), last: None, lined_script_builtin: true, tools_width_fitted: true };
        let text = serde_json::to_string(&prefs).unwrap();
        assert!(!text.contains("\"layout\":{\"Split\""), "{text}");
        let back: WorkspacePrefs = serde_json::from_str(&text).unwrap();
        assert_eq!(saved_docking(&back, "Mine"), mine);
    }

    #[test]
    fn a_legacy_workspace_sharing_the_lined_script_command_gets_a_free_one() {
        let saved = |name: &str| SavedWorkspace { name: name.into(), ..Default::default() };
        // A legacy custom "linedscript" shares the built-in's command id, and the first suffixed
        // name's command is taken by "lined script (custom)".
        let mut prefs = WorkspacePrefs {
            saved: vec![saved("linedscript"), saved("lined script (custom)")],
            current: "linedscript".into(),
            last: Some(saved("linedscript")),
            lined_script_builtin: false,
            tools_width_fitted: true,
        };
        prefs.keep_custom_lined_script();
        let names: Vec<&str> = prefs.saved.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Lined Script (custom) 2", "lined script (custom)"]);
        assert_eq!(prefs.current, "Lined Script (custom) 2");
        assert_eq!(prefs.last.as_ref().map(|last| last.name.as_str()), Some("Lined Script (custom) 2"));
        let slugs: std::collections::HashSet<String> = prefs.saved.iter().map(|entry| slug(&entry.name)).collect();
        assert_eq!(slugs.len(), 2, "every saved workspace keeps its own menu command");
        assert!(!slugs.contains(&slug("Lined Script")), "the built-in's command is free");
        // Marked preferences are left alone, including saved changes to the built-in.
        let mut marked = WorkspacePrefs {
            saved: vec![saved("Lined Script")],
            current: "Lined Script".into(),
            last: None,
            lined_script_builtin: true,
            tools_width_fitted: true,
        };
        marked.keep_custom_lined_script();
        assert_eq!(marked.saved[0].name, "Lined Script");
    }

    /// The old built-in size of the Tools panel is fitted to its tools where it is a width. Where it is the height of a
    /// panel docked above another, it is the user's.
    #[test]
    fn only_a_tools_panel_beside_another_is_fitted() {
        let old = SplitSize::FixedFirst(OLD_TOOLS_WIDTH);
        let beside = || hsplit(old, tabs(&[PanelKind::Tools], 0), tabs(&[PanelKind::Timeline], 0));
        let above = || vsplit(old, tabs(&[PanelKind::Tools], 0), tabs(&[PanelKind::Timeline], 0));
        let fitted = |root| fit_tools(Workspace::new(Layout::new(Some(root), Vec::new()))).layout().root.clone();
        assert_ne!(fitted(beside()), Some(beside()));
        assert_eq!(fitted(above()), Some(above()));
        // a side-by-side pair inside a stacked split is still reached
        let nested = vsplit(SplitSize::Ratio(0.5), tabs(&[PanelKind::Program], 0), beside());
        assert_ne!(fitted(nested.clone()), Some(nested));
    }

    #[test]
    fn keyboard_cycle_includes_open_dock_groups_but_not_collapsed_groups() {
        let layout: Layout = serde_json::from_value(serde_json::json!({
            "root": {"Dock": {"side": "End", "columns": [
                {"groups": [{"panels": ["Effects", "Properties"], "active": 1},
                    {"panels": ["Timeline"], "active": 0, "minimized": true}]},
                {"iconic": true, "groups": [{"panels": ["Info"], "active": 0}]}
            ]}},
            "floating": [
                {"rect": [0.0, 0.0, 200.0, 200.0], "panels": ["Program"], "active": 0},
                {"rect": [250.0, 0.0, 200.0, 200.0], "column": {
                    "groups": [{"panels": ["AudioMeters"], "active": 0, "minimized": true}]}}
            ]
        }))
        .unwrap();
        layout.validate().unwrap();
        assert_eq!(layout.visible_panels(), vec![PanelKind::Properties, PanelKind::Program]);
    }

    /// Rollback to the previous production app, not just to the pre-craft-ui reader. Mirror
    /// its v2 version check and persisted types from craft-libs 33be3562 for the exercised
    /// split, dock, floating group, and native placement fields.
    #[test]
    fn workspace_save_opens_in_the_previous_production_app_and_back() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        enum OldAxis {
            Horizontal,
            Vertical,
        }
        #[derive(Serialize, Deserialize)]
        enum OldRoot {
            Split { axis: OldAxis, size: SplitSize, first: Box<OldRoot>, second: Box<OldRoot> },
            Tabs { panels: Vec<PanelKind>, active: usize },
            Dock { side: String, columns: Vec<OldColumn> },
        }
        #[derive(Serialize, Deserialize)]
        struct OldColumn {
            width: f32,
            groups: Vec<OldGroup>,
        }
        #[derive(Serialize, Deserialize)]
        struct OldGroup {
            panels: Vec<PanelKind>,
            active: usize,
            minimized: bool,
            height: Option<f32>,
        }
        #[derive(Serialize, Deserialize)]
        struct OldFloating {
            id: u64,
            rect: [f32; 4],
            native: Option<[f32; 4]>,
            monitor_size: Option<[f32; 2]>,
            groups: Vec<OldGroup>,
        }
        #[derive(Serialize, Deserialize)]
        struct OldLayout {
            root: OldRoot,
            floating: Vec<OldFloating>,
        }
        #[derive(Serialize, Deserialize)]
        struct OldWorkspace {
            version: u32,
            layout: OldLayout,
        }
        #[derive(Serialize, Deserialize)]
        struct OldEntry {
            name: String,
            workspace: OldWorkspace,
        }

        let exact_v2 = serde_json::json!({
            "name": "Mine",
            "workspace": {"version": 2,
                "layout": {"root": {"Split": {
                    "axis": "Horizontal", "size": {"Ratio": 0.7},
                    "first": {"Tabs": {"panels": ["Timeline"], "active": 0}},
                    "second": {"Dock": {"side": "End", "columns": [{"width": 240.0,
                        "groups": [{"panels": ["Source"], "active": 0, "minimized": false, "height": null}]}]}}
                }}, "floating": [{"id": 42, "rect": [10.0, 20.0, 300.0, 400.0],
                    "root": {"Split": {"axis": "Vertical", "size": {"FixedFirst": 150.0},
                        "first": {"Tabs": {"panels": ["Info", "Effects"], "active": 1}},
                        "second": {"Tabs": {"panels": ["Markers"], "active": 0}}}},
                    "native": [-1100.0, 200.0, 300.0, 400.0],
                    "monitor": {"name": "Left", "rect": [-1280.0, 0.0, 1280.0, 800.0], "scale": 2.0}
                }]},
                "hidden": [], "saved": null, "locked": false}
        });
        let from_old = read_saved(&serde_json::from_value(exact_v2).unwrap()).unwrap();
        let layout = from_old.layout();
        assert_eq!(layout.floating[0].groups()[0].height, Some(150.0));
        assert_eq!(layout.floating[0].groups()[1].height, None);
        let native = layout.floating[0].native.as_ref().unwrap();
        assert_eq!(native.position_px, Some([-2200, 400]));
        assert_eq!(native.normal.size, [300.0, 400.0]);
        let monitor = native.monitor.as_ref().unwrap();
        assert_eq!(monitor.name, "Left");
        assert_eq!(monitor.size_px, [2560, 1600]);

        let mut layout = layout.clone();
        let Some(Node::Split { second, .. }) = layout.root.as_mut() else { panic!("expected the docked split") };
        let Node::Dock { columns, .. } = &mut **second else { panic!("expected the dock column") };
        columns[0].width = None;
        layout.floating[0].column.iconic = true;
        layout.floating[0].column.iconic_width = Some(58.0);
        let entry = SavedWorkspace::new("Mine", &layout).unwrap();
        let as_json = serde_json::to_value(&entry).unwrap();
        let mut old: OldEntry = serde_json::from_value(as_json.clone()).unwrap();
        assert_eq!(old.workspace.version, 2);
        let OldRoot::Split { axis, second, .. } = &old.workspace.layout.root else { panic!("expected the docked split") };
        assert_eq!(*axis, OldAxis::Horizontal);
        let OldRoot::Dock { columns, .. } = &**second else { panic!("expected the dock column") };
        assert_eq!(columns[0].width, 240.0);
        let window = &old.workspace.layout.floating[0];
        assert_eq!(window.groups[0].panels, [PanelKind::Info, PanelKind::Effects]);
        assert_eq!(window.groups[0].active, 1);
        assert_eq!(window.groups[0].height, Some(150.0));
        assert_eq!(window.groups[1].panels, [PanelKind::Markers]);
        assert_eq!(window.native, Some([-1100.0, 200.0, 300.0, 400.0]));
        assert_eq!(window.monitor_size, Some([1280.0, 800.0]));
        assert_eq!(read_saved(&serde_json::from_value(as_json).unwrap()).unwrap().layout(), &layout);

        // Old SavedWorkspace holds the entire workspace as a raw Value. Resaving an
        // untouched entry therefore keeps our newer fields even though the v2 dock ignores them.
        #[derive(Serialize, Deserialize)]
        struct OldEnvelope {
            name: String,
            workspace: serde_json::Value,
        }
        let passive: OldEnvelope = serde_json::from_value(serde_json::to_value(&entry).unwrap()).unwrap();
        let reread = serde_json::from_value(serde_json::to_value(passive).unwrap()).unwrap();
        assert_eq!(read_saved(&reread).unwrap().layout(), &layout);

        // Explicitly saving a changed layout in the old app regenerates the v2 workspace.
        // The next app must see the old edit, not resurrect its earlier V4 active tab.
        old.workspace.layout.floating[0].groups[0].active = 0;
        let old_save = serde_json::to_value(old).unwrap();
        assert!(old_save["workspace"].get("filmcraftV4").is_none());
        let back = read_saved(&serde_json::from_value(old_save).unwrap()).unwrap();
        assert_eq!(back.layout().floating[0].groups()[0].active, 0);
    }

    #[test]
    fn damaged_or_future_workspace_is_not_loaded_as_the_downgrade_projection() {
        let layout = workspace("Editing");
        let mut entry = SavedWorkspace::new("Mine", &layout).unwrap();
        entry.workspace["filmcraftV4"]["version"] = serde_json::json!(99);
        assert!(read_saved(&entry).is_none());
        entry.workspace.as_object_mut().unwrap().remove("filmcraftV4");
        assert_eq!(read_saved(&entry).unwrap().layout(), &layout);
        entry.workspace = serde_json::json!(42);
        assert!(read_saved(&entry).is_none());
    }

    /// A saved workspace still opens in versions that read only the earlier `layout` and
    /// `floating` fields, as long as every floating window is one tab group.
    #[test]
    fn saved_workspaces_open_in_earlier_versions() {
        // The shapes earlier versions read the file into.
        #[allow(dead_code)]
        #[derive(Debug, PartialEq, Deserialize)]
        enum OldSize {
            Ratio(f32),
            FixedA(f32),
            FixedB(f32),
        }
        #[allow(dead_code)]
        #[derive(Debug, PartialEq, Deserialize)]
        enum OldNode {
            Split { vertical: bool, size: OldSize, a: Box<OldNode>, b: Box<OldNode> },
            Tabs { panels: Vec<PanelKind>, active: usize },
        }
        #[derive(Debug, PartialEq, Deserialize)]
        struct OldFloating {
            panels: Vec<PanelKind>,
            active: usize,
            rect: [f32; 4],
        }
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase", default)]
        struct OldSaved {
            layout: serde_json::Value,
            floating: serde_json::Value,
        }
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase", default)]
        struct OldPrefs {
            saved: Vec<OldSaved>,
        }
        let read = |layout: &Layout| {
            let prefs = WorkspacePrefs {
                saved: vec![SavedWorkspace::new("Mine", layout).unwrap()],
                current: "Mine".into(),
                last: None,
                lined_script_builtin: true,
                tools_width_fitted: true,
            };
            let text = serde_json::to_string(&prefs).unwrap();
            assert_eq!(saved_docking(&serde_json::from_str(&text).unwrap(), "Mine"), *layout, "{text}");
            let old: OldPrefs = serde_json::from_str(&text).unwrap();
            let entry = old.saved.into_iter().next().unwrap();
            let floating: Vec<OldFloating> = if entry.floating.is_null() { vec![] } else { serde_json::from_value(entry.floating).unwrap() };
            (serde_json::from_value::<OldNode>(entry.layout).ok(), floating)
        };

        fn panels(node: &OldNode, out: &mut Vec<PanelKind>) {
            match node {
                OldNode::Split { a, b, .. } => {
                    panels(a, out);
                    panels(b, out);
                }
                OldNode::Tabs { panels, .. } => out.extend(panels),
            }
        }

        let mut layout = workspace("Editing");
        layout.apply(Action::float(PanelKind::Info, rect_of([10.0, 20.0, 300.0, 200.0]))).unwrap();
        let (root, floating) = read(&layout);
        let mut old = Vec::new();
        panels(&root.unwrap(), &mut old);
        let docked = Layout::new(layout.root.clone(), Vec::new());
        assert_eq!(old, docked.panels().into_iter().copied().collect::<Vec<_>>());
        assert_eq!(floating, vec![OldFloating { panels: vec![PanelKind::Info], active: 0, rect: [10.0, 20.0, 300.0, 200.0] }]);

        // A floating window of two groups has no earlier form: those versions use the default.
        let mut split = layout.clone();
        split.apply(Action::float(PanelKind::Effects, rect_of([400.0, 20.0, 300.0, 200.0]))).unwrap();
        let window = split.floating.iter().position(|w| w.contains(&PanelKind::Effects)).unwrap();
        let effects = split.floating.remove(window);
        split.floating[0].column.groups.extend(effects.column.groups);
        assert_eq!(read(&split), (None, vec![]));
    }
}

#[cfg(test)]
mod naming_tests {
    use super::PanelKind;

    #[test]
    fn grading_panel_names_keep_old_aliases_and_serialization() {
        for name in ["Lumetri Color", "Color Grade", "Color Grading", "LumetriColor"] {
            assert_eq!(PanelKind::from_name(name), Some(PanelKind::LumetriColor));
        }
        for name in ["Lumetri Scopes", "Video Scopes", "LumetriScopes"] {
            assert_eq!(PanelKind::from_name(name), Some(PanelKind::LumetriScopes));
        }
        assert_eq!(PanelKind::LumetriColor.title(), "Color Grading");
        assert_eq!(PanelKind::LumetriScopes.title(), "Video Scopes");
        for panel in [PanelKind::LumetriColor, PanelKind::LumetriScopes] {
            let saved = serde_json::to_value(panel).unwrap();
            let loaded: PanelKind = serde_json::from_value(saved).unwrap();
            assert_eq!(loaded, panel);
        }
    }
}
