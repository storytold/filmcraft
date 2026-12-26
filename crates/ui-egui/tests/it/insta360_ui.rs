//! The Insta360 360° controls headless, on a session holding a camera recording: the Reframe
//! panel's preset chips and the monitor's 360 row drive the same clip; a drag on the Program
//! picture turns the camera and is one undo step (undo reverts it, redo re-applies it); the wheel
//! over the picture zooms the field of view; the 360 (equirect) view replaces the keyframe
//! navigators with Studio's hint and takes the picture's drag away; and with nothing selected the
//! panel and the row wait for a 360 clip.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use std::sync::Arc;

use crate::support::{Drive, Launch, builder, driver, painted_texts, save_settled_shot, with_shots};
use filmcraft_engine::Session;
use filmcraft_engine::project::{SequenceSettings, TrackKind};
use filmcraft_media::DemoScene;
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::json;

driver!(Driver);

/// A session holding a 360 recording on V1, the clip selected and the Reframe panel showing — as
/// a user who imported a camera file and opened the panel would have it. Returns the clip's id.
fn driver360() -> (Driver, u64) {
    let dir = super::media_ui::tmp_dir("insta360-ui");
    let insv = dir.join("VID_20260730_084643_00_001.insv");
    super::media_ui::make_movie(&insv, DemoScene::Aurora, 640, 320, 24);
    let mut s = Session::default();
    let imported = s.execute("file.import", json!({"paths": [insv.to_string_lossy().into_owned()]})).unwrap();
    let item = filmcraft_engine::project::ItemId(imported["items"][0].as_u64().unwrap());
    let rate = FrameRate::FPS_24;
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("360 Cut", SequenceSettings { width: 640, height: 360, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let mut v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
    for e in &mut v.effects {
        filmcraft_engine::project::resolve_auto_points(e, (640, 360), (640, 360));
    }
    let clip = v.id.0;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    let mut d = Driver::open(s, with_shots(builder()));
    // All Panels keeps Reframe docked in its own column beside Program; in the default Editing
    // workspace showing the panel would tab it over the Program monitor and hide its picture.
    d.ok("ui.set", json!({"workspace": "All Panels"}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.panel.show", json!({"panel": "Reframe"}));
    d.frames(3);
    (d, clip)
}

impl Driver {
    /// The clip's view as `clip.360Info` reports it: yaw, pitch, the field of view and the mode.
    fn view(&mut self, clip: u64) -> (f64, f64, f64, String) {
        let info = self.exec("clip.360Info", json!({"clip": clip}));
        let num = |key: &str| info[key].as_f64().unwrap();
        (num("yaw"), num("pitch"), num("fov"), info["mode"].as_str().unwrap_or_default().to_owned())
    }
    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }
    fn press_drag(&mut self, from: egui::Pos2, to: egui::Pos2, modifiers: egui::Modifiers) {
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(modifiers));
        self.harness.input_mut().events.push(egui::Event::PointerMoved(from));
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
        self.frames(1);
        for i in 1..=8 {
            self.harness.input_mut().events.push(egui::Event::ModifiersChanged(modifiers));
            self.harness.input_mut().events.push(egui::Event::PointerMoved(from.lerp(to, i as f32 / 8.0)));
            self.frames(1);
        }
    }
    fn release(&mut self, to: egui::Pos2, modifiers: egui::Modifiers) {
        self.harness.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
        self.frames(2);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }
    fn shot(&mut self, name: &str) {
        save_settled_shot(self, &format!("{name}.png"));
    }
    /// The center of the Program picture — the drag and the wheel run over it.
    fn picture_center(&mut self) -> egui::Pos2 {
        let rect = self.element_rect("program.picture").unwrap_or_else(|| panic!("the Program picture: {:?}", self.ids("program.")));
        center(rect)
    }
}

fn center(rect: [f64; 4]) -> egui::Pos2 {
    egui::pos2((rect[0] + rect[2] / 2.0) as f32, (rect[1] + rect[3] / 2.0) as f32)
}

/// The words drawn in the last frame.
fn shown_texts(d: &Driver) -> Vec<String> {
    painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect()
}

/// The preset chips set the view's exact angles, in the panel and in the monitor's row alike.
#[test]
fn the_preset_chips_set_the_views_angles() {
    let (mut d, clip) = driver360();
    assert!(d.has("reframe.preset.Back"), "the panel's chip");
    assert!(d.has("monitor.360.preset.Back"), "the row's chip: {:?}", d.ids("monitor."));
    d.click("reframe.preset.Back");
    let (yaw, pitch, fov, _) = d.view(clip);
    assert!((yaw - 180.0).abs() < 1e-6 && pitch.abs() < 1e-6 && (fov - 90.0).abs() < 1e-6, "Back: {yaw} {pitch} {fov}");
    // Natural View also calibrates the lens, as the engine's table says.
    d.click("reframe.preset.Natural View");
    let info = d.exec("clip.360Info", json!({"clip": clip}));
    assert!((info["fov"].as_f64().unwrap() - 75.0).abs() < 1e-6, "Natural View's FOV: {info}");
    assert!((info["calibMaxAngleDeg"].as_f64().unwrap() - 103.0).abs() < 1e-6, "Natural View's calibration: {info}");
    // The monitor row's chips write the same clip.
    d.click("monitor.360.preset.FPV");
    let (yaw, pitch, fov, _) = d.view(clip);
    assert!(yaw.abs() < 1e-6 && (pitch + 10.0).abs() < 1e-6 && (fov - 100.0).abs() < 1e-6, "FPV: {yaw} {pitch} {fov}");
    d.shot("insta360-reframe-panel");
}

/// A drag on the Program picture turns the camera — dragging moves the world with the pointer, so
/// a drag to the left pans the camera right — and the whole gesture is one undo step.
#[test]
fn a_drag_on_the_picture_turns_the_camera_in_one_undo_step() {
    let (mut d, clip) = driver360();
    let (yaw0, pitch0, fov0, _) = d.view(clip);
    let undo = d.undo_len();
    let from = d.picture_center();
    let to = from + egui::vec2(-140.0, 0.0);
    d.press_drag(from, to, egui::Modifiers::NONE);
    d.release(to, egui::Modifiers::NONE);
    let (yaw1, pitch1, fov1, _) = d.view(clip);
    assert!(yaw1 > yaw0 + 1.0, "the drag turned the camera: {yaw0} to {yaw1}");
    assert!((pitch1 - pitch0).abs() < 1e-6 && (fov1 - fov0).abs() < 1e-6, "only the yaw moved: {pitch0} {fov0} to {pitch1} {fov1}");
    assert_eq!(d.undo_len(), undo + 1, "the gesture is one undo step");
    d.shot("insta360-turned");
    d.exec("edit.undo", json!({}));
    d.frames(3);
    let (yaw2, ..) = d.view(clip);
    assert!((yaw2 - yaw0).abs() < 1e-6, "one undo reverts the view: {yaw0} to {yaw2}");
    d.exec("edit.redo", json!({}));
    d.frames(3);
    let (yaw3, ..) = d.view(clip);
    assert!((yaw3 - yaw1).abs() < 1e-6, "redo re-applies it: {yaw1} to {yaw3}");
}

/// The wheel over the picture zooms the field of view, one wheel gesture one undo step.
#[test]
fn the_wheel_over_the_picture_zooms_the_field_of_view() {
    let (mut d, clip) = driver360();
    let (_, _, fov0, _) = d.view(clip);
    let undo = d.undo_len();
    let at = d.picture_center();
    d.ok("ui.scroll", json!({"x": at.x, "y": at.y, "dy": -60.0}));
    d.frames(4);
    let (_, _, fov1, _) = d.view(clip);
    assert!((fov1 - fov0).abs() > 1.0, "the wheel zoomed: {fov0} to {fov1}");
    assert_eq!(d.undo_len(), undo + 1, "the wheel gesture is one undo step");
    d.exec("edit.undo", json!({}));
    d.frames(3);
    let (_, _, fov2, _) = d.view(clip);
    assert!((fov2 - fov0).abs() < 1e-6, "one undo reverts the zoom: {fov0} to {fov2}");
}

/// The 360 (equirect) view replaces both keyframe navigators with Studio's hint and takes the
/// picture's drag away; the viewfinder's own segments toggle back.
#[test]
fn the_360_view_hides_the_keyframe_controls_and_says_so() {
    let (mut d, clip) = driver360();
    // Flat: both navigators show. The navigator's automation key lands on its own part buttons
    // (`…keyframes.addKeyframe` and friends), so the prefix reads as the navigator's presence.
    assert!(!d.ids("reframe.keyframes.").is_empty(), "the panel's navigator: {:?}", d.ids("reframe."));
    assert!(!d.ids("monitor.360.keyframes.").is_empty(), "the row's navigator: {:?}", d.ids("monitor.360."));
    // The panel's Viewfinder segment for the 360 view.
    d.click("reframe.viewfinder.360");
    let (_, _, _, mode) = d.view(clip);
    assert_eq!(mode, "equirect", "the mode changed");
    assert!(d.ids("reframe.keyframes.").is_empty() && d.ids("monitor.360.keyframes.").is_empty(), "the navigators gave way to the hint");
    let texts = shown_texts(&d);
    assert!(texts.iter().any(|t| t.contains("Keyframes are hidden") || t.contains("скрыты")), "the hint shows in some language: {texts:?}");
    d.shot("insta360-360-view");
    // In the 360 view the picture is no longer the camera's view: a drag leaves it alone.
    let (yaw0, ..) = d.view(clip);
    let from = d.picture_center();
    let to = from + egui::vec2(-140.0, 0.0);
    d.press_drag(from, to, egui::Modifiers::NONE);
    d.release(to, egui::Modifiers::NONE);
    let (yaw1, ..) = d.view(clip);
    assert!((yaw1 - yaw0).abs() < 1e-6, "the drag turned nothing: {yaw0} to {yaw1}");
    // The monitor row's own toggle goes back to Flat.
    d.click("monitor.360.viewfinder.flat");
    let (_, _, _, mode) = d.view(clip);
    assert_eq!(mode, "flat");
    assert!(!d.ids("reframe.keyframes.").is_empty() && !d.ids("monitor.360.keyframes.").is_empty(), "the navigators are back");
}

/// With nothing selected the panel and the row wait for a 360 clip.
#[test]
fn the_panel_and_the_row_wait_for_a_360_selection() {
    let (mut d, _clip) = driver360();
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(3);
    assert!(d.ids("reframe.").is_empty(), "the panel shows only its invitation");
    assert!(d.ids("monitor.360.").is_empty(), "the row is gone");
    let texts = shown_texts(&d);
    assert!(texts.iter().any(|t| t.contains("360 clip") || t.contains("360-клип")), "the invitation shows in some language: {texts:?}");
    d.shot("insta360-empty-state");
}
