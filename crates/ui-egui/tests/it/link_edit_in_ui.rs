//! Edit in EffectCraft from the UI: the timeline clip menu, the key, saving first, and the message
//! for a failure. The header has no button for it (it did nothing the user could see when a call
//! was refused).
//!
//! The engine's `link.editIn` row runs a recording stand-in for the Craft Link crate, which this
//! crate does not depend on. The tests check what the command saw: the selection when it ran.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_engine::link_commands::{Runners, set_runners};
use filmcraft_engine::project::ClipId;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::framework::{self, HostServices};
use serde_json::{Value, json};

use crate::support::{Drive, demo_session, driver, start};

/// The selection at each run of the stand-in.
static RUNS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());

/// The stand-in records into one list, so the tests take turns.
static TURN: Mutex<()> = Mutex::new(());

fn recording_edit_in(s: &mut Session, _params: &Value) -> filmcraft_engine::Result<Value> {
    let mut selection: Vec<u64> = s.state.selection.iter().map(|c| c.0).collect();
    selection.sort_unstable();
    RUNS.lock().unwrap_or_else(PoisonError::into_inner).push(selection);
    Ok(json!({"ran": true}))
}

fn unused(_: &mut Session, _: &Value) -> filmcraft_engine::Result<Value> {
    Ok(Value::Null)
}

fn runs() -> Vec<Vec<u64>> {
    RUNS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

driver! { Driver { files: Arc<ScriptedFiles>, _turn: MutexGuard<'static, ()> } }

impl Driver {
    /// The demo project, with a file name when `saved`. Save As panels stay open until answered.
    fn new(saved: bool) -> Self {
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = set_runners(Runners { edit_in: recording_edit_in, focus: unused, unlink: unused, refresh: unused });
        let mut session = demo_session();
        session.path = saved.then(|| "/tmp/link-edit-in-ui.fcproj".to_string());
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let harness = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files, _turn: turn })
    }

    fn select(&mut self, clips: &[ClipId]) {
        let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
        self.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": ids}}));
    }

    /// The first two clips of V1.
    fn two_video_clips(&mut self) -> (ClipId, ClipId) {
        let seq = self.app().session.active_sequence().unwrap().clone();
        let v = &seq.video_tracks[0].items;
        (v[0].id, v[1].id)
    }

    /// Answer the Save As panel the app asked for, then run frames until its continuation is done.
    fn answer_save(&mut self, saved_to: Option<&std::path::Path>) {
        // The app hands a queued pick to the host at the start of the next frame.
        self.frames(2);
        let request = self.files.requests().last().cloned().expect("a save panel was asked for");
        let answer = match saved_to {
            Some(dir) => Picked::Saved { path: dir.join(request.file_name.unwrap()), file_type: None },
            None => Picked::Cancelled,
        };
        assert!(self.files.answer(answer).is_some());
        for _ in 0..10 {
            self.frames(1);
            if self.files.open() == 0 && !self.app().pending_pick() {
                return;
            }
        }
        panic!("the save continuation did not finish");
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fc-edit-in-save-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn header_has_no_edit_in_button() {
    let mut d = Driver::new(true);
    let found = d.ok("ui.elements", json!({"prefix": "header."}));
    assert!(found.as_array().unwrap().iter().any(|e| e["id"] == "header.quickExport"), "the header is laid out: {found}");
    assert!(!found.as_array().unwrap().iter().any(|e| e["id"] == "header.linkEditIn"), "no header button: {found}");
}

#[test]
fn clip_menu_runs_edit_in_for_the_right_clicked_clip() {
    let mut d = Driver::new(true);
    let (first, second) = d.two_video_clips();
    d.select(&[first]);
    let before = runs().len();
    // the right-click lands on a clip that is not selected: it becomes the selection first
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", second.0), "button": "right"}));
    d.frames(3);
    let menu = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu."}));
    assert!(menu.as_array().unwrap().iter().any(|e| e["id"] == "timeline.clipMenu.link.editIn"), "entry in the clip menu: {menu}");
    d.ok("ui.click", json!({"id": "timeline.clipMenu.link.editIn"}));
    d.frames(3);
    let all = runs();
    assert_eq!(all.len(), before + 1, "link.editIn ran once");
    let seen = all.last().unwrap();
    assert!(seen.contains(&second.0), "the clicked clip was selected when it ran: {seen:?}");
    assert!(!seen.contains(&first.0), "the old selection was replaced: {seen:?}");
}

#[test]
fn the_edit_menu_entry_carries_the_default_key() {
    let mut d = Driver::new(true);
    let menu = d.ok("ui.menu.list", json!({}));
    let entry = menu.as_array().unwrap().iter().find(|e| e["id"] == "link.editIn").unwrap_or_else(|| panic!("no Clip menu entry: {menu}"));
    assert_eq!(entry["shortcut"], json!("Cmd+Alt+Shift+E"));
    assert_eq!(entry["path"], json!(["Clip"]));
}

#[test]
fn the_key_runs_edit_in_and_follows_a_rebinding() {
    let mut d = Driver::new(true);
    let (first, _) = d.two_video_clips();
    d.select(&[first]);
    let before = runs().len();
    d.ok("ui.key", json!({"key": "Cmd+Alt+Shift+E"}));
    d.frames(3);
    assert_eq!(runs().len(), before + 1, "the default key runs link.editIn");
    // rebind through the same command the shortcut editor uses
    d.ok("engine.execute", json!({"command": "shortcuts.set", "params": {"command": "link.editIn", "keys": "Cmd+Shift+F9"}}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Cmd+Alt+Shift+E"}));
    d.frames(3);
    assert_eq!(runs().len(), before + 1, "the old key does nothing");
    d.ok("ui.key", json!({"key": "Cmd+Shift+F9"}));
    d.frames(3);
    assert_eq!(runs().len(), before + 2, "the new key runs it");
    let listed = d.ok("engine.execute", json!({"command": "shortcuts.list", "params": {"query": "Edit in EffectCraft"}}));
    assert!(listed.to_string().contains("link.editIn"), "the shortcut editor lists it: {listed}");
}

/// A call the command refuses (the menu, a script) says why on the status line.
fn invoke_refused(d: &mut Driver) -> String {
    let ctx = d.harness.ctx.clone();
    filmcraft_ui_egui::menus::invoke_command(d.app(), &ctx, "link.editIn", json!({})).expect_err("refused")
}

#[test]
fn a_refused_call_shows_a_status_line() {
    let mut d = Driver::new(true);
    d.select(&[]);
    let before = runs().len();
    let why = invoke_refused(&mut d);
    assert_eq!(runs().len(), before, "nothing ran with no clip selected");
    assert!(why.contains("select a video clip"), "error: {why:?}");
    assert!(d.app().ui.status.contains("select a video clip"), "status: {:?}", d.app().ui.status);
}

#[test]
fn an_unsaved_project_saves_first_and_then_edits_in_the_selection_it_started_with() {
    let mut d = Driver::new(false);
    let (first, second) = d.two_video_clips();
    d.select(&[first]);
    let started: Vec<u64> = d.app().session.state.selection.iter().map(|c| c.0).collect();
    let before = runs().len();
    d.ok("ui.menu.invoke", json!({"command": "link.editIn"}));
    // The panel is open. The command has not run and has not been called cancelled.
    d.frames(2);
    assert_eq!(d.files.open(), 1, "Save As is asked for");
    assert_eq!(runs().len(), before);
    assert!(d.app().session.path.is_none());
    // The user clicks another clip while the panel is open, then picks a folder.
    d.select(&[second]);
    let dir = tmp("then-edit");
    d.answer_save(Some(&dir));
    assert!(d.app().session.path.is_some(), "the project was saved");
    assert_eq!(runs().len(), before + 1, "link.editIn ran once, after the save");
    let mut started = started;
    started.sort_unstable();
    assert_eq!(runs().last().unwrap(), &started, "on the clips that were selected when it started");
    assert_ne!(started, vec![second.0], "not the clip clicked while the panel was open");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cancelling_save_as_cancels_edit_in_quietly() {
    let mut d = Driver::new(false);
    let (first, _) = d.two_video_clips();
    d.select(&[first]);
    let before = runs().len();
    d.ok("ui.menu.invoke", json!({"command": "link.editIn"}));
    d.answer_save(None);
    assert_eq!(runs().len(), before, "nothing ran");
    assert!(d.app().session.path.is_none(), "still unsaved");
    assert_eq!(d.app().ui.status, "Edit in EffectCraft cancelled");
}

#[test]
fn an_unsaved_project_with_nothing_selected_does_not_ask_where_to_save() {
    let mut d = Driver::new(false);
    d.select(&[]);
    invoke_refused(&mut d);
    d.frames(3);
    assert_eq!(d.files.open(), 0, "no panel for a call the command would refuse");
    assert!(d.app().ui.status.contains("select a video clip"), "status: {:?}", d.app().ui.status);
}
