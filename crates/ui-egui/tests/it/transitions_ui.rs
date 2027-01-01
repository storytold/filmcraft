//! Headless UI tests of applied transitions in the Timeline (#430, #224): click one to select it
//! and see it in Effect Controls, Delete it, drag its end or its middle, double-click it for Set
//! Transition Duration. The real `FilmcraftApp` under `egui_kittest`, driven over the control
//! channel by automation id.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `transition-*.png` there; without it no GPU is needed.

use std::sync::mpsc::channel;

use crate::support::{Drive, demo_session, driver, save_snapshot, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

/// The demo's first video transition between two clips.
#[derive(Clone, Copy, Debug)]
struct Crossing {
    id: u64,
    start: i64,
    duration: i64,
    cut: i64,
}

impl Driver {
    fn demo() -> Self {
        Self::with_session(demo_session())
    }

    fn with_session(session: filmcraft_engine::Session) -> Self {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let snapshots = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").map(std::path::PathBuf::from);
        // 60 fps steps, so a double-click's two clicks fall within egui's double-click time
        let mut b = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_step_dt(1.0 / 60.0).with_max_steps(10_000);
        if snapshots.is_some() {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut d = start(Driver { harness, tx });
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        d
    }

    fn find(&mut self, id: &str) -> Option<(f64, f64, f64, f64, String)> {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id)?.clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        Some((r[0], r[1], r[2], r[3], e["label"].as_str().unwrap_or_default().to_string()))
    }

    /// With `FILMCRAFT_UI_SNAPSHOT_DIR` set, render the whole window offscreen to `<name>.png`.
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("{name}.png"));
    }

    fn label(&mut self, id: &str) -> String {
        self.find(id).unwrap_or_else(|| panic!("no element {id}")).4
    }

    fn value(&self, id: &str) -> Option<String> {
        use egui_kittest::kittest::{By, Queryable as _};
        let id = id.to_owned();
        self.harness.query(By::new().predicate(move |node| node.author_id() == Some(id.as_str()))).and_then(|node| node.value())
    }

    fn toggled(&self, id: &str) -> Option<egui::accesskit::Toggled> {
        use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
        let id = id.to_owned();
        self.harness.query(By::new().predicate(move |node| node.author_id() == Some(id.as_str()))).and_then(|node| node.accesskit_node().toggled())
    }

    fn click(&mut self, id: &str) {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"));
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }

    fn crossing(&mut self) -> Crossing {
        let q = self.exec("sequence.inspect", json!({}));
        for tr in q["video"].as_array().unwrap() {
            for x in tr["transitions"].as_array().unwrap() {
                if let (Some(_), Some(to)) = (x["from"].as_u64(), x["to"].as_u64()) {
                    let cut = tr["items"].as_array().unwrap().iter().find(|i| i["clip"] == to).unwrap()["start"].as_i64().unwrap();
                    return Crossing { id: x["id"].as_u64().unwrap(), start: x["start"].as_i64().unwrap(), duration: x["duration"].as_i64().unwrap(), cut };
                }
            }
        }
        panic!("the demo has a transition between two clips");
    }

    fn transition(&mut self, id: u64) -> Option<Value> {
        let q = self.exec("sequence.inspect", json!({}));
        q["video"].as_array().unwrap().iter().flat_map(|t| t["transitions"].as_array().unwrap().clone()).find(|x| x["id"] == id)
    }

    fn rate(&mut self) -> (i64, i64) {
        let q = self.exec("sequence.inspect", json!({}));
        (q["settings"]["frame_rate"]["num"].as_i64().unwrap(), q["settings"]["frame_rate"]["den"].as_i64().unwrap())
    }
}

/// Ticks in one frame of `rate`.
fn frame_ticks((num, den): (i64, i64)) -> i64 {
    254_016_000_000 * den / num
}

#[test]
fn mosaic_radial_edit_uses_the_rendered_center_on_the_other_axis() {
    let mut d = Driver::demo();
    let cut = d.crossing();
    let clip = d.transition(cut.id).unwrap()["from"].clone();
    let applied = d.exec("sequence.applyVideoTransition", json!({"effect":"Mosaic", "clip":clip, "edge":"out"}));
    let id = applied["transition"].as_u64().unwrap();
    let tid = format!("timeline.transition.{id}");
    let settings = &d.harness.state().session.active_sequence().unwrap().settings;
    let (cx, cy) = (f64::from(settings.width) / 2.0, f64::from(settings.height) / 2.0);
    let point = |d: &mut Driver| d.transition(id).unwrap()["params"]["center"]["Vec2"].clone();
    let edit = |d: &mut Driver, key: &str| {
        d.click(key);
        d.ok("ui.key", json!({"key":"Ctrl+A"}));
        d.ok("ui.type", json!({"text":"93"}));
        d.ok("ui.key", json!({"key":"Enter"}));
        d.frames(3);
    };
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"grid":"Tile Count","wipe":"Radial","center":[1e300,50]}}));
    d.frames(4);
    d.click(&tid);
    // Viewing an out-of-range point must not rewrite the project.
    assert_eq!(point(&mut d), json!({"x":1e300,"y":50.0}));
    assert_eq!(d.value("effectControls.transition.param.center.x").unwrap().trim().parse::<f64>().unwrap(), cx);
    edit(&mut d, "effectControls.transition.param.center.y");
    assert_eq!(point(&mut d), json!({"x":cx,"y":93.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(point(&mut d), json!({"x":1e300,"y":50.0}));

    d.exec("sequence.setTransition", json!({"transition":id,"params":{"center":[-45,-1e300]}}));
    d.ok("ui.click", json!({"id":tid,"button":"right"}));
    d.frames(5);
    assert_eq!(d.value("timeline.transitionSettings.param.center.x").unwrap().trim().parse::<f64>().unwrap(), -45.0);
    assert_eq!(d.value("timeline.transitionSettings.param.center.y").unwrap().trim().parse::<f64>().unwrap(), cy);
    edit(&mut d, "timeline.transitionSettings.param.center.x");
    assert_eq!(point(&mut d), json!({"x":93.0,"y":cy}));
}

#[test]
fn mosaic_transition_keeps_inactive_values_and_resets_density_alone() {
    let mut d = Driver::demo();
    let cut = d.crossing();
    let clip = d.transition(cut.id).unwrap()["from"].clone();
    let applied = d.exec("sequence.applyVideoTransition", json!({"effect":"Mosaic", "clip":clip, "edge":"out"}));
    let id = applied["transition"].as_u64().unwrap();
    let tid = format!("timeline.transition.{id}");
    d.frames(4);
    d.click(&tid);
    let field = |name| format!("effectControls.transition.param.{name}");
    assert!(d.find(&field("block_size")).is_some());
    assert!(d.find(&field("tile_count")).is_none());
    d.exec(
        "sequence.setTransition",
        json!({"transition":id,"params":{
            "grid":"Tile Count","tile_count":25.8,"tile_shape":"Hexagon","wipe":"Linear",
            "tint_variation":35,"outline_opacity":42
        }}),
    );
    d.frames(4);
    assert!(d.find(&field("block_size")).is_none());
    assert!(d.find(&field("direction")).is_some());
    assert!(d.find(&field("center.x")).is_none());
    assert!(d.find("effectControls.transition.randomizeColors").is_none());
    let params = |d: &mut Driver| d.transition(id).unwrap()["params"].clone();
    let before = params(&mut d);
    assert_eq!(before["tile_count"], json!({"Float":26.0}));
    d.click("effectControls.transition.resetCount");
    let mut expected = before.clone();
    expected["tile_count"] = json!({"Float":8.0});
    assert_eq!(params(&mut d), expected);
    d.exec("edit.undo", json!({}));
    assert_eq!(params(&mut d), before);
    // Start between 8-bit steps so a random 8-bit colour always differs.
    d.exec(
        "sequence.setTransition",
        json!({"transition":id,"params":{
            "wipe":"Radial","tint_amount":55,"outline_width":12,
            "tint_color":[0.5,1,1],"outline_color":[0,0.5,0]
        }}),
    );
    d.frames(4);
    assert!(d.find(&field("direction")).is_none());
    assert!(d.find(&field("center.x")).is_some());
    let saved = params(&mut d);
    assert_eq!(saved["tint_variation"], json!({"Float":35.0}));
    assert_eq!(saved["outline_opacity"], json!({"Float":42.0}));
    d.click("effectControls.transition.randomizeColors");
    let recolored = params(&mut d);
    assert_ne!(recolored["tint_color"], saved["tint_color"]);
    assert_ne!(recolored["outline_color"], saved["outline_color"]);
    d.exec("edit.undo", json!({}));
    assert_eq!(params(&mut d), saved);
    d.ok("ui.click", json!({"id":tid,"button":"right"}));
    d.frames(5);
    assert!(d.find("timeline.transitionSettings.param.tile_count").is_some());
    assert!(d.find("timeline.transitionSettings.param.center.y").is_some());
    assert!(d.find("timeline.transitionSettings.param.direction").is_none());
    let x = "timeline.transitionSettings.param.center.x";
    let y = "timeline.transitionSettings.param.center.y";
    let height = d.harness.state().session.active_sequence().unwrap().settings.height;
    d.click(x);
    d.ok("ui.key", json!({"key":"A","ctrl":true}));
    d.frames(2);
    d.ok("ui.type", json!({"text":"72"}));
    d.frames(2);
    d.ok("ui.key", json!({"key":"Enter"}));
    d.frames(3);
    assert_eq!(d.value(x).unwrap().trim().parse::<f64>().unwrap(), 72.0);
    assert_eq!(d.value(y).unwrap().trim().parse::<f64>().unwrap(), f64::from(height) / 2.0);
}

/// Clicking a transition selects it (and only it) and opens it in Effect Controls; Delete removes
/// it, leaving its clips; undo brings it back.
#[test]
fn click_selects_a_transition_and_delete_removes_it() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let tid = format!("timeline.transition.{}", c.id);
    d.click(&tid);
    let q = d.exec("sequence.inspect", json!({}));
    assert_eq!(q["transitionSelection"], json!([c.id]), "{q}");
    assert_eq!(q["selection"], json!([]), "a transition replaces the clip selection");
    // Effect Controls shows it: duration as timecode, its alignment, Reverse
    let (num, den) = d.rate();
    let rate = filmcraft_engine::time::FrameRate { num, den };
    let frames = c.duration / frame_ticks((num, den));
    assert_eq!(d.value("effectControls.transition.duration"), Some(filmcraft_engine::time::format_timecode_frames(frames, rate, false)));
    assert_eq!(d.value("effectControls.transition.alignment").as_deref(), Some(filmcraft_edit::transitions::Alignment::Center.label()));
    assert_eq!(d.toggled("effectControls.transition.reverse"), Some(egui::accesskit::Toggled::False));
    d.snapshot("transition-selected");
    let clips_before = q["video"].as_array().unwrap().iter().map(|t| t["items"].as_array().unwrap().len()).sum::<usize>();
    // Delete
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert!(d.transition(c.id).is_none(), "Delete removes the selected transition");
    let q = d.exec("sequence.inspect", json!({}));
    assert_eq!(q["video"].as_array().unwrap().iter().map(|t| t["items"].as_array().unwrap().len()).sum::<usize>(), clips_before, "its clips stay");
    assert!(d.find("effectControls.transition.duration").is_none(), "Effect Controls lets go of it");
    d.exec("edit.undo", json!({}));
    assert!(d.transition(c.id).is_some(), "undo brings it back");
    // clicking a clip selects the clip instead
    let clip = q["video"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"transitions": [c.id]}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    assert_eq!(d.exec("sequence.inspect", json!({}))["transitionSelection"], json!([]));
}

/// Dragging a transition's end trims that end only (#224); dragging its middle slides it over the
/// cut (Custom Start). Each drag is one undo step.
#[test]
fn the_timeline_probe_names_a_transition_and_its_ends() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let hit_at = |d: &mut Driver, id: &str| {
        let (x, y, w, h, _) = d.find(id).unwrap_or_else(|| panic!("no element {id}"));
        d.ok("ui.timeline.hit", json!({"x": x + w / 2.0, "y": y + h / 2.0}))
    };
    let middle = hit_at(&mut d, &format!("timeline.transition.{}", c.id));
    assert_eq!((middle["hit"].as_str(), middle["transition"].as_u64()), (Some("transition"), Some(c.id)), "{middle}");
    assert!(middle["edge"].is_null(), "the middle slides: {middle}");
    let end = hit_at(&mut d, &format!("timeline.transition.{}.out", c.id));
    assert_eq!((end["hit"].as_str(), end["edge"].as_str()), (Some("transition"), Some("Out")), "{end}");
    let start = hit_at(&mut d, &format!("timeline.transition.{}.in", c.id));
    assert_eq!((start["hit"].as_str(), start["edge"].as_str()), (Some("transition"), Some("In")), "{start}");
}

#[test]
fn dragging_a_transition_end_or_middle() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let frame = frame_ticks(d.rate());
    let undo_before = d.exec("sequence.inspect", json!({}));
    let (x, y, w, h, _) = d.find(&format!("timeline.transition.{}.out", c.id)).expect("the transition's end");
    let (fx, fy) = (x + w / 2.0, y + h / 2.0);
    d.ok("ui.drag", json!({"from": {"x": fx, "y": fy}, "to": {"x": fx + 40.0, "y": fy}, "steps": 8}));
    d.frames(3);
    let x1 = d.transition(c.id).unwrap();
    let (s1, d1) = (x1["start"].as_i64().unwrap(), x1["duration"].as_i64().unwrap());
    assert!(d1 > c.duration, "dragging the end out lengthens it: {} -> {d1}", c.duration);
    assert_eq!(s1, c.start, "the start stays where it was");
    assert_eq!((d1 - c.duration) % frame, 0, "by whole frames");
    assert_eq!(x1["align"], json!("custom"), "no longer centred: Custom Start");
    // the middle: slide it right of centre
    let (x, y, w, h, _) = d.find(&format!("timeline.transition.{}", c.id)).unwrap();
    let (mx, my) = (x + w / 2.0, y + h / 2.0);
    // more than egui's 6 px click tolerance, or the press is a click
    d.ok("ui.drag", json!({"from": {"x": mx, "y": my}, "to": {"x": mx + 14.0, "y": my}, "steps": 6}));
    d.frames(3);
    let x2 = d.transition(c.id).unwrap();
    assert_eq!(x2["duration"].as_i64(), Some(d1), "sliding keeps the duration");
    assert!(x2["start"].as_i64().unwrap() > s1, "and moves it right");
    assert!(x2["start"].as_i64().unwrap() <= c.cut, "still over the cut");
    // off-centre (Custom Start), or Start at Cut if the slide reached the cut, where it stops
    assert!(matches!(x2["align"].as_str(), Some("custom" | "start")), "{}", x2["align"]);
    // two drags, two undo steps
    d.exec("edit.undo", json!({}));
    d.exec("edit.undo", json!({}));
    let back = d.transition(c.id).unwrap();
    assert_eq!((back["start"].as_i64(), back["duration"].as_i64()), (Some(c.start), Some(c.duration)), "{undo_before}");
}

/// Double-clicking a transition opens Set Transition Duration, whose OK sets the duration
/// (following the alignment); Effect Controls' Alignment menu re-aligns it on the cut.
#[test]
fn set_transition_duration_and_alignment_menu() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let frame = frame_ticks(d.rate());
    // double-click it
    let (x0, y0, w, h, _) = d.find(&format!("timeline.transition.{}", c.id)).unwrap();
    d.ok("ui.click", json!({"x": x0 + w / 2.0, "y": y0 + h / 2.0, "count": 2}));
    d.frames(3);
    let frames = c.duration / frame;
    assert!(d.find("transitionDuration.value").is_some(), "Set Transition Duration opened");
    let dialogs = d.ok("ui.inspect", json!({}));
    let form = dialogs["dialogs"].as_array().unwrap().iter().find(|form| form["key"] == "transitionDuration").expect("duration form");
    assert_eq!(form["fields"]["value"], frames, "with its duration");
    assert_eq!(d.exec("sequence.inspect", json!({}))["transitionSelection"], json!([c.id]), "and selected it");
    d.snapshot("transition-duration-dialog");
    // Center at Cut: a new duration moves both ends
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "value", "value": 10}));
    d.frames(2);
    d.click("transitionDuration.ok");
    assert!(d.find("transitionDuration.value").is_none(), "closed");
    let x = d.transition(c.id).unwrap();
    assert_eq!((x["start"].as_i64(), x["duration"].as_i64(), x["align"].as_str()), (Some(c.cut - 5 * frame), Some(10 * frame), Some("center")));
    // the Alignment menu: Start at Cut
    d.click("effectControls.transition.alignment");
    d.click("effectControls.transition.alignment.option.start");
    let x = d.transition(c.id).unwrap();
    assert_eq!((x["start"].as_i64(), x["duration"].as_i64(), x["align"].as_str()), (Some(c.cut), Some(10 * frame), Some("start")));
    assert_eq!(d.value("effectControls.transition.alignment").as_deref(), Some(filmcraft_edit::transitions::Alignment::Start.label()));
    // Reverse
    d.click("effectControls.transition.reverse");
    assert_eq!(d.transition(c.id).unwrap()["reverse"], json!(true));
}

#[test]
fn flicker_resets_hold_and_blend_separately_in_both_editors() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("Flicker", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.remove("hold_frames");
    tr.effect.params.remove("blend");
    let mut d = Driver::with_session(session);
    let tid = format!("timeline.transition.{id}");
    d.click(&tid);
    assert_eq!(d.value("effectControls.transition.param.hold_frames").unwrap().trim(), "1");
    assert!(d.value("effectControls.transition.param.blend").unwrap().starts_with("100"));
    assert!(d.transition(id).unwrap()["params"]["hold_frames"].is_null());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"hold_frames":7,"blend":25,"seed":42}}));
    d.frames(4);
    d.click("effectControls.transition.param.hold_frames.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["hold_frames"], json!({"Float":3.0}));
    assert_eq!(tr["params"]["blend"], json!({"Float":25.0}));
    d.ok("ui.click", json!({"id":tid,"button":"right"}));
    d.frames(4);
    d.click("timeline.transitionSettings.param.blend.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["blend"], json!({"Float":60.0}));
    assert_eq!(tr["params"]["hold_frames"], json!({"Float":3.0}));
    assert_eq!(tr["params"]["seed"], json!({"Float":42.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["blend"], json!({"Float":25.0}));
}

#[test]
fn liquid_dissolve_resets_without_changing_the_warp() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("Liquid Distortion", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.remove("dissolve_duration");
    let mut d = Driver::with_session(session);
    let tid = format!("timeline.transition.{id}");
    d.click(&tid);
    assert!(d.value("effectControls.transition.param.dissolve_duration").unwrap().starts_with("40"));
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"amount":0,"scale":150,"seed":42,"dissolve_duration":100}}));
    d.frames(4);
    for panel in ["effectControls.transition", "timeline.transitionSettings"] {
        if panel == "timeline.transitionSettings" {
            d.ok("ui.click", json!({"id":tid,"button":"right"}));
            d.frames(4);
        }
        d.click(&format!("{panel}.param.dissolve_duration.reset"));
        let tr = d.transition(id).unwrap();
        assert_eq!(tr["params"]["dissolve_duration"], json!({"Float":40.0}));
        assert_eq!(tr["params"]["amount"], json!({"Float":0.0}));
        assert_eq!(tr["params"]["scale"], json!({"Float":150.0}));
        assert_eq!(tr["params"]["seed"], json!({"Float":42.0}));
        d.exec("edit.undo", json!({}));
        assert_eq!(d.transition(id).unwrap()["params"]["dissolve_duration"], json!({"Float":100.0}));
    }
}

/// Fractional seeds in old projects must still identify the same pattern until deliberately edited.
#[test]
fn both_transition_editors_show_the_rendered_seed_and_commit_whole_numbers() {
    use filmcraft_engine::project::{EffectKind, ParamValue, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("Chaos", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.param_mut("seed").unwrap().value = ParamValue::Float(9.9);
    let mut d = Driver::with_session(session);
    let tid = format!("timeline.transition.{id}");
    d.click(&tid);
    let field = "effectControls.transition.param.seed";
    assert_eq!(d.value(field).unwrap().trim(), "9");
    assert_eq!(d.transition(id).unwrap()["params"]["seed"], json!({"Float": 9.9}));
    for (key, typed, want) in [(field, "9.5", 10.0), ("timeline.transitionSettings.param.seed", "3.9", 4.0)] {
        if key != field {
            d.ok("ui.click", json!({"id":tid,"button":"right"}));
            d.frames(4);
        }
        d.click(key);
        d.ok("ui.key", json!({"key": "Ctrl+A"}));
        d.frames(2);
        d.ok("ui.type", json!({"text": typed}));
        d.frames(2);
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(4);
        assert_eq!(d.transition(id).unwrap()["params"]["seed"], json!({"Float": want}));
    }
    d.exec("edit.undo", json!({}));
    d.exec("edit.undo", json!({}));
    d.frames(4);
    assert_eq!(d.value(field).unwrap().trim(), "9");
    assert_eq!(d.transition(id).unwrap()["params"]["seed"], json!({"Float": 9.9}));
}

#[test]
fn roll_style_keeps_cube_edits_and_whole_passes() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("roll_3d", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.retain(|k, _| matches!(k.as_str(), "direction" | "perspective"));
    let mut d = Driver::with_session(session);
    d.click(&format!("timeline.transition.{id}"));
    let style = "effectControls.transition.param.style";
    let cube = "effectControls.transition.param.perspective";
    let rolls = "effectControls.transition.param.rolls";
    assert!(d.find(cube).is_some() && d.find(rolls).is_none());
    assert!(d.transition(id).unwrap()["params"]["style"].is_null());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"perspective":73}}));
    d.click(style);
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(rolls).is_some() && d.find(cube).is_none());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"rolls":1.8,"motion_blur":37,"blur_enabled":false}}));
    d.frames(3);
    d.click(style);
    d.click("effectControls.transition.param.style.option.0");
    assert!(d.find(cube).is_some() && d.find(rolls).is_none());
    let params = &d.transition(id).unwrap()["params"];
    assert_eq!(params["perspective"], json!({"Float":73.0}));
    assert_eq!(params["rolls"], json!({"Float":2.0}));
    assert_eq!(params["motion_blur"], json!({"Float":37.0}));
    assert_eq!(params["blur_enabled"], json!({"Bool":false}));
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert!(d.find(rolls).is_some() && d.find(cube).is_none());
}

#[test]
fn plateau_style_preserves_step_settings_and_resets_only_one_lift() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("plateau_wipe", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.retain(|k, _| filmcraft_engine::project::vtransition::plateau_step_field(k));
    let mut d = Driver::with_session(session);
    d.click(&format!("timeline.transition.{id}"));
    let style = "effectControls.transition.param.style";
    let steps = "effectControls.transition.param.plateaus";
    let lift = "effectControls.transition.param.lift_a";
    assert!(d.find(steps).is_some() && d.find(lift).is_none());
    assert!(d.transition(id).unwrap()["params"]["style"].is_null());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"plateaus":8}}));
    d.click(style);
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(lift).is_some() && d.find(steps).is_none());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"lift_a":17,"lift_b":71,"motion_blur":37,"blur_enabled":false}}));
    d.frames(3);
    d.click("effectControls.transition.param.lift_a.reset");
    let params = &d.transition(id).unwrap()["params"];
    assert_eq!(params["lift_a"], json!({"Float":100.0}));
    assert_eq!(params["lift_b"], json!({"Float":71.0}));
    d.exec("edit.undo", json!({}));
    d.click(style);
    d.click("effectControls.transition.param.style.option.0");
    assert!(d.find(steps).is_some() && d.find(lift).is_none());
    let params = &d.transition(id).unwrap()["params"];
    assert_eq!(params["plateaus"], json!({"Float":8.0}));
    assert_eq!(params["lift_a"], json!({"Float":17.0}));
    assert_eq!(params["motion_blur"], json!({"Float":37.0}));
    assert_eq!(params["blur_enabled"], json!({"Bool":false}));
}

#[test]
fn stretch_wipe_custom_angle_survives_direction_changes() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("stretch_wipe", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.remove("angle"); // Saved before custom directions.
    let mut d = Driver::with_session(session);
    let tid = format!("timeline.transition.{id}");
    d.click(&tid);
    let direction = "effectControls.transition.param.direction";
    let angle = "effectControls.transition.param.angle";
    assert!(d.find(angle).is_none());
    d.click(direction);
    d.click("effectControls.transition.param.direction.option.4");
    d.click(angle);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "37.5"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.transition(id).unwrap()["params"]["angle"], json!({"Float": 37.5}));
    d.click(direction);
    d.click("effectControls.transition.param.direction.option.0");
    assert!(d.find(angle).is_none());
    d.exec("edit.undo", json!({}));
    assert!(d.find(angle).is_some());
    assert_eq!(d.transition(id).unwrap()["params"]["angle"], json!({"Float": 37.5}));
    d.ok("ui.click", json!({"id":tid,"button":"right"}));
    d.frames(4);
    assert!(d.find("timeline.transitionSettings.param.angle").is_some());
    d.click("timeline.transitionSettings.reset");
    assert!(d.find(angle).is_none());
    assert_eq!(d.transition(id).unwrap()["params"]["direction"], json!({"Choice": 3}));
}

/// A transition's own settings are in Effect Controls and change it (Push: Direction, Motion Blur).
#[test]
fn transition_settings_in_effect_controls() {
    let mut d = Driver::demo();
    let q = d.exec("sequence.inspect", json!({}));
    let push = q["video"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["transitions"].as_array().unwrap().clone())
        .find(|x| x["effect"] == "push")
        .expect("the demo has a Push");
    let id = push["id"].as_u64().unwrap();
    d.click(&format!("timeline.transition.{id}"));
    for p in ["direction", "motion_blur"] {
        assert!(d.find(&format!("effectControls.transition.param.{p}")).is_some(), "{p} shown");
    }
    d.snapshot("transition-push-settings");
    d.click("effectControls.transition.param.direction");
    d.click("effectControls.transition.param.direction.option.0");
    assert_eq!(d.transition(id).unwrap()["params"]["direction"], json!({"Choice": 0}));
    d.click("effectControls.transition.reset");
    let def = filmcraft_engine::project::vtransition::find_transition("push", filmcraft_engine::project::EffectKind::VideoTransition).unwrap();
    let want = serde_json::to_value(&def.instance().params.get("direction").unwrap().value).unwrap();
    assert_eq!(d.transition(id).unwrap()["params"]["direction"], want, "Reset puts Push's own defaults back");
}

#[test]
fn kaleidoscope_edits_one_center_axis_at_a_time_in_both_editors() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let mid_y = f64::from(seq.settings.height) / 2.0;
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("kaleidoscope", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.remove("center");
    tr.effect.params.remove("rotation");
    let mut d = Driver::with_session(session);
    let tid = format!("timeline.transition.{id}");
    d.click(&tid);
    let type_number = |d: &mut Driver, key: &str, text: &str| {
        d.click(key);
        d.ok("ui.key", json!({"key": "Ctrl+A"}));
        d.ok("ui.type", json!({"text": text}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
    };
    type_number(&mut d, "effectControls.transition.param.center.x", "145");
    let point = |d: &mut Driver| d.transition(id).unwrap()["params"]["center"]["Vec2"].clone();
    assert_eq!(point(&mut d), json!({"x":145.0, "y":mid_y}));
    d.ok("ui.click", json!({"id":tid,"button":"right"}));
    d.frames(4);
    type_number(&mut d, "timeline.transitionSettings.param.center.y", "93");
    assert_eq!(point(&mut d), json!({"x":145.0, "y":93.0}));
    type_number(&mut d, "timeline.transitionSettings.param.rotation", "17.5");
    assert_eq!(d.transition(id).unwrap()["params"]["rotation"], json!({"Float":17.5}));
    d.exec("edit.undo", json!({}));
    assert_eq!(point(&mut d), json!({"x":145.0, "y":93.0}));
}

/// A right-click on a transition in the Timeline selects it and opens its settings in a popup. They edit it as Effect
/// Controls does, in one undo step, and Escape closes the popup.
#[test]
fn a_right_click_on_a_transition_opens_its_settings() {
    let mut d = Driver::demo();
    let x = d.crossing();
    d.ok("ui.panel.show", json!({"panel": "Program"}));
    let popup = |field: &str| format!("timeline.transitionSettings.{field}");
    assert!(d.find(&popup("duration")).is_none(), "premise: no popup yet");
    let (left, top, w, h, _) = d.find(&format!("timeline.transition.{}", x.id)).expect("the transition shows");
    let at = (left + w / 4.0, top + h / 2.0);
    d.ok("ui.click", json!({"x": at.0, "y": at.1, "button": "right"}));
    d.frames(4);
    for field in ["duration", "alignment", "reverse", "reset"] {
        assert!(d.find(&popup(field)).is_some(), "the popup has {field}");
    }
    assert_eq!(d.exec("sequence.inspect", json!({}))["transitionSelection"], json!([x.id]), "it is selected");
    d.snapshot("transition-settings-popup");

    d.click(&popup("alignment"));
    d.click(&popup("alignment.option.start"));
    let moved = d.crossing();
    assert_eq!(moved.start, x.cut, "it starts at the cut now");
    assert_ne!(x.start, x.cut, "premise: it did not before");
    assert!(d.find(&popup("alignment")).is_some(), "the popup stays open after a change");

    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(4);
    assert!(d.find(&popup("duration")).is_none(), "Escape closes the popup");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.crossing().start, x.start, "one undo takes the change back");
}

/// Effect Controls' own timeline for a selected transition (#577): clip A, clip B and the
/// transition over their cut. Dragging its end changes its duration from that end, dragging its
/// middle slides it over the cut, each drag one undo step; the ruler moves the playhead.
#[test]
fn transition_timeline_in_effect_controls() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let frame = frame_ticks(d.rate());
    d.click(&format!("timeline.transition.{}", c.id));
    // both clips are shown, by name
    let q = d.exec("sequence.inspect", json!({}));
    let names: Vec<String> = q["video"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["items"].as_array().unwrap().clone())
        .filter(|i| i["start"].as_i64().unwrap() < c.cut + c.duration && i["start"].as_i64().unwrap() + i["duration"].as_i64().unwrap() > c.cut - c.duration)
        .map(|i| i["name"].as_str().unwrap_or_default().to_string())
        .collect();
    let (a, b) = (d.label("effectControls.transition.timeline.a"), d.label("effectControls.transition.timeline.b"));
    assert!(names.contains(&a) && names.contains(&b), "A {a:?} and B {b:?} are the clips at the cut: {names:?}");
    d.snapshot("transition-effect-controls-timeline");
    // its end: drag it right
    let (x, y, w, h, _) = d.find("effectControls.transition.timeline.span.out").expect("the transition's end in Effect Controls");
    let (fx, fy) = (x + w / 2.0, y + h / 2.0);
    d.ok("ui.drag", json!({"from": {"x": fx, "y": fy}, "to": {"x": fx + 30.0, "y": fy}, "steps": 8}));
    d.frames(3);
    let x1 = d.transition(c.id).unwrap();
    let (s1, d1) = (x1["start"].as_i64().unwrap(), x1["duration"].as_i64().unwrap());
    assert!(d1 > c.duration, "dragging the end out lengthens it: {} -> {d1}", c.duration);
    assert_eq!(s1, c.start, "the start stays where it was");
    assert_eq!((d1 - c.duration) % frame, 0, "by whole frames");
    let (num, den) = d.rate();
    let rate = filmcraft_engine::time::FrameRate { num, den };
    assert_eq!(
        d.value("effectControls.transition.duration"),
        Some(filmcraft_engine::time::format_timecode_frames(d1 / frame, rate, false)),
        "the Duration field follows"
    );
    // its middle: slide it left (more than egui's click tolerance)
    let (x, y, w, h, _) = d.find("effectControls.transition.timeline.span").unwrap();
    let (mx, my) = (x + w / 2.0, y + h / 2.0);
    d.ok("ui.drag", json!({"from": {"x": mx, "y": my}, "to": {"x": mx - 14.0, "y": my}, "steps": 6}));
    d.frames(3);
    let x2 = d.transition(c.id).unwrap();
    assert_eq!(x2["duration"].as_i64(), Some(d1), "sliding keeps the duration");
    let s2 = x2["start"].as_i64().unwrap();
    assert!(s2 < s1, "and moves it left: {s1} -> {s2}");
    assert!(s2 + d1 >= c.cut, "still over the cut");
    assert_eq!((s1 - s2) % frame, 0, "by whole frames");
    // two drags, two undo steps
    d.exec("edit.undo", json!({}));
    let back = d.transition(c.id).unwrap();
    assert_eq!((back["start"].as_i64(), back["duration"].as_i64()), (Some(s1), Some(d1)), "the slide is one step");
    d.exec("edit.undo", json!({}));
    let back = d.transition(c.id).unwrap();
    assert_eq!((back["start"].as_i64(), back["duration"].as_i64()), (Some(c.start), Some(c.duration)), "the resize is the other");
    // the ruler: a click at its left end puts the playhead before the cut, at its right end after
    let (x, y, w, h, _) = d.find("effectControls.transition.timeline.ruler").unwrap();
    d.ok("ui.click", json!({"x": x + 3.0, "y": y + h / 2.0}));
    d.frames(3);
    let ph = d.exec("sequence.inspect", json!({}))["playhead"].as_i64();
    assert!(ph.is_some_and(|p| p < c.cut), "{ph:?}");
    d.ok("ui.click", json!({"x": x + w - 3.0, "y": y + h / 2.0}));
    d.frames(3);
    let ph = d.exec("sequence.inspect", json!({}))["playhead"].as_i64();
    assert!(ph.is_some_and(|p| p > c.cut), "{ph:?}");
}

/// Dragging the cut line over the transition in Effect Controls moves the cut and the transition
/// together: the clips' In and Out points change, the sequence keeps its length, and the drag is
/// one undo step.
#[test]
fn dragging_the_cut_in_effect_controls_moves_it_with_the_transition() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let frame = frame_ticks(d.rate());
    d.click(&format!("timeline.transition.{}", c.id));
    let x = d.transition(c.id).unwrap();
    let (from, to) = (x["from"].as_u64().unwrap(), x["to"].as_u64().unwrap());
    // (start, duration, source in) of a clip
    let clip = |d: &mut Driver, id: u64| {
        let q = d.exec("sequence.inspect", json!({}));
        let it = q["video"].as_array().unwrap().iter().flat_map(|t| t["items"].as_array().unwrap().clone()).find(|i| i["clip"] == id).unwrap();
        (it["start"].as_i64().unwrap(), it["duration"].as_i64().unwrap(), it["sourceIn"].clone())
    };
    let (a0, b0) = (clip(&mut d, from), clip(&mut d, to));
    let (x0, y0, w, h, _) = d.find("effectControls.transition.timeline.cut").expect("the cut line over the transition");
    let (cx, cy) = (x0 + w / 2.0, y0 + h / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 20.0, "y": cy}, "steps": 8}));
    d.frames(3);
    let (a1, b1) = (clip(&mut d, from), clip(&mut d, to));
    let moved = b1.0 - b0.0;
    assert!(moved > 0, "the cut moved right: {b0:?} -> {b1:?}");
    assert_eq!(moved % frame, 0, "by whole frames");
    assert_eq!((a1.0, a1.1), (a0.0, a0.1 + moved), "the first clip ends at the new cut");
    assert_eq!(b1.0 + b1.1, b0.0 + b0.1, "the second clip still ends where it did");
    assert_ne!(b1.2, b0.2, "the second clip starts later in its media");
    let x1 = d.transition(c.id).unwrap();
    assert_eq!((x1["start"].as_i64(), x1["duration"].as_i64()), (Some(c.start + moved), Some(c.duration)), "the transition moved with the cut");
    assert_eq!(x1["align"], json!("center"), "still centered on its cut");
    // one undo step
    d.exec("edit.undo", json!({}));
    assert_eq!((clip(&mut d, from), clip(&mut d, to)), (a0, b0));
    let back = d.transition(c.id).unwrap();
    assert_eq!((back["start"].as_i64(), back["duration"].as_i64()), (Some(c.start), Some(c.duration)));
}

/// With Start at Cut the cut is at the transition's edge, where a press over the transition grabs
/// its In end, so the cut line is grabbed where it crosses clip A. A drag past what the clips
/// allow stops where `timeline.roll` stops.
#[test]
fn the_cut_is_grabbed_over_the_clips_and_stops_at_the_rolls_limit() {
    let mut d = Driver::demo();
    let c = d.crossing();
    d.click(&format!("timeline.transition.{}", c.id));
    let x = d.transition(c.id).unwrap();
    let (from, to) = (x["from"].as_u64().unwrap(), x["to"].as_u64().unwrap());
    d.exec("sequence.setTransition", json!({"transition": c.id, "align": "start"}));
    d.frames(3);
    let cut_of = |d: &mut Driver| {
        let q = d.exec("sequence.inspect", json!({}));
        q["video"].as_array().unwrap().iter().flat_map(|t| t["items"].as_array().unwrap().clone()).find(|i| i["clip"] == to).unwrap()["start"].as_i64().unwrap()
    };
    let start_of = |d: &mut Driver| d.transition(c.id).unwrap()["start"].as_i64().unwrap();
    let drag_cut = |d: &mut Driver, by: f64| {
        let (x0, y0, w, h, _) = d.find("effectControls.transition.timeline.cut.a").expect("the cut line over clip A");
        let (cx, cy) = (x0 + w / 2.0, y0 + h / 2.0);
        d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + by, "y": cy}, "steps": 8}));
        d.frames(3);
    };
    let (cut0, start0) = (cut_of(&mut d), start_of(&mut d));
    assert_eq!(start0, cut0, "Start at Cut");
    drag_cut(&mut d, 20.0);
    let (cut1, start1) = (cut_of(&mut d), start_of(&mut d));
    let moved = cut1 - cut0;
    assert!(moved > 0, "the cut moved right: {cut0} -> {cut1}");
    assert_eq!(start1, cut1, "the transition still starts at the cut");
    // far to the right: the cut stops at the roll's limit
    let far = filmcraft_time::Tick(3600 * filmcraft_time::TICKS_PER_SECOND);
    let limit =
        filmcraft_engine::commands::roll_delta(&d.harness.state().session, filmcraft_project::ClipId(from), filmcraft_project::ClipId(to), far).unwrap();
    assert!(0 < limit.0 && limit < far, "the roll has a limit: {limit:?}");
    drag_cut(&mut d, limit.0 as f64 / moved as f64 * 20.0 + 200.0);
    assert_eq!(cut_of(&mut d), cut1 + limit.0, "stopped at the limit");
}

/// #3573: right-clicking a video transition in the Effects panel offers Set as Default Transition,
/// and Cmd+D then applies that transition.
#[test]
fn set_as_default_transition_from_the_effects_panel_feeds_cmd_d() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"effectsSearch": "Iris Round"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "effects.item.iris_round", "button": "right"}));
    d.frames(3);
    d.click("effects.itemMenu.setDefaultTransition");
    assert_eq!(d.harness.state().session.state.default_video_transition, "iris_round");
    // a plain effect has no such item
    d.ok("ui.set", json!({"effectsSearch": "Gaussian Blur"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "effects.item.gaussian_blur", "button": "right"}));
    d.frames(3);
    assert!(d.find("effects.itemMenu.setDefaultTransition").is_none());
    d.ok("ui.key", json!({"key": "Escape"}));
    // Cmd+D on a selected clip uses it
    let q = d.exec("sequence.inspect", json!({}));
    let clip = q["video"][0]["items"][2]["clip"].clone();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.key", json!({"key": "Cmd+D"}));
    d.frames(2);
    let q = d.exec("sequence.inspect", json!({}));
    assert!(q["video"][0]["transitions"].as_array().unwrap().iter().any(|t| t["to"] == clip && t["effect"] == "iris_round"), "{q}");
}

#[test]
fn radial_style_preserves_corner_and_resets_center_and_roundness_independently() {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let mid = json!({"Vec2":{"x":f64::from(seq.settings.width)/2.0,"y":f64::from(seq.settings.height)/2.0}});
    let (width, height) = (f64::from(seq.settings.width), f64::from(seq.settings.height));
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition("radial_wipe", EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.retain(|k, _| matches!(k.as_str(), "corner" | "feather" | "border_width" | "border_color" | "antialias"));
    let mut d = Driver::with_session(session);
    d.click(&format!("timeline.transition.{id}"));
    let style = "effectControls.transition.param.style";
    let corners = "effectControls.transition.param.corner";
    let shape = "effectControls.transition.param.roundness";
    assert!(d.find(corners).is_some() && d.find(shape).is_none());
    assert!(d.transition(id).unwrap()["params"]["style"].is_null());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"corner":2}}));
    d.click(style);
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(shape).is_some() && d.find(corners).is_none());
    // User edits stop at the image edges, even when the stored other axis is outside.
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"center":[12,-1]}}));
    d.frames(3);
    let edit_axis = |d: &mut Driver, axis: &str, text: &str| {
        d.click(&format!("effectControls.transition.param.center.{axis}"));
        d.ok("ui.key", json!({"key": "Ctrl+A"}));
        d.ok("ui.type", json!({"text": text}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
    };
    let point = |d: &mut Driver| d.transition(id).unwrap()["params"]["center"]["Vec2"].clone();
    edit_axis(&mut d, "x", "-20");
    assert_eq!(point(&mut d), json!({"x":0.0,"y":-1.0}));
    edit_axis(&mut d, "y", "99999");
    edit_axis(&mut d, "x", "99999");
    assert_eq!(point(&mut d), json!({"x":width,"y":height}));
    edit_axis(&mut d, "y", "-1");
    assert_eq!(point(&mut d), json!({"x":width,"y":0.0}));
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"roundness":17,"angle":47,"center":[14,18]}}));
    d.frames(3);
    d.click("effectControls.transition.param.center.reset");
    assert_eq!(d.transition(id).unwrap()["params"]["center"], mid);
    assert_eq!(d.transition(id).unwrap()["params"]["roundness"], json!({"Float":17.0}));
    d.click("effectControls.transition.param.roundness.reset");
    let params = &d.transition(id).unwrap()["params"];
    assert_eq!(params["roundness"], json!({"Float":100.0}));
    assert_eq!(params["angle"], json!({"Float":47.0}));
    d.exec("edit.undo", json!({}));
    d.click(style);
    d.click("effectControls.transition.param.style.option.0");
    assert!(d.find(corners).is_some() && d.find(shape).is_none());
    let params = &d.transition(id).unwrap()["params"];
    assert_eq!(params["corner"], json!({"Choice":2}));
    assert_eq!(params["roundness"], json!({"Float":17.0}));
    assert_eq!(params["angle"], json!({"Float":47.0}));
}

/// #577 gap: Effect Controls shows the transition's A/B previews (with the Show Actual Sources
/// option) and Start / End sliders that limit the rendered range; Shift moves both together and
/// every edit is undoable. The range reaches the renderer through `sequence.setTransition`.
#[test]
fn transition_ab_previews_and_start_end_sliders() {
    let mut d = Driver::demo();
    let c = d.crossing();
    let tid = format!("timeline.transition.{}", c.id);
    d.click(&tid);
    // A/B cards and the option to show the clips' own frames.
    for id in ["effectControls.transition.ab.a", "effectControls.transition.ab.b", "effectControls.transition.showSources"] {
        assert!(d.find(id).is_some(), "{id} is shown");
    }
    assert!(!d.label("effectControls.transition.ab.a").is_empty() && !d.label("effectControls.transition.ab.b").is_empty());
    assert_eq!(d.toggled("effectControls.transition.showSources"), Some(egui::accesskit::Toggled::False));
    let progress = |d: &mut Driver| {
        let tr = d.transition(c.id).unwrap();
        (tr["progressStart"].as_f64().unwrap(), tr["progressEnd"].as_f64().unwrap())
    };
    assert_eq!(progress(&mut d), (0.0, 100.0));
    let type_value = |d: &mut Driver, key: &str, text: &str| {
        d.click(key);
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.ok("ui.type", json!({"text": text}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(4);
    };
    type_value(&mut d, "effectControls.transition.start.field", "25");
    assert_eq!(progress(&mut d), (25.0, 100.0));
    type_value(&mut d, "effectControls.transition.end.field", "75");
    assert_eq!(progress(&mut d), (25.0, 75.0));
    // Range edits are undo steps.
    d.exec("edit.undo", json!({}));
    d.frames(4);
    assert_eq!(progress(&mut d), (25.0, 100.0));
    d.exec("edit.undo", json!({}));
    d.frames(4);
    assert_eq!(progress(&mut d), (0.0, 100.0));
    // The two sliders keep their order: End cannot drop below Start, Start cannot pass End.
    type_value(&mut d, "effectControls.transition.end.field", "40");
    assert_eq!(progress(&mut d), (0.0, 40.0));
    type_value(&mut d, "effectControls.transition.start.field", "80");
    assert_eq!(progress(&mut d), (40.0, 40.0), "Start clamps to End");
    type_value(&mut d, "effectControls.transition.start.field", "25");
    type_value(&mut d, "effectControls.transition.end.field", "75");
    assert_eq!(progress(&mut d), (25.0, 75.0));
    // Shift drags both sliders by the same amount, keeping the 50-point sub-range.
    let (x, y, w, h, _) = d.find("effectControls.transition.start").unwrap();
    let (px, py) = (x + w * 0.5, y + h * 0.5);
    d.ok("ui.drag", json!({"from": {"x": px, "y": py}, "to": {"x": px - 60.0, "y": py}, "steps": 8, "modifiers": {"shift": true}}));
    d.frames(4);
    let (s1, e1) = progress(&mut d);
    assert!((e1 - s1 - 50.0).abs() < 1e-6, "Shift keeps the sub-range: {s1}..{e1}");
    assert!(s1 < 25.0 && e1 < 75.0, "both bounds moved left together: {s1}..{e1}");
    // Reset clears the range with the effect settings.
    d.exec("sequence.setTransition", json!({"transition": c.id, "reset": true}));
    d.frames(4);
    assert_eq!(progress(&mut d), (0.0, 100.0));
    // Show Actual Sources persists in the UI state and makes the cards fetch clip frames.
    let before = d.harness.state().thumbnail_textures();
    d.click("effectControls.transition.showSources");
    assert_eq!(d.toggled("effectControls.transition.showSources"), Some(egui::accesskit::Toggled::True));
    assert!(d.harness.state().ui.transition_show_sources);
    d.wait_until_for("the A/B previews to show their clip frames", std::time::Duration::from_secs(10), 2, |d| d.harness.state().thumbnail_textures() > before);
    d.click("effectControls.transition.showSources");
    assert_eq!(d.toggled("effectControls.transition.showSources"), Some(egui::accesskit::Toggled::False));
    assert!(!d.harness.state().ui.transition_show_sources);
    d.snapshot("transition-ab-controls");
}

/// The animated transition preview in Effect Controls: it shows a picture of the transition,
/// Play the Transition walks the transition's span without moving the playhead, stops on a second
/// click, restarts from the start, follows the Start/End range, and is absent for audio transitions.
#[test]
fn transition_preview_plays_and_stops() {
    let mut d = Driver::demo();
    let c = d.crossing();
    d.exec("playhead.set", json!({"time": 0}));
    d.click(&format!("timeline.transition.{}", c.id));
    assert!(d.find("effectControls.transition.preview").is_some(), "the preview picture is shown");
    assert!(d.find("effectControls.transition.play").is_some(), "Play the Transition is shown");
    let percent = |d: &mut Driver| -> i32 {
        let label = d.label("effectControls.transition.previewPosition");
        let digits: String = label.chars().filter(char::is_ascii_digit).collect();
        digits.parse().unwrap_or_else(|_| panic!("no percent in {label:?}"))
    };
    let idle_label = d.label("effectControls.transition.play");
    assert_eq!(percent(&mut d), 50, "stopped with the playhead outside the transition shows its midpoint");
    let before = d.exec("sequence.inspect", json!({}))["playhead"].clone();
    d.click("effectControls.transition.play");
    let playing_label = d.label("effectControls.transition.play");
    assert_ne!(playing_label, idle_label, "the button becomes Stop the Transition");
    let start = percent(&mut d);
    assert!(start < 50, "playback starts near the beginning: {start}%");
    d.frames(12);
    let advancing = percent(&mut d);
    assert!(advancing > start && advancing < 100, "the preview advances: {start}% -> {advancing}%");
    // Stop on a second click: the picture and percent stay where they are.
    d.click("effectControls.transition.play");
    assert_eq!(d.label("effectControls.transition.play"), idle_label);
    let stopped = percent(&mut d);
    d.frames(10);
    assert_eq!(percent(&mut d), stopped, "stopped preview holds its frame");
    // Play from the start again and let it finish.
    d.click("effectControls.transition.play");
    assert!(percent(&mut d) < stopped, "restarting begins near the start");
    d.wait_until_for("the transition preview to reach its end", std::time::Duration::from_secs(10), 4, |d| {
        d.label("effectControls.transition.play") == idle_label
    });
    assert_eq!(percent(&mut d), 100);
    // The preview follows the Start/End range: playing now ends on End's percent.
    d.exec("sequence.setTransition", json!({"transition": c.id, "progressStart": 25, "progressEnd": 75}));
    d.frames(4);
    d.click("effectControls.transition.play");
    assert!(percent(&mut d) < 75, "the restarted preview begins within the range");
    d.wait_until_for("the ranged transition preview to finish", std::time::Duration::from_secs(10), 4, |d| {
        d.label("effectControls.transition.play") == idle_label
    });
    assert_eq!(percent(&mut d), 75, "the preview ends on End's percentage");
    assert_eq!(d.exec("sequence.inspect", json!({}))["playhead"], before, "Play the Transition leaves the playhead alone");
    // Audio transitions keep A/B cards and the sliders, with no picture preview or Play button.
    let q = d.exec("sequence.inspect", json!({}));
    let audio = q["audio"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["transitions"].as_array().unwrap().clone())
        .next()
        .expect("the demo has an audio transition")["id"]
        .as_u64()
        .unwrap();
    d.exec("timeline.select", json!({"transitions": [audio]}));
    d.frames(4);
    assert!(d.find("effectControls.transition.ab.a").is_some(), "audio transitions keep the A/B cards");
    assert!(d.find("effectControls.transition.preview").is_none(), "no picture preview for audio transitions");
    assert!(d.find("effectControls.transition.play").is_none(), "no Play the Transition for audio transitions");
}
