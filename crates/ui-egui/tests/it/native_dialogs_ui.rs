//! File picker continuations and save prompts under a held host file service.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, bars_and_subclip, builder, demo_session, driver, start};
use craft::host::{PickKind, Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use egui_kittest::kittest::{NodeT, Queryable};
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

    fn media_items(&mut self) -> usize {
        self.app().session.project.items.values().filter(|item| item.as_media().is_some()).count()
    }

    fn answer(&mut self, picked: Picked) {
        assert!(self.files.answer(picked).is_some());
        self.frames(3);
    }

    fn announced_import(&self, text: &str) -> bool {
        self.harness
            .query_all_by_label_contains(text)
            .any(|node| node.accesskit_node().role() == egui::accesskit::Role::Status && node.accesskit_node().live() == egui::accesskit::Live::Polite)
    }

    fn answer_and_hear_import(&mut self, picked: Picked, text: &str) -> bool {
        assert!(self.files.answer(picked).is_some());
        let mut heard = false;
        for _ in 0..5 {
            self.frames(1);
            heard |= self.announced_import(text);
        }
        heard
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
    write_wav(&path);
    path
}

/// Writes a one-second tone to `path`.
fn write_wav(path: &Path) {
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
    std::fs::write(path, b).unwrap();
}

/// An empty directory of this test's own, removed when the guard drops: tests running at the same
/// time never share one.
fn fresh_dir(name: &str) -> tempfile::TempDir {
    let parent = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs");
    std::fs::create_dir_all(&parent).unwrap();
    tempfile::Builder::new().prefix(name).tempdir_in(parent).unwrap()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn file_commands_run_with_the_picked_path() {
    // each row on a fresh app: (name, the picks it makes and checks)
    let rows: [(&str, fn(&mut Driver)); 7] = [
        ("import", |d| import(d, false)),
        ("export folder", export_folder),
        ("second pick", |d| import(d, true)),
        ("closed settings", closed_settings),
        ("open", open),
        ("save as", save_as),
        ("media", media),
    ];
    for (_, row) in rows {
        row(&mut Driver::new());
    }
}

/// Import through the file picker; with `second_pick`, a second file command while the pick is open is refused.
fn import(d: &mut Driver, second_pick: bool) {
    let before = d.items();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.frames(2);
    assert!(d.app().pending_pick());
    assert_eq!(d.files.requests()[0].kind, PickKind::OpenMany);
    if second_pick {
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

fn export_folder(d: &mut Driver) {
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.location.browse");
    assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Folder);
    d.answer(Picked::Paths(vec![PathBuf::from("/tmp/exports-a")]));
    assert_eq!(d.app().ui.export.location, "/tmp/exports-a");
    d.frames(3);
    assert_eq!(d.files.requests().len(), 1);
}

fn closed_settings(d: &mut Driver) {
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

fn save_as(d: &mut Driver) {
    let dir = fresh_dir("save-as");
    let path = dir.path().join("project.fcproj");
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

fn open(d: &mut Driver) {
    let dir = fresh_dir("open");
    let path = dir.path().join("project.fcproj");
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

fn media(d: &mut Driver) {
    let dir = fresh_dir("media");
    let path = dir.path().join("picked.png");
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

#[test]
fn quit_save_waits_for_a_save_dialog_answered_later() {
    let dir = fresh_dir("quit");
    let path = dir.path().join("quit.fcproj");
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
            let blocker = dir.path().join("not-a-folder");
            std::fs::write(&blocker, b"").unwrap();
            blocker.join("late.fcproj")
        } else {
            dir.path().join("late.fcproj")
        };
        let mut d = Driver::new();
        crate::support::allow_host_error_text(&d.harness.ctx);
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

#[test]
fn a_refused_relink_pick_keeps_the_open_picks_relink_hint() {
    let mut d = Driver::new();
    let (_, clips) = crate::support::demo_footage(d.app());
    let (first, second) = (clips[0], clips[1]);
    d.exec("project.select", json!({"items": [first]}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"})), json!({"dialog": "open"}));
    d.frames(2);
    assert!(d.app().pending_pick());
    // A second relink while the first pick is open is refused, and the open pick keeps its hint.
    d.exec("project.select", json!({"items": [second]}));
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "media.attachProxies"}))["ok"], false);
    d.frames(2);
    assert_eq!(d.app().pending_relink(), Some(&("media.attachProxies".to_string(), json!({"item": first}))));
}

/// Attach Proxies with several clips selected asks for several files at once and attaches each
/// to the clip it is named for, whatever order the picker returns them in (#2280); other items in
/// the selection are left out.
#[test]
fn attach_proxies_for_several_clips_pairs_the_picked_files_by_name() {
    let mut d = Driver::new();
    let dir = fresh_dir("attach-proxies");
    let dir = dir.path();
    // Two clips, and copies of them (each clip's duration) named as Create Proxies names them.
    let (mut originals, mut proxies) = (Vec::new(), Vec::new());
    for name in ["Dawn", "Dusk"] {
        let (file, proxy) = (dir.join(format!("{name}.wav")), dir.join(format!("{name}_Proxy.wav")));
        write_wav(&file);
        write_wav(&proxy);
        let r = d.exec("file.import", json!({"paths": [file.to_string_lossy()]}));
        originals.push((r["items"][0].as_u64().unwrap(), file));
        proxies.push(proxy);
    }
    // a sequence selected with them takes no proxy and is left out of the pick
    let sequence = d.app().session.state.active_sequence.unwrap().0;
    let mut selected: Vec<u64> = originals.iter().map(|(id, _)| *id).collect();
    selected.push(sequence);
    d.exec("project.select", json!({"items": selected}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"})), json!({"dialog": "open"}));
    d.frames(2);
    assert!(d.files.requests().last().is_some_and(|r| r.kind == PickKind::OpenMany), "one pick of several files");
    d.answer(Picked::Paths(proxies.iter().rev().cloned().collect()));
    for ((id, _), proxy) in originals.iter().zip(&proxies) {
        let attached = d.app().session.project.item(filmcraft_engine::project::ItemId(*id)).and_then(|i| i.as_media()).and_then(|m| m.proxy.clone());
        assert_eq!(attached, Some(filmcraft_engine::project::MediaRef::File { path: proxy.to_string_lossy().into_owned() }), "clip {id}");
    }
}

#[test]
fn attach_proxies_reports_the_unused_numbered_copy_and_undo_restores_all_three() {
    let mut d = Driver::new();
    let dir = fresh_dir("attach-proxies-extra");
    let extra = dir.path().join("P1031575_Proxy 2.wav");
    write_wav(&extra);
    let mut picked = vec![extra];
    let mut ids = Vec::new();
    for name in ["P1031574", "P1031575", "P1031576"] {
        let source = dir.path().join(format!("{name}.wav"));
        let proxy = dir.path().join(format!("{name}_Proxy.wav"));
        write_wav(&source);
        write_wav(&proxy);
        ids.push(d.exec("file.import", json!({"paths":[source]}))["items"][0].as_u64().unwrap());
        picked.push(proxy);
    }
    d.exec("project.select", json!({"items":ids}));
    d.ok("ui.menu.invoke", json!({"id":"media.attachProxies"}));
    d.frames(2);
    d.answer(Picked::Paths(picked.clone()));
    let proxy = |d: &mut Driver, id| d.app().session.project.item(filmcraft_engine::project::ItemId(id)).unwrap().as_media().unwrap().proxy.clone();
    for (&id, path) in ids.iter().zip(&picked[1..]) {
        assert_eq!(proxy(&mut d, id), Some(filmcraft_engine::project::MediaRef::File { path: path.to_string_lossy().into_owned() }));
    }
    assert!(d.harness.query_all_by_label("Attached proxies to 3 of 3 clips").any(|node| !node.accesskit_node().is_hidden()));
    let warning = format!("Unused proxy: {}", picked[0].display());
    assert!(!d.harness.get_by_label(&warning).accesskit_node().is_hidden());
    d.harness.get_by_role_and_label(egui::accesskit::Role::Button, "Close").click();
    d.frames(3);
    assert!(d.harness.query_by_label(&warning).is_none());
    d.exec("edit.undo", json!({}));
    assert!(ids.iter().all(|&id| proxy(&mut d, id).is_none()));
}

/// Attach Proxies' pick answered after another project replaced the one it was opened for runs
/// nothing: its clip ids named clips of the old project, and the new one may hold clips of the
/// same names under the same ids.
#[test]
fn attach_proxies_answered_after_the_project_changed_attaches_nothing() {
    let mut d = Driver::new();
    let dir = fresh_dir("attach-proxies-replaced");
    let dir = dir.path();
    let (mut files, mut proxies) = (Vec::new(), Vec::new());
    for name in ["Dawn", "Dusk"] {
        let (file, proxy) = (dir.join(format!("{name}.wav")), dir.join(format!("{name}_Proxy.wav")));
        write_wav(&file);
        write_wav(&proxy);
        files.push(file.to_string_lossy().into_owned());
        proxies.push(proxy);
    }
    let import = |d: &mut Driver| -> Vec<u64> { files.iter().map(|f| d.exec("file.import", json!({"paths": [f]}))["items"][0].as_u64().unwrap()).collect() };
    let before = import(&mut d);
    d.exec("project.select", json!({"items": before}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"})), json!({"dialog": "open"}));
    d.frames(2);
    // the pick is still open when another project replaces this one, with the same clips in it
    d.exec("file.newProject", json!({"name": "Other", "force": true}));
    let after = import(&mut d);
    d.answer(Picked::Paths(proxies.clone()));
    assert_eq!(d.app().ui.status, "Nothing attached: another project opened meanwhile", "the dropped pick says why");
    for id in &after {
        let proxy = d.app().session.project.item(filmcraft_engine::project::ItemId(*id)).and_then(|i| i.as_media()).and_then(|m| m.proxy.clone());
        assert_eq!(proxy, None, "clip {id} of the new project took a proxy picked for the old one");
    }
    // a pick for one clip says so too
    d.app().ui.status.clear();
    d.exec("project.select", json!({"items": [after[0]]}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"})), json!({"dialog": "open"}));
    d.frames(2);
    d.exec("file.newProject", json!({"name": "Third", "force": true}));
    d.answer(Picked::Paths(proxies[..1].to_vec()));
    assert_eq!(d.app().ui.status, "Nothing attached: another project opened meanwhile");
}

/// A desktop picker that fails keeps its own error in the status bar: Attach Proxies' message for a
/// browser (which attaches one clip at a time) is only for a browser's answer.
#[test]
fn attach_proxies_keeps_the_pickers_error() {
    let mut d = Driver::new();
    let dir = fresh_dir("attach-proxies-failed");
    let dir = dir.path();
    let clips: Vec<u64> = ["Dawn", "Dusk"]
        .iter()
        .map(|name| {
            let file = dir.join(format!("{name}.wav"));
            write_wav(&file);
            d.exec("file.import", json!({"paths": [file.to_string_lossy()]}))["items"][0].as_u64().unwrap()
        })
        .collect();
    d.exec("project.select", json!({"items": clips}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"})), json!({"dialog": "open"}));
    d.frames(2);
    d.answer(Picked::Failed("the picker broke".into()));
    assert_eq!(d.app().ui.status, "the picker broke");
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// A native menu bar whose clicks the test queues, as the bar's dispatch makes them.
#[derive(Default)]
struct MenuBackend {
    events: std::rc::Rc<std::cell::RefCell<Vec<craft::menu::Event>>>,
    dispatch: std::rc::Rc<std::cell::RefCell<Option<craft::menu::Dispatch>>>,
}

impl craft::menu::Backend for MenuBackend {
    fn sync(&mut self, _bar: &craft::menu::MenuBar) {}
    fn drain(&mut self) -> Vec<craft::menu::Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
    fn attach(&mut self, dispatch: craft::menu::Dispatch) {
        *self.dispatch.borrow_mut() = Some(dispatch);
    }
}

impl Driver {
    /// Drops `path` on the window, as the OS does (egui only reports it once): the pointer hovers first (the
    /// window's drop veil waits for it), over the Program picture, which takes no files itself.
    fn drop_file(&mut self, path: &Path) {
        let [x, y, w, h] = self.element("program.picture").expect("the Program picture");
        self.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(x + w / 2.0, y + h / 2.0)));
        self.frames(1);
        self.harness.input_mut().dropped_files.push(Arc::new(OsFile(path.to_path_buf())));
        self.frames(2);
        self.harness.input_mut().dropped_files.clear();
        self.frames(3);
    }

    /// The window was asked to close in the last frames (a native Quit's way out).
    fn close_sent(&mut self) -> bool {
        let sent =
            |d: &Self| d.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close));
        let mut close = sent(self);
        for _ in 0..3 {
            self.frames(1);
            close |= sent(self);
        }
        close
    }
}

/// While a pick is open the app is modal: a file dropped on the window is swallowed (#2018). The
/// same drop imports once the pick has been answered.
#[test]
fn a_drop_while_a_dialog_is_open_is_swallowed_until_the_dialog_closes() {
    let mut d = Driver::new();
    let before = d.items();
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    d.frames(2);
    assert!(d.app().pending_pick());
    d.drop_file(&wav());
    assert_eq!(d.items(), before, "the drop is swallowed while the dialog is open");
    // answered: the dialog's file is imported, and a fresh drop imports again
    d.answer(Picked::Paths(vec![wav()]));
    assert!(!d.app().pending_pick());
    assert_eq!(d.items(), before + 1);
    // another file: the one the dialog imported is in the project already
    let other = wav().with_file_name("tone-dropped.wav");
    std::fs::copy(wav(), &other).unwrap();
    d.drop_file(&other);
    assert_eq!(d.items(), before + 2, "the drop imports once the dialog is closed");
}

/// A close request (Cmd+Q, the close button, the OS) while a pick is open is not refused: as on
/// macOS the app quits, through the unsaved-changes prompt of the normal flow, whose buttons take
/// real clicks although the pick is still open (#2018).
#[test]
fn a_close_request_while_a_dialog_is_open_asks_about_unsaved_changes() {
    use egui::accesskit::Role;
    let mut d = Driver::new();
    d.dirty();
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    d.frames(2);
    assert!(d.app().pending_pick());
    d.close();
    d.prompt();
    assert!(d.app().pending_pick(), "the file dialog stays open behind the prompt");
    // Cancel keeps the app and the dialog
    d.harness.get_by_role_and_label(Role::Button, "Cancel").click();
    d.frames(3);
    assert!(!d.app().quit_confirmed, "Cancel closes the prompt, nothing quits");
    assert!(d.app().pending_pick());
    // asked again, Don't Save quits
    d.close();
    d.prompt();
    d.harness.get_by_role_and_label(Role::Button, "Don't Save").click();
    d.frames(3);
    assert!(d.app().quit_confirmed, "Don't Save quits while the dialog is open");
}

/// While a pick is open the native menu's commands do nothing, but Quit still goes through the
/// normal flow (#2018). Once the pick is answered the same command runs.
#[test]
fn menu_commands_wait_for_the_dialog_but_quit_does_not() {
    let mut d = Driver::new();
    let backend = MenuBackend::default();
    let (events, dispatch) = (backend.events.clone(), backend.dispatch.clone());
    d.app().native_menu = Some(craft::menu::NativeMenu::new(Box::new(backend)));
    d.frames(2);
    let click = |d: &mut Driver, command: craft::menu::CommandRef| {
        let event =
            dispatch.borrow().as_ref().expect("the bar attached its dispatch").chosen(&command, None, false, false, craft::keymap::Mods::default(), None);
        events.borrow_mut().push(event);
        d.frames(1);
    };
    d.dirty();
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    d.frames(2);
    click(&mut d, craft::menu::CommandRef::new("playback.reverse"));
    assert!(!d.app().playback.playing, "a menu command is ignored while the dialog is open");
    assert!(d.app().pending_pick());
    // the native menu's Quit item runs the menu's built-in Quit (`menu_model::native_quit`)
    click(&mut d, craft::menu::Builtin::Quit.command());
    assert!(d.close_sent(), "Quit asks the window to close");
    d.close();
    d.prompt();
    // the prompt's Cancel, then the pick answered: menu commands run again
    d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "cancel"}));
    d.frames(3);
    d.answer(Picked::Cancelled);
    assert!(!d.app().pending_pick());
    click(&mut d, craft::menu::CommandRef::new("playback.reverse"));
    assert!(d.app().playback.playing, "the same command runs once the dialog is closed");
}

driver! {
    PanelsDriver;
    const CLICK_SETTLE: usize = 3;
}

/// The desktop app's file service is craft-dialogs' `FileService`, whose requests only the `FilePanels` read: the
/// app's frame pumps them, so a pick is answered. Here the panels answer from a script instead of a native panel,
/// through the same pump (`FileService::scripted`); without the pump File ▸ Import waits for ever.
#[test]
fn a_pick_through_the_native_file_service_is_answered() {
    let session = demo_session();
    let (tx, rx) = channel();
    let harness = builder().build_eframe(move |cc| {
        let ctx = cc.egui_ctx.clone();
        let (service, panels) =
            craft::dialogs::service::FileService::scripted(craft::host::Wake::new(move || ctx.request_repaint()), [craft::dialogs::Answer::Paths(vec![wav()])]);
        install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: Arc::new(service), ..HostServices::headless() });
        FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx).with_file_panels(panels)
    });
    let mut d: PanelsDriver = start(PanelsDriver { harness, tx });
    let before = d.app().session.project.items.len();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.frames(10);
    assert!(!d.app().pending_pick(), "the pick was answered");
    assert_eq!(d.app().session.project.items.len(), before + 1, "and the picked file imported");
    assert!(d.app().session.project.items.values().any(|item| item.name == "tone.wav"));
}

#[test]
fn file_import_announces_only_media_inserted_from_the_native_picker() {
    let mut d = Driver::new();
    let before = d.items();
    let before_media = d.media_items();
    let media_dir = tempfile::tempdir().unwrap();
    let media = media_dir.path().join("picked.wav");
    write_wav(&media);
    let missing_dir = tempfile::tempdir().unwrap();
    let missing = missing_dir.path().join("not-present.wav");

    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.wait_until("the native import picker", |d| !d.files.requests().is_empty());
    let focus_before = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(
        d.answer_and_hear_import(Picked::Paths(vec![media, missing]), "Imported 1 media item"),
        "the exact successful insertion count is announced politely"
    );
    assert_eq!(d.items(), before + 1, "the successful file was added despite the other path failing");
    assert_eq!(d.media_items(), before_media + 1);
    assert!(d.app().ui.status.contains("not-present.wav"), "the partial-import error remains available in the status line");
    let focus_after = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert_eq!(focus_after, focus_before, "the announcement leaves keyboard focus where it was");

    d.frames(30);
    assert!(!d.announced_import("Imported "), "the one-frame announcement has cleared");
    let before_cancel = d.items();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.wait_until("the next native import picker", |d| d.files.requests().len() >= 2);
    assert!(!d.answer_and_hear_import(Picked::Cancelled, "Imported "), "cancel does not announce an import");
    assert_eq!(d.items(), before_cancel, "cancel leaves the project unchanged");

    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.wait_until("the final native import picker", |d| d.files.requests().len() >= 3);
    assert!(!d.answer_and_hear_import(Picked::Paths(vec![missing_dir.path().join("also-missing.wav")]), "Imported "), "failure does not announce an import");
    assert_eq!(d.items(), before_cancel, "a failed import adds no item");
}

#[test]
fn file_import_announces_media_from_imported_native_project_reports() {
    let mut d = Driver::new();
    let before = d.items();
    let before_media = d.media_items();
    let (mut source, _, _) = bars_and_subclip((1920, 1080), (0, 100), false);
    source.execute("file.newBarsAndTone", json!({"seconds": 4})).unwrap();
    let source_media = source.project.items.values().filter(|item| item.as_media().is_some()).count();
    let source_sequences = source.project.items.values().filter(|item| item.as_sequence().is_some()).count();
    let source_other_items = source.project.items.values().filter(|item| item.as_media().is_none() && item.as_sequence().is_none()).count();
    assert!(source_media >= 2 && source_sequences > 0 && source_other_items > 0, "the fixture includes media, a timeline sequence and a non-media item");

    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("picked.wav");
    write_wav(&media);
    let project = dir.path().join("source.fcproj");
    std::fs::write(&project, filmcraft_format::encode(&source.project, false)).unwrap();
    let imported_media = source_media + 1;
    let announcement = format!("Imported {imported_media} media items");
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    d.wait_until("the native project import picker", |d| !d.files.requests().is_empty());
    assert!(d.answer_and_hear_import(Picked::Paths(vec![media, project]), &announcement), "direct and native-project media IDs are counted together");
    assert_eq!(d.media_items(), before_media + imported_media);
    assert!(d.items() - before > imported_media, "the native project sequence and subclip do not inflate the media count");
}

#[test]
fn file_menu_image_sequence_import_uses_the_shown_bin() {
    let dir = tempfile::tempdir().unwrap();
    for n in 1..=3 {
        image::RgbaImage::from_pixel(16, 9, image::Rgba([n * 40, 0, 0, 255])).save(dir.path().join(format!("plate_{n:03}.png"))).unwrap();
    }
    let mut d = Driver::new();
    let bin = d.exec("file.newBin", json!({"name": "Frames"}))["bin"].as_u64().unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let requests = d.files.requests().len();
    let before = d.app().session.project.items.len();
    d.ok("ui.menu.invoke", json!({"id": "file.importImageSequence", "params": {}}));
    d.wait_until("image sequence picker", |d| d.files.requests().len() > requests);
    d.answer(Picked::Paths(vec![dir.path().join("plate_001.png")]));
    d.wait_until("image sequence imported", |d| d.app().session.project.items.len() > before);
    let project = &d.app().session.project;
    let [filmcraft_project::BinEntry::Item(id)] = project.root.find_bin(filmcraft_project::BinId(bin)).unwrap().children.as_slice() else {
        panic!("the imported image sequence belongs to the shown bin");
    };
    assert_eq!(project.item(*id).unwrap().as_media().unwrap().info.kind, filmcraft_media::MediaKind::ImageSequence);
}
