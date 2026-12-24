//! Cmd+X / Cmd+C / Delete with Effect Controls focused act on the effect selected there, and
//! Cmd+V on a selected adjustment layer pastes that effect: the real `FilmcraftApp` under
//! `egui_kittest`, driven by key presses as a user types them.

use crate::support::{Drive, Launch, driver};
use filmcraft_project::{ClipId, TrackItem};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
    }

    /// A key pressed and released with `modifiers` held.
    fn press(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        let ev = |pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
        self.harness.input_mut().events.extend([egui::Event::ModifiersChanged(modifiers), ev(true)]);
        self.frames(1);
        self.harness.input_mut().events.extend([ev(false), egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
        self.frames(2);
    }

    fn rect(&mut self, id: &str) -> egui::Rect {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}"));
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
    }

    /// Click the center of a named UI element while holding `modifiers`.
    fn click_with(&mut self, id: &str, modifiers: egui::Modifiers) {
        let pos = self.rect(id).center();
        let btn = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
        self.harness.input_mut().events.extend([egui::Event::ModifiersChanged(modifiers), egui::Event::PointerMoved(pos)]);
        self.frames(1);
        self.harness.input_mut().events.push(btn(true));
        self.frames(1);
        self.harness.input_mut().events.push(btn(false));
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }

    fn clip(&mut self, id: ClipId) -> TrackItem {
        self.harness.state_mut().session.active_sequence().unwrap().find_item(id).unwrap().1.clone()
    }

    fn all_clips(&mut self) -> Vec<ClipId> {
        let mut ids: Vec<ClipId> =
            self.harness.state_mut().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id)).collect();
        ids.sort();
        ids
    }

    /// An adjustment layer on V3 and the first V1 clip with Lumetri Color selected in Effect
    /// Controls (which has keyboard focus).
    fn graded_clip_and_layer(&mut self) -> (ClipId, ClipId) {
        let item = self.exec("file.newAdjustmentLayer", json!({"seconds": 5}))["item"].as_u64().unwrap();
        let layer = ClipId(self.exec("timeline.place", json!({"item": item, "track": "V3", "seconds": 0.0}))["clips"][0].as_u64().unwrap());
        let a = self.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        self.exec("timeline.select", json!({"clips": [a.0]}));
        self.exec("effects.apply", json!({"clips": [a.0], "effect": "lumetri"}));
        self.exec("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.5}));
        self.exec("effects.select", json!({"clip": a.0, "effect": "lumetri"}));
        self.focus("EffectControls");
        (a, layer)
    }
}

fn has(it: &TrackItem, effect: &str) -> bool {
    it.effects.iter().any(|e| e.effect == effect)
}

const CMD: egui::Modifiers = egui::Modifiers::COMMAND;

/// The reported bug: Lumetri cut in Effect Controls and pasted on an adjustment layer pasted the
/// video clips instead. Now Cmd+X takes only the effect off the clip and Cmd+V puts it on the layer.
#[test]
fn cmd_x_in_effect_controls_then_cmd_v_on_an_adjustment_layer_moves_only_the_effect() {
    let mut d = Driver::demo();
    let (a, layer) = d.graded_clip_and_layer();
    let clips = d.all_clips();
    d.press(egui::Key::X, CMD);
    assert_eq!(d.all_clips(), clips, "Cut in Effect Controls leaves the clip in the Timeline");
    assert!(!has(&d.clip(a), "lumetri"), "and takes the effect off it");
    d.exec("timeline.select", json!({"clips": [layer.0]}));
    d.focus("Timeline");
    d.press(egui::Key::V, CMD);
    assert_eq!(d.all_clips(), clips, "Paste adds no clips");
    assert!(has(&d.clip(layer), "lumetri"), "the effect is on the adjustment layer");
}

#[test]
fn cmd_c_then_cmd_v_with_effect_controls_focused_copies_the_effect() {
    let mut d = Driver::demo();
    let (a, layer) = d.graded_clip_and_layer();
    let clips = d.all_clips();
    d.press(egui::Key::C, CMD);
    d.exec("timeline.select", json!({"clips": [layer.0]}));
    d.press(egui::Key::V, CMD);
    assert_eq!(d.all_clips(), clips);
    assert!(has(&d.clip(a), "lumetri") && has(&d.clip(layer), "lumetri"));
}

#[test]
fn delete_in_effect_controls_removes_the_effect_not_the_clip() {
    let mut d = Driver::demo();
    let (a, _) = d.graded_clip_and_layer();
    let clips = d.all_clips();
    d.press(egui::Key::Backspace, egui::Modifiers::NONE);
    assert_eq!(d.all_clips(), clips, "the clip stays");
    assert!(!has(&d.clip(a), "lumetri"), "the selected effect is gone");
}

#[test]
fn with_nothing_selected_in_effect_controls_cut_and_delete_leave_the_clip_alone() {
    let mut d = Driver::demo();
    let (a, _) = d.graded_clip_and_layer();
    d.exec("effects.select", json!({"none": true}));
    let clips = d.all_clips();
    d.press(egui::Key::X, CMD);
    d.press(egui::Key::Backspace, egui::Modifiers::NONE);
    assert_eq!(d.all_clips(), clips);
    assert!(has(&d.clip(a), "lumetri"));
    // the Timeline still cuts clips
    d.focus("Timeline");
    d.press(egui::Key::X, CMD);
    assert_eq!(d.all_clips().len(), clips.len() - 2, "the clip and its linked audio are cut");
}

/// Motion clicked in Effect Controls, Cmd+C, another clip clicked in the Timeline, Cmd+V: the clip
/// takes the copied Motion in place of its own, and nothing else changes.
#[test]
fn motion_clicked_and_copied_pastes_on_a_clip_clicked_in_the_timeline() {
    let mut d = Driver::demo();
    let v1: Vec<ClipId> = d.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    let (a, b) = (v1[0], v1[1]);
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 42.0}));
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.focus("Timeline");
    d.frames(4);
    d.ok("ui.click", json!({"id": "effectControls.effect.motion"}));
    d.frames(4);
    let clips = d.all_clips();
    d.press(egui::Key::C, CMD);
    d.exec("timeline.select", json!({"clips": [b.0]}));
    d.focus("Timeline");
    d.frames(4);
    let before = d.clip(b).effects.len();
    d.press(egui::Key::V, CMD);
    assert_eq!(d.all_clips(), clips, "no clip is pasted");
    let after = d.clip(b);
    assert_eq!(after.effects.len(), before, "Motion is replaced, not added");
    let motion = after.effects.iter().find(|e| e.effect == "motion").unwrap();
    assert_eq!(
        format!("{:?}", motion.param("scale").unwrap().value),
        format!("{:?}", d.clip(a).effects.iter().find(|e| e.effect == "motion").unwrap().param("scale").unwrap().value)
    );
}

/// With a caption selected Effect Controls shows no clip: Cut and Copy there leave the caption alone
/// and say to select an effect.
#[test]
fn cut_in_effect_controls_leaves_a_selected_caption_alone() {
    let mut d = Driver::demo();
    let id = d.exec("captions.add", json!({"seconds": 1.0, "durationSeconds": 1.0, "text": "stay"}))["caption"].as_u64().unwrap();
    d.exec("timeline.select", json!({"none": true}));
    d.exec("captions.select", json!({"captions": [id]}));
    d.focus("EffectControls");
    d.press(egui::Key::X, CMD);
    let captions = d.exec("captions.list", json!({}));
    assert_eq!(captions["tracks"][0]["captions"].as_array().unwrap().len(), 1, "the caption stays: {captions}");
    assert_eq!(d.harness.state_mut().ui.status, "select an effect in Effect Controls first");
}

/// A transition shown in Effect Controls is not an effect: Copy and Cut go to the Timeline as before.
#[test]
fn a_transition_shown_in_effect_controls_keeps_the_timelines_cut_and_copy() {
    let mut d = Driver::demo();
    let x = d.harness.state_mut().session.active_sequence().unwrap().all_tracks().flat_map(|t| &t.transitions).next().expect("the demo has a transition").id;
    d.exec("timeline.select", json!({"none": true}));
    d.harness.state_mut().session.state.transition_selection = [x].into_iter().collect();
    d.focus("EffectControls");
    d.press(egui::Key::C, CMD);
    assert_ne!(d.harness.state_mut().ui.status, "select an effect in Effect Controls first");
}

/// effects.copy sent as a command (not through Edit ▸ Copy) also takes ownership of the OS
/// clipboard over files lingering there, so Cmd+V on the Timeline pastes the effect rather than
/// importing a file.
#[test]
fn a_direct_effects_copy_wins_over_files_lingering_on_the_os_clipboard() {
    use std::sync::{Arc, Mutex, mpsc::channel};

    use craft::platform::clipboard::{Clipboard, ClipboardBackend, ClipboardError, ClipboardImage, Flavor, MemoryClipboard, URI_LIST};
    use craft::window::system::NoWindows;
    use filmcraft_ui_egui::{
        FilmcraftApp,
        framework::{HostServices, install_headless_with},
    };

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

    let dir = std::env::temp_dir().join(format!("filmcraft-fx-linger-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("stale.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 200, 255])).save(&png).unwrap();
    let clipboard = Arc::new(Mutex::new(MemoryClipboard::default()));
    let text = png.to_string_lossy().replace('\\', "/");
    let text = if text.starts_with('/') { text } else { format!("/{text}") };
    let mut uri = String::from("file://");
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("\r\n");
    clipboard.lock().unwrap().write(&[Flavor::new(URI_LIST, uri.into_bytes())]).unwrap();

    let session = crate::support::demo_session();
    let (tx, rx) = channel();
    let services = HostServices { clipboard: Clipboard::new(SharedClipboard(clipboard)), ..HostServices::headless() };
    let harness = crate::support::builder().build_eframe(move |cc| {
        install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), services);
        FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx)
    });
    let mut d = crate::support::start(Driver { harness, tx });
    let (_, layer) = d.graded_clip_and_layer();
    let clips = d.all_clips();
    d.ok("ui.menu.invoke", json!({"id": "effects.copy"}));
    d.exec("timeline.select", json!({"clips": [layer.0]}));
    d.focus("Timeline");
    d.press(egui::Key::V, CMD);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(d.all_clips(), clips, "the lingering file is not placed");
    assert!(has(&d.clip(layer), "lumetri"), "the copied effect is pasted");
}

fn float_val(it: &TrackItem, effect: &str, param: &str) -> f64 {
    match it.effect(effect).and_then(|e| e.param(param)).map(|p| &p.value) {
        Some(filmcraft_project::ParamValue::Float(v)) => *v,
        other => panic!("{effect}.{param}: {other:?}"),
    }
}

/// Cmd-click Motion, Color Grading (Lumetri), and Transform in Effect Controls, Cmd+C, select
/// another clip in the Timeline, Cmd+V: all three effects paste onto the target clip.
#[test]
fn cmd_click_multiple_effects_copy_and_paste_onto_another_clip() {
    let mut d = Driver::demo();
    let v1: Vec<ClipId> = d.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    let (a, b) = (v1[0], v1[1]);
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 61.6}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "lumetri"}));
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.5}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "transform"}));
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "transform", "param": "scale_height", "value": 125.0}));
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    // Collapse intrinsic sections so all five effect headers sit inside the viewport
    for fx in ["motion", "opacity", "time_remap", "lumetri"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
    }
    d.frames(2);
    // Click Motion, then Cmd-click Lumetri and Transform
    d.click_with("effectControls.effect.motion", egui::Modifiers::NONE);
    d.click_with("effectControls.effect.lumetri", CMD);
    d.click_with("effectControls.effect.transform", CMD);
    assert_eq!(d.harness.state_mut().session.state.effect_selection().len(), 3);

    let clips = d.all_clips();
    d.press(egui::Key::C, CMD);
    d.exec("timeline.select", json!({"clips": [b.0]}));
    d.focus("Timeline");
    d.frames(4);
    d.press(egui::Key::V, CMD);

    assert_eq!(d.all_clips(), clips, "no clip is pasted");
    let pasted = d.clip(b);
    assert!((float_val(&pasted, "motion", "scale") - 61.6).abs() < 1e-6);
    assert_eq!(pasted.effects.iter().filter(|e| e.effect == "motion").count(), 1, "Motion replaced, not duplicated");
    assert!((float_val(&pasted, "lumetri", "exposure") - 1.5).abs() < 1e-6);
    assert!((float_val(&pasted, "transform", "scale_height") - 125.0).abs() < 1e-6);
}

/// Shift-click selects a contiguous range of effects in Effect Controls and copies/pastes them all.
#[test]
fn shift_click_range_of_effects_copy_and_paste() {
    let mut d = Driver::demo();
    let v1: Vec<ClipId> = d.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    let (a, b) = (v1[0], v1[1]);
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "opacity", "param": "opacity", "value": 55.0}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "lumetri"}));
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.25}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "transform"}));
    d.exec("effects.setParam", json!({"clip": a.0, "effect": "transform", "param": "scale_height", "value": 80.0}));
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    for fx in ["motion", "opacity", "time_remap", "lumetri"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
    }
    d.frames(2);
    // Click Opacity, then Shift-click Transform -> selects Opacity, Time Remapping, Lumetri, Transform
    d.click_with("effectControls.effect.opacity", egui::Modifiers::NONE);
    d.click_with("effectControls.effect.transform", egui::Modifiers::SHIFT);
    assert_eq!(d.harness.state_mut().session.state.effect_selection().len(), 4);

    let clips = d.all_clips();
    d.press(egui::Key::C, CMD);
    d.exec("timeline.select", json!({"clips": [b.0]}));
    d.focus("Timeline");
    d.frames(4);
    d.press(egui::Key::V, CMD);

    assert_eq!(d.all_clips(), clips);
    let pasted = d.clip(b);
    assert!((float_val(&pasted, "opacity", "opacity") - 55.0).abs() < 1e-6);
    assert!((float_val(&pasted, "lumetri", "exposure") - 1.25).abs() < 1e-6);
    assert!((float_val(&pasted, "transform", "scale_height") - 80.0).abs() < 1e-6);
}

/// Deleting with multiple effects selected in Effect Controls removes all non-intrinsic ones in a
/// single atomic undo step, so one Undo restores them all.
#[test]
fn delete_with_multiple_effects_selected_removes_all_non_intrinsic() {
    let mut d = Driver::demo();
    let a = d.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "lumetri"}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "transform"}));
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    for fx in ["motion", "opacity", "time_remap", "lumetri"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
    }
    d.frames(2);
    d.click_with("effectControls.effect.motion", egui::Modifiers::NONE);
    d.click_with("effectControls.effect.lumetri", CMD);
    d.click_with("effectControls.effect.transform", CMD);

    let clips = d.all_clips();
    let undo_before = d.harness.state_mut().session.history.undo.len();
    d.press(egui::Key::Backspace, egui::Modifiers::NONE);

    assert_eq!(d.all_clips(), clips, "clip stays");
    let after = d.clip(a);
    assert!(has(&after, "motion"), "Motion stays");
    assert!(!has(&after, "lumetri") && !has(&after, "transform"), "both added effects removed");
    assert_eq!(d.harness.state_mut().session.history.undo.len(), undo_before + 1, "multi-effect Delete is one undo step");

    // One Undo restores every deleted effect at once
    d.press(egui::Key::Z, CMD);
    let restored = d.clip(a);
    assert!(has(&restored, "lumetri") && has(&restored, "transform"), "one Undo restores both effects");
    assert_eq!(d.harness.state_mut().session.history.undo.len(), undo_before);
}

/// Clear from the Effect Controls context menu with multiple effects selected removes all
/// non-intrinsic effects in one atomic undo step.
#[test]
fn clear_context_menu_with_multiple_effects_selected_is_one_undo_step() {
    let mut d = Driver::demo();
    let a = d.harness.state_mut().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "lumetri"}));
    d.exec("effects.apply", json!({"clips": [a.0], "effect": "transform"}));
    d.exec("timeline.select", json!({"clips": [a.0]}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(4);
    for fx in ["motion", "opacity", "time_remap", "lumetri"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
    }
    d.frames(2);
    d.click_with("effectControls.effect.motion", egui::Modifiers::NONE);
    d.click_with("effectControls.effect.lumetri", CMD);
    d.click_with("effectControls.effect.transform", CMD);

    let undo_before = d.harness.state_mut().session.history.undo.len();
    d.ok("ui.click", json!({"id": "effectControls.effect.lumetri", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "effectControls.effect.lumetri.clear"}));
    d.frames(3);

    let after = d.clip(a);
    assert!(has(&after, "motion"), "Motion stays");
    assert!(!has(&after, "lumetri") && !has(&after, "transform"), "Clear removed both added effects");
    assert_eq!(d.harness.state_mut().session.history.undo.len(), undo_before + 1, "Clear is one undo step");

    d.press(egui::Key::Z, CMD);
    let restored = d.clip(a);
    assert!(has(&restored, "lumetri") && has(&restored, "transform"), "one Undo restores both effects");
    assert_eq!(d.harness.state_mut().session.history.undo.len(), undo_before);
}

/// Pasting copied effects via Cmd+V with no eligible clip selected (empty selection or track-kind
/// mismatch) leaves the timeline, revision, and undo history completely untouched.
#[test]
fn paste_with_no_eligible_target_leaves_timeline_untouched() {
    let mut d = Driver::demo();
    let _ = d.graded_clip_and_layer();
    d.press(egui::Key::C, CMD);

    // No clip selected
    d.exec("timeline.select", json!({"none": true}));
    d.focus("Timeline");
    d.frames(2);
    let snap = |d: &mut Driver| {
        let s = &d.harness.state_mut().session;
        (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len())
    };
    let before_empty = snap(&mut d);
    d.press(egui::Key::V, CMD);
    assert_eq!(snap(&mut d), before_empty, "Cmd+V with no selection leaves timeline untouched");

    // Only an audio clip selected for a copied video effect (linked selection off)
    let audio = d.harness.state_mut().session.active_sequence().unwrap().audio_tracks[0].items[0].id;
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [audio.0]}));
    d.focus("Timeline");
    d.frames(2);
    let before_mismatch = snap(&mut d);
    d.press(egui::Key::V, CMD);
    assert_eq!(snap(&mut d), before_mismatch, "Cmd+V with only an audio clip selected leaves timeline untouched");
}
