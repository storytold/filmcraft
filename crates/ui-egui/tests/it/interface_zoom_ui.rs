//! Headless UI tests of the interface zoom (#2253).

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 60.0))
    }
    /// One key press with `modifiers`, as the window reports it.
    fn press(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        let events = &mut self.harness.input_mut().events;
        events.push(egui::Event::ModifiersChanged(modifiers));
        for pressed in [true, false] {
            events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
        }
        events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(3);
    }
}

/// #2253: with the Timeline focused, Ctrl+= and Ctrl+- are its track-height keys, but Ctrl+Plus
/// (the `+` key, or Shift+=) fell through to egui and scaled the whole interface, which the taken
/// Ctrl+- and Ctrl+0 could not undo. `+` now goes where `=` goes, and View ▸ Reset Interface Zoom
/// gives the configured scale back.
#[test]
fn ctrl_plus_does_what_ctrl_equals_does_and_the_interface_zoom_can_be_reset() {
    let mut d = Driver::demo();
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.click(&format!("timeline.clip.{clip}"));
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Timeline);
    let zoom = d.harness.ctx.zoom_factor();
    let height = d.app().ui.timeline.video_track_h;
    d.press(egui::Key::Plus, egui::Modifiers::COMMAND);
    assert_eq!(d.harness.ctx.zoom_factor(), zoom, "the interface keeps its scale");
    assert!(d.app().ui.timeline.video_track_h > height, "Ctrl+Plus makes the video tracks taller, as Ctrl+= does");

    // however it got scaled, View ▸ Reset Interface Zoom brings it back
    d.harness.ctx.set_zoom_factor(1.75);
    d.frames(2);
    assert_eq!(d.harness.ctx.zoom_factor(), 1.75);
    let r = d.ok("ui.menu.invoke", json!({"id": "view.resetInterfaceZoom"}));
    assert_eq!(r["zoom"], json!(1.0), "the reply says the zoom it set: {r}");
    d.frames(2);
    assert_eq!(d.harness.ctx.zoom_factor(), 1.0);
}

/// The interface zoom steps are registered View commands, not keys read past the dispatcher, so the
/// automation interface and the menu step the interface as the keys do.
#[test]
fn the_interface_zoom_steps_are_view_commands() {
    let mut d = Driver::demo();
    let start = d.harness.ctx.zoom_factor();
    d.ok("ui.menu.invoke", json!({"id": "view.interfaceZoomIn"}));
    d.frames(2);
    let larger = d.harness.ctx.zoom_factor();
    assert!(larger > start, "Increase Interface Zoom scales the interface up");
    d.ok("ui.menu.invoke", json!({"id": "view.interfaceZoomOut"}));
    d.frames(2);
    assert!(d.harness.ctx.zoom_factor() < larger, "Decrease Interface Zoom scales it back down");
}

/// The Timeline's waveforms are drawn in device pixels, not points: on a display with two pixels a
/// point their columns are half a point wide.
#[test]
fn timeline_waveforms_have_one_column_per_device_pixel() {
    let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0).with_pixels_per_point(2.0));
    let clip = d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let id = format!("timeline.clip.{clip}");
    let elements = d.ok("ui.elements", json!({"prefix": id}));
    let rect: Vec<f32> = elements.as_array().unwrap().iter().find(|e| e["id"] == id.as_str()).unwrap()["rect"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap() as f32)
        .collect();
    let clip = egui::Rect::from_min_size(egui::pos2(rect[0], rect[1]), egui::vec2(rect[2], rect[3])).expand(1.0);
    // a waveform is an untextured mesh of rectangles inside its clip
    let narrowest = |d: &Driver| {
        let column = |s: &egui::Shape| match s {
            egui::Shape::Mesh(mesh) if mesh.texture_id == egui::TextureId::default() && clip.contains_rect(mesh.calc_bounds()) => mesh
                .vertices
                .chunks(4)
                .map(|quad| quad.iter().map(|v| v.pos.x).fold(f32::MIN, f32::max) - quad.iter().map(|v| v.pos.x).fold(f32::MAX, f32::min))
                .reduce(f32::min),
            _ => None,
        };
        d.harness.output().shapes.iter().filter_map(|c| column(&c.shape)).reduce(f32::min)
    };
    d.wait_until("the audio clip's waveform", |d| narrowest(d).is_some());
    assert_eq!(narrowest(&d), Some(0.5), "one device pixel a column");
}
