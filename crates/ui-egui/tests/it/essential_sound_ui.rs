//! Headless UI test of the Essential Sound panel: the real `FilmcraftApp` under `egui_kittest`,
//! driven by automation id and by frame-by-frame pointer drags.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `essential-sound-*.png` there; without it no GPU is needed.

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    /// Press on `id` at fraction `fx` of its width, move to fraction `tx` over several frames, release.
    fn drag_x(&mut self, id: &str, fx: f32, tx: f32, steps: usize) {
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        let mut p = egui::pos2(r[0] + r[2] * fx, r[1] + r[3] / 2.0);
        let push = |d: &mut Self, e: egui::Event| d.harness.input_mut().events.push(e);
        push(self, egui::Event::PointerMoved(p));
        self.frames(1);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        self.frames(1);
        for _ in 0..steps {
            p.x += r[2] * (tx - fx) / steps as f32;
            push(self, egui::Event::PointerMoved(p));
            self.frames(1);
        }
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        self.frames(2);
    }
}

/// A click on a list row applies its preset, a click a screen reader asks for in a pass with a key press included. An
/// arrow key moves through the list and applies nothing.
#[test]
fn presets_apply_on_a_click_and_not_on_an_arrow_key() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.frames(3);
    d.click("essentialSound.tab.Browse");
    d.frames(2);
    let row = |name: &str| format!("essentialSound.browse.Dialogue.{name}");
    let state = |d: &mut Driver| {
        d.frames(3);
        let undo = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        (es(d, clip)["settings"]["preset"].as_str().unwrap_or_default().to_owned(), undo)
    };
    let arrow = || egui::Event::Key { key: egui::Key::ArrowDown, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    let selected = |d: &mut Driver, name: &str| d.find_element(&row(name)).is_some_and(|e| e["selected"] == true);

    let (_, undo) = state(&mut d);
    d.click(&row("(Default)"));
    assert_eq!(state(&mut d), ("(Default)".to_owned(), undo + 1), "a click applies the preset");

    d.harness.input_mut().events.push(arrow());
    assert_eq!(state(&mut d), ("(Default)".to_owned(), undo + 1), "an arrow key applies nothing");
    assert!(selected(&mut d, "Balanced Voice"), "the arrow key moved to the next preset");

    let click = d.requested_click(&row("Podcast Voice"));
    d.harness.input_mut().events.extend([arrow(), click]);
    assert_eq!(state(&mut d), ("Podcast Voice".to_owned(), undo + 2), "the click applies its preset and the arrow key applies none");
}

fn es(d: &mut Driver, clip: u64) -> Value {
    d.exec("essentialSound.inspect", json!({"clips": [clip]}))["clips"][0].clone()
}

#[test]
fn essential_sound_panel_by_id_and_by_drag() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let dialogue = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    let music = seq["audio"][1]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [dialogue]}));
    d.frames(3);
    for kind in ["Dialogue", "Music", "SFX", "Ambience"] {
        assert!(d.element(&format!("essentialSound.type.{kind}")).is_some());
    }
    assert!(d.ids("essentialSound.section.").is_empty());
    assert!(d.element("essentialSound.volume.on").is_none());
    assert!(d.element("essentialSound.mute").is_none());

    d.click("essentialSound.type.Dialogue");
    d.frames(2);
    for section in ["Loudness", "Repair", "Clarity", "Creative"] {
        assert!(!d.ids(&format!("essentialSound.section.{section}")).is_empty(), "{section}");
    }
    assert!(d.element("essentialSound.volume.on").is_some());
    assert!(d.element("essentialSound.mute").is_some());

    d.click("essentialSound.repair.noise.on");
    let before = es(&mut d, dialogue)["settings"]["repair"]["noise"]["amount"].as_f64().unwrap();
    let undo = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    d.drag_x("essentialSound.repair.noise.amount", 0.5, 0.9, 6);
    let after = es(&mut d, dialogue)["settings"]["repair"]["noise"]["amount"].as_f64().unwrap();
    assert!(after > before, "noise reduction: {before} -> {after}");
    assert_eq!(d.exec("history.list", json!({}))["undo"].as_array().unwrap().len(), undo + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(es(&mut d, dialogue)["settings"]["repair"]["noise"]["amount"].as_f64().unwrap(), before);

    d.click("essentialSound.section.Repair.toggle");
    let clip = es(&mut d, dialogue);
    assert_eq!(clip["settings"]["repair"]["enabled"], false);
    assert!(clip["effects"].as_array().unwrap().iter().any(|e| e["effect"] == "denoise" && e["enabled"] == false));

    d.exec("timeline.select", json!({"clips": [music]}));
    d.frames(2);
    d.click("essentialSound.type.Music");
    d.frames(2);
    assert!(!d.ids("essentialSound.section.Ducking").is_empty());
}

/// A selection of clips of different audio types says so and asks for one type, where an untyped selection is only
/// asked for a type.
#[test]
fn a_mixed_selection_asks_for_one_type_to_edit_the_clips_together() {
    const UNTYPED: &str = "Assign an audio type to the selection:";
    const MIXED: &str = "The selected clips have different audio types. Assign one type to edit them together.";
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let dialogue = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    let music = seq["audio"][1]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [dialogue]}));
    d.frames(3);
    assert!(d.harness.query_by_label(UNTYPED).is_some(), "an untyped clip is asked for a type");
    d.click("essentialSound.type.Dialogue");
    d.frames(2);
    d.exec("timeline.select", json!({"clips": [dialogue, music]}));
    d.frames(3);
    assert!(d.harness.query_by_label(MIXED).is_some(), "a dialogue clip and an untyped clip are of different types");
    assert!(d.harness.query_by_label(UNTYPED).is_none(), "and the untyped prompt gives way"); // the Clip Volume and Mute footer shows for a selection holding a typed clip, whichever clip comes first
    for clips in [[dialogue, music], [music, dialogue]] {
        d.exec("timeline.select", json!({"clips": clips}));
        d.frames(3);
        assert!(d.element("essentialSound.mute").is_some(), "the footer shows for {clips:?}");
    }
}

/// Each click of a standalone control is its own undo step: Mute on, then off, and one Undo
/// brings back the muted state.
#[test]
fn each_click_of_mute_is_its_own_undo_step() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let dialogue = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [dialogue]}));
    d.frames(3);
    d.click("essentialSound.type.Dialogue");
    d.frames(2);
    let muted = |d: &mut Driver| es(d, dialogue)["settings"]["mute"].as_bool().unwrap();
    assert!(!muted(&mut d));
    d.click("essentialSound.mute");
    d.frames(2);
    assert!(muted(&mut d));
    d.click("essentialSound.mute");
    d.frames(2);
    assert!(!muted(&mut d));
    d.exec("edit.undo", json!({}));
    assert!(muted(&mut d), "one Undo takes back only the second click");
}

#[test]
fn the_hum_frequency_and_speech_tone_choices_answer_to_ids() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let dialogue = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [dialogue]}));
    d.exec("essentialSound.setType", json!({"type": "dialogue"}));
    d.exec("essentialSound.set", json!({"values": {"repair.dehum.on": true, "clarity.enhance.on": true}}));
    d.frames(3);
    // each pair starts with the choice the clip does not hold
    for (key, setting, choices) in [("repair.humHz", "hum_hz", [0, 1]), ("clarity.enhanceTone", "enhance_tone", [1, 0])] {
        let section = key.split('.').next().unwrap();
        for choice in choices {
            let before = es(&mut d, dialogue)["settings"][section][setting].clone();
            d.click(&format!("essentialSound.{key}.{choice}"));
            d.frames(2);
            assert_ne!(es(&mut d, dialogue)["settings"][section][setting], before, "{key}.{choice} picks its choice");
        }
    }
}
