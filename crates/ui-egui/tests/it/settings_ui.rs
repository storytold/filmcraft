//! The Settings window, driven headless through the control channel: opening pages, editing the draft
//! with `ui.set {settings}`, the footer's OK / Cancel / Reset Section by their automation keys, and the
//! settings that change the UI right away (tooltips, label names in the Edit ▸ Label menu).
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu.

use crate::support::{Drive, Launch, builder, demo_session, driver, with_shots};
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_shots(builder()))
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
}

/// One table for edits: they reach the draft, apply on OK and not on Cancel; Reset Section resets only its page
/// and keeps the recent-projects list; the settings that act at once follow OK.
#[test]
fn checkbox_edits_apply_on_ok_and_not_on_cancel() {
    let mut d = Driver::demo();
    d.menu("app.settings.trim");
    d.edit(json!({"trim.selectionToolRollRipple": true}));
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

    // the recent-projects list outlives a reset of General
    d.menu("app.settings.general");
    let recent = d.draft()["values"]["general"]["recentProjects"].clone();
    d.edit(json!({"general.showToolTips": false}));
    d.click("settings.reset");
    assert_eq!(d.draft()["values"]["general"]["recentProjects"], recent);
    assert_eq!(d.draft()["values"]["general"]["showToolTips"], true, "the page's other values are back to the defaults");
    d.click("settings.cancel");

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
    let drafted = d.draft()["values"]["labels"]["colors"]["rose"].clone();
    let buttons = d.ok("ui.elements", json!({"prefix": "settings."}));
    let buttons: Vec<&Value> =
        buttons.as_array().unwrap().iter().filter(|e| ["settings.ok", "settings.apply", "settings.cancel"].contains(&e["id"].as_str().unwrap_or(""))).collect();
    let footer: Vec<String> = buttons.iter().map(|e| format!("{}={}", e["id"], e["enabled"])).collect();
    eprintln!("DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: footer before OK {}", footer.join(" "));
    {
        use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
        let focus = d.harness.query(By::new().predicate(|n| n.is_focused())).and_then(|n| n.accesskit_node().author_id().map(str::to_owned));
        eprintln!("DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: focus before OK {focus:?}");
    }
    d.click("settings.ok");
    eprintln!("DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: open after first OK {}", !d.inspect()["ui"]["settings"].is_null());
    d.click("settings.ok");
    let after = d.inspect()["ui"]["settings"].clone();
    eprintln!(
        "DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: after OK settings {} page {} rose {} ids {:?}",
        !after.is_null(),
        after["page"],
        after["values"]["labels"]["colors"]["rose"],
        d.ids("settings.").len()
    );
    eprintln!("DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: draft before OK {drafted} status {:?}", d.harness.state().ui.status);
    let menu = d.ok("ui.menu.list", json!({}));
    let rose = menu.as_array().unwrap().iter().find(|m| m["id"] == "edit.label.rose").unwrap();
    let pref = d.harness.state().session.prefs.labels.name(filmcraft_project::Label::Rose);
    let open = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    let still = d.draft();
    let seen = d.exec("prefs.get", json!({"key": "labels.colors.rose.name"}));
    eprintln!(
        "DIAG checkbox_edits_apply_on_ok_and_not_on_cancel: rose menu {rose} pref name {pref:?} prefs.get {seen} dialogs {open} settings still open: {still}"
    );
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
// answers the host `Files` pick (sh.A22); `craft::ui::runtime::frame::take_output` reads `FrameOutput` (pf.C11k).
const LOAD: &str = "settings.labelPresets.import";
const SAVE: &str = "settings.labelPresets.export";
const FOLDER: &str = "settings.labelPresets.folder";
const DELETE: &str = "settings.labelPresets.delete";

/// Settings ▸ Labels ▸ Label Color Presets: built-in presets can't be deleted; a bad import writes nothing and a
/// good one is copied into the presets folder and chosen; Save writes the dialog's labels; Show Folder queues the
/// folder to open; Cancel reverts, a choice applies on OK.
#[test]
fn label_color_presets() {
    let mut d = Driver::demo();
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
    let refused = d.call("ui.click", json!({"id": DELETE}));
    assert_eq!(refused["ok"], false, "Delete is disabled on a built-in preset: {refused}");
    d.frames(3);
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

    // Save writes what the window shows
    d.edit(json!({"labels.colors.violet.color": "#abcdef"}));
    let out = dir.join("Shared.json");
    d.click(SAVE);
    answer(&mut d, &out);
    let written: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(written["labels"][0], json!({"name": "Team 0", "color": "#abcdef"}));

    // Show Folder queues the folder for the host to open
    d.click(FOLDER);
    let opened = craft::ui::runtime::frame::take_output(&d.harness.ctx).opened;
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
