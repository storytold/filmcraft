use std::path::PathBuf;
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, driver, start};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_time::{FrameRate, Tick};
use filmcraft_ui_egui::{
    FilmcraftApp,
    dock::PanelKind,
    framework::{self, HostServices},
};
use serde_json::json;

driver! { Driver { files: Arc<ScriptedFiles> } }

impl Driver {
    fn new() -> Self {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name":"Program clip","width":128,"height":72,"fps":24})).unwrap();
        let item = filmcraft_engine::demo::add_generator(
            Arc::make_mut(&mut s.project),
            &s.media,
            filmcraft_media::generators::GeneratorSource::new(
                filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::Aurora),
                128,
                72,
                FrameRate::FPS_24,
                Tick::from_seconds_f64(5.0),
            ),
            "Source clip",
            filmcraft_project::Label::Iris,
            None,
        );
        s.execute("source.open", json!({"item":item.0})).unwrap();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let harness = builder().build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Self { harness, tx, files })
    }

    fn label_of(&mut self, id: &str) -> String {
        self.find_element(id).unwrap_or_else(|| panic!("missing {id}"))["label"].as_str().unwrap().to_owned()
    }

    fn folder(&mut self, path: Option<PathBuf>) {
        self.click("exportFrame.path.browse");
        if self.files.requests().last().is_none() {
            let els: Vec<String> = self.elements("exportFrame.path").iter().map(|e| e.to_string()).collect();
            eprintln!(
                "DIAG focused_source_command_captures_the_frame_and_save_cancel_keeps_the_dialog: no request after browse click; elements {els:?}; pending {}",
                self.app().pending_pick()
            );
        }
        assert!(self.files.requests().last().is_some(), "folder requested");
        let answer = path.map_or(Picked::Cancelled, |p| Picked::Paths(vec![p]));
        assert!(self.files.answer(answer).is_some());
        for _ in 0..10 {
            self.frames(1);
            if self.files.open() == 0 && !self.app().pending_pick() {
                return;
            }
        }
        panic!("folder continuation did not finish");
    }
}

#[test]
fn program_export_ignores_source_focus_and_imports_the_saved_still() {
    let mut d = Driver::new();
    d.app().ui.focused = PanelKind::Source;
    let folder = std::env::temp_dir().join(format!("fc-program-frame-ui-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("Program clip.bmp");
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
    d.frames(2);
    let before = d.app().session.project.items.len();
    d.click("exportFrame.format");
    {
        let ids: Vec<String> = d.elements("exportFrame.").iter().map(|e| format!("{}:{}", e["id"], e["role"])).collect();
        eprintln!("DIAG program_export_ignores_source_focus_and_imports_the_saved_still: after format click {ids:?}");
    }
    d.click("exportFrame.format.bmp");
    d.folder(Some(folder.clone()));
    d.click("exportFrame.import");
    d.click("exportFrame.ok");
    assert!(path.exists(), "{}", d.app().ui.status);
    assert_eq!(d.app().session.project.items.len(), before + 1);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(i32::from_le_bytes(bytes[18..22].try_into().unwrap()), 128);
    assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()).abs(), 72);
    assert!(!d.has("exportFrame.name"));
    drop(d);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(folder).unwrap();
}

#[test]
fn focused_source_command_captures_the_frame_and_save_cancel_keeps_the_dialog() {
    let mut d = Driver::new();
    d.app().ui.focused = PanelKind::Source;
    d.app().session.state.source_playhead = FrameRate::FPS_24.tick_of(12);
    let expected_path = std::env::temp_dir().join(format!("fc-source-frame-ui-{}.expected.png", std::process::id()));
    d.app().session.execute("file.exportFrame", json!({"target":"source","path":expected_path.to_string_lossy()})).unwrap();
    let expected = std::fs::read(&expected_path).unwrap();
    std::fs::remove_file(expected_path).unwrap();
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame"}));
    d.frames(2);
    d.app().session.state.source_playhead = Tick::ZERO;
    d.folder(None);
    assert!(d.has("exportFrame.name"));
    let folder = std::env::temp_dir().join(format!("fc-source-frame-ui-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("Source clip.png");
    d.folder(Some(folder.clone()));
    d.click("exportFrame.ok");
    assert!(path.exists(), "{}", d.app().ui.status);
    assert_eq!(d.app().session.state.source_playhead, Tick::ZERO);
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    drop(d);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(folder).unwrap();
}

#[test]
fn depth_dropdown_is_format_aware_and_existing_files_require_confirmation() {
    let mut d = Driver::new();
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"source"}}));
    d.frames(2);
    d.click("exportFrame.depth");
    {
        let ids: Vec<String> = d.elements("exportFrame.").iter().map(|e| format!("{}:{}", e["id"], e["role"])).collect();
        eprintln!("DIAG depth_dropdown_is_format_aware_and_existing_files_require_confirmation: after depth click {ids:?}");
    }
    d.click("exportFrame.depth.16");
    let folder = std::env::temp_dir().join(format!("fc-frame-depth-ui-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("Source clip.png");
    std::fs::write(&path, b"keep me").unwrap();
    d.folder(Some(folder.clone()));
    d.click("exportFrame.ok");
    assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    d.ok("ui.dialog.cancel", json!({"dialog":"top"}));
    d.frames(2);
    assert!(d.has("exportFrame.name"));
    assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    d.click("exportFrame.ok");
    d.ok("ui.dialog.confirm", json!({"dialog":"top", "choice":"proceed"}));
    d.frames(2);
    assert_eq!(std::fs::read(&path).unwrap()[24], 16);
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"source"}}));
    d.frames(2);
    d.click("exportFrame.format");
    d.click("exportFrame.format.jpg");
    d.click("exportFrame.depth");
    d.call("ui.click", json!({"id":"exportFrame.depth.16"}));
    d.frames(2);
    let depth = d.find_element("exportFrame.depth").expect("depth select");
    assert_eq!(depth["value"], "8 Bit", "a disabled option cannot be picked: {depth}");
    drop(d);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(folder).unwrap();
}

#[test]
fn exported_frame_timecode_matches_each_monitor_and_stays_captured() {
    for (rate, drop_frame) in [
        (FrameRate::FPS_24, false),
        (FrameRate::FPS_25, false),
        (FrameRate::FPS_23_976, false),
        (FrameRate::FPS_29_97, false),
        (FrameRate::FPS_29_97, true),
        (FrameRate::FPS_59_94, true),
    ] {
        let mut d = Driver::new();
        let seq = d.app().session.state.active_sequence.unwrap();
        let settings = &mut Arc::make_mut(&mut d.app().session.project).sequence_mut(seq).unwrap().settings;
        settings.frame_rate = rate;
        settings.drop_frame = drop_frame;
        d.app().session.set_playhead(rate.tick_of(rate.timecode_base() * 65 + 4));
        d.app().session.state.source_playhead = FrameRate::FPS_24.tick_of(67);
        d.frames(2);
        for monitor in ["source", "program"] {
            let expected = d.label_of(&format!("{monitor}.timecode"));
            d.click(&format!("{monitor}.transport.exportFrame"));
            let displayed = d.label_of("exportFrame.timecode");
            assert_eq!(displayed, expected, "{monitor}, {rate:?}, drop-frame {drop_frame}");
            if monitor == "source" {
                d.app().session.state.source_playhead = Tick::ZERO;
            } else {
                d.app().session.set_playhead(Tick::ZERO);
            }
            d.frames(2);
            assert_eq!(d.label_of("exportFrame.timecode"), displayed);
            d.click("exportFrame.cancel");
        }
    }
}

#[test]
fn a_failed_export_shows_its_error_in_the_dialog() {
    let mut d = Driver::new();
    let blocker = std::env::temp_dir().join(format!("fc-frame-blocker-{}", std::process::id()));
    std::fs::write(&blocker, b"not a folder").unwrap();
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
    d.frames(2);
    let folder = d.label_of("exportFrame.path");
    assert_eq!(folder, d.app().session.services.home_dir().unwrap_or_else(|| ".".to_owned()));
    d.folder(Some(blocker.join("sub")));
    let result = d.call("ui.dialog.confirm", json!({"dialog":"top"}));
    assert_eq!(result["ok"], false, "{result}");
    let error = result["error"].as_str().filter(|s| !s.is_empty()).expect("export refusal");
    d.frames(2);
    assert!(d.has("exportFrame.name"));
    d.ok("ui.find", json!({"name": error}));
    drop(d);
    std::fs::remove_file(blocker).unwrap();
}
