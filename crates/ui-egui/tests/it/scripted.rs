//! Scripted UI tests: the real `FilmcraftApp` runs headless under `egui_kittest` (no window, no
//! GPU) and is driven through the same JSON control channel that agents use over TCP/MCP
//! (`docs/control-protocol.md`). Each test opens the demo project, sends control requests
//! (`engine.execute`, `ui.menu.invoke`, `ui.click`, `ui.inspect`, …) between frames and asserts on
//! the replies and on `sequence.inspect` JSON.
//!
//! The harness steps egui frames itself: input queued by `ui.click`/`ui.key` goes to the window
//! host, which hands it to the following passes one step each, exactly as in the running app.
//! Screenshots (`ui.screenshot`) need a real viewport and are not covered here; the ignored `screenshots` renders
//! the window with the harness instead.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    /// The app with the demo project open, after its first frames (theme and fonts installed).
    fn demo() -> Self {
        Self::demo_with(false)
    }

    /// `render`: with a wgpu renderer so `Harness::render` can take screenshots (needs a GPU).
    fn demo_with(render: bool) -> Self {
        let b = builder();
        Self::open(demo_session(), if render { b.wgpu() } else { b })
    }

    fn sequence(&mut self) -> Value {
        self.exec("sequence.inspect", json!({}))
    }

    fn inspect(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))
    }

    fn element_ids(&mut self, prefix: &str) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }

    /// The dialogs open on the window's dialog host, as `ui.inspect` lists them (top last).
    fn dialogs(&mut self) -> Vec<Value> {
        self.inspect()["dialogs"].as_array().cloned().unwrap_or_default()
    }

    /// Sets `field` of the top dialog to `value` (`ui.dialog.set`), then lets it draw.
    fn dialog_set(&mut self, field: &str, value: Value) {
        self.ok("ui.dialog.set", json!({"dialog": "top", "field": field, "value": value}));
        self.frames(1);
    }
}

/// Clips on a video track in `sequence.inspect` JSON.
fn track_clips(seq: &Value, track: usize) -> Vec<Value> {
    seq["video"][track]["items"].as_array().cloned().unwrap_or_default()
}

#[test]
fn demo_project_opens_headless_and_registers_widgets() {
    let mut d = Driver::demo();
    let ui = d.inspect();
    assert!(ui["activeSequence"].is_u64(), "demo sequence is active: {ui}");
    // the panels' and tools' keys are stable: agents and states files click by them
    let panels = d.element_ids("panel.");
    for p in ["panel.Timeline", "panel.tab.Timeline"] {
        assert!(panels.iter().any(|x| x == p), "{p} missing from {panels:?}");
    }
    let tools = d.element_ids("tools.");
    assert!(tools.len() >= 5, "tool buttons: {tools:?}");
    let seq = d.sequence();
    assert_eq!(track_clips(&seq, 0).len(), 6, "demo V1 clips: {seq}");
}

#[test]
fn apply_effect_appears_in_effect_controls() {
    let mut d = Driver::demo();
    let clip = track_clips(&d.sequence(), 0)[0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "Gaussian Blur"}));
    let seq = d.sequence();
    let fx: Vec<String> = track_clips(&seq, 0)[0]["effects"].as_array().unwrap().iter().filter_map(|e| e["effect"].as_str().map(str::to_string)).collect();
    assert!(fx.iter().any(|e| e == "gaussian_blur"), "{fx:?}");
    d.ok("ui.panel.show", json!({"panel": "Effect Controls"}));
    d.frames(3);
    let ids = d.element_ids("effectControls.effect.");
    assert!(ids.iter().any(|i| i == "effectControls.effect.gaussian_blur"), "{ids:?}");
    d.ok("ui.menu.invoke", json!({"id": "edit.undo"}));
    d.frames(2);
    assert!(!d.element_ids("effectControls.effect.").iter().any(|i| i == "effectControls.effect.gaussian_blur"));
}

#[test]
fn spanish_search_finds_effects_and_presets_with_stable_automation_ids() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "app.language.spanish"}));
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    let es = filmcraft_ui_egui::i18n::code_lang("es").expect("Spanish is offered");
    let tr = |text: &'static str| -> &'static str { filmcraft_ui_egui::i18n::I18N.t(es, text) };
    d.ok("ui.set", json!({"effectsSearch": tr("Gaussian Blur").to_uppercase()}));
    d.frames(3);
    assert!(d.element_ids("effects.item.").contains(&"effects.item.gaussian_blur".to_string()));
    d.ok("ui.set", json!({"effectsSearch": tr("Blur In").to_uppercase()}));
    d.frames(3);
    assert!(d.element_ids("effects.preset.").contains(&"effects.preset.Blur In".to_string()));
    let clip = track_clips(&d.sequence(), 0)[0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "gaussian_blur"}));
    d.ok("ui.panel.show", json!({"panel": "Effect Controls"}));
    d.frames(3);
    assert!(d.element_ids("effectControls.effect.").contains(&"effectControls.effect.gaussian_blur".to_string()));
    d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));
}

#[test]
fn cmd_d_applies_the_default_transition_to_the_selected_clip() {
    // #1124: the playhead is mid-clip, away from every cut
    let mut d = Driver::demo();
    let clip = track_clips(&d.sequence(), 0)[2].clone();
    let id = clip["clip"].clone();
    let mid = (clip["start"].as_i64().unwrap() + clip["end"].as_i64().unwrap()) / 2;
    d.exec("playhead.set", json!({"time": mid}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    let seq = d.sequence();
    assert!(seq["video"][0]["transitions"].as_array().unwrap().iter().any(|t| t["to"] == id && t["effect"] == "cross_dissolve"), "{seq}");
}

#[test]
fn cmd_d_refuses_a_locked_track_in_the_selection() {
    // #1124: nothing changes, not even the unlocked clip, and the status line says why
    let mut d = Driver::demo();
    let seq = d.sequence();
    let shot = track_clips(&seq, 0)[2]["clip"].clone();
    let overlay = track_clips(&seq, 1)[0]["clip"].clone();
    d.exec("timeline.setTrack", json!({"track": "V2", "locked": true}));
    d.exec("timeline.select", json!({"clips": [shot, overlay]}));
    let project = |d: &Driver| serde_json::to_value(&*d.harness.state().session.project).unwrap();
    let (before, undo) = (project(&d), d.harness.state().session.history.undo.len());
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    assert!(project(&d) == before, "Cmd+D edited the unlocked part of the selection");
    assert_eq!(d.harness.state().session.history.undo.len(), undo);
    let status = d.inspect()["ui"]["status"].as_str().unwrap_or_default().to_string();
    assert!(status.contains("locked"), "the refusal left no visible reason: {status:?}");
    // unlocked, the same selection takes the keystroke
    d.exec("timeline.setTrack", json!({"track": "V2", "locked": false}));
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    let seq = d.sequence();
    assert!(!seq["video"][1]["transitions"].as_array().unwrap().is_empty(), "{seq}");
}

#[test]
fn unknown_methods_and_commands_fail_cleanly() {
    let mut d = Driver::demo();
    let v = d.call("ui.nope", json!({}));
    assert_eq!(v["ok"], json!(false));
    let v = d.call("engine.execute", json!({"command": "no.such.command"}));
    assert_eq!(v["ok"], json!(false));
}

/// End of the first V1 clip (ticks).
fn first_cut(d: &mut Driver) -> (u64, i64) {
    let c = &track_clips(&d.sequence(), 0)[0];
    (c["clip"].as_u64().unwrap(), c["start"].as_i64().unwrap() + c["duration"].as_i64().unwrap())
}

#[test]
fn trim_monitor_buttons_and_dynamic_jkl_trimming() {
    let mut d = Driver::demo();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let (clip, cut) = first_cut(&mut d);
    let fd = {
        let rate = &d.sequence()["settings"]["frame_rate"];
        254_016_000_000 * rate["den"].as_i64().unwrap() / rate["num"].as_i64().unwrap()
    };
    // Selecting an edit point turns the Program monitor into the Trim Monitor.
    assert!(d.element_ids("trimMonitor.").is_empty());
    d.exec("trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "roll"}));
    d.frames(3);
    let ids = d.element_ids("trimMonitor.");
    for id in [
        "trimMonitor.outgoing",
        "trimMonitor.incoming",
        "trimMonitor.outShift",
        "trimMonitor.inShift",
        "trimMonitor.forward",
        "trimMonitor.backwardMany",
        "trimMonitor.applyTransition",
    ] {
        assert!(ids.iter().any(|x| x == id), "{id} missing from {ids:?}");
    }
    // +1 button rolls the cut one frame
    d.ok("ui.click", json!({"id": "trimMonitor.forward"}));
    d.frames(2);
    assert_eq!(first_cut(&mut d).1, cut + fd);
    let info = d.exec("trim.monitor", json!({}));
    assert_eq!(info["outShift"], json!(1), "{info}");
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();

    // L starts a dynamic trim; the edit moves while frames run; K commits one undo step.
    d.ok("ui.key", json!({"key": "L"}));
    d.frames(4);
    let live = d.exec("trim.monitor", json!({}));
    assert!(live["dynamic"]["offsetFrames"].as_i64().unwrap() > 0, "trimming live: {live}");
    assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo0, "no undo steps while trimming");
    d.ok("ui.key", json!({"key": "K"}));
    d.frames(2);
    let after = first_cut(&mut d).1;
    assert!(after > cut + fd, "the cut moved later: {cut} -> {after}");
    let hist = d.exec("history.list", json!({}));
    let undo = hist["undo"].as_array().unwrap();
    assert_eq!(undo.len(), undo0 + 1, "{hist}");
    assert_eq!(undo.last().unwrap(), &json!("Dynamic Rolling Edit"));
    assert!(d.exec("trim.monitor", json!({}))["dynamic"].is_null());
    // J trims backward
    d.ok("ui.key", json!({"key": "J"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "K"}));
    d.frames(1);
    assert!(first_cut(&mut d).1 < after, "J trimmed backward");
    // Undo twice: back to the +1 state, then Space loops around the edit
    d.ok("ui.menu.invoke", json!({"id": "edit.undo"}));
    d.ok("ui.menu.invoke", json!({"id": "edit.undo"}));
    assert_eq!(first_cut(&mut d).1, cut + fd);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert!(d.exec("trim.monitor", json!({}))["playAround"].is_object());
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(1);
    assert!(d.exec("trim.monitor", json!({}))["playAround"].is_null());
    // exit trim mode: the normal Program monitor returns
    d.ok("ui.click", json!({"id": "trimMonitor.exit"}));
    d.frames(2);
    assert!(d.element_ids("trimMonitor.").is_empty());
    assert!(d.element_ids("program.").iter().any(|x| x == "program.picture"));
}

impl Driver {
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }

    /// Scrolls Effect Controls with the wheel over its parameter list until element `id` sits in
    /// the panel's upper part, where the user sees it: next's dock gives a panel a shorter body
    /// than the old dock did. Stops when the element no longer moves (the list is at its end).
    fn reveal(&mut self, id: &str) {
        reveal_in_effect_controls(self, id, Self::rect);
    }

    /// Let background frame workers deliver, then render the window to `<tmp>/<name>.png` with the harness's own
    /// renderer: this headless fixture has no real viewport for `ui.screenshot`.
    fn screenshot(&mut self, name: &str) -> std::path::PathBuf {
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            self.frames(1);
        }
        crate::support::screenshot(self, name)
    }
}

/// Renders the Trim Monitor and the Keyboard Shortcuts dialog to PNGs for visual review (needs a
/// GPU): `cargo test -p filmcraft-ui-egui --test it scripted::screenshots -- --ignored`.
#[test]
#[ignore]
fn screenshots() {
    let mut d = Driver::demo_with(true);
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    d.exec("playhead.set", json!({"seconds": 4.5}));
    d.exec("trim.selectNearest", json!({"kind": "rippleOut"}));
    d.exec("trim.forwardMany", json!({}));
    d.screenshot("trim-monitor-ripple");
    d.exec("trim.toggleType", json!({}));
    d.ok("ui.key", json!({"key": "L"}));
    d.frames(3);
    d.screenshot("trim-monitor-dynamic-roll");
    d.ok("ui.key", json!({"key": "K"}));
    d.frames(2);
    d.exec("trim.clear", json!({}));
    // Keyboard Shortcuts dialog, then searched for the trim commands
    d.ok("ui.key", json!({"key": "Cmd+Alt+K"}));
    d.frames(2);
    d.screenshot("shortcuts-dialog");
    d.dialog_set("search", json!("trim"));
    d.frames(2);
    d.screenshot("shortcuts-dialog-trim");
}

#[test]
fn keyboard_shortcuts_dialog_assigns_live_and_cancel_restores() {
    let mut d = Driver::demo();
    let menu_shortcut = |d: &mut Driver, id: &str| -> Value {
        let items = d.ok("ui.menu.list", json!({}));
        items.as_array().unwrap().iter().find(|i| i["id"] == id).map(|i| i["shortcut"].clone()).unwrap_or(Value::Null)
    };
    assert_eq!(menu_shortcut(&mut d, "sequence.addEdit"), json!("Cmd+K"));
    assert_eq!(menu_shortcut(&mut d, "app.keyboardShortcuts"), json!("Cmd+Alt+K"));
    // Edit ▸ Keyboard Shortcuts… by its shortcut
    d.ok("ui.key", json!({"key": "Cmd+Alt+K"}));
    d.frames(2);
    assert_eq!(d.dialogs().len(), 1, "the Keyboard Shortcuts dialog opened");
    // search, select the command's row, record new keys and assign them in place of Cmd+K
    d.dialog_set("search", json!("add edit"));
    d.dialog_set("command", json!("sequence.addEdit"));
    d.dialog_set("pressed", json!("Cmd+Shift+J"));
    d.dialog_set("assign", json!(true));
    d.dialog_set("remove", json!("Cmd+K"));
    d.frames(1);
    assert_eq!(menu_shortcut(&mut d, "sequence.addEdit"), json!("Cmd+Shift+J"), "the menu shows the new key live");
    let cmds = d.ok("engine.commands", json!({}));
    let ae = cmds.as_array().unwrap().iter().find(|c| c["id"] == "sequence.addEdit").unwrap().clone();
    assert_eq!(ae["shortcut"], json!("Cmd+Shift+J"), "command list too: {ae}");
    // assigning a used key takes it from the other command
    d.dialog_set("pressed", json!("Cmd+Shift+K"));
    d.dialog_set("assign", json!(true));
    d.frames(1);
    assert_eq!(menu_shortcut(&mut d, "sequence.addEditAllTracks"), Value::Null);
    // Undo / Redo inside the dialog
    d.ok("ui.click", json!({"label": "Undo"}));
    d.frames(1);
    assert_eq!(menu_shortcut(&mut d, "sequence.addEditAllTracks"), json!("Cmd+Shift+K"));
    assert_eq!(menu_shortcut(&mut d, "sequence.addEdit"), json!("Cmd+Shift+J"));
    d.ok("ui.click", json!({"label": "Redo"}));
    d.frames(1);
    assert_eq!(menu_shortcut(&mut d, "sequence.addEditAllTracks"), Value::Null, "Redo takes the key again");
    // Cancel restores everything
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(2);
    assert!(d.dialogs().is_empty());
    assert_eq!(menu_shortcut(&mut d, "sequence.addEdit"), json!("Cmd+K"));
    assert_eq!(menu_shortcut(&mut d, "sequence.addEditAllTracks"), json!("Cmd+Shift+K"));

    // Assign beside Cmd+K + OK, then the new key really runs the command
    d.ok("ui.menu.invoke", json!({"id": "app.keyboardShortcuts"}));
    d.frames(2);
    d.dialog_set("search", json!("add edit"));
    d.dialog_set("command", json!("sequence.addEdit"));
    d.dialog_set("pressed", json!("Cmd+Shift+J"));
    d.dialog_set("assign", json!(true));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(2);
    assert!(d.dialogs().is_empty(), "OK closes the dialog");
    let n0 = track_clips(&d.sequence(), 0).len();
    d.exec("playhead.set", json!({"seconds": 2.0}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.key", json!({"key": "Cmd+Shift+J"}));
    d.frames(2);
    assert_eq!(track_clips(&d.sequence(), 0).len(), n0 + 1, "Cmd+Shift+J adds an edit");
    d.ok("ui.key", json!({"key": "Cmd+K"}));
    d.frames(2);
    d.exec("playhead.set", json!({"seconds": 3.0}));
    d.ok("ui.key", json!({"key": "Cmd+K"}));
    d.frames(2);
    assert_eq!(track_clips(&d.sequence(), 0).len(), n0 + 2, "the original Cmd+K was kept (added, not replaced)");

    // Panel-specific: Left in the History panel is Undo; in the Timeline it steps back
    d.ok("ui.set", json!({"focused": "History"}));
    d.ok("ui.key", json!({"key": "Left"}));
    d.frames(2);
    assert_eq!(track_clips(&d.sequence(), 0).len(), n0 + 1, "History ▸ Left = Step Backward (undo)");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let ph = d.sequence()["playhead"].as_i64().unwrap();
    d.ok("ui.key", json!({"key": "Left"}));
    d.frames(2);
    assert!(d.sequence()["playhead"].as_i64().unwrap() < ph, "Timeline ▸ Left steps back");
    assert_eq!(track_clips(&d.sequence(), 0).len(), n0 + 1);
}

/// Waveform peaks are cached per item id; ids repeat across projects, so opening another project
/// must not reuse the previous project's peaks (it showed a long mission-audio clip as silent).
#[test]
fn waveform_peaks_do_not_survive_opening_another_project() {
    let mut d = Driver::demo();
    // the peaks of an item's first audio stream; the demo's audio clips name the items
    let items: Vec<_> = {
        let seq = d.app().session.active_sequence().expect("the demo sequence is active");
        seq.audio_tracks.iter().flat_map(|track| track.items.iter().map(|clip| clip.item)).collect()
    };
    let mut first = None;
    d.wait_until("the demo timeline's waveform peaks", |d| {
        let peaks = &d.harness.state().tl.peaks;
        first = items.iter().find_map(|&item| peaks.get((item, 0)).map(|p| (item, p)));
        first.is_some()
    });
    let (item, old) = first.expect("the demo timeline computes waveform peaks");
    // Reopen the same project from disk: same item ids, new media pool.
    let path = std::env::temp_dir().join(format!("fc-peaks-{}.fcproj", std::process::id()));
    let path = path.to_string_lossy().to_string();
    d.exec("file.saveAs", json!({"path": path}));
    d.exec("file.open", json!({"path": path}));
    d.frames(2);
    let _ = std::fs::remove_file(&path);
    let now = d.harness.state().tl.peaks.get((item, 0));
    assert!(now.is_none_or(|p| !std::sync::Arc::ptr_eq(&p, &old)), "peaks from the previous project were reused");
}

#[test]
fn eyedropper_picks_a_key_color_on_a_selected_clip() {
    // #1023: the selected clip's transform handles covered the Program picture and took the click
    let mut d = Driver::demo();
    let clip = track_clips(&d.sequence(), 0)[0]["clip"].clone();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "Color Key"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    let color = |d: &mut Driver| {
        let seq = d.sequence();
        seq["video"][0]["items"][0]["effects"].as_array().unwrap().iter().find(|e| e["effect"] == "color_key").unwrap()["params"]["color"]["value"].clone()
    };
    let before = color(&mut d);
    d.reveal("effectControls.color_key.color.eyedropper");
    d.ok("ui.click", json!({"id": "effectControls.color_key.color.eyedropper"}));
    d.frames(2);
    // a pointer click inside the picture, where the selected clip's transform handles also lie
    let pic = d.expect_rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] / 2.0, "y": pic[1] + pic[3] / 2.0}));
    d.wait_until("the eyedropper to fill Key Color", |d| color(d) != before);
    assert_ne!(color(&mut d), before, "the eyedropper filled Key Color from the Program picture");
}

/// A click on the Program picture before the effect-off sampling frame is ready waits for that frame instead of
/// being lost.
#[test]
fn eyedropper_click_before_the_sampling_frame_waits_for_it() {
    let mut d = Driver::demo();
    let clip = track_clips(&d.sequence(), 0)[0]["clip"].clone();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "Color Key"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    let color = |d: &mut Driver| {
        let seq = d.sequence();
        seq["video"][0]["items"][0]["effects"].as_array().unwrap().iter().find(|e| e["effect"] == "color_key").unwrap()["params"]["color"]["value"].clone()
    };
    let before = color(&mut d);
    let pic = d.expect_rect("program.picture");
    d.reveal("effectControls.color_key.color.eyedropper");
    d.ok("ui.click", json!({"id": "effectControls.color_key.color.eyedropper"}));
    // the click lands on the pass that first asks for the sampling frame
    d.ok("ui.click", json!({"x": pic[0] + pic[2] / 2.0, "y": pic[1] + pic[3] / 2.0}));
    d.wait_until("the eyedropper to fill Key Color", |d| color(d) != before);
    assert!(d.harness.state().ui.eyedropper.is_none(), "the pick disarmed the tool");
    assert!(!d.harness.state().ui.status.contains("no picture"), "{}", d.harness.state().ui.status);
}

/// An armed eyedropper disarms when its clip's effects change, so the effect that moves into its slot never gets
/// the colour.
#[test]
fn eyedropper_disarms_when_the_clips_effects_change() {
    let mut d = Driver::demo();
    let clip = track_clips(&d.sequence(), 0)[0]["clip"].clone();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"effect": "Color Key"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    d.reveal("effectControls.color_key.color.eyedropper");
    d.ok("ui.click", json!({"id": "effectControls.color_key.color.eyedropper"}));
    d.frames(2);
    assert!(d.harness.state().ui.eyedropper.is_some(), "armed");
    let effects = d.sequence()["video"][0]["items"][0]["effects"].as_array().unwrap().clone();
    let index = effects.iter().position(|e| e["effect"] == "color_key").unwrap();
    d.exec("effects.remove", json!({"clip": clip, "index": index}));
    d.frames(2);
    assert!(d.harness.state().ui.eyedropper.is_none(), "the tool disarmed");
    assert!(d.harness.state().ui.status.contains("effects changed"), "{}", d.harness.state().ui.status);
}

/// #1540: over the control channel, `engine.execute` of a command whose menu form asks for its
/// parameters in a dialog never opens one (an agent cannot see or close it). Sequence Settings…
/// answers the settings instead; the other commands run the engine command with what was given.
/// `ui.menu.invoke` keeps opening the dialog, as the menu does.
#[test]
fn engine_execute_never_opens_a_parameter_dialog() {
    let mut d = Driver::demo();
    let r = d.exec("sequence.settings", json!({}));
    assert!(r["settings"]["width"].is_u64() && r["settings"]["frame_rate"].is_object(), "the settings, not a dialog: {r}");
    assert!(d.dialogs().is_empty(), "no dialog opened");
    // malformed parameters are the engine's to refuse, not a request for the settings
    let v = d.call("engine.execute", json!({"command": "sequence.settings", "params": []}));
    assert_eq!(v["ok"], json!(false), "{v}");
    // a command that needs a parameter fails as the engine command, instead of asking in a dialog
    let v = d.call("engine.execute", json!({"command": "clip.audioGain", "params": {}}));
    assert_eq!(v["ok"], json!(false), "{v}");
    assert!(d.dialogs().is_empty(), "no dialog opened: {v}");
    // with parameters it applies, as before
    let r = d.exec("sequence.settings", json!({"maxRenderQuality": true}));
    assert!(r["scaledClips"].is_u64(), "{r}");
    assert_eq!(d.sequence()["settings"]["max_render_quality"], json!(true));
    // the menu form still opens the dialog
    let r = d.ok("ui.menu.invoke", json!({"id": "sequence.settings"}));
    assert_eq!(r["dialog"], json!("sequenceSettings"), "{r}");
    d.frames(2);
    assert_eq!(d.dialogs().len(), 1, "the menu form opened the Sequence Settings dialog");
}

/// #1540, every dialog route: each command whose menu form opens a dialog, sent with `{}` through
/// `engine.execute`, leaves the UI exactly as it was (no dialog, no draft, only the status line may
/// change) and answers the engine command's own result or error. Keeps the guarantee true when a
/// dialog command is added to `menu_dialogs::dialog_command` or `media_dialogs::route`.
#[test]
fn engine_execute_leaves_the_ui_alone_for_every_dialog_command() {
    let mut d = Driver::demo();
    let ids = [
        "file.projectSettings.general",
        "file.projectSettings.scratchDisks",
        "project.ingestSettings",
        "edit.find",
        "file.newSearchBin",
        "file.mediaProperties",
        "clip.editOffline",
        "clip.sourceSettings",
        "clip.updateMetadata",
        "clip.automateToSequence",
        "clip.sceneEditDetection",
        "sequence.normalizeMixTrack",
        "sequence.simplify",
        "sequence.transcribe",
        "file.saveAsTemplate",
        "markers.addFlashCue",
        "file.newColorMatte",
        "project.matteColor",
        "file.projectManager",
        "file.exportSelectionProject",
        "file.exportAle",
        "file.mediaPropertiesFile",
        "lumetri.exportCube",
        "media.createProxies",
        "media.linkMedia",
        "media.makeOffline",
        // (not `file.exportFrame`: without a dialog it exports, to a file in the working directory)
        "file.newOfflineFile",
        "clip.speedDuration",
        "clip.rename",
        "clip.nest",
        "file.exportAaf",
        "file.exportOmf",
        "captions.export",
        "file.exportMedia",
        "file.open",
        "file.import",
        "file.saveAs",
        "captions.import",
    ];
    let snapshot = |d: &mut Driver| {
        let mut v = d.inspect();
        v["ui"]["status"] = Value::Null;
        v["fps"] = Value::Null;
        v
    };
    for id in ids {
        let before = snapshot(&mut d);
        let v = d.call("engine.execute", json!({"command": id, "params": {}}));
        d.frames(2);
        let after = snapshot(&mut d);
        assert!(after["dialogs"].as_array().is_some_and(Vec::is_empty), "{id}: a dialog opened: {}", after["dialogs"]);
        assert_eq!(after["ui"], before["ui"], "{id}: the UI changed (answer was {v})");
        assert!(v.get("ok").is_some(), "{id}: no answer: {v}");
    }
    // Voice-Over Record Settings keeps its draft in egui memory, outside `ui`: its window's
    // elements show whether it opened
    let vo = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "voiceover."})).as_array().map_or(0, Vec::len);
    let r = d.exec("voiceover.settingsDialog", json!({}));
    assert!(r.is_object(), "the voice-over settings, not a dialog: {r}");
    d.frames(4);
    assert_eq!(vo(&mut d), 0, "no Voice-Over Record Settings window");
    d.ok("ui.menu.invoke", json!({"id": "voiceover.settingsDialog"}));
    d.frames(4);
    assert!(vo(&mut d) > 0, "the menu form opens it");
    d.ok("ui.click", json!({"id": "voiceover.cancel"}));
    d.frames(2);
    assert_eq!(vo(&mut d), 0, "Cancel closes it");
    // the menu form of one of them still opens its dialog
    let r = d.ok("ui.menu.invoke", json!({"id": "edit.find"}));
    assert_eq!(r["dialog"], json!("find"), "{r}");
    // the UI commands the same route carries still answer `engine.execute`
    let r = d.exec("view.dynamicAudioWaveforms", json!({"on": false}));
    assert_eq!(r["dynamicAudioWaveforms"], json!(false), "{r}");
    assert_eq!(d.inspect()["ui"]["extras"]["dynamic_waveforms"], json!(false));
}

#[test]
fn cmd_d_refuses_a_locked_track_in_the_selection() {
    // #1124: nothing changes, not even the unlocked clip, and the status line says why
    let mut d = Driver::demo();
    let seq = d.sequence();
    let shot = track_clips(&seq, 0)[2]["clip"].clone();
    let overlay = track_clips(&seq, 1)[0]["clip"].clone();
    d.exec("timeline.setTrack", json!({"track": "V2", "locked": true}));
    d.exec("timeline.select", json!({"clips": [shot, overlay]}));
    let project = |d: &Driver| serde_json::to_value(&*d.harness.state().session.project).unwrap();
    let (before, undo) = (project(&d), d.harness.state().session.history.undo.len());
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    assert!(project(&d) == before, "Cmd+D edited the unlocked part of the selection");
    assert_eq!(d.harness.state().session.history.undo.len(), undo);
    let status = d.inspect()["ui"]["status"].as_str().unwrap_or_default().to_string();
    assert!(status.contains("locked"), "the refusal left no visible reason: {status:?}");
    // unlocked, the same selection takes the keystroke
    d.exec("timeline.setTrack", json!({"track": "V2", "locked": false}));
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    let seq = d.sequence();
    assert!(!seq["video"][1]["transitions"].as_array().unwrap().is_empty(), "{seq}");
/// An edit in the Keyboard Shortcuts dialog follows the twin and copy rules, as `shortcuts.clear` does (#773, #1333):
/// File ▸ Close losing Cmd+W takes Close Sequence's copy of it in the Timeline along, and the dialog's Undo gives both
/// back in one step.
#[test]
fn a_dialog_edit_of_file_close_takes_close_sequences_copy_of_its_key() {
    let mut d = Driver::demo();
    let has_close_key = |d: &mut Driver, id: &str| d.harness.state().session.shortcuts.for_command(id).iter().any(|(keys, _)| keys == "Cmd+W");
    assert!(has_close_key(&mut d, "sequence.close"), "Close Sequence starts with its copy of Cmd+W");
    d.ok("ui.menu.invoke", json!({"id": "app.keyboardShortcuts"}));
    d.frames(2);
    d.dialog_set("command", json!("file.close"));
    d.dialog_set("remove", json!("Cmd+W"));
    d.frames(1);
    assert!(!has_close_key(&mut d, "file.close"), "the edit removes File ▸ Close's key");
    assert!(!has_close_key(&mut d, "sequence.close"), "and Close Sequence's copy of it");
    d.ok("ui.click", json!({"label": "Undo"}));
    d.frames(1);
    assert!(has_close_key(&mut d, "file.close") && has_close_key(&mut d, "sequence.close"), "one Undo gives both back");
}
