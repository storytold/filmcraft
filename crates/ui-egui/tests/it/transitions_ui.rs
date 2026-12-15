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

fn transition_without_param(name: &str, missing: &str) -> (Driver, u64) {
    use filmcraft_engine::project::{EffectKind, vtransition::find_transition};
    let mut session = demo_session();
    let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(session.state.active_sequence.unwrap()).unwrap();
    let tr = seq.video_tracks.iter_mut().flat_map(|t| &mut t.transitions).find(|t| t.from.is_some() && t.to.is_some()).unwrap();
    let id = tr.id.0;
    tr.effect = find_transition(name, EffectKind::VideoTransition).unwrap().instance();
    tr.effect.params.remove(missing);
    (Driver::with_session(session), id)
}

#[test]
fn light_sweep_preserves_pixel_width_and_resets_relative_width_independently() {
    let (mut d, id) = transition_without_param("Light Sweep", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"reverse":true,"params":{"width":235}}));
    d.click(&format!("timeline.transition.{id}"));
    assert!(d.find("effectControls.transition.param.width").is_some());
    assert!(d.find("effectControls.transition.param.sweep_width").is_none());
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find("effectControls.transition.param.width").is_none());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"sweep_width":0,"wipe_feather":100,"reverse_direction":true}}));
    d.click("effectControls.transition.param.sweep_width.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["sweep_width"], json!({"Float":60.0}));
    assert_eq!(tr["params"]["wipe_feather"], json!({"Float":100.0}));
    assert_eq!(tr["params"]["width"], json!({"Float":235.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["sweep_width"], json!({"Float":0.0}));
    d.ok("ui.click", json!({"id":format!("timeline.transition.{id}"),"button":"right"}));
    d.frames(4);
    d.click("timeline.transitionSettings.param.wipe_feather.reset");
    assert_eq!(d.transition(id).unwrap()["params"]["wipe_feather"], json!({"Float":4.0}));
    d.click("timeline.transitionSettings.reset");
    let reset = d.transition(id).unwrap();
    assert_eq!(reset["params"]["reverse_direction"], json!({"Bool":false}));
    assert_eq!(reset["reverse"], json!(true));
}

#[test]
fn zoom_blur_saved_strength_survives_motion_edits_and_undo() {
    let (mut d, id) = transition_without_param("Zoom Blur", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"strength":71}}));
    d.click(&format!("timeline.transition.{id}"));
    let prefix = "effectControls.transition.param";
    assert!(d.find(&format!("{prefix}.strength")).is_some());
    assert!(d.find(&format!("{prefix}.zoom_amount")).is_none());
    d.click(&format!("{prefix}.style"));
    d.click(&format!("{prefix}.style.option.1"));
    assert!(d.find(&format!("{prefix}.strength")).is_none());
    assert!(d.find(&format!("{prefix}.zoom_amount")).is_some());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"zoom_direction":-80,"blur_amount":0,"edge_behavior":3}}));
    d.click(&format!("{prefix}.zoom_direction.reset"));
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["zoom_direction"], json!({"Float":100.0}));
    assert_eq!(tr["params"]["blur_amount"], json!({"Float":0.0}));
    assert_eq!(tr["params"]["edge_behavior"], json!({"Choice":3}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["zoom_direction"], json!({"Float":-80.0}));
    d.click(&format!("{prefix}.style"));
    d.click(&format!("{prefix}.style.option.0"));
    assert_eq!(d.transition(id).unwrap()["params"]["strength"], json!({"Float":71.0}));
}

#[test]
fn radial_blur_keeps_the_saved_angle_and_inactive_variation() {
    let (mut d, id) = transition_without_param("Radial Blur", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"angle":67}}));
    d.click(&format!("timeline.transition.{id}"));
    let prefix = "effectControls.transition.param";
    assert!(d.find(&format!("{prefix}.angle")).is_some());
    assert!(d.find(&format!("{prefix}.blur_amount")).is_none());
    d.click(&format!("{prefix}.style"));
    d.click(&format!("{prefix}.style.option.1"));
    assert!(d.find(&format!("{prefix}.angle")).is_none());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"slices":9,"variation":79,"exposure":0}}));
    d.click(&format!("{prefix}.slices.reset"));
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["slices"], json!({"Float":0.0}));
    assert_eq!(tr["params"]["variation"], json!({"Float":79.0}));
    assert!(d.find(&format!("{prefix}.variation.reset")).is_none());
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["slices"], json!({"Float":9.0}));
    d.click(&format!("{prefix}.variation.reset"));
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["variation"], json!({"Float":25.0}));
    assert_eq!(tr["params"]["exposure"], json!({"Float":0.0}));
    assert_eq!(tr["params"]["angle"], json!({"Float":67.0}));
}

#[test]
fn stripe_keeps_the_radial_center_and_original_count_when_changing_type() {
    let (mut d, id) = transition_without_param("Stripe", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"stripes":7}}));
    d.click(&format!("timeline.transition.{id}"));
    let legacy = "effectControls.transition.param.stripes";
    let angle = "effectControls.transition.param.lane_angle";
    let center = "effectControls.transition.param.center.x";
    assert!(d.find(legacy).is_some());
    assert!(d.find(angle).is_none());
    let select = |d: &mut Driver, n: u32| {
        d.click("effectControls.transition.param.style");
        d.click(&format!("effectControls.transition.param.style.option.{n}"));
    };
    select(&mut d, 2);
    assert!(d.find(center).is_some());
    assert!(d.find(angle).is_none());
    for count in [7, 8] {
        d.click("effectControls.transition.param.lanes");
        d.ok("ui.key", json!({"key":"Ctrl+A"}));
        d.ok("ui.type", json!({"text":count.to_string()}));
        d.ok("ui.key", json!({"key":"Tab"}));
        d.frames(3);
        assert_eq!(d.transition(id).unwrap()["params"]["lanes"], json!({"Float":f64::from(count)}));
    }
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"lanes":128,"thickness":-50}}));
    assert_eq!(d.transition(id).unwrap()["params"]["lanes"], json!({"Float":128.0}));
    assert_eq!(d.transition(id).unwrap()["params"]["thickness"], json!({"Float":-50.0}));
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"center":[125.,210.],"lanes":8.7}}));
    assert_eq!(d.transition(id).unwrap()["params"]["lanes"], json!({"Float":9.0}));
    select(&mut d, 1);
    assert!(d.find(center).is_none());
    assert!(d.find(angle).is_some());
    assert!(d.find(legacy).is_none());
    d.click("effectControls.transition.param.lanes.reset");
    assert_eq!(d.transition(id).unwrap()["params"]["lanes"], json!({"Float":48.0}));
    d.exec("edit.undo", json!({}));
    select(&mut d, 2);
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["center"]["Vec2"], json!({"x":125.0,"y":210.0}));
    assert_eq!(tr["params"]["lanes"], json!({"Float":9.0}));
    select(&mut d, 0);
    assert_eq!(d.transition(id).unwrap()["params"]["stripes"], json!({"Float":7.0}));
}

#[test]
fn solarize_keeps_the_saved_amount_across_style_and_gain_resets() {
    let (mut d, id) = transition_without_param("Solarize", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"amount":62}}));
    d.click(&format!("timeline.transition.{id}"));
    let old = "effectControls.transition.param.amount";
    let new = "effectControls.transition.param.glow_amount";
    assert!(d.find(old).is_some());
    assert!(d.find(new).is_none());
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(old).is_none());
    assert!(d.find(new).is_some());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"glow_amount":0,"red_gain":-45,"contrast":80}}));
    d.click("effectControls.transition.param.red_gain.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["red_gain"], json!({"Float":25.0}));
    assert_eq!(tr["params"]["glow_amount"], json!({"Float":0.0}));
    assert_eq!(tr["params"]["contrast"], json!({"Float":80.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["red_gain"], json!({"Float":-45.0}));
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.0");
    assert_eq!(d.transition(id).unwrap()["params"]["amount"], json!({"Float":62.0}));
}

#[test]
fn ray_switching_styles_keeps_the_original_length_and_resets_only_feather() {
    let (mut d, id) = transition_without_param("Ray", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"length":62}}));
    d.click(&format!("timeline.transition.{id}"));
    let length = "effectControls.transition.param.length";
    let wipe = "effectControls.transition.param.ray_length";
    assert!(d.find(length).is_some());
    assert!(d.find(wipe).is_none());
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(length).is_none());
    assert!(d.find(wipe).is_some());
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"ray_length":0,"wipe_feather":70,"reverse_direction":true}}));
    d.click("effectControls.transition.param.wipe_feather.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["wipe_feather"], json!({"Float":20.0}));
    assert_eq!(tr["params"]["ray_length"], json!({"Float":0.0}));
    assert_eq!(tr["params"]["reverse_direction"], json!({"Bool":true}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["wipe_feather"], json!({"Float":70.0}));
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.0");
    assert_eq!(d.transition(id).unwrap()["params"]["length"], json!({"Float":62.0}));
}

#[test]
fn phosphor_saved_decay_survives_luma_selection_and_feather_reset() {
    let (mut d, id) = transition_without_param("Phosphor", "style");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"decay":73}}));
    d.click(&format!("timeline.transition.{id}"));
    let decay = "effectControls.transition.param.decay";
    let source = "effectControls.transition.param.source";
    assert!(d.find(decay).is_some());
    assert!(d.find(source).is_none());
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.1");
    assert!(d.find(decay).is_none());
    d.click(source);
    d.click("effectControls.transition.param.source.option.2");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"feather":84,"softness":20}}));
    d.click("effectControls.transition.param.feather.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["feather"], json!({"Float":25.0}));
    assert_eq!(tr["params"]["source"], json!({"Choice":2}));
    assert_eq!(tr["params"]["softness"], json!({"Float":20.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["feather"], json!({"Float":84.0}));
    d.click("effectControls.transition.param.style");
    d.click("effectControls.transition.param.style.option.0");
    assert!(d.find(decay).is_some());
    assert_eq!(d.transition(id).unwrap()["params"]["decay"], json!({"Float":73.0}));
}

#[test]
fn flash_ease_reset_keeps_the_other_timing_and_intensity() {
    let (mut d, id) = transition_without_param("Flash", "ease_out");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"intensity":0,"ease_in":32,"dissolve_duration":60}}));
    d.click(&format!("timeline.transition.{id}"));
    assert!(d.value("effectControls.transition.param.ease_out").unwrap().trim().starts_with('0'));
    d.click("effectControls.transition.param.ease_out.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["ease_out"], json!({"Float":80.0}));
    assert_eq!(tr["params"]["ease_in"], json!({"Float":32.0}));
    assert_eq!(tr["params"]["dissolve_duration"], json!({"Float":60.0}));
    assert_eq!(tr["params"]["intensity"], json!({"Float":0.0}));
    d.exec("edit.undo", json!({}));
    assert!(d.transition(id).unwrap()["params"]["ease_out"].is_null());
}

#[test]
fn chroma_duration_resets_without_resetting_the_light() {
    let (mut d, id) = transition_without_param("Chroma Leak", "dissolve_duration");
    d.exec("sequence.setTransition", json!({"transition":id,"params":{"amount":14,"seed":33,"dissolve_duration":100}}));
    d.click(&format!("timeline.transition.{id}"));
    d.click("effectControls.transition.param.dissolve_duration.reset");
    let tr = d.transition(id).unwrap();
    assert_eq!(tr["params"]["dissolve_duration"], json!({"Float":40.0}));
    assert_eq!(tr["params"]["amount"], json!({"Float":14.0}));
    assert_eq!(tr["params"]["seed"], json!({"Float":33.0}));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.transition(id).unwrap()["params"]["dissolve_duration"], json!({"Float":100.0}));
}

#[test]
fn old_blur_transitions_show_zero_exposure_until_reset_in_either_editor() {
    for (name, motion, panel) in [("Cross Zoom", "strength", "effectControls.transition"), ("Directional Blur", "blur", "timeline.transitionSettings")] {
        let (mut d, id) = transition_without_param(name, "exposure");
        d.exec("sequence.setTransition", json!({"transition":id,"params":{(motion):0}}));
        let tid = format!("timeline.transition.{id}");
        d.click(&tid);
        if panel == "timeline.transitionSettings" {
            d.ok("ui.click", json!({"id":tid,"button":"right"}));
            d.frames(4);
        }
        let field = format!("{panel}.param.exposure");
        assert!(d.value(&field).unwrap().trim().starts_with('0'));
        assert!(d.transition(id).unwrap()["params"]["exposure"].is_null());
        d.click(&format!("{field}.reset"));
        let tr = d.transition(id).unwrap();
        assert_eq!(tr["params"]["exposure"], json!({"Float":25.0}));
        assert_eq!(tr["params"][motion], json!({"Float":0.0}));
        d.exec("edit.undo", json!({}));
        assert!(d.transition(id).unwrap()["params"]["exposure"].is_null());
    }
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
