use std::path::PathBuf;
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, driver, start};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_time::{FrameRate, Tick, TimeDisplay};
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

    fn value_of(&mut self, id: &str) -> String {
        self.find_element(id).unwrap_or_else(|| panic!("missing {id}"))["value"].as_str().unwrap_or_else(|| panic!("{id} has no value")).to_owned()
    }

    fn folder(&mut self, path: Option<PathBuf>) {
        self.click("exportFrame.path.browse");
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
fn frame_dialog_follows_the_preference_until_a_folder_is_chosen() {
    let mut d = Driver::new();
    let key = "general.defaultOutputFolder";
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first renders");
    let second = root.path().join("second renders");
    let explicit = root.path().join("chosen");
    for dir in [&first, &second, &explicit] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let open = |d: &mut Driver| {
        d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
        d.frames(2);
    };
    d.app().session.execute("prefs.set", json!({"key": key, "value": first})).unwrap();
    open(&mut d);
    assert_eq!(d.value_of("exportFrame.path"), first.to_string_lossy());
    d.click("exportFrame.export");
    assert!(first.join("Program clip.png").is_file(), "{}", d.app().ui.status);

    d.app().session.execute("prefs.set", json!({"key": key, "value": second})).unwrap();
    open(&mut d);
    assert_eq!(d.value_of("exportFrame.path"), second.to_string_lossy(), "an exported default folder is not remembered");
    d.folder(Some(explicit.clone()));
    d.click("exportFrame.export");
    assert!(explicit.join("Program clip.png").is_file(), "{}", d.app().ui.status);

    d.app().session.execute("prefs.set", json!({"key": key, "value": first})).unwrap();
    open(&mut d);
    assert_eq!(d.value_of("exportFrame.path"), explicit.to_string_lossy(), "a chosen folder is kept");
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
    d.click("exportFrame.format.bmp");
    d.folder(Some(folder.clone()));
    d.click("exportFrame.import");
    d.click("exportFrame.export");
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
    d.click("exportFrame.export");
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
    d.click("exportFrame.depth.16");
    let folder = std::env::temp_dir().join(format!("fc-frame-depth-ui-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("Source clip.png");
    std::fs::write(&path, b"keep me").unwrap();
    d.folder(Some(folder.clone()));
    d.click("exportFrame.export");
    assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    d.ok("ui.dialog.cancel", json!({"dialog":"top"}));
    d.frames(2);
    assert!(d.has("exportFrame.name"));
    assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
    d.click("exportFrame.export");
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

/// A dialog whose name was cleared (OK off) still closes on Escape and on Cancel, and Export Frame invoked while its
/// dialog is open shows one dialog, not a second.
#[test]
fn an_empty_name_still_closes_and_a_second_invoke_keeps_one_dialog() {
    let mut d = Driver::new();
    let clear_name = |d: &mut Driver| {
        d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
        d.frames(2);
        d.click("exportFrame.name");
        d.ok("ui.key", json!({"key":"Cmd+A"}));
        d.ok("ui.key", json!({"key":"Backspace"}));
        d.frames(2);
        assert_eq!(d.find_element("exportFrame.export").expect("OK")["enabled"], json!(false), "an empty name holds OK off");
    };
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
    d.frames(2);
    d.click("exportFrame.name");
    d.ok("ui.key", json!({"key":"Escape"}));
    d.frames(3);
    let named = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(!d.has("exportFrame.name"), "Escape closed the dialog with its name: {named}");
    clear_name(&mut d);
    d.ok("ui.key", json!({"key":"Escape"}));
    d.frames(3);
    let left = (d.find_element("exportFrame.name"), d.ok("ui.inspect", json!({}))["dialogs"].clone());
    assert!(left.0.is_none(), "Escape closed the dialog with an empty name: {left:?}");
    clear_name(&mut d);
    d.click("exportFrame.cancel");
    assert!(!d.has("exportFrame.name"), "Cancel closed the dialog with an empty name");
    for _ in 0..2 {
        d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"program"}}));
        d.frames(2);
    }
    let paths = d.elements("exportFrame.path").into_iter().filter(|e| e["id"] == "exportFrame.path").count();
    assert_eq!(paths, 1, "a second invoke shows one Export Frame dialog");
}

#[test]
fn exported_frame_timecode_matches_each_monitor_and_stays_captured() {
    for (rate, drop_frame, display) in [
        (FrameRate::FPS_24, false, TimeDisplay::Timecode),
        (FrameRate::FPS_25, false, TimeDisplay::Timecode),
        (FrameRate::FPS_23_976, false, TimeDisplay::Timecode),
        (FrameRate::FPS_29_97, false, TimeDisplay::Timecode),
        (FrameRate::FPS_29_97, true, TimeDisplay::Timecode),
        (FrameRate::FPS_59_94, true, TimeDisplay::Timecode),
        (FrameRate::FPS_25, false, TimeDisplay::Frames),
        (FrameRate::FPS_25, false, TimeDisplay::Feet35),
        (FrameRate::FPS_25, false, TimeDisplay::Feet16),
    ] {
        let mut d = Driver::new();
        let session = &mut d.app().session;
        let seq = session.state.active_sequence.unwrap();
        let settings = &mut Arc::make_mut(&mut session.project).sequence_mut(seq).unwrap().settings;
        settings.frame_rate = rate;
        settings.drop_frame = drop_frame;
        settings.display = display;
        if display != TimeDisplay::Timecode {
            // Keep the source media's 24 fps clock and start the subclip away from zero.
            let item = session.state.source_item.unwrap();
            let subclip = session.execute("clip.makeSubclip", json!({"item": item.0, "startFrame": 32, "endFrame": 96})).unwrap()["item"].as_u64().unwrap();
            session.execute("source.open", json!({"item": subclip})).unwrap();
        }
        session.set_playhead(rate.tick_of(rate.timecode_base() * 65 + 4));
        session.state.source_playhead = FrameRate::FPS_24.tick_of(67);
        d.frames(2);
        for monitor in ["source", "program"] {
            let expected = d.value_of(&format!("{monitor}.timecode"));
            d.click(&format!("{monitor}.transport.exportFrame"));
            let displayed = d.label_of("exportFrame.timecode");
            assert!(
                displayed.ends_with(&format!(" {expected}")),
                "{monitor}, {rate:?}, {display:?}, drop-frame {drop_frame}: {displayed:?} shows {expected:?}"
            );
            if monitor == "source" {
                d.app().session.state.source_playhead = FrameRate::FPS_24.tick_of(45);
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
fn jpeg_xl_disables_a_previously_checked_import_and_exports_the_source() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT, Queryable};

    let mut d = Driver::new();
    let dir = tempfile::tempdir().unwrap();
    d.ok("ui.menu.invoke", json!({"id":"file.exportFrame", "params":{"monitor":"source"}}));
    d.frames(2);
    d.folder(Some(dir.path().to_owned()));
    d.click("exportFrame.import");
    let checked = |d: &Driver| d.harness.get_by_role_and_label(Role::CheckBox, "Import into project").accesskit_node().toggled();
    assert_eq!(checked(&d), Some(Toggled::True));
    d.click("exportFrame.format");
    d.click("exportFrame.format.jxl");
    assert_eq!(checked(&d), Some(Toggled::False));
    assert_eq!(d.find_element("exportFrame.import").unwrap()["enabled"], false);
    d.click("exportFrame.depth");
    d.click("exportFrame.depth.16");
    assert_eq!(d.value_of("exportFrame.depth"), "16 Bit");
    d.click("exportFrame.export");
    assert!(!d.has("exportFrame.name"), "{}", d.app().ui.status);
    let expected = dir.path().join("command.jxl");
    d.ok("engine.execute", json!({"command":"file.exportFrame","params":{"target":"source","format":"jxl","depth":16,"path":expected}}));
    assert_eq!(std::fs::read(dir.path().join("Source clip.jxl")).unwrap(), std::fs::read(expected).unwrap());
}
