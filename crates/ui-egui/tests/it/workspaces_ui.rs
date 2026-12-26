//! Window ▸ Workspaces, driven headless through the control channel: save a layout as a new
//! workspace, switch away and back, Reset to Saved Layout, save changes to a built-in and restore
//! it, rename and delete in the Edit Workspaces dialog, and the saved workspaces (and the one in use)
//! surviving a restart through `workspaces.json` in the data directory.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write
//! `workspaces-*.png`.

use std::path::{Path, PathBuf};

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    /// The demo project with its preferences (and workspaces) in `data`.
    fn launch(data: &Path) -> Self {
        let mut session = demo_session();
        session.prefs_path = Some(data.join("preferences.json"));
        Self::open(session, with_snapshots(builder()))
    }

    fn menu(&mut self, id: &str, params: Value) -> Value {
        self.ok("ui.menu.invoke", json!({"id": id, "params": params}))
    }

    fn menu_err(&mut self, id: &str, params: Value) -> String {
        let v = self.call("ui.menu.invoke", json!({"id": id, "params": params}));
        assert_eq!(v["ok"], json!(false), "{id} {params} should fail: {v}");
        v["error"].as_str().unwrap_or_default().to_string()
    }

    fn workspace(&mut self) -> String {
        self.app().ui.workspace.clone()
    }

    fn shows(&mut self, p: PanelKind) -> bool {
        self.app().ui.dock.contains(&p)
    }

    /// Window ▸ Workspaces as (label, checked) in menu order.
    fn workspaces_menu(&mut self) -> Vec<(String, bool)> {
        let items = self.ok("ui.menu.list", json!({}));
        items
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["path"] == json!(["Window", "Workspaces"]))
            .map(|i| (i["label"].as_str().unwrap().to_string(), i["checked"] == json!(true)))
            .collect()
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("workspaces-{name}.png"));
    }
}

fn data_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("filmcraft-workspaces-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn saved_file(data: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(data.join("workspaces.json")).expect("workspaces.json written")).unwrap()
}

#[test]
fn the_lined_script_workspace_opens_its_layout_and_comes_back_after_a_restart() {
    let data = data_dir("lined-script");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.linedscript", json!({}));
    assert_eq!(d.workspace(), "Lined Script");
    assert!(d.shows(PanelKind::Script) && d.shows(PanelKind::Program) && d.shows(PanelKind::Timeline));
    assert!(d.workspaces_menu().iter().any(|(name, checked)| name == "Lined Script" && *checked));
    d.snapshot("lined-script");
    d.app().remember_layout();
    drop(d);

    let mut reopened = Driver::launch(&data);
    assert_eq!(reopened.workspace(), "Lined Script", "a project closed in Lined Script reopens in it, not in Editing");
    assert!(reopened.shows(PanelKind::Script));
    drop(reopened);

    // a file from before #5364, when the built-in was named Script, opens the restored built-in
    let mut prefs = saved_file(&data);
    prefs["current"] = json!("Script");
    prefs["last"]["name"] = json!("Script");
    std::fs::write(data.join("workspaces.json"), serde_json::to_vec(&prefs).unwrap()).unwrap();
    let mut old = Driver::launch(&data);
    assert_eq!(old.workspace(), "Lined Script");
    assert!(old.shows(PanelKind::Script));
}

#[test]
fn a_custom_workspace_named_script_stays_the_users_own() {
    // While the built-in was retired, an editor could save their own workspace named Script
    let data = data_dir("custom-script");
    let mut d = Driver::launch(&data);
    d.menu("window.panel.Script", json!({}));
    d.menu("window.panel.Info", json!({}));
    d.app().remember_layout();
    drop(d);
    let mut prefs = saved_file(&data);
    prefs["current"] = json!("Script");
    prefs["last"]["name"] = json!("Script");
    prefs["saved"] = json!([prefs["last"]]);
    std::fs::write(data.join("workspaces.json"), serde_json::to_vec(&prefs).unwrap()).unwrap();

    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Script", "the saved custom workspace opens, not the built-in");
    assert!(d.shows(PanelKind::Script) && d.shows(PanelKind::Info), "with its own layout");
    let menu = d.workspaces_menu();
    assert!(menu.iter().any(|(name, checked)| name == "Script" && *checked), "{menu:?}");
    assert!(menu.iter().any(|(name, checked)| name == "Lined Script" && !*checked), "{menu:?}");
    // the custom workspace's own controls work: rename it, then delete it
    assert_eq!(d.menu("window.workspace.rename", json!({"from": "Script", "to": "My Script"}))["to"], "My Script");
    assert!(d.workspaces_menu().iter().any(|(name, _)| name == "My Script"));
    d.menu("window.workspace.delete", json!({"name": "My Script"}));
    let menu = d.workspaces_menu();
    assert!(!menu.iter().any(|(name, _)| name == "My Script" || name == "Script"), "{menu:?}");
    assert!(menu.iter().any(|(name, _)| name == "Lined Script"), "the built-in stays");
}

#[test]
fn a_custom_workspace_already_named_lined_script_keeps_its_layout_under_a_distinct_name() {
    // Before this build the built-in was named Script, so an editor could save their own
    // workspace as Lined Script. A file from then has no `linedScriptBuiltin` marker.
    let data = data_dir("custom-lined-script");
    let mut d = Driver::launch(&data);
    d.menu("window.panel.Script", json!({}));
    d.menu("window.panel.Info", json!({}));
    d.app().remember_layout();
    drop(d);
    let mut prefs = saved_file(&data);
    prefs.as_object_mut().unwrap().remove("linedScriptBuiltin");
    prefs["current"] = json!("Lined Script");
    prefs["last"]["name"] = json!("Lined Script");
    prefs["saved"] = json!([prefs["last"]]);
    std::fs::write(data.join("workspaces.json"), serde_json::to_vec(&prefs).unwrap()).unwrap();

    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Lined Script (custom)", "the saved custom workspace keeps being the current one");
    assert!(d.shows(PanelKind::Script) && d.shows(PanelKind::Info), "with its own layout");
    let menu = d.workspaces_menu();
    assert!(menu.iter().any(|(name, checked)| name == "Lined Script (custom)" && *checked), "{menu:?}");
    assert!(menu.iter().any(|(name, checked)| name == "Lined Script" && !*checked), "the built-in is separate: {menu:?}");
    assert_eq!(d.menu("window.workspace.rename", json!({"from": "Lined Script (custom)", "to": "My Lined Script"}))["to"], "My Lined Script");
    d.menu("window.workspace.delete", json!({"name": "My Lined Script"}));
    let menu = d.workspaces_menu();
    assert!(!menu.iter().any(|(name, _)| name.starts_with("My Lined Script") || name == "Lined Script (custom)"), "{menu:?}");
    assert!(menu.iter().any(|(name, _)| name == "Lined Script"), "the built-in stays");

    // From this build on, saved changes to the built-in stay the built-in's after a restart.
    d.menu("window.workspace.linedscript", json!({}));
    d.menu("window.panel.Markers", json!({}));
    d.menu("window.workspace.saveChanges", json!({}));
    d.app().remember_layout();
    drop(d);
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Lined Script");
    assert!(d.shows(PanelKind::Markers), "the built-in's saved changes come back");
    assert!(!d.workspaces_menu().iter().any(|(name, _)| name.starts_with("Lined Script (custom)")));
}

fn built_in_keeps_saved_changes_and_restores(d: &mut Driver) {
    // Save Changes to this Workspace on a built-in; it can't be deleted, only restored
    d.ok("ui.set", json!({"workspace": "Assembly"}));
    d.ok("ui.panel.close", json!({"panel": "History"}));
    d.menu("window.workspace.saveChanges", json!({}));
    d.ok("ui.set", json!({"workspace": "Cutting"}));
    d.ok("ui.set", json!({"workspace": "Assembly"}));
    assert!(!d.shows(PanelKind::History), "the built-in keeps its saved changes");
    assert_eq!(d.menu("window.workspace.delete", json!({"name": "Assembly"}))["restored"], "Assembly");
    assert!(d.shows(PanelKind::History), "restoring the current built-in shows its original layout");
    assert!(d.menu_err("window.workspace.delete", json!({"name": "Assembly"})).contains("can't be deleted"));
    assert!(d.menu_err("window.workspace.rename", json!({"from": "Assembly", "to": "Mine"})).contains("keeps its name"));
}

/// Window ▸ Workspaces end to end: save a new workspace, switch away and back, reset, save changes
/// to a built-in and restore it, rename and delete, and the saved ones surviving a restart.
#[test]
fn save_switch_reset_rename_delete_and_restart() {
    let data = data_dir("cycle");
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Editing");
    assert!(d.shows(PanelKind::Metadata));

    // Save as New Workspace: the current layout under a new name, now the current workspace
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    assert_eq!(d.menu("window.workspace.saveAs", json!({"name": "Cutting"}))["workspace"], "Cutting");
    assert_eq!(d.workspace(), "Cutting");
    assert_eq!(saved_file(&data)["saved"][0]["name"], "Cutting");
    let menu = d.workspaces_menu();
    let names: Vec<&str> = menu.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        names,
        [
            "All Panels",
            "Assembly",
            "Audio",
            "Captions and Graphics",
            "Color",
            "Cutting",
            "Editing",
            "Effects",
            "Learning",
            "Lined Script",
            "Review",
            "Vertical",
            "Reset to Saved Layout",
            "Save Changes to this Workspace",
            "Save as New Workspace…",
            "Edit Workspaces…"
        ],
        "one alphabetical list, then the layout commands"
    );
    assert!(menu.iter().any(|(l, c)| l == "Cutting" && *c), "the current workspace is checked: {menu:?}");
    d.snapshot("menu-list");

    // a name in use, an empty one or a command's name is refused
    assert!(d.menu_err("window.workspace.saveAs", json!({"name": "editing"})).contains("already exists"));
    assert!(d.menu_err("window.workspace.saveAs", json!({"name": "  "})).contains("needs a name"));
    assert!(d.menu_err("window.workspace.saveAs", json!({"name": "Reset"})).contains("can't be used"));

    // switch away and back (by menu and by ui.set): the saved layout comes back
    d.menu("window.workspace.color", json!({}));
    assert_eq!(d.workspace(), "Color");
    assert!(d.shows(PanelKind::LumetriColor));
    d.ok("ui.set", json!({"workspace": "cutting"}));
    assert_eq!(d.workspace(), "Cutting");
    assert!(!d.shows(PanelKind::Metadata) && !d.shows(PanelKind::LumetriColor));

    // Reset to Saved Layout undoes changes made since the save
    d.ok("ui.panel.close", json!({"panel": "Project"}));
    assert!(!d.shows(PanelKind::Project));
    d.menu("window.workspace.reset", json!({}));
    assert!(d.shows(PanelKind::Project) && !d.shows(PanelKind::Metadata));

    built_in_keeps_saved_changes_and_restores(&mut d);

    // rename follows the current workspace
    d.ok("ui.set", json!({"workspace": "Cutting"}));
    d.menu("window.workspace.rename", json!({"from": "Cutting", "to": "Fine Cut"}));
    assert_eq!(d.workspace(), "Fine Cut");
    assert!(d.call("ui.set", json!({"workspace": "Cutting"}))["ok"] == json!(false));
    drop(d);

    // restart: the saved workspaces and the one in use come back
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Fine Cut");
    assert!(!d.shows(PanelKind::Metadata));
    assert!(d.workspaces_menu().iter().any(|(l, c)| l == "Fine Cut" && *c));

    // delete the current user workspace: back to Editing, gone from the menu and the file
    assert_eq!(d.menu("window.workspace.delete", json!({"name": "Fine Cut"}))["deleted"], "Fine Cut");
    assert_eq!(d.workspace(), "Editing");
    assert!(!d.workspaces_menu().iter().any(|(l, _)| l == "Fine Cut"));
    assert_eq!(saved_file(&data)["saved"], json!([]));
    let _ = std::fs::remove_dir_all(&data);
}

/// #2421: panel changes made without Save Changes to this Workspace come back after a restart
/// (the layout in use when the app closed is remembered per workspace); Reset to Saved Layout
/// still returns to the saved layout, and another workspace's remembered layout is not applied.
#[test]
fn the_layout_in_use_at_close_comes_back_without_saving() {
    let data = data_dir("remember");
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Editing");
    assert!(d.shows(PanelKind::Metadata));
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    // the exit path is what remembers it
    eframe::App::on_exit(d.app());
    assert_eq!(saved_file(&data)["last"]["name"], "Editing");
    assert_eq!(saved_file(&data)["saved"], json!([]), "nothing was saved as a workspace");
    drop(d);

    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Editing");
    assert!(!d.shows(PanelKind::Metadata), "the layout in use at close comes back");
    d.menu("window.workspace.reset", json!({}));
    assert!(d.shows(PanelKind::Metadata), "Reset to Saved Layout returns to the saved layout");

    // closed in Color: Color comes back as it was, Editing opens its saved layout
    d.ok("ui.set", json!({"workspace": "Color"}));
    assert!(d.shows(PanelKind::LumetriScopes));
    d.ok("ui.panel.close", json!({"panel": "LumetriScopes"}));
    d.app().remember_layout();
    drop(d);
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Color");
    assert!(!d.shows(PanelKind::LumetriScopes));
    d.ok("ui.set", json!({"workspace": "Editing"}));
    assert!(d.shows(PanelKind::Metadata), "another workspace's remembered layout does not apply");
    let _ = std::fs::remove_dir_all(&data);
}

/// The Timeline comes back after a restart as the user set it up: the line between video and audio, the headers'
/// width, the track heights a new sequence opens with, and what the wrench menu shows.
#[test]
fn the_timeline_comes_back_as_it_was_set_up() {
    let data = data_dir("timeline");
    let mut d = Driver::launch(&data);
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 44.0, "audioTrackHeight": 88.0}}));
    {
        let tv = &mut d.app().ui.timeline;
        (tv.split, tv.header_w, tv.show_thumbnails, tv.show_waveforms) = (0.25, 240.0, false, false);
    }
    d.frames(3);
    drop(d);

    let mut d = Driver::launch(&data);
    d.frames(3);
    let tv = &d.app().ui.timeline;
    assert_eq!((tv.split, tv.header_w, tv.show_thumbnails, tv.show_waveforms, tv.show_video_names), (0.25, 240.0, false, false, true));
    assert_eq!((tv.video_track_h, tv.audio_track_h), (44.0, 88.0));
    drop(d);

    // a damaged or edited file never gives a Timeline that cannot be used
    let damaged = [
        "not json",
        r#"{"split": 7.0, "headerWidth": -3.0, "videoTrackHeight": 1e9, "audioTrackHeight": null}"#,
        r#"{"videoTrackHeight": 1e9, "audioTrackHeight": 1.0}"#,
        r#"{"split": "x"}"#,
    ];
    for text in damaged {
        std::fs::write(data.join("timeline.json"), text).unwrap();
        let mut d = Driver::launch(&data);
        d.frames(3);
        let tv = &d.app().ui.timeline;
        assert!((0.0..=1.0).contains(&tv.split) && (100.0..=1000.0).contains(&tv.header_w), "{text}: {} {}", tv.split, tv.header_w);
        // no taller or lower than the track height commands go
        let heights = 24.0..=240.0;
        assert!(heights.contains(&tv.video_track_h) && heights.contains(&tv.audio_track_h), "{text}: {} {}", tv.video_track_h, tv.audio_track_h);
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// A project's own track heights win over the setup kept beside the preferences: after a restart the Timeline opens
/// with the heights last used, and opening the project shows the heights it was saved with.
#[test]
fn a_projects_own_track_heights_win_over_the_kept_setup() {
    let data = data_dir("timeline-project");
    let path = data.join("own.fcproj").to_string_lossy().to_string();
    let heights = |d: &mut Driver| (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    let mut d = Driver::launch(&data);
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 96.0, "audioTrackHeight": 72.0}}));
    d.frames(3);
    d.exec("file.saveAs", json!({"path": path}));
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 44.0, "audioTrackHeight": 40.0}}));
    d.frames(3);
    drop(d);

    let mut d = Driver::launch(&data);
    d.frames(3);
    assert_eq!(heights(&mut d), (44.0, 40.0), "premise: the heights last used come back");
    d.exec("file.open", json!({"path": path}));
    d.frames(3);
    assert_eq!(heights(&mut d), (96.0, 72.0), "the project's own heights");
    let _ = std::fs::remove_dir_all(&data);
}

/// A setup that could not be written is not written again in every frame, but once more when the app closes.
#[test]
fn a_timeline_setup_that_could_not_be_saved_is_saved_at_exit() {
    let data = data_dir("timeline-retry");
    let mut d = Driver::launch(&data);
    d.frames(2);
    let (file, in_the_way) = (data.join("timeline.json"), data.join("timeline.json.tmp"));
    std::fs::create_dir_all(&in_the_way).unwrap();
    d.app().ui.timeline.split = 0.25;
    d.frames(3);
    assert!(!file.exists(), "premise: it can't be written");
    std::fs::remove_dir(&in_the_way).unwrap();
    d.frames(3);
    assert!(!file.exists(), "nothing changed since, so no frame tries again");
    eframe::App::on_exit(d.app());
    drop(d);
    let mut d = Driver::launch(&data);
    d.frames(2);
    assert_eq!(d.app().ui.timeline.split, 0.25);
    let _ = std::fs::remove_dir_all(&data);
}

/// A window closed before its first frame has not brought the workspace back yet: what the last
/// launch remembered stays, not the default workspace's layout.
#[test]
fn closing_before_the_first_frame_keeps_the_remembered_layout() {
    let data = data_dir("remember-early");
    let mut d = Driver::launch(&data);
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.panel.close", json!({"panel": "LumetriScopes"}));
    d.app().remember_layout();
    drop(d);
    let before = saved_file(&data);
    assert_eq!(before["last"]["name"], "Color");

    let mut session = Session::default();
    session.prefs_path = Some(data.join("preferences.json"));
    FilmcraftApp::new(session, &egui::Context::default()).remember_layout();
    assert_eq!(saved_file(&data), before);
    let _ = std::fs::remove_dir_all(&data);
}

/// A `workspaces.json` whose workspace in use names no workspace (edited or damaged): the launch
/// keeps the default layout, and closing it does not replace the remembered one.
#[test]
fn a_current_workspace_that_names_none_keeps_the_remembered_layout() {
    let data = data_dir("remember-unknown");
    let mut d = Driver::launch(&data);
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.panel.close", json!({"panel": "LumetriScopes"}));
    d.app().remember_layout();
    drop(d);
    let mut file = saved_file(&data);
    file["current"] = json!("Gone");
    std::fs::write(data.join("workspaces.json"), serde_json::to_vec_pretty(&file).unwrap()).unwrap();

    let mut d = Driver::launch(&data);
    // a write of the workspaces in the session keeps it too
    d.app().set_workspaces().unwrap();
    assert_eq!(saved_file(&data)["last"], file["last"], "a write keeps the remembered layout");
    eframe::App::on_exit(d.app());
    drop(d);
    let after = saved_file(&data);
    assert_eq!(after, file, "the remembered layout stays");
    let _ = std::fs::remove_dir_all(&data);
}

/// A layout saved on purpose is never beaten by an older remembered one: Save Changes to this
/// Workspace, Reset to Saved Layout and deleting a built-in's changes drop the remembered layout
/// (so a session that ends without `on_exit` still reopens the saved layout), and a rename keeps
/// the remembered layout with its workspace.
#[test]
fn a_saved_layout_wins_over_an_older_remembered_one() {
    let data = data_dir("remember-saved");
    let mut d = Driver::launch(&data);
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.app().remember_layout();
    assert!(saved_file(&data)["last"].is_object());
    drop(d);

    // save a different layout, then end without remembering (a crash): the saved layout comes back
    let mut d = Driver::launch(&data);
    assert!(!d.shows(PanelKind::Metadata));
    d.ok("ui.panel.close", json!({"panel": "Info"}));
    d.ok("ui.panel.show", json!({"panel": "Metadata"}));
    d.menu("window.workspace.saveChanges", json!({}));
    assert!(saved_file(&data)["last"].is_null(), "Save Changes drops the remembered layout");
    drop(d);
    let mut d = Driver::launch(&data);
    assert!(d.shows(PanelKind::Metadata) && !d.shows(PanelKind::Info), "the saved layout, not the remembered one");

    // Reset to Saved Layout drops it too
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.app().remember_layout();
    assert!(saved_file(&data)["last"].is_object());
    d.menu("window.workspace.reset", json!({}));
    assert!(d.shows(PanelKind::Metadata));
    assert!(saved_file(&data)["last"].is_null(), "Reset to Saved Layout drops the remembered layout");

    // a rename keeps the remembered layout with its workspace; deleting the workspace drops it
    d.menu("window.workspace.saveAs", json!({"name": "Mine"}));
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.app().remember_layout();
    assert_eq!(saved_file(&data)["last"]["name"], "Mine");
    d.menu("window.workspace.rename", json!({"from": "Mine", "to": "Ours"}));
    assert_eq!(saved_file(&data)["last"]["name"], "Ours");
    d.menu("window.workspace.delete", json!({"name": "Ours"}));
    assert!(saved_file(&data)["last"].is_null(), "deleting the workspace drops its remembered layout");
    let _ = std::fs::remove_dir_all(&data);
}

/// The workspace switcher in the header offers the actions of Window ▸ Workspaces under the list:
/// Reset, Save Changes, Save as New Workspace… and Edit Workspaces….
#[test]
fn the_header_workspace_menu_saves_resets_and_opens_the_dialogs() {
    let data = data_dir("header");
    let mut d = Driver::launch(&data);
    let ws = d.workspace();
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));

    d.click("header.workspaceName");
    d.snapshot("header-menu");
    d.click("header.workspaces.saveChanges");
    assert!(!d.has("header.workspaces.saveChanges"), "the menu closes");
    assert_eq!(saved_file(&data)["saved"][0]["name"], json!(ws), "the layout is saved to the workspace in use");

    d.ok("ui.panel.show", json!({"panel": "Metadata"}));
    d.frames(2);
    assert!(d.shows(PanelKind::Metadata));
    d.click("header.workspaceName");
    d.click("header.workspaces.reset");
    assert!(!d.shows(PanelKind::Metadata), "Reset to Saved Layout brings back the saved layout");
    assert_eq!(d.workspace(), ws);

    d.click("header.workspaceName");
    d.click("header.workspaces.saveAs");
    d.frames(2);
    assert!(d.has("workspaces.save.name"), "Save as New Workspace… asks for a name");
    d.click("workspaces.save.cancel");
    d.frames(2);
    assert!(!d.has("workspaces.save.name"), "Cancel closes the dialog");

    d.click("header.workspaceName");
    d.click("header.workspaces.edit");
    d.frames(2);
    assert!(d.has("workspaces.edit.close"), "Edit Workspaces… opens its dialog");
    let _ = std::fs::remove_dir_all(&data);
}

/// Under `UntilSaved` an edit is gone after a switch unless it was saved with Save Changes, which
/// on a built-in writes an override that `workspaces.json` holds as a saved entry named like it.
#[test]
fn an_until_saved_edit_survives_a_switch_only_when_saved() {
    use filmcraft_ui_egui::dock::{WorkspacePrefs, builtin_set};
    let data = data_dir("until-saved");
    let mut d = Driver::launch(&data);
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.set", json!({"workspace": "Editing"}));
    assert!(d.shows(PanelKind::Metadata), "an edit that was not saved is gone after a switch");

    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.menu("window.workspace.saveChanges", json!({}));
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.set", json!({"workspace": "Editing"}));
    assert!(!d.shows(PanelKind::Metadata), "a saved edit stays");
    drop(d);

    let file = data.join("workspaces.json");
    assert_eq!(saved_file(&data)["saved"][0]["name"], "Editing", "the override is a saved entry named like the built-in");
    let prefs = WorkspacePrefs::load(&file);
    let set = prefs.clone().into_set(&builtin_set());
    assert!(set.saved.is_empty() && set.overrides.contains_key("editing"), "the entry reads back as an override");
    assert_eq!(WorkspacePrefs::from_set(&set).saved, prefs.saved, "the file round-trips through the set");
    let _ = std::fs::remove_dir_all(&data);
}

/// A saved entry this version cannot read (a newer version's) stays in `workspaces.json` when the app saves after
/// restoring the readable ones: closing writes the set, which never held it.
#[test]
fn an_unreadable_saved_workspace_survives_the_app_saving() {
    let data = data_dir("unreadable");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name": "Valid"}));
    drop(d);
    let mut file = saved_file(&data);
    let future = json!({"name": "Future", "workspace": {"filmcraftV4": 5}});
    file["saved"].as_array_mut().unwrap().push(future.clone());
    std::fs::write(data.join("workspaces.json"), serde_json::to_vec(&file).unwrap()).unwrap();

    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), "Valid");
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    eframe::App::on_exit(d.app());
    d.menu("window.workspace.saveAs", json!({"name": "Other"}));
    drop(d);
    let saved = saved_file(&data)["saved"].clone();
    assert!(saved.as_array().unwrap().contains(&future), "the newer version's entry stays: {saved}");
    assert!(saved.as_array().unwrap().iter().any(|e| e["name"] == "Other"));
    let _ = std::fs::remove_dir_all(&data);
}

/// The saved `current` and `last` are workspace names: a workspace of the user's named like a built-in's id
/// (`captions-and-graphics`) opens as itself, with its own remembered layout.
#[test]
fn a_saved_name_like_a_builtin_id_opens_its_own_workspace() {
    use filmcraft_ui_egui::dock::{SavedWorkspace, WorkspacePrefs, builtin_set, workspace};
    let name = "captions-and-graphics";
    let mut layout = workspace("Editing");
    let own = SavedWorkspace::new(name, &layout).unwrap();
    layout.apply(craft_behavior::dock::Action::close(PanelKind::Info)).unwrap();
    let last = SavedWorkspace::new(name, &layout).unwrap();
    let prefs = WorkspacePrefs { saved: vec![own], current: name.into(), last: Some(last), ..WorkspacePrefs::default() };
    let data = data_dir("reopen-name-like-id");
    prefs.save(&data.join("workspaces.json")).unwrap();
    let set = prefs.into_set(&builtin_set());
    let current = set.current().expect("a current workspace");
    assert_eq!(current.name, name, "the user's workspace, not Captions and Graphics");
    assert!(set.edited.contains_key(&current.id) && set.edited.len() == 1, "the remembered layout is the user's workspace's");

    // Applying preferences and switching from the Window menu must preserve the same choice.
    let mut d = Driver::launch(&data);
    assert_eq!(d.workspace(), name);
    assert!(!d.shows(PanelKind::Info), "launch restores the last edited arrangement");
    d.menu("window.workspace.reset", json!({}));
    assert!(d.shows(PanelKind::Info), "reset restores the saved arrangement");
    d.menu("window.workspace.captionsandgraphics", json!({}));
    assert_eq!(d.workspace(), "Captions and Graphics");
    d.menu("window.workspace.captions-and-graphics", json!({}));
    assert_eq!(d.workspace(), name);
    d.ok("ui.set", json!({"workspace": "Editing"}));
    d.ok("ui.set", json!({"workspace": current.id}));
    assert_eq!(d.workspace(), name);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

/// A workspace named Restore stays selectable by its menu command: the panel menu's Restore Workspace has an id of
/// its own.
#[test]
fn a_workspace_named_restore_is_selected_by_its_command() {
    let data = data_dir("restore-name");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name": "Restore"}));
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.menu("window.workspace.restore", json!({}));
    assert_eq!(d.workspace(), "Restore");
    d.menu("window.restoreWorkspace", json!({}));
    assert_eq!(d.workspace(), "Restore", "Restore Workspace reapplies the current one");
    let _ = std::fs::remove_dir_all(&data);
}

/// A rename the file cannot take is undone: the set and the workspace in use keep the old name, so no later save
/// writes it, and the rename can be tried again by the old name.
#[test]
fn a_rename_that_cannot_be_saved_changes_nothing() {
    let data = data_dir("rename-fails");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name": "Mine"}));
    // a folder where the save writes its temporary file
    std::fs::create_dir_all(data.join("workspaces.json.tmp")).unwrap();
    d.menu_err("window.workspace.rename", json!({"from": "Mine", "to": "Ours"}));
    assert_eq!(d.workspace(), "Mine");
    assert!(d.workspaces_menu().iter().any(|(name, _)| name == "Mine"));
    assert!(!d.workspaces_menu().iter().any(|(name, _)| name == "Ours"));
    std::fs::remove_dir_all(data.join("workspaces.json.tmp")).unwrap();
    d.menu("window.workspace.rename", json!({"from": "Mine", "to": "Ours"}));
    assert_eq!(d.workspace(), "Ours");
    let _ = std::fs::remove_dir_all(&data);
}

/// A named Save as New never replaces a workspace: not one of another case the set's save would replace
/// (`édit suite` over `Édit Suite`), nor one whose menu command a new name would share (`CutRoom` beside `Cut Room`).
#[test]
fn save_as_new_refuses_names_that_would_replace_or_share_a_command() {
    let data = data_dir("save-as-names");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name": "Édit Suite"}));
    d.menu("window.workspace.saveAs", json!({"name": "Cut Room"}));
    d.menu_err("window.workspace.saveAs", json!({"name": "édit suite"}));
    d.menu_err("window.workspace.saveAs", json!({"name": "CutRoom"}));
    d.menu_err("window.workspace.saveAs", json!({"name": "CaptionsandGraphics"}));
    let saved: Vec<String> = saved_file(&data)["saved"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(saved, ["Édit Suite", "Cut Room"]);
    d.menu("window.workspace.saveAs", json!({"name": "Logging Bay"}));
    let _ = std::fs::remove_dir_all(&data);
}

/// New Workspace's OK replaces only a workspace its dialog said it replaces: one a script saved under the name after
/// the dialog opened is asked about again.
#[test]
fn new_workspace_does_not_replace_a_workspace_saved_after_it_opened() {
    let data = data_dir("new-dialog-stale");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({}));
    d.frames(2);
    assert!(d.has("workspaces.save.name"));
    d.ok("ui.panel.close", json!({"panel": "Metadata"}));
    d.menu("window.workspace.saveAs", json!({"name": "Review Desk"}));
    let before = saved_file(&data)["saved"].clone();
    d.ok("ui.panel.show", json!({"panel": "Metadata"}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": "Review Desk"}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(saved_file(&data)["saved"], before, "the layout saved meanwhile stays");
    assert!(d.has("workspaces.save.name"), "New Workspace asks again");
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_ne!(saved_file(&data)["saved"], before, "OK in the dialog that knows of it replaces it");
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn workspace_dialog_accepts_a_saved_id_after_rename() {
    let data = data_dir("edit-by-id");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name":"Cutting"}));
    d.menu("window.workspace.rename", json!({"from":"Cutting","to":"Fine Cut"}));
    d.menu("window.workspace.edit", json!({}));
    d.frames(3);
    let set = |value: &str| json!({"dialog":"top","field":"name","value":value});
    d.ok("ui.dialog.set", set("cutting"));
    d.frames(3);
    assert_eq!(d.find_element("workspaces.edit.name").unwrap()["value"], "Fine Cut");
    for id in ["workspaces.edit.rename", "workspaces.edit.delete"] {
        assert_eq!(d.find_element(id).unwrap()["enabled"], true);
    }
    assert_eq!(d.call("ui.dialog.set", set("not a workspace"))["ok"], false);
    d.ok("ui.dialog.set", set("Fine Cut"));
    d.frames(2);
    assert_eq!(d.find_element("workspaces.edit.delete").unwrap()["enabled"], true);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn workspace_dialog_targets_ids_when_translated_titles_collide() {
    let data = data_dir("translated-collision");
    let mut d = Driver::launch(&data);
    d.ok("ui.panel.close", json!({"panel":"Metadata"}));
    d.menu("window.workspace.saveChanges", json!({}));
    // This name is free in English but also the title of Editing in Mongolian.
    d.menu("window.workspace.saveAs", json!({"name":"Эвлүүлэг"}));
    d.menu("app.language.mongolian", json!({}));
    d.frames(3);
    d.menu("window.workspace.edit", json!({}));
    d.frames(3);
    let dialogs = d.ok("ui.inspect", json!({}));
    let entries = dialogs["dialogs"].as_array().unwrap().last().unwrap()["fields"]["entries"].as_array().unwrap();
    let index = |id: &str| entries.iter().position(|e| e["id"] == id && e["name"] == "Эвлүүлэг").unwrap();
    let built_in = index("editing");
    let saved = index("эвлүүлэг");
    let select = |d: &mut Driver, id: &str| {
        d.ok("ui.dialog.set", json!({"dialog":"top","field":"name","value":id}));
        d.frames(3);
    };
    let can_rename = |d: &mut Driver| d.find_element("workspaces.edit.rename").unwrap()["enabled"] == true;
    select(&mut d, "editing");
    assert!(!can_rename(&mut d), "a built-in cannot be renamed");
    select(&mut d, "эвлүүлэг");
    assert!(can_rename(&mut d));
    select(&mut d, "Editing");
    assert!(!can_rename(&mut d));
    select(&mut d, "Эвлүүлэг");
    assert!(can_rename(&mut d), "canonical names take precedence over translated titles");
    d.click(&format!("workspaces.edit.row.{built_in}"));
    assert!(!can_rename(&mut d));
    d.click(&format!("workspaces.edit.row.{saved}"));
    assert!(can_rename(&mut d));
    // Both rows have the same title in Mongolian. Keep the clicked ID across reordering.
    d.menu("app.language.english", json!({}));
    d.frames(3);
    assert!(can_rename(&mut d));
    d.menu("app.language.mongolian", json!({}));
    d.frames(3);
    assert!(can_rename(&mut d));

    // The shared action button must restore only the selected built-in.
    select(&mut d, "editing");
    assert!(d.app().workspaces.overrides.contains_key("editing"));
    d.click("workspaces.edit.delete");
    assert!(!d.app().workspaces.overrides.contains_key("editing"), "Restore Original must remove the Editing override");
    let file = saved_file(&data);
    let saved = file["saved"].as_array().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["name"], "Эвлүүлэг");
    select(&mut d, "эвлүүлэг");
    d.click("workspaces.edit.delete");
    assert_eq!(saved_file(&data)["saved"], json!([]));
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

fn save_overlapping_workspaces(data: &Path) {
    use filmcraft_ui_egui::dock::{SavedWorkspace, WorkspacePrefs, workspace};

    let key = "captions-and-graphics";
    let own = SavedWorkspace::new(key, &workspace("Editing")).unwrap();
    let changed = SavedWorkspace::new("Captions and Graphics", &workspace("Color")).unwrap();
    let prefs = WorkspacePrefs { saved: vec![own, changed], current: "Editing".into(), ..WorkspacePrefs::default() };
    prefs.save(&data.join("workspaces.json")).unwrap();
}

#[test]
fn legacy_workspace_commands_keep_builtin_ids_and_allow_explicit_saved_ids() {
    let data = data_dir("legacy-workspace-id");
    save_overlapping_workspaces(&data);
    let mut d = Driver::launch(&data);
    let key = "captions-and-graphics";
    let saved_id = d.app().workspaces.saved.iter().find(|w| w.name == key).unwrap().id.clone();
    assert_eq!(d.menu("window.workspace.delete", json!({"name":key}))["restored"], "Captions and Graphics");
    assert!(!d.app().workspaces.overrides.contains_key(key));
    d.menu_err("window.workspace.delete", json!({"name":key}));
    assert!(d.menu_err("window.workspace.rename", json!({"from":key,"to":"Mine"})).contains("built-in"));
    assert_eq!(saved_file(&data)["saved"][0]["name"], key);

    d.menu_err("window.workspace.rename", json!({"id":key,"from":saved_id,"to":"Mine"}));
    d.menu_err("window.workspace.delete", json!({"id":key,"name":saved_id}));
    assert_eq!(d.menu("window.workspace.rename", json!({"id":saved_id,"to":"Mine"}))["renamed"], key);
    d.menu_err("window.workspace.delete", json!({"id":"Mine"}));
    assert_eq!(d.menu("window.workspace.delete", json!({"id":saved_id}))["deleted"], "Mine");
    assert_eq!(saved_file(&data)["saved"], json!([]));
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn ambiguous_saved_workspace_commands_require_an_exact_id() {
    let data = data_dir("ambiguous-saved-id");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name":"First Desk"}));
    let id = d.app().workspaces.current.clone();
    d.menu("window.workspace.saveAs", json!({"name":id}));
    let before = saved_file(&data);
    assert!(d.menu_err("window.workspace.delete", json!({"name":id})).contains("ambiguous"));
    assert!(d.menu_err("window.workspace.rename", json!({"from":id,"to":"New"})).contains("ambiguous"));
    d.menu_err("window.workspace.delete", json!({"id":null,"name":"First Desk"}));
    assert_eq!(saved_file(&data), before);
    assert_eq!(d.menu("window.workspace.delete", json!({"id":id}))["deleted"], "First Desk");
    assert_eq!(saved_file(&data)["saved"][0]["name"], id);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn legacy_workspace_switch_targets_the_builtin_before_reset_and_save() {
    let data = data_dir("legacy-switch-id");
    save_overlapping_workspaces(&data);
    let mut d = Driver::launch(&data);
    let key = "captions-and-graphics";
    let saved_id = d.app().workspaces.saved[0].id.clone();
    d.menu("window.workspace.captions-and-graphics", json!({}));
    d.ok("ui.panel.close", json!({"panel":"Info"}));
    assert_eq!(d.menu("window.workspace.saveChanges", json!({}))["saved"], key);
    let saved = |data: &Path| saved_file(data)["saved"].as_array().unwrap().iter().find(|row| row["name"] == key).unwrap().clone();
    let before = saved(&data);
    d.ok("ui.set", json!({"workspace":key}));
    assert_eq!(d.workspace(), "Captions and Graphics");
    assert_eq!(d.menu("window.workspace.reset", json!({}))["workspace"], "Captions and Graphics");
    assert_eq!(d.menu("window.workspace.saveChanges", json!({}))["saved"], "Captions and Graphics");
    assert_eq!(saved(&data), before);
    d.ok("ui.set", json!({"workspaceId":saved_id}));
    assert_eq!(d.workspace(), key);
    assert!(!d.shows(PanelKind::Info), "the saved workspace keeps its edits");
    assert_eq!(d.call("ui.set", json!({"workspaceId":"Captions and Graphics"}))["ok"], false);
    assert_eq!(d.call("ui.set", json!({"workspace":key,"workspaceId":saved_id}))["ok"], false);
    assert_eq!(d.workspace(), key);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn refreshing_workspace_rows_cancels_the_inline_rename() {
    let data = data_dir("cancel-workspace-draft");
    let mut d = Driver::launch(&data);
    for name in ["AAA Desk", "AAB Desk", "AAC Desk"] {
        d.menu("window.workspace.saveAs", json!({"name":name}));
    }
    d.menu("window.workspace.edit", json!({}));
    d.frames(3);
    let draft = |d: &mut Driver| {
        d.ok("ui.dialog.set", json!({"dialog":"top","field":"name","value":"AAB Desk"}));
        d.frames(3);
        d.click("workspaces.edit.rename");
        d.frames(3);
        d.ok("ui.type", json!({"text":"DraftChange"}));
        d.frames(2);
    };
    draft(&mut d);
    d.menu("window.workspace.delete", json!({"name":"AAA Desk"}));
    d.frames(3);
    d.ok("ui.key", json!({"key":"Enter"}));
    d.frames(3);
    let names = |d: &mut Driver| d.app().workspaces.saved.iter().map(|w| w.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&mut d), ["AAB Desk", "AAC Desk"]);
    // A fresh edit must still commit normally.
    draft(&mut d);
    d.ok("ui.key", json!({"key":"Enter"}));
    d.frames(3);
    assert_eq!(names(&mut d), ["DraftChange", "AAC Desk"]);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn workspace_dialog_tracks_external_changes_and_drops_deleted_selections() {
    let data = data_dir("workspace-dialog-refresh");
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.saveAs", json!({"name":"ReviewBefore"}));
    d.menu("window.workspace.edit", json!({}));
    d.frames(3);
    let select = |field: &str, value: &str| json!({"dialog":"top","field":field,"value":value});
    d.menu("window.workspace.rename", json!({"from":"ReviewBefore","to":"ReviewAfter"}));
    d.frames(3);
    let state = d.ok("ui.inspect", json!({}));
    let entries = state["dialogs"].as_array().unwrap().last().unwrap()["fields"]["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["name"] == "ReviewAfter"));
    assert_eq!(d.call("ui.dialog.set", select("name", "ReviewBefore"))["ok"], false);
    d.ok("ui.dialog.set", select("name", "ReviewAfter"));
    let id = d.app().workspaces.current.clone();
    d.menu("window.workspace.delete", json!({"name":"ReviewAfter"}));
    assert_eq!(d.call("ui.dialog.set", select("id", &id))["ok"], false);
    d.menu("window.workspace.saveAs", json!({"name":"ReviewBefore"}));
    d.frames(3);
    assert_eq!(d.find_element("workspaces.edit.rename").unwrap()["enabled"], false, "a reused ID must not inherit selection");
    d.ok("ui.dialog.set", select("name", "ReviewBefore"));
    d.menu("app.language.mongolian", json!({}));
    d.frames(3);
    assert_eq!(d.find_element("workspaces.edit.name").unwrap()["value"], "ReviewBefore");
    assert_eq!(d.find_element("workspaces.edit.rename").unwrap()["enabled"], true);
    d.ok("ui.dialog.set", select("name", "Эвлүүлэг"));
    d.frames(3);
    assert_eq!(d.find_element("workspaces.edit.name").unwrap()["value"], "Эвлүүлэг");
    d.menu("app.language.english", json!({}));
    d.frames(3);
    assert_eq!(d.find_element("workspaces.edit.name").unwrap()["value"], "Editing");
    assert_eq!(d.find_element("workspaces.edit.rename").unwrap()["enabled"], false);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn workspace_dialog_distinguishes_a_saved_name_from_a_builtin_id() {
    let data = data_dir("name-like-id");
    save_overlapping_workspaces(&data);
    let key = "captions-and-graphics";
    let mut d = Driver::launch(&data);
    d.menu("window.workspace.edit", json!({}));
    d.frames(3);
    let saved_id = d.app().workspaces.saved.iter().find(|w| w.name == key).unwrap().id.clone();
    assert_ne!(saved_id, key);
    let set = |field: &str, value: &str| json!({"dialog":"top","field":field,"value":value});
    let select = |d: &mut Driver, field: &str, value: &str, name: &str, can_rename: bool| {
        d.ok("ui.dialog.set", set(field, value));
        d.frames(3);
        assert_eq!(d.find_element("workspaces.edit.name").unwrap()["value"], name);
        assert_eq!(d.find_element("workspaces.edit.rename").unwrap()["enabled"], can_rename);
    };
    select(&mut d, "name", key, key, true);
    select(&mut d, "id", key, "Captions and Graphics", false);
    select(&mut d, "id", &saved_id, key, true);
    assert_eq!(d.call("ui.dialog.set", set("id", "Captions and Graphics"))["ok"], false, "ID lookup must be exact");
    assert!(d.app().workspaces.overrides.contains_key(key));
    d.click("workspaces.edit.delete");
    assert!(d.app().workspaces.saved.is_empty());
    assert!(d.app().workspaces.overrides.contains_key(key), "deleting the saved row must preserve the built-in override");
    assert_eq!(d.call("ui.dialog.set", set("id", &saved_id))["ok"], false, "the deleted ID must no longer resolve");
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}
