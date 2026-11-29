//! Paste files and images from the system clipboard (#611): the real `FilmcraftApp` under
//! `egui_kittest`, with a shared in-memory desktop clipboard.

use std::sync::{Arc, Mutex, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, start};
use craft::platform::clipboard::{Clipboard, ClipboardBackend, ClipboardError, ClipboardImage, Flavor, MemoryClipboard, URI_LIST};
use craft::ui::runtime::commands::ClipboardHandle;
use craft::window::system::NoWindows;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{HostServices, install_headless_with},
};
use serde_json::json;

struct SharedClipboard(Arc<Mutex<MemoryClipboard>>);

impl ClipboardBackend for SharedClipboard {
    fn write(&mut self, flavors: &[Flavor]) -> Result<usize, ClipboardError> {
        self.0.lock().unwrap().write(flavors)
    }
    fn read(&mut self, mimes: &[&str], limit: u64) -> Result<Option<Flavor>, ClipboardError> {
        self.0.lock().unwrap().read(mimes, limit)
    }
    fn read_image(&mut self, limit: u64) -> Result<Option<ClipboardImage>, ClipboardError> {
        self.0.lock().unwrap().read_image(limit)
    }
    fn read_files(&mut self, limit: usize) -> Result<Option<Vec<std::path::PathBuf>>, ClipboardError> {
        self.0.lock().unwrap().read_files(limit)
    }
    fn has(&mut self, mimes: &[&str]) -> bool {
        self.0.lock().unwrap().has(mimes)
    }
    fn formats(&mut self) -> Vec<String> {
        self.0.lock().unwrap().formats()
    }
}

driver! {
    Driver {
        dir: std::path::PathBuf,
        clipboard: Arc<Mutex<MemoryClipboard>>,
    }
}

impl Driver {
    /// The demo project saved (in name) in a fresh folder, so pasted images are written there.
    fn demo(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("filmcraft-clipboard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = demo_session();
        session.path = Some(dir.join("film.fcproj").to_string_lossy().into_owned());
        let (tx, rx) = channel();
        let clipboard = Arc::new(Mutex::new(MemoryClipboard::default()));
        let services = HostServices { clipboard: Clipboard::new(SharedClipboard(clipboard.clone())), ..HostServices::headless() };
        let harness = builder().build_eframe(move |cc| {
            install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), services);
            FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx)
        });
        start(Driver { harness, tx, dir, clipboard })
    }

    fn image(&mut self) {
        self.clipboard.lock().unwrap().write(&[Flavor::rgba8(&red_image())]).unwrap();
    }

    fn files(&mut self, path: &std::path::Path) {
        let uri = format!("file://{}\r\n", path.display());
        self.clipboard.lock().unwrap().write(&[Flavor::new(URI_LIST, uri.into_bytes())]).unwrap();
    }

    /// Ctrl+V as egui-winit delivers it when the system clipboard holds no text: the press is
    /// dropped, only the release arrives.
    fn ctrl_v_without_text(&mut self, modifiers: egui::Modifiers) {
        let key = |pressed| egui::Event::Key { key: egui::Key::V, physical_key: Some(egui::Key::V), pressed, repeat: false, modifiers };
        self.harness.input_mut().events.extend([egui::Event::ModifiersChanged(modifiers), key(false)]);
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }

    /// Ctrl+V with text on the clipboard: egui-winit sends `Event::Paste`, then the release.
    fn ctrl_v_with_text(&mut self) {
        let release =
            egui::Event::Key { key: egui::Key::V, physical_key: Some(egui::Key::V), pressed: false, repeat: false, modifiers: egui::Modifiers::COMMAND };
        self.harness.input_mut().events.extend([egui::Event::ModifiersChanged(egui::Modifiers::COMMAND), egui::Event::Paste("text".into()), release]);
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }

    /// (track kind, track index, clip id, item name, start, end) of every clip, video first.
    fn clips(&mut self) -> Vec<(char, usize, u64, String, i64, i64)> {
        let q = self.app().session.active_sequence().unwrap().clone();
        let mut v = Vec::new();
        for (kind, tracks) in [('V', &q.video_tracks), ('A', &q.audio_tracks)] {
            for (i, t) in tracks.iter().enumerate() {
                v.extend(t.items.iter().map(|c| (kind, i, c.id.0, c.name.clone(), c.start.0, c.end().0)));
            }
        }
        v
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn red_image() -> ClipboardImage {
    ClipboardImage { width: 32, height: 18, rgba: [220, 30, 30, 255].repeat(32 * 18) }
}

/// Ctrl+V in the Timeline with an image on the clipboard (no text, so only the key release
/// arrives) saves it next to the project and places it at the playhead above the footage,
/// overwriting nothing. One undo takes it back.
#[test]
fn paste_in_the_timeline_places_an_image_above_the_footage() {
    let mut d = Driver::demo("image");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.image();
    let before = d.clips();
    let at = d.app().session.playhead().0;
    d.ctrl_v_without_text(egui::Modifiers::COMMAND);
    let after = d.clips();
    for c in &before {
        assert!(after.contains(c), "{c:?} is untouched");
    }
    let new: Vec<_> = after.iter().filter(|c| !before.contains(c)).cloned().collect();
    assert_eq!(new.len(), 1, "one clip pasted: {new:?}");
    let (kind, track, _, name, start, end) = new[0].clone();
    assert_eq!((kind, name.as_str(), start), ('V', "Pasted Image 1.png", at));
    assert!(track > 0 && before.iter().any(|c| c.0 == 'V' && c.1 < track && c.4 < end && c.5 > start), "it sits above a clip");
    assert!(d.dir.join("Pasted Image 1.png").is_file(), "saved next to the project");
    d.ok("ui.menu.invoke", json!({"id": "edit.undo"}));
    assert_eq!(d.clips(), before);
}

#[test]
fn paste_in_the_timeline_places_copied_files() {
    let mut d = Driver::demo("files");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let png = d.dir.join("copied.png");
    image::RgbaImage::from_pixel(16, 9, image::Rgba([0, 200, 0, 255])).save(&png).unwrap();
    d.files(&png);
    let before = d.clips();
    d.ctrl_v_with_text();
    let new: Vec<_> = d.clips().into_iter().filter(|c| !before.contains(c)).collect();
    assert_eq!(new.iter().map(|c| c.3.as_str()).collect::<Vec<_>>(), ["copied.png"]);
    assert!(new[0].1 > 0);
    let v1_end = |d: &mut Driver| d.clips().iter().filter(|c| c.0 == 'V' && c.1 == 0).map(|c| c.5).max().unwrap();
    let end = v1_end(&mut d);
    d.ctrl_v_without_text(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
    assert!(v1_end(&mut d) > end);
}

#[test]
fn paste_in_the_project_panel_imports_an_image_without_touching_the_timeline() {
    let mut d = Driver::demo("project");
    d.ok("ui.set", json!({"focused": "Project"}));
    d.image();
    let (before, items) = (d.clips(), d.app().session.project.items.len());
    d.frames(2);
    let focus = |d: &mut Driver| {
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT);
        tree.map(|t| {
            let k = t.focused_key();
            format!("key {:?} name {:?} role {:?}", t.key_of(k), t.name_of(k), t.update().nodes.iter().find(|(id, _)| id.0 == k.raw()).map(|(_, n)| n.role()))
        })
    };
    eprintln!(
        "DIAG paste_in_the_project_panel_imports_an_image_without_touching_the_timeline: before the paste focus {:?} panel {:?}",
        focus(&mut d),
        d.app().ui.focused
    );
    d.ctrl_v_without_text(egui::Modifiers::COMMAND);
    let after_focus = focus(&mut d);
    let (after_panel, after_status, after_items) = (d.app().ui.focused.clone(), d.app().ui.status.clone(), d.app().session.project.items.len());
    eprintln!(
        "DIAG paste_in_the_project_panel_imports_an_image_without_touching_the_timeline: after the paste focus {after_focus:?} panel {after_panel:?} status {after_status:?} items {items} -> {after_items}"
    );
    assert_eq!(d.clips(), before);
    assert_eq!(d.app().session.project.items.len(), items + 1);
    assert!(d.app().session.project.items.values().any(|i| i.name == "Pasted Image 1.png"));
}

/// The saved PNG stores straight alpha. `Color32` is premultiplied internally, so a
/// semi-transparent clipboard pixel must keep its colour through the paste.
#[test]
fn paste_image_event_writes_straight_alpha_rgba() {
    let mut d = Driver::demo("paste-image-alpha");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let before = d.clips();
    // Four half-transparent red pixels; premultiplied storage would be (128, 0, 0, 128).
    let rgba = [255, 0, 0, 128, 255, 0, 0, 128, 255, 0, 0, 128, 255, 0, 0, 128];
    let image = egui::ColorImage::from_rgba_unmultiplied([2, 2], &rgba);
    d.harness.input_mut().events.extend([egui::Event::ModifiersChanged(egui::Modifiers::COMMAND), egui::Event::PasteImage(Arc::new(image))]);
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(2);
    let new: Vec<_> = d.clips().into_iter().filter(|c| !before.contains(c)).collect();
    assert_eq!(new.iter().map(|c| c.3.as_str()).collect::<Vec<_>>(), ["Pasted Image 1.png"]);
    let png = std::fs::read(d.dir.join("Pasted Image 1.png")).expect("the pasted PNG");
    let decoded = image::load_from_memory(&png).expect("decode the pasted PNG").to_rgba8();
    assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 128], "straight alpha, not the premultiplied colour");
    assert_eq!(decoded.get_pixel(1, 1).0, [255, 0, 0, 128]);
}

/// With nothing but clips copied in FilmCraft, Ctrl+V pastes the clips as before, also when the
/// system clipboard holds no text at all. A plain V press and release (the Selection tool) pastes
/// nothing and doesn't read the clipboard.
#[test]
fn without_media_ctrl_v_pastes_copied_clips() {
    let mut d = Driver::demo("clips");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let first = d.clips().into_iter().find(|c| c.0 == 'V' && c.1 == 0).unwrap();
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [first.2]}}));
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    let copies = |d: &mut Driver| d.clips().iter().filter(|c| c.0 == 'V' && c.3 == first.3).count();
    let n = copies(&mut d);
    d.ctrl_v_without_text(egui::Modifiers::COMMAND);
    assert_eq!(copies(&mut d), n + 1, "the copied clip is pasted");
    for pressed in [true, false] {
        d.harness.input_mut().events.push(egui::Event::Key {
            key: egui::Key::V,
            physical_key: Some(egui::Key::V),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        d.frames(1);
    }
    d.frames(2);
    assert_eq!(copies(&mut d), n + 1, "V alone pastes nothing");
}

/// A Lift or Extract range pastes as a range: OS files left on the clipboard from before are not
/// pasted with it (#3019).
#[test]
fn lifted_ranges_ignore_lingering_files() {
    for cmd in ["sequence.lift", "sequence.extract"] {
        let mut d = Driver::demo("lift-linger");
        d.ok("ui.set", json!({"focused": "Timeline"}));
        let png = d.dir.join("stale.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 0, 200, 255])).save(&png).unwrap();
        d.files(&png);
        let first = d.clips().into_iter().find(|c| c.0 == 'V' && c.1 == 0).unwrap();
        d.ok("engine.execute", json!({"command": "markers.markIn", "params": {"frame": 6}}));
        d.ok("engine.execute", json!({"command": "markers.markOut", "params": {"frame": 17}}));
        d.ok("ui.menu.invoke", json!({"id": cmd}));
        d.ok("engine.execute", json!({"command": "playhead.end", "params": {}}));
        let named = |d: &mut Driver| d.clips().iter().filter(|c| c.0 == 'V' && c.3 == first.3).count();
        let before = named(&mut d);
        d.ctrl_v_with_text();
        assert_eq!(named(&mut d), before + 1, "{cmd}: the range is pasted");
        assert!(!d.clips().iter().any(|c| c.3.contains("stale")), "{cmd}: lingering OS files are not pasted");
    }
}

/// A Lift or Extract over a range with no clips on the targeted tracks leaves both clipboards
/// alone: an image copied afterwards in another app is not taken for stale, and Ctrl+V pastes it
/// rather than the clip copied before (#3019).
#[test]
fn lift_or_extract_over_no_clips_keeps_a_newer_os_image_pasteable() {
    for cmd in ["sequence.lift", "sequence.extract"] {
        let mut d = Driver::demo("lift-empty");
        d.ok("ui.set", json!({"focused": "Timeline"}));
        let first = d.clips().into_iter().find(|c| c.0 == 'V' && c.1 == 0).unwrap();
        d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [first.2]}}));
        d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
        d.image();
        let tracks: Vec<u64> = d.app().session.active_sequence().unwrap().all_tracks().map(|t| t.id.0).collect();
        let target = |d: &mut Driver, on: bool| {
            for t in &tracks {
                d.ok("engine.execute", json!({"command": "timeline.setTargeting", "params": {"track": t, "targeted": on}}));
            }
        };
        target(&mut d, false);
        d.ok("engine.execute", json!({"command": "markers.markIn", "params": {"frame": 6}}));
        d.ok("engine.execute", json!({"command": "markers.markOut", "params": {"frame": 17}}));
        d.ok("ui.menu.invoke", json!({"id": cmd}));
        target(&mut d, true);
        let before = d.clips();
        d.ctrl_v_without_text(egui::Modifiers::COMMAND);
        let new: Vec<_> = d.clips().into_iter().filter(|c| !before.contains(c)).map(|c| c.3).collect();
        assert_eq!(new, ["Pasted Image 1.png"], "{cmd}");
    }
}

/// Copy from the keyboard (Ctrl+C as `Event::Copy`) also snapshots lingering OS media, so Ctrl+V
/// pastes the clips rather than those files.
#[test]
fn ctrl_c_then_ctrl_v_pastes_clips_not_lingering_files() {
    let mut d = Driver::demo("copy-linger");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    let png = d.dir.join("stale.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 200, 0, 255])).save(&png).unwrap();
    d.files(&png);
    let first = d.clips().into_iter().find(|c| c.0 == 'V' && c.1 == 0).unwrap();
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [first.2]}}));
    d.harness.input_mut().events.extend([egui::Event::ModifiersChanged(egui::Modifiers::COMMAND), egui::Event::Copy]);
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(2);
    assert!(!d.app().session.state.clipboard.is_empty());
    assert!(ClipboardHandle::of(&d.harness.ctx).holds_ours());
    let n = d.clips().iter().filter(|c| c.0 == 'V' && c.3 == first.3).count();
    d.ctrl_v_with_text();
    assert_eq!(d.clips().iter().filter(|c| c.0 == 'V' && c.3 == first.3).count(), n + 1);
    assert!(!d.clips().iter().any(|c| c.3.contains("stale")));
}
