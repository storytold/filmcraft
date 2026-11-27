//! File picker continuations and save prompts under a held host file service.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, start};
use craft::host::{PickKind, Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{HostServices, install_headless_with},
};
use serde_json::{Value, json};

driver! {
    Driver { files: Arc<ScriptedFiles> };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let services = HostServices { files: files.clone(), ..HostServices::headless() };
        let harness = builder().build_eframe(move |cc| {
            install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), services);
            FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx)
        });
        start(Driver { harness, tx, files })
    }

    fn items(&mut self) -> usize {
        self.app().session.project.items.len()
    }

    fn answer(&mut self, picked: Picked) {
        assert!(self.files.answer(picked).is_some());
        self.frames(3);
    }

    fn close(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(3);
    }

    fn save(&mut self) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "save"}));
        self.frames(3);
    }

    fn prompt(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == "quit").cloned().expect("quit save prompt")
    }

    fn dirty(&mut self) {
        self.app().session.path = None;
        self.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
        assert!(self.app().session.is_dirty());
    }
}

fn wav() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tone.wav");
    let (rate, n) = (8000u32, 8000u32);
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + n * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(n * 2).to_le_bytes());
    for i in 0..n {
        b.extend_from_slice(&(((i as f32 * 0.2).sin() * 8000.0) as i16).to_le_bytes());
    }
    std::fs::write(&path, b).unwrap();
    path
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn file_commands_run_with_the_picked_path() {
    const ROWS: [&str; 7] = ["import", "export folder", "second pick", "closed settings", "open", "save as", "media"];
    for row in ROWS {
        let mut d = Driver::new();
        match row {
            "import" | "second pick" => {
                let before = d.items();
                assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
                d.frames(2);
                assert!(d.app().pending_pick());
                assert_eq!(d.files.requests()[0].kind, PickKind::OpenMany);
                if row == "second pick" {
                    let count = d.files.requests().len();
                    let result = d.call("ui.menu.invoke", json!({"id": "file.open"}));
                    assert_eq!(result["ok"], false);
                    d.frames(2);
                    assert_eq!(d.files.requests().len(), count);
                }
                for _ in 0..5 {
                    d.ok("ui.inspect", json!({}));
                }
                d.frames(10);
                assert_eq!(d.items(), before);
                d.answer(Picked::Paths(vec![wav()]));
                assert!(!d.app().pending_pick());
                assert_eq!(d.items(), before + 1);
                assert!(d.app().session.project.items.values().any(|item| item.name == "tone.wav"));
                d.frames(3);
                assert_eq!(d.items(), before + 1);
            }
            "export folder" => {
                d.ok("ui.set", json!({"mode": "export"}));
                d.frames(3);
                d.click("export.location.browse");
                assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Folder);
                d.answer(Picked::Paths(vec![PathBuf::from("/tmp/exports-a")]));
                assert_eq!(d.app().ui.export.location, "/tmp/exports-a");
                d.frames(3);
                assert_eq!(d.files.requests().len(), 1);
            }
            "closed settings" => {
                d.ok("ui.menu.invoke", json!({"id": "app.settings.mediaCache"}));
                d.frames(3);
                d.harness.get_by_role_and_label(egui::accesskit::Role::Group, "Media Cache Files").get_by_label("Browse…").click();
                d.frames(3);
                assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Folder);
                d.answer(Picked::Paths(vec![PathBuf::from("/tmp/filmcraft-cache-test")]));
                assert_eq!(d.app().ui.settings.as_ref().unwrap().values.pointer("/mediaCache/location"), Some(&json!("/tmp/filmcraft-cache-test")));
                d.harness.get_by_role_and_label(egui::accesskit::Role::Group, "Media Cache Files").get_by_label("Browse…").click();
                d.frames(3);
                let count = d.files.requests().len();
                d.harness.get_by_label("Cancel").click();
                d.frames(3);
                assert!(d.app().ui.settings.is_none());
                let before = d.app().session.prefs.to_value().pointer("/mediaCache/location").cloned();
                d.answer(Picked::Paths(vec![PathBuf::from("/tmp/elsewhere")]));
                assert_eq!(d.app().session.prefs.to_value().pointer("/mediaCache/location").cloned(), before);
                assert_eq!(d.files.requests().len(), count);
            }
            "save as" => {
                let path = fresh_dir("save-as").join("project.fcproj");
                assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.saveAs"})), json!({"dialog": "open"}));
                d.frames(2);
                let requests = d.files.requests();
                let request = requests.last().unwrap();
                assert_eq!(request.kind, PickKind::Save);
                assert_eq!(request.suggested_extension.as_deref(), Some("fcproj"));
                assert!(request.filters.iter().any(|f| f.extensions.iter().any(|e| e == "fcproj")));
                d.answer(Picked::Saved { path: path.clone(), file_type: None });
                assert!(path.is_file());
                assert_eq!(d.app().session.path.as_deref(), Some(s(&path).as_str()));
                d.frames(3);
                assert_eq!(d.files.requests().len(), 1);
            }
            "open" => {
                let path = fresh_dir("open").join("project.fcproj");
                d.ok("engine.execute", json!({"command": "file.saveAs", "params": {"path": s(&path)}}));
                d.ok("engine.execute", json!({"command": "file.newProject", "params": {"force": true}}));
                assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.open"})), json!({"dialog": "open"}));
                d.frames(2);
                assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Open);
                d.answer(Picked::Paths(vec![path.clone()]));
                assert_eq!(d.app().session.path.as_deref(), Some(s(&path).as_str()));
                d.frames(3);
                assert_eq!(d.files.requests().len(), 1);
            }
            "media" => {
                let path = fresh_dir("media").join("picked.png");
                image::RgbaImage::from_pixel(16, 9, image::Rgba([20, 100, 200, 255])).save(&path).unwrap();
                let before = d.items();
                assert_eq!(d.ok("ui.menu.invoke", json!({"id": "graphics.newFromFile"})), json!({"dialog": "open"}));
                d.frames(2);
                assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Open);
                d.answer(Picked::Paths(vec![path]));
                assert_eq!(d.items(), before + 1);
                assert!(d.app().session.project.items.values().any(|item| item.name == "picked.png"));
                d.frames(3);
                assert_eq!(d.items(), before + 1);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn quit_save_waits_for_a_save_dialog_answered_later() {
    let path = fresh_dir("quit").join("quit.fcproj");
    let mut d = Driver::new();
    d.dirty();
    d.close();
    d.save();
    assert!(d.app().pending_pick());
    d.answer(Picked::Cancelled);
    d.prompt();
    assert!(!d.app().quit_confirmed);
    d.save();
    d.frames(3);
    assert!(!d.app().quit_confirmed);
    assert!(d.files.answer(Picked::Saved { path: path.clone(), file_type: None }).is_some());
    let mut closed = false;
    for _ in 0..10 {
        d.frames(1);
        closed |= d.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close));
    }
    assert!(d.app().quit_confirmed && !d.app().session.is_dirty());
    assert!(closed && path.is_file());
}

#[test]
fn a_late_save_answer_finishes_the_newest_prompt_and_only_for_its_project() {
    for case in ["quit", "failure", "other project"] {
        let dir = fresh_dir(case);
        let path = if case == "failure" {
            let blocker = dir.join("not-a-folder");
            std::fs::write(&blocker, b"").unwrap();
            blocker.join("late.fcproj")
        } else {
            dir.join("late.fcproj")
        };
        let mut d = Driver::new();
        d.dirty();
        d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
        d.frames(2);
        d.save();
        assert_eq!(d.files.requests().len(), 1);
        if case == "other project" {
            d.ok("engine.execute", json!({"command": "file.newProject", "params": {"force": true}}));
        } else {
            d.close();
        }
        // The one pick ever asked is still the one open, so the newest open pick is the late one.
        assert_eq!((d.files.requests().len(), d.files.open()), (1, 1));
        assert!(d.files.answer(Picked::Saved { path: path.clone(), file_type: None }).is_some());
        d.frames(5);
        match case {
            "quit" => assert!(path.is_file() && d.app().quit_confirmed),
            "failure" => {
                let prompt = d.prompt();
                assert!(prompt["fields"]["reason"].is_string(), "the reopened Quit prompt says why the save failed");
                assert!(!d.app().quit_confirmed);
            }
            "other project" => assert!(!path.exists()),
            _ => unreachable!(),
        }
    }
}

#[test]
fn quit_save_keeps_the_prompt_when_no_dialog_can_open() {
    let mut d = Driver::new();
    d.dirty();
    d.ok("ui.menu.invoke", json!({"id": "file.open"}));
    d.frames(2);
    let count = d.files.requests().len();
    d.close();
    let prompt = d.prompt();
    assert!(prompt["fields"]["saveBlocked"].is_string());
    let result = d.call("ui.dialog.confirm", json!({"dialog": "top", "choice": "save"}));
    assert_eq!(result["ok"], false);
    d.frames(3);
    d.prompt();
    assert_eq!(d.files.requests().len(), count);
    assert!(!d.app().quit_confirmed);
}
