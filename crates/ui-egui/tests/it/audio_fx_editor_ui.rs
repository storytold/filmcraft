//! Headless UI tests of the Clip / Track Fx Editor windows (Parametric Equalizer, Graphic
//! Equalizer, Multiband Compressor, Dynamics): opened from Effect Controls ("Custom Setup ▸
//! Edit…") and from a mixer effect slot, driven by automation id and by pointer drags.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also write PNGs of the windows (`fx-editor-*.png`).

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag_by, save_snapshot, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
    /// Press on `id`, move by (dx, dy) over several frames, release.
    fn drag(&mut self, id: &str, dx: f32, dy: f32, steps: usize) {
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        pointer_drag_by(self, egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0), dx, dy, steps, 3);
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("{name}.png"));
    }

    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }

    /// Audio clip on A1 (id) with `effect` applied and selected; Effect Controls showing it.
    fn audio_clip_with(&mut self, effect: &str) -> u64 {
        self.ok("ui.set", json!({"workspace": "Effects"}));
        let seq = self.exec("sequence.inspect", json!({}));
        let clip = &seq["audio"][0]["items"][0];
        let (id, start) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap());
        self.exec("playhead.set", json!({"time": start}));
        // only the audio clip (Effect Controls prefers a linked video clip)
        self.exec("sequence.linkedSelection", json!({"on": false}));
        self.exec("timeline.select", json!({"clips": [id]}));
        self.exec("effects.apply", json!({"clips": [id], "effect": effect}));
        self.frames(3);
        // fold the fixed effects so the applied one's rows are on screen
        for fx in ["volume", "channel_volume", "panner"] {
            self.click(&format!("effectControls.effect.{fx}.twirl"));
        }
        id
    }

    fn clip_param(&mut self, clip: u64, effect: &str, param: &str) -> Value {
        let seq = self.exec("sequence.inspect", json!({}));
        let items = seq["audio"][0]["items"].as_array().unwrap().clone();
        let it = items.iter().find(|i| i["clip"] == clip).unwrap().clone();
        let fx = it["effects"].as_array().unwrap().iter().find(|e| e["effect"] == effect).unwrap().clone();
        fx["params"][param]["value"].clone()
    }
}

/// A parameter value from `sequence.inspect` (`"Float(3.5)"`, `"Bool(true)"`) or
/// `mixer.inspect` (plain JSON).
fn num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim_start_matches("Float(").trim_start_matches("Choice(").trim_end_matches(')').parse().ok()))
        .unwrap_or(f64::NAN)
}

fn truthy(v: &Value) -> bool {
    v.as_bool().unwrap_or(false) || v.as_str() == Some("Bool(true)")
}

#[test]
fn compressor_band_disclosure_keeps_its_keyboard_focus_and_other_groups() {
    use egui_kittest::kittest::{By, Queryable as _};

    let mut d = Driver::demo();
    d.audio_clip_with("multiband_compressor");
    let disclosure = || By::new().predicate(|n| n.author_id() == Some("effectControls.multiband_compressor.group.xo1.twirl"));
    d.harness.get(disclosure()).focus();
    d.frames(2);
    let undo = d.undo_len();
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(d.harness.get(disclosure()).is_focused());
    assert!(d.element("effectControls.multiband_compressor.xo1").is_none());
    assert!(d.harness.query_all_by_label("Attack (Band 1)").next().is_some());
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(d.element("effectControls.multiband_compressor.xo1").is_some());
    assert_eq!(d.undo_len(), undo);
}

#[test]
fn parametric_eq_editor_from_effect_controls() {
    let mut d = Driver::demo();
    let clip = d.audio_clip_with("parametric_eq");
    d.click("effectControls.effect.parametric_eq.edit");
    d.frames(3);
    let ids = d.ids("fxEditor.parametric_eq.");
    for id in ["plot", "node.hp", "node.low", "node.mid", "node.lp", "toggle.hp_on", "param.master_gain", "close"] {
        assert!(ids.iter().any(|i| *i == format!("fxEditor.parametric_eq.{id}")), "{id} missing from {ids:?}");
    }
    // band toggle by id
    d.click("fxEditor.parametric_eq.toggle.hp_on");
    assert!(truthy(&d.clip_param(clip, "parametric_eq", "hp_on")));
    // dragging band 3 up boosts it — one undo step for the whole drag
    let undo0 = d.undo_len();
    d.drag("fxEditor.parametric_eq.node.mid", 0.0, -60.0, 6);
    let g = num(&d.clip_param(clip, "parametric_eq", "mid_gain"));
    assert!(g > 3.0, "mid gain after drag: {g}");
    assert_eq!(d.undo_len(), undo0 + 1, "frequency and gain share one gesture");
    // the node follows the pointer to the end of a drag over many frames: the band's rounding of the dragged value to
    // whole hertz and tenths of a decibel does not end the drag after its first step
    let before = d.element("fxEditor.parametric_eq.node.mid").expect("node");
    d.drag("fxEditor.parametric_eq.node.mid", 0.0, 30.0, 12);
    d.frames(2);
    let after = d.element("fxEditor.parametric_eq.node.mid").expect("node");
    let target = before[1] + before[3] / 2.0 + 30.0;
    assert!((after[1] + after[3] / 2.0 - target).abs() <= after[3] / 2.0, "the node ends under the pointer: {after:?}, pointer at y {target}");
    d.snapshot("fx-editor-parametric-eq");
    d.click("fxEditor.parametric_eq.close");
    assert!(d.ids("fxEditor.parametric_eq.").is_empty(), "window closed");
}

/// The graphic equaliser's bands stand on an even pitch that spans its plot, as production's did, rather than each
/// column taking its label's width and bunching at the start.
#[test]
fn graphic_eq_bands_span_the_plot_on_an_even_pitch() {
    let mut d = Driver::demo();
    d.audio_clip_with("graphic_eq");
    d.click("effectControls.effect.graphic_eq.edit");
    d.frames(3);
    let plot = d.element("fxEditor.graphic_eq.plot").expect("the plot");
    let centres: Vec<f32> = (1..=10)
        .map(|band| {
            let r = d.element(&format!("fxEditor.graphic_eq.param.b{band}")).unwrap_or_else(|| panic!("band {band}"));
            r[0] + r[2] / 2.0
        })
        .collect();
    let pitches: Vec<f32> = centres.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let (least, most) = pitches.iter().fold((f32::INFINITY, 0.0f32), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    assert!(most - least <= 1.5, "the bands stand on an even pitch: {pitches:?}");
    let span = centres[9] - centres[0];
    assert!(span > 0.8 * plot[2], "the bands span the plot's width {}: {span} from {centres:?}", plot[2]);
}

#[test]
fn track_fx_editor_from_the_mixer_slot() {
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "multiband_compressor"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.edit");
    d.frames(3);
    let ids = d.ids("fxEditor.multiband_compressor.");
    for id in ["xo.thumb.0", "xo.thumb.1", "xo.thumb.2", "curve.1", "curve.4", "toggle.b2_solo", "param.b3_threshold", "toggle.lim_on"] {
        assert!(ids.iter().any(|i| *i == format!("fxEditor.multiband_compressor.{id}")), "{id} missing from {ids:?}");
    }
    d.click("fxEditor.multiband_compressor.toggle.b2_solo");
    let m = d.exec("mixer.inspect", json!({}));
    let a1 = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == "A1").unwrap().clone();
    assert!(truthy(&a1["inserts"][0]["params"]["b2_solo"]), "solo set on the insert: {a1}");
    // dragging the mid crossover to the right raises it
    d.drag("fxEditor.multiband_compressor.xo.thumb.1", 60.0, 0.0, 5);
    let m = d.exec("mixer.inspect", json!({}));
    let a1 = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == "A1").unwrap().clone();
    let xo2 = num(&a1["inserts"][0]["params"]["xo2"]);
    assert!(xo2 > 2200.0, "crossover after drag: {xo2} ({a1})");
    // #2404 review: a graphical editor's edits go through the lane too: with the crossover's lane
    // automated and read, the drag writes a keyframe at the playhead instead of a static value the
    // automation overrides
    d.exec("mixer.setKeyframe", json!({"strip": "A1", "lane": "fx.0.xo2", "time": 0, "value": 2000.0}));
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Read"}));
    d.frames(3);
    let at_playhead = |d: &mut Driver| {
        let s = &d.harness.state().session;
        s.active_sequence().unwrap().audio_tracks[0].lane_value("fx.0.xo2", s.playhead())
    };
    assert!((at_playhead(&mut d) - 2000.0).abs() < 1e-6);
    d.drag("fxEditor.multiband_compressor.xo.thumb.1", 60.0, 0.0, 5);
    assert!(at_playhead(&mut d) > 2000.0, "the automation at the playhead follows the drag: {}", at_playhead(&mut d));
    d.snapshot("fx-editor-multiband");
}

/// #1758: an insert without a graphical editor (Highpass) still opens the Track Fx Editor, with a
/// control per parameter that edits the insert.
#[test]
fn any_mixer_insert_can_be_edited() {
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.edit");
    d.frames(3);
    let ids = d.ids("fxEditor.highpass.");
    assert!(ids.iter().any(|i| i == "fxEditor.highpass.param.cutoff"), "{ids:?}");
    // a tool window beside the edit, as production's: opening it puts the keyboard focus on none of its fields
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    let focus: Vec<&str> = focus.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    assert!(!focus.iter().any(|id| id.starts_with("fxEditor.")), "the editor opens with nothing in it focused: {focus:?}");
    let cutoff = |d: &mut Driver| {
        let m = d.exec("mixer.inspect", json!({}));
        let a1 = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == "A1").unwrap().clone();
        num(&a1["inserts"][0]["params"]["cutoff"])
    };
    let before = cutoff(&mut d);
    d.drag("fxEditor.highpass.param.cutoff", 80.0, 0.0, 5);
    let after = cutoff(&mut d);
    assert!(after > before, "cutoff {before} -> {after}");
    // an automated lane read by the strip: the edit writes a keyframe at the playhead, so it is heard
    d.exec("mixer.setKeyframe", json!({"strip": "A1", "lane": "fx.0.cutoff", "time": 0, "value": 100.0}));
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Read"}));
    d.frames(3);
    let at_playhead = |d: &mut Driver| {
        let s = &d.harness.state().session;
        s.active_sequence().unwrap().audio_tracks[0].lane_value("fx.0.cutoff", s.playhead())
    };
    assert!((at_playhead(&mut d) - 100.0).abs() < 1e-6);
    d.drag("fxEditor.highpass.param.cutoff", 60.0, 0.0, 5);
    assert!(at_playhead(&mut d) > 100.0, "the automation at the playhead follows the edit: {}", at_playhead(&mut d));
    d.click("fxEditor.highpass.close");
    assert!(d.ids("fxEditor.highpass.").is_empty(), "window closed");
}

#[test]
fn an_open_editor_closes_when_its_effect_goes_away() {
    let mut d = Driver::demo();
    let clip = d.audio_clip_with("parametric_eq");
    d.click("effectControls.effect.parametric_eq.edit");
    d.frames(3);
    assert!(!d.ids("fxEditor.").is_empty());
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["audio"][0]["items"].as_array().unwrap();
    let item = items.iter().find(|item| item["clip"] == clip).unwrap();
    let index = item["effects"].as_array().unwrap().iter().position(|effect| effect["effect"] == "parametric_eq").unwrap();
    d.exec("effects.remove", json!({"clip": clip, "index": index}));
    d.frames(3);
    assert!(d.ids("fxEditor.").is_empty(), "the editor closes when its effect is removed");

    let mut d = Driver::demo();
    let clip = d.audio_clip_with("parametric_eq");
    d.click("effectControls.effect.parametric_eq.edit");
    d.frames(3);
    assert!(!d.ids("fxEditor.").is_empty());
    d.exec("timeline.delete", json!({"clip": clip}));
    d.frames(3);
    assert!(d.ids("fxEditor.").is_empty(), "the editor closes when its clip is deleted");
}

/// Essential Sound inserts its effects ahead of the user's: an open editor keeps showing and
/// editing the user's own effect, not the one that took its place in the list.
#[test]
fn an_open_editor_follows_its_effect_when_another_is_inserted_before_it() {
    let mut d = Driver::demo();
    let clip = d.audio_clip_with("parametric_eq");
    d.click("effectControls.effect.parametric_eq.edit");
    d.frames(3);
    let nodes =
        |d: &mut Driver| -> Vec<(Value, Value)> { d.elements("fxEditor.parametric_eq.node.").iter().map(|e| (e["id"].clone(), e["value"].clone())).collect() };
    // the clip's Parametric Equalizer params: (the user's, Essential Sound's)
    let eqs = |d: &mut Driver| {
        let s = &d.harness.state().session;
        let it = s.active_sequence().unwrap().audio_tracks[0].items.iter().find(|it| it.id.0 == clip).unwrap().clone();
        let params = |essential: bool| it.effects.iter().find(|e| e.effect == "parametric_eq" && e.essential == essential).map(|e| e.params.clone());
        (params(false), params(true))
    };
    let before = nodes(&mut d);
    assert!(!before.is_empty(), "the editor shows its nodes");
    d.exec("essentialSound.setType", json!({"clips": [clip], "type": "dialogue"}));
    d.exec("essentialSound.set", json!({"clips": [clip], "values": {"clarity.eq.on": true, "clarity.eqPreset": "Telephone", "clarity.eq.amount": 10}}));
    d.frames(3);
    let (_, managed) = eqs(&mut d);
    assert!(managed.is_some(), "Essential Sound added its own equalizer");
    assert_eq!(nodes(&mut d), before, "the editor still shows the user's equalizer");

    let (user, managed) = eqs(&mut d);
    d.drag("fxEditor.parametric_eq.node.mid", 30.0, -20.0, 5);
    let (user_after, managed_after) = eqs(&mut d);
    assert_ne!(user_after, user, "the drag edits the user's equalizer");
    assert_eq!(managed_after, managed, "Essential Sound's equalizer is left alone");
}

#[test]
fn escape_during_an_insert_number_drag_restores_the_value_with_no_undo_step() {
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.edit");
    d.frames(3);
    let value = |d: &mut Driver| {
        let s = &d.harness.state().session;
        s.active_sequence().unwrap().audio_tracks[0].lane_value("fx.0.cutoff", s.playhead())
    };
    let before = value(&mut d);
    let undo = d.undo_len();
    let r = d.element("fxEditor.highpass.param.cutoff").unwrap();
    let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let to = from + egui::vec2(60.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for event in [egui::Event::PointerMoved(from), button(from, true), egui::Event::PointerMoved(to)] {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    let session = &d.harness.state().session;
    let strip = session.active_sequence().unwrap().audio_tracks[0].id;
    let held = session.previews.live.get(strip, "fx.0.cutoff");
    assert!(held.is_some_and(|held| held.value != before), "the drag must hold a changed value before Escape");
    for event in
        [egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }, button(to, false)]
    {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    d.frames(3);
    assert_eq!(value(&mut d), before);
    assert_eq!(d.undo_len(), undo);
}

/// Escape during an insert drag in a Touch automation pass takes the touch back: the pass writes
/// no keyframes for it when it stops.
#[test]
fn escape_during_an_insert_drag_in_a_touch_pass_records_nothing() {
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.edit");
    d.frames(3);
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"}));
    d.exec("mixer.recordStart", json!({}));
    let r = d.element("fxEditor.highpass.param.cutoff").unwrap();
    let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let to = from + egui::vec2(60.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for event in [egui::Event::PointerMoved(from), button(from, true), egui::Event::PointerMoved(to)] {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    let recording = |d: &mut Driver| d.harness.state().session.mixrec.gestures.iter().any(|g| g.lane == "fx.0.cutoff");
    assert!(recording(&mut d), "the drag records in the pass before Escape");
    for event in
        [egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }, button(to, false)]
    {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    d.frames(3);
    assert!(!recording(&mut d), "Escape drops the touch's samples");
    d.exec("mixer.recordStop", json!({}));
    let session = &d.harness.state().session;
    let keys = session.active_sequence().unwrap().audio_tracks[0].lane_keyframes("fx.0.cutoff");
    assert!(keys.is_empty(), "the cancelled drag wrote no automation: {keys:?}");
}

/// Another sequence opens while a number is being dragged: the editor goes with its track, and the drag is taken back
/// instead of being held over every later play.
#[test]
fn a_drag_cut_off_by_another_sequence_is_taken_back() {
    let mut d = Driver::demo();
    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    d.click("mixer.A1.fx.0");
    d.click("mixer.A1.fx.0.edit");
    d.frames(3);
    let session = &d.harness.state().session;
    let (first, strip) = (session.state.active_sequence.unwrap(), session.active_sequence().unwrap().audio_tracks[0].id);
    let stored = |d: &mut Driver| d.harness.state().session.project.sequence(first).unwrap().audio_tracks[0].lane_value("fx.0.cutoff", Default::default());
    let before = stored(&mut d);
    let r = d.element("fxEditor.highpass.param.cutoff").unwrap();
    let from = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let to = from + egui::vec2(60.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for event in [egui::Event::PointerMoved(from), button(from, true), egui::Event::PointerMoved(to)] {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    let held = d.harness.state().session.previews.live.get(strip, "fx.0.cutoff").map(|h| h.value);
    assert!(held.is_some_and(|held| held != before), "premise: the drag holds a changed value: {held:?} {before:?}");
    d.exec("file.newSequence", json!({"name": "Other"}));
    d.frames(3);
    d.harness.input_mut().events.push(button(to, false));
    d.frames(3);
    assert!(d.element("fxEditor.highpass.param.cutoff").is_none(), "premise: the editor closed");
    assert!(d.harness.state().session.previews.live.get(strip, "fx.0.cutoff").is_none(), "nothing stays held");
    assert_eq!(stored(&mut d), before, "the track keeps the value it had");
}
