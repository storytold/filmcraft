//! Keyboard parity (M3.12): every Premiere-table entry names a real command, the active key sets
//! have no conflicts in the new commands, and a few of the new keys pressed headlessly.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_engine::Session;
use filmcraft_engine::shortcut_presets as presets;
use filmcraft_engine::shortcuts::{PREMIERE_PRESET, Platform};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn new() -> Self {
        Self::with_session(demo_session())
    }

    fn with_session(s: Session) -> Self {
        let (tx, rx) = channel();
        let mut app = FilmcraftApp::new(s).with_control(rx);
        app.hooks.open_path = Some(Box::new(|_, _| Ok(())));
        let harness = build(builder(), app);
        start(Driver { harness, tx })
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
        self.frames(2);
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }
}

/// Rejected pointer counts must preserve the editor and allow later MCP-default and double clicks.
#[test]
fn rejected_pointer_counts_leave_the_ui_usable() {
    let mut d = Driver::new();
    let project = d.app().session.project.clone();
    for (method, params) in [
        ("ui.click", json!({"id": "tools.Razor", "count": u64::MAX})),
        ("ui.drag", json!({"from": {"id": "tools.Razor"}, "to": {"id": "tools.Selection"}, "steps": u64::MAX})),
    ] {
        let (req, reply) = ControlRequest::new(method, params);
        d.tx.send(req).unwrap();
        d.frames(3);
        let response = reply.try_recv().expect("invalid counts must be answered without queuing input");
        assert_eq!(response["ok"], false, "{response}");
        assert_eq!(d.app().ui.tool, filmcraft_ui_egui::state::Tool::Selection);
        assert_eq!(*d.app().session.project, *project);
    }
    d.ok("ui.click", json!({"id": "tools.Razor", "count": null}));
    d.frames(3);
    assert_eq!(d.app().ui.tool, filmcraft_ui_egui::state::Tool::Razor);
    d.ok("ui.click", json!({"id": "tools.Selection", "count": 2}));
    d.frames(3);
    assert_eq!(d.app().ui.tool, filmcraft_ui_egui::state::Tool::Selection);
    assert_eq!(*d.app().session.project, *project);
}

/// Ids added for keyboard parity (engine + UI).
fn new_ids() -> Vec<String> {
    let mut v: Vec<String> = filmcraft_engine::keyboard::commands().iter().map(|c| c.id.to_string()).collect();
    v.extend(filmcraft_ui_egui::panels::keyboard::COMMANDS.iter().map(|c| c.id.to_string()));
    v
}

#[test]
fn premiere_table_has_no_dangling_ids_or_new_conflicts() {
    let ui: Vec<String> = filmcraft_ui_egui::menus::external_commands().into_iter().map(|c| c.id).collect();
    for (id, keys, panel) in presets::premiere() {
        assert!(filmcraft_engine::find_command(id).is_some() || ui.iter().any(|u| u == id), "Premiere table: `{id}` ({keys} {panel}) is not a command");
    }
    for (id, _, _) in presets::FILMCRAFT_PANEL.iter().chain(presets::PREMIERE_PANEL) {
        assert!(filmcraft_engine::find_command(id).is_some() || ui.iter().any(|u| u == id), "panel table: `{id}` is not a command");
    }
    let mut s = Session::default();
    s.shortcuts.register_external(filmcraft_ui_egui::menus::external_commands());
    let new = new_ids();
    for preset in [None, Some(PREMIERE_PRESET)] {
        if let Some(p) = preset {
            s.shortcuts.load_preset(p).unwrap();
        }
        for (ctx, key, ids) in s.shortcuts.conflicts(Platform::Mac) {
            assert!(!ids.iter().any(|i| new.contains(i)), "{preset:?}: {key} in {ctx} is bound to {ids:?}");
        }
    }
    // the Premiere preset binds every new command that Premiere has a key for
    for id in [
        "timeline.selectClipAtPlayhead",
        "file.exportFrame",
        "window.maximizeFrame",
        "timeline.nudgeRight",
        "clip.volumeUp",
        "mixer.showHideTracks",
        "mixer.meterInputOnly",
    ] {
        assert!(!s.shortcuts.for_command(id).is_empty(), "{id} has no key in the Premiere preset");
    }
}

#[test]
fn new_keys_work_in_the_app() {
    let mut d = Driver::new();
    let seq = d.exec("sequence.inspect", json!({}));
    let v1 = seq["video"][0]["items"].as_array().unwrap().clone();
    let second = &v1[1];
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));

    // D selects the clip at the playhead
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip), "D selects the clip under the playhead");

    // Cmd+Right (Timeline panel): nudge one frame right; undoable
    d.key("Cmd+Right");
    let rate = d.app().session.sequence_rate();
    let now = d.exec("sequence.inspect", json!({}))["video"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["clip"].as_u64() == Some(clip))
        .map(|i| i["start"].as_i64().unwrap())
        .unwrap();
    assert_eq!(now, start + rate.tick_of(1).0);
    d.key("Cmd+Z");

    // Cmd+0 toggles all video targets
    let n0 = d.app().session.targeting().targeted.len();
    d.key("Cmd+0");
    assert!(d.app().session.targeting().targeted.len() < n0);
    d.key("Cmd+0");
    assert_eq!(d.app().session.targeting().targeted.len(), n0);

    // Shift+` maximizes the focused frame, again restores it
    d.key("Shift+`");
    assert_eq!(d.app().ui.keys.maximized, Some(filmcraft_ui_egui::dock::PanelKind::Timeline));
    let r = d.ok("ui.elements", json!({"prefix": "panel."}));
    let frames: Vec<&Value> = r.as_array().unwrap().iter().filter(|e| e["id"].as_str().is_some_and(|i| !i["panel.".len()..].contains('.'))).collect();
    assert_eq!(frames.len(), 1, "only the maximized panel is laid out: {r}");
    d.key("Shift+`");
    assert_eq!(d.app().ui.keys.maximized, None);

    // Shift+= expands all tracks, pressing again restores
    let h0 = d.app().ui.timeline.video_track_h;
    d.key("Shift+=");
    assert!(d.app().ui.timeline.video_track_h > h0);
    d.key("Shift+=");
    assert_eq!(d.app().ui.timeline.video_track_h, h0);

    // Ctrl+Shift+. cycles panel focus
    d.key("Ctrl+Shift+.");
    assert_ne!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Timeline);

    // Project panel: Down moves the selection; Shift+\ toggles the view
    d.focus("Project");
    // the Icon view shows a bin's clips (sub-bins are folder cards): open the first bin in place
    let bin = d.app().session.project.root.children.iter().find_map(|e| if let filmcraft_project::BinEntry::Bin(b) = e { Some(b.id.0) } else { None }).unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.exec("project.select", json!({"items": []}));
    d.key("Down");
    assert_eq!(d.app().session.state.project_selection.len(), 1);
    let first = d.app().session.state.project_selection[0];
    d.key("Down");
    assert_ne!(d.app().session.state.project_selection[0], first);
    let view0 = d.app().session.prefs.project_panel.view.mode;
    d.key("Shift+\\");
    assert_ne!(d.app().session.prefs.project_panel.view.mode, view0);

    // Cmd+Shift+1 zooms the Program monitor to 100%
    d.key("Cmd+Shift+1");
    assert_eq!(d.app().ui.program.zoom, Some(1.0));
    d.key("Cmd+Shift+0");
    assert_eq!(d.app().ui.program.zoom, None);
}

/// Maximize Frame Under Cursor matches the pointer only against the panels of the window
/// holding it: a panel floated into its own OS window has that window's coordinates, which
/// overlap the main window's.
#[test]
fn maximize_under_cursor_ignores_native_window_rects() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::new();
    // A stand-in for OS windows: each native viewport runs its own frame, with no input.
    egui::Context::set_immediate_viewport_renderer(|ctx, mut viewport| {
        let size = viewport.builder.inner_size.unwrap_or(egui::vec2(400.0, 300.0));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let info = egui::ViewportInfo { inner_rect: Some(screen), ..Default::default() };
        let id = viewport.ids.this;
        let input = egui::RawInput { viewport_id: id, viewports: std::iter::once((id, info)).collect(), screen_rect: Some(screen), ..Default::default() };
        ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui)).textures_delta.clear();
    });
    d.harness.ctx.set_embed_viewports(false);
    // The main window reports its outer rect, as under X11: without a display variable craft-ui
    // otherwise takes the session for Wayland and keeps floating windows in-window.
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().outer_rect =
        Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0)));
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "Info", "rect": [0, 0, 700, 500]}}));
    d.frames(4);
    let elements = d.ok("ui.elements", json!({"prefix": "panel."}));
    let elements = elements.as_array().unwrap();
    let rect = |e: &Value| {
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
    };
    let floated = elements.iter().find(|e| e["id"] == "panel.Info").unwrap();
    assert!(floated["window"].is_u64(), "the native window's body carries its window: {floated}");
    let (under, pos) = elements
        .iter()
        .filter(|e| e["window"].is_null())
        .find_map(|e| {
            let panel = PanelKind::from_name(e["id"].as_str()?.strip_prefix("panel.")?)?;
            let overlap = rect(e).intersect(rect(floated));
            overlap.is_positive().then(|| (panel, overlap.center()))
        })
        .expect("a main-window panel overlaps the native window's body rect");
    d.harness.event(egui::Event::PointerMoved(pos));
    d.key("`");
    assert_eq!(d.app().ui.keys.maximized, Some(under));
}

/// Select Next / Previous Panel skip the narrow Tools and Audio Meters strips.
#[test]
fn panel_cycling_skips_tools_and_audio_meters() {
    use filmcraft_ui_egui::dock::{LayoutExt as _, PanelKind};
    let mut d = Driver::new();
    let shown = d.app().ui.dock.visible_panels();
    assert!(shown.contains(&PanelKind::Tools) && shown.contains(&PanelKind::AudioMeters), "{shown:?}");
    for key in ["Ctrl+Shift+.", "Ctrl+Shift+,"] {
        let mut seen = Vec::new();
        for _ in 0..shown.len() * 2 {
            d.key(key);
            seen.push(d.app().ui.focused);
        }
        assert!(!seen.contains(&PanelKind::Tools) && !seen.contains(&PanelKind::AudioMeters), "{key}: {seen:?}");
        assert!(seen.len() > 1 && seen.iter().any(|p| *p != seen[0]), "{key} cycles: {seen:?}");
    }
}

/// The Audio Track Mixer's Show/Hide Tracks (Cmd+Alt+T) and Meter Input(s) Only (Ctrl+Shift+I)
/// keys with the mixer focused, and the two commands run from another panel.
#[test]
fn audio_track_mixer_keys_open_show_hide_and_toggle_meter_input_only() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.focus("AudioTrackMixer");
    let dialog = |d: &mut Driver| !d.ok("ui.elements", json!({"prefix": "mixer.showHide.A1"})).as_array().unwrap().is_empty();
    assert!(!dialog(&mut d));
    d.key("Cmd+Alt+T");
    assert!(dialog(&mut d), "Cmd+Alt+T opens Show/Hide Tracks");
    d.ok("ui.click", json!({"id": "mixer.showHide.ok"}));
    d.frames(2);
    assert!(!dialog(&mut d), "OK closes it");
    assert!(!d.app().ui.mixer_meter_input_only);
    d.key("Ctrl+Shift+I");
    assert!(d.app().ui.mixer_meter_input_only, "Ctrl+Shift+I turns Meter Input(s) Only on");
    d.key("Ctrl+Shift+I");
    assert!(!d.app().ui.mixer_meter_input_only, "and off again");
    // the commands, from anywhere: Show/Hide Tracks brings the mixer forward
    d.focus("Timeline");
    let r = d.ok("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": {"on": true}}));
    assert_eq!(r, json!({"meterInputOnly": true}));
    d.ok("ui.menu.invoke", json!({"id": "mixer.showHideTracks"}));
    d.frames(2);
    assert!(dialog(&mut d), "mixer.showHideTracks opens the dialog");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::AudioTrackMixer);
}

/// `mixer.meterInputOnly` refuses parameters that are not an object and leaves the option as it
/// was; null parameters toggle it.
#[test]
fn meter_input_only_refuses_parameters_that_are_not_an_object() {
    let mut d = Driver::new();
    assert!(!d.app().ui.mixer_meter_input_only);
    for params in [json!(true), json!(1), json!("on"), json!([true])] {
        let (req, reply) = ControlRequest::new("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": params}));
        d.tx.send(req).unwrap();
        d.frames(3);
        let response = reply.try_recv().expect("the command is answered");
        assert_eq!(response["ok"], false, "{params}: {response}");
        assert!(!d.app().ui.mixer_meter_input_only, "{params} leaves Meter Input(s) Only off");
    }
    let r = d.ok("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": null}));
    assert_eq!(r, json!({"meterInputOnly": true}));
}

/// Off macOS the menus show `Ctrl+…`, so that is what agents send: a `Ctrl` chord through
/// `ui.key` (and `ctrl` in `ui.click` modifiers) must act like the physical key, which egui-winit
/// reports as `ctrl` + `command`. Bindings are written `Cmd+…`, so this failed to match (#245).
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_chords_fire_shortcuts_off_macos() {
    let mut d = Driver::new();
    let seq = d.exec("sequence.inspect", json!({}));
    let second = &seq["video"][0]["items"].as_array().unwrap()[1];
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    let start_of = |d: &mut Driver| {
        d.exec("sequence.inspect", json!({}))["video"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["clip"].as_u64() == Some(clip))
            .map(|i| i["start"].as_i64().unwrap())
            .unwrap()
    };
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip));
    // Ctrl+Right nudges one frame right, like Cmd+Right; Ctrl+Z undoes it
    let rate = d.app().session.sequence_rate();
    d.key("Ctrl+Right");
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0, "Ctrl+Right nudges");
    d.key("Ctrl+Z");
    assert_eq!(start_of(&mut d), start, "Ctrl+Z undoes");
    // the same chord spelt with the modifier flag
    d.ok("ui.key", json!({"key": "Right", "ctrl": true}));
    d.frames(3);
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0, "`ctrl: true` nudges");
    d.ok("ui.key", json!({"key": "Z", "ctrl": true}));
    d.frames(3);
    assert_eq!(start_of(&mut d), start, "`ctrl: true` undoes");
    // and the bare key still does not
    d.key("Z");
    assert_eq!(start_of(&mut d), start);
}

#[test]
fn delete_key_clears_the_selected_timeline_clip() {
    // #243: on Windows and Linux keyboards Delete is the forward-delete key; with the Timeline
    // focused it ran Project ▸ Clear (nothing selected there), so the clip stayed.
    let mut d = Driver::new();
    let items = |d: &mut Driver| d.exec("sequence.inspect", json!({}))["video"][0]["items"].as_array().unwrap().clone();
    let second = items(&mut d)[1].clone();
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip), "D selects the clip under the playhead");
    d.key("Delete");
    assert!(!items(&mut d).iter().any(|i| i["clip"].as_u64() == Some(clip)), "Delete removed the selected clip");
    d.key("Cmd+Z");
    assert!(items(&mut d).iter().any(|i| i["clip"].as_u64() == Some(clip)), "and undo brings it back");
}

#[test]
fn shift_delete_ripple_deletes_with_the_timeline_focused() {
    // #680: the Timeline's own `Delete` (Clear) was tried before the app-wide `Shift+Delete`
    // (Ripple Delete), and egui ignores the extra Shift, so Shift+Delete left a gap.
    let mut d = Driver::new();
    // the demo's other tracks have clips in the way of a sync-locked ripple
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let items = |d: &mut Driver| d.exec("sequence.inspect", json!({}))["video"][0]["items"].as_array().unwrap().clone();
    let v1 = items(&mut d);
    let (clip, start) = (v1[1]["clip"].as_u64().unwrap(), v1[1]["start"].as_i64().unwrap());
    let next = v1[2]["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip), "D selects the clip under the playhead");
    d.key("Shift+Delete");
    let after = items(&mut d);
    assert!(!after.iter().any(|i| i["clip"].as_u64() == Some(clip)), "Shift+Delete removed the selected clip");
    let moved = after.iter().find(|i| i["clip"].as_u64() == Some(next)).map(|i| i["start"].as_i64().unwrap());
    assert_eq!(moved, Some(start), "and closed the gap");
}

#[test]
fn shift_delete_ripples_the_targeted_clip_at_the_playhead_only_when_enabled() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let sequence = d.app().session.active_sequence().unwrap();
    let first = sequence.video_tracks[0].items[0].id;
    let wanted = sequence.video_tracks[0].items[1].clone();
    let next = sequence.video_tracks[0].items[2].id;
    let above = sequence.video_tracks[1].items[0].clone();
    let linked = sequence.audio_tracks[0].items.iter().find(|i| i.link == wanted.link).unwrap().id;
    // The top video clip also covers the playhead, but the editor is targeting the one below it.
    let playhead = above.start + sequence.settings.frame_rate.tick_of(2);
    d.exec("timeline.setTargeting", json!({"track":"V2", "targeted":false}));
    d.exec("playhead.set", json!({"time": playhead.0}));
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();

    d.focus("Timeline");
    assert!(!d.app().session.prefs.timeline.ripple_delete_clip_under_playhead);
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "without the setting a selection is required");

    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.focus("Program");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "the shortcut needs Timeline focus");
    d.focus("Timeline");
    d.ok("ui.set", json!({"mode":"export"}));
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "Export mode may retain the prior Timeline focus");
    d.ok("ui.set", json!({"mode":"edit"}));
    d.focus("Timeline");
    d.key("Shift+Delete");

    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_item(wanted.id).is_none());
    assert!(sequence.find_item(linked).is_none(), "linked selection still applies");
    assert_eq!(sequence.find_item(next).unwrap().1.start, wanted.start, "the following clip fills the gap");
    assert_eq!(sequence.find_item(above.id).unwrap().1.start, above.start);
    assert_eq!(d.app().session.playhead(), playhead);
    d.key("Cmd+Z");
    assert_eq!(*d.app().session.project, *before, "one undo restores the ripple");

    d.exec("timeline.select", json!({"clips":[first.0]}));
    d.key("Shift+Delete");
    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_item(first).is_none(), "a selected clip has priority");
    assert!(sequence.find_item(wanted.id).is_some());
}

#[test]
fn shift_delete_with_the_playhead_option_keeps_caption_selection_and_track_locks() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let wanted = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.focus("Timeline");

    let caption = d.exec("captions.add", json!({"seconds":0.5, "durationSeconds":1.0, "text":"Caption"}))["caption"].as_u64().unwrap();
    d.exec("captions.select", json!({"captions":[caption]}));
    d.key("Shift+Delete");
    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_caption(filmcraft_project::ClipId(caption)).is_none());
    assert!(sequence.find_item(wanted).is_some(), "a selected caption has priority");

    d.exec("timeline.select", json!({"clips": []}));
    d.exec("timeline.setTrack", json!({"track":"V1", "locked":true}));
    let before = d.app().session.project.clone();
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "the locked video target and its unlocked audio partner stay put");
}

#[test]
fn shift_delete_with_the_playhead_option_leaves_the_timeline_alone_in_dialogs() {
    use filmcraft_ui_egui::panels::audio_fx_editor::{FxTarget, open};

    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let wanted = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    // Export Captions needs a caption track; an empty one adds no caption selection
    d.exec("captions.newTrack", json!({"format": "Subtitle"}));
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();
    for (command, dialog, cancel) in [
        ("file.newColorMatte", "colorMatte", "colorMatte.cancel"),
        ("file.exportFrame", "exportFrame", "exportFrame.cancel"),
        ("window.workspace.edit", "editWorkspaces", "workspaces.edit.close"),
        ("file.exportAaf", "aafExport", "aafExport.cancel"),
        ("file.exportOmf", "omfExport", "omfExport.cancel"),
        ("captions.export", "captionExport", "captionExport.cancel"),
        ("mixer.showHideTracks", "showHideTracks", "mixer.showHide.ok"),
    ] {
        assert_eq!(d.menu(command)["dialog"], dialog);
        assert!(d.app().auto.find(cancel).is_some(), "{dialog} opened");
        d.focus("Timeline");
        d.key("Shift+Delete");
        assert_eq!(*d.app().session.project, *before, "{dialog} owns interaction despite the previous Timeline focus");
        d.click(cancel);
    }

    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    let strip = d.app().session.active_sequence().unwrap().audio_tracks[0].id.0;
    open(d.harness.state_mut(), FxTarget::Insert { strip, slot: 0 });
    d.frames(3);
    assert!(d.app().auto.find("fxEditor.highpass.close").is_some(), "Track Fx Editor opened");
    let before = d.app().session.project.clone();
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "an open Track Fx Editor prevents the playhead edit");
    d.click("fxEditor.highpass.close");

    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(wanted).is_none(), "the shortcut applies once the dialogs close");
}

/// Remix Properties keeps its draft in the egui context, not in the app state, so it needs its own
/// check. The music clip is the only clip under the playhead.
#[test]
fn shift_delete_with_the_playhead_option_leaves_the_timeline_alone_in_remix_properties() {
    const SR: u32 = 48_000;
    let (music, _) = filmcraft_audio_dsp::remix::test_music(SR, 120.0, 16, 5);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "remix", "audio": 2, "video": 1})).unwrap();
    let interleaved: Vec<f32> = (0..music[0].len()).flat_map(|i| [music[0][i], music[1][i]]).collect();
    let bytes: std::sync::Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&interleaved, SR).into();
    let item = filmcraft_engine::commands::import_bytes(&mut s, "/music.wav", bytes, None).unwrap();
    let clip = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    let mut d = Driver::with_session(s);
    d.exec("clip.remix.enable", json!({}));
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":1.0}));
    assert_eq!(d.menu("clip.remix.properties")["dialog"], "remixProperties");
    d.frames(3);
    assert!(d.app().auto.find("remixProperties.cancel").is_some(), "Remix Properties opened");
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();

    d.focus("Timeline");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "Remix Properties owns interaction despite the previous Timeline focus");
    d.click("remixProperties.cancel");
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).is_none(), "the shortcut applies once the dialog closes");
}

#[test]
fn shift_delete_with_the_playhead_option_ignores_hidden_panel_dialogs() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.menu("mixer.showHideTracks");
    assert!(d.app().auto.find("mixer.showHide.ok").is_some());
    d.ok("ui.panel.close", json!({"panel": "Audio Track Mixer"}));
    d.frames(3);
    assert!(d.app().auto.find("mixer.showHide.ok").is_none());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_none(), "a closed mixer cannot block ripple delete");
    d.key("Cmd+Z");

    d.exec("captions.newTrack", json!({"format": "Subtitle"}));
    d.exec("timeline.select", json!({"clips": []}));
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(3);
    d.click("text.tab.Captions");
    d.click("text.captions.style.menu");
    d.click("text.captions.style.preset.openSave");
    assert!(d.app().auto.find("text.captions.style.preset.cancel").is_some());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_some(), "the visible caption preset dialog still blocks ripple delete");
    assert_eq!(d.menu("textPanel.showProgramTranscript")["tab"], "Transcript");
    assert!(d.app().auto.find("text.captions.style.preset.cancel").is_none());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_none(), "the hidden caption preset dialog cannot block ripple delete");
}

/// Windows reports Shift+Delete as `Event::Cut` with neither a repeat flag nor a Delete release.
/// It can ripple an explicitly selected clip, but cannot unexpectedly remove the clip under the playhead.
#[test]
fn shift_delete_arriving_as_a_cut_event_requires_a_selection() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let clips: Vec<_> = d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.focus("Timeline");
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    let cut = |d: &mut Driver| {
        d.harness.input_mut().events.push(egui::Event::Cut);
        d.frames(1);
    };
    let present = |d: &Driver, id| d.app().session.active_sequence().unwrap().find_item(id).is_some();

    cut(&mut d);
    cut(&mut d);
    assert!(present(&d, clips[0]), "the first Cut and held repeats cannot delete without a selection");
    d.exec("timeline.select", json!({"clips": [clips[0].0]}));
    cut(&mut d);
    assert!(!present(&d, clips[0]), "Cut still ripples an explicit selection");
    cut(&mut d);
    assert!(present(&d, clips[1]), "holding Shift+Delete cannot ripple the new clip under the playhead");
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(1);
}

#[test]
fn alt_click_isolates_already_selected_linked_clip_before_delete() {
    for audio in [false, true] {
        let mut d = Driver::new();
        d.focus("Timeline");
        let q = d.app().session.active_sequence().unwrap();
        let video = q.video_tracks[0].items[0].clone();
        let sound = q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link == video.link).unwrap().clone();
        let (selected, partner) = if audio { (sound.id, video.id) } else { (video.id, sound.id) };
        d.exec("timeline.select", json!({"clips": [selected.0]}));
        assert_eq!(d.app().session.state.selection.len(), 2);
        let before = d.app().session.project.clone();
        let r = d.app().auto.find(&format!("timeline.clip.{}", selected.0)).unwrap().rect;
        d.ok("ui.click", json!({"x": r[0] + r[2] * 0.5, "y": r[1] + r[3] * 0.3, "modifiers": {"alt": true}}));
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![selected], "Alt-click isolates the already-selected side");
        assert!(d.app().session.state.linked_selection, "the global Linked Selection toggle stays on");
        d.key("Delete");
        let q = d.app().session.active_sequence().unwrap();
        assert!(q.find_item(selected).is_none());
        assert!(q.find_item(partner).is_some(), "Delete keeps the unselected linked partner");
        d.key("Cmd+Z");
        assert_eq!(*d.app().session.project, *before, "one undo restores both sides");
    }
}

#[test]
fn shift_alt_click_toggles_only_the_clicked_linked_side() {
    for audio in [false, true] {
        let mut d = Driver::new();
        d.focus("Timeline");
        let q = d.app().session.active_sequence().unwrap();
        let video = q.video_tracks[0].items[0].clone();
        let sound = q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link == video.link).unwrap().id;
        let (clicked, partner) = if audio { (sound, video.id) } else { (video.id, sound) };
        d.exec("timeline.select", json!({"clips": [clicked.0]}));
        let before = d.app().session.project.clone();
        let r = d.app().auto.find(&format!("timeline.clip.{}", clicked.0)).unwrap().rect;
        let params = json!({"x": r[0] + r[2] * 0.5, "y": r[1] + r[3] * 0.3, "modifiers": {"alt": true, "shift": true}});
        d.ok("ui.click", params.clone());
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![partner], "Shift+Alt removes only the clicked side");
        d.ok("ui.click", params);
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![partner, clicked], "Shift+Alt adds that side back");
        assert!(d.app().session.state.linked_selection);
        assert_eq!(*d.app().session.project, *before, "selection does not edit the document");
    }
}
