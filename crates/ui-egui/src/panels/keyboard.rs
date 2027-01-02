//! UI commands from Premiere's default keyboard (M3.12): frame maximize / full
//! screen, panel cycling, monitor zoom, track heights, Project panel and Text panel keyboard
//! navigation, play-to-Out variants. The project-changing keyboard commands are engine commands
//! (`filmcraft_engine::keyboard`); these only change what the UI shows.
//!
//! | Id | Premiere command | Default key (scope) |
//! |---|---|---|
//! | `window.maximizeFrame` / `window.maximizeFrameUnderCursor` | Maximize or Restore Active Frame / Frame Under Cursor | Shift+` / ` |
//! | `window.toggleFullScreen` | Toggle Full Screen (the whole window) | |
//! | `view.monitorFullScreen` | Full Screen on a Monitor (asks which connected display) | |
//! | `view.restoreProgramMonitor` | Restore Program Monitor to its docked position | |
//! | `view.fullScreenProgram` | Full Screen Program Monitor (the picture alone; Esc leaves it) | Ctrl+` |
//! | `window.nextPanel` / `window.prevPanel` | Select Next / Previous Panel | Ctrl+Shift+. / Ctrl+Shift+, |
//! | `window.toggleMonitorFocus` | Toggle Source/Program Monitor Focus | |
//! | `window.openSearch` / `panel.selectFindBox` | Open Search / Select Find Box | Cmd+Shift+F / Shift+F |
//! | `view.programZoom100` / `view.programZoomFit` | Zoom Program Monitor to 100% / Fit | Cmd+Shift+1 / Cmd+Shift+0 |
//! | `view.sourceZoom100` / `view.sourceZoomFit` | Zoom Source Monitor to 100% / Fit | Cmd+Alt+Shift+1 / Cmd+Alt+Shift+0 |
//! | `playback.inToOutPreroll` / `playback.toOut` | Play In to Out with Preroll/Postroll / Play from Playhead to Out Point | Shift+Space / Ctrl+Space |
//! | `timeline.expandAllTracks` / `timeline.minimizeAllTracks` | Expand / Minimize All Tracks | Shift+= / Shift+- |
//! | `timeline.increaseVideoHeight` … `timeline.decreaseAudioHeight` | Increase / Decrease Video / Audio Tracks Height | Cmd+= / Cmd+- / Alt+= / Alt+- (Timeline) |
//! | `timeline.nextScreen` / `timeline.prevScreen` | Show Next / Previous Screen | PageDown / PageUp (Timeline) |
//! | `projectPanel.*` | Project panel: List / Icon / Toggle View, Hover Scrub, Mark In / Out, Rename, bins | (Project) |
//! | `textPanel.*` | Text panel transcript: word / line / segment navigation and selection, Delete, Ripple Delete, Show Program Transcript | (Text) |
//! | `mixer.showHideTracks` / `mixer.meterInputOnly` | Audio Track Mixer: Show/Hide Tracks / Meter Input(s) Only | Cmd+Alt+T / Ctrl+Shift+I (Audio Track Mixer) |
//! | `graphics.beginTextEditing` | Begin Text Editing for a Graphic Layer | Cmd+Alt+' |
//! | `help.filmcraftHelp` | Help (Premiere Help…) | F1 |
//! | `app.quit` | Quit | Cmd+Q |

use filmcraft_project::marked_end;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::menus::UiCommand;
use craft::behavior::doc_key::DocKey;
use craft::text::ui::editor::TextSelection;
use craft::ui::docking::DockTargets;
use craft::ui::runtime::focus::{FocusTarget, request as request_focus};

/// Keyboard-only view state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysState {
    /// The maximized frame (Maximize or Restore Frame); None = the normal layout. The dock shows it as the
    /// `DockArea` prop `maximized`.
    pub maximized: Option<PanelKind>,
    /// Track heights before Expand / Minimize All Tracks (pressing again restores them).
    pub saved_heights: Option<[f32; 2]>,
}

macro_rules! uic {
    ($id:literal, $label:literal, [$($m:literal),*], $sc:expr) => {
        UiCommand { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc }
    };
}

/// Frontend commands added for keyboard parity. Panel-scoped keys are in the shortcut tables
/// (`FILMCRAFT_PANEL`), so they have no application-wide default here.
pub const COMMANDS: &[UiCommand] = &[
    uic!("window.maximizeFrame", "Maximize or Restore Active Frame", [], Some("Shift+`")),
    uic!("window.maximizeFrameUnderCursor", "Maximize or Restore Frame Under Cursor", [], Some("`")),
    uic!("window.toggleFullScreen", "Toggle Full Screen", ["View"], None),
    uic!("view.monitorFullScreen", "Full Screen on Monitor", ["View"], None),
    uic!("view.restoreProgramMonitor", "Restore Program Monitor", ["View"], None),
    uic!("window.nextPanel", "Select Next Panel", [], Some("Ctrl+Shift+.")),
    uic!("window.prevPanel", "Select Previous Panel", [], Some("Ctrl+Shift+,")),
    uic!("window.toggleMonitorFocus", "Toggle Source/Program Monitor Focus", [], None),
    uic!("window.openSearch", "Open Search", [], Some("Cmd+Shift+F")),
    uic!("panel.selectFindBox", "Select Find Box", [], Some("Shift+F")),
    uic!("window.workspace.learning", "Learning", ["Window", "Workspaces"], Some("Alt+Shift+7")),
    uic!("window.workspace.review", "Review", ["Window", "Workspaces"], Some("Alt+Shift+8")),
    uic!("view.programZoom100", "Zoom Program Monitor to 100%", [], Some("Cmd+Shift+1")),
    uic!("view.programZoomFit", "Zoom Program Monitor to Fit", [], Some("Cmd+Shift+0")),
    uic!("view.sourceZoom100", "Zoom Source Monitor to 100%", [], Some("Cmd+Alt+Shift+1")),
    uic!("view.sourceZoomFit", "Zoom Source Monitor to Fit", [], Some("Cmd+Alt+Shift+0")),
    uic!("playback.inToOutPreroll", "Play In to Out with Preroll/Postroll", [], Some("Shift+Space")),
    uic!("playback.toOut", "Play from Playhead to Out Point", [], Some("Ctrl+Space")),
    uic!("timeline.expandAllTracks", "Expand All Tracks", [], Some("Shift+=")),
    uic!("timeline.minimizeAllTracks", "Minimize All Tracks", [], Some("Shift+-")),
    uic!("timeline.increaseVideoHeight", "Increase Video Tracks Height", [], None),
    uic!("timeline.decreaseVideoHeight", "Decrease Video Tracks Height", [], None),
    uic!("timeline.increaseAudioHeight", "Increase Audio Tracks Height", [], None),
    uic!("timeline.decreaseAudioHeight", "Decrease Audio Tracks Height", [], None),
    uic!("timeline.nextScreen", "Show Next Screen", [], None),
    uic!("timeline.prevScreen", "Show Previous Screen", [], None),
    uic!("projectPanel.moveUp", "Move Selection Up", [], None),
    uic!("projectPanel.moveDown", "Move Selection Down", [], None),
    uic!("projectPanel.moveLeft", "Move Selection Left", [], None),
    uic!("projectPanel.moveRight", "Move Selection Right", [], None),
    uic!("projectPanel.moveHome", "Move Selection Home", [], None),
    uic!("projectPanel.moveEnd", "Move Selection End", [], None),
    uic!("projectPanel.movePageUp", "Move Selection Page Up", [], None),
    uic!("projectPanel.movePageDown", "Move Selection Page Down", [], None),
    uic!("projectPanel.extendUp", "Extend Selection Up", [], None),
    uic!("projectPanel.extendDown", "Extend Selection Down", [], None),
    uic!("projectPanel.extendLeft", "Extend Selection Left", [], None),
    uic!("projectPanel.extendRight", "Extend Selection Right", [], None),
    uic!("projectPanel.viewList", "List", [], None),
    uic!("projectPanel.viewIcon", "Icon", [], None),
    uic!("projectPanel.viewFreeform", "Freeform", [], None),
    uic!("projectPanel.toggleView", "Toggle View", [], None),
    uic!("projectPanel.forItems", "Run on Items", [], None),
    uic!("projectPanel.sequenceSettings", "Sequence Settings…", [], None),
    uic!("projectPanel.hoverScrub", "Hover Scrub", [], None),
    uic!("projectPanel.markIn", "Mark In (Hover Scrub)", [], None),
    uic!("projectPanel.markOut", "Mark Out (Hover Scrub)", [], None),
    uic!("projectPanel.rename", "Rename", [], None),
    uic!("projectPanel.openBin", "Open Bin", [], None),
    uic!("projectPanel.queueBin", "Send Bin to Export Queue", [], None),
    uic!("projectPanel.up", "Up One Level", [], None),
    uic!("projectPanel.closeBinTab", "Close Bin", [], None),
    uic!("projectPanel.metadataDisplay", "Metadata Display…", [], None),
    uic!("projectPanel.saveViewPresetAs", "Save As New View Preset", [], None),
    uic!("projectPanel.manageViewPresets", "Manage Saved View Presets", [], None),
    uic!("projectPanel.freeformOptions", "Freeform View Options…", [], None),
    uic!("projectPanel.saveArrangement", "Save Arrangement…", [], None),
    uic!("projectPanel.revealProject", "Reveal Project in Finder…", [], None),
    uic!("projectPanel.newPanel", "New Project Panel", ["Window"], None),
    uic!("textPanel.prevWord", "Navigate to Previous Word", [], None),
    uic!("textPanel.nextWord", "Navigate to Next Word", [], None),
    uic!("textPanel.selectPrevWord", "Select to Previous Word", [], None),
    uic!("textPanel.selectNextWord", "Select to Next Word", [], None),
    uic!("textPanel.prevLine", "Navigate to Previous Line", [], None),
    uic!("textPanel.nextLine", "Navigate to Next Line", [], None),
    uic!("textPanel.selectPrevLine", "Select to Previous Line", [], None),
    uic!("textPanel.selectNextLine", "Select to Next Line", [], None),
    uic!("textPanel.segmentStart", "Navigate to Start of Segment", [], None),
    uic!("textPanel.segmentEnd", "Navigate to End of Segment", [], None),
    uic!("textPanel.selectToSegmentStart", "Select to Segment Start", [], None),
    uic!("textPanel.selectToSegmentEnd", "Select to Segment End", [], None),
    uic!("textPanel.delete", "Delete", [], None),
    uic!("textPanel.rippleDelete", "Ripple Delete", [], None),
    uic!("textPanel.showProgramTranscript", "Show Program Transcript", [], None),
    uic!("textPanel.focusSelectedCaption", "Focus Selected Caption Text", [], None),
    uic!("mixer.showHideTracks", "Show/Hide Tracks…", [], None),
    uic!("mixer.meterInputOnly", "Meter Input(s) Only", [], None),
    uic!("graphics.beginTextEditing", "Begin Text Editing for a Graphic Layer", [], Some("Cmd+Alt+'")),
    uic!("help.filmcraftHelp", "FilmCraft Help…", ["Help"], Some("F1")),
    // The in-window desktop bar needs its own visible row. macOS has a native app-menu Quit, and
    // the web build must not offer a window-close command the browser cannot honor.
    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "macos")))]
    uic!("app.quit", "Quit FilmCraft", ["File"], Some("Cmd+Q")),
    #[cfg(any(target_arch = "wasm32", target_os = "macos"))]
    uic!("app.quit", "Quit FilmCraft", [], Some("Cmd+Q")),
    // Last: on a key two commands share, the first one listed runs. A shortcut set saved while Ctrl+` was Toggle Full
    // Screen's may have given the key to another command, which keeps it.
    uic!("view.fullScreenProgram", "Full Screen Program Monitor", ["View"], Some("Ctrl+`")),
];

/// FilmCraft's documentation (Help ▸ FilmCraft Help…, F1).
pub const HELP_URL: &str = "https://github.com/storytold/filmcraft/tree/main/docs";

pub(super) const HEIGHT_STEP: f32 = 12.0;
pub(crate) const MIN_TRACK_H: f32 = 24.0;
pub(crate) const MAX_TRACK_H: f32 = 240.0;

/// Run a keyboard UI command; None when `id` is not one of them.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if !COMMANDS.iter().any(|c| c.id == id) {
        return None;
    }
    let r = match id {
        "window.maximizeFrame" => Ok(toggle_maximize(app, app.ui.focused)),
        "window.maximizeFrameUnderCursor" => {
            let p =
                params.get("panel").and_then(Value::as_str).and_then(PanelKind::from_name).or_else(|| panel_under_pointer(app, ctx)).unwrap_or(app.ui.focused);
            Ok(toggle_maximize(app, p))
        }
        "window.toggleFullScreen" => {
            let fs = !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fs));
            Ok(json!({"fullScreen": fs}))
        }
        "view.monitorFullScreen" => toggle_monitor_fullscreen(app, ctx, params),
        "view.restoreProgramMonitor" => restore_program_monitor(app, ctx),
        "view.fullScreenProgram" => {
            let entering = !app.ui.fullscreen_program;
            if entering {
                app.ui.cinema_was_fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                app.ui.cinema_prev_focus = Some(app.ui.focused);
                app.ui.focused = PanelKind::Program;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            } else {
                let restore = app.ui.cinema_was_fullscreen;
                if let Some(prev) = app.ui.cinema_prev_focus.take() {
                    app.ui.focused = prev;
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(restore));
            }
            app.ui.fullscreen_program = entering;
            Ok(json!({"fullScreenProgram": entering}))
        }
        "window.nextPanel" | "window.prevPanel" => Ok(cycle_panel(app, id == "window.nextPanel")),
        "window.toggleMonitorFocus" => {
            let p = if app.ui.focused == PanelKind::Program { PanelKind::Source } else { PanelKind::Program };
            app.show_panel(p);
            Ok(json!({"focused": p.context_name()}))
        }
        "window.openSearch" => {
            app.show_panel(PanelKind::Project);
            Ok(focus_find_box(ctx, app.ui.mode, PanelKind::Project))
        }
        "panel.selectFindBox" => Ok(focus_find_box(ctx, app.ui.mode, app.ui.focused)),
        "window.workspace.learning" | "window.workspace.review" => {
            let name = if id.ends_with("learning") { "Learning" } else { "Review" };
            app.set_workspace(name);
            Ok(json!({"workspace": name}))
        }
        "view.programZoom100" | "view.programZoomFit" | "view.sourceZoom100" | "view.sourceZoomFit" => {
            let v = if id.starts_with("view.program") { &mut app.ui.program } else { &mut app.ui.source };
            v.zoom = id.ends_with("100").then_some(1.0);
            v.pan = [0.0, 0.0];
            Ok(json!({"zoom": v.zoom}))
        }
        "playback.inToOutPreroll" => {
            if crate::menus::targets_source(app, params) {
                app.play_source_range(false, true).map(|_| Value::Null)
            } else {
                play_range(app, true)
            }
        }
        "playback.toOut" => {
            if crate::menus::targets_source(app, params) {
                app.play_source_range(true, false).map(|_| Value::Null)
            } else {
                play_range(app, false)
            }
        }
        "timeline.expandAllTracks" | "timeline.minimizeAllTracks" => Ok(all_heights(app, id == "timeline.expandAllTracks")),
        "timeline.increaseVideoHeight" | "timeline.decreaseVideoHeight" | "timeline.increaseAudioHeight" | "timeline.decreaseAudioHeight" => {
            let d = if id.contains("increase") { HEIGHT_STEP } else { -HEIGHT_STEP };
            let tv = &mut app.ui.timeline;
            let h = if id.contains("Video") { &mut tv.video_track_h } else { &mut tv.audio_track_h };
            *h = (*h + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
            Ok(json!({"videoTrackHeight": tv.video_track_h, "audioTrackHeight": tv.audio_track_h}))
        }
        "timeline.nextScreen" | "timeline.prevScreen" => screen_page(app, id == "timeline.nextScreen"),
        "mixer.showHideTracks" => Ok(crate::panels::mixer::show_hide::open(app)),
        "mixer.meterInputOnly" => crate::panels::mixer::set_meter_input_only(app, params),
        "graphics.beginTextEditing" => begin_text_editing(app),
        "help.filmcraftHelp" => {
            crate::links::open(app, ctx, HELP_URL);
            Ok(json!({"url": HELP_URL}))
        }
        "app.quit" => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            Ok(Value::Null)
        }
        _ if id.starts_with("projectPanel.") => crate::panels::project::route(app, ctx, &id["projectPanel.".len()..], params)?,
        _ if id.starts_with("textPanel.") => text_panel(app, &id["textPanel.".len()..]),
        _ => return None,
    };
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    Some(r)
}

// ------------------------------------------------------------------ frames and panels

/// Temp-data key of a monitor fullscreen request waiting for its native window to exist. One per
/// panel: a queued Program request must not replace a pending Source one in the same control drain.
fn fullscreen_pending_key(panel: PanelKind) -> egui::Id {
    egui::Id::unique(("monitor.fullscreen.pending", panel.id()))
}

/// View ▸ Full Screen on Monitor: ask which connected display shows the Program or Source
/// Monitor, then float the panel into its own window and full screen it there. A command with
/// `display` set (the chooser, or automation) skips the question; `enabled: false` leaves full
/// screen.
fn toggle_monitor_fullscreen(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    let which = crate::panels::monitor_view::which_of(app, params);
    if params.get("enabled").and_then(Value::as_bool) == Some(false) {
        return leave_monitor_fullscreen(app, ctx, which);
    }
    // The web backend does not carry out `SetMonitor`, so the window would not enter full screen
    // while the dock layout had already changed: refuse before touching the layout.
    if cfg!(target_arch = "wasm32") {
        return Err("Full Screen on a display is not available in the browser build".into());
    }
    let listed = connected_displays().map_err(|e| format!("could not list the connected displays: {e}"));
    // A `display` that is supplied but not a whole number is refused; only an omitted (or null)
    // field means "ask with the chooser".
    if let Some(value) = params.get("display").filter(|v| !v.is_null()) {
        let index = value.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| "display must be a whole number".to_string())?;
        let displays = listed?;
        if !displays.is_empty() && index >= displays.len() {
            return Err(format!("display {index} is not connected"));
        }
        return show_monitor_fullscreen(app, ctx, which, index);
    }
    let displays = listed?;
    if displays.is_empty() {
        // No display list (the web build): full screen the window's own monitor.
        return show_monitor_fullscreen(app, ctx, which, 0);
    }
    let source = which == crate::panels::monitor::Which::Source;
    let answer = json!({"dialog": "monitorFullScreen", "monitor": crate::panels::monitor_view::prefix(which), "displays": displays});
    crate::panels::monitor_view::choose_display(app, ctx, source, displays)?;
    Ok(answer)
}

thread_local! {
    /// The displays the tests say are connected (see [`set_displays_for_test`]).
    static TEST_DISPLAYS: std::cell::RefCell<Option<Result<Vec<crate::state::MonitorChoice>, String>>> = const { std::cell::RefCell::new(None) };
}

/// Make [`connected_displays`] answer `displays` on this thread (`None`: ask the system again), so
/// a test does not depend on the monitors of the machine it runs on.
#[doc(hidden)]
pub fn set_displays_for_test(displays: Option<Result<Vec<crate::state::MonitorChoice>, String>>) {
    TEST_DISPLAYS.with(|d| *d.borrow_mut() = displays);
}

/// The connected displays, in the operating system's order. Empty when the platform cannot tell
/// (the web build); an error when the system refused to list them.
fn connected_displays() -> Result<Vec<crate::state::MonitorChoice>, String> {
    if let Some(forced) = TEST_DISPLAYS.with(|d| d.borrow().clone()) {
        return forced;
    }
    system_displays()
}

#[cfg(not(target_arch = "wasm32"))]
fn system_displays() -> Result<Vec<crate::state::MonitorChoice>, String> {
    let displays = display_info::DisplayInfo::all().map_err(|e| e.to_string())?;
    Ok(displays
        .into_iter()
        .enumerate()
        .map(|(index, d)| crate::state::MonitorChoice {
            index,
            name: if d.name.is_empty() { d.friendly_name } else { d.name },
            width: d.width,
            height: d.height,
            x: d.x,
            y: d.y,
            primary: d.is_primary,
        })
        .collect())
}

#[cfg(target_arch = "wasm32")]
fn system_displays() -> Result<Vec<crate::state::MonitorChoice>, String> {
    Ok(Vec::new())
}

/// Float the monitor and full screen its window on `display`'s index.
fn show_monitor_fullscreen(app: &mut FilmcraftApp, ctx: &egui::Context, which: crate::panels::monitor::Which, display: usize) -> Result<Value, String> {
    use crate::dock::LayoutExt as _;
    use craft_behavior::DockSide;
    use craft_behavior::dock::{Action, DockPlacement};
    let panel = if which == crate::panels::monitor::Which::Program { PanelKind::Program } else { PanelKind::Source };
    // A closed monitor comes back first: Full Screen on Monitor must always have a panel to float,
    // not fail with "could not be floated" because the user closed it earlier.
    if !app.ui.dock.contains(&panel) {
        // The Program Monitor comes back in its startup spot (top right, beside the Source), not
        // as a tab beside the Project that would leave the Project's tab selection changed.
        let use_show_panel =
            panel != PanelKind::Program || app.apply_dock(Action::open_at(panel, PanelKind::Source, DockPlacement::Split(DockSide::End))).is_err();
        if use_show_panel {
            app.show_panel(panel);
        }
        app.ui.focused = panel;
    }
    if app.ui.dock.is_docked(panel) {
        // Float where the panel is now, so the window opens where the user expects.
        let bounds = ctx.content_rect();
        let rect = app
            .auto
            .find(&format!("panel.{}", panel.id()))
            .map(|e| egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])))
            .filter(|r| r.is_positive() && r.min.is_finite())
            .unwrap_or_else(|| egui::Rect::from_center_size(bounds.center(), bounds.size() * 0.5));
        app.apply_dock(Action::float(panel, rect))?;
    }
    // A monitor floating in a window with other panels would put the whole window full screen: take
    // it out into a window of its own first.
    let alone = |app: &FilmcraftApp| app.ui.dock.floating.iter().any(|window| window.contains(&panel) && window.panels().count() == 1);
    if !alone(app)
        && let Some(rect) = app.ui.dock.floating.iter().find(|window| window.contains(&panel)).map(|window| window.rect)
    {
        app.apply_dock(Action::float(panel, rect))?;
    }
    if !alone(app) {
        return Err("the monitor could not be floated into its own window".into());
    }
    // The dock area opens the floating window's native window on its next pass: keep asking
    // until that window exists and reports the state.
    ctx.data_mut(|d| d.insert_temp(fullscreen_pending_key(panel), PendingFullscreen { panel, want: FullscreenRequest::On(display), sent: false, tries: 0 }));
    ctx.request_repaint();
    Ok(json!({"monitor": crate::panels::monitor_view::prefix(which), "fullScreen": true, "floating": true, "display": display}))
}

/// Why the display chooser's pick did not start a full screen.
pub(crate) enum ChooseError {
    /// The connected displays are not the ones the chooser listed: the displays now.
    Changed(Vec<crate::state::MonitorChoice>),
    /// The request failed (or the displays could not be listed): the message.
    Failed(String),
}

/// The display chooser picked a monitor: continue the request it was opened for. The list may be
/// out of date (a display unplugged or rearranged while the chooser was open), so the pick is found
/// again by what it is (name, place and size) and the full screen goes to its current index.
pub(crate) fn choose_monitor_fullscreen(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    source: bool,
    choice: &crate::state::MonitorChoice,
) -> Result<Value, ChooseError> {
    let which = if source { crate::panels::monitor::Which::Source } else { crate::panels::monitor::Which::Program };
    let displays = connected_displays().map_err(|e| ChooseError::Failed(format!("could not list the connected displays: {e}")))?;
    let same = |d: &&crate::state::MonitorChoice| (&d.name, d.x, d.y, d.width, d.height) == (&choice.name, choice.x, choice.y, choice.width, choice.height);
    match displays.iter().find(same) {
        Some(current) => show_monitor_fullscreen(app, ctx, which, current.index).map_err(ChooseError::Failed),
        None => Err(ChooseError::Changed(displays)),
    }
}

/// Take a monitor out of full screen, leaving its window where it is.
fn leave_monitor_fullscreen(app: &mut FilmcraftApp, ctx: &egui::Context, which: crate::panels::monitor::Which) -> Result<Value, String> {
    let panel = if which == crate::panels::monitor::Which::Program { PanelKind::Program } else { PanelKind::Source };
    if !app.ui.dock.floating.iter().any(|window| window.contains(&panel)) {
        return Ok(json!({"monitor": crate::panels::monitor_view::prefix(which), "fullScreen": false, "floating": false}));
    }
    if let Some(viewport) = panel_viewport(app, panel) {
        ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Fullscreen(false));
    }
    ctx.data_mut(|d| d.insert_temp(fullscreen_pending_key(panel), PendingFullscreen { panel, want: FullscreenRequest::Off, sent: false, tries: 0 }));
    ctx.request_repaint();
    Ok(json!({"monitor": crate::panels::monitor_view::prefix(which), "fullScreen": false, "floating": true}))
}

/// View ▸ Restore Program Monitor: dock the Program Monitor where FilmCraft shows it at startup.
/// Like Premiere's command it works from any state: a closed or floating preview comes back, and
/// one docked elsewhere moves to its startup frame, with the workspace's own split size (in some
/// workspaces the preview is not merely right of the Source but sits left of the Lumetri Color
/// column, or shares a nested split with it).
pub(crate) fn restore_program_monitor(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    use craft_behavior::DockSide;
    use craft_behavior::dock::{Action, DockPlacement, SplitSize};
    let panel = PanelKind::Program;
    if app.ui.dock.floating.iter().any(|window| window.contains(&panel)) {
        if let Some(viewport) = panel_viewport(app, panel) {
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Fullscreen(false));
        }
        // A pending full screen request for the window being docked again is void; a Source
        // request queued in the same control drain is left alone.
        ctx.data_mut(|d| d.remove::<PendingFullscreen>(fullscreen_pending_key(PanelKind::Program)));
        // A floating preview has to be closed before it can be docked again; it is reopened below.
        app.apply_dock(Action::close(panel))?;
    }
    // Closing then restoring should not bring back a refloating panel from the closed-floating list.
    app.ui.closed_floating.retain(|(p, _)| *p != panel);
    // Where this workspace starts the preview, from its saved (or built-in) layout. Restoring an
    // already correct layout stays a no-op because Move and the resize below change nothing.
    let template = crate::dock::workspace_id(&app.workspaces, &app.ui.workspace)
        .and_then(|id| app.workspaces.find(&id))
        .map(|w| w.layout.layout().clone())
        .unwrap_or_else(|| crate::dock::workspace(&app.ui.workspace));
    // Some workspaces start the preview as a tab beside other panels (Script: in the Source's
    // group) rather than in a frame of its own: it goes back into that group, at its tab position,
    // with the group's startup tab in front.
    if let Some((anchors, before, startup_front)) = startup_program_tab(&template)
        && let Some(anchor) = anchors.into_iter().find(|p| app.ui.dock.contains(p))
    {
        let placement = DockPlacement::tab(before.filter(|b| app.ui.dock.contains(b)));
        let moved = app.ui.dock.contains(&panel) && app.apply_dock(Action::move_beside(panel, anchor, placement.clone())).is_ok();
        if !moved {
            if app.ui.dock.contains(&panel) {
                app.apply_dock(Action::close(panel))?;
            }
            app.apply_dock(Action::open_at(panel, anchor, placement))?;
        }
        // Compute the front tab after Program is reopened: a saved Program front is now present.
        // A saved front tab that is still closed cannot be activated: fall back to the anchor.
        let front = if app.ui.dock.contains(&startup_front) { startup_front } else { anchor };
        app.apply_dock(Action::activate(front))?;
        // The startup layout shows the group's front tab, so the focus may not stay on the preview's
        // tab behind it, where a dock pass would bring it forward and change the layout.
        if app.ui.focused == panel {
            app.ui.focused = front;
        }
        ctx.request_repaint();
        return Ok(json!({"restored": "Program", "docked": true}));
    }
    let (mut anchor, zone, size) = startup_program_slot(&template).unwrap_or((PanelKind::Source, DockSide::End, SplitSize::Ratio(0.5)));
    // A workspace can put the preview beside a whole column rather than a single panel (Vertical
    // runs it down the right of the source/project/timeline column). Anchoring a panel would
    // insert it inside that column instead, so split the root itself in that case.
    let placement = if program_splits_the_root(&template) { DockPlacement::Edge(zone) } else { DockPlacement::Split(zone) };
    if !app.ui.dock.contains(&anchor) {
        // The panel the preview is docked against went away: use the Source, else bring the
        // anchor back, so the startup relationship can be rebuilt.
        if app.ui.dock.contains(&PanelKind::Source) && anchor != PanelKind::Source {
            anchor = PanelKind::Source;
        } else {
            app.show_panel(anchor);
        }
    }
    let place = |app: &mut FilmcraftApp, anchor: PanelKind| -> Result<(), String> {
        if app.ui.dock.contains(&panel) {
            match app.apply_dock(Action::move_beside(panel, anchor, placement.clone())) {
                Ok(()) => Ok(()),
                Err(_) => {
                    // A preview tabbed into the anchor's own group cannot move relative to it:
                    // take it out first and put it back beside the group.
                    app.apply_dock(Action::close(panel))?;
                    app.apply_dock(Action::open_at(panel, anchor, placement.clone()))
                }
            }
        } else {
            app.apply_dock(Action::open_at(panel, anchor, placement.clone()))
        }
    };
    if let Err(e) = place(app, anchor) {
        // The chosen anchor's frame may not accept splits in the user's edited layout: fall back
        // to the Source monitor rather than leaving the preview where it was.
        if anchor == PanelKind::Source {
            return Err(e);
        }
        anchor = PanelKind::Source;
        if !app.ui.dock.contains(&anchor) {
            app.show_panel(anchor);
        }
        place(app, anchor)?;
    }
    // The startup split size, not the half-and-half a fresh split uses.
    if let Some(path) = program_split_path(app.ui.dock.root.as_ref()) {
        app.apply_dock(Action::resize_split(path, size))?;
    }
    // the restored preview's tab is the one shown in its group
    app.apply_dock(Action::activate(panel))?;
    app.ui.focused = panel;
    ctx.request_repaint();
    Ok(json!({"restored": "Program", "docked": true}))
}

/// The Program Monitor's slot in a startup layout: the panel to dock beside (a shown tab of the
/// group on the other side), the side the preview takes, and the split's size.
fn startup_program_slot(layout: &crate::dock::Layout) -> Option<(PanelKind, craft_behavior::DockSide, craft_behavior::dock::SplitSize)> {
    use craft_behavior::Axis;
    use craft_behavior::DockSide;
    use craft_behavior::dock::{Node, SplitSize};
    fn shown(node: &Node<PanelKind>) -> Option<PanelKind> {
        match node {
            Node::Tabs { panels, active, .. } => panels.get(*active).or_else(|| panels.first()).copied(),
            Node::Split { first, second, .. } => shown(first).or_else(|| shown(second)),
            _ => None,
        }
    }
    fn walk(node: &Node<PanelKind>) -> Option<(PanelKind, DockSide, SplitSize)> {
        let Node::Split { axis, size, first, second, .. } = node else { return None };
        // Walk down to the split whose child *is* the preview's group, so a split higher up (a
        // whole canvas row) does not donate its own size and sibling.
        // The side follows the split's axis: a Program below its anchor is `Bottom`, not `End`.
        if is_program_group(first) {
            let side = if *axis == Axis::Y { DockSide::Top } else { DockSide::Start };
            return Some((shown(second)?, side, *size));
        }
        if is_program_group(second) {
            let side = if *axis == Axis::Y { DockSide::Bottom } else { DockSide::End };
            return Some((shown(first)?, side, *size));
        }
        walk(first).or_else(|| walk(second))
    }
    walk(layout.root.as_ref()?)
}

/// The Program Monitor's tab in a startup layout that shows it among other tabs: a panel of its
/// group to dock beside, the tab it comes before (none when it is the last), and the group's
/// shown tab.
fn startup_program_tab(layout: &crate::dock::Layout) -> Option<(Vec<PanelKind>, Option<PanelKind>, PanelKind)> {
    use craft_behavior::dock::Node;
    fn walk(node: &Node<PanelKind>) -> Option<(Vec<PanelKind>, Option<PanelKind>, PanelKind)> {
        match node {
            Node::Tabs { panels, active, .. } if panels.len() > 1 => {
                let at = panels.iter().position(|p| *p == PanelKind::Program)?;
                // Every other tab is a possible anchor: the first one still docked is used, so a
                // closed Source does not send the restore down the split branch while Effect
                // Controls still sits in the saved group.
                let anchors: Vec<PanelKind> = panels.iter().copied().filter(|p| *p != PanelKind::Program).collect();
                let front = panels.get(*active).copied().or_else(|| anchors.first().copied())?;
                Some((anchors, panels.get(at + 1).copied(), front))
            }
            Node::Split { first, second, .. } => walk(first).or_else(|| walk(second)),
            _ => None,
        }
    }
    walk(layout.root.as_ref()?)
}

fn is_program_group(node: &craft_behavior::dock::Node<PanelKind>) -> bool {
    matches!(node, craft_behavior::dock::Node::Tabs { panels, .. } if panels.contains(&PanelKind::Program))
}

/// Is the preview a direct child of the startup layout's root split? Then its sibling is a whole
/// subtree (the Vertical workspace), which no single-panel anchor can put back.
fn program_splits_the_root(layout: &crate::dock::Layout) -> bool {
    matches!(
        layout.root.as_ref(),
        Some(craft_behavior::dock::Node::Split { first, second, .. })
            if is_program_group(first) || is_program_group(second)
    )
}

/// The path from the root to the split whose child is the Program Monitor's group, if any.
fn program_split_path(root: Option<&craft_behavior::dock::Node<PanelKind>>) -> Option<Vec<bool>> {
    use craft_behavior::dock::Node;
    fn walk(node: &Node<PanelKind>, path: &mut Vec<bool>) -> Option<Vec<bool>> {
        let Node::Split { first, second, .. } = node else { return None };
        if is_program_group(first) || is_program_group(second) {
            return Some(path.clone());
        }
        path.push(false);
        if let Some(found) = walk(first, path) {
            return Some(found);
        }
        path.pop();
        path.push(true);
        let found = walk(second, path);
        path.pop();
        found
    }
    walk(root?, &mut Vec::new())
}

/// What a pending fullscreen request asks the monitor's native window for.
#[derive(Clone, Copy)]
enum FullscreenRequest {
    /// Full screen on the display at this index.
    On(usize),
    Off,
}

/// A monitor full screen request waiting for its floating window's native window.
#[derive(Clone, Copy)]
struct PendingFullscreen {
    panel: PanelKind,
    want: FullscreenRequest,
    /// Whether the display was already asked for (sent once, when the window first exists).
    sent: bool,
    tries: u8,
}

/// The native window the dock area showed `panel`'s floating window in last pass.
fn panel_viewport(app: &FilmcraftApp, panel: PanelKind) -> Option<egui::ViewportId> {
    app.dock_windows.iter().find(|(p, _)| *p == panel).map(|(_, viewport)| *viewport)
}

/// Re-send a pending monitor fullscreen request for a few frames until its native window exists
/// and reports the requested state (or the platform refuses it).
pub fn apply_pending_monitor_fullscreen(app: &FilmcraftApp, ctx: &egui::Context) {
    for panel in [PanelKind::Program, PanelKind::Source] {
        apply_pending_monitor_fullscreen_for(app, ctx, panel);
    }
}

fn apply_pending_monitor_fullscreen_for(app: &FilmcraftApp, ctx: &egui::Context, panel: PanelKind) {
    let key = fullscreen_pending_key(panel);
    let Some(mut pending) = ctx.data(|d| d.get_temp::<PendingFullscreen>(key)) else { return };
    let floating = app.ui.dock.floating.iter().any(|window| window.contains(&pending.panel));
    if !floating || pending.tries >= 60 {
        ctx.data_mut(|d| d.remove::<PendingFullscreen>(key));
        return;
    }
    pending.tries = pending.tries.saturating_add(1);
    if let Some(viewport) = panel_viewport(app, pending.panel) {
        let now = ctx.input_for(viewport, |i| i.viewport().fullscreen.unwrap_or(false));
        let done = match pending.want {
            FullscreenRequest::On(display) => {
                if !pending.sent {
                    ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::SetMonitor(display));
                    pending.sent = true;
                    false
                } else {
                    now
                }
            }
            FullscreenRequest::Off => {
                if now {
                    ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Fullscreen(false));
                }
                !now
            }
        };
        if done {
            ctx.data_mut(|d| d.remove::<PendingFullscreen>(key));
            return;
        }
    }
    ctx.data_mut(|d| d.insert_temp(key, pending));
    ctx.request_repaint();
}

/// Maximize `p`, or restore the layout when a panel is maximized (also the panel menu's Maximize /
/// Restore Frame). Only a docked panel maximizes; a maximized panel that has since been closed or
/// floated counts as restored.
pub(crate) fn toggle_maximize(app: &mut FilmcraftApp, p: PanelKind) -> Value {
    use crate::dock::LayoutExt as _;
    let current = app.ui.keys.maximized.filter(|q| app.ui.dock.is_docked(*q));
    app.ui.keys.maximized = if current.is_some() || !app.ui.dock.is_docked(p) { None } else { Some(p) };
    if let Some(p) = app.ui.keys.maximized {
        let _ = app.apply_dock(craft::behavior::dock::Action::activate(p));
        app.ui.focused = p;
    }
    json!({"maximized": app.ui.keys.maximized.map(|p| p.context_name())})
}

/// The visible panel under the pointer, from the dock's own hit query: the window holding the pointer answers with
/// the panel of the group on its top layer there.
fn panel_under_pointer(app: &FilmcraftApp, ctx: &egui::Context) -> Option<PanelKind> {
    let dock = app.dock_id?;
    let viewports = std::iter::once(egui::ViewportId::ROOT).chain(app.dock_windows.iter().map(|(_, viewport)| *viewport));
    let at = viewports.into_iter().find_map(|viewport| ctx.input_for(viewport, |i| i.pointer.latest_pos()))?;
    DockTargets::<PanelKind>::panel_at(ctx, dock, at)
}

/// Visible panels in layout order (the active tab of each frame), without the narrow Tools and
/// Audio Meters strips, which panel cycling skips.
fn visible_panels(app: &FilmcraftApp) -> Vec<PanelKind> {
    use crate::dock::LayoutExt as _;
    let mut v = app.ui.dock.visible_panels();
    v.retain(|p| !matches!(p, PanelKind::Tools | PanelKind::AudioMeters));
    v
}

fn cycle_panel(app: &mut FilmcraftApp, next: bool) -> Value {
    let v = visible_panels(app);
    if v.is_empty() {
        return Value::Null;
    }
    let i = v.iter().position(|p| *p == app.ui.focused).unwrap_or(0);
    let j = if next { (i + 1) % v.len() } else { (i + v.len() - 1) % v.len() };
    app.ui.focused = v[j];
    json!({"focused": v[j].context_name()})
}

/// The document key of `panel`'s search field, for the panels that have one. The field sets it with
/// `Props::doc_key`, and Select Find Box focuses the field by it. The Export mode's preset search has its own key.
pub(crate) fn find_key(panel: PanelKind) -> Option<DocKey> {
    match panel {
        PanelKind::Project => Some(DocKey::new("filmcraft.find-project")),
        PanelKind::Effects => Some(DocKey::new("filmcraft.find-effects")),
        PanelKind::Text => Some(DocKey::new("filmcraft.find-text")),
        _ => None,
    }
}

/// The document key of the Export mode's preset search field.
pub(crate) fn export_presets_find_key() -> DocKey {
    DocKey::new("filmcraft.find-export-presets")
}

/// Moves key focus to the search field of `panel`, or of the Export presets in Export mode; the reply says whether
/// one is showing.
fn focus_find_box(ctx: &egui::Context, mode: crate::state::Mode, panel: PanelKind) -> Value {
    let key = if mode == crate::state::Mode::Export { Some(export_presets_find_key()) } else { find_key(panel) };
    let focused = key.is_some_and(|key| request_focus(ctx, FocusTarget::Doc(key)));
    json!({"panel": panel.context_name(), "focused": focused})
}

/// Scrolls the timeline by one screen of its time area, forward or back. With no timeline row shown there is no
/// screen to page by: nothing changes and the result says so.
fn screen_page(app: &mut FilmcraftApp, forward: bool) -> Result<Value, String> {
    let Some(row) = app.tl.rows.first() else { return Err("the timeline is not shown".into()) };
    let width = f64::from(row.rect.right() - row.lane_left);
    let tv = &mut app.ui.timeline;
    let page = craft::timeline::Tick::from_seconds_f64(width / tv.time.points_per_second.max(1e-6));
    tv.time.start = if forward { tv.time.start.saturating_add(page) } else { tv.time.start.saturating_sub(page).max(craft::timeline::Tick::ZERO) };
    Ok(json!({"scroll": tv.time.start.seconds()}))
}

// ------------------------------------------------------------------ playback and timeline

fn play_range(app: &mut FilmcraftApp, preroll: bool) -> Result<Value, String> {
    let seq = app.session.active_sequence().ok_or("no sequence is open")?;
    let fd = seq.settings.frame_rate.frame_duration();
    let end = marked_end(seq.mark_out, seq.settings.frame_rate).unwrap_or(seq.duration());
    let start = if preroll {
        let i = seq.mark_in.unwrap_or(filmcraft_time::Tick::ZERO);
        let pre = filmcraft_time::Tick::from_seconds_f64(app.session.prefs.playback.preroll_seconds);
        (i - pre).max(filmcraft_time::Tick::ZERO)
    } else {
        app.session.playhead()
    };
    let stop = if preroll { end + filmcraft_time::Tick::from_seconds_f64(app.session.prefs.playback.postroll_seconds) } else { end };
    // Plain marked playback includes Out but stops after its frame. Extended
    // preroll/postroll playback retains its existing boundary behavior.
    let rest_at = if preroll { None } else { Some(seq.mark_out.unwrap_or((end - fd).max(filmcraft_time::Tick::ZERO))) };
    app.session.set_playhead(start);
    app.play(1.0);
    app.playback.stop_at = Some(stop);
    app.playback.rest_at = rest_at;
    Ok(json!({"from": start.0, "to": stop.0}))
}

fn all_heights(app: &mut FilmcraftApp, expand: bool) -> Value {
    let tv = &mut app.ui.timeline;
    let target = if expand { 120.0 } else { MIN_TRACK_H };
    let at_target = tv.video_track_h == target && tv.audio_track_h == target;
    match (at_target, app.ui.keys.saved_heights) {
        // pressing again restores the heights from before
        (true, Some([v, a])) => {
            tv.video_track_h = v;
            tv.audio_track_h = a;
            app.ui.keys.saved_heights = None;
        }
        _ => {
            app.ui.keys.saved_heights = Some([tv.video_track_h, tv.audio_track_h]);
            tv.video_track_h = target;
            tv.audio_track_h = target;
        }
    }
    json!({"videoTrackHeight": tv.video_track_h, "audioTrackHeight": tv.audio_track_h})
}

fn begin_text_editing(app: &mut FilmcraftApp) -> Result<Value, String> {
    let list = app.session.execute("graphics.list", json!({})).map_err(|e| e.to_string())?;
    let layers = list["layers"].as_array().cloned().unwrap_or_default();
    let is_text = |l: &Value| l["kind"] == json!("text");
    let pick = app
        .session
        .state
        .graphic_layers
        .first()
        .and_then(|i| layers.iter().find(|l| l["layer"].as_u64() == Some(*i as u64) && is_text(l)))
        .or_else(|| layers.iter().rev().find(|l| is_text(l)))
        .ok_or("the graphic has no text layer")?;
    let (clip, layer) = (list["clip"].as_u64().unwrap_or(0), pick["layer"].as_u64().unwrap_or(0) as usize);
    let len = pick["text"].as_str().map_or(0, |text| text.chars().count());
    app.session.execute("graphics.selectLayer", json!({"clip": clip, "layers": [layer]})).map_err(|e| e.to_string())?;
    // like Premiere, the whole text is selected so typing replaces it
    crate::panels::graphics::session::start(app, clip, layer, TextSelection::new(0, len));
    app.show_panel(PanelKind::Program);
    Ok(json!({"clip": clip, "layer": layer}))
}

// ------------------------------------------------------------------ Text panel (transcript)

fn text_panel(app: &mut FilmcraftApp, op: &str) -> Result<Value, String> {
    if op == "focusSelectedCaption" {
        if app.ui.mode != crate::state::Mode::Edit || app.ui.fullscreen_program {
            return Err("caption text focus is unavailable while the editing dock is hidden".into());
        }
        let [caption] = app.session.state.caption_selection.as_slice() else {
            return Err("select exactly one caption to edit its text".into());
        };
        let caption = *caption;
        let Some(seq_id) = app.session.state.active_sequence else {
            return Err("open a sequence and select one caption to edit its text".into());
        };
        let Some(seq) = app.session.active_sequence() else {
            return Err("open a sequence and select one caption to edit its text".into());
        };
        let Some((track_id, _)) = seq.find_caption(caption) else {
            return Err("the selected caption is no longer available".into());
        };
        let Some(track) = seq.caption_tracks.iter().find(|track| track.id == track_id) else {
            return Err("the selected caption track is no longer available".into());
        };
        if track.locked {
            app.ui.caption_text_focus = None;
            return Err("unlock the caption track before editing its text".into());
        }
        if app.ui.keys.maximized == Some(PanelKind::Timeline) {
            app.ui.keys.maximized = None;
        } else if app.ui.keys.maximized.is_some_and(|panel| panel != PanelKind::Text) {
            return Err("restore the maximized panel before focusing caption text".into());
        }
        app.ui.text_tab = "Captions".into();
        app.ui.caption_track = Some(track_id);
        app.ui.caption_search.clear();
        app.ui.caption_text_focus = Some((app.session.document_epoch, seq_id, track_id, caption));
        app.show_panel(PanelKind::Text);
        return Ok(json!({"caption": caption.0, "track": track_id.0}));
    }
    if op == "showProgramTranscript" {
        app.show_panel(PanelKind::Text);
        app.ui.text_tab = "Transcript".into();
        return Ok(json!({"tab": "Transcript"}));
    }
    if app.ui.text_tab != "Transcript" {
        // the Captions tab: Delete / Ripple Delete act on the selected captions
        return match op {
            "delete" => app.session.execute("edit.clear", json!({})).map_err(|e| e.to_string()),
            "rippleDelete" => app.session.execute("edit.rippleDelete", json!({})).map_err(|e| e.to_string()),
            _ => Ok(Value::Null),
        };
    }
    let selected = crate::panels::text::transcript::selection(app);
    let content = app.transcript_cache.content(&app.session);
    let (words, paras) = (content.words(), &content.paragraphs);
    if words.is_empty() {
        return Err("the sequence has no transcript".into());
    }
    let n = words.len();
    let para_of = |i: usize| paras.iter().position(|p| p.contains(&i)).unwrap_or(0);
    // a selection left over from a longer transcript (e.g. after `transcript.extract` over the control channel) counts as none, as when drawing
    let (anchor, cur) = selected.filter(|(a, b)| *a < n && *b < n).unwrap_or_else(|| {
        let i = content.word_at(app.session.playhead()).unwrap_or(0);
        (i, i)
    });
    let line = |i: usize, d: i64| -> usize {
        let p = para_of(i) as i64 + d;
        if p < 0 { 0 } else { paras.get(p as usize).map_or(n - 1, |r| r.start) }
    };
    let (to, extend) = match op {
        "prevWord" => (cur.saturating_sub(1), false),
        "nextWord" => ((cur + 1).min(n - 1), false),
        "selectPrevWord" => (cur.saturating_sub(1), true),
        "selectNextWord" => ((cur + 1).min(n - 1), true),
        "prevLine" => (line(cur, -1), false),
        "nextLine" => (line(cur, 1), false),
        "selectPrevLine" => (line(cur, -1), true),
        "selectNextLine" => (line(cur, 1), true),
        "segmentStart" => (paras[para_of(cur)].start, false),
        "segmentEnd" => (paras[para_of(cur)].end - 1, false),
        "selectToSegmentStart" => (paras[para_of(cur)].start, true),
        "selectToSegmentEnd" => (paras[para_of(cur)].end - 1, true),
        "delete" | "rippleDelete" => {
            let Some((a, b)) = selected else { return Err("select text in the transcript".into()) };
            let cmd = if op == "delete" { "transcript.lift" } else { "transcript.extract" };
            let r = app.session.execute(cmd, json!({"from": a.min(b), "to": a.max(b)})).map_err(|e| e.to_string())?;
            app.ui.transcript_sel = None;
            return Ok(r);
        }
        _ => return Err(format!("unknown Text panel command `{op}`")),
    };
    app.ui.transcript_sel = Some(if extend { (anchor, to) } else { (to, to) });
    // the playhead follows the caret
    app.session.set_playhead(words[to].start);
    Ok(json!({"selection": [anchor.min(to), anchor.max(to)], "word": to}))
}

#[cfg(test)]
mod transcript_selection_tests {
    use serde_json::{Value, json};

    #[test]
    fn prev_word_after_the_transcript_shrank_under_the_selection_does_not_panic() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let a = session.active_sequence().unwrap().audio_tracks[0].items[0].clone();
        let tk = |s: f64| a.source_in.0 + (s * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
        let words: Vec<Value> = ["one", "two", "three", "four"]
            .iter()
            .enumerate()
            .map(|(i, w)| json!({"text": w, "start": tk(0.5 + i as f64 * 0.5), "end": tk(0.9 + i as f64 * 0.5)}))
            .collect();
        session.execute("transcript.set", json!({"item": a.item.0, "transcript": {"language": "en", "words": words}})).unwrap();
        let mut app = crate::FilmcraftApp::new(session, &egui::Context::default());
        app.ui.text_tab = "Transcript".into();
        app.ui.transcript_sel = Some((3, 3));
        // the transcript shrinks behind the panel's back, as with `transcript.extract` over the control channel
        app.session.execute("transcript.extract", json!({"from": 0, "to": 1})).unwrap();
        assert_eq!(filmcraft_engine::transcript::sequence_words(&app.session).len(), 2);
        let r = super::text_panel(&mut app, "prevWord").unwrap();
        let (sa, sb) = app.ui.transcript_sel.unwrap();
        assert!(sa < 2 && sb < 2, "selection {sa}..{sb} outside the 2-word transcript");
        assert_eq!(r["word"], json!(sb));
    }
}

#[cfg(test)]
mod selected_caption_focus_tests {
    use serde_json::json;

    use super::text_panel;
    use crate::FilmcraftApp;
    use crate::dock::PanelKind;

    fn app_with_caption() -> (FilmcraftApp, filmcraft_project::ClipId, filmcraft_project::TrackId) {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let caption = session.execute("captions.add", json!({"text": "First caption", "time": 48000})).unwrap()["caption"].as_u64().unwrap();
        let id = filmcraft_project::ClipId(caption);
        let track = session.active_sequence().unwrap().caption_tracks[0].id;
        (FilmcraftApp::new(session, &egui::Context::default()), id, track)
    }

    #[test]
    fn selected_caption_focus_routes_only_one_unlocked_caption_to_its_text_field() {
        let (mut app, caption, track) = app_with_caption();
        app.session.state.caption_selection = vec![caption];

        let result = text_panel(&mut app, "focusSelectedCaption").unwrap();

        assert_eq!(result["caption"], json!(caption.0));
        assert_eq!(app.ui.text_tab, "Captions");
        assert_eq!(app.ui.caption_track, Some(track));
        assert_eq!(app.ui.caption_search, "");
        assert_eq!(app.ui.caption_text_focus, Some((app.session.document_epoch, app.session.state.active_sequence.unwrap(), track, caption)));
    }

    #[test]
    fn selected_caption_focus_rejects_no_selection_and_locked_tracks_without_changing_selection() {
        let (mut app, caption, track) = app_with_caption();
        app.session.execute("captions.select", json!({"captions": []})).unwrap();
        assert!(text_panel(&mut app, "focusSelectedCaption").is_err());
        assert!(app.ui.caption_text_focus.is_none());

        app.session.execute("captions.select", json!({"captions": [caption.0]})).unwrap();
        app.session.execute("captions.setTrack", json!({"track": track.0, "locked": true})).unwrap();
        assert!(text_panel(&mut app, "focusSelectedCaption").is_err());
        assert_eq!(app.session.state.caption_selection, vec![caption]);
        assert!(app.ui.caption_text_focus.is_none());
    }

    #[test]
    fn selected_caption_focus_rejects_modes_without_a_dock_before_changing_ui_state() {
        let (mut app, caption, _) = app_with_caption();
        app.ui.text_tab = "Transcript".into();
        app.ui.caption_search = "keep this".into();
        app.ui.keys.maximized = Some(PanelKind::Timeline);
        app.ui.mode = crate::state::Mode::Home;
        assert!(text_panel(&mut app, "focusSelectedCaption").is_err());
        assert_eq!(app.ui.text_tab, "Transcript");
        assert_eq!(app.ui.caption_search, "keep this");
        assert_eq!(app.ui.keys.maximized, Some(PanelKind::Timeline));
        assert!(app.ui.caption_text_focus.is_none());

        app.ui.mode = crate::state::Mode::Edit;
        app.ui.fullscreen_program = true;
        assert!(text_panel(&mut app, "focusSelectedCaption").is_err());
        assert_eq!(app.ui.text_tab, "Transcript");
        assert_eq!(app.ui.caption_search, "keep this");
        assert_eq!(app.ui.keys.maximized, Some(PanelKind::Timeline));
        assert_eq!(app.session.state.caption_selection, vec![caption]);
        assert!(app.ui.caption_text_focus.is_none());
    }

    #[test]
    fn floating_text_is_revealed_by_clearing_the_maximized_timeline() {
        let (mut app, caption, _) = app_with_caption();
        app.show_panel(PanelKind::Text);
        app.apply_dock(craft::behavior::dock::Action::float(PanelKind::Text, crate::dock::rect_of([10.0, 20.0, 400.0, 300.0]))).unwrap();
        assert!(app.ui.dock.floating.iter().any(|window| window.contains(&PanelKind::Text)));
        app.ui.keys.maximized = Some(PanelKind::Timeline);

        text_panel(&mut app, "focusSelectedCaption").unwrap();

        assert_eq!(app.ui.keys.maximized, None);
        assert_eq!(app.ui.caption_text_focus.unwrap().3, caption);
    }
}
