//! File dialogs that don't stop the frame loop (#260), headless with a stand-in host runner
//! (`HostHooks::run_dialog`) the test answers by hand: while a dialog is open the app keeps
//! answering requests and drawing, and the chosen path is used when the answer arrives (a menu
//! command, a panel's field), cancelled or lost dialogs do nothing, one dialog is open at a time,
//! and a path for a dialog the user has closed meanwhile goes nowhere. Also: with the synchronous
//! pickers (no runner) a panel's Browse… still fills its field.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::native_dialogs::FileDialog;
use serde_json::json;

/// Dialogs the app asked for, with the sender that answers each.
type Asked = Arc<Mutex<Vec<(FileDialog, Sender<Vec<String>>)>>>;

driver! {
    Driver {
        asked: Asked,
    };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    /// The demo project; `runner`: dialogs go to the stand-in host runner (else synchronous hooks).
    fn new(runner: bool) -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let mut app = FilmcraftApp::new(session).with_control(rx);
        let asked: Asked = Arc::default();
        if runner {
            let a = asked.clone();
            app.hooks.run_dialog = Some(Box::new(move |dialog: FileDialog| -> Receiver<Vec<String>> {
                let (tx, rx) = channel();
                a.lock().unwrap().push((dialog, tx));
                rx
            }));
        }
        let harness = build(builder(), app);
        start(Driver { harness, tx, asked })
    }

    /// The one dialog asked for so far (taken), with its answering sender.
    fn asked(&mut self) -> (FileDialog, Sender<Vec<String>>) {
        let mut a = self.asked.lock().unwrap();
        assert_eq!(a.len(), 1, "one dialog asked for: {:?}", a.iter().map(|x| &x.0).collect::<Vec<_>>());
        a.pop().unwrap()
    }

    fn items(&mut self) -> usize {
        self.app().session.project.items.len()
    }
}

/// A one-second 8 kHz mono WAV in Cargo's temporary folder for integration tests.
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

#[test]
fn the_app_keeps_running_while_the_import_dialog_is_open_and_imports_when_it_answers() {
    let mut d = Driver::new(true);
    let before = d.items();
    // File ▸ Import answers at once: the dialog is open, nothing is imported yet
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    assert!(d.app().native_dialog_open());
    let (dialog, answer) = d.asked();
    assert!(matches!(&dialog, FileDialog::OpenFiles { exts } if exts.iter().any(|e| e == "wav")), "{dialog:?}");
    // the frame loop runs and requests are answered while the dialog is open
    for _ in 0..5 {
        d.ok("ui.inspect", json!({}));
    }
    d.frames(20);
    assert_eq!(d.items(), before);
    // the user chooses a file: it is imported on the next frame
    answer.send(vec![wav().to_string_lossy().into_owned()]).unwrap();
    d.frames(2);
    assert!(!d.app().native_dialog_open());
    assert_eq!(d.items(), before + 1);
    assert!(d.app().session.project.items.values().any(|i| i.name == "tone.wav"));
}

#[test]
fn cancelled_or_lost_dialogs_do_nothing_and_one_dialog_is_open_at_a_time() {
    let mut d = Driver::new(true);
    let before = d.items();
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    // a second dialog while one is open is refused
    let r = d.call("ui.menu.invoke", json!({"id": "file.open"}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("already open"), "{r}");
    let (_, answer) = d.asked();
    // cancelled: no path
    answer.send(vec![]).unwrap();
    d.frames(2);
    assert!(!d.app().native_dialog_open());
    assert_eq!(d.items(), before);
    // the host's dialog went away without an answer (its thread failed): as if cancelled, and said
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    let (_, answer) = d.asked();
    drop(answer);
    d.frames(2);
    assert!(!d.app().native_dialog_open());
    assert_eq!(d.items(), before);
    assert_eq!(d.app().ui.status, "The file dialog could not be shown");
    // and the next dialog opens normally
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.open"})), json!({"dialog": "open"}));
    assert!(matches!(d.asked().0, FileDialog::OpenProject));
}

#[test]
fn a_panel_folder_arrives_in_its_open_dialog_and_nowhere_once_it_is_closed() {
    let mut d = Driver::new(true);
    // Settings ▸ Media Cache ▸ Location ▸ Browse…
    d.ok("ui.menu.invoke", json!({"id": "app.settings.mediaCache"}));
    d.frames(3);
    d.click("settings.mediaCache.location.browse");
    let (dialog, answer) = d.asked();
    assert!(matches!(dialog, FileDialog::Folder { .. }), "{dialog:?}");
    d.frames(10);
    answer.send(vec!["/tmp/filmcraft-cache-test".into()]).unwrap();
    d.frames(3);
    let loc = d.app().ui.settings.as_ref().map(|s| s.values.pointer("/mediaCache/location").cloned());
    assert_eq!(loc, Some(Some(json!("/tmp/filmcraft-cache-test"))));
    // Browse… again, then Cancel the Settings dialog before the folder comes back: nothing to write into
    d.click("settings.mediaCache.location.browse");
    let (_, answer) = d.asked();
    d.click("settings.cancel");
    assert!(d.app().ui.settings.is_none());
    answer.send(vec!["/tmp/elsewhere".into()]).unwrap();
    d.frames(3);
    assert!(d.app().ui.settings.is_none());
    assert!(!d.app().native_dialog_open());
    assert_ne!(d.app().session.prefs.to_value().pointer("/mediaCache/location"), Some(&json!("/tmp/elsewhere")));
}

#[test]
fn export_location_browse_works_with_the_runner_and_with_synchronous_pickers() {
    // runner: the folder arrives later
    let mut d = Driver::new(true);
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.location.browse");
    let (_, answer) = d.asked();
    answer.send(vec!["/tmp/exports-a".into()]).unwrap();
    d.frames(2);
    assert_eq!(d.app().ui.export.location, "/tmp/exports-a");

    // synchronous picker (no runner, as on macOS / Windows / other hosts): still filled in
    let mut d = Driver::new(false);
    d.app().hooks.pick_folder = Some(Box::new(|| Some("/tmp/exports-b".into())));
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.location.browse");
    assert_eq!(d.app().ui.export.location, "/tmp/exports-b");
    assert!(!d.app().native_dialog_open());
}

/// An empty folder for one test in Cargo's temporary folder.
pub(crate) fn fresh_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A Premiere project in `dir` whose one media file is missing: it imports, with warnings.
pub(crate) fn premiere_project(dir: &std::path::Path) -> PathBuf {
    let media = dir.join("missing.png");
    let escaped = media.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let xml = format!(
        r#"<PremiereData><Sequence ObjectUID="s"><Name>Sequence 01</Name><TrackGroups><TrackGroup><Second ObjectRef="1"/></TrackGroup></TrackGroups></Sequence><VideoTrackGroup ObjectID="1"><TrackGroup><FrameRate>8467191533</FrameRate><Tracks><Track ObjectURef="t"/></Tracks></TrackGroup></VideoTrackGroup><VideoClipTrack ObjectUID="t"><ClipTrack><Track><Index>0</Index></Track><ClipItems><TrackItems><TrackItem ObjectRef="2"/></TrackItems></ClipItems></ClipTrack></VideoClipTrack><VideoClipTrackItem ObjectID="2"><ClipTrackItem><TrackItem><Start>0</Start><End>254016000000</End></TrackItem><SubClip ObjectRef="3"/></ClipTrackItem></VideoClipTrackItem><SubClip ObjectID="3"><Name>missing.png</Name></SubClip><Media><Title>missing.png</Title><FilePath>{escaped}</FilePath></Media></PremiereData>"#
    );
    let path = dir.join("warnings.prproj");
    std::fs::write(&path, xml).unwrap();
    path
}

/// File ▸ Import of a Premiere project says in the status line how many warnings its import
/// reported, and the first, whether the dialog answers at once or later (a dialog answered later
/// drops the command's result).
#[test]
fn a_premiere_import_shows_its_warnings_in_the_status_line() {
    let dir = fresh_dir("premiere-warnings");
    let project = s(&premiere_project(&dir));
    // at once: the command's result has the report the status line sums up
    let mut d = Driver::new(false);
    let picked = project.clone();
    d.app().hooks.pick_files = Some(Box::new(move |_| vec![picked.clone()]));
    d.app().ui.status.clear();
    let result = d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    let entries = result["documents"][0]["reportEntries"].as_array().cloned().unwrap_or_default();
    let warnings: Vec<&str> = entries.iter().filter(|e| e["level"] == "warning").filter_map(|e| e["message"].as_str()).collect();
    assert!(warnings.iter().any(|w| w.contains("offline placeholder")), "{result}");
    let expected = format!("Imported with {} warning(s): {}", warnings.len(), warnings[0]);
    assert_eq!(d.app().ui.status, expected);
    // later: the same project again, through the host's runner
    let mut d = Driver::new(true);
    d.app().ui.status.clear();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.import"})), json!({"dialog": "open"}));
    let (_, answer) = d.asked();
    answer.send(vec![project]).unwrap();
    d.frames(2);
    assert!(!d.app().native_dialog_open());
    assert_eq!(d.app().ui.status, expected);
    // and the status bar shows it
    let shown = d.ok("ui.elements", json!({"prefix": "status.text"}));
    let label = shown.as_array().and_then(|elements| elements.iter().find(|e| e["id"] == "status.text")).map(|e| e["label"].clone());
    assert_eq!(label, Some(json!(expected)), "{shown}");
}

/// #1644: GTK's file chooser saves the name as typed. Save As adds `.fcproj` when the name has no
/// such extension, and asks before replacing a file that only the added extension names (the
/// dialog's own prompt was about the name as typed).
#[test]
fn save_as_adds_the_project_extension_and_asks_before_replacing_what_that_names() {
    let dir = fresh_dir("save-extension");
    let mut d = Driver::new(true);
    let save_as = |d: &mut Driver, answer: String| {
        assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.saveAs"})), json!({"dialog": "open"}));
        let (dialog, tx) = d.asked();
        assert!(matches!(dialog, FileDialog::SaveProject { .. }), "{dialog:?}");
        tx.send(vec![answer]).unwrap();
        d.frames(3);
    };
    // no extension: `cut` is saved as `cut.fcproj`
    save_as(&mut d, s(&dir.join("cut")));
    assert!(dir.join("cut.fcproj").is_file());
    assert!(!dir.join("cut").exists());
    assert_eq!(d.app().session.path.as_deref(), Some(s(&dir.join("cut.fcproj")).as_str()));
    // another extension keeps it and adds ours; an upper-case `.FCPROJ` is kept as typed
    save_as(&mut d, s(&dir.join("a.filmcraft")));
    assert!(dir.join("a.filmcraft.fcproj").is_file());
    save_as(&mut d, s(&dir.join("UPPER.FCPROJ")));
    assert!(dir.join("UPPER.FCPROJ").is_file());
    assert!(d.app().overwrite_prompt_path().is_none());

    // `keep` + `.fcproj` is an existing file: nothing is written until the user answers
    let keep = dir.join("keep.fcproj");
    std::fs::write(&keep, "not a project").unwrap();
    save_as(&mut d, s(&dir.join("keep")));
    assert_eq!(d.app().overwrite_prompt_path(), Some(s(&keep).as_str()));
    // the app keeps running, and no other dialog opens meanwhile
    d.ok("ui.inspect", json!({}));
    let r = d.call("ui.menu.invoke", json!({"id": "file.open"}));
    assert_eq!(r["ok"], false, "{r}");
    // Cancel: the file is untouched
    d.click("overwrite.cancel");
    assert!(d.app().overwrite_prompt_path().is_none());
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "not a project");
    // Replace: the project is written there
    save_as(&mut d, s(&dir.join("keep")));
    d.click("overwrite.replace");
    assert!(d.app().overwrite_prompt_path().is_none());
    assert!(std::fs::read_to_string(&keep).unwrap().starts_with('{'));
    assert_eq!(d.app().session.path.as_deref(), Some(s(&keep).as_str()));
    // the chosen name already ends in `.fcproj`: the dialog asked, the app doesn't ask again
    save_as(&mut d, s(&keep));
    assert!(d.app().overwrite_prompt_path().is_none());
    // cancelled: nothing saved, no prompt
    let n = std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "file.saveAs"})), json!({"dialog": "open"}));
    d.asked().1.send(vec![]).unwrap();
    d.frames(3);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), n);
    assert!(d.app().overwrite_prompt_path().is_none());
}

/// The synchronous pickers (no runner) get the same treatment, and so do export save dialogs:
/// File ▸ Export ▸ EDL… answered with `cut` writes `cut.edl`.
#[test]
fn export_save_dialogs_add_their_extension_with_synchronous_pickers_too() {
    let dir = fresh_dir("export-extension");
    let mut d = Driver::new(false);
    let answer = s(&dir.join("cut"));
    d.app().hooks.pick_save_as = Some(Box::new(move |_, _, _| Some(answer.clone())));
    d.ok("ui.menu.invoke", json!({"id": "file.exportEdl"}));
    d.frames(2);
    assert!(dir.join("cut.edl").is_file(), "{:?}", std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
    assert!(!dir.join("cut").exists());
}

/// #2211: Quit ▸ Save on a new project with a dialog the host answers later (Linux, Windows):
/// once the file is picked the project is saved and the window closes; a cancelled dialog brings
/// the prompt back and nothing quits.
#[test]
fn quit_save_waits_for_a_save_dialog_answered_later() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs-quit");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("quit.fcproj");
    let _ = std::fs::remove_file(&path);
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    assert!(d.app().session.is_dirty());
    let close = |d: &mut Driver| {
        d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        d.frames(3);
    };
    let closes =
        |d: &Driver| d.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close));
    // cancelled: the prompt comes back, nothing quits
    close(&mut d);
    d.click("quit.save");
    let (dialog, answer) = d.asked();
    assert!(matches!(dialog, FileDialog::SaveProject { .. }), "{dialog:?}");
    answer.send(Vec::new()).unwrap();
    d.frames(3);
    assert!(d.app().ui.clip_dialog.is_some() && !d.app().quit_confirmed, "back to the prompt");
    // a file is picked a few frames later: saved, and the window closes
    d.click("quit.save");
    let (_, answer) = d.asked();
    d.frames(3);
    assert!(!d.app().quit_confirmed, "waits for the answer");
    answer.send(vec![path.to_string_lossy().into_owned()]).unwrap();
    let mut closed = false;
    for _ in 0..10 {
        d.frames(1);
        closed |= closes(&d);
    }
    assert!(d.app().quit_confirmed && !d.app().session.is_dirty(), "saved and quitting");
    assert!(closed, "the window was asked to close");
    assert!(path.exists());
    let _ = std::fs::remove_file(&path);
}

/// While Close Project ▸ Save's dialog is open the window is asked to close: once a file is picked
/// the project is saved and the app quits (the newer Quit prompt is the one finished). And an
/// answer that arrives after another project was opened saves nothing.
#[test]
fn a_late_save_answer_finishes_the_newest_prompt_and_only_for_its_project() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("native-dialogs-late");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("late.fcproj");
    let _ = std::fs::remove_file(&path);
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
    d.frames(2);
    d.click("closeProject.save");
    let (_, answer) = d.asked();
    // Quit while the Save dialog is open
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("app.quit"));
    answer.send(vec![path.to_string_lossy().into_owned()]).unwrap();
    d.frames(5);
    assert!(path.exists() && d.app().quit_confirmed, "saved, then quit (not just closed)");
    let _ = std::fs::remove_file(&path);

    // the same, but the save fails: the newer Quit prompt stays, with the reason (#2437 review)
    let blocker = dir.join("not-a-folder");
    std::fs::write(&blocker, b"").unwrap();
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
    d.frames(2);
    d.click("closeProject.save");
    let (_, answer) = d.asked();
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    answer.send(vec![blocker.join("late.fcproj").to_string_lossy().into_owned()]).unwrap();
    d.frames(5);
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("app.quit"), "the Quit prompt stays");
    assert!(!d.app().quit_confirmed && !d.app().ui.status.is_empty(), "not quitting, with the reason");
    let _ = std::fs::remove_file(&blocker);

    // a project opened while the dialog is open: the late answer saves nothing
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
    d.frames(2);
    d.click("closeProject.save");
    let (_, answer) = d.asked();
    d.ok("engine.execute", json!({"command": "file.newProject", "params": {"force": true}}));
    answer.send(vec![path.to_string_lossy().into_owned()]).unwrap();
    d.frames(5);
    assert!(!path.exists(), "the other project was not saved under the old project's file");
}

/// Save on the quit prompt while another file dialog is already open: no Save dialog can be shown,
/// so the prompt stays (with the reason) instead of disappearing.
#[test]
fn quit_save_keeps_the_prompt_when_no_dialog_can_open() {
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    // another dialog, still open
    d.ok("ui.menu.invoke", json!({"id": "file.open"}));
    let _pending = d.asked();
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    d.click("quit.save");
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("app.quit"), "the prompt stays");
    assert!(!d.app().ui.status.is_empty(), "with the reason");
    assert!(d.asked.lock().unwrap().is_empty(), "no second dialog");
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(std::path::PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

impl Driver {
    /// The window is asked to close (Quit, Cmd+Q, its close button) for one frame.
    fn request_close(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(1);
    }

    /// Drops `path` on the window, as the OS does (egui only reports it once).
    fn drop_file(&mut self, path: &std::path::Path) {
        self.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(path.to_path_buf())));
        self.frames(2);
        self.harness.input_mut().dropped_files.clear();
        self.frames(1);
    }
}

/// While a dialog is open the app is modal: a file dropped on the window is swallowed (#2018).
/// The same drop imports once the dialog has been answered.
#[test]
fn a_drop_while_a_dialog_is_open_is_swallowed_until_the_dialog_closes() {
    let mut d = Driver::new(true);
    let before = d.items();
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    assert!(d.app().native_dialog_open());
    d.drop_file(&wav());
    d.frames(3);
    assert_eq!(d.items(), before, "the drop is swallowed while the dialog is open");
    // answered: the dialog's file is imported, and a fresh drop imports again
    let (_, answer) = d.asked();
    answer.send(vec![wav().to_string_lossy().into_owned()]).unwrap();
    d.frames(2);
    assert!(!d.app().native_dialog_open());
    assert_eq!(d.items(), before + 1);
    d.drop_file(&wav());
    d.frames(3);
    assert_eq!(d.items(), before + 2, "the drop imports once the dialog is closed");
}

/// A close request (Cmd+Q, the red button, the OS) while a dialog is open is not refused: as on
/// macOS the app quits, here through the unsaved-changes prompt of the normal flow (#2018).
#[test]
fn a_close_request_while_a_dialog_is_open_asks_about_unsaved_changes() {
    let mut d = Driver::new(true);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    assert!(d.app().native_dialog_open());
    d.request_close();
    d.frames(2);
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("app.quit"), "the quit prompt appears");
    assert!(d.app().native_dialog_open(), "the file dialog stays open behind the prompt");
    // the prompt takes real clicks although the dialog is open: Cancel keeps the app and the dialog
    let center = |d: &mut Driver, id: &str| {
        let v = d.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect();
        egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    };
    let cancel = center(&mut d, "quit.cancel");
    let click = |d: &mut Driver, at: egui::Pos2| {
        let input = d.harness.input_mut();
        input.events.push(egui::Event::PointerMoved(at));
        input.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        d.frames(1);
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        d.frames(2);
    };
    click(&mut d, cancel);
    assert!(d.app().ui.clip_dialog.is_none() && !d.app().quit_confirmed, "Cancel closes the prompt, nothing quits");
    assert!(d.app().native_dialog_open());
    // asked again, Don't Save quits
    d.request_close();
    d.frames(2);
    let dont_save = center(&mut d, "quit.dontSave");
    click(&mut d, dont_save);
    assert!(d.app().quit_confirmed, "Don't Save quits while the dialog is open");
}

/// While a dialog is open the native menu's commands do nothing, but Quit still goes through the
/// normal flow (#2018).
#[test]
fn menu_commands_wait_for_the_dialog_but_quit_does_not() {
    let mut d = Driver::new(true);
    let (tx, rx) = channel();
    d.app().command_inbox = Some(rx);
    d.app().session.path = None;
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved"}}));
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    tx.send("playback.reverse".to_string()).unwrap();
    d.frames(2);
    assert!(!d.app().playback.playing, "a menu command is ignored while the dialog is open");
    assert!(d.app().native_dialog_open() && d.app().ui.clip_dialog.is_none());
    tx.send("app.quit".to_string()).unwrap();
    d.frames(1);
    d.request_close();
    d.frames(2);
    assert_eq!(d.app().ui.clip_dialog.as_ref().map(|c| c.command.clone()).as_deref(), Some("app.quit"), "Quit reaches the prompt");
}
