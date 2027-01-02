//! Menus and UI-level commands. The menu bar is generated from the engine registry plus the UI
//! command table below (commands that only affect the frontend: tools, playback, zoom, panels).
//! `invoke` is the single entry point used by menus, shortcuts and the control channel; the menu
//! model itself is `menu_model.rs`.

use craft::menu::{LanguageChoice, ThemeChoice};
use serde_json::{Value, json};

use filmcraft_project::{ClipId, marked_end};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::state::{Mode, Tool};

pub struct UiCommand {
    pub id: &'static str,
    pub label: &'static str,
    pub menu: &'static [&'static str],
    pub shortcut: Option<&'static str>,
}

macro_rules! uic {
    ($id:literal, $label:literal, [$($m:literal),*], $sc:expr) => {
        UiCommand { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc }
    };
}

pub const UI_COMMANDS: &[UiCommand] = &[
    uic!("window.dockAction", "Docking Action", [], None),
    uic!("window.dockPanel", "Dock Panel", [], None),
    uic!("window.floatPanel", "Undock Panel", [], None),
    uic!("window.closePanel", "Close Panel", [], None),
    uic!("graphics.createNew", "Create New Graphic", [], None),
    uic!("file.removeRecent", "Remove from Recent Files", [], None),
    uic!("colors.addCustomColor", "Add Custom Color…", [], None),
    uic!("colors.manageColors", "Manage Colors…", [], None),
    uic!("markers.properties", "Marker Properties…", [], None),
    uic!("timeline.linkClip", "Link Clip", [], None),
    uic!("timeline.videoThumbnails", "Show Video Thumbnails", [], None),
    uic!("timeline.audioWaveforms", "Show Audio Waveforms", [], None),
    uic!("timeline.videoNames", "Show Video Names", [], None),
    uic!("timeline.audioNames", "Show Audio Names", [], None),
    uic!("window.restoreWorkspace", "Restore Workspace", [], None),
    uic!("app.language.english", "English", ["Edit", "Language"], None),
    // Alphabetical by the language's own name after English. Settings ▸ General ▸ Interface
    // Language lists them in the same order (Latin, Cyrillic, Devanagari, then CJK).
    uic!("app.language.indonesian", "Bahasa Indonesia", ["Edit", "Language"], None),
    uic!("app.language.bosnian", "Bosanski", ["Edit", "Language"], None),
    uic!("app.language.czech", "Čeština", ["Edit", "Language"], None),
    uic!("app.language.german", "Deutsch", ["Edit", "Language"], None),
    uic!("app.language.spanish", "Español", ["Edit", "Language"], None),
    uic!("app.language.french", "Français", ["Edit", "Language"], None),
    uic!("app.language.italian", "Italiano", ["Edit", "Language"], None),
    uic!("app.language.polish", "Polski", ["Edit", "Language"], None),
    uic!("app.language.portuguese", "Português (Brasil)", ["Edit", "Language"], None),
    uic!("app.language.swedish", "Svenska", ["Edit", "Language"], None),
    uic!("app.language.turkish", "Türkçe", ["Edit", "Language"], None),
    uic!("app.language.russian", "Русский", ["Edit", "Language"], None),
    uic!("app.language.ukrainian", "Українська", ["Edit", "Language"], None),
    uic!("app.language.hindi", "हिन्दी", ["Edit", "Language"], None),
    uic!("app.language.japanese", "日本語", ["Edit", "Language"], None),
    uic!("app.language.chinese", "简体中文", ["Edit", "Language"], None),
    #[cfg(not(target_arch = "wasm32"))]
    uic!("app.language.traditionalChinese", "繁體中文（台灣）", ["Edit", "Language"], None),
    uic!("app.language.korean", "한국어", ["Edit", "Language"], None),
    uic!("source.playback.toggle", "Source Play/Stop", [], None),
    uic!("source.playback.play", "Play Source", [], None),
    uic!("source.playback.stop", "Stop Source", [], None),
    uic!("export.preview.toggle", "Play/Stop", [], None),
    uic!("export.preview.seek", "Set Playhead", [], None),
    uic!("export.preview.first", "Go to In", [], None),
    uic!("export.preview.last", "Go to Out", [], None),
    uic!("export.preview.stepBack", "Step Back 1 Frame", [], None),
    uic!("export.preview.stepForward", "Step Forward 1 Frame", [], None),
    uic!("playback.toggle", "Play/Stop", [], Some("Space")),
    uic!("playback.forward", "Shuttle Right", [], Some("L")),
    uic!("playback.stop", "Shuttle Stop", [], Some("K")),
    uic!("playback.reverse", "Shuttle Left", [], Some("J")),
    uic!("playback.slowForward", "Shuttle Slow Right", [], None),
    uic!("playback.slowReverse", "Shuttle Slow Left", [], None),
    uic!("playback.playAround", "Play Around", [], None),
    uic!("playback.inToOut", "Play In to Out", [], Some("Alt+K")),
    uic!("playback.loop", "Loop", [], None),
    uic!("view.zoomIn", "Zoom In", ["View"], Some("=")),
    uic!("view.zoomOut", "Zoom Out", ["View"], Some("-")),
    uic!("view.zoomToSequence", "Zoom to Sequence", ["View"], Some("\\")),
    // Cmd+= (which takes Cmd+Plus too) and Cmd+- at app scope, so a focused panel's own Cmd+= (the Timeline's track
    // height, a monitor's zoom) outranks them; Cmd+0 is Toggle All Video Targets, so the reset has no key of its own.
    uic!("view.interfaceZoomIn", "Increase Interface Zoom", ["View"], Some("Cmd+=")),
    uic!("view.interfaceZoomOut", "Decrease Interface Zoom", ["View"], Some("Cmd+-")),
    uic!("view.resetInterfaceZoom", "Reset Interface Zoom", ["View"], None),
    uic!("view.playbackRes.auto", "Auto", ["View", "Playback Resolution"], None),
    uic!("view.playbackRes.full", "Full", ["View", "Playback Resolution"], None),
    uic!("view.playbackRes.half", "1/2", ["View", "Playback Resolution"], None),
    uic!("view.playbackRes.quarter", "1/4", ["View", "Playback Resolution"], None),
    uic!("view.playbackRes.eighth", "1/8", ["View", "Playback Resolution"], None),
    uic!("view.playbackRes.sixteenth", "1/16", ["View", "Playback Resolution"], None),
    uic!("view.pausedRes.auto", "Auto", ["View", "Paused Resolution"], None),
    uic!("view.pausedRes.full", "Full", ["View", "Paused Resolution"], None),
    uic!("view.pausedRes.half", "1/2", ["View", "Paused Resolution"], None),
    uic!("view.pausedRes.quarter", "1/4", ["View", "Paused Resolution"], None),
    uic!("view.pausedRes.eighth", "1/8", ["View", "Paused Resolution"], None),
    uic!("view.pausedRes.sixteenth", "1/16", ["View", "Paused Resolution"], None),
    uic!("view.cpuPreview.adaptive", "Adaptive", ["View", "CPU Preview"], None),
    uic!("view.cpuPreview.performance", "Performance first", ["View", "CPU Preview"], None),
    uic!("view.cpuPreview.accuracy", "Accuracy first", ["View", "CPU Preview"], None),
    uic!("view.highQualityPlayback", "High Quality Playback", ["View"], None),
    uic!("view.display.composite", "Composite Video", ["View", "Display Mode"], None),
    uic!("view.display.alpha", "Alpha", ["View", "Display Mode"], None),
    uic!("view.display.red", "Red", ["View", "Display Mode"], None),
    uic!("view.display.green", "Green", ["View", "Display Mode"], None),
    uic!("view.display.blue", "Blue", ["View", "Display Mode"], None),
    uic!("view.display.multicam", "Multi-Camera", ["View", "Display Mode"], None),
    uic!("view.display.audioWaveform", "Audio Waveform", ["View", "Display Mode"], None),
    uic!("view.display.comparison", "Comparison View", ["View", "Display Mode"], None),
    uic!("view.display.videoAndWaveform", "Video and Audio Waveform Split", ["View", "Display Mode"], None),
    uic!("view.magnification.fit", "Fit", ["View", "Magnification"], None),
    uic!("view.magnification.10", "10%", ["View", "Magnification"], None),
    uic!("view.magnification.25", "25%", ["View", "Magnification"], None),
    uic!("view.magnification.50", "50%", ["View", "Magnification"], None),
    uic!("view.magnification.75", "75%", ["View", "Magnification"], None),
    uic!("view.magnification.100", "100%", ["View", "Magnification"], None),
    uic!("view.magnification.150", "150%", ["View", "Magnification"], None),
    uic!("view.magnification.200", "200%", ["View", "Magnification"], None),
    uic!("view.magnification.400", "400%", ["View", "Magnification"], None),
    uic!("view.magnification.800", "800%", ["View", "Magnification"], None),
    uic!("view.magnification.1600", "1600%", ["View", "Magnification"], None),
    uic!("view.showRulers", "Show Rulers", ["View"], None),
    uic!("view.centerGrid", "Centering Grid", ["View"], None),
    uic!("view.centerGrid.thirds", "Rule of Thirds", ["View", "Centering Grid Pattern"], None),
    uic!("view.centerGrid.cross", "Centre Cross", ["View", "Centering Grid Pattern"], None),
    uic!("view.centerGrid.goldenRatio", "Golden Ratio", ["View", "Centering Grid Pattern"], None),
    uic!("view.centerGrid.diagonals", "Diagonals", ["View", "Centering Grid Pattern"], None),
    uic!("view.showGuides", "Show Guides", ["View"], None),
    uic!("view.lockGuides", "Lock Guides", ["View"], None),
    uic!("view.addGuide", "Add Guide…", ["View"], None),
    uic!("view.clearGuides", "Clear Guides", ["View"], None),
    uic!("view.snapInProgramMonitor", "Snap in Program Monitor", ["View"], None),
    // the monitors' wrench menus only, as in the reference app
    uic!("view.transparencyGrid", "Transparency Grid", [], None),
    uic!("view.safeMargins", "Safe Margins", ["View", "Guide Templates"], None),
    uic!("view.guideTemplates.save", "Save Guides as Template…", ["View", "Guide Templates"], None),
    uic!("view.guideTemplates.manage", "Manage Guides…", ["View", "Guide Templates"], None),
    uic!("view.guideTemplates.apply", "Apply Guide Template", [], None),
    uic!("view.guideTemplates.delete", "Delete Guide Template", [], None),
    uic!("view.compare.setReference", "Set Comparison Reference", [], None),
    uic!("view.dynamicAudioWaveforms", "Dynamic Audio Waveforms", ["View"], None),
    uic!("view.boostQuietWaveforms", "Boost Quiet Audio Waveforms", ["View"], None),
    uic!("multicam.toggleView", "Multi-Camera View", ["View"], Some("Shift+0")),
    uic!("multicam.recordToggle", "Multi-Camera Record On/Off Toggle", [], Some("0")),
    uic!("multicam.editCamerasDialog", "Edit Cameras…", [], None),
    uic!("voiceover.recordToggle", "Voice-over Record", [], None),
    uic!("voiceover.settingsDialog", "Voice-Over Record Settings…", [], None),
    // ids follow `ThemeKind`, labels follow Settings ▸ Appearance ▸ Color Theme (`darkest`, `dark`, `light`)
    uic!("view.theme.dark", "Darkest", ["View", "Appearance"], None),
    uic!("view.theme.medium", "Dark", ["View", "Appearance"], None),
    uic!("view.theme.light", "Light", ["View", "Appearance"], None),
    uic!("view.appearanceMode.next", "Next Appearance Mode", ["View", "Appearance"], None),
    uic!("window.workspace.editing", "Editing", ["Window", "Workspaces"], Some("Alt+Shift+1")),
    uic!("window.workspace.assembly", "Assembly", ["Window", "Workspaces"], Some("Alt+Shift+2")),
    uic!("window.workspace.color", "Color", ["Window", "Workspaces"], Some("Alt+Shift+3")),
    uic!("window.workspace.effects", "Effects", ["Window", "Workspaces"], Some("Alt+Shift+4")),
    uic!("window.workspace.audio", "Audio", ["Window", "Workspaces"], Some("Alt+Shift+5")),
    uic!("window.workspace.captionsandgraphics", "Captions and Graphics", ["Window", "Workspaces"], Some("Alt+Shift+6")),
    uic!("window.workspace.linedscript", "Lined Script", ["Window", "Workspaces"], None),
    uic!("script.openPanel", "Open in Lined Script", [], None),
    uic!("script.findInScript", "Find in Lined Script", [], None),
    uic!("script.playTake", "Play Lined Script Take", [], None),
    uic!("script.recordMarks", "Record Lined Script Marks", [], None),
    uic!("script.addMarkAtSelection", "Add Script Mark", [], None),
    uic!("script.toggleOffscreen", "Toggle Lined Script Offscreen", [], None),
    uic!("script.applyCandleColor", "Apply Candle Color", [], None),
    uic!("script.thumbnailBack", "Lined Script Thumbnail Back", [], None),
    uic!("script.thumbnailForward", "Lined Script Thumbnail Forward", [], None),
    uic!("window.workspace.allpanels", "All Panels", ["Window", "Workspaces"], None),
    uic!("window.workspace.vertical", "Vertical", ["Window", "Workspaces"], None),
    uic!("window.workspace.reset", "Reset to Saved Layout", ["Window", "Workspaces"], Some("Alt+Shift+0")),
    uic!("window.workspace.saveChanges", "Save Changes to this Workspace", ["Window", "Workspaces"], None),
    uic!("window.workspace.saveAs", "Save as New Workspace…", ["Window", "Workspaces"], None),
    uic!("window.workspace.edit", "Edit Workspaces…", ["Window", "Workspaces"], None),
    uic!("tool.selection", "Selection Tool", [], Some("V")),
    uic!("tool.trackSelectForward", "Track Select Forward Tool", [], Some("A")),
    uic!("tool.trackSelectBackward", "Track Select Backward Tool", [], Some("Shift+A")),
    uic!("tool.ripple", "Ripple Edit Tool", [], Some("B")),
    uic!("tool.rolling", "Rolling Edit Tool", [], Some("N")),
    uic!("tool.rateStretch", "Rate Stretch Tool", [], Some("R")),
    uic!("tool.remix", "Remix Tool", [], None),
    uic!("tool.razor", "Razor Tool", [], Some("C")),
    uic!("tool.slip", "Slip Tool", [], Some("Y")),
    uic!("tool.slide", "Slide Tool", [], Some("U")),
    uic!("tool.pen", "Pen Tool", [], Some("P")),
    uic!("tool.rectangle", "Rectangle Tool", [], None),
    uic!("tool.ellipse", "Ellipse Tool", [], None),
    uic!("tool.hand", "Hand Tool", [], Some("H")),
    uic!("tool.zoom", "Zoom Tool", [], Some("Z")),
    uic!("tool.type", "Type Tool", [], Some("T")),
    uic!("tool.verticalType", "Vertical Type Tool", [], None),
    uic!("mode.home", "Home", [], None),
    uic!("mode.import", "Import", [], None),
    uic!("mode.edit", "Edit", [], None),
    uic!("mode.export", "Export", ["File", "Export"], Some("Cmd+M")),
    uic!("help.discord", "Join the ArtCraft Discord…", ["Help"], None),
    uic!("help.website", "ArtCraft Website", ["Help"], None),
    uic!("help.appPage", "FilmCraft on getartcraft.com", ["Help"], None),
    uic!("help.github", "FilmCraft on GitHub", ["Help"], None),
    uic!("help.reportIssue", "Report an Issue…", ["Help"], None),
    uic!("help.revealLogFiles", "Reveal Log Files…", ["Help"], None),
    uic!("help.systemInfo", "System Info…", ["Help"], None),
    uic!("help.systemCompatibilityReport", "System Compatibility Report…", ["Help"], None),
    uic!("app.checkForUpdates", "Check for Updates…", ["Help"], None),
    uic!("app.about", "About FilmCraft", ["Help"], None),
    uic!("app.keyboardShortcuts", "Keyboard Shortcuts…", ["Edit"], Some("Cmd+Alt+K")),
    uic!("app.settings.general", "General…", ["Edit", "Preferences"], Some("Cmd+,")),
    uic!("app.settings.appearance", "Appearance…", ["Edit", "Preferences"], None),
    uic!("app.settings.audio", "Audio…", ["Edit", "Preferences"], None),
    uic!("app.settings.audioHardware", "Audio Hardware…", ["Edit", "Preferences"], None),
    uic!("app.settings.autoSave", "Auto Save…", ["Edit", "Preferences"], None),
    uic!("app.settings.color", "Color…", ["Edit", "Preferences"], None),
    uic!("app.settings.graphics", "Graphics…", ["Edit", "Preferences"], None),
    uic!("app.settings.labels", "Labels…", ["Edit", "Preferences"], None),
    uic!("app.settings.media", "Media…", ["Edit", "Preferences"], None),
    uic!("app.settings.mediaAnalysis", "Media Analysis & Transcription…", ["Edit", "Preferences"], None),
    uic!("app.settings.mediaCache", "Media Cache…", ["Edit", "Preferences"], None),
    uic!("app.settings.memory", "Memory…", ["Edit", "Preferences"], None),
    uic!("app.settings.playback", "Playback…", ["Edit", "Preferences"], None),
    uic!("app.settings.plugins", "Plugins…", ["Edit", "Preferences"], None),
    uic!("app.settings.timeline", "Timeline…", ["Edit", "Preferences"], None),
    uic!("app.settings.trim", "Trim…", ["Edit", "Preferences"], None),
];

/// The interface languages by their command ids, which scripts and saved shortcuts keep using.
pub(crate) const LANGUAGE_IDS: &[(&str, &str)] = &[
    ("app.language.english", "en"),
    ("app.language.japanese", "ja"),
    ("app.language.spanish", "es"),
    ("app.language.portuguese", "pt-br"),
    ("app.language.ukrainian", "uk"),
    ("app.language.chinese", "zh-cn"),
    #[cfg(not(target_arch = "wasm32"))]
    ("app.language.traditionalChinese", "zh-tw"),
    ("app.language.german", "de"),
    ("app.language.russian", "ru"),
    ("app.language.french", "fr"),
    ("app.language.indonesian", "id"),
    ("app.language.italian", "it"),
    ("app.language.bosnian", "bs"),
    ("app.language.korean", "ko"),
    ("app.language.hindi", "hi"),
    ("app.language.czech", "cs"),
    ("app.language.polish", "pl"),
    ("app.language.swedish", "sv"),
    ("app.language.turkish", "tr"),
];

pub(crate) fn panel_menu_label(p: PanelKind) -> &'static str {
    match p {
        PanelKind::Script => "Lined Script",
        _ => p.title(),
    }
}

pub fn panel_command_id(p: PanelKind) -> String {
    format!("window.panel.{}", p.id())
}

/// Explicit monitor parameters override keyboard focus.
pub fn targets_source(app: &FilmcraftApp, params: &Value) -> bool {
    match params.get("monitor").and_then(Value::as_str) {
        Some("source") => true,
        Some(_) => false,
        None => app.ui.mode != Mode::Export && app.ui.focused == PanelKind::Source,
    }
}

/// Add Marker (or an Add Colored Marker command) from a key, a button or a menu, on a marker's
/// frame, opens that marker's Edit Marker dialog instead of stacking a second marker there.
/// `markers.add` sent through `engine.execute` always adds, so scripts and agents get the marker
/// they ask for.
fn open_marker_at_playhead(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Value> {
    let color_command = filmcraft_engine::marker_color_commands::color_of(id).is_some();
    if id != "markers.add" && !color_command {
        return None;
    }
    // a color command refuses a `color` of its own: let the engine say so
    if color_command && params.get("color").is_some_and(|c| !c.is_null()) {
        return None;
    }
    let mut params = params.clone();
    if params.get("target").is_none() && targets_source(app, &params) {
        params.as_object_mut()?.insert("target".into(), json!("source"));
    }
    let marker = crate::panels::marker_properties::open_at_playhead(app, ctx, &params)?;
    Some(json!({"dialog": "editMarker", "marker": marker}))
}

/// Run the command `id`: the one entry point of menus, shortcuts and the control channel.
pub fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: Value) -> Result<Value, String> {
    invoke_with_paste(app, ctx, id, params, None)
}

/// The one route chain for every command: `save_prompts::route`, `menu_commands::route`,
/// `clip_dialogs::route`, `menu_dialogs::route`, `media_browser::route`, `graphics_templates::route`,
/// then the area arms and the engine. `pasted` is the clipboard content a paste fired with.
pub fn invoke_with_paste(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    id: &str,
    params: Value,
    pasted: Option<craft::ui::runtime::commands::ClipContent>,
) -> Result<Value, String> {
    route(app, ctx, id, params, pasted)
}

/// The key a focused text field takes for the Edit command `id`, which [`route`] hands it: Undo, Redo, Cut and
/// Copy. Select All and Paste have their own routes.
fn text_field_chord(id: &str) -> Option<craft::keymap::Chord> {
    use craft::keymap::{Chord, Key, Mods};
    Some(match id {
        "edit.undo" => Chord::new(Mods::CMD, Key::Z),
        "edit.redo" => Chord::new(Mods { shift: true, ..Mods::CMD }, Key::Z),
        "edit.cut" => Chord::new(Mods::CMD, Key::X),
        "edit.copy" => Chord::new(Mods::CMD, Key::C),
        _ => return None,
    })
}

/// The selected clips, in selection order, each with its link before a `clip.link`.
fn selected_links(app: &FilmcraftApp) -> Vec<(ClipId, Option<u64>)> {
    let Some(seq) = app.session.active_sequence() else { return Vec::new() };
    app.session.state.selection.iter().map(|c| (*c, seq.find_item(*c).and_then(|(_, i)| i.link))).collect()
}

/// Unlink from a menu or a shortcut (#220, #1296): the clips were selected together because they
/// were linked, so after the unlink only the first selected clip of each link stays selected,
/// with any unlinked clip that was selected too. That is the clip that was clicked (linked
/// selection adds its partners after it), so the break shows and a drag moves it alone. The
/// command itself leaves the selection alone, for scripts and agents (`engine.execute`).
fn keep_one_clip_per_broken_link(app: &mut FilmcraftApp, before: &[(ClipId, Option<u64>)]) {
    let (mut links, mut keep) = (Vec::new(), Vec::new());
    for (clip, link) in before {
        if let Some(l) = link {
            if links.contains(l) {
                continue;
            }
            links.push(*l);
        }
        keep.push(*clip);
    }
    select_clips_exactly(app, &keep);
}

/// After an Unlink, make `keep` the clip selection without linked selection (a partner that shares
/// a group would come back) and without touching the selected captions (replacing the selection
/// would clear them): deselect the other clips and add any of `keep` not yet selected.
fn select_clips_exactly(app: &mut FilmcraftApp, keep: &[ClipId]) {
    let ids = |v: Vec<ClipId>| v.into_iter().map(|c| c.0).collect::<Vec<_>>();
    let selected = app.session.state.selection.clone();
    let off = ids(selected.iter().copied().filter(|c| !keep.contains(c)).collect());
    let on = ids(keep.iter().copied().filter(|c| !selected.contains(c)).collect());
    let mut steps = Vec::new();
    if !off.is_empty() {
        steps.push(json!({"clips": off, "toggle": true, "linked": false}));
    }
    if !on.is_empty() {
        steps.push(json!({"clips": on, "add": true, "linked": false}));
    }
    for p in steps {
        if let Err(e) = app.session.execute("timeline.select", p) {
            app.ui.status = e.to_string();
            return;
        }
    }
}

/// Export owns the transport even if Source had focus before changing workspaces.
fn export_preview_command<'a>(app: &FilmcraftApp, id: &'a str, params: &Value) -> Option<&'a str> {
    if id.starts_with("export.preview.") {
        return Some(id);
    }
    if app.ui.mode != Mode::Export || params.get("monitor").is_some_and(|monitor| !monitor.is_null()) {
        return None;
    }
    match id {
        "playback.toggle" => Some("export.preview.toggle"),
        "playhead.stepBack" => Some("export.preview.stepBack"),
        "playhead.stepForward" => Some("export.preview.stepForward"),
        "markers.goToIn" => Some("export.preview.first"),
        "markers.goToOut" => Some("export.preview.last"),
        _ => None,
    }
}

/// Execute a UI or engine command by id.
pub fn invoke_command(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: Value) -> Result<Value, String> {
    route(app, ctx, id, params, None)
}

/// The generation of the command catalog: it moves with the shortcuts and the interface language.
pub(crate) fn catalog_generation(app: &FilmcraftApp) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    app.session.shortcuts.revision().hash(&mut hash);
    crate::i18n::generation().hash(&mut hash);
    for id in &app.session.state.source_history {
        id.0.hash(&mut hash);
        app.session.project.item(*id).map(|item| &item.name).hash(&mut hash);
    }
    hash.finish()
}

/// The one command catalog: ids, labels, menu paths and kinds from the menu tables, bindings and
/// scopes from the shortcuts catalog; its revision moves with the shortcuts and the language.
pub(crate) fn catalog(app: &FilmcraftApp) -> Result<craft::ui::runtime::commands::AppCatalog, craft::ui::runtime::commands::CommandDefError> {
    use craft::keymap::{CommandDef, CommandRef, Scope};
    use craft::ui::runtime::commands::{AppCatalog, TypingRule};
    let mut defs = app.session.shortcuts.catalog();
    let mut known: std::collections::HashSet<String> = defs.iter().map(|d| d.command.id.clone()).collect();
    let tables = || {
        let engine = filmcraft_engine::command_specs().iter().map(|c| (c.id, c.menu));
        engine.chain(UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS).map(|c| (c.id, c.menu)))
    };
    let paths: std::collections::HashMap<&str, &[&str]> = tables().filter(|(_, menu)| !menu.is_empty()).collect();
    for def in &mut defs {
        if def.paths.is_empty()
            && let Some(menu) = paths.get(def.command.id.as_str())
        {
            def.paths = vec![menu.iter().map(|s| (*s).to_string()).collect()];
        }
    }
    // A tool's command carries the tool's glyph, which the Tools panel shows; most tools are in the
    // shortcuts catalog already, the rest are added here.
    for tool in Tool::ALL {
        let id = tool.command_id();
        let icon = tool.icon().name().to_owned();
        match defs.iter_mut().find(|def| def.command.id == id) {
            Some(def) => def.icon = Some(icon.into()),
            None => {
                known.insert(id.to_string());
                defs.push(CommandDef::new(CommandRef::new(id), tool.label(), Scope::app()).with_icon(icon));
            }
        }
    }
    for &(id, label) in crate::panels::media_browser::COMMANDS {
        if known.insert(id.to_string()) {
            defs.push(CommandDef::new(CommandRef::new(id), label, Scope::app()));
        }
    }
    // a panel's engine commands that take a file or a range, which no key can bind, so the shortcuts catalog leaves
    // them out; without a definition the panel would show the command's id
    let caption_tools = crate::panels::text::CAPTION_GLYPHS.iter().map(|(id, _)| id);
    for &id in crate::panels::lumetri::PANEL_COMMANDS.iter().chain(crate::panels::text::PANEL_COMMANDS).chain(caption_tools) {
        if let Some(spec) = filmcraft_engine::find_command(id)
            && known.insert(id.to_string())
        {
            defs.push(CommandDef::new(CommandRef::new(id), spec.label, Scope::app()));
        }
    }
    // the transcript strip and the captions tool row show their commands as production's glyphs
    for &(id, icon) in crate::panels::text::TRANSCRIPT_GLYPHS.iter().chain(crate::panels::text::CAPTION_GLYPHS) {
        if let Some(def) = defs.iter_mut().find(|def| def.command.id == id) {
            def.icon = Some(icon.into());
        }
    }
    // A command shows its label in the interface language wherever the catalog supplies it (a panel's command button,
    // the palette, the shortcuts list), as the menus do; the English label stays an alias, so a search in English
    // still finds it. The source history's item names are the user's own and stay as they are.
    for def in &mut defs {
        let shown = crate::i18n::I18N.t(crate::i18n::lang(), &def.label).to_string();
        if shown != def.label {
            let english = std::mem::replace(&mut def.label, shown);
            def.aliases.push(english);
        }
    }
    for id in &app.session.state.source_history {
        if let Some(item) = app.session.project.item(*id) {
            defs.push(CommandDef::new(CommandRef::with_params("source.open", json!({"item": id.0, "ifDifferent": true})), item.name.clone(), Scope::app()));
        }
    }
    // The monitors' Zoom In keeps Cmd+= alone: the layout reads `+` as `=` too, so Cmd+Plus still zooms a focused
    // monitor, and a focused panel's own Cmd+= (the Timeline's Increase Video Tracks Height) takes Cmd+Plus as it
    // takes Cmd+=. A Cmd+Plus binding of its own outranked that panel's Cmd+= from the monitor last focused (#2253).
    let zoom_in = craft::keymap::CommandRef::from(craft::ui::canvas::ViewCommands::ZoomIn).id;
    let cmd_equals = craft::keymap::Binding::new(craft::keymap::Chord::new(craft::keymap::Mods::CMD, craft::keymap::Key::Equals));
    Ok(AppCatalog::new(defs, catalog_generation(app))?.typing_rule(TypingRule::PlainKeysWait).replace_defaults(zoom_in, vec![cmd_equals]))
}

/// Whether a focused text field or the graphic text editor takes the Edit command `id` itself, so
/// the native menu keeps it enabled whatever the project allows (#1953).
pub(crate) fn text_keeps_enabled(id: &str, field: bool) -> bool {
    if field {
        matches!(id, "edit.clear" | "edit.copy" | "edit.cut" | "edit.paste" | "edit.undo" | "edit.redo" | "edit.selectAll")
    } else {
        matches!(id, "edit.copy" | "edit.cut" | "edit.paste" | "edit.selectAll")
    }
}

/// Whether the command `id` can run now, and its check mark when it is a toggle or a choice.
pub(crate) fn state_of(app: &FilmcraftApp, id: &str) -> (bool, Option<bool>) {
    let st = &app.session.state;
    let timeline = &app.ui.timeline;
    let checked = match id {
        "sequence.snap" => Some(st.snapping),
        "sequence.linkedSelection" => Some(st.linked_selection),
        "sequence.selectionFollowsPlayhead" => Some(st.selection_follows_playhead),
        "sequence.showThroughEdits" => Some(st.show_through_edits),
        "markers.rippleSequenceMarkers" => Some(st.ripple_sequence_markers),
        "markers.copyPasteIncludesSequenceMarkers" => Some(st.copy_paste_sequence_markers),
        "clip.multicamEnable" => Some(multicam_enabled(&app.session)),
        "mixer.meterInputOnly" => Some(app.ui.mixer_meter_input_only),
        "timeline.videoThumbnails" => Some(timeline.show_thumbnails),
        "timeline.audioWaveforms" => Some(timeline.show_waveforms),
        "timeline.videoNames" => Some(timeline.show_video_names),
        "timeline.audioNames" => Some(timeline.show_audio_names),
        _ if id.starts_with("view.") => crate::panels::monitor_view::checked(app, id).or(crate::panels::menu_commands::checked(app, id)),
        // Window ▸ <panel>: checked while the panel is open
        _ if id.starts_with("window.panel.") => id.strip_prefix("window.panel.").and_then(PanelKind::from_name).map(|p| app.ui.dock.contains(&p)),
        _ => None,
    };
    let enabled = match id {
        // With no project open, only what starts, opens or fills one runs (the empty project takes media dropped or
        // imported onto Home), with the app's settings and help.
        _ if !app.project_open() && !runs_without_project(id) => false,
        // the one source the Text panel's action, the menu and the control channel read
        "transcript.generate" => crate::panels::text::transcript::filmcraft_speech_available(app),
        // the clip the Color Grading panel shows, with its grade on: what Export .cube… exports
        "lumetri.exportCube" => crate::panels::lumetri::graded_clip(app).is_some(),
        "file.clearRecent" => !app.session.prefs.general.recent_projects.is_empty(),
        _ if id.starts_with("view.") => crate::panels::monitor_view::enabled(app, id),
        // The Script panel copies its selected rows as a section and pastes text or a section (`route`); the engine's
        // clipboard says nothing about either.
        // The Project panel copies, cuts, pastes and clears its own items, whatever the Timeline has selected.
        "edit.copy" | "edit.cut" if matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_)) => !st.project_selection.is_empty(),
        "edit.paste" if matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_)) => true,
        "edit.clear" if matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_)) => {
            !st.project_selection.is_empty() || app.ui.project_panel.selected_bin.is_some()
        }
        "edit.copy" if app.ui.focused == PanelKind::Script => app.ui.script.selected_lines.is_some(),
        "edit.paste" if app.ui.focused == PanelKind::Script => true,
        // Help's practice has its own history, and its example clip is no project clip.
        "edit.undo" | "edit.redo" if app.ui.focused == PanelKind::Script && crate::panels::script::history_enabled(app, id).is_some() => {
            crate::panels::script::history_enabled(app, id).unwrap_or(false)
        }
        "source.insert" | "source.overwrite" if crate::panels::script::example_visible(app) => false,
        _ if filmcraft_engine::find_command(id).is_some() => app.session.is_enabled(id),
        _ => true,
    };
    (enabled, checked)
}

/// Checkmark of Clip ▸ Multi-Camera ▸ Enable (#4642): the selected nested sequence clips (with
/// their linked clips) are all enabled multi-camera clips, as in the Timeline's clip menu.
fn multicam_enabled(session: &filmcraft_engine::Session) -> bool {
    let Some(q) = session.active_sequence() else { return false };
    let clips = filmcraft_engine::commands::with_links(session, &session.state.selection);
    let mut nests = clips.iter().filter_map(|c| q.find_item(*c)).map(|(_, it)| it).filter(|it| session.project.sequence(it.item).is_some()).peekable();
    nests.peek().is_some() && nests.all(|it| it.multicam.is_some_and(|m| m.enabled))
}

/// The enabled, checked and toggle state of every command, including `mixer.meterInputOnly` and
/// the Media Browser's commands.
pub(crate) fn command_states(app: &FilmcraftApp) -> craft::ui::runtime::commands::CommandStates {
    use craft::keymap::CommandRef;
    use craft::ui::runtime::commands::{CommandState, CommandStates};
    let mut states = CommandStates::new();
    let ids = filmcraft_engine::command_specs()
        .iter()
        .map(|c| c.id)
        .chain(UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS).map(|c| c.id))
        .chain(["mixer.meterInputOnly"]);
    for id in ids {
        let (enabled, checked) = state_of(app, id);
        let mut state = CommandState::new().enabled(enabled);
        if let Some(on) = checked {
            state = state.checked(on);
        }
        states.set(CommandRef::new(id), state);
    }
    crate::panels::media_browser::command_states(app, &mut states);
    crate::panels::project::command_states(app, &mut states);
    for id in &app.session.state.source_history {
        if app.session.project.item(*id).is_some() {
            let command = CommandRef::with_params("source.open", json!({"item": id.0, "ifDifferent": true}));
            states.set(command, CommandState::new().enabled(true).checked(app.session.state.source_item == Some(*id)));
        }
    }
    states
}

/// The interface language `language`, saved as `pref` (`"system"` for Automatic).
fn set_language(app: &mut FilmcraftApp, ctx: &egui::Context, code: &str, pref: &str) -> Result<Value, String> {
    // The Taiwan face is selected with the new language, so coverage of the current fonts cannot
    // decide whether it will work. Use the same installation and fallback as Settings. A web font
    // the host can still fetch is not a refusal: `apply_language` requests it.
    let fetchable = crate::i18n::needs_web_font(app, code);
    if code != "zh-tw" && !fetchable && !crate::appearance::covers_language(ctx, code) {
        if code == "hi" {
            let message =
                tl!("no Hindi font is installed on this system (for example Nirmala UI or Noto Sans Devanagari); the interface language is unchanged");
            return Err(message.into());
        }
        return Err(format!("no installed font covers the language `{code}`; the interface stays in English"));
    }
    // The preference is updated in memory before it is written, so a failed write (read-only
    // or full disk) still switches the interface; it only can't be remembered for next time.
    let saved = app.session.execute("prefs.set", json!({"key": "general.interfaceLanguage", "value": pref}));
    // Installs the fonts, the coverage fallback and the language.
    crate::i18n::apply_language(app, ctx, code);
    ctx.request_repaint();
    if code == "zh-tw" && app.ui.language != code {
        let status = app.ui.status.clone();
        return Err(match saved {
            Ok(_) => status,
            Err(e) => tlf!("{status} The language preference could not be saved: {e}", status, e),
        });
    }
    if let Err(e) = saved {
        app.ui.status = tlf!("The language changed but could not be saved: {e}", e);
    }
    if crate::i18n::web_font_pending(app) {
        // The language is not shown yet: report the request rather than the old language as a switch.
        return Ok(json!({"loadingLanguage": code}));
    }
    Ok(json!(app.ui.language))
}

/// The saved theme name whose theme and mode are `id` in `dark`.
fn saved_theme(id: &craft::theme::ThemeId, dark: bool) -> Option<&'static str> {
    let mode = if dark { craft::theme::Mode::Dark } else { craft::theme::Mode::Light };
    crate::appearance::COLOR_THEMES.iter().map(|(_, saved, _)| *saved).find(|saved| crate::appearance::theme_for(saved) == (id.clone(), mode))
}

/// The Lined Script's hold on Source (#5364): a take's Play or Record pass, and Help's private example monitor. Gives
/// the result of a command it ran; `None` leaves the command to `route`, with `params` aimed at Source while a pass runs.
fn route_script_transport(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &mut Value) -> Option<Result<Value, String>> {
    // A take's Play or Record pass owns Source's transport: Space in the Lined Script stops or restarts that pass.
    if id == "playback.toggle"
        && params.get("monitor").is_none()
        && app.ui.focused == PanelKind::Script
        && crate::panels::script::active_screening(app).is_some()
    {
        params["monitor"] = json!("source");
    }
    if matches!(id, "script.playTake" | "script.recordMarks") {
        return Some(crate::panels::script::toggle_screening(app, ctx, id == "script.recordMarks"));
    }
    // Help's example clip in Source is no project clip: it neither inserts nor overwrites, and Source's transport,
    // playhead and marks act on its private monitor.
    if matches!(id, "source.insert" | "source.overwrite") && crate::panels::script::example_visible(app) {
        return Some(Err(tl!("Open a project clip in Source to insert or overwrite.").into()));
    }
    let source_target = targets_source(app, params);
    let source_marker =
        filmcraft_engine::source_monitor::source_command(id) && params.get("target").and_then(Value::as_str).map_or(source_target, |target| target == "source");
    let example_transport = id.starts_with("source.playback.")
        || id == "source.setPlayhead"
        || source_marker
        || (source_target && (id.starts_with("playback.") || id.starts_with("playhead.")));
    if !example_transport {
        return None;
    }
    let params = params.clone();
    crate::panels::script::with_example_monitor(app, |preview| invoke_command(preview, ctx, id, params))
}

/// The interface's Transcribe runs in the background, with progress and Cancel in the Transcript tab; agents and
/// scripts (`engine.execute`) keep waiting for it unless they ask otherwise.
fn in_background(id: &str, params: &mut Value) {
    if id != "transcript.generate" || params.get("wait").is_some() {
        return;
    }
    if params.is_null() {
        *params = json!({});
    }
    if let Some(m) = params.as_object_mut() {
        m.insert("wait".into(), json!(false));
    }
}

/// The commands that run while no project is open (the launch screen): starting or opening a project, adding media
/// (which makes the empty project a project), the recent and recovered projects, and the app's settings, appearance,
/// shortcuts, queries and help. Every other command acts on a project.
pub(crate) fn runs_without_project(id: &str) -> bool {
    const FILE: [&str; 18] = [
        "file.newProject",
        "file.newProjectFromTemplate",
        "file.templates",
        "file.open",
        "file.openDemoProject",
        "file.recentProjects",
        "file.removeRecent",
        "file.clearRecent",
        "file.recover",
        "file.recoveryList",
        "file.discardRecovery",
        "file.listAutoSaves",
        "file.autoSaveStatus",
        "file.import",
        "file.importFromMediaBrowser",
        "file.importImageSequence",
        "file.importDemoFootage",
        "file.importAaf",
    ];
    const PREFIXES: [&str; 13] = [
        "file.openRecent.",
        "app.",
        "help.",
        "prefs.",
        "shortcuts.",
        "jobs.",
        "perf.",
        "events.",
        "view.theme.",
        "view.appearanceMode.",
        "view.interfaceZoom",
        "view.resetInterfaceZoom",
        "labels.",
    ];
    FILE.contains(&id)
        || matches!(id, "mode.home" | "home.hideDemoProject" | "command.list" | "state.inspect" | "fonts.list")
        || PREFIXES.iter().any(|p| id.starts_with(p))
}

fn route(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    id: &str,
    params: Value,
    pasted: Option<craft::ui::runtime::commands::ClipContent>,
) -> Result<Value, String> {
    // The menus show a project's commands disabled with no project open; a shortcut or a click that still names one
    // is answered, not run on the empty project in its place. An explicit `engine.execute` runs on it, and the edit
    // commands a focused text field takes (a Settings field) reach the field.
    let for_text_field = ctx.text_edit_focused() && (text_field_chord(id).is_some() || matches!(id, "edit.selectAll" | "edit.paste"));
    if !app.engine_call && !app.project_open() && !runs_without_project(id) && !for_text_field {
        return Err(tl!("Open or start a project first.").into());
    }
    one_theme_choice(id, &params)?;
    let result = route_command(app, ctx, id, params, pasted);
    // Closing the project shows Home with no project open; a save prompt does the same once it is answered.
    if matches!(id, "file.closeProject" | "file.closeAllProjects") && result.as_ref().is_ok_and(|reply| reply.get("dialog").is_none()) {
        app.show_home_without_project();
    }
    result
}

/// Refuses a theme command whose `params` make more than one choice.
fn one_theme_choice(id: &str, params: &Value) -> Result<(), String> {
    let given = |keys: &[&str]| keys.iter().any(|key| params.get(*key).is_some());
    let choices = [given(&["mode"]), given(&["action"]), given(&["theme", "dark"])];
    if id == craft::menu::THEME_COMMAND && choices.into_iter().filter(|given| *given).count() > 1 {
        return Err(format!("`{id}` takes `mode` or `theme` with `dark`: give one of them"));
    }
    Ok(())
}

fn route_command(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    id: &str,
    mut params: Value,
    pasted: Option<craft::ui::runtime::commands::ClipContent>,
) -> Result<Value, String> {
    app.ui.script.sync_project(&app.session.project_instance, &app.session.state.script_tabs);
    app.ui.project_panel.sync_project(&app.session.project_instance);
    if let Some(command) = export_preview_command(app, id, &params) {
        return crate::panels::export_mode::preview_command(app, command, &params);
    }
    if let Some(result) = route_script_transport(app, ctx, id, &mut params) {
        return result;
    }
    if !app.engine_call
        && let Some(reply) = open_marker_at_playhead(app, ctx, id, &params)
    {
        return Ok(reply);
    }
    if id == "script.openPanel" {
        let item = params.get("item").and_then(Value::as_u64).ok_or("script.openPanel needs an item")?;
        if app.session.project.item(filmcraft_project::ItemId(item)).and_then(|item| item.as_script()).is_none() {
            return Err("that project item is not a script".into());
        }
        crate::panels::script::activate_tab(app, Some(item));
        app.show_panel(PanelKind::Script);
        return Ok(json!({"item": item}));
    }
    if id == "script.findInScript" {
        let source =
            params.get("item").and_then(Value::as_u64).or_else(|| app.session.state.project_selection.first().map(|id| id.0)).ok_or("select a project clip")?;
        return crate::panels::script::find_source(app, filmcraft_project::ItemId(source));
    }
    if id == "script.addMarkAtSelection" {
        return crate::panels::script::add_mark_at_selection(app);
    }
    if id == "script.toggleOffscreen" {
        return crate::panels::script::toggle_offscreen_selection(app);
    }
    if id == "script.applyCandleColor" {
        return crate::panels::script::apply_candle_color(app);
    }
    if app.ui.focused == PanelKind::Script && id == "edit.clear" && params.as_object().is_none_or(|map| map.is_empty()) && !ctx.text_edit_focused() {
        return crate::panels::script::delete_selection(app);
    }
    if matches!(id, "script.thumbnailBack" | "script.thumbnailForward") {
        return crate::panels::script::shuttle_thumbnail(app, ctx, if id == "script.thumbnailBack" { -1 } else { 1 });
    }
    // A Script row paste that split the row into several is the panel's to undo, even with the row's editor still
    // holding the keyboard: the field's own undo would only take back its last keystrokes.
    if app.ui.focused == PanelKind::Script && id == "edit.undo" && crate::panels::script::has_text_paste_undo(app) {
        return crate::panels::script::undo_text_paste(app);
    }
    // Undo, Redo, Cut and Copy while a text field holds the keyboard edit the field, as its own keys do: the menu's
    // click and an automation client's invoke reach the field, not the panel or project behind it. An explicit
    // `engine.execute` keeps the engine's.
    if !app.engine_call
        && ctx.text_edit_focused()
        && let Some(chord) = text_field_chord(id)
    {
        let host = craft::ui::runtime::windows::WindowHost::of(ctx);
        host.key_equivalent(host.key_window(), craft::ui::runtime::windows::KeyEquivalent::Tap(chord));
        ctx.request_repaint();
        return Ok(Value::Null);
    }
    // Undo and Redo from a menu or a key undo Help's practice edits while Help shows, never the project's.
    if !app.engine_call && app.ui.focused == PanelKind::Script && crate::panels::script::history_enabled(app, id).is_some() {
        return crate::panels::script::execute(app, id, params);
    }
    if app.ui.focused == PanelKind::Script && params.as_object().is_none_or(|map| map.is_empty()) && matches!(id, "edit.copy" | "edit.paste") {
        // An open row or label editor pastes its own text (its Copy is the text field's, above): the menu's click and
        // an automation client's invoke reach the field, not the panel behind it. Paste is the framework's edit command,
        // which asks the platform for the clipboard and hands the field its content; a ⌘V press alone carries none.
        // A paste the board gives back with content (no field took it) pastes below.
        if ctx.text_edit_focused() && pasted.is_none() {
            use craft::ui::runtime::commands::{EditCommands, FireSource, fire};
            if !fire(ctx, EditCommands::Paste, FireSource::Menu) {
                return Err("the focused field cannot paste now".into());
            }
            return Ok(Value::Null);
        }
        if id == "edit.copy" {
            let result = crate::panels::script::copy_paste_section(app, true)?;
            if let Some(text) = crate::panels::script::copied_plain_text(app) {
                ctx.copy_text(text);
            }
            return Ok(result);
        }
        let text = pasted
            .as_ref()
            .and_then(|p| p.text.as_deref())
            .map(str::to_owned)
            .or_else(|| craft::ui::runtime::commands::ClipboardHandle::of(ctx).read_text().ok().flatten());
        if let Some(text) = text {
            return crate::panels::script::paste_plain_text(app, &text);
        }
        if app.ui.script.section_clipboard.is_some() {
            return crate::panels::script::copy_paste_section(app, false);
        }
        return Ok(Value::Null);
    }
    // Select All while a text field holds the keyboard selects the field's text, as its own ⌘A
    // does: the menu's click and an automation client's invoke reach the field, not the panel
    // behind it.
    if id == "edit.selectAll" && ctx.text_edit_focused() {
        let host = craft::ui::runtime::windows::WindowHost::of(ctx);
        let chord = craft::keymap::Chord::new(craft::keymap::Mods::CMD, craft::keymap::Key::A);
        host.key_equivalent(host.key_window(), craft::ui::runtime::windows::KeyEquivalent::Tap(chord));
        ctx.request_repaint();
        return Ok(Value::Null);
    }
    // Export keeps the last Edit panel's focus for the return trip. With no
    // text field taking Select All, don't pass it on to that hidden panel.
    if !app.engine_call && app.ui.mode == Mode::Export && id == "edit.selectAll" {
        return Ok(Value::Null);
    }
    // Select All / Deselect All act on the Project panel's items when it has focus (#168), only
    // what the shown bin lists (#456). Here and not in the key handling: on macOS the native menu
    // takes Cmd+A once Select All is enabled (a sequence is open) and sends the id here (#1752).
    // A focused bin panel is a Project panel of its own bin.
    let project_focused = matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_));
    if project_focused && id == "edit.selectAll" {
        let (cmd, params) = crate::panels::project::select_all_command(app);
        return invoke(app, ctx, &cmd, params);
    }
    if project_focused && id == "edit.deselectAll" {
        return invoke(app, ctx, "project.deselectAll", params);
    }
    // Copy, Cut and Clear follow the focused Project panel too, never the Timeline's clips (#168). Here
    // because macOS hands the Edit menu's key equivalents to the native menu before the panel sees a key.
    // Paste is routed below, after files on the system clipboard have had their turn. An explicit target
    // (clips, items) is a request for that target and stays as given.
    if let Some(result) = project_edit_command(app, ctx, id, &params) {
        return result;
    }
    if id == "edit.selectAll" && crate::panels::effect_controls::select_all_keyframes(app) {
        return Ok(Value::Null);
    }
    if id == "edit.undo" && crate::panels::masks::pen_undo(app) {
        return Ok(Value::Null);
    }
    // Insert / Overwrite of a first clip that doesn't match the empty sequence: the Clip Mismatch
    // Warning asks first, from a menu (`engine.execute` keeps the sequence settings, #1540)
    if !app.engine_call && matches!(id, "source.insert" | "source.overwrite") && crate::panels::clip_mismatch::ask(app, ctx, id, &params) {
        return Ok(json!({"dialog": "clipMismatch"}));
    }
    // From a menu, a shortcut or `ui.menu.invoke`, a command without parameters opens the dialog
    // that asks for them. From the control channel's `engine.execute` it does not (#1540): an agent
    // can neither see nor close a dialog, so the engine command runs with what was given, and
    // Sequence Settings… answers the settings it would have shown.
    let menu = !app.engine_call;
    if !menu && id == "sequence.settings" && (params.is_null() || params.as_object().is_some_and(|m| m.is_empty())) {
        filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
        let seq = app.session.execute("sequence.inspect", json!({})).map_err(|e| e.to_string())?;
        return Ok(json!({"settings": seq["settings"]}));
    }
    // Create items and import from the Media Browser into the shown Project bin. An explicit
    // `bin`, including null for the project root, takes precedence.
    if matches!(
        id,
        "file.newAdjustmentLayer"
            | "file.newBarsAndTone"
            | "file.newBlackVideo"
            | "file.newCountingLeader"
            | "file.newTransparentVideo"
            | "file.importFromMediaBrowser"
            | "mediaBrowser.import"
    ) && params.get("bin").is_none()
        && let Some(bin) = crate::panels::project::shown_bin(app)
        && let Some(object) = params.as_object_mut()
    {
        object.insert("bin".into(), json!(bin));
    }
    if filmcraft_engine::source_monitor::source_command(id) && targets_source(app, &params) && params.get("target").is_none() {
        let object = params.as_object_mut().ok_or("command parameters must be an object")?;
        object.insert("target".into(), json!("source"));
    }
    // The language rows of the framework menu, and the ids scripts have always used
    let as_command = craft::menu::CommandRef::with_params(id, params.clone());
    if let Some(choice) = LanguageChoice::from_command(&as_command) {
        return match choice {
            LanguageChoice::Automatic => {
                let code = crate::i18n::code(crate::i18n::system_lang(&app.hooks));
                set_language(app, ctx, code, "system")
            }
            LanguageChoice::Code(code) => {
                if !crate::i18n::LANGUAGES.iter().any(|(known, _)| *known == code) {
                    return Err(format!("unknown language `{code}`"));
                }
                set_language(app, ctx, &code, &code)
            }
            _ => Err("unknown language choice".into()),
        };
    }
    if let Some((_, code)) = LANGUAGE_IDS.iter().find(|(known, _)| *known == id) {
        return set_language(app, ctx, code, code);
    }
    if let Some(choice) = ThemeChoice::from_command(&as_command) {
        return match choice {
            ThemeChoice::NextMode => {
                crate::panels::settings::cycle_appearance(app, ctx);
                Ok(json!({"appearanceMode": app.session.prefs.appearance.appearance_mode}))
            }
            ThemeChoice::Theme { id, dark, .. } => {
                let saved = saved_theme(&id, dark).ok_or_else(|| format!("unknown theme `{}`", id.as_str()))?;
                crate::panels::settings::set_theme(app, ctx, saved);
                Ok(Value::Null)
            }
            ThemeChoice::Mode(mode) => {
                crate::panels::settings::set_mode(app, ctx, mode);
                Ok(Value::Null)
            }
            _ => Err("not a theme command FilmCraft runs: choose a theme in Settings ▸ Appearance".into()),
        };
    }
    if id == "file.exportFrame" {
        if params.get("target").is_none() {
            let source = targets_source(app, &params);
            params.as_object_mut().ok_or("command parameters must be an object")?.insert("target".into(), json!(if source { "source" } else { "program" }));
        }
        if menu && params.get("path").is_none() {
            return crate::panels::frame_export::open(app, ctx, &params);
        }
    }
    if id == "perf.stats" {
        // the engine's counters plus playback, frame workers and UI timings
        return Ok(crate::perf::stats(app));
    }
    // Close Project's and Quit's Save Project prompts are confirmations: `engine.execute` still gets them. Demo
    // Project's is only for the interface.
    if let Some(r) = crate::panels::save_prompts::route(app, ctx, id, &params, menu) {
        return r;
    }
    // New Project's form asks for what a script passes.
    if menu && id == "file.newProject" && params.as_object().is_none_or(|p| p.is_empty()) {
        return crate::panels::new_project::open(app, ctx);
    }
    if let Some(r) = crate::panels::menu_commands::route(app, ctx, id, &params, menu) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if menu && let Some(r) = crate::panels::clip_dialogs::route(app, ctx, id, &params) {
        return r;
    }
    // The dialogs answer only the menu (#1540): from `engine.execute` the command goes on to the
    // engine with the parameters given, and answers an error when it needs some. The UI commands
    // the menu-dialog route also carries (dynamic waveforms, reveal, …) answer either way.
    if menu {
        in_background(id, &mut params);
    }
    // Transcribe without the speech model asks to download it first (G19)
    if let Some(r) = crate::panels::speech_model::route(app, id, &params, menu) {
        return r;
    }
    if let Some(r) = crate::panels::menu_dialogs::route(app, ctx, id, &params, menu) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if let Some(r) = crate::panels::media_browser::route(app, ctx, id, &params) {
        return r;
    }
    if let Some(r) = crate::panels::graphics_templates::route(app, ctx, id, &params) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if let Some(result) = crate::dock_ui::route(app, ctx, id, &params) {
        return result;
    }
    if let Some(rest) = id.strip_prefix("window.panel.") {
        let p = PanelKind::from_name(rest).ok_or_else(|| format!("unknown panel `{rest}`"))?;
        app.show_panel(p);
        return Ok(Value::Null);
    }
    if id == "window.restoreWorkspace" {
        let current = app.ui.workspace.clone();
        app.set_workspace(&current);
        return Ok(json!({"restored": current}));
    }
    if let Some(r) = crate::panels::workspaces::route(app, ctx, id, &params) {
        return r;
    }
    if let Some(t) = id.strip_prefix("tool.") {
        let tool = Tool::from_name(t).ok_or_else(|| format!("unknown tool `{t}`"))?;
        crate::panels::graphics::select_tool(app, ctx, tool);
        return Ok(json!({"tool": tool}));
    }
    if let Some(r) = crate::panels::keyboard::route(app, ctx, id, &params) {
        return r;
    }
    if !targets_source(app, &params)
        && let Some(r) = crate::panels::trim_monitor::route_transport(app, ctx, id)
    {
        return r;
    }
    if let Some(r) = crate::panels::multicam::route(app, ctx, id, &params) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if let Some(r) = crate::panels::voiceover::route(app, ctx, id, &params, menu) {
        return r;
    }
    if let Some(r) = crate::panels::misc::route_history(app, ctx, id, &params) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if let Some(r) = crate::panels::settings::route(app, id) {
        return r;
    }
    if menu && let Some(r) = crate::panels::media_dialogs::route(app, ctx, id, &params) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    if let Some(r) = crate::panels::monitor_view::route(app, ctx, id, &params) {
        if let Err(e) = &r {
            app.ui.status = e.clone();
        }
        return r;
    }
    match id {
        "playback.slowForward" | "playback.slowReverse" if targets_source(app, &params) => {
            app.shuttle_source(if id == "playback.slowForward" { 0.25 } else { -0.25 })?;
            return Ok(json!({"playing": app.source_playback.clock.playing, "speed": app.source_playback.clock.speed}));
        }
        "playback.slowForward" | "playback.slowReverse" => {
            app.play(if id == "playback.slowForward" { 0.25 } else { -0.25 });
            return Ok(json!({"speed": app.playback.speed}));
        }
        "source.playback.toggle" => {
            app.toggle_source_play()?;
            return Ok(json!({"playing": app.source_playback.clock.playing}));
        }
        "source.playback.play" => {
            app.play_source()?;
            return Ok(json!({"playing": app.source_playback.clock.playing}));
        }
        "source.playback.stop" => {
            app.stop_source();
            return Ok(Value::Null);
        }
        "playback.toggle"
            if params.get("monitor").and_then(Value::as_str) == Some("source") || (params.get("monitor").is_none() && app.ui.focused == PanelKind::Source) =>
        {
            app.toggle_source_play()?;
            return Ok(json!({"playing": app.source_playback.clock.playing}));
        }
        "playback.toggle" => {
            app.toggle_play(1.0);
            return Ok(json!({"playing": app.playback.playing}));
        }
        // L / J: pressing again in the same direction doubles the speed, up to 8×
        "playback.forward" | "playback.reverse" if targets_source(app, &params) => {
            let (clock, dir) = (&app.source_playback.clock, if id == "playback.forward" { 1.0 } else { -1.0 });
            let speed = if clock.playing && clock.speed * dir > 0.0 { (clock.speed * 2.0).clamp(-8.0, 8.0) } else { dir };
            app.shuttle_source(speed)?;
            return Ok(json!({"playing": app.source_playback.clock.playing, "speed": app.source_playback.clock.speed}));
        }
        "playhead.stepBack" | "playhead.stepForward" | "playhead.stepBack5" | "playhead.stepForward5" if targets_source(app, &params) => {
            app.stop_source();
            let item = app.session.state.source_item.ok_or("Open a Source clip first")?;
            let view = filmcraft_engine::clip_ops::source_view(&app.session, item).ok_or("Source clip is unavailable")?;
            let count = if id.ends_with('5') { i64::from(app.session.prefs.playback.step_many_frames) } else { 1 };
            let direction = if id.contains("Back") { -1 } else { 1 };
            let time = if view.rate.frame_duration().0 == 0 {
                app.session.state.source_playhead
            } else {
                let frame = view.rate.frame_at(app.session.state.source_playhead).saturating_add(count.saturating_mul(direction));
                view.rate.tick_of(frame)
            };
            return app.session.execute("source.setPlayhead", json!({"time": time.0})).map_err(|e| e.to_string());
        }
        "playback.forward" => {
            let s = if app.playback.playing && app.playback.speed > 0.0 { (app.playback.speed * 2.0).min(8.0) } else { 1.0 };
            app.play(s);
            return Ok(json!({"speed": app.playback.speed}));
        }
        "playback.reverse" => {
            let s = if app.playback.playing && app.playback.speed < 0.0 { (app.playback.speed * 2.0).max(-8.0) } else { -1.0 };
            app.play(s);
            return Ok(json!({"speed": app.playback.speed}));
        }
        "playback.stop" => {
            if targets_source(app, &params) {
                app.stop_source();
            } else {
                app.stop();
            }
            return Ok(Value::Null);
        }
        "playback.inToOut" if targets_source(app, &params) => {
            app.play_source_range(false, false)?;
            return Ok(Value::Null);
        }
        "playback.loop" if targets_source(app, &params) => {
            app.source_playback.clock.looping = !app.source_playback.clock.looping;
            return Ok(json!({"loop": app.source_playback.clock.looping}));
        }
        "playback.inToOut" => {
            let seq = app.session.active_sequence();
            let marked_out = seq.and_then(|q| q.mark_out);
            let out = seq.and_then(|q| marked_end(q.mark_out, q.settings.frame_rate));
            if let Some(i) = seq.and_then(|q| q.mark_in) {
                app.session.set_playhead(i);
            }
            app.play(1.0);
            app.playback.stop_at = out;
            app.playback.rest_at = marked_out;
            return Ok(Value::Null);
        }
        "playback.loop" => {
            app.playback.looping = !app.playback.looping;
            return Ok(json!({"loop": app.playback.looping}));
        }
        "view.zoomIn" | "view.zoomOut" | "view.zoomToSequence" => {
            use craft::timeline::ui::view::TimeCommand;
            let command = match id {
                "view.zoomIn" => TimeCommand::ZoomIn,
                "view.zoomOut" => TimeCommand::ZoomOut,
                _ => TimeCommand::Fit,
            };
            let fired = craft::ui::runtime::commands::fire(ctx, command, craft::ui::runtime::commands::FireSource::Menu);
            if !fired {
                return Err("there is no Timeline to zoom".into());
            }
            return Ok(Value::Null);
        }
        // the whole interface back to Settings ▸ Appearance ▸ UI Scale, after Ctrl+Plus or a mouse
        // mapped to page zoom scaled it (#2253)
        "view.resetInterfaceZoom" => {
            let zoom = app.reset_ui_zoom(ctx);
            return Ok(json!({"zoom": zoom}));
        }
        // egui's own interface zoom steps, as registered commands so the dispatcher owns their keys under any focus
        "view.interfaceZoomIn" | "view.interfaceZoomOut" => {
            if id == "view.interfaceZoomIn" {
                egui::gui_zoom::zoom_in(ctx);
            } else {
                egui::gui_zoom::zoom_out(ctx);
            }
            return Ok(json!({"zoom": ctx.zoom_factor()}));
        }
        "timeline.videoThumbnails" | "timeline.audioWaveforms" | "timeline.videoNames" | "timeline.audioNames" => {
            let field = match id {
                "timeline.videoThumbnails" => &mut app.ui.timeline.show_thumbnails,
                "timeline.audioWaveforms" => &mut app.ui.timeline.show_waveforms,
                "timeline.videoNames" => &mut app.ui.timeline.show_video_names,
                _ => &mut app.ui.timeline.show_audio_names,
            };
            *field = params.get("on").and_then(Value::as_bool).unwrap_or(!*field);
            return Ok(json!({"on": *field}));
        }
        // The Timeline clip menu's Link / Unlink of the selection, right-clicked on `clip`. After an Unlink only the
        // right-clicked clip stays selected (#220), so it can be dragged away from the others: not the first clip of
        // each link that Cmd+L keeps, which may be the other one (#1296). Grouped partners do not come back and the
        // selected captions stay selected.
        "timeline.linkClip" => {
            let clip = params.get("clip").and_then(Value::as_u64).map(ClipId).ok_or("timeline.linkClip needs a `clip`")?;
            let before = selected_links(app);
            let linked = app.session.execute("clip.link", json!({})).map_err(|e| e.to_string())?;
            if linked["linked"] == json!(false) {
                if before.iter().any(|(c, _)| *c == clip) {
                    select_clips_exactly(app, &[clip]);
                } else {
                    keep_one_clip_per_broken_link(app, &before);
                }
            }
            return Ok(linked);
        }
        "markers.properties" => {
            use crate::panels::marker_properties::{Owner, open_owned};
            let marker = params.get("marker").and_then(Value::as_u64).ok_or("markers.properties needs a `marker`")?;
            // The owner the caller names (a marker menu sends `target` with its `item` or `sequence`, as
            // markers.edit and markers.delete take them); the focused monitor's only without one.
            let owner = match params.get("target").and_then(Value::as_str) {
                Some("source") => params.get("item").and_then(Value::as_u64).map(Owner::Source).or_else(|| Owner::current(app, true)),
                Some("program") => params.get("sequence").and_then(Value::as_u64).map(Owner::Sequence).or_else(|| Owner::current(app, false)),
                Some(_) => return Err("target must be program or source".into()),
                None => Owner::current(app, targets_source(app, &params)),
            };
            let owner = owner.ok_or("there is no marker list to open it from")?;
            let found = owner.details(app).and_then(|d| d.3.into_iter().find(|m| m.id.0 == marker)).ok_or("no such marker")?;
            open_owned(app, ctx, &found, owner);
            // The label menu's Custom Color… opens the marker's dialog with its colour editor over it.
            if params.get("customColor").and_then(Value::as_bool) == Some(true) {
                crate::panels::marker_properties::open_color(app, ctx);
            }
            return Ok(json!({"dialog": "markerProperties"}));
        }
        "mode.home" => {
            app.ui.mode = Mode::Home;
            return Ok(Value::Null);
        }
        "mode.import" => {
            app.ui.mode = Mode::Import;
            return Ok(Value::Null);
        }
        "mode.edit" => {
            app.ui.mode = Mode::Edit;
            return Ok(Value::Null);
        }
        "mode.export" => {
            app.set_mode(Mode::Export);
            return Ok(Value::Null);
        }
        "app.checkForUpdates" => {
            let _ = crate::updates_ui::check(app);
            return Ok(serde_json::Value::Null);
        }
        "app.about" => {
            app.dialog = Some(crate::Dialog::About);
            return Ok(Value::Null);
        }
        id if crate::links::url_for(id).is_some() => {
            let url = crate::links::url_for(id).unwrap_or_default();
            crate::links::open(app, ctx, url);
            // the browser opens at the start of the next frame, which `open` asks for; a failure replaces this
            app.ui.status = tlf!("Opened {url}", url);
            return Ok(json!({"url": url}));
        }
        "help.shortcuts" | "app.keyboardShortcuts" => return crate::panels::shortcuts::open(app, ctx),
        // File ▸ Export ▸ AAF… / OMF… open their settings dialogs; with a path they export directly.
        "file.exportAaf" | "file.exportOmf" if menu && params.get("path").is_none() => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::interchange_export::open(app, ctx, id);
        }
        // File ▸ Export ▸ Captions… (and the Text panel's Export captions…) opens the caption export
        // settings (#3365); with a path it exports directly.
        "captions.export" if menu && params.get("path").is_none() => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::caption_export::open(app, ctx, &params);
        }
        // File ▸ Export ▸ Export Transcript… (and the Transcript tab's button) opens the transcript export settings;
        // with a path it exports directly.
        "transcript.export" if menu && params.get("path").is_none() => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::transcript_export::open(app, ctx, &params);
        }
        // File ▸ Export ▸ Media… opens the Export mode, like ⌘M (#382); with a path it exports directly.
        "file.exportMedia" if menu && params.get("path").is_none() => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            app.set_mode(Mode::Export);
            return Ok(json!({"mode": "export"}));
        }
        // Audio Gain from the menu or G opens the dialog; with params it applies directly.
        "clip.audioGain" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command("clip.audioGain").map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::dialogs::open_audio_gain(app, ctx);
        }
        // Colour dialogs from the menus; with params the engine command applies directly.
        "clip.interpretFootage" if menu && params.get("colorSpace").is_none() && params.get("pixelAspect").is_none() => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::color_dialogs::open_interpret(app, ctx, &params);
        }
        // Remix Properties… from the menu opens the dialog; with params it applies directly.
        "clip.remix.properties" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::remix::open(app, ctx);
        }
        // Add Tracks… from the menu opens the dialog (new tracks after the last ones, as Premiere
        // offers); with params it adds the tracks directly.
        "sequence.addTracks" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            crate::panels::track_dialogs::open_add(app, ctx);
            return Ok(json!({"dialog": "addTracks"}));
        }
        "sequence.deleteTracks" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            crate::panels::track_dialogs::open_delete(app, ctx);
            return Ok(json!({"dialog": "deleteTracks"}));
        }
        // Sequence Settings… from the menu opens the dialog; with params the engine command applies
        // them directly.
        "sequence.settings" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            crate::panels::sequence_settings::open(app, ctx);
            return Ok(json!({"dialog": "sequenceSettings"}));
        }
        // File ▸ New ▸ Sequence… (Cmd+N) opens New Sequence; with params (a clip, an agent) it
        // makes the sequence directly
        "file.newSequence" if menu && (params.as_object().is_none_or(|m| m.is_empty()) || crate::panels::project::bin_only(&params).is_some()) => {
            crate::panels::sequence_settings::open_new(app, ctx, crate::panels::project::bin_only(&params));
            return Ok(json!({"dialog": "newSequence"}));
        }
        "sequence.colorSettings" if menu && params.as_object().is_none_or(|m| m.is_empty()) => {
            filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session))?;
            return crate::panels::color_dialogs::open_sequence(app, ctx);
        }
        // New Bin from menus, shortcuts and the Project panel asks for the name (inline rename);
        // agents pass `name` to name the bin directly
        "file.newBin" if params.get("name").is_none() => {
            let r = crate::panels::project::new_bin(app, &params);
            if let Err(e) = &r {
                app.ui.status = e.clone();
            }
            return r;
        }
        // Files or an image on the system clipboard paste into the Timeline, or import into the
        // Project panel (#611). Copying clips puts their names there as text, so media copied
        // *after* them still wins; while the clipboard still holds those names, Paste of
        // cut/copied clips works (#697).
        _ if params.as_object().is_none_or(|m| m.is_empty()) && pastes_system_media(app, id) => {
            if let Some(r) = paste_into_focused_panel(app, ctx, id, pasted) {
                return r;
            }
        }
        "file.recover" if params.as_object().is_none_or(|m| m.is_empty()) => {
            if app.session.recovery_candidates().is_empty() {
                return Err("there are no unsaved changes to recover".into());
            }
            crate::panels::recovery::offer(app, ctx);
            return Ok(json!({"dialog": "recovery"}));
        }
        _ => {}
    }
    if id == "view.appearanceMode.next" {
        crate::panels::settings::cycle_appearance(app, ctx);
        return Ok(json!({"appearanceMode": app.session.prefs.appearance.appearance_mode}));
    }
    if let Some(th) = id.strip_prefix("view.theme.") {
        let saved = crate::appearance::saved_theme_name(th).ok_or("unknown theme")?;
        crate::panels::settings::set_theme(app, ctx, saved);
        return Ok(Value::Null);
    }
    // File ▸ Open Recent
    if let Some(i) = id.strip_prefix("file.openRecent.") {
        let path = i.parse::<usize>().ok().and_then(|i| app.session.prefs.general.recent_projects.get(i).cloned()).ok_or("no such recent project")?;
        return invoke(app, ctx, "file.open", json!({"path": path}));
    }
    if id == "graphics.createNew" {
        return invoke(app, ctx, "graphics.newText", params);
    }
    if id == "file.removeRecent" {
        let path = params.get("path").and_then(Value::as_str).ok_or("file.removeRecent needs a `path`")?;
        let mut next = app.session.prefs.clone();
        next.general.recent_projects.retain(|p| p != path);
        app.session.set_prefs(next).map_err(|e| e.to_string())?;
        return Ok(Value::Null);
    }
    if id == "file.clearRecent" {
        let mut next = app.session.prefs.clone();
        next.general.recent_projects.clear();
        app.session.set_prefs(next).map_err(|e| e.to_string())?;
        return Ok(Value::Null);
    }
    // File dialogs for commands that need a path.
    if menu
        && ((id == "file.import" && params.get("paths").is_none() && params.get("path").is_none())
            || (id == "file.importImageSequence" && params.get("path").is_none())
            || (id == "file.saveAs" && params.get("path").is_none())
            || (id == "file.saveCopy" && params.get("path").is_none())
            || (id == "file.open" && params.get("path").is_none())
            || (id == "file.save" && params.get("path").is_none() && app.session.path.is_none())
            || (id == "captions.import" && params.get("path").is_none())
            || (id == "graphics.newFromFile" && params.get("path").is_none())
            || (crate::EXPORT_SAVE_DIALOGS.iter().any(|(c, ..)| *c == id) && params.get("path").is_none()))
    {
        return app.file_dialog(ctx, id, &params);
    }
    // Stepping a frame or jumping to an edit point parks the playhead: playback stops, then the
    // step lands on its frame, as in Premiere Pro (#4655). Left running, the playback clock would
    // carry the playhead on from its anchor on the next pass and overwrite the step. Stopping
    // first ends an automation pass where playback actually was, not where the step lands.
    if parks_playhead(id) && app.playback.playing {
        app.stop();
    }
    let save_path = params.get("path").and_then(Value::as_str).map(str::to_string);
    let unlink_from = (menu && id == "clip.link" && params.get("clips").is_none() && params.get("clip").is_none()).then(|| selected_links(app));
    let r = execute_engine(app, id, params).map_err(|e| e.to_string());
    if let (Some(before), Ok(v)) = (unlink_from, &r)
        && v["linked"] == json!(false)
    {
        keep_one_clip_per_broken_link(app, &before);
    }
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    if r.is_ok() {
        let path = save_path.or_else(|| app.session.path.clone());
        if let Some(path) = path {
            saved_status(app, id, &path);
        }
    }
    if r.is_ok() && id == "playhead.set" {
        // A playhead move while playback runs continues from the new position (the pump would
        // otherwise overwrite it on the next tick: #1622). Use the playback clock: a control
        // request can run on a hidden logic tick, where egui's input time is stale.
        app.reanchor_playback(app.now());
    }
    if r.is_ok() && matches!(id, "playhead.start" | "playhead.end") {
        reveal_playhead(app, ctx);
    }
    let filled_clipboard = match id {
        "edit.copy" | "edit.cut" => r.is_ok(),
        // over a range with no clips on the targeted tracks they leave the clipboard (and the OS one) as it was
        "sequence.lift" | "sequence.extract" => r.as_ref().is_ok_and(|v| v["copied"].as_u64().is_some_and(|n| n > 0)),
        _ => false,
    };
    if filled_clipboard {
        put_clip_names_on_system_clipboard(app, ctx);
    }
    r
}

// Keep the write outcome for apply_language, which runs when the in-memory preference takes
// effect in the UI. An unrelated status message is not necessarily about this write.
fn execute_engine(app: &mut FilmcraftApp, id: &str, params: Value) -> Result<Value, filmcraft_engine::EngineError> {
    let writes_language = id == "prefs.set" && (params["key"] == "general.interfaceLanguage" || params["values"].get("general.interfaceLanguage").is_some());
    let executed = app.session.execute(id, params);
    if writes_language {
        match &executed {
            Ok(_) => app.hindi_pref_save_error = None,
            Err(filmcraft_engine::EngineError::Other(error))
                if app.session.prefs.general.interface_language == "hi"
                    && app.applied_prefs.as_ref().is_none_or(|prefs| prefs.general.interface_language != "hi") =>
            {
                app.hindi_pref_save_error = Some(error.clone());
            }
            _ => {}
        }
    }
    executed
}

/// Commands that move the playhead a frame or to an edit point: playback stops where they land,
/// as Premiere Pro's Step and Go to Edit Point keys do (#4655).
fn parks_playhead(id: &str) -> bool {
    matches!(
        id,
        "playhead.stepBack"
            | "playhead.stepForward"
            | "playhead.stepBack5"
            | "playhead.stepForward5"
            | "playhead.prevEdit"
            | "playhead.nextEdit"
            | "playhead.prevEditAnyTrack"
            | "playhead.nextEditAnyTrack"
    )
}

/// Tell the status bar where a project save went (File ▸ Save, Save As, Save a Copy).
pub(crate) fn saved_status(app: &mut FilmcraftApp, id: &str, path: &str) {
    match id {
        "file.save" | "file.saveAs" | "file.saveAll" => app.ui.status = tlf!("Project saved to {path}", path),
        "file.saveCopy" => app.ui.status = tlf!("Copy of the project saved to {path}", path),
        _ => {}
    }
}

/// What a paste brings in: files to import, or an image to save and import.
enum Media {
    Files(Vec<String>),
    Image { width: usize, height: usize, rgba: Vec<u8> },
}

/// Paste for the Timeline or the Project panel: files or an image on the system clipboard first, else (Project panel
/// only) the Project items copied there. None when neither applies.
fn paste_into_focused_panel(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    id: &str,
    pasted: Option<craft::ui::runtime::commands::ClipContent>,
) -> Option<Result<Value, String>> {
    paste_clipboard_media(app, ctx, id == "edit.pasteInsert", pasted).or_else(|| paste_project_items(app, id))
}

/// Paste in the focused Project panel: the Project items copied there go into the shown bin. None when `id` is not a
/// plain Paste or the Project panel does not have focus.
fn paste_project_items(app: &mut FilmcraftApp, id: &str) -> Option<Result<Value, String>> {
    if id != "edit.paste" || !matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_)) {
        return None;
    }
    let bin = app.import_bin().0;
    let result = app.session.execute("project.paste", json!({"bin": bin})).map_err(|e| e.to_string());
    // the pasted items are the selection now; a bin selected before is not
    if result.is_ok() {
        app.ui.project_panel.selected_bin = None;
    }
    Some(report_project_command(app, result))
}

/// Copy, Cut and Clear of the focused Project panel: its selected items, else (for Clear) its selected bin.
fn project_edit_command(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let focused = matches!(app.ui.focused, PanelKind::Project | PanelKind::Bin(_));
    if !focused || !matches!(id, "edit.copy" | "edit.cut" | "edit.clear") || params.as_object().is_some_and(|object| !object.is_empty()) {
        return None;
    }
    let result = match id {
        "edit.copy" | "edit.cut" => {
            let command = if id == "edit.copy" { "project.copy" } else { "project.cut" };
            if app.session.state.project_selection.is_empty() && app.ui.project_panel.selected_bin.is_some() {
                let verb = if id == "edit.copy" { "copying" } else { "cutting" };
                Err(format!("{verb} bins is not supported yet"))
            } else {
                let result = app.session.execute(command, json!({})).map_err(|e| e.to_string());
                if result.is_ok() {
                    put_project_names_on_system_clipboard(app, ctx);
                }
                result
            }
        }
        _ => {
            app.ui.project_panel.rename = None;
            let Some(params) = crate::panels::project_views::clear_params(&app.session.state.project_selection, app.ui.project_panel.selected_bin) else {
                return Some(report_project_command(app, Err("select an item or bin in the Project panel".into())));
            };
            let result = app.session.execute("project.delete", params).map_err(|e| e.to_string());
            // what was deleted is gone; a later Clear must not send its id again
            if result.is_ok() {
                app.ui.project_panel.selected_bin = None;
            }
            result
        }
    };
    Some(report_project_command(app, result))
}

/// Put a focused Project command's error where the user can see it while preserving the error for callers that
/// also report command failures.
fn report_project_command(app: &mut FilmcraftApp, result: Result<Value, String>) -> Result<Value, String> {
    if let Err(error) = &result {
        app.status(error.clone());
    }
    result
}

/// Put harmless text on the OS clipboard so platforms that suppress an empty clipboard's Paste event still
/// deliver Ctrl/Cmd+V after Project-panel Copy.
fn put_project_names_on_system_clipboard(app: &FilmcraftApp, ctx: &egui::Context) {
    let names: Vec<&str> = app.session.state.project_clipboard.iter().map(|entry| entry.item.name.as_str()).collect();
    if names.is_empty() {
        return;
    }
    let text = names.join("\n");
    ctx.copy_text(if text.trim().is_empty() { format!("{} project items", names.len()) } else { text });
}

/// Copied clips live in the session, but on Windows and Linux Ctrl+V only reaches the app when the
/// system clipboard holds text (an empty clipboard sends no paste at all, #199). Put the copied
/// clip names there, like other editors put their own data on the clipboard, so Ctrl+V pastes the
/// clips right after a copy.
fn put_clip_names_on_system_clipboard(app: &FilmcraftApp, ctx: &egui::Context) {
    let names: Vec<&str> = app.session.state.clipboard.iter().map(|(_, _, c)| c.name.as_str()).collect();
    if names.is_empty() {
        return;
    }
    let text = names.join("\n");
    let text = if text.trim().is_empty() { format!("{} clips", names.len()) } else { text };
    craft::ui::runtime::commands::ClipboardHandle::of(ctx).put(&[craft::ui::runtime::commands::ClipItem::Text(text.into())]);
}

/// Paste the files or the image on the clipboard: placed on the Timeline when it has focus,
/// imported into the shown bin in the Project panel. None when the clipboard holds neither, or still
/// holds the clip names Copy put there. `pasted` is the content the platform delivered with the
/// paste event (the web); elsewhere the clipboard is read here.
///
/// A Paste key whose command FilmCraft's own clipboard leaves disabled still reaches this in the panels it serves
/// ([`pastes_system_media`]).
fn paste_clipboard_media(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    insert: bool,
    pasted: Option<craft::ui::runtime::commands::ClipContent>,
) -> Option<Result<Value, String>> {
    let clipboard = craft::ui::runtime::commands::ClipboardHandle::of(ctx);
    let media = if let Some(image) = pasted.as_ref().and_then(|p| p.image.as_ref()) {
        match paste_image_media(image) {
            Ok(media) => media,
            Err(error) => return Some(Err(error)),
        }
    } else {
        if clipboard.holds_ours() {
            return None;
        }
        match clipboard.read_files() {
            Ok(Some(files)) if !files.is_empty() => Media::Files(files.iter().map(|p| p.to_string_lossy().into_owned()).collect()),
            _ => match clipboard.read_image() {
                Ok(Some(image)) => {
                    let (width, height) = (image.width as usize, image.height as usize);
                    if let Err(error) = rgba_len(width, height) {
                        return Some(Err(error));
                    }
                    Media::Image { width, height, rgba: image.rgba }
                }
                _ => return None,
            },
        }
    };
    let paths = match media {
        Media::Files(paths) => paths,
        Media::Image { width, height, rgba } => match encode_png(width, height, rgba)
            .and_then(|png| filmcraft_engine::paste_media::save_pasted_image(&mut app.session, &png).map_err(|e| e.to_string()))
        {
            Ok(path) => vec![path],
            Err(e) => return Some(Err(e)),
        },
    };
    let params = json!({"paths": paths, "insert": insert, "place": app.ui.focused == PanelKind::Timeline, "bin": app.import_bin().0});
    let result = app.session.execute("edit.pasteMedia", params).map_err(|e| e.to_string());
    if let Ok(value) = &result
        && let Some(errors) = value.get("errors").and_then(Value::as_array)
    {
        app.status(errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "));
    }
    Some(result)
}

/// Whether the command `id` pastes files or an image from the system clipboard in the focused panel, so its key runs
/// it even while the command is disabled.
pub(crate) fn pastes_system_media(app: &FilmcraftApp, id: &str) -> bool {
    matches!(id, "edit.paste" | "edit.pasteInsert") && matches!(app.ui.focused, PanelKind::Timeline | PanelKind::Project)
}

/// Upper bound on the RGBA copy made from a clipboard image, matching the screenshot per-image
/// bound. The event's own `ColorImage` is still alive while this copy is encoded, so reject before
/// allocating it rather than only checking for integer overflow.
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 128 * 1024 * 1024;

/// Explicit navigation reveals the playhead even when its time has not changed (#1188), in the
/// lane width the Timeline showed last frame.
fn reveal_playhead(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(width) = app.tl.rows.first().map(|row| row.rect.right() - row.lane_left) else { return };
    if let Some(start) = app.ui.timeline.time.scroll_to_reveal(app.session.playhead(), width) {
        app.ui.timeline.time.start = start;
        ctx.request_repaint();
    }
}

/// The RGBA byte count of a `width` × `height` clipboard image, refused over the cap.
fn rgba_len(width: usize, height: usize) -> Result<usize, String> {
    let len =
        width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4)).ok_or_else(|| "the pasted image size overflows the clipboard buffer".to_string())?;
    if len > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(format!(
            "the pasted image is too large: {width}×{height} needs {len} RGBA bytes, over the {MAX_CLIPBOARD_IMAGE_BYTES}-byte clipboard image limit"
        ));
    }
    Ok(len)
}

/// The RGBA bytes of an image delivered by a paste event.
fn paste_image_media(image: &egui::ColorImage) -> Result<Media, String> {
    let [width, height] = image.size;
    let len = rgba_len(width, height)?;
    let mut rgba = Vec::with_capacity(len);
    for c in &image.pixels {
        // `Color32` is premultiplied internally; PNG/RgbaImage expect straight alpha. Round-trip
        // through the straight sRGB form so a semi-transparent clipboard pixel keeps its colour.
        let [r, g, b, a] = c.to_srgba_unmultiplied();
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    if rgba.len() != len {
        return Err("the pasted image does not match its reported size".into());
    }
    Ok(Media::Image { width, height, rgba })
}

/// A compressed PNG of a clipboard image; an error when its size and pixels disagree.
fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    let (w, h) = (u32::try_from(width).map_err(|e| e.to_string())?, u32::try_from(height).map_err(|e| e.to_string())?);
    let img = image::RgbaImage::from_raw(w, h, rgba).ok_or("the image on the clipboard is malformed")?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok(png)
}

/// A recent project as listed in File ▸ Open Recent and on Home: its file name.
pub fn recent_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Shortcut text for menus in this OS's notation (`⇧⌘K` on macOS, `Ctrl+Shift+K` elsewhere).
pub fn shortcut_text(s: &str) -> String {
    use craft::keymap::{Chord, Platform};
    Chord::parse(s).map(|c| c.display(Platform::current())).unwrap_or_else(|_| s.to_string())
}

/// Frontend-owned commands, registered with the engine's shortcut set so they can be listed,
/// rebound and resolved alongside engine commands (the `shortcuts.` commands).
pub fn external_commands() -> Vec<filmcraft_engine::shortcuts::CommandInfo> {
    use filmcraft_engine::shortcuts::CommandInfo;
    let mut v: Vec<CommandInfo> =
        UI_COMMANDS.iter().chain(crate::panels::keyboard::COMMANDS).map(|c| CommandInfo::new(c.id, c.label, c.menu, c.shortcut)).collect();
    for p in PanelKind::ALL {
        v.push(CommandInfo::new(&panel_command_id(p), p.title(), &["Window"], p.window_shortcut()));
    }
    v
}

/// A menu tree entry for display / `ui.menu.list`.
// Kept for readers not yet migrated: menus::MenuItem (HostHooks::menu_changed, apps/filmcraft/src/native_menu.rs); remove when they migrate
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub path: Vec<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
    /// Checkmark state of toggle / radio items (None = not checkable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// A divider occupies the same six points as the other gaps in these compact menus.
pub(crate) fn menu_divider(ui: &mut egui::Ui) {
    use craft::ui::contract::{Props as _, Show as _};
    let width = if ui.is_sizing_pass() { 0.0 } else { ui.available_width() };
    let (id, rect) = ui.allocate_space(egui::vec2(width, 6.0));
    craft::ui::display::Divider::horizontal().id(id).show_at(ui, rect);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edit commands follow panel focus even on macOS, where the native menu receives their key
    /// equivalents before the Project panel can see a key press.
    #[test]
    fn edit_commands_target_the_focused_project_panel() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.state.selection.clear();
        session.state.project_selection.clear();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = PanelKind::Project;
        let ctx = egui::Context::default();

        let source = *app.session.project.items.keys().next().unwrap();
        app.session.state.project_selection = vec![source];
        for command in ["edit.copy", "edit.cut", "edit.paste", "edit.clear"] {
            assert!(state_of(&app, command).0, "{command} must be enabled for Project focus");
        }

        let before = app.session.project.items.len();
        invoke(&mut app, &ctx, "edit.copy", json!({})).unwrap();
        invoke(&mut app, &ctx, "edit.paste", json!({})).unwrap();
        assert_eq!(app.session.project.items.len(), before + 1);
        let pasted = app.session.state.project_selection[0];
        assert_ne!(pasted, source);
        assert!(app.session.state.selection.is_empty(), "Paste must not put a clip on the Timeline");

        app.ui.project_panel.selected_bin = None;
        invoke(&mut app, &ctx, "edit.clear", json!({})).unwrap();
        assert!(app.session.project.item(pasted).is_none());
        assert!(app.session.project.item(source).is_some());
    }

    /// Clear with nothing selected in the Project panel says so in the status bar instead of failing silently.
    #[test]
    fn project_clear_with_nothing_selected_reports_in_the_status_bar() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.state.project_selection.clear();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = PanelKind::Project;
        app.ui.project_panel.selected_bin = None;
        let items = app.session.project.items.len();

        assert!(invoke(&mut app, &egui::Context::default(), "edit.clear", json!({})).is_err());
        assert_eq!(app.ui.status, "select an item or bin in the Project panel");
        assert_eq!(app.session.project.items.len(), items, "nothing is deleted");
    }

    /// Clearing a selected bin leaves no stale bin selection behind, so the next Clear cannot send its id again.
    #[test]
    fn project_clear_forgets_the_deleted_bin() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.state.project_selection.clear();
        let bin = session.execute("file.newBin", json!({"name": "Scratch"})).unwrap()["bin"].as_u64().unwrap();
        session.state.project_selection.clear();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = PanelKind::Project;
        app.ui.project_panel.selected_bin = Some(bin);

        invoke(&mut app, &egui::Context::default(), "edit.clear", json!({})).unwrap();
        assert!(app.session.project.root.find_bin(filmcraft_project::BinId(bin)).is_none());
        assert_eq!(app.ui.project_panel.selected_bin, None);
    }

    #[test]
    fn project_cut_does_not_cut_timeline_clips() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let project_item = session
            .active_sequence()
            .unwrap()
            .all_tracks()
            .flat_map(|track| &track.items)
            .find_map(|clip| session.project.item(clip.item).and_then(filmcraft_project::ProjectItem::as_media).map(|_| clip.item))
            .unwrap();
        let timeline_selection = session.state.selection.clone();
        session.state.project_selection = vec![project_item];
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = PanelKind::Project;

        invoke(&mut app, &egui::Context::default(), "edit.cut", json!({})).unwrap();
        let retained = app.session.project.item(project_item).and_then(filmcraft_project::ProjectItem::as_media).unwrap();
        assert!(!retained.offline, "Cut must keep referenced Timeline media online");
        assert!(app.session.project.root.parent_of(project_item).is_none(), "the cut item must leave its Project bin");
        assert_eq!(app.session.state.selection, timeline_selection, "the Timeline selection must not be cut");
        assert_eq!(app.session.state.project_clipboard.len(), 1);
    }

    #[test]
    fn explicit_timeline_targets_override_project_focus() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        let project_item = session.active_sequence().unwrap().video_tracks[0].items[0].item;
        session.state.project_selection = vec![project_item];
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.ui.focused = PanelKind::Project;

        invoke(&mut app, &egui::Context::default(), "edit.clear", json!({"clips": [clip.0]})).unwrap();

        assert!(app.session.project.item(project_item).is_some(), "an explicit Timeline clear must not delete the Project selection");
        assert!(
            app.session.active_sequence().unwrap().video_tracks.iter().flat_map(|track| &track.items).all(|item| item.id != clip),
            "the explicitly targeted Timeline clip is cleared"
        );
    }

    #[test]
    fn focused_project_command_errors_are_visible_in_the_status_bar() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        app.ui.focused = PanelKind::Project;
        let error = invoke(&mut app, &egui::Context::default(), "edit.copy", json!({})).unwrap_err();
        assert_eq!(app.ui.status, error);
    }

    /// An image whose RGBA size exceeds the 128 MiB cap is rejected before any RGBA copy is allocated.
    #[test]
    fn oversized_clipboard_images_are_rejected_before_allocating_rgba() {
        let side = 100_000;
        let image = egui::ColorImage { size: [side, side], source_size: egui::vec2(100_000.0, 100_000.0), pixels: Vec::new() };
        let Err(error) = paste_image_media(&image) else { panic!("an oversized clipboard image was accepted") };
        assert!(error.contains("too large"), "{error}");
    }

    /// View ▸ Appearance ▸ Sync with System follows the system and keeps the light and dark theme choices.
    #[test]
    fn the_appearance_menus_system_row_follows_the_system() {
        use craft::menu::ItemKind;
        use craft::theme::ModeChoice;
        use craft::theme_store::Scope;
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        crate::panels::settings::set_theme(&mut app, &ctx, "light");
        let picked = app.theme.shown(&Scope::Suite);
        assert_eq!(picked.mode, Some(ModeChoice::Light));
        let command = ThemeChoice::Mode(ModeChoice::System).command();
        let light = ThemeChoice::theme(crate::appearance::theme_for("light").0, false).command();
        let radios = |app: &FilmcraftApp| {
            let menu = crate::menu_model::build(app);
            [&light, &command].map(|row| menu.find(row).map(|item| item.kind))
        };
        assert_eq!(radios(&app), [Some(ItemKind::Radio(true)), Some(ItemKind::Radio(false))]);
        // The command needs no project, so it runs as an engine call.
        app.engine_call = true;
        route(&mut app, &ctx, &command.id, command.params.clone(), None).unwrap();
        let shown = app.theme.shown(&Scope::Suite);
        assert_eq!(shown.mode, Some(ModeChoice::System));
        assert_eq!((shown.theme_light, shown.theme_dark), (picked.theme_light, picked.theme_dark));
        assert_eq!(radios(&app), [Some(ItemKind::Radio(false)), Some(ItemKind::Radio(true))]);
    }

    /// `app.theme` with more than one of its forms is an error and changes nothing.
    #[test]
    fn a_theme_command_with_two_choices_is_refused() {
        use craft::theme::ModeChoice;
        use craft::theme_store::Scope;
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        crate::panels::settings::set_theme(&mut app, &ctx, "light");
        let picked = app.theme.shown(&Scope::Suite);
        app.engine_call = true;
        let theme = ThemeChoice::theme(crate::appearance::theme_for("dark").0, true).command();
        for (key, value) in [("mode", "system"), ("action", "settings")] {
            let mut params = theme.params.clone();
            params[key] = json!(value);
            let refused = route(&mut app, &ctx, &theme.id, params, None);
            assert_eq!(refused.unwrap_err(), "`app.theme` takes `mode` or `theme` with `dark`: give one of them", "{key} with a theme");
        }
        assert!(route(&mut app, &ctx, &theme.id, json!({"mode": "system", "dark": true}), None).is_err(), "a mode with `dark`");
        let refused = route(&mut app, &ctx, &theme.id, json!({"action": "settings"}), None);
        assert_eq!(refused.unwrap_err(), "not a theme command FilmCraft runs: choose a theme in Settings ▸ Appearance");
        assert_eq!(app.theme.shown(&Scope::Suite), picked, "nothing changed");
        route(&mut app, &ctx, &theme.id, theme.params.clone(), None).unwrap();
        assert_eq!(app.theme.shown(&Scope::Suite).mode, Some(ModeChoice::Dark), "a theme alone is chosen");
    }

    /// A fixed mode with no theme chosen for it, or with the app default, checks the theme FilmCraft shows there, not the
    /// system row.
    #[test]
    fn a_fixed_mode_with_no_theme_checks_filmcrafts_own() {
        use craft::menu::ItemKind;
        use craft::theme::{APP_DEFAULT, ModeChoice, ThemeId};
        use craft::theme_store::{Scope, SelectionChange};
        let ctx = egui::Context::default();
        let own_theme = || ThemeId::parse(APP_DEFAULT).unwrap();
        for (mode, own, dark, slot) in [
            (ModeChoice::Light, "light", false, None),
            (ModeChoice::Dark, "darkest", true, None),
            (ModeChoice::Light, "light", false, Some(SelectionChange::theme_light(own_theme()))),
            (ModeChoice::Dark, "darkest", true, Some(SelectionChange::theme_dark(own_theme()))),
        ] {
            let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
            crate::panels::settings::set_mode(&mut app, &ctx, mode);
            if let Some(slot) = slot {
                app.theme.change(Scope::Suite, slot);
            }
            let menu = crate::menu_model::build(&app);
            let checked = |choice: ThemeChoice| menu.find(&choice.command()).map(|item| item.kind);
            assert_eq!(checked(ThemeChoice::theme(crate::appearance::theme_for(own).0, dark)), Some(ItemKind::Radio(true)), "{mode:?}");
            assert_eq!(checked(ThemeChoice::Mode(ModeChoice::System)), Some(ItemKind::Radio(false)), "{mode:?}");
        }
    }
}
