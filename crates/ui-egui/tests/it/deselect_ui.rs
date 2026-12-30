//! Clicking empty space deselects, consistently (#683): a text layer being edited when another
//! panel is clicked, and the Program monitor's empty space around the picture (graphic layers,
//! masks).

use crate::support::{Drive, Launch, driver};
use filmcraft_ui_egui::state::GfxEdit;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
    fn click_at(&mut self, x: f64, y: f64) {
        self.ok("ui.click", json!({"x": x, "y": y}));
        self.frames(3);
    }
}

/// A text layer being edited stops being edited when another panel is clicked (its keys went into
/// the text before, #227); working in Properties, which styles the text, keeps the edit.
#[test]
fn clicking_another_panel_ends_text_editing() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let at = seq["playhead"].as_i64().unwrap();
    let clip = d.exec("graphics.newText", json!({"text": "Title", "time": at}))["clip"].as_u64().unwrap();
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    let edit = |d: &mut Driver| {
        d.app().ui.gfx_edit = Some(GfxEdit { clip, layer: 0, caret: 0, anchor: 0, ..Default::default() });
        d.app().ui.focused = filmcraft_ui_egui::dock::PanelKind::Program;
        d.frames(3);
    };
    edit(&mut d);
    assert!(d.app().ui.gfx_edit.is_some());
    let props = d.rect("panel.Properties");
    d.click_at(props[0] + props[2] / 2.0, props[1] + props[3] - 10.0);
    assert!(d.app().ui.gfx_edit.is_some(), "a click in Properties keeps the edit");
    let tl = d.rect("timeline.tracks");
    d.click_at(tl[0] + tl[2] / 2.0, tl[1] + tl[3] - 6.0);
    assert!(d.app().ui.gfx_edit.is_none(), "a click in the Timeline ends it");
}

/// A click on the Program monitor around the picture lets go of the selected graphic layer and
/// mask; so does a click on the picture's empty space.
#[test]
fn empty_monitor_space_deselects_layers_and_masks() {
    let mut d = Driver::demo();
    // a window tall enough to leave empty space around the picture
    d.harness.set_size(egui::vec2(1600.0, 1200.0));
    d.frames(4);
    let pic = d.rect("program.picture");
    let panel = d.rect("panel.Program");
    // the empty space beside or above the picture, a few points away from it
    let outside = if pic[0] - panel[0] > 20.0 { (pic[0] - 8.0, pic[1] + pic[3] / 2.0) } else { (pic[0] + pic[2] / 2.0, pic[1] + pic[3] + 8.0) };
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["video"][0]["items"][0]["clip"].as_u64().unwrap();
    // a graphic layer
    let at = seq["playhead"].as_i64().unwrap();
    let gclip = d.exec("graphics.newText", json!({"text": "Title", "time": at}))["clip"].as_u64().unwrap();
    d.exec("graphics.selectLayer", json!({"clip": gclip, "layers": [0]}));
    d.frames(2);
    assert!(!d.app().session.state.graphic_layers.is_empty());
    d.click_at(outside.0, outside.1);
    assert!(d.app().session.state.graphic_layers.is_empty(), "a click around the picture deselects the layer");
    // a mask: around the picture, and on the picture's empty space
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"}));
    let fx = {
        let s = &d.harness.state().session;
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1;
        it.effects.iter().position(|e| e.effect == "gaussian_blur").unwrap()
    };
    d.exec("masks.add", json!({"clip": clip, "effect": fx, "shape": "ellipse"}));
    for (x, y) in [outside, (pic[0] + 6.0, pic[1] + 6.0)] {
        d.exec("masks.select", json!({"clip": clip, "effect": fx, "mask": 0}));
        d.frames(2);
        d.click_at(x, y);
        assert!(d.app().session.state.selected_mask.is_none(), "a click at ({x}, {y}) deselects the mask");
    }
}
