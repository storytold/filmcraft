//! Typing into the value fields of Effect Controls and Properties: every number is typed the same way, whatever it
//! measures. The real `FilmcraftApp` under `egui_kittest` with the demo project, the press held for a few frames as a
//! hand holds it.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls, reveal_in_panel, save_shot, with_shots};
use filmcraft_project::ClipId;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The value of `param` of `effect` on `clip`.
    fn value(&self, clip: u64, effect: &str, param: &str) -> f64 {
        let seq = self.harness.state().session.active_sequence().expect("sequence");
        let (_, it) = seq.find_item(ClipId(clip)).expect("clip");
        it.effect(effect).and_then(|e| e.param(param)).and_then(|p| p.value.as_f64()).unwrap_or(f64::NAN)
    }

    /// A press on the middle of `field` held for a few frames, then released, as a hand does it.
    fn press(&mut self, field: &str) {
        self.frames(2);
        let at = self.expect_rect(field);
        let pos = egui::pos2((at[0] + at[2] / 2.0) as f32, (at[1] + at[3] / 2.0) as f32);
        for pressed in [true, false] {
            crate::support::step(&mut self.harness, |raw| {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
            });
            self.frames(6);
        }
    }
}

/// The Scale of the text layer of the graphic `clip`.
fn graphic_scale(d: &Driver, clip: u64) -> f64 {
    let seq = d.harness.state().session.active_sequence().expect("sequence");
    let (_, it) = seq.find_item(ClipId(clip)).expect("clip");
    let layer = it.effects.iter().find(|e| e.effect == "graphic_text").expect("a text layer");
    layer.param("scale").map(|p| p.value_at(filmcraft_time::Tick::ZERO)).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
}

/// Every value is typed the same way, whatever it measures and whichever panel shows it (Scale did not take typing
/// as the audio Level did). After a press on the value a typed number replaces it, and text that
/// starts with + * / works on the value that was there. A press held a few frames used to leave the old number
/// unselected, so "50" typed on a Scale of 100 read "100.050", while "-6" on a Level of 0 read "0.0-6" and seemed right.
#[test]
fn a_number_typed_after_a_press_replaces_the_value_in_every_field() {
    for (panel, field, effect, param, audio, negative) in [
        ("EffectControls", "effectControls.volume.level", "volume", "level", true, true),
        ("Properties", "properties.volume.level.value", "volume", "level", true, true),
        ("EffectControls", "effectControls.motion.scale", "motion", "scale", false, false),
        ("Properties", "properties.motion.scale.value", "motion", "scale", false, false),
        ("EffectControls", "effectControls.motion.rotation", "motion", "rotation", false, true),
        ("Properties", "properties.motion.rotation.value", "motion", "rotation", false, true),
        ("EffectControls", "effectControls.opacity.opacity", "opacity", "opacity", false, false),
        ("Properties", "properties.opacity.opacity.value", "opacity", "opacity", false, false),
    ] {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let seq = d.exec("sequence.inspect", json!({}));
        let video = &seq["video"][0]["items"][0];
        let linked = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == video["link"]).expect("linked audio").clone();
        let clip = if audio { linked["clip"].as_u64().unwrap() } else { video["clip"].as_u64().unwrap() };
        d.ok("ui.panel.show", json!({"panel": panel}));
        d.exec("timeline.select", json!({"clips": [clip]}));
        d.frames(3);
        if panel == "EffectControls" {
            reveal_in_effect_controls(&mut d, field, |d, id| d.expect_rect(id));
        } else {
            reveal_in_panel(&mut d, field);
        }
        let typed = [("12", 12.0), ("+3", 9.0), ("*2", 12.0), ("/3", 2.0), ("-3", -3.0)];
        for (typed, want) in typed.into_iter().filter(|(typed, _)| negative || !typed.starts_with('-')) {
            d.exec("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": 6.0}));
            d.frames(3);
            d.press(field);
            assert!(d.harness.ctx.text_edit_focused(), "{field}: the press starts an edit");
            if typed == "12" && param == "scale" {
                save_shot(&mut d, 10, &format!("number-typing-{panel}-scale-pressed.png"));
            }
            d.ok("ui.type", json!({"text": typed}));
            d.ok("ui.key", json!({"key": "Enter"}));
            d.frames(3);
            let now = d.value(clip, effect, param);
            assert!((now - want).abs() < 1e-6, "{field}: 6 then \"{typed}\" is {want}, not {now}");
        }
    }
}

/// The Scale of a graphic is typed as the Level of a clip is: a number typed after a press replaces it, and its edit
/// starts from the number alone, so text typed after the number is a sum, as "-6.0+2" is on a Level.
#[test]
fn the_scale_of_a_graphic_is_typed_like_the_level_of_a_clip() {
    const FIELD: &str = "graphics.prop.scale";
    let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
    let clip = d.exec("graphics.newText", json!({"text": "Hi"}))["clip"].as_u64().expect("graphic clip");
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    reveal_in_panel(&mut d, FIELD);
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"scale": 80}}));
    d.frames(3);
    d.press(FIELD);
    save_shot(&mut d, 10, "number-typing-graphic-scale-pressed.png");
    d.ok("ui.type", json!({"text": "50"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!((graphic_scale(&d, clip) - 50.0).abs() < 1e-6, "\"50\" typed after a press replaces the 80: {}", graphic_scale(&d, clip));
    d.press(FIELD);
    // The caret to the end of the number: the whole text is no longer selected, and typing goes after it.
    d.ok("ui.key", json!({"key": "End"}));
    d.ok("ui.type", json!({"text": "+10"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!((graphic_scale(&d, clip) - 60.0).abs() < 1e-6, "\"+10\" typed after the 50 is 60: {}", graphic_scale(&d, clip));
}
