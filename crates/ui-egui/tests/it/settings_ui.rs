//! The Settings window, driven headless through the control channel: opening pages, editing the draft
//! with `ui.set {settings}`, the footer's OK / Cancel / Reset Section by their automation keys, and the
//! settings that change the UI right away (tooltips, label names in the Edit ▸ Label menu).
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu.

use std::sync::Arc;

use crate::support::{Drive, Launch, builder, demo_session, driver, save_shot, start, with_shots};
use craft::host::ScriptedFiles;
use craft::window::system::NoWindows;
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::{
    FilmcraftApp,
    control::ControlRequest,
    framework::{HostServices, install_headless_with},
};
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_shots(builder()))
    }
    /// The demo with a host file service whose picks stay open until `ui.pick` answers them, as a
    /// user with the file dialog on screen.
    fn demo_picking() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let session = demo_session();
        let services = HostServices { files: Arc::new(ScriptedFiles::held()), ..HostServices::headless() };
        let harness = with_shots(builder()).build_eframe(move |cc| {
            install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), services);
            FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx)
        });
        start(Driver { harness, tx })
    }
    fn inspect(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))
    }
    /// The open window's draft (`UiState::settings`), Null when closed.
    fn draft(&mut self) -> Value {
        self.inspect()["ui"]["settings"].clone()
    }
    fn pref(&mut self, key: &str) -> Value {
        self.exec("prefs.get", json!({"key": key}))
    }
    /// Edits the draft the way an agent does.
    fn edit(&mut self, values: Value) {
        self.ok("ui.set", json!({"settings": {"values": values}}));
        self.frames(2);
    }
    /// With `FILMCRAFT_UI_SHOTS` set, writes `settings-<name>.png` there.
    fn shot(&mut self, name: &str) {
        save_shot(self, 4, &format!("settings-{name}.png"));
    }
}

/// One table for edits: they reach the draft, apply on OK and not on Cancel; Reset Section resets only its page
/// and keeps the recent-projects list; the settings that act at once follow OK.
#[test]
fn checkbox_edits_apply_on_ok_and_not_on_cancel() {
    let mut d = Driver::demo();
    // The General page's Interface Language row measures every language's own name (日本語, 简体中文, 한국어), which
    // only craft-fonts' CJK faces draw here (the harness has no system fonts). Without them this test lets those
    // glyphs draw as boxes, as the app does, instead of panicking on them.
    if !filmcraft_text::fonts::CRAFT_FONTS.iter().any(|font| font.scripts.contains(&"Jpan")) {
        d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    }
    d.menu("app.settings.trim");
    d.edit(json!({"trim.selectionToolRollRipple": true}));
    d.shot("trim");
    assert_eq!(d.draft()["values"]["trim"]["selectionToolRollRipple"], true, "the draft changes");
    assert_eq!(d.pref("trim.selectionToolRollRipple"), false, "nothing applied before OK");
    d.click("settings.cancel");
    assert_eq!(d.pref("trim.selectionToolRollRipple"), false, "Cancel discards");

    d.menu("app.settings.trim");
    d.edit(json!({"trim.selectionToolRollRipple": true}));
    d.ok("ui.set", json!({"settings": {"page": "timeline"}}));
    d.edit(json!({"timeline.snapPlayhead": false, "timeline.autoScroll": "smoothScroll"}));
    d.click("settings.ok");
    assert!(d.draft().is_null(), "OK closes");
    assert_eq!(d.pref("trim.selectionToolRollRipple"), true, "edits on several pages apply together");
    assert_eq!(d.pref("timeline.snapPlayhead"), false);

    // Reset Section puts its page back to the defaults (applied with OK) and touches no other page
    d.menu("app.settings.playback");
    d.edit(json!({"playback.stepManyFrames": 9}));
    d.click("settings.ok");
    d.menu("app.settings.timeline");
    d.click("settings.reset");
    assert_eq!(d.draft()["values"]["timeline"]["autoScroll"], "pageScroll");
    assert_eq!(d.pref("timeline.autoScroll"), "smoothScroll", "not yet applied");
    d.click("settings.ok");
    assert_eq!(d.pref("timeline.autoScroll"), "pageScroll");
    assert_eq!(d.pref("playback.stepManyFrames"), 9, "other pages untouched");

    // the recent-projects list and Home's hidden Demo project card outlive a reset of General
    d.app().session.prefs.general.recent_projects = vec!["/projects/Interview.fcproj".into()];
    d.menu("app.settings.general");
    let recent = d.draft()["values"]["general"]["recentProjects"].clone();
    assert_eq!(recent, json!(["/projects/Interview.fcproj"]), "the premise: a recent project to keep");
    // hidden with the dialog open: its draft still says shown
    d.exec("home.hideDemoProject", json!({}));
    d.shot("general");
    d.edit(json!({"general.showToolTips": false}));
    d.click("settings.reset");
    assert_eq!(d.draft()["values"]["general"]["recentProjects"], recent);
    assert_eq!(d.draft()["values"]["general"]["showToolTips"], true, "the page's other values are back to the defaults");
    d.click("settings.ok");
    assert_eq!(d.pref("general.hideDemoProject"), true);

    // ui.set rejects unknown keys
    d.menu("app.settings.trim");
    let r = d.call("ui.set", json!({"settings": {"values": {"trim.nope": 1}}}));
    assert_eq!(r["ok"], false);
    d.click("settings.cancel");

    // the frame cache budget follows Memory
    d.menu("app.settings.memory");
    d.edit(json!({"memory.frameCacheMb": 256}));
    d.click("settings.ok");
    assert_eq!(d.harness.state().frames.cache_usage().1, 256 << 20, "frame cache budget follows Memory");
    // Media Cache: no data directory in this session → the button reports it
    d.menu("app.settings.mediaCache");
    d.click("settings.mediaCache.clean");
    assert!(d.draft()["message"].as_str().unwrap().contains("no media cache"), "{}", d.draft());
    d.click("settings.cancel");
    // play after rendering previews follows Timeline
    d.exec("prefs.set", json!({"key": "timeline.playAfterRendering", "value": false}));
    d.frames(2);
    assert_eq!(d.inspect()["ui"]["play_after_render"], false);

    // Show Tool Tips off → egui never shows them
    d.menu("app.settings.general");
    d.edit(json!({"general.showToolTips": false}));
    d.click("settings.ok");
    let delay = d.harness.ctx.global_style().interaction.tooltip_delay;
    assert!(delay > 1.0e6, "tooltips disabled: delay {delay}");

    // label names show in Edit ▸ Label
    d.menu("app.settings.labels");
    d.edit(json!({"labels.colors.rose.name": "Interview"}));
    d.click("settings.ok");
    let menu = d.ok("ui.menu.list", json!({}));
    let rose = menu.as_array().unwrap().iter().find(|m| m["id"] == "edit.label.rose").unwrap();
    assert_eq!(rose["label"], "Interview");
}

#[test]
fn snap_playhead_and_return_to_beginning() {
    let mut d = Driver::demo();
    // At playback end, return to beginning
    let dur = d.harness.state().session.active_sequence().unwrap().duration();
    d.exec("playhead.set", json!({"time": dur.0}));
    d.exec("prefs.set", json!({"key": "timeline.returnToBeginning", "value": false}));
    d.frames(2);
    d.ok("ui.playback", json!({"action": "play"}));
    let ph = d.harness.state().session.playhead();
    d.ok("ui.playback", json!({"action": "stop"}));
    assert!(ph.0 > 0, "stays at the end");
    d.exec("prefs.set", json!({"key": "timeline.returnToBeginning", "value": true}));
    d.exec("playhead.set", json!({"time": dur.0}));
    d.ok("ui.playback", json!({"action": "play"}));
    let ph = d.harness.state().session.playhead();
    d.ok("ui.playback", json!({"action": "stop"}));
    assert!(ph.0 < dur.0 / 2, "restarts from the beginning: {ph:?}");
}

/// Settings ▸ Timeline ▸ Snap playhead in Timeline: on, a scrub near a cut stops at it while Snap is on; off, the
/// playhead goes where the pointer does. With Shift held it stops at the cut whatever the setting and Snap say.
#[test]
fn a_ruler_scrub_snaps_as_the_snap_playhead_setting_says() {
    let mut d = Driver::demo();
    d.frames(2);
    let seq = d.harness.state().session.active_sequence().unwrap().clone();
    let rate = seq.settings.frame_rate;
    // a clip's end on a track above the first, with no other track's edge near it
    let ends = |t: &filmcraft_project::Track| t.items.iter().flat_map(|i| [i.start, i.end()]).collect::<Vec<_>>();
    let tracks: Vec<_> = seq.all_tracks().map(ends).collect();
    let cut = tracks.iter().enumerate().skip(1).find_map(|(n, own)| {
        own.iter().copied().find(|t| t.0 > 0 && tracks.iter().enumerate().all(|(m, other)| m == n || other.iter().all(|o| (*o - *t).seconds().abs() > 0.5)))
    });
    let cut = cut.expect("a cut of its own on a track above the first");
    let pps = 200.0;
    // drags the ruler from the right to 5 points past the cut: within the snap reach, and a few frames off
    let scrub = |d: &mut Driver, snap: bool, setting: bool, shift: bool| {
        if d.harness.state().session.state.snapping != snap {
            d.exec("sequence.snap", json!({}));
        }
        d.exec("prefs.set", json!({"key": "timeline.snapPlayhead", "value": setting}));
        d.exec("playhead.set", json!({"time": 0}));
        d.ok("ui.set", json!({"timeline": {"pps": pps, "scroll": (cut.seconds() - 2.0).max(0.0)}}));
        d.frames(3);
        let (view, rect) = (d.harness.state().ui.timeline.time, d.element_rect("timeline.ruler").unwrap());
        let x = rect[0] + (cut - view.start).seconds() * view.points_per_second + 5.0;
        let y = rect[1] + rect[3] * 0.6;
        d.ok("ui.drag", json!({"from": {"x": x + 120.0, "y": y}, "to": {"x": x, "y": y}, "steps": 8, "modifiers": {"shift": shift}}));
        d.frames(3);
        d.harness.state().session.playhead()
    };
    let free = rate.snap_nearest(cut + filmcraft_time::Tick::from_seconds_f64(5.0 / pps));
    assert_ne!(free, cut);
    assert_eq!(scrub(&mut d, true, true, false), cut, "the setting on");
    assert_eq!(scrub(&mut d, true, false, true), cut, "Shift with the setting off");
    assert_eq!(scrub(&mut d, false, false, true), cut, "Shift with Snap off too");
    assert_eq!(scrub(&mut d, false, true, false), free, "Snap off");
    assert_eq!(scrub(&mut d, true, false, false), free, "the setting off");
}

/// #1090: a press on the ruler moves the playhead there at once, before the pointer moves or the
/// button comes up, as in Premiere Pro.
#[test]
fn playhead_jumps_to_a_press_on_the_ruler() {
    let mut d = Driver::demo();
    d.frames(2);
    let seq = d.harness.state().session.active_sequence().unwrap().clone();
    let v1 = &seq.video_tracks[0];
    let cut = v1.items[1].start;
    let id = v1.items[1].id.0;
    let rect = |d: &mut Driver, id: &str| -> [f64; 4] {
        let v = d.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        [r[0], r[1], r[2], r[3]]
    };
    let clip = rect(&mut d, &format!("timeline.clip.{id}"));
    let ruler = rect(&mut d, "timeline.ruler");
    d.exec("playhead.set", json!({"time": 0}));
    d.frames(2);
    assert_eq!(d.harness.state().session.playhead().0, 0);
    let p = egui::pos2((clip[0] + 40.0) as f32, (ruler[1] + ruler[3] / 2.0) as f32);
    let button = |d: &mut Driver, pressed: bool| {
        d.harness.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        d.frames(2);
    };
    d.harness.input_mut().events.push(egui::Event::PointerMoved(p));
    d.frames(1);
    button(&mut d, true);
    let ph = d.harness.state().session.playhead();
    assert!(ph > cut, "the playhead is under the pressed button: {ph:?} vs {cut:?}");
    button(&mut d, false);
    assert_eq!(d.harness.state().session.playhead(), ph, "the release leaves it there");
}

// The automation ids of the Label Color Presets row's buttons are the framework's (`NamedPresetRow` parts `import`,
// `export`, `folder`, `delete`; its `save` is the new-preset name prompt, not the file Save…). `ui.pick {files}`
// answers the host `Files` pick; `craft::ui::runtime::frame::take_output` reads `FrameOutput`.
const LOAD: &str = "settings.labelPresets.import";
const SAVE: &str = "settings.labelPresets.export";
const FOLDER: &str = "settings.labelPresets.folder";
const DELETE: &str = "settings.labelPresets.delete";

/// Settings ▸ Labels: a label's swatch opens a colour dialog over the window. OK puts its colour in the draft (applied
/// with the window's OK); Cancel leaves the label's colour as it was.
#[test]
fn a_label_swatch_opens_a_colour_dialog_whose_ok_sets_the_draft() {
    let mut d = Driver::demo();
    d.menu("app.settings.labels");
    let before = d.draft()["values"]["labels"]["colors"]["rose"]["color"].clone();

    d.click("settings.labels.colors.rose.color");
    d.frames(2);
    assert!(d.has("settings.color.picker.hex"), "the swatch opens the colour dialog");
    d.click("settings.color.picker.hex");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "#102030"}));
    d.frames(2);
    d.click("settings.color.cancel");
    d.frames(2);
    assert!(!d.has("settings.color.picker.hex"), "Cancel closes the dialog");
    assert_eq!(d.draft()["values"]["labels"]["colors"]["rose"]["color"], before, "Cancel leaves the colour");

    d.click("settings.labels.colors.rose.color");
    d.frames(2);
    d.click("settings.color.picker.hex");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "#102030"}));
    d.frames(2);
    d.click("settings.color.ok");
    d.frames(2);
    assert!(!d.has("settings.color.picker.hex"), "OK closes the dialog");
    assert_eq!(d.draft()["values"]["labels"]["colors"]["rose"]["color"], "#102030", "OK sets the label's colour in the draft");
    assert_ne!(d.pref("labels.colors.rose.color"), "#102030", "the window's OK applies it, not the dialog's");
    d.click("settings.ok");
    assert_eq!(d.pref("labels.colors.rose.color"), "#102030", "applied with the window's OK");
}

/// Settings ▸ Labels ▸ Label Color Presets: built-in presets can't be deleted; a bad import writes nothing and a
/// good one is copied into the presets folder and chosen; Save writes the dialog's labels; Show Folder queues the
/// folder to open; Cancel reverts, a choice applies on OK.
#[test]
fn label_color_presets() {
    let mut d = Driver::demo_picking();
    let dir = std::env::temp_dir().join(format!("filmcraft-label-presets-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let folder = dir.join("Label Presets");
    d.harness.state_mut().session.prefs_path = Some(dir.join("preferences.json"));
    let preset = |name: &str, color: &str| {
        let labels: Vec<Value> = (0..16).map(|i| json!({"name": format!("{name} {i}"), "color": color})).collect();
        serde_json::to_vec(&json!({"name": name, "labels": labels})).unwrap()
    };
    let answer = |d: &mut Driver, path: &std::path::Path| {
        d.ok("ui.pick", json!({"files": [path.to_string_lossy()]}));
        d.frames(3);
    };

    d.menu("app.settings.labels");
    // Delete is reported disabled on a built-in, and a click on it reaches the button, which refuses it
    let found = d.ok("ui.elements", json!({"prefix": DELETE}));
    let delete = found.as_array().and_then(|els| els.iter().find(|e| e["id"] == DELETE)).cloned();
    assert_eq!(delete.as_ref().map(|e| e["enabled"].clone()), Some(json!(false)), "Delete is disabled on a built-in preset: {found}");
    d.click(DELETE);
    assert_eq!(d.draft()["values"]["labels"]["preset"], "Default", "built-ins can't be deleted");

    // a bad file: nothing changes, nothing is copied
    let bad = dir.join("bad.json");
    std::fs::write(&bad, preset("Bad", "#zzzzzz")).unwrap();
    let before = d.draft()["values"]["labels"].clone();
    d.click(LOAD);
    answer(&mut d, &bad);
    assert_eq!(d.draft()["values"]["labels"], before);
    assert!(!folder.join("Bad.json").exists());

    // a good one is copied into the folder and chosen
    let good = dir.join("from a colleague.json");
    std::fs::write(&good, preset("Team", "#102030")).unwrap();
    d.click(LOAD);
    answer(&mut d, &good);
    assert!(folder.join("Team.json").is_file());
    assert_eq!(d.draft()["values"]["labels"]["colors"]["rose"], json!({"name": "Team 6", "color": "#102030"}));
    d.shot("labels-presets");

    // Save writes what the window shows
    d.edit(json!({"labels.colors.violet.color": "#abcdef"}));
    let out = dir.join("Shared.json");
    d.click(SAVE);
    answer(&mut d, &out);
    let written: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(written["labels"][0], json!({"name": "Team 0", "color": "#abcdef"}));

    // Show Folder queues the folder for the host to open. The app runs a frame's queued opens as the next frame
    // starts (`framework::before_input`), and the click can act a frame before `ui.click` answers, so every frame's
    // output is read as it ends, from the request on.
    let (request, reply) = ControlRequest::new("ui.click", json!({"id": FOLDER}));
    d.tx.send(request).unwrap();
    let mut opened = Vec::new();
    let mut answered = None;
    let mut settle = Driver::CLICK_SETTLE;
    for _ in 0..600 {
        d.frames(1);
        opened.extend(craft::ui::runtime::frame::take_output(&d.harness.ctx).opened);
        if answered.is_none() {
            answered = reply.try_recv().ok();
        } else if settle == 0 {
            break;
        } else {
            settle -= 1;
        }
    }
    let answered = answered.unwrap_or_default();
    assert_eq!(answered["ok"], true, "Show Folder: {answered}");
    assert!(opened.iter().any(|r| matches!(r, craft::ui::runtime::open::OpenRequest::File(p) if *p == folder)), "{opened:?}");

    // Cancel discards the choice
    d.click("settings.cancel");
    assert_eq!(d.pref("labels.preset"), "Default");
    assert_eq!(d.pref("labels.colors.rose.name"), "Rose");

    // a choice applies on OK
    d.menu("app.settings.labels");
    d.click(LOAD);
    answer(&mut d, &good);
    d.click("settings.ok");
    assert_eq!(d.pref("labels.preset"), "Team");
    assert_eq!(d.pref("labels.colors.rose.color"), "#102030");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The window itself notices control input: Reset Section clicked by an agent on AI Integrations, then OK clicked by
/// the person, keeps the saved values and the window open (production #5460).
#[test]
fn reset_by_control_input_is_not_saved_by_the_persons_ok() {
    let mut d = Driver::demo();
    let mut agents = d.harness.state().session.prefs.integrations.clone();
    agents.read_root = "/mine".into();
    d.harness.state_mut().session.set_agent_settings(agents).unwrap();
    d.menu("app.settings.integrations");
    d.click("settings.reset");
    assert_ne!(d.draft()["values"]["integrations"]["readRoot"], "/mine", "reset in the draft");
    // The person's OK: the harness's own click, not control input.
    d.harness.get_by_label("OK").click();
    d.frames(3);
    assert_eq!(d.harness.state().session.prefs.integrations.read_root, "/mine");
    let draft = d.draft();
    assert!(!draft.is_null(), "the window stays open");
    assert_eq!(draft["values"]["integrations"]["readRoot"], "/mine", "put back");
    assert!(!draft["message"].as_str().unwrap_or_default().is_empty(), "and says why: {draft}");
}

/// Reset Section on Appearance keeps the saved copy of the suite's selection (`appearance.lastSuite`, which the
/// preferences refuse to replace), so OK saves and closes, and it drops a mode picked before it: OK shows the default
/// appearance, not the discarded pick.
#[test]
fn reset_appearance_saves_and_drops_a_pending_pick() {
    use craft::theme::ModeChoice;
    let mut d = Driver::demo();
    d.wait_until("the suite accepted a selection", |d| d.harness.state().session.prefs.appearance.last_suite.is_object());
    d.menu("app.settings.appearance");
    d.click("settings.reset");
    d.click("settings.ok");
    assert!(d.draft().is_null(), "OK saves the reset and closes: {}", d.draft());
    assert!(d.harness.state().session.prefs.appearance.last_suite.is_object(), "the saved selection stays");

    let pick_light = |d: &mut Driver| {
        d.menu("app.settings.appearance");
        d.harness.get_by_label("Appearance Mode").click();
        d.frames(3);
        d.harness.get_by_label("Light").click();
        d.frames(3);
    };
    let shown = |d: &mut Driver| {
        d.frames(3);
        let system = craft::ui::runtime::env::system_appearance(&d.harness.ctx);
        filmcraft_ui_egui::appearance::app_root_env(d.harness.state(), &system).mode
    };
    assert_eq!(shown(&mut d), ModeChoice::Dark, "the premise: the default appearance");
    // a pick that OK applies, then the same pick discarded by Reset
    pick_light(&mut d);
    d.click("settings.ok");
    assert_eq!(shown(&mut d), ModeChoice::Light, "the premise: the pick reaches the suite on OK");
    d.menu("app.settings.appearance");
    d.click("settings.reset");
    d.click("settings.ok");
    assert_eq!(shown(&mut d), ModeChoice::Dark, "Reset alone puts the default appearance back");
    pick_light(&mut d);
    d.click("settings.reset");
    d.click("settings.ok");
    assert!(d.draft().is_null(), "OK closes");
    assert_eq!(shown(&mut d), ModeChoice::Dark, "the default appearance, not the discarded Light");
}

#[test]
fn preferences_sidebar_keeps_the_clicked_page() {
    let mut d = Driver::demo();
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    d.menu("app.settings.general");
    for (label, page) in [("Audio", "audio"), ("General", "general")] {
        d.harness.get_by_role_and_label(egui::accesskit::Role::ListItem, label).click();
        d.frames(4);
        assert_eq!(d.draft()["page"], page);
    }
}
