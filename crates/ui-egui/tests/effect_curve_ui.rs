//! Curve rows in Effect Controls open the same editable graph as Color Grading.

use filmcraft_project::ClipId;
use serde_json::json;
#[path = "it/support.rs"]
mod support;
use support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls};

driver!(Driver);

impl Driver {
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.frames(2);
        self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"))
    }

    fn curve(&self, clip: u64, param: &str) -> Vec<[f32; 2]> {
        self.harness
            .state()
            .session
            .active_sequence()
            .unwrap()
            .find_item(ClipId(clip))
            .unwrap()
            .1
            .effect("lumetri")
            .unwrap()
            .param(param)
            .unwrap()
            .value
            .as_curve()
            .unwrap()
            .to_vec()
    }
}

#[test]
fn effect_controls_curve_edits_preserve_other_points_and_undo() {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1100.0)));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["video"][0]["items"][0]["clip"].as_u64().expect("demo clip");
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "lumetri"}));
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(3);
    let index =
        d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    let fine = [0.2344_f32, 0.7654_f32];
    d.exec("effects.setParam", json!({"clip": clip, "effect": index, "param": "curve_luma", "value": [[0.0, 0.0], fine, [1.0, 1.0]]}));
    let before = d.curve(clip, "curve_luma");
    let neighboring = d.curve(clip, "curve_red");
    let open = "effectControls.lumetri.curve_luma.open";
    reveal_in_effect_controls(&mut d, open, Driver::rect);
    d.ok("ui.click", json!({"id": open}));
    d.frames(3);
    let r = d.rect("effectControls.lumetri.curve_luma.graph");
    let (x, y) = (r[0] + r[2] * 0.75, r[1] + r[3] * 0.25);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y + r[3] * 0.1}, "steps": 6}));
    d.frames(3);
    let edited = d.curve(clip, "curve_luma");
    assert_ne!(edited, before);
    assert_eq!(d.curve(clip, "curve_red"), neighboring, "another channel is unchanged");
    assert!(edited.contains(&fine), "untouched point retains its stored precision");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.curve(clip, "curve_luma"), before);
    d.exec("edit.redo", json!({}));
    assert_eq!(d.curve(clip, "curve_luma"), edited);
    assert_eq!(d.curve(clip, "curve_red"), neighboring);
}
