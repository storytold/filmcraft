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

/// What the Timeline lets the user set comes back as it was set: a pane dragged shut (the line between video and
/// audio at an end) and headers wider than most.
#[test]
fn a_timeline_pane_dragged_shut_and_wide_headers_come_back() {
    let data = data_dir("timeline-ends");
    for (split, header) in [(1.0, 900.0), (0.0, 260.0)] {
        let mut d = Driver::launch(&data);
        d.frames(2);
        {
            let tv = &mut d.app().ui.timeline;
            (tv.split, tv.header_w) = (split, header);
        }
        d.frames(3);
        let kept = (d.app().ui.timeline.split, d.app().ui.timeline.header_w);
        assert_eq!(kept, (split, header), "premise: the Timeline itself takes this set-up");
        eframe::App::on_exit(d.app());
        drop(d);
        let mut d = Driver::launch(&data);
        d.frames(3);
        assert_eq!((d.app().ui.timeline.split, d.app().ui.timeline.header_w), (split, header));
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// Headers kept from a wide window leave the clips room in a narrow one, and are as wide as before back in the wide one.
#[test]
fn wide_headers_leave_the_lanes_room_in_a_narrow_window() {
    let data = data_dir("timeline-narrow");
    std::fs::write(data.join("timeline.json"), r#"{"headerWidth": 1200.0}"#).unwrap();
    let open = |width: f32| {
        let mut session = demo_session();
        session.prefs_path = Some(data.join("preferences.json"));
        let mut d = Driver::open(session, builder().with_size(egui::vec2(width, 800.0)));
        d.frames(4);
        d
    };
    let mut d = open(1000.0);
    let [panel_x, _, panel_w, _] = d.element("panel.Timeline").unwrap();
    let [lanes_x, _, lanes_w, _] = d.element("timeline.tracks").unwrap();
    assert!(lanes_w > 0.0 && lanes_x + lanes_w <= panel_x + panel_w, "lanes {lanes_x}+{lanes_w} in panel {panel_x}+{panel_w}");
    eframe::App::on_exit(d.app());
    drop(d);
    let mut d = open(2400.0);
    let [panel_x, _, panel_w, _] = d.element("panel.Timeline").unwrap();
    let [lanes_x, _, lanes_w, _] = d.element("timeline.tracks").unwrap();
    assert_eq!(d.app().ui.timeline.header_w, 1200.0, "the narrow window did not overwrite it");
    assert!(panel_w > 1200.0 && lanes_w > 0.0, "premise: room for the headers as set: {panel_w}");
    assert!(lanes_x - panel_x >= 1199.0, "as wide as it was set: lanes at {lanes_x}, panel at {panel_x}");
    let _ = std::fs::remove_dir_all(&data);
}

/// A set-up that changes in every frame (the wheel over the headers, a held key) is not written to its file in every
/// frame: the first change is written at once, the ones right after it wait, and the last one is written in the end.
#[test]
fn a_timeline_setup_that_keeps_changing_is_not_written_in_every_frame() {
    let data = data_dir("timeline-wheel");
    let mut session = demo_session();
    session.prefs_path = Some(data.join("preferences.json"));
    let mut d = Driver::open(session, builder().with_step_dt(1.0 / 60.0));
    d.frames(2);
    let written = |data: &Path| serde_json::from_slice::<Value>(&std::fs::read(data.join("timeline.json")).unwrap()).unwrap()["split"].as_f64().unwrap();
    d.app().ui.timeline.split = 0.25;
    d.frames(1);
    assert!((written(&data) - 0.25).abs() < 1e-6, "the first change is written at once");
    const FRAMES: usize = 12;
    let mut writes = std::collections::BTreeSet::new();
    for step in 1..=FRAMES {
        d.app().ui.timeline.split = 0.25 + step as f32 * 0.01;
        d.frames(1);
        writes.insert((written(&data) * 1000.0).round() as i64);
    }
    assert!(writes.len() < FRAMES / 2, "{} frames of changes wrote the file {} times", FRAMES, writes.len());
    let last = f64::from(d.app().ui.timeline.split);
    d.wait_until("the last change to be written once the changes stop", |_| (written(&data) - last).abs() < 1e-6);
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
    let own = SavedWorkspace::new(name, &workspace("Editing")).unwrap();
    let prefs = WorkspacePrefs { saved: vec![own.clone()], current: name.into(), last: Some(own), ..WorkspacePrefs::default() };
    let set = prefs.into_set(&builtin_set());
    let current = set.current().expect("a current workspace");
    assert_eq!(current.name, name, "the user's workspace, not Captions and Graphics");
    assert!(set.edited.contains_key(&current.id) && set.edited.len() == 1, "the remembered layout is the user's workspace's");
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

/// A click on the headers' edge leaves the set width alone, and Escape during a drag of it puts back the width set before
/// it, also where a narrow panel draws the headers narrower than that; a drag that is let go sets the width it reached.
#[test]
fn escape_during_a_header_drag_keeps_the_set_header_width() {
    let data = data_dir("timeline-escape");
    std::fs::write(data.join("timeline.json"), r#"{"headerWidth": 1200.0}"#).unwrap();
    let mut session = demo_session();
    session.prefs_path = Some(data.join("preferences.json"));
    // tall, so that the video pane has room above its top track: the grip is free of the rows there
    let mut d = Driver::open(session, builder().with_size(egui::vec2(1000.0, 1600.0)));
    d.frames(4);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    let escape = |pressed| egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
    for cancel in [true, false] {
        let [lanes_x, _, _, _] = d.element("timeline.tracks").unwrap();
        let [_, top, _, _] = d.element("timeline.tracks").unwrap();
        let [_, first, _, _] = d.element("timeline.track.V2").unwrap();
        assert!(first - top > 20.0, "premise: empty room above V2: {top}..{first}");
        let from = egui::pos2(lanes_x - 4.0, (top + first) / 2.0);
        let send = |d: &mut Driver, event| {
            d.harness.input_mut().events.push(event);
            d.harness.step();
        };
        send(&mut d, egui::Event::PointerMoved(from));
        send(&mut d, button(from, true));
        send(&mut d, button(from, false));
        d.frames(30);
        assert_eq!(d.app().ui.timeline.header_w, 1200.0, "clicked");
        send(&mut d, button(from, true));
        for step in 1..=6 {
            send(&mut d, egui::Event::PointerMoved(from - egui::vec2(step as f32 * 10.0, 0.0)));
        }
        let to = from - egui::vec2(60.0, 0.0);
        let dragged = d.app().ui.timeline.header_w;
        assert!(dragged < 500.0, "premise: the drag narrows the headers: {dragged}");
        if cancel {
            send(&mut d, escape(true));
            send(&mut d, escape(false));
        }
        send(&mut d, button(to, false));
        d.frames(3);
        let kept = d.app().ui.timeline.header_w;
        if cancel {
            assert_eq!(kept, 1200.0, "cancelled");
        } else {
            assert_eq!(kept, dragged, "let go");
        }
    }
    // the next drag, back to where the last one began, sets the width it reached: nothing is kept from that one
    let [lanes_x, top, _, _] = d.element("timeline.tracks").unwrap();
    let [_, first, _, _] = d.element("timeline.track.V2").unwrap();
    let from = egui::pos2(lanes_x - 4.0, (top + first) / 2.0);
    let mut send = |event| {
        d.harness.input_mut().events.push(event);
        d.harness.step();
    };
    send(egui::Event::PointerMoved(from));
    send(button(from, true));
    for step in 1..=6 {
        send(egui::Event::PointerMoved(from + egui::vec2(step as f32 * 10.0, 0.0)));
    }
    send(button(from + egui::vec2(60.0, 0.0), false));
    d.frames(3);
    let back = d.app().ui.timeline.header_w;
    assert!((400.0..500.0).contains(&back), "dragged back: {back}");
    // a cancelled drag keeps nothing either: in a wider window, where the headers stand as set, a drag to the width the
    // narrow one drew sets that width
    d.app().ui.timeline.header_w = 1200.0;
    d.frames(3);
    let grip = |d: &mut Driver| {
        let [lanes_x, top, _, _] = d.element("timeline.tracks").unwrap();
        let [_, first, _, _] = d.element("timeline.track.V2").unwrap();
        egui::pos2(lanes_x - 4.0, (top + first) / 2.0)
    };
    let send = |d: &mut Driver, event| {
        d.harness.input_mut().events.push(event);
        d.harness.step();
    };
    let narrow = grip(&mut d);
    send(&mut d, egui::Event::PointerMoved(narrow));
    send(&mut d, button(narrow, true));
    send(&mut d, egui::Event::PointerMoved(narrow - egui::vec2(40.0, 0.0)));
    let drawn = d.app().ui.timeline.header_w + 40.0;
    send(&mut d, escape(true));
    send(&mut d, escape(false));
    send(&mut d, button(narrow - egui::vec2(40.0, 0.0), false));
    d.harness.set_size(egui::vec2(2400.0, 1600.0));
    d.frames(4);
    let wide = grip(&mut d);
    assert_eq!(d.app().ui.timeline.header_w, 1200.0, "cancelled");
    let to = wide - egui::vec2(1200.0 - drawn, 0.0);
    send(&mut d, egui::Event::PointerMoved(wide));
    send(&mut d, button(wide, true));
    send(&mut d, egui::Event::PointerMoved(to + egui::vec2(30.0, 0.0)));
    send(&mut d, egui::Event::PointerMoved(to));
    send(&mut d, button(to, false));
    d.frames(3);
    let narrowed = d.app().ui.timeline.header_w;
    assert!((narrowed - drawn).abs() < 1.0, "narrowed in the wide window to {drawn}: {narrowed}");
    let _ = std::fs::remove_dir_all(&data);
}
